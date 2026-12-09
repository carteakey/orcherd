# orcherd trailer: direction sheet

36 s, 1920×1080, 60 fps. A fast, kinetic launch cut: real terminal panes, big words, jokes landed by timing.

**Two clocks.** The shot list below is in the scene's own clock (0–34 s). The film plays scene 6.0–26.0 10% slower
(review round 2: more hold on the features), so film time = scene time up to 6.0, `6 + (t − 6) × 1.1` from 6.0 to
26.0, and scene time + 2 after it. `scene.html` (`toFilm`/`toScene`) and `tools/mix.py` (`film`) share the map; the
score is tempo-stretched over the same span (ffmpeg `atempo`, pitch kept), so every beat still lands a frame after its cut.
Every frame is a pure function of time (`window.__seek(t)` in `scene.html`); `build.mjs` renders it with
headless Chromium and ffmpeg, `tools/mix.py` mixes the score with sound effects placed by the same schedule.

## Audience and promise

Developers who already run two or more coding agents in terminals and spend their day alt-tabbing between
them. The film promises one thing: **orcherd runs your agents as a team** (a supervisor, workers in their own
worktrees, a separate reviewer), nobody polls, and the state lives in SQLite. It must work muted: the big words
carry the story, the terminals are proof.

## What may not change

- **Real strings only.** Every command, receipt, doorbell line, error and status block is what orcherd 0.2.0
  prints. They were captured from a scratch store (`ORCHERD_DB_PATH=… orcherd init / task create / done /
  verdict / land / status`) and from `crates/` (the doorbell is `orcherd-core/src/store.rs`, the blindness
  error `orcherd-core/src/error.rs`, the blocked escalation's subject `orcherd-core/src/apply/daemon.rs`, the spawn/land receipts `orcherd-cli/src/output.rs`).
  The gate is `cargo test` (41.3 s) where the scratch run used `true`.
- **Less technical text** (review round 2). Lines are trimmed, never reworded: trailing fields go
  (`(unblocked: [])`, `(escalated=false, …)`, the land receipt's SHA and bulletin, status's `address=`/`unread=`),
  inbox headers (`--- [seq n] inb-… ---`) are dropped, ids are cut with an ellipsis (`task-7240…`), and the doorbell's
  middle is elided and its tail (`, then follow its Next line`) dropped (`[Orcherd] You have 1 unread item(s) … Run: orcherd inbox`). No SHA labels under the commit dots.
- **The mess (0–6 s) is not orcherd.** Its agent chatter is generic, written for the film, and imitates no
  harness's UI. Tab labels are the harness names orcherd supports.
- No invented features: nothing on screen claims more than the README and SPEC do.
- Seats are `super`, `worker1`–`worker3` and `reviewer`, created with `orcherd init` (no template: `Seats (0)`) then
  `orcherd spawn --seat <name> --role <role> --agent <agent>` (workers `--agent antigravity --worktree new-child`).
  The film no longer uses any template's default names; the reviewer seat is `reviewer` (orcherd PR #44 renamed review-crew's `vicesuper`), so its card and pane header show the role once. Captured in a scratch store on 2026-12-09.
- Say *reviewer* or *separate reviewer*, not *blind reviewer*: two seats can run the same model. The refusal keeps
  the literal "reviewer blindness invariant" because that is the error text.

## Palette (one accent: prompt mint)

| token | hex | use |
|---|---|---|
| ink | `#17142A` | background (logo's tile) |
| ink-2 | `#2C2548` | cards, tabs, pane headers (logo's head) |
| ink-3 | `#0F0D1E` | terminal body, the crash black |
| line | `#3A3260` | borders |
| leg | `#433A6B` | dim strokes (logo's legs) |
| cream | `#F5F1E8` | text on ink; title and end-card background (logo's wool) |
| mute | `#A49DC4` | secondary text on ink |
| mute-cream | `#6E6890` | secondary text on cream |
| mint | `#7CF0B0` | **the accent**: the prompt, `working`, the doorbell, `pass`, `landed`, the last word |
| mint-dark | `#1F8A55` | mint on cream (site's link colour) |
| err | `#F2777A` | terminal red: only `orcherd error:` and the stamp. Not an accent: it appears in one shot |

## Type (all SIL Open Font License, bundled in `fonts/`)

- Display: Fredoka 600, tracking −0.02 em. 220 px (wordmark), 150–200 px (single words), 104–120 px (lines).
- Labels: Silkscreen 400, 20–26 px, tracking 0.1 em, lowercase in pane headers, uppercase as kickers.
- Terminal: JetBrains Mono 500, 22–26 px by shot, line-height 1.45, wraps like a terminal (break anywhere).

## Motion

- Easing: reveals ease-out-expo `0.16,1,0.3,1`; entrances ease-out-quint `0.22,1,0.36,1`; exits ease-in-expo.
- Springs (closed form): word slams ζ 0.5, ω 22; cards ζ 0.55, ω 18. Position and scale may bounce; opacity never.
- Beat grid: 120 BPM, 30 frames a beat. The score (ElevenLabs `music_v2_5`, plan `music/plan.json`, seed 22) put its
  drop at 8.0 s, not the planned 6.0, so `tools/mix.py` trims its first 2 s: the drop lands on the title (6.0), the
  final chord on the end card (30.0). The take has no break, so the mix tape-stops the score into the crash (26.0)
  and brings it back on the beat at 27.0.
- Typing: 40–100 chars/s (fast, legible as typing, not as reading); output lines print 40 ms apart.
- Words hold at least 0.5 s; a line that must be read holds 0.3 s per word.
- One hero move per shot. A pane in focus has a mint border; the other dims to 55%.
- Signature transition (twice, nowhere else): 8×8 Bayer pixel dissolve to cream, 24 px blocks, 15 frames.
- The crash: a CRT collapse (scale-y to a line, then x to a dot), 15 frames. Once.

## Shot list

| t (s) | shot | hero move |
|---|---|---|
| 0.0–5.75 | **The mess.** Five agent tabs; the active one flips on the beat, then every half beat; `⌘ tab`, `⌘ V` keycaps. Words: *5 agents. / 1 of you. / alt-tab. / paste. / alt-tab. / paste.* At 4.0 the `agy` tab: a sign-in box, idle for an hour: *still waiting on a sign-in.* | the tab flip |
| 5.75–6.0 | dissolve to cream | |
| 6.0–8.0 | **Title** on the drop: the logo slams, `orcherd` wipes in, *your coding agents, run as a team.* | logo slam |
| 8.0–9.75 | **`orcherd init`** then `orcherd spawn --seat worker1 …` typed into `super`; their real receipts, trimmed | typing |
| 9.75–12.0 | **The team.** Seat cards pop on the beat: super; worker1–3 (`--worktree new-child`); reviewer. Words: *a supervisor. / workers, own worktrees. / a separate reviewer. / one board.* The task card (the real `task create` receipt) drops in | cards pop |
| 12.0–16.5 | **Nobody polls.** worker1 (working) runs `cargo test`, `orcherd done`, goes idle; only then the bell drops on reviewer and the real doorbell line lands (14.75); reviewer reads `orcherd inbox`. Words: *nobody polls. / one doorbell, between turns.* | the doorbell |
| 16.5–22.0 | **Separate review.** worker1 tries `orcherd verdict … --verdict pass` on its own task: the real refusal (17.6), the pane shakes, a stamp: *nice try.* reviewer: `--verdict fix` (*fix.*); worker1's doorbell, inbox (`Verdict FIX (round 1)`), `done`; reviewer's doorbell, `--verdict pass` (*pass.* at 21.5) | the stamp |
| 22.0–26.0 | **Land.** `orcherd land … --sha d4fd05c`, `Landed task-7240… -> main` and the `[PASS]` gate; the git graph: `main` slides onto the new commit (23.6). Words: *land it. / main fast-forwards.* Then the payoff for the mess's stuck sign-in: a doorbell and `orcherd inbox` shows `Subject: Seat 'worker2' is blocked (blocked)` (worker2 runs antigravity, the `agy` tab); *stuck on a sign-in? escalated.* | the main tag slides |
| 26.0–26.25 | CRT collapse to black; the score tape-stops | |
| 26.25–29.75 | **Crash.** *crash.* / *it's all in SQLite.* (`store.sqlite3`); `orcherd status` in a restarted supervisor pane: the roster and board intact, a second task in progress; *the team carries on.* | the status block |
| 29.75–30.0 | dissolve to cream | |
| 30.0–34.0 | **End card** on the final chord: logo, wordmark, `brew install carteakey/tap/orcherd`, carteakey.github.io/orcherd, github.com/carteakey/orcherd. Holds 4 s | hold |

Cut-downs: the README loop is scene 16.5–22.0, film 17.55–23.6 (the self-review refusal, ends on *pass.*); the square cut is the master on an
ink square with the wordmark above and the install line below.

## Banned (named, extended after each render)

Glow, bloom, lens flares, any gradient, blurred shadows (hard: 0 8–12 px, no blur), decorative particles,
everything fading in at once, fade-and-slide-up on every element, text that moves while it's read, macOS
traffic-light dots, fake IDE chrome, invented commands or flags, more than 3 flashes a second, sarcasm about any
named agent harness (the joke is on the self-review, not on a vendor), corporate words (*seamless*, *unlock*,
*supercharge*, *AI-powered*).
