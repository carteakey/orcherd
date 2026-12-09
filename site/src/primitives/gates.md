# Gates: ask, reply, approve

A **gate** is a decision someone is waiting on. Opening one blocks the work it belongs to; resolving
it unblocks the work and wakes whoever was waiting. Nobody polls.

| Kind | Opened by | Resolved by |
| --- | --- | --- |
| `question` | A worker running `orcherd ask` | The supervisor (or human) with `orcherd reply` |
| `escalation` | A reviewer's `escalate` verdict, or a third FIX round | The supervisor or human |
| `approval_remove` | `orcherd seat remove` | A human with `orcherd approve` |
| `approval_role` | `orcherd seat handoff` (moving the supervisor role) | A human with `orcherd approve` |

## Asking

```sh
orcherd ask --question "Keep the HUD in the cold open?" --body-file context.md
```

The task moves to `blocked`, the supervisor gets an urgent `question` item, and the worker **ends its
turn**. It doesn't wait in a loop; it is woken when the answer arrives.

## Answering

```sh
orcherd gate list --status pending
orcherd reply <gate> --body-file answer.md
```

The gate is resolved, the task goes back to `in_progress`, and the worker gets `gate_resolved` and a
doorbell. A supervisor answers from the spec and the repo's rules when it can, and asks the human
when it can't.

## Human approvals

Removing a seat or handing over the supervisor role changes who is on the team, so orcherd asks a
human:

```sh
orcherd pending          # approvals waiting on you
orcherd approve <gate>
```
