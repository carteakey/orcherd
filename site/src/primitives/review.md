# Blind review and verdicts

A task can name a **reviewer seat**. orcherd enforces that the reviewer is never the builder: it
refuses an assignment where `reviewer_seat` equals `assignee_seat`, and refuses a verdict from the
seat that built the task. This is the reviewer blindness invariant.

```sh
orcherd task create --title "Cart API" --spec-file cart.md --reviewer vicesuper
```

## The review loop

1. The builder hands in with `orcherd done --result-file report.md`. With a reviewer set, the task
   moves to `review` and the reviewer gets `review_requested` (the supervisor gets a status notice).
2. The reviewer reads the report and the diff, then rules:

```sh
orcherd verdict <task> --verdict pass     --body-file review.md
orcherd verdict <task> --verdict fix      --body-file review.md
orcherd verdict <task> --verdict escalate --body-file review.md
```

| Verdict | Effect |
| --- | --- |
| `pass` | The task is review-approved, dependent tasks can become ready, and the supervisor is woken to [land](land.md) it |
| `fix` | The review round goes up, the task returns to `in_progress`, and the builder is woken with the numbered round; the supervisor gets a copy |
| `escalate` | The task is blocked and an escalation gate goes to the supervisor or human |

A verdict is only accepted while the task is in `review`, so a reviewer can't rule on stale work.
The third `fix` escalates automatically, and `task reopen` keeps the round count, so follow-up
rounds can't reset it.

## A/B review

The `studio-crew` template has two builders making competing variants and two reviewers grading them
without knowing who built which. Blindness holds per task, so each variant is its own task with its
own builder.
