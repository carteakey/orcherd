# Changelog

## v0.3.2 (2026-12-15)

Trustworthy review and landing enforcement, unified task lifecycle guards, declarative agent process matching, and collision-free multi-team terminal names.

Store schema: v8 → v10 (additive migration on open: adds `tasks.submitted_by`, `task_submissions`, and `tasks.approved_commit_sha`). Existing stores upgrade automatically on first open; legacy `PASS` tasks lacking `approved_commit_sha` fail closed at `orcherd land` time until reopened and re-reviewed with a commit SHA.

### Security & Workflow Enforcement

- **Submitter identity & designated reviewer enforcement (#81):** `orcherd done` rejects non-assigned callers on assigned tasks and records `submitted_by` plus per-round `task_submissions`; `orcherd verdict` enforces the designated `reviewer_seat` (fail-closed) and blocks self-review by any current-round submitter even after ownership reassignment.
- **Commit-SHA-bound approvals & fail-closed `.orcherd.toml` (#82):** `orcherd done` resolves `commit_sha`/`branch` from `--commit`, `--branch`, or worktree `HEAD`, `orcherd verdict --verdict pass [--commit <sha>]` binds `approved_commit_sha`, and `orcherd land` verifies the requested commit matches `approved_commit_sha` (recording both reviewed and landed SHAs on `--rebase`) and fails closed on unreadable, unparseable, or invalid `.orcherd.toml` before touching any Git ref.
- **Unified dependency guards & explicit reopening (#83):** `spawn --task`, `retry` (`--retry-of`), `task claim`, and `task update --status ready|assigned|in_progress` all enforce prerequisite completion atomically; `task update --status` refuses finished tasks (`completed`/`failed`/`cancelled`) while keeping priority-only edits intact, routing revivals through `task reopen`.

### Fixes & Improvements

- **Declarative agent process matching (#79, #84):** `orcherd-hc` and `orcherd daemon` now prefer `herdr-core`'s structured OSC 7501 `status.app` and support declarative `[agents.<id>].process_globs` (plus configured `argv[0]`) in `.orcherd.toml`, fixing false exit detection for wrapper binaries like `vibe-rs` while still detecting real exit-to-shell transitions.
- **Team-namespaced `hc` terminal names (#80, #84):** `orcherd spawn` derives deterministic, 32-char-bounded `<team_slug>-<6hex>-<seat>` terminal names so simultaneous teams on the same host never collide on shared seat names.
- **Bundled skills lockstep:** updated `skills/orcherd/*` for review/landing enforcement, explicit `task reopen`, declarative `process_globs`, fail-closed `.orcherd.toml`, and builder/writer separation.

## v0.3.1 (2026-12-10)

Leaner receipts, smoother seat lifecycle, Muse Code & `pi` harness support, and a clear harness boundary.

Store schema: unchanged (v8). A v0.3.0 binary and a v0.3.1 binary can share a store.

### Fixes & Improvements

- Default `--json` receipts omit full task `spec` and `result` bodies (`spec_bytes` / `result_bytes` remain), with global `--full` to opt in and `task show --json` kept full (#31, #58).
- `orcherd spawn` without `--task` / `--spec-file` now starts an unbound seat that already has a standing brief or unread inbox items without creating a dummy task (#56, #62).
- Supervisor seats are exempt from `max_warm_turns` `[RECYCLE]` tagging and recycling (#57, #61).
- Added Muse Code (`muse` / `muse-bin-*`) and `pi` harness support (identity matching, launch/resume flags, and startup model verification) and serialized SQLite WAL/schema initialization when multiple processes open a fresh store concurrently.
- Documented the **Primitives, not features** harness boundary (`AGENTS.md`, `SPEC.md §1.1`, docs site) along with comparison and launch trailer site pages (#53, #54).

## v0.3.0 (2026-12-09)

Fixes for the three bugs a new team hits first, an agent-first getting started, and CI.

Store schema: unchanged (v8). A v0.2.x binary and a v0.3.0 binary can share a store.

### Fixes

- Spawning seats in parallel no longer fails with `database is locked`. Every mutation now takes the
  store's write lock up front and waits for it, instead of failing when two writers collide (#28).
- `orcherd spawn --seat <reviewer> --task <task>` restarts a task's reviewer without creating a
  duplicate review task. If the task is in review, it re-sends the review request; before that, it
  refuses and explains that `done` wakes the reviewer (#43).
- `orcherd seat rebind` detects the agent running in the new terminal and records it, so the daemon
  wakes the seat again when the agent changed. `--agent <name>` sets it explicitly (#30).

### Changes

- The `review-crew` template's seats have plainer names: the builders are `worker1`, `worker2` and
  `worker3` (were `zcode1-3`, which read as ZCode seats though they default to Antigravity), and the
  reviewer is `reviewer` (was `vicesuper`). Existing teams keep their seat names.
- Getting started is agent-first: install, run `orcherd skills install` once, then ask your agent to
  run a team. The Homebrew caveats now mention `orcherd skills install`, since a formula can't write
  to `~/.claude` or `~/.agents`. The step-by-step commands stay in the quickstart.
- Antigravity and ZCode seats are marked experimental; Claude Code and Codex are recommended.
- The README and quickstart list herdr-core as a prerequisite, with its install command.
- Docs live at <https://orcherd.xyz>.
- CI runs clippy and the tests on every pull request and push to `main`.

## v0.2.1 (2026-12-08)

Packaging, plus one fix so Homebrew upgrades work.

- Prebuilt binaries for macOS (Apple silicon and Intel) and Linux (x86_64 and arm64) on every
  release, with SHA-256 checksums.
- Homebrew: `brew install carteakey/tap/orcherd`.
- The repository now ships the Apache-2.0 `LICENSE` text that `Cargo.toml` already declared.
- Docs site: the landing page is titled Introduction.
- Under Homebrew, the daemon and new seats use the stable `<prefix>/opt/orcherd/bin/orcherd` path
  instead of the versioned Cellar path, so the daemon still picks up an upgrade and seats don't call
  a binary that `brew cleanup` deleted.

## v0.2.0 (2026-12-08)

The first release after real night-shift runs. Most of it makes unattended teams keep moving
without a human watching: seats that report back reliably, landing in one step, and clear
escalations when something stalls.

Store schema: v8 (from v1). Migrations run on first open. A v0.1.0 binary refuses a v0.2.0 store, so update
every machine together.

### Supervising and landing

- `orcherd land <task> --sha <commit> [--rebase] [--gate <cmd>]`: gates in a throwaway worktree,
  fast-forwards main and pushes, completes the task and posts to the bulletin, in one idempotent
  step (#5).
- Per-task time and token budgets with a stop rule in the brief, and overrun alerts (#4).
- Task priorities `P0`–`P3` and a per-seat work-in-progress limit (#3).
- Live default reads (open tasks, unread posts) and non-destructive archiving, with optional
  daemon retention (#2).
- `task reopen` for another round on finished work; standing briefs with `seat brief`.
- Single-seat `seat pause` / `seat resume` (#19).
- `orcherd send` prints the team it resolved; `seat register` for remote peers that receive
  doorbells (#21).
- Opt-in supervisor prompt-cache keepalive (#15).

### Keeping seats moving

- The daemon nudges a seat that went idle mid-task without reporting, escalates it if it stays
  silent (`unreported_idle`), and watches active dispatches for a frozen screen (#16).
- Escalations for seats stuck `working` with an unchanged screen, and for seats that refuse their
  doorbell for over a minute.
- Doorbells skip stopped and dead seats (#14).
- `orcherd status` shows each seat's live turn count; `max_warm_turns` recycles long-running seats
  instead of reusing a drifted session (#20).
- Every inbox read ends with a `Next` line naming the command to run, so a seat on any agent can
  finish the protocol without the skill loaded; the doorbell points at it (#33).

### Starting seats safely

- Spawn preflight for permission, folder-trust and startup dialogs, with a screen excerpt in
  `blocked` escalations, and an opt-in safe command profile (#6).
- `spawn --model` checks the model on the agent's startup screen and fails loudly on a mismatch;
  `orcherd preflight` compares the agent binary herdr-core runs with your shell's.
- New worktrees start from a newer upstream without moving your local ref, and local Antigravity
  seats inherit the repo's folder trust.
- A seat keeps its worktree when `spawn` omits `--worktree`.

### Herdr app

- One Herdr space per team; local seats nest under their team's supervisor in the Agents list
  (`--no-parent` keeps one flat) (#22).
- The board mod: a wide two-column board with a live markdown bulletin, every team's live agents,
  and independent scrolling.

### Fixes

- `done`, `verdict` and `ask` are refused on finished tasks; `verdict` requires `review`; `done`
  refuses while supervisor messages are unread (#17, #18).
- Reviewer blindness is enforced in `done` as well as at assignment.
- `--request-id` receipts are scoped per team; replayed spawns don't relaunch.
- The daemon reconnects to herdr-core with backoff and restarts dropped SSH tunnels.
- `--json` errors are JSON; `team not found` names the store that has the team.

### Docs

- A documentation site for the primitives, built from `site/` with mdBook.
- The bundled skill gains unattended-run field notes and a section asking agents to file what gets
  in their way as `agent-feedback` issues.

## v0.1.0 (2026-11-25)

First tagged version: teams, seats, tasks with dependencies and blind review, gates, the bulletin,
payload-free doorbells over herdr-core, worktrees, remote machines, and the Herdr app board.
