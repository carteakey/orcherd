# Seat

A **seat** is a durable, named member of a team: `super`, `reviewer`, `worker1`, `builder-a`. It
outlives any single task. That is the point: an agent that is already running stays signed in and
keeps its context, so the next task starts warm instead of cold.

A seat holds:

- **role**: `supervisor`, `reviewer`, `planner`, `worker`, or `peer` (a remote director that receives
  doorbells but isn't part of `@workers` broadcasts)
- **agent** (`claude`, `codex`, `antigravity`, `zcode`, `opencode`) and optional `model`, `account`, `effort`
- **worktree** it works in
- **address**: the herdr-core terminal it runs in, such as `t4`, `mac-mini/t7` on another machine, or none

## Starting and reusing seats

```sh
orcherd spawn --seat worker1 --agent claude --worktree new-child --task <task>
```

- **Cold start**: no live terminal, so orcherd prepares the worktree, starts the agent in a new
  herdr-core terminal with `ORCHERD_TEAM`, `ORCHERD_SEAT` and `ORCHERD_DISPATCH` set, and waits until
  it is ready.
- **Warm reuse**: the seat already has a live terminal running that agent, so orcherd only records
  the new dispatch and writes the brief to its inbox. The daemon rings it when it is idle.
- **Resume** (`--resume`): after a reboot, restarts the agent with its saved session in its existing
  worktree.

`orcherd task assign <task> --to <seat>` does the same for an existing task.

## Seats in the Herdr app

A local seat opens as a tab in its team's Herdr space and nests under the team's live supervisor in
the Agents list. It still outlives the supervisor's program, and nothing is typed into the
supervisor except the doorbell. `--no-ui` keeps a seat headless; `--no-parent` keeps it flat. Seats
on other machines appear under that machine, grouped by repo.

## Managing seats

```sh
orcherd seat list
orcherd seat read <seat> --lines 40        # bounded screen read, no attaching
orcherd seat brief <seat> --brief-file rubric.md   # standing brief, resent on fresh starts
orcherd seat stop <seat>                   # stop its terminal and settle its dispatch
orcherd seat rebind <seat> --terminal t9   # point it at a terminal you started yourself
orcherd seat register <name> --on gpu-box --terminal t3 # a remote peer that receives doorbells
orcherd seat remove <seat>                 # needs human approval (a gate)
```

If the terminal you rebind to runs a different agent than the seat records (say Antigravity in a
seat created as Claude), `rebind` switches the seat's agent to match and says so; the daemon only
rings a seat whose own agent is in front. Pass `--agent <id>` to set it yourself.

With `max_warm_turns` set, `orcherd status` flags seats that have run past the limit, and
`spawn --task` recycles an idle one fresh instead of reusing a drifted session. Supervisor seats
are exempt: they run for the whole session (often they are the human-facing terminal), so they
show a bare turn count and are never flagged or recycled.
