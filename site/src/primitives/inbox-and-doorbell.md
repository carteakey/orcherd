# Inbox and doorbell

Everything a seat needs to read (its brief, a question, an answer, a verdict, a notice) is an
**inbox item** in the store. The terminal only ever gets a **doorbell**: one fixed line saying there
is something to read.

```text
[Orcherd] You have 2 unread item(s) (latest: dispatch disp-8661f3f8a361). Run: orcherd inbox, then follow its Next line
```

This split is the most important rule in orcherd. Pasting long prompts into agent terminals got
truncated, landed without Enter, or arrived mid-turn and derailed the agent. A short fixed line
avoids all of that, and the content itself can't be lost: it waits in the inbox.

## When a doorbell rings

`orcherd daemon` watches herdr-core's event stream and the store. It rings a seat only when the
seat has unread items **and** its turn is over: `idle`, or `done` for harnesses such as agy. It never
rings a seat that is mid-`working`, and herdr-core re-checks the status as it types.

Only real deliveries are recorded. A seat that refuses its doorbell for over a minute (a dialog, a
crashed agent, a stuck status) is reported to the supervisor once as an `escalation`.

## Reading the inbox

```sh
orcherd inbox            # read and mark read
orcherd inbox --peek     # read without marking
```

Every read ends with a `Next` line naming the command for what was just read, so a seat on any agent
can finish the protocol even if it never loaded the orcherd guide:

```text
Next: Task: do it in your worktree, write a report file, run `orcherd done --result-file <report.md>` …
Blocked on a decision: `orcherd ask --question "<q>"`, then end your turn. Full protocol: `orcherd skills get orcherd`.
```

## Item kinds

| Kind | Sent when | The reader… |
| --- | --- | --- |
| `dispatch`, `assigned` | A task is given to the seat | does it, then `done` or `ask` |
| `review_requested` | A task it reviews was handed in | rules with `verdict` |
| `question` | A worker asked | answers with `reply <gate>` |
| `gate_resolved` | Its question was answered | carries on |
| `worker_done`, `verdict`, `escalation` | Work came back, or something needs a decision | (supervisor) reviews, lands, reassigns, or asks the human |
| `follow_up`, `mention`, `notice` | A message, a bulletin mention, a team notice such as a freeze | acts on it |

## Sending messages

```sh
orcherd send --to worker1 --subject "Use the v2 client" --body-file note.md
orcherd send --to @workers --subject "Rebase on main" --body-file note.md   # also @all, @idle, @reviewers
```

A working seat gets the doorbell as soon as its current turn ends. Don't ring seats yourself with
`hc send`.
