# Supervisor loop, token economics, DAGs, and tiered review

Pairing one expensive supervisor with cheap or specialized workers saves tokens **only when the supervisor stays thin**. Every file, log, or diff pulled into the supervisor's context is paid on every subsequent turn.

## Thin supervisor loop

- **No polling**: Never run cron sweeps or `seat read` loops. Dispatch work, check the pre-idle invariant, and end your turn—`orcherd daemon` wakes you on doorbells.
- **Act on doorbells**: On every wake, run `ORCHERD inbox`, resolve questions/verdicts/escalations, dispatch newly ready tasks (`ORCHERD task list --ready`), and end your turn.
- **One task per fresh worker context**: Give each task a tight brief (owned files, constraints, exact verification commands, stop rule). Keep seats warm for OAuth reuse, or launch a fresh session when context has grown stale rather than letting a "first slice" sprawl across unrelated issues.
- **Keep prompt cache warm when long work is in flight**: For long-running worker tasks (20–40+ min), configure `[team] supervisor_keepalive_minutes = 12` (or `[seats.<name>] keepalive_minutes = 4` for 5-min caches) in `.orcherd.toml`. The daemon pings only while active dispatches, in-progress/review tasks, or pending gates exist—never when idle or frozen. On a `[Orcherd] keepalive:` ping, check `ORCHERD status` only if the oldest dispatch looks overdue; otherwise acknowledge in one short line.
- **Pre-idle check**: Before ending your turn, confirm every idle worker seat either holds an active dispatch or no `ready` tasks remain.

## Delegate diagnosis (keep heavy reads out of supervisor context)

Do **not** read large source trees, multi-hundred-line build logs, or long terminal scrollbacks directly into the supervisor's context to diagnose a failure.

- Dispatch a cheap worker or planner seat (`--worktree current` for read-only inspection) with a single focused question, the exact file paths or command to inspect, and an expected 5–10 line answer via `ORCHERD done --result-file <path>`.
- Only inspect a pane yourself with `ORCHERD seat read <seat> --lines 40` when a `blocked` or `stalled` escalation arrives and you need to identify the dialog or error line.
- Never write worker code or switch branches in a shared checkout while other seats are active; delegate fixes back to a worker in its own child worktree.

## Separate builders from writers (worker notes & docs)

- Keep builder `--result-file` completion reports terse and strictly factual (optionally linted with `ste-writing`).
- Never recycle a builder seat at the end of a long debugging session to author user-facing PR descriptions, changelogs, release notes, or human docs: style rules drift deep in context and builders repeat scratchpad jargon.
- Instead, dispatch a fresh lightweight seat (or a downstream DAG task `--deps <build_task>`) given only `spec + git diff <base>..<sha> + test receipt`.

## Task DAGs

Break multi-step work into a DAG in the task board so dependent steps unblock automatically as upstream tasks complete:

```text
ORCHERD task create --title "1.1 Scaffold types" --priority P0 --spec-file specs/1.1.md --json
ORCHERD task create --title "1.2 Move wire Op/Reply" --priority P1 --spec-file specs/1.2.md --deps T-01 --reviewer reviewer --json
ORCHERD task create --title "1.3 Move SQLite store" --priority P2 --spec-file specs/1.3.md --deps T-01 --reviewer reviewer --json
ORCHERD task update <task_id> --priority P0 --json
ORCHERD task list --ready --json
```

Tasks carry priorities `P0`–`P3` (default `P2`). `task list` and `status` sort by priority then age, and `status` names `next_ready_task`. Each seat has a default WIP limit of 1 active task (`assigned`/`in_progress`/`blocked`): `task claim` and `task assign` refuse a second active task unless the supervisor passes `--override` (which is recorded in the audit log). `spawn --task`, `retry` (`--retry-of`), `task claim`, and `task update --status ready|assigned|in_progress` all enforce the same prerequisite check and fail atomically while any dependency is not `completed`. Finished tasks (`completed`/`failed`/`cancelled`) cannot change status via `task update --status` (priority-only updates still work); use `ORCHERD task reopen`.

All task-bearing `--json` receipts (`task create|assign|list|claim|update|reopen`, `spawn` including preflight errors, `done`, `verdict`, `land`, `status`, `freeze`, `unfreeze`) omit `spec`/`result` bodies by default (emitting `spec_bytes`/`result_bytes` when present) so supervisor context stays thin. Use `ORCHERD task show <task_id> --json` (or `--full`) when you need the full bodies.

On every supervisor wake:
1. Run `ORCHERD inbox` to process completions, verdicts, questions, and escalations.
2. Run `ORCHERD task list --ready` and assign or `spawn` every newly unblocked task onto an idle worker seat.
3. Run the **pre-idle check**: confirm every idle worker seat either holds an active dispatch or there are no `ready` tasks remaining, then end your turn.

## Tiered review (`super` + `reviewer` / `gauntlet`)

Match review depth to risk so supervisor and reviewer tokens go where bugs hide:

| Surface | Review tier | How to verify |
| --- | --- | --- |
| **High-risk**: storage schema/migrations, wake/doorbell delivery, wire protocols, auth/security, destructive git/FS ops, media cuts requiring blind QA | **Full diff / blind review** (`--reviewer reviewer` or `--reviewer gauntlet`) | Reviewer inspects `git show <sha>` (or a clean worktree at `<sha>`), reproduces the claim, and posts `ORCHERD verdict <task_id> --verdict pass\|fix\|escalate`. |
| **Low-risk**: isolated unit tests, docs, CLI help text, copy edits, pure refactors with unchanged contracts | **Gate + report review** (omit `--reviewer`) | Supervisor verifies green test/lint gates and the structured `--result-file` report (branch, SHA, diffstat, exact commands & pass counts, what was not run, risks). |

Rules for blind review:
1. **Enforced identity & blindness**: Only the assigned seat can submit `done` on an assigned task; Orcherd records `submitted_by` and per-round `task_submissions` and rejects any review assignment or verdict from the assignee or any current-round submitter (even after ownership reassignment). When `reviewer_seat` is set, only that designated reviewer can record a verdict (reassign with `ORCHERD task assign --reviewer <seat>` to change reviewers).
2. **Automatic routing**: When the worker runs `ORCHERD done --result-file ...`, Orcherd records the submitted `commit_sha` (from `--commit`, `--branch`, or worktree `HEAD`), moves the task to `review`, and wakes `reviewer_seat` automatically.
3. **Gate the exact commit SHA, not a dirty tree**: Inspect `git show <sha>` or check out `<sha>` in a clean worktree—never trust report prose alone on high-risk surfaces.
4. **Verdict outcomes**:
   ```text
   ORCHERD verdict <task_id> --verdict pass|fix|escalate --body-file review.md [--commit <sha>]
   ```
   - `fix` clears any prior approval, sends numbered fix notes directly back to the worker seat, copies the supervisor, and increments `review_round` (auto-escalating on round 3). Owner-directed follow-ups after a `pass` go through `ORCHERD task reopen <task_id> --spec-file <path>`, which preserves `review_round`.
   - `pass` binds `approved_commit_sha` to the submitted/verified commit SHA, unblocks dependent DAG tasks, and wakes the supervisor to land or ship.
   - **Negative results count**: When an experiment proves an approach is slower or worse, record the measured numbers in a finding and close the task cleanly instead of spinning extra rounds.

## Commit, push, and landing authority

| Role | Authority |
| --- | --- |
| **Worker** | Works on a task branch or child worktree. Never commits to `main`, pushes to remotes, or opens PRs unless the supervisor posts `--kind authorized` (`AUTHORIZED: push <branch>`). |
| **Reviewer** | Read-only verification in the worker's worktree (`--worktree path:<dir>`) or git ref. Posts `verdict --verdict pass\|fix\|escalate [--commit <sha>]`; never merges. |
| **Supervisor** | Authors briefs, resolves `ask` gates, verifies git ancestry and CI, and lands reviewed commits in one step via `ORCHERD land <task_id> --sha <commit> [--rebase] [--request-id <id>]` (fails closed if `.orcherd.toml` is unreadable/invalid or `--sha` does not match `approved_commit_sha`, runs gates in a throwaway worktree, pushes the verified commit and syncs the local branch when safe, records both reviewed and landed SHAs on rebase, marks the task completed, and posts one bulletin entry). |
| **Human Owner** | Owns release tags, production deploys, external publishing, and `ORCHERD approve` for roster removals or role handoffs. |

### Local landing and checkout conflicts

Use `ORCHERD land <task_id> --sha <commit> --no-push` for a local fast-forward. Unrelated untracked files can stay. Tracked edits, staged changes, or an incoming path that would overwrite an untracked or ignored file block the update. If the base is checked out in another worktree, coordinate with its owner before retrying.

For `failed_stage: fast_forward`, inspect the path in `next` and preserve local work. Rebase only for an ancestry problem. After a successful push, a local sync warning means the remote already has the commit. Resolve the checkout problem locally without repeating the push.

## Durable findings

Whenever a task uncovers an architectural invariant, benchmark result, or root-cause proof that outlives the task, record it as a finding:

```text
ORCHERD finding add --title "hc 7501 probe response path" --task T-04 --confidence verified --evidence-file findings/hc-7501.md
```
