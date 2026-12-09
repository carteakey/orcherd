# Receipts and the audit log

## One transaction per mutation

Every command that changes state goes through one function, `apply(store, actor, op)`. In a single
SQLite transaction it:

1. validates the input and the invariants (blind review, terminal-task guards, freezes, WIP limit)
2. changes the records
3. writes the inbox items the change causes
4. writes an audit row
5. records a receipt

Either all of it commits or none of it does. A crash can't leave a task assigned with no brief in
the seat's inbox, or a gate resolved without its worker being told.

## Receipts

Every command prints a receipt. With `--json` it is machine-readable:

```json
{
  "request_id": null,
  "team_id": "team-6a5a5cac370c",
  "team_name": "shop",
  "actor": "worker1",
  "next": "orcherd inbox",
  "failed_stage": null,
  "data": { "...": "the record the command changed or read" }
}
```

- **`next`**: the command that makes sense now. Agents are told to follow it.
- **`failed_stage`**: where a multi-step command such as `spawn` or `land` stopped (`preflight`,
  `model_mismatch`, `terminal_run`, `bind_address`…), with `next` saying how to recover. The command
  exits 1.
- With `--json`, hard errors print `{"ok": false, "error": "..."}` and exit non-zero.

## Safe retries

Pass `--request-id <id>` and a mutation becomes idempotent per team: replaying the same id returns
the original receipt instead of doing the work twice. Agents use this when they're unsure whether a
command went through, for example after a dropped connection.

## Audit log

```sh
orcherd log --limit 50
```

Each row records who did what (seat, human, or daemon), from which terminal, to which record. It is
append-only.
