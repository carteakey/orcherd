# Configuration

orcherd reads an optional `.orcherd.toml` at the repo root. Every key is optional.

```toml
[team]
name = "shorts"
template = "studio-crew"
# Untracked files a fresh worktree needs: linked (or copied) from the main checkout.
bootstrap_symlinks = [".env", ".venv", "node_modules", "work"]
bootstrap_copies = []
# Keep the supervisor's prompt cache warm while work is in flight (0 or omitted = off).
supervisor_keepalive_minutes = 12
# Archive finished tasks and old bulletin posts in bounded daemon passes.
archive_tasks_after = "24h"
archive_bulletin_after = "72h"
# Warm-seat turn ceiling: flags seats in `status` and recycles idle seats on `spawn --task`;
# supervisor seats are never flagged or recycled.
max_warm_turns = 12

# Per-seat keepalive override (for example 4 min for a 5-min cache; 0 disables):
[seats.director]
keepalive_minutes = 4

# Per-agent launch command and base flags. --model and resume flags are still appended.
[agents.antigravity]
argv = ["agy", "--dangerously-skip-permissions"]

# A safe command profile written into each local seat's worktree allowlist on spawn:
[permissions]
profile = "safe"
allow = ["uv run", "pytest"]
deny = []
```

## Which team a command uses

`--team <name|id>` wins. Otherwise orcherd tries, in order: `$ORCHERD_TEAM` (set in every seat it
spawns), `[team] name` in `.orcherd.toml` walking up to the git root, the deepest team whose
`workspace_root` contains the working directory (newest on a tie), and finally the newest team in
the store.

## Environment

| Variable | Meaning |
| --- | --- |
| `ORCHERD_STATE_DIR` | Where the store lives (default `~/.local/state/orcherd`). Seats inherit a custom one. |
| `ORCHERD_TEAM`, `ORCHERD_SEAT`, `ORCHERD_DISPATCH` | Set by `spawn` in each seat's terminal; how a seat's commands know who they are. |
| `ORCHERD_CLI_COMMAND` | The `orcherd` binary a seat should call, set by `spawn`. |

## Updating

Reinstalling while teams run is safe: the daemon switches to the new binary by itself, and the store
migrates on first open. A binary older than the store refuses it rather than touching it, so update
every machine together.
