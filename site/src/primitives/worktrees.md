# Worktrees

Every seat works in a directory chosen at spawn with `--worktree`:

| Placement | Where | Use for |
| --- | --- | --- |
| `current` | The team's workspace root | Read-only reviewers, docs, edits that don't overlap |
| `new-child` | A new git worktree at `<repo>-wt/<seat or task>` | Parallel builders in the same repo |
| `new-top-level` | A sibling worktree outside the repo's folder tree | Work that must not sit under the repo |
| `path:<dir>` | An existing directory | Reusing a worktree you made yourself |

Re-spawning a seat without `--worktree` keeps the worktree it already has. `current` only applies to
a new seat or when you pass it.

## New worktrees start ready to work

When orcherd creates a `new-child` or `new-top-level` worktree it:

- branches from `HEAD`, or from `--base-branch`. If the upstream is newer it starts from the
  upstream, without moving your local ref.
- links each path in `bootstrap_symlinks` (`.env`, `.venv`, `node_modules`) from the main checkout,
  and copies each path in `bootstrap_copies`
- for local Antigravity seats, copies the main repo's folder trust to the worktree if the repo is
  already trusted. It never trusts a folder you haven't.

## Other machines

Seats can run on any machine herdr-core knows (`hc machine add mac-mini <host>`), while the store stays
on yours:

```sh
orcherd tunnel mac-mini
orcherd spawn --seat mac-mini-builder --on mac-mini --worktree new-child --spec-file brief.md
```

The daemon restarts a dropped tunnel and reports a machine that stays down.

## Naming

Keep every seat worktree under `<repo>-wt/`. Cleanup, trust inheritance and the Herdr app's
repo grouping all rely on that layout. Automatic cleanup after landing is planned
([#35](https://github.com/carteakey/orcherd/issues/35)).
