# How the primitives fit together

orcherd has a small set of records. Everything a team does is a change to one of them, made in a
single SQLite transaction that also writes the inbox items it causes, an audit row, and a receipt.

```text
Team ─┬─ Seat ────────── a named member: role, agent, model, worktree, terminal address
      │    └─ Dispatch ─ one attempt of a Task on a Seat
      ├─ Task ────────── a unit of work: spec, deps, assignee, reviewer, status
      ├─ Gate ────────── a decision someone is waiting on (question, approval, escalation)
      ├─ Inbox item ──── what a seat has to read: assignment, question, verdict, notice…
      ├─ Bulletin post ─ team-wide context, handoffs, AUTHORIZED: push
      └─ Finding ─────── durable evidence with a confidence level
```

## One task, end to end

1. The supervisor creates a [task](task.md) and assigns it. orcherd records a
   [dispatch](dispatch.md) and writes the brief to the worker [seat](seat.md)'s inbox.
2. `orcherd daemon` sees the unread item and rings the seat's terminal with a one-line
   [doorbell](inbox-and-doorbell.md), but only once the seat's turn is over.
3. The worker runs `orcherd inbox`, works in its [worktree](worktrees.md), and either asks a
   question (a [gate](gates.md)) or hands in with `orcherd done`.
4. If the task has a reviewer, it moves to `review` and the reviewer is rung. The reviewer can't be
   the builder ([blind review](review.md)). `pass` completes it; `fix` sends it back.
5. The supervisor [lands](land.md) the reviewed commit: gates run in a throwaway worktree, main is
   fast-forwarded and pushed, and dependent tasks become ready.

## Design laws

These hold everywhere, and the pages that follow explain how:

- **Single transaction per mutation.** Record, inbox items, audit row and receipt commit together or
  not at all. See [receipts](receipts.md).
- **Doorbells carry no payload.** orcherd never pastes prompts or user text into a terminal. All
  content lives in the inbox.
- **Reviewer blindness.** A task's reviewer seat never equals its assignee seat.
- **File-first input.** Every brief, message and report can be passed as a file
  (`--spec-file`, `--body-file`, `--result-file`), so nothing breaks on shell quoting.
- **Primitives, not features.** orcherd keeps orchestration primitives in core and leaves
  harness-specific quirks out of Rust—relying on `herdr-core` status/screen excerpts, declarative
  `[agents.<id>]` profiles, and optional lifecycle hooks instead of hardcoded vendor rules.
