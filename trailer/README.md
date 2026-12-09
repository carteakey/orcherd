# orcherd trailer

A 36-second launch cut, made in code, modelled on sortling's trailer: `scene.html` draws every frame as a pure
function of time (`window.__seek(t)`), headless Chromium renders it, ffmpeg encodes it, and `tools/mix.py` mixes a
generated score with sound effects synthesised from the scene's own event list. The look, the rules and the
timings are in [direction.md](direction.md).

Every orcherd command, receipt, doorbell line and error on screen is what orcherd 0.2.0 prints; direction.md says
where each came from and which values were filled in.

`build.mjs` serves the repository root, so the scene's `/assets/logo.svg` resolves (set `ORCHERD_REPO` if the
trailer is checked out elsewhere). The tooling is borrowed from `~/repos/k-squared` (Playwright, the Python venv
with numpy, scipy, soundfile, pyloudnorm and librosa), found through `K2`.

## Rebuild

```bash
node build.mjs --at 0.3,4.8,7.75,12.6,19.2,23.4,26.5,30.8,35.5   # stills to look at -> build/stills/
node build.mjs                              # frames -> build/video.mp4 (5 workers, ~3 min) and build/sfx.json
~/repos/k-squared/.venv/bin/python tools/mix.py --stems   # score + effects -> build/mix.wav (-14 LUFS)
node build.mjs --mux                        # -> build/orcherd-trailer.mp4 (silent copy if there is no mix.wav)
node build.mjs --extras                     # square cut, README loop, poster, social preview (from the master)
```

Open `scene.html` through any static server at the repo root (`/trailer/scene.html`) to scrub it live;
`?t=19.2` jumps to a moment (film time; see direction.md's two clocks), `?site=example.org` swaps the end card's site (default orcherd.xyz, the docs domain since 2026-12-09; it may not resolve yet).

## Outputs (`build/`, not committed)

| file | what |
|---|---|
| `orcherd-trailer.mp4` | the master: 1920×1080, 60 fps, 36.0 s, −14 LUFS |
| `orcherd-trailer-square.mp4` | 1080×1080 for X and Reddit feeds: the master on an ink square, wordmark above, install line below |
| `readme-loop.mp4` / `.gif` | the self-review refusal (17.55–23.6 s), 960 px MP4 / 720 px GIF, silent |
| `poster.png`, `social-preview.png` | the title frame (1920×1080) and the end card cropped to GitHub's 1280×640 |

## Generated material

- **Score:** `music/eleven-s22.flac`, from `tools/music.py` (ElevenLabs Music, `music_v2_5`), plan `music/plan.json`,
  seed 22; the key comes from `--env ~/repos/k-squared/.env` and is never printed. It put its drop at 8.0 s
  (`tools/measure.py`), so the mix trims 2 s. It then slows its 6.0–26.0 s by 10% (ffmpeg `atempo`, pitch kept) to
  match the picture's slowed feature section, which makes the film 36 s; `mix.py` prints how far the stretched beats sit
  from the film's grid (−6 ms on the current take).
  **Licence:** Kartikey confirmed on 2026-12-09 that the ElevenLabs plan allows public and commercial use of the
  score, so the rendered trailer and its cut-downs can be posted. Whether the FLAC itself goes back into git is the
  supervisor's call; until then it stays on disk only (`music/*.flac` is gitignored). To rebuild elsewhere, copy it in,
  or regenerate with `tools/music.py --seed 22 --env …` (a new take, so re-measure and re-check the cut).
- **Fonts** in `fonts/`: Fredoka, Silkscreen, JetBrains Mono, all SIL Open Font License 1.1, from Google Fonts (copied
  from sortling's trailer); each one's licence is beside it (`OFL-*.txt`, from google/fonts).
- **Strings:** captured from a scratch store (`ORCHERD_DB_PATH=/tmp/x.db orcherd init …`, `spawn --no-launch`, `task create`,
  `done --as`, `verdict --as`, `land --no-push`, `status`) and from `crates/`, then trimmed for the screen (direction.md).
