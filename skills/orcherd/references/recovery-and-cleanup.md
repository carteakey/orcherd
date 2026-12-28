# Recovery, blocked dialogs, circuit breaker, and teardown

Act only on observed proof from `herdr-core` and the Orcherd store. Silence or a slow turn never proves a worker exited.

## Missing supervisor terminal

If `orcherd status` warns about a supervisor doorbell (`stale_target` in JSON), check `hc ls` for the intended supervisor session and its agent. Confirm the team and workspace before running `orcherd seat rebind <seat> --terminal <id> --agent <agent>`. Include `--on <machine>` for a remote terminal. Never pick a shell or another team's agent just because it is idle.

Rebinding preserves unread items. Run `orcherd inbox` from the replacement supervisor to read them, then check `orcherd status` again. If the original session is still correct, restoring it lets the daemon retry automatically.

## Three worker endings: settled, ended, and destroyed

Keep **Task outcome**, **Dispatch state**, and **terminal process liveness** separate:

1. **Settled (Task & Dispatch outcome)**:
   - `ORCHERD done` settles the Dispatch (`settled_succeeded` or `settled_failed`) and moves the Task to `completed`, `review`, or `failed`. A worker's reported failure (`--outcome failed`) is a real conclusion—never mark it `completed`.
2. **Ended (warm idle terminal)**:
   - By default (`--keep-open`, the default for named seats), the seat's terminal stays open and idle after `done` so the next task or follow-up `send` reuses the warm signed-in agent session immediately.
3. **Destroyed (terminal process proven gone)**:
   - Confirmed by `herdr-core` reporting `TerminalState::Finished` (`stop_reason = exited`) or a confirmed `ORCHERD seat stop`.

## Handling `escalation` wakes

When `orcherd daemon` wakes the supervisor with an `escalation` item in `inbox`, inspect `stop_reason`:

### 1. `stop_reason: blocked` (Interactive Auth or Permission Dialog)
`herdr-core` reported `StatusState::Blocked` (or refused a doorbell send with `blocked`).
- Run `ORCHERD seat show <seat>` and `ORCHERD seat read <seat> --lines 30`.
- **Auth screen (`kind: auth` or sign-in prompt)**: Tell the user which terminal needs sign-in (`<seat>` at terminal `<address>`). Never spawn a second worker of the same agent CLI while auth is expired—it will block at the exact same screen. Once the user signs in, the terminal returns to `idle` and `orcherd daemon` automatically delivers the waiting doorbell.
- **Permission prompt (`kind: permission`)**: Either ask the user to approve in the terminal or relaunch the seat with its harness's non-interactive flag if authorized by the project rules.

### 2. `stop_reason: exited` (Process Exit Confirmed)
The terminal exited before the worker called `ORCHERD done`.
- Inspect the last output with `ORCHERD seat read <seat> --lines 50`.
- Retry the same Task on the seat with `--retry-of <dispatch_id>` (and `--resume` to keep its conversation history):
  ```text
  ORCHERD spawn --seat <seat> --task <task_id> --retry-of <dispatch_id> --resume --json
  ```

### 3. `stop_reason: lost` or `unverifiable` (Remote Disconnect or Core Gap)
- Inspect `ORCHERD seat show <seat>`. The remote agent process may still be running even if the SSH connection dropped.
- Do not launch a duplicate worker on the same worktree while liveness is `unverifiable`; wait for `herdr-core` to reconnect or report the uncertainty to the user.

## The three-strike circuit breaker

After **3 consecutive dispatch failures** in one `--retry-of` chain (excluding a worker's own explicit `done --outcome failed`), the Dispatch enters `circuit_broken` and the Task is marked `failed`:
- Stop automatic retries and report the failure and last terminal output to the user.
- Never route around a tripped circuit breaker by creating a duplicate Task ID.
- Only when the user explicitly asks to reopen the task, run:
  ```text
  ORCHERD task reopen <task_id> --spec-file <followup.md>
  ORCHERD spawn --seat <seat> --task <task_id> --resume --json
  ```

## Spawn `model_mismatch` and `orcherd preflight`

When `ORCHERD spawn --model <id>` launches a cold seat whose startup screen names the active model (for example `agy`), Orcherd checks the first screen (bounded to ~20 s) before binding the seat:
- **Match**: recorded as `model_check.status = "verified"`.
- **Mismatch**: stops the mismatched terminal, exits `1` with `failed_stage: "model_mismatch"`, includes the observed screen line in `next`, and leaves the seat unbound so the wrong model never runs the task. Run `ORCHERD preflight --agent <id>` (add `--on <machine>` for remote seats) to compare the binary path and `--version` in `herdr-core`'s `PATH` against your shell, fix any stale binary or `.orcherd.toml` `[agents.<id>].argv` override, and retry.
- **No recognisable model line**: recorded as `model_check.status = "unverified"` without failing the spawn.

## Unattended-run gotchas (field notes)

Things that silently stall seats when nobody is watching. Settle the human-only ones while the owner is present.

- **agy folder trust is exact-path.** A trusted parent (`~/repos`, even `/`) in `~/.gemini/antigravity-cli/settings.json` `trustedWorkspaces` does not cover a new worktree. `orcherd spawn --worktree new-child`/`new-top-level` copies the parent repo's trust into the worktree; `--worktree path:<dir>` does not, so an agy seat there stops at "Do you trust the contents of this project?". Prefer `new-child`, and make sure each repo root is trusted. Trusting folders is the owner's call: don't answer the prompt or edit the trust list from an agent.
- **agy needs the repo's `.git` and permission to run `orcherd`.** In a worktree, agy's sandbox can't read the main repo's git metadata: add `--add-dir <repo>/.git` to `[agents.antigravity] argv` (one per repo when a team spans repos). agy's auto mode also prompts before `orcherd` commands, which write to the state DB. The owner adds **both** `command(orcherd)` and `command(<abs path>/orcherd)` to `permissions.allow` in agy's `settings.json`: seats call Orcherd both ways and rules match by prefix. A running agy session doesn't reload that file, so do it before the first spawn; a seat started earlier keeps prompting at every `inbox`/`done` until it's restarted (#27).
- **Claude Code first-run dialogs block seats.** On a fresh host, or after an update, claude can open on a folder-trust prompt or a promo ("Try the new fullscreen renderer?"). `hc get <t> --json` shows `status.state: blocked` with `msg: "dialog open"`, and doorbells pasted into it are lost or pick an option. Dismiss promos with `hc keys <t> esc`; folder trust is the owner's.
- **Slow agy start reads as a preflight failure.** If `spawn` fails with `failed_stage: "preflight"` while the screen shows agy at "Signing in…" or an idle prompt, startup was just slow. Start agy yourself in the worktree it created (`hc run --bg --outlive-parent --no-notify --name <seat> --cwd <worktree> <argv> --model <id>`; without those two flags the seat ends when your terminal does and herdr-core types notes about it into your prompt), wait for its prompt, then `orcherd seat rebind <seat> --terminal <id>` (it records the agent it finds running there, so the daemon can ring the seat) and `orcherd task assign <task> --to <seat>`.
- **Hand-started terminals are invisible in herdr.** herdr's sidebar lists only terminals with a `herdr.space` label. `orcherd spawn` sets `orcherd-team-<id>`; anything you `hc run` yourself (a supervisor, a rebound seat) needs `--label herdr.space=orcherd-team-<id>` (or `hc label <t> herdr.space=...` afterwards).
- **Moving a seat to another repo:** `orcherd seat stop <seat>` first, then spawn it with the new worktree; a warm seat otherwise keeps its old cwd.
- **Never type into a working seat's terminal** (`hc send`, `hc keys`): an Esc meant for a dialog interrupts the agent's turn. Steer seats with `orcherd send`; use keys only on a terminal whose status is `blocked`/`dialog open`.
- **Helpers started over `hc exec --on <m>` die with it.** `orcherd daemon start` or `caffeinate` launched through a one-shot `hc exec` session end when that session does. Start them from a kept terminal on that machine (`hc run --bg --keep`) or from the supervisor's own terminal, and check `orcherd daemon status` on every supervisor wake.

## Explicit stop, abandon, and release

- `ORCHERD seat stop <seat|dispatch_id>`: Stops the supervised agent terminal via `herdr-core` and settles the active dispatch. If exit cannot be confirmed, it exits 1 with `stop_unknown`.
- `ORCHERD seat abandon <dispatch_id>`: Fences an uncertain dispatch so the Task can be reassigned on another worktree while retaining the possibly-live terminal for inspection.
- `ORCHERD seat release <dispatch_id>`: Closes a settled worker's terminal when `--keep-open` is no longer needed.
