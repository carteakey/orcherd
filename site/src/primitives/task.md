# Task

A **task** is a unit of work with a spec (the brief), an optional assignee and reviewer, a priority,
and dependencies on other tasks.

```sh
orcherd task create --title "Cart API" --spec-file briefs/cart.md \
  --reviewer vicesuper --deps <task-a>,<task-b> --issue owner/repo#42
orcherd task list --ready          # open work only; --all or --status completed for the rest
orcherd task show <task>
orcherd task assign <task> --to worker1
```

## Statuses

```text
pending ─▶ ready ─▶ assigned ─▶ in_progress ─▶ review ─▶ completed
   deps done   assign     starts      done      pass

in_progress ─ask─▶ blocked ─reply─▶ in_progress
review ─fix─▶ in_progress
```

Also `failed` and `cancelled`. A task with `--deps` stays `pending` until every dependency is
`completed`; then it moves to `ready` in the same transaction that completed the last one.

## Priority and work-in-progress

Tasks carry a priority from `P0` to `P3` (`--priority`, default `P2`). The board orders by priority,
then age. A seat holds one active task at a time: `task claim` and `task assign` refuse a second
unless you pass `--override`.

## Budgets

`--budget-minutes` and `--budget-tokens` add a stop rule to the brief: at the budget, the worker
stops starting new slices and hands in what is verified with `orcherd done --outcome partial`. The
daemon alerts the supervisor when a task overruns its time budget.

## After it's finished

`done`, `verdict`, `ask` and `assign` are refused on `completed`, `failed` and `cancelled` tasks. For
another round on finished work, reopen it rather than creating a new task:

```sh
orcherd task reopen <task> --spec-file followup.md   # same assignee and reviewer; review round kept
orcherd task archive --done-before 24h               # non-destructive; hidden from default lists
```
