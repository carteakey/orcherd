# Land

`orcherd land` takes a reviewed commit to main in one step:

```sh
orcherd land <task> --sha <commit> [--rebase] [--gate "cargo test"] [--no-push]
```

It:

1. Refuses a task with a reviewer that hasn't passed.
2. Creates a **detached throwaway worktree** at the commit. With `--rebase`, rebases it onto the
   latest base branch there.
3. Links `bootstrap_symlinks` into it and runs the task's gates plus any `--gate` commands.
4. Fast-forwards the base branch (default `main`) and pushes. It never force-pushes.
5. Marks the task completed (unblocking dependent tasks) and posts one bulletin entry.
6. Removes the throwaway worktree.

The shared checkout and every seat's worktree are never switched, rebased, or touched, so landing
can't trip over someone's uncommitted work.

## Gates

Gates are shell commands that must pass before landing. Set them on the task
(`task create --gate "cargo test --workspace"`) or per call with `--gate`. A failing gate stops the
land and nothing is pushed.

## Safe to retry

`land` is idempotent with `--request-id`: replaying the same request returns the original receipt
without re-running gates or pushing again.
