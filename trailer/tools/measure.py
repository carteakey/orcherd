#!/usr/bin/env python3
"""Measure a score take: tempo and beat phase (librosa), percussive share (HPSS), loudness per second, and
the strongest onsets near the planned section starts. usage: measure.py take.wav [take.wav ...]"""
import sys, numpy as np, librosa
SECTIONS = [0, 6, 14, 22, 28, 32, 37]
for f in sys.argv[1:]:
    y, sr = librosa.load(f, sr=22050, mono=True)
    tempo, beats = librosa.beat.beat_track(y=y, sr=sr, units="time")
    h, p = librosa.effects.hpss(y)
    perc = float((p ** 2).sum() / ((h ** 2).sum() + (p ** 2).sum()))
    env = librosa.onset.onset_strength(y=y, sr=sr)
    times = librosa.times_like(env, sr=sr)
    rms = [float(20 * np.log10(np.sqrt(np.mean(y[int(t * sr):int((t + 1) * sr)] ** 2)) + 1e-9)) for t in range(int(len(y) / sr))]
    # beat phase relative to a 0.5 s grid
    ph = np.angle(np.mean(np.exp(2j * np.pi * np.asarray(beats) / 0.5))) / (2 * np.pi) * 0.5
    print(f"== {f}\n tempo {float(np.atleast_1d(tempo)[0]):.2f} BPM, {len(beats)} beats, grid phase {ph * 1000:+.0f} ms, percussive {perc * 100:.1f}%, mean onset {env.mean():.2f}")
    print(" first beats:", [round(b, 2) for b in beats[:10]])
    print(" dB/s:", " ".join(f"{r:.0f}" for r in rms))
    for s in SECTIONS[1:-1]:
        m = (times > s - 0.4) & (times < s + 0.4)
        i = np.argmax(env[m]); print(f"  section {s:>2}s: strongest onset at {times[m][i]:.3f} (strength {env[m][i]:.1f}, mean {env.mean():.1f})")
    tail = y[int(32 * sr):]; print(f" tail: last sound above -40 dB at {32 + np.flatnonzero(np.abs(tail) > 0.01).max() / sr if np.any(np.abs(tail) > 0.01) else 32:.2f}s")
