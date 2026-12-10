# orcherd and the alternatives

There are good tools for running several coding agents at once. They solve different problems, and
for a lot of work one of them is the simpler choice. This page says where each one fits, as of
December 2026. If something here is wrong or out of date, please
[open an issue](https://github.com/carteakey/orcherd/issues).

## The short version

- **One quick Claude-only fan-out inside a session you're watching:** Claude Code's agent teams.
- **Several agents side by side, and you drive and review each one:** a session manager such as
  Claude Squad, Conductor or Vibe Kanban.
- **Antigravity-only work from its own app:** Antigravity's Agent Manager.
- **A team that runs for hours or overnight, mixes agent CLIs or machines, and needs a reviewer
  that isn't the author:** orcherd.

## Feature by feature

| | orcherd | Claude Code agent teams | Antigravity Agent Manager | Session managers (Claude Squad, Conductor, Vibe Kanban) |
| --- | --- | --- | --- | --- |
| **What it is** | A CLI and SQLite store that agents call from their own terminals | A lead Claude Code session that spawns teammate sessions | Antigravity's view for dispatching and watching several agents | A TUI, desktop app or board that runs one agent per worktree |
| **Agent CLIs** | Claude Code, Codex, OpenCode; Antigravity and ZCode experimental. Mixed in one team | Claude Code only | Antigravity's own agents | Several, depending on the tool |
| **How agents run** | Official CLIs in regular terminal panes; your normal sign-in, no token proxying or ToS workarounds | Built-in Claude Code teammates | Antigravity's built-in sessions | Official CLIs in regular panes or embedded terminals |
| **Survives restarts** | Yes. State is in SQLite and seats keep their terminals | No. `/resume` doesn't restore teammates | Not documented | Sessions persist; there is no team state to restore |
| **Who coordinates** | A supervisor agent, through an inbox, gates and a bulletin | The lead session | You, from the manager view | You |
| **Task dependencies** | Yes, a task graph | Yes, a shared task list | Not documented | Vibe Kanban has a task board; the others don't |
| **Separate reviewer** | Enforced: a task's reviewer can never be its builder | Not built in | Not documented | You review the diffs |
| **Worker asks a question and waits** | `orcherd ask` blocks until the supervisor replies | Messages to the lead | Not documented | You answer in the agent's own session |
| **One worktree per worker** | Yes, with `.env`, `node_modules` and the like linked in | Not built in; split files between teammates | One workspace per agent | Yes |
| **Other machines** | Yes, over SSH through herdr-core | No, local only | Not documented | Varies by tool |
| **Stuck or crashed agents** | Reported to the supervisor | Task status can lag; nudge by hand | You watch the manager view | You watch the sessions |
| **Merging** | `orcherd land` gates in a throwaway worktree, then fast-forwards and pushes | By hand | By hand | By hand or a PR button |
| **Setup** | orcherd + herdr-core, macOS or Linux | A setting in Claude Code | The Antigravity app | One app or binary |

## Why regular terminal panes matter

Every orcherd seat runs the vendor's official CLI inside a regular terminal pane using your normal
sign-in or API key. There is no OAuth token scraping, no unofficial API proxy, no ToS grey area,
and no opaque background spawn you can't inspect. If an agent needs a quick steer, hits a dialog,
or starts going sideways, you click into its pane, look at its history, type directly to it, and
hand it back to the team.

## Claude Code agent teams

Agent teams are built into Claude Code: a lead session spawns teammates, they share a task list with
dependencies, and they message each other by name. Nothing to install. The
[docs](https://code.claude.com/docs/en/agent-teams) mark it experimental, and list the limits that
matter for long runs: teammates aren't restored by `/resume`, there's one team per session, the lead
can't be handed off, and teammates editing the same file overwrite each other.

Use agent teams for a quick fan-out you're watching. Use orcherd when the run is long, when it should
survive a closed laptop, or when you want Codex or another CLI on the team, for example as the
reviewer of Claude's work.

## Antigravity's Agent Manager

Antigravity's Agent Manager dispatches several Antigravity agents across workspaces and lets you
watch them from one place. If all your work is in Antigravity and you want to steer it yourself,
it's the most direct option. orcherd treats Antigravity as one CLI among several. Antigravity seats
are experimental in orcherd today, because sign-in and permission prompts can stall them
([#23](https://github.com/carteakey/orcherd/issues/23),
[#27](https://github.com/carteakey/orcherd/issues/27)).

## Session managers: Claude Squad, Conductor, Vibe Kanban

These run several agents side by side, each in its own git worktree, and you move between them:
Claude Squad in the terminal on tmux, Conductor as a macOS app, Vibe Kanban as a task board. They're
simpler than orcherd and need no extra runtime. The difference is who coordinates. In a session
manager, you do: you hand out the work, answer the questions and review the diffs. orcherd adds the
coordination layer, so a supervisor agent can do that, with a reviewer seat that has to pass the
work before it lands.

If you want to drive every agent yourself, a session manager is the better fit.

## What orcherd costs you

- **herdr-core.** orcherd needs [herdr-core](https://herdr.dev/) (`hc`) to run the agent terminals.
  It's a second install.
- **macOS and Linux only.** No Windows.
- **It's young.** v0.3, one maintainer, tested mostly on the author's own teams.
- **No sandbox.** Agents run with the permissions their own CLI gives them. See
  [how it works](how-it-works.md).
