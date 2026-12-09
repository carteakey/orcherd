#!/usr/bin/env python3
"""Compose the trailer's score with ElevenLabs Music from music/plan.json, and write it as a 48 kHz WAV.

The key comes from the environment (ELEVENLABS_API_KEY), or from a .env file named with --env
(e.g. ~/repos/k-squared/.env); it is never printed or stored here.

usage: python3 tools/music.py [--plan music/plan.json] [--seed N] --out build/music/take1.wav [--env PATH]
"""
import argparse, json, os, subprocess, sys, tempfile, time, urllib.error, urllib.request

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load_env(path):
    for line in open(os.path.expanduser(path)):
        line = line.split("#", 1)[0].strip()
        if "=" in line:
            k, v = (s.strip().strip("\"'") for s in line.split("=", 1))
            if k and v and k not in os.environ:
                os.environ[k] = v


def compose(plan, seed=None):
    chunks = [{"text": c["text"], "duration_ms": c["dur"], "positive_styles": plan["global"],
               "negative_styles": plan["negative"]} for c in plan["chunks"]]
    body = {"composition_plan": {"chunks": chunks}, "model_id": plan.get("model_id", "music_v2_5")}
    if seed is not None:
        body["seed"] = seed
    req = urllib.request.Request("https://api.elevenlabs.io/v1/music?output_format=mp3_48000_192", data=json.dumps(body).encode(),
                                 headers={"xi-api-key": os.environ["ELEVENLABS_API_KEY"], "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=600) as r:
            return r.read(), dict(r.headers)
    except urllib.error.HTTPError as e:
        raise SystemExit(f"HTTP {e.code}: {e.read().decode()[:600]}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--plan", default=os.path.join(HERE, "music", "plan.json"))
    ap.add_argument("--out", required=True)
    ap.add_argument("--seed", type=int)
    ap.add_argument("--env")
    a = ap.parse_args()
    if a.env:
        load_env(a.env)
    plan = json.load(open(a.plan))
    t0 = time.time()
    data, headers = compose(plan, a.seed)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with tempfile.NamedTemporaryFile(suffix=".mp3") as t:
        t.write(data); t.flush()
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-i", t.name, "-ar", "48000", a.out], check=True)
    log = {"plan": a.plan, "seed": a.seed, "seconds": round(time.time() - t0, 1),
           "headers": {k: v for k, v in headers.items() if k.lower().startswith(("song", "x-", "character"))}}
    json.dump(log, open(a.out + ".log.json", "w"), indent=1)
    print(f"wrote {a.out} in {log['seconds']} s")


if __name__ == "__main__":
    main()
