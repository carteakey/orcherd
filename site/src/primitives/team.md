# Team

A **team** is a roster of seats and a task board scoped to a project root. One store can hold many
teams; each command works on one.

```sh
orcherd init --name shop --template review-crew --goal "Ship the checkout rewrite"
orcherd status            # roster, tasks, dispatches and pending gates
```

## Templates

`--template` seeds a roster. Any seat can later run any agent (`spawn --agent`).

| Template | Seats | For |
| --- | --- | --- |
| `review-crew` | `super` supervisor, `vicesuper` reviewer, `planner`, `zcode1..3` workers | Software work with a DAG and full-diff review |
| `studio-crew` | `director` supervisor, `builder-a`/`builder-b` workers, `gauntlet` and `viewer-value` reviewers | Two builders making competing variants, graded blind |
| `small` | `super` supervisor, `w1..3` workers | Parallel tasks without a reviewer |

## Which team a command uses

`--team <name|id>` wins. Otherwise orcherd tries, in order: `$ORCHERD_TEAM` (set in every seat it
spawns), `[team] name` in `.orcherd.toml` walking up to the git root, the deepest team whose
`workspace_root` contains the working directory, and finally the newest team in the store.

## `.orcherd.toml`

Optional, at the repo root:

```toml
[team]
name = "shop"
bootstrap_symlinks = [".env", ".venv", "node_modules"]   # linked into new worktrees
max_warm_turns = 12                                       # recycle long-running seats
archive_tasks_after = "24h"                               # daemon archives finished tasks

[agents.antigravity]
argv = ["agy", "--dangerously-skip-permissions"]          # per-agent launch command
```

The full set of keys is in [SPEC §3.1](https://github.com/carteakey/orcherd/blob/main/SPEC.md#31-teams-orcherdtoml-and-worktree-bootstrapping-teams).
