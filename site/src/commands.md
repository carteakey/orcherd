# Commands

Every command takes `--json`, `--team`, `--as <seat>`, and `--request-id` (safe retries), plus
`orcherd <command> --help`. Long text always comes from a file: `--spec-file`, `--body-file`,
`--result-file`.

| | |
| --- | --- |
| `init`, `status`, `log` | Create a team; show the board; show the audit trail |
| `spawn`, `seat …` | Start or reuse a seat; list, read, register (local/remote peer), pause, resume, stop, release, rebind, remove, hand off, set its standing brief |
| `task …` | `create` (`--priority P0..P3`, `--budget-minutes`, `--budget-tokens`, `--gate`, `--deps`, `--reviewer`, `--assign`), `list` (open work by default; `--all`, `--status`, `--archived`), `show`, `assign` (`--override`), `claim` (`--override`), `update` (`--status`, `--priority`), `reopen`, `archive` (`--done-before`) |
| `land` | Gate in a throwaway worktree, rebase, fast-forward `main` and push, complete the task, and post one bulletin entry |
| `inbox`, `send` | Read your items (`--peek` to leave them unread); message a seat or `@all`/`@idle`/`@workers`/`@reviewers` |
| `ask`, `reply`, `gate list` | Block on a decision; answer it; list open decisions |
| `done`, `verdict` | Hand in a task; review it (`pass`, `fix`, `escalate`) |
| `bulletin …`, `finding …` | Team-wide posts; durable evidence records |
| `pending`, `approve` | Human approvals for roster changes |
| `freeze`, `unfreeze` | Stop the whole team now; resume |
| `daemon …`, `preflight`, `tunnel` | Doorbells and escalations; compare agent binaries in `hc` and your shell; remote machines |
| `skills …`, `mod install` | The agent guide (`skills get orcherd`); the Herdr app board |

Agents load the full guide, matched to the binary's version, with `orcherd skills get orcherd`.

The complete flag-by-flag contract is in
[SPEC §8](https://github.com/carteakey/orcherd/blob/main/SPEC.md#8-complete-cli-contract-orcherd).
