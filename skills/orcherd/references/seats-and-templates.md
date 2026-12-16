# Persistent seats, warm reuse, templates, and A/B workflows

## Why persistent seats exist

Unlike ephemeral subagents that vanish after one task, an Orcherd **Seat** (`--seat <name>`) is a persistent identity and warm terminal on `herdr-core`:

1. **Keeps OAuth and CLI sessions warm**: Harnesses like Antigravity (`agy`), Claude Code, and ZCode hold active credentials and repo caches in memory. Spawning a fresh OS process an hour later can hit expired OAuth refresh tokens (`start_blocked`), whereas sending a new task or follow-up to an already-running warm seat continues smoothly in the same signed-in session.
2. **Preserves role and review memory**: A seat like `reviewer` or `gauntlet` retains its standing brief, role constraints, and audit trail across the entire run. Set the brief with `ORCHERD seat brief <seat> --brief-file <brief.md>`; it is delivered at once and again on every fresh launch.
3. **Survives reboots via `--resume`**: Each seat stores its `resume_session` and `worktree_path`. After a machine reboot, `ORCHERD spawn --seat <name> --resume` restarts the harness with its resume flag (`--resume`, `--continue` / `--session` for `pi`, `resume --last` / `resume <id>` for `muse`) in its existing worktree and rebinds its `herdr-core` terminal address without losing task assignments or inbox items.

## Built-in team templates

Initialize a roster in one command with `ORCHERD init --name <team> --template <template>`:

| Template | Seats Created | Best For |
| --- | --- | --- |
| `review-crew` | `super` (supervisor), `reviewer` (reviewer), `planner` (planner), `worker1..3` (workers) | Software engineering repositories with full-diff review gates and parallel worktree feature branches. |
| `studio-crew` | `director` (supervisor), `builder-a` & `builder-b` (workers), `gauntlet` (blind reviewer), `viewer-value` (reviewer) | Creative, media, or A/B implementation workflows where two builders produce intentional variants and blind reviewers grade them. |
| `small` | `super` (supervisor), `w1..w3` (workers) | General parallel task execution without a separate reviewer seat. |

You can also configure team defaults, `bootstrap_symlinks`, and per-agent launch `argv` overrides in `.orcherd.toml` at the repository root:

```toml
[team]
name = "ksquared"
template = "studio-crew"
bootstrap_symlinks = [
  ".env",
  ".venv",
  "node_modules",
  "formats/gta6/.venv",
  "formats/gta6/work",
]
# Optional: warm-seat turn ceiling (0 or omitted = off). `ORCHERD status` shows live turn
# counts and flags seats at or past `max_warm_turns` with `[RECYCLE]`; `ORCHERD spawn --task`
# recycles idle seats past the ceiling fresh instead of warm-reusing a drifted session.
# Supervisor seats are exempt: they live for the whole session, so they never get `[RECYCLE]`
# and are never recycled.
max_warm_turns = 12

# Optional: override a harness's base binary and flags; --model and resume flags still append.
[agents.antigravity]
argv = ["agy", "--dangerously-skip-permissions"]

# Any other CLI can be configured declaratively without hardcoded harness support.
# Orcherd prefers `herdr-core`'s OSC 7501 `status.app`; add optional `process_globs`
# (ASCII case-insensitive `*`/`?` globs) when a CLI execs a differently named binary:
# [agents.vibe]
# argv = ["vibe", "--auto-approve"]
# process_globs = ["vibe", "vibe-*"]

# Note: `.orcherd.toml` fails closed on read, TOML parse, or validation errors (empty `argv`
# or empty `process_globs` entries). Defaults apply only when `.orcherd.toml` is absent.

# Optional: render a safe command allowlist into each local seat's worktree on spawn
# (allows `orcherd` + repo-local read/build/test + task `--gate` commands; keeps
# network writes, installs, and destructive git blocked/prompting).
[permissions]
profile = "safe"
allow = ["uv run", "pytest"]
deny = []
```

On cold spawn, `orcherd` also runs a startup preflight check: if the harness hits a folder-trust or permission dialog (`blocked` or visible trust/approval prompt), `spawn` kills the blocked terminal, cleans up the dispatch, and exits 1 with `failed_stage: "preflight"` and the prompt text from the screen. When a running seat blocks later, `orcherd daemon` includes the last screen lines in the supervisor's `blocked` escalation.

## Intentional A/B variants and cross-pollination (`studio-crew`)

When running two builders in parallel on two intentional variants of the same deliverable (`builder-a` and `builder-b`, each in its own `--worktree new-child`):

1. **Distinct briefs**: Give `builder-a` and `builder-b` different `--spec-file` briefs so the variants differ by design intent rather than chance.
2. **Cross-pollinate between rounds**: After Round 1 reviews, the supervisor (`director`) sends each builder a concise `"From the other variant"` note via `ORCHERD send --to builder-a --subject "From Cut B" --body-file notes/from-b.md` naming specific fixes or techniques to borrow while keeping its own brief's intent.
3. **Keep reviewers strictly blind**: `gauntlet` and `viewer-value` run read-only in the target variant's worktree (`--worktree path:<variant_worktree>`) and never receive the other variant's notes.
