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

## Why not…

| | Claude Code agent teams | Session managers<br><sub>Claude Squad, Conductor</sub> | **orcherd** |
| --- | --- | --- | --- |
| Agents | Claude Code only | Several CLIs, side by side | Any terminal agent, mixed in one team |
| Coordination | Shared task list and messages | You coordinate them | Task DAG, inbox, decision gates, bulletin |
| Review | Plan approval by the lead | You review diffs | A reviewer seat that can't review its own work, enforced |
| Survives restarts | Teammates aren't restored on `/resume` | Sessions persist | Everything is in SQLite; seats stay signed in |
| Worktrees | Not built in | One per session | One per seat, with `.env`/`.venv`/`node_modules` linked in |
| Other machines | Local only | Local only | Seats on any `hc` machine over SSH |
| Status | Experimental | Stable | v0.2 |

Use Claude Code agent teams for a quick Claude-only fan-out inside one session. Use orcherd when the
work runs for hours or days, mixes agents, or needs review you can trust.
