#!/usr/bin/env python3
"""Mix the trailer: the score, trimmed and aligned so its hits land a frame after the picture, plus every sound
effect in build/sfx.json (written by build.mjs from the scene's own schedule), synthesised here so nothing needs
licensing. Adapted from sortling's trailer/tools/mix.py.

usage: python3 tools/mix.py [--music music/eleven-s22.flac] [--out build/mix.wav] [--stems]
The master's loudness is checked again at the mux (build.mjs --mux): -14 LUFS, true peak -1.5 dBTP.
"""
import argparse, json, os, subprocess, tempfile
import numpy as np
import soundfile as sf
from scipy.signal import butter, sosfilt, fftconvolve, resample_poly
import pyloudnorm as pyln

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SR, FRAME = 48000, 1 / 60
TRIM = 2.0          # the take's drop is at 8.0 s (tools/measure.py); the picture's is at 6.0, so the first 2 s go
# the picture plays its own clock's 6.0 - 26.0 10% slower (scene.html: SLOW, W0, W1); the score is stretched over the
# same span by the same factor, tempo only (ffmpeg atempo, pitch kept), so every beat stays a frame after its cut
SLOW, W0, W1 = 1.1, 6.0, 26.0
PAD = (W1 - W0) * (SLOW - 1)
def film(s): return s if s < W0 else W0 + (s - W0) * SLOW if s < W1 else s + PAD
TOTAL = film(34.0)
DROP, FINAL0 = 6.0, 30.0           # in the score's own clock: the drop and the final chord
FINAL = film(FINAL0)
CRASH, BACK = film(26.0), film(27.0)   # the score tape-stops into the crash and comes back on the beat
rnd = np.random.default_rng(7)


def db(x): return 10 ** (x / 20)
def env_exp(n, tau): return np.exp(-np.arange(n) / (tau * SR))
def t_(d): return np.arange(int(d * SR)) / SR
def bp(x, lo, hi, order=2): return sosfilt(butter(order, [lo, hi], "bandpass", fs=SR, output="sos"), x)
def hp(x, f): return sosfilt(butter(2, f, "highpass", fs=SR, output="sos"), x)
def lp(x, f): return sosfilt(butter(2, f, "lowpass", fs=SR, output="sos"), x)
def attack(x, ms=0.8):
    n = max(1, int(ms / 1000 * SR)); x = x.copy(); x[:n] *= np.linspace(0, 1, n); return x
def noise(d): return rnd.standard_normal(int(d * SR))
NOTE = lambda n: 440 * 2 ** ((n - 69) / 12)


def tone(f, d, kind="sine", duty=0.25, glide=None):
    t = t_(d); fr = f if glide is None else f * (glide / f) ** (t / d)
    ph = 2 * np.pi * np.cumsum(np.broadcast_to(fr, t.shape)) / SR + np.pi / 2
    if kind == "sine": return np.sin(ph)
    if kind == "tri": return 2 / np.pi * np.arcsin(np.sin(ph))
    return np.where((ph / (2 * np.pi)) % 1 < duty, 1.0, -1.0) * 0.6


def bell(f, d=0.7, tau=0.22):
    t = t_(d); return attack((np.cos(2 * np.pi * f * t) + 0.35 * np.cos(2 * np.pi * f * 2.76 * t) * env_exp(len(t), tau * 0.4)) * env_exp(len(t), tau))


def make(e):
    k = e["type"]
    if k == "key":
        d = 0.03; return attack(bp(noise(d), 2500, 8000) * env_exp(int(d * SR), 0.005)) * 0.10, rnd.uniform(0.1, 0.4)
    if k == "enter":
        d = 0.06; return attack(bp(noise(d), 1200, 5000) * env_exp(int(d * SR), 0.012)) * 0.16, 0.25
    if k == "print":
        d = 0.018; return attack(bp(noise(d), 3000, 9000) * env_exp(int(d * SR), 0.004)) * 0.09, 0.3
    if k == "switch":
        d = 0.05; x = bp(noise(d), 1500, 6000) * env_exp(int(d * SR), 0.008) + tone(NOTE(84), d, "pulse", 0.5) * env_exp(int(d * SR), 0.01) * 0.3
        return attack(x) * 0.18, rnd.uniform(-0.5, 0.5)
    if k == "paste":
        x = bp(noise(0.05), 1500, 7000) * env_exp(int(0.05 * SR), 0.012); return attack(x) * 0.16, 0.25
    if k == "tick":
        d = 0.03; return attack(tone(1800, d, "pulse", 0.5) * env_exp(int(d * SR), 0.008)) * 0.07, 0.3
    if k == "riser":
        d = e.get("len", 0.4); t = t_(d)
        return bp(noise(d), 1500, 9000) * (t / d) ** 2 * 0.10 + tone(400, d, "pulse", 0.5, glide=1600) * (t / d) ** 2 * 0.03, 0.0
    if k == "whoosh":
        d = e.get("len", 0.4); return bp(noise(d), 700, 4000) * np.sin(np.pi * t_(d) / d) ** 2 * 0.07, rnd.uniform(-0.3, 0.5)
    if k == "swish":
        d = 0.2; return hp(noise(d), 2500) * np.sin(np.pi * t_(d) / d) ** 3 * 0.05, 0.3
    if k == "slam":
        d = 0.4; t = t_(d); f = 80 * (45 / 80) ** (t / d)
        sub = np.cos(2 * np.pi * np.cumsum(f) / SR) * env_exp(len(t), 0.1) * 0.5
        click = lp(noise(0.012), 4000) * env_exp(int(0.012 * SR), 0.003) * 0.3
        sub[:len(click)] += click; return attack(sub), 0.0
    if k == "pop":
        f = NOTE([72, 76, 79, 81, 84][e["n"] % 5]); d = 0.09
        return attack(tone(f * 0.7, d, "pulse", 0.5, glide=f) * env_exp(int(d * SR), 0.03)) * 0.14, -0.5 + e["n"] * 0.25
    if k == "card":
        d = 0.12; thump = np.cos(2 * np.pi * np.cumsum(np.linspace(150, 70, int(d * SR))) / SR) * env_exp(int(d * SR), 0.04) * 0.25
        sn = np.zeros(int(d * SR)); s = bp(noise(0.025), 2000, 7000) * env_exp(int(0.025 * SR), 0.005) * 0.35; sn[:len(s)] = s
        return attack(thump + sn), 0.2
    if k == "bell":                             # the doorbell: ding-dong, two bells a major third apart
        out = np.zeros(int(1.0 * SR)); a_ = bell(NOTE(88), 0.9, 0.25); b_ = bell(NOTE(84), 0.9, 0.3)
        out[:len(a_)] += a_ * 0.22; s = int(0.16 * SR); out[s:s + len(b_)] += b_[: len(out) - s] * 0.22
        return out, 0.35
    if k == "buzz":                             # the refusal: a short low square buzz
        d = 0.28; x = (tone(NOTE(40), d, "pulse", 0.5) + tone(NOTE(41), d, "pulse", 0.5)) * env_exp(int(d * SR), 0.12)
        return attack(lp(x, 2500)) * 0.16, -0.3
    if k == "stamp":
        d = 0.3; t = t_(d); thud = np.cos(2 * np.pi * np.cumsum(110 * (50 / 110) ** (t / d)) / SR) * env_exp(len(t), 0.06) * 0.6
        thud[: int(0.02 * SR)] += lp(noise(0.02), 3000) * env_exp(int(0.02 * SR), 0.004) * 0.6
        return attack(thud), -0.3
    if k in ("success", "land"):
        big = k == "land"; out = np.zeros(int(1.4 * SR)); notes = [84, 88, 91, 96] + ([100] if big else [])
        for i, n in enumerate(notes):
            b = bell(NOTE(n + 12), 0.5, 0.15) * 0.05; b[: int(0.12 * SR)] += tone(NOTE(n), 0.12, "pulse", 0.25) * env_exp(int(0.12 * SR), 0.05) * 0.07
            s = int(i * 0.05 * SR); out[s:s + len(b)] += b
        return out, 0.25
    if k == "crt":                              # power-off: a falling whine and a thump
        d = 0.4; whine = tone(9000, d, "sine", glide=300) * env_exp(int(d * SR), 0.1) * 0.05
        thump = np.zeros(int(d * SR)); th = np.cos(2 * np.pi * 55 * t_(0.25)) * env_exp(int(0.25 * SR), 0.06) * 0.4; thump[:len(th)] = th
        return attack(whine + thump), 0.0
    if k == "boot":                             # the restarted supervisor
        d = 0.25; return attack(tone(NOTE(72), d, "tri", glide=NOTE(84)) * np.sin(np.pi * t_(d) / d)) * 0.12, 0.0
    if k == "shimmer":
        d = e.get("len", 3.6); out = np.zeros(int(d * SR))
        for n in (72, 79, 84, 88):
            b = bell(NOTE(n), d, 1.1); out += b[: len(out)] * 0.04
        return out, 0.0
    if k == "tapestop":
        return None, 0.0
    raise ValueError(f"unknown sound {k}")


GAIN = {"key": 6, "enter": 12, "print": 8, "switch": 8, "paste": 6, "tick": 10, "riser": 6, "slam": 0, "pop": 0, "card": 4,
        "bell": 6, "buzz": 4, "stamp": 4, "success": 12, "land": 14, "crt": 4, "boot": 4, "whoosh": 2, "swish": 6}
DUCK = {"bell", "buzz", "stamp", "success", "land", "slam"}      # the score dips 3 dB under these


def reverb(x, secs=2.2, wet=0.18):
    n = int(secs * SR); ir = rnd.standard_normal((n, 2)) * np.exp(-np.arange(n) / (secs / 6.9 * SR))[:, None]
    ir = np.stack([lp(ir[:, 0], 7000), lp(ir[:, 1], 7000)], 1); ir /= np.sqrt((ir ** 2).sum(0))
    return np.stack([fftconvolve(x[:, c], ir[:, c])[: len(x)] for c in range(2)], 1) * wet


def limiter(x, ceiling=db(-2.3), look=0.003, release=0.08):
    up = resample_poly(x, 4, 1, axis=0); pk = np.abs(up).reshape(-1, 4, 2).max(axis=(1, 2))[: len(x)]
    g = np.minimum(1.0, ceiling / np.maximum(pk, 1e-9))
    la = int(look * SR); nb = -(-len(g) // la)
    blk = np.pad(g, (0, nb * la - len(g)), constant_values=1).reshape(nb, la).min(1)
    g = np.repeat(np.minimum(blk, np.append(blk[1:], 1)), la)[: len(x)]
    out = np.empty_like(g); a = np.exp(-1 / (release * SR)); cur = 1.0
    for i in range(len(g)):
        cur = g[i] if g[i] < cur else a * cur + (1 - a) * g[i]; out[i] = cur
    return x * out[:, None]


def tapestop(bed, t0, t1, slow=0.35):
    """The score slows to a stop over `slow` s from t0, is silent until t1, and fades back in over 0.03 s."""
    i0, i1 = int(t0 * SR), int(t1 * SR); n = int(slow * SR)
    rate = np.linspace(1, 0, n) ** 1.5; pos = i0 + np.cumsum(rate)
    for c in range(2):
        bed[i0:i0 + n, c] = np.interp(pos, np.arange(len(bed)), bed[:, c]) * np.linspace(1, 0, n) ** 0.5
    bed[i0 + n:i1] = 0; r = int(0.03 * SR); bed[i1:i1 + r] *= np.linspace(0, 1, r)[:, None]
    return bed


def stretch(music):
    """Slow the score's W0 - W1 (plus the frame of lead) by SLOW, pitch kept; the rest is untouched."""
    i0, i1 = int(round((W0 + FRAME) * SR)), int(round((W1 + FRAME) * SR))
    n = int(round((W1 - W0) * SLOW * SR))
    with tempfile.TemporaryDirectory() as d:
        a, b = os.path.join(d, "in.wav"), os.path.join(d, "out.wav")
        sf.write(a, music[i0:i1].astype(np.float32), SR, subtype="FLOAT")
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", a, "-af", f"atempo={1 / SLOW:.8f}", "-c:a", "pcm_f32le", b], check=True)
        mid, _ = sf.read(b, always_2d=True)
    mid = mid[:n] if len(mid) >= n else np.concatenate([mid, np.zeros((n - len(mid), 2))])
    r = int(0.004 * SR); mid[:r] = mid[:r] * np.linspace(0, 1, r)[:, None] + music[i0:i0 + r] * np.linspace(1, 0, r)[:, None]
    return np.concatenate([music[:i0], mid, music[i1:]])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--music", default=os.path.join(HERE, "music/eleven-s22.flac"))
    ap.add_argument("--sfx", default=os.path.join(HERE, "build/sfx.json"))
    ap.add_argument("--out", default=os.path.join(HERE, "build/mix.wav"))
    ap.add_argument("--stems", action="store_true")
    a = ap.parse_args()
    music, sr = sf.read(a.music, always_2d=True); assert sr == SR, sr
    music = music[int(TRIM * SR):]
    # align: fit the 120 BPM grid's phase over the beats from the drop to the final chord (spectral flux), then shift
    # the score so each beat lands one frame after the picture's cut
    m = music.mean(1); hop, nfft = 240, 1024; win = np.hanning(nfft); pad = np.pad(m, (nfft // 2, nfft // 2))
    idx = np.arange(0, len(m) - 1, hop)
    F = np.log1p(10 * np.abs(np.fft.rfft(np.stack([pad[i:i + nfft] * win for i in idx]), axis=1)))
    flux = np.concatenate([[0], np.maximum(0, np.diff(F, axis=0)).sum(1)]); times = idx / SR
    beats = DROP + 0.5 * np.arange(int((FINAL0 - DROP) * 2) + 1)
    offs = np.arange(-0.08, 0.12, 0.001); score = [np.interp(beats + o, times, flux).sum() for o in offs]
    phase = offs[int(np.argmax(score))]
    s = int(round((phase - FRAME) * SR))
    music = music[s:] if s > 0 else np.concatenate([np.zeros((-s, 2)), music])
    print(f"score   trimmed {TRIM} s; beats sit {phase * 1000:+.0f} ms off the grid -> shifted so they land a frame after each cut")
    music = stretch(music)
    # check: the stretched beats against the film's grid over the slowed span
    m = music.mean(1); pad = np.pad(m, (nfft // 2, nfft // 2)); idx = np.arange(0, len(m) - 1, hop)
    F = np.log1p(10 * np.abs(np.fft.rfft(np.stack([pad[i:i + nfft] * win for i in idx]), axis=1)))
    flux = np.concatenate([[0], np.maximum(0, np.diff(F, axis=0)).sum(1)]); times = idx / SR
    grid = W0 + FRAME + 0.5 * SLOW * np.arange(int((W1 - W0) * 2))
    offs = np.arange(-0.06, 0.06, 0.001); sc = [np.interp(grid + o, times, flux).sum() for o in offs]
    print(f"stretch {W0}-{W1} s x{SLOW} -> {TOTAL:.1f} s; stretched beats sit {offs[int(np.argmax(sc))] * 1000:+.0f} ms from the film's grid (+1 frame)")
    n = int(TOTAL * SR); bed = np.zeros((n, 2)); bed[: min(n, len(music))] = music[:n]
    bed = tapestop(bed, CRASH + FRAME, BACK + FRAME)
    # the final chord (30.0) rings through the 4 s end card
    tail = np.zeros_like(bed); i0 = int((FINAL - 0.05) * SR); tail[i0:i0 + int(1.2 * SR)] = bed[i0:i0 + int(1.2 * SR)]
    bed += reverb(tail, 2.8, 0.5)
    fx = np.zeros((n, 2)); events = json.load(open(a.sfx)); duck = np.ones(n)
    for e in events:
        i = int(round((e["t"] + FRAME) * SR))
        x, pan = make(e)
        if x is None or i >= n: continue
        x = x * db(GAIN.get(e["type"], 0) + e.get("g", 0))
        if e["type"] in DUCK:
            a0, a1 = max(0, i - int(0.02 * SR)), min(n, i + int(0.35 * SR))
            duck[a0:a1] = np.minimum(duck[a0:a1], np.interp(np.arange(a0, a1), [a0, i, i + int(0.12 * SR), a1], [1, db(-3), db(-3), 1]))
        x = x[: n - i]; L, R = np.cos((pan + 1) * np.pi / 4), np.sin((pan + 1) * np.pi / 4)
        fx[i:i + len(x), 0] += x * L * 1.414; fx[i:i + len(x), 1] += x * R * 1.414
    fx += reverb(fx, 1.2, 0.12)
    bed *= duck[:, None]
    mix = bed * db(-1.5) + fx * db(1.5)
    mix[: int(0.02 * SR)] *= np.linspace(0, 1, int(0.02 * SR))[:, None]
    fo = int(0.5 * SR); mix[-fo:] *= np.linspace(1, 0, fo)[:, None] ** 2
    meter = pyln.Meter(SR)
    for _ in range(3):
        L = meter.integrated_loudness(limiter(mix)); mix = mix * db(-14 - L)
    mix = limiter(mix)
    print(f"loud    {meter.integrated_loudness(mix):.1f} LUFS after the limiter")
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    sf.write(a.out, mix.astype(np.float32), SR, subtype="FLOAT")
    if a.stems:
        sf.write(a.out.replace(".wav", "-score.wav"), (bed * db(-1.5)).astype(np.float32), SR, subtype="FLOAT")
        sf.write(a.out.replace(".wav", "-fx.wav"), (fx * db(1.5)).astype(np.float32), SR, subtype="FLOAT")
    print(f"mix     {len(events)} sound events -> {os.path.relpath(a.out, HERE)} ({TOTAL:.1f} s)")


if __name__ == "__main__":
    main()
