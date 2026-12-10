# How it works

```mermaid
flowchart LR
    subgraph hc["herdr-core terminals (local or ssh)"]
        S[supervisor]
        W[workers]
        R[reviewer]
    end
    S & W & R -- "orcherd inbox / ask / done / verdict" --> DB[(SQLite)]
    D[orcherd daemon] -- "watches" --> DB
    D -- "one-line doorbell, between turns" --> hc
    D -- "escalates blocked or crashed seats" --> S
    UI[Herdr app board] -- "orcherd status --json" --> DB
```

- **Regular terminal panes, no ToS tricks.** Every seat runs the vendor's official CLI in a normal
  terminal pane with your own sign-in—no token proxying, no unofficial wrappers, and no hidden
  background spawns. You can click into any seat's pane and watch or steer it directly.
- **State lives in SQLite, not a window.** Commands open `store.sqlite3` in-process (WAL). Each one
  validates, writes, queues inbox items, and logs an audit row in one transaction. Reads write no
  audit rows. See [receipts](primitives/receipts.md).
- **Doorbells carry no payload.** Briefs and answers sit in the inbox. The daemon only types a fixed
  one-liner between turns (when `hc` reports the agent idle or done), so nothing gets truncated or
  typed into a busy prompt. A seat that won't take its doorbell for a minute is reported to the
  supervisor once. See [inbox and doorbell](primitives/inbox-and-doorbell.md).
- **Seats persist; dispatches don't.** A seat (`builder-a`) keeps its terminal across tasks, so the
  agent stays signed in and warm. Each task attempt is a [dispatch](primitives/dispatch.md),
  recorded before the terminal starts.
- **Review is blind by construction.** A task's reviewer can never be its assignee. Three `fix`
  rounds, or three crashes in a row, escalate to the supervisor. See [blind review](primitives/review.md).
- **Stuck agents surface.** If `hc` reports a seat blocked (a sign-in or permission prompt) or its
  program exits, the supervisor gets an escalation.
- **Humans approve roster changes.** Removing a seat or handing off the supervisor role waits on
  `orcherd approve`, which agent seats can't call. See [gates](primitives/gates.md).

The schema and wire contract are in
[SPEC.md](https://github.com/carteakey/orcherd/blob/main/SPEC.md).

## Compared with alternatives

Use Claude Code's agent teams for a quick Claude-only fan-out inside one session, or a session
manager (Claude Squad, Conductor, Vibe Kanban) if you want to drive and review each agent yourself.
Use orcherd when a team runs for hours or overnight, mixes CLIs or machines, or needs a reviewer
that can never be the builder.

See the full feature-by-feature breakdown on [Compared with alternatives](comparison.md).
