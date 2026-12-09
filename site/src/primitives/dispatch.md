# Dispatch

A **dispatch** is one attempt of a [task](task.md) on a [seat](seat.md). Separating the two is what
lets a seat stay warm across many tasks, and lets a task be retried on another seat without losing
its history.

orcherd records the dispatch and writes the brief to the seat's inbox **before** it touches
herdr-core, in one transaction. Two concurrent spawns can therefore never swap briefs.

## States

| State | Meaning |
| --- | --- |
| `starting`, `ready` | The seat's terminal is coming up or waiting for its first doorbell |
| `working` | The seat has the brief and is on it |
| `settled_succeeded`, `settled_failed` | The seat handed in, or its terminal exited or was lost mid-task |
| `stopping`, `stopped`, `stop_unknown` | `seat stop` was asked; `stop_unknown` means exit couldn't be confirmed |
| `abandoned` | Fenced off with `seat abandon` so the task can be reassigned elsewhere |
| `circuit_broken` | The third failure in a row: orcherd stops retrying and escalates |

```sh
orcherd seat abandon <dispatch>     # give up on an uncertain attempt, keep its terminal to inspect
orcherd seat release <dispatch>     # close a settled seat's terminal when you no longer need it warm
orcherd spawn --seat w2 --task <task> --retry-of <dispatch>   # retry on another seat
```

## What the daemon watches

While a dispatch is active, `orcherd daemon` watches the seat and tells the supervisor once,
without typing into the seat, when something looks wrong:

- **Unreported idle**: the seat went idle without calling `done`, `ask` or `verdict`. It gets one
  reminder after 60 s and is escalated after 180 s, with a short tail of its screen.
- **Stalled**: the seat reports `working` but its screen hasn't changed for 12 minutes.
- **Blocked**: its terminal is stuck on a permission, trust or sign-in dialog.
- **Exited or lost**: the terminal ended mid-task. The dispatch settles as failed.
