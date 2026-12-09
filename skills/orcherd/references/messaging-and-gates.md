# Messaging, bulletin board, decision gates, and approvals

## Point-to-point `send` vs. shared `bulletin`

Orcherd provides two communication channels, both backed by the same atomic `inbox` and idle-gated doorbell loop:

| Channel | Command | When to Use |
| --- | --- | --- |
| **Direct Mail (`send`)** | `ORCHERD send --to <seat\|dispatch:id\|@group> --subject "..." --body-file <file>` | Steering a specific seat, sending follow-up instructions to a warm builder, or cross-pollinating notes between A/B variants without cluttering the team-wide board. |
| **Team Bulletin (`bulletin`)** | `ORCHERD bulletin post --to @<seat> [--reply-to <post_id>] [--kind post\|handoff\|authorized] --body-file <file>` | Milestones, architecture decisions, branch handoffs, review summaries, and `AUTHORIZED: push` notices that the entire team should see in history. |

Both commands write `inbox` rows in the same SQLite transaction for every recipient, include the resolved team name in the receipt (`Sent to [...] (team: <name>, ...)`), and return structured JSON with `--json`.

### Registering remote or non-seat peer participants

To let a second director or peer agent on another machine (connected over `orcherd tunnel`) receive doorbells back from this team without spawning a new terminal:

```text
ORCHERD seat register gpu-box-director --on gpu-box --terminal $HC_TERMINAL_ID [--agent claude]
```

This idempotently registers `gpu-box-director` with role `peer` (excluded from `@workers`/`@reviewers` broadcasts) bound to `gpu-box/<terminal>`. Direct `ORCHERD send --to gpu-box-director ...` delivers an idle-gated doorbell back to that terminal, and the peer can run `ORCHERD inbox` over the tunnel to read its mail.

### Live bulletin reads & archiving

- For agent seats, `ORCHERD bulletin list` shows only non-archived posts after the seat's last-read cursor (`seats.bulletin_read_seq`) and reports how many earlier posts were omitted (`--peek` leaves the cursor unchanged; `--all` shows all non-archived posts; `--archived` queries archived posts).
- Supervisors or humans can archive old posts without deleting them: `ORCHERD bulletin archive [--before 24h]`. Optional `.orcherd.toml` retention (`archive_tasks_after`, `archive_bulletin_after`) is applied automatically by `orcherd daemon` in bounded passes.

### Group selectors

Use group selectors only for deliberate fan-out:
- `@all`: Every active, non-paused seat in the team.
- `@idle`: Every seat currently idle with no in-progress task.
- `@workers`: Every seat with `role = worker`.
- `@reviewers`: Every seat with `role = reviewer`.

## Decision gates (`ask` and `reply`)

When a worker encounters an ambiguity, architectural fork, or missing authorization that blocks its task:

1. **Worker creates a gate and stops**:
   ```text
   ORCHERD ask --question "Should store migration v2 backfill legacy host/pane columns?" --body-file context.md
   ```
   - Marks the worker's current Task `blocked`, inserts a `pending` row in `gates`, and rings the supervisor seat with a high-priority `question` inbox item.
   - The worker **ends its turn immediately**.
2. **Supervisor resolves the gate**:
   ```text
   ORCHERD reply <gate_id> --body-file answer.md
   ```
   - Marks the gate `resolved`, restores the Task to `in_progress`, writes a `gate_resolved` item to the worker's inbox, and rings the worker seat to resume.

## Human approval gates (`pending` and `approve`)

Under Orcherd's same-user trust model, any local process could set `ORCHERD_SEAT`. To prevent accidental roster damage (such as an agent removing a live seat or reassigning the `supervisor` role on its own word):

- `ORCHERD seat remove <seat>` and `ORCHERD seat handoff --to <seat>` never execute immediately when called by a team seat. Instead, they record a pending approval gate (`approval_remove` or `approval_role`) and log an `audit` row.
- The human owner lists and approves them from a non-member shell:
  ```text
  ORCHERD pending
  ORCHERD approve <gate_id>
  ```
  `approve` refuses any caller whose environment or `$HC_TERMINAL_ID` resolves to an agent seat.
