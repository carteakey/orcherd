# Bulletin and findings

## Bulletin

The **bulletin** is a team-wide threaded board for things everyone should see: milestones,
decisions, branch handoffs, and `AUTHORIZED: push` notices. Use [`send`](inbox-and-doorbell.md) for
one seat, and the bulletin for the team.

```sh
orcherd bulletin post --subject "Cart API landed" --body-file post.md
orcherd bulletin post --to @vicesuper,@worker2 --kind handoff --body-file handoff.md
orcherd bulletin post --reply-to <post> --body-file reply.md
orcherd bulletin list            # posts since this seat last read; --all, --peek, --archived
orcherd bulletin archive --before 72h
```

Post kinds are `post`, `handoff` and `authorized`. Mentioned seats get a `mention` inbox item.
Each seat has its own read cursor, so default reads stay short. Archiving hides old posts without
deleting them, and `archive_bulletin_after` in `.orcherd.toml` lets the daemon do it for you.

## Findings

A **finding** is durable evidence: something verified that later work should be able to rely on,
with a confidence level and, optionally, the task it came from.

```sh
orcherd finding add --title "Checkout p95 is 840 ms under load" \
  --evidence-file bench.md --task <task> --confidence verified
orcherd finding list
```

Confidence is `low`, `medium`, `high` or `verified`. Findings outlive tasks and bulletin posts, so
they're the place for results a later team member should look up instead of re-measuring.
