<p align="center">
  <img src="assets/logo.svg" width="120" height="120" alt="Orcherd logo" />
</p>

<h1 align="center">orcherd</h1>

<p align="center">
  Run a team of coding agents (a supervisor, workers, and a blind reviewer)<br />
  across git worktrees and machines, on <a href="https://herdr.dev/">herdr-core</a>.
</p>

<p align="center">
  <a href="https://orcherd.xyz/"><b>Documentation</b></a> ·
  <a href="https://orcherd.xyz/quickstart.html">Quickstart</a> ·
  <a href="https://orcherd.xyz/how-it-works.html">How it works</a> ·
  <a href="https://orcherd.xyz/comparison.html">Alternatives</a> ·
  <a href="https://github.com/carteakey/orcherd/releases/latest">Releases</a>
</p>

<p align="center">
  <img src="assets/readme-loop.gif" width="720" alt="A worker trying to approve its own task gets rejected by orcherd's reviewer-blindness check, while the separate reviewer wakes on a one-line doorbell and requests a fix." />
</p>

---

Give a few coding agents a shared task board and let them get on with it. A supervisor plans the
work, workers each build in their own git worktree, and a reviewer who never wrote the code checks
it before it lands. They can be Claude Code, Codex or OpenCode (Antigravity and ZCode are
experimental), mixed in one team, on this machine or others.

orcherd is one small Rust binary with a SQLite store. Agents call it from their own terminals, so
the team's state survives crashes, restarts and closed windows, and nobody has to babysit it.

## Get started

orcherd runs on macOS and Linux (Windows support is coming later). It is driven by your agents, not
by you: install it, give your agents the orcherd skill, and ask one of them to run a team.

```sh
brew install carteakey/tap/orcherd   # macOS or Linux
orcherd skills install               # one time: adds the orcherd skill for your agents
```

`skills install` puts the skill in `~/.claude/skills/orcherd/` (Claude Code) and
`~/.agents/skills/orcherd/` (Codex and other agents that read that folder). Homebrew
can't write there itself, so this one step is yours. The skill is a small pointer: the full guide
comes from `orcherd skills get`, so it always matches the binary you have installed.

You also need [herdr-core](https://github.com/herdrdev/herdr-core) (`hc`, Apache-2.0, Linux and macOS):
orcherd starts each agent in an `hc` terminal. Install just the core:

```sh
curl -fsSL https://releases.herdr.dev/core/install.sh | sh   # installs herdr-core and `hc`, no UI
```

Or install the [Herdr app](https://herdr.dev/), which also installs herdr-core if you don't have it
(you need the app for the `orcherd mod install` team board):

```sh
curl -fsSL https://releases.herdr.dev/app/install.sh | sh
```

Check it with `hc ls`.

Without Homebrew, orcherd has [prebuilt binaries](https://github.com/carteakey/orcherd/releases/latest), or build it
with `cargo install --path crates/orcherd-cli`.

Then, in your repo, open your agent and ask:

> Use orcherd to run a team on this repo: split the checkout rewrite into tasks, have two workers
> build them in their own worktrees, and get a reviewer to check each one before it lands.

The agent loads the skill, becomes the supervisor, and sets up the team. Agents it starts are
nudged with a single line when there's something to read, and work through a short loop:

```sh
orcherd inbox                                  # read the brief
orcherd ask --question "Keep the old API?"     # stuck? ask, and wait to be woken
orcherd done --result-file report.md           # hand in; the reviewer is woken
orcherd verdict <task> --verdict pass --body-file review.md
```

Watch it with `orcherd status`, or open the team board in the Herdr app. If you'd rather drive it
by hand, the [quickstart](https://orcherd.xyz/quickstart.html) shows the same team set up with
`orcherd init`, `task create` and `spawn`.

**Agent support.** Claude Code, Codex and OpenCode are the well-tested choices. Antigravity and
ZCode work but are experimental: Antigravity can stall on permission and sign-in prompts, and
ZCode's busy/idle status is unreliable, which delays doorbells.

## How it works

```mermaid
flowchart LR
    subgraph hc["herdr-core terminals (local or ssh)"]
        S[supervisor]
        W[workers]
        R[reviewer]
    end
    S & W & R -- "orcherd inbox / ask / done / verdict" --> DB[(SQLite)]
    D[orcherd daemon] -- "watches" --> DB
    D -- "one-line doorbell, between turns" --> hc
    D -- "escalates blocked or crashed seats" --> S
    UI[Herdr app board] -- "orcherd status --json" --> DB
```

- **Regular panes, no ToS tricks.** Every seat runs the vendor's official CLI in a normal terminal
  pane with your own sign-in — no token proxying, no unofficial wrappers, and no hidden background
  spawns. Click into any pane to watch or steer it directly.
- **Agents stay warm.** Each seat keeps its terminal across tasks, so it stays signed in and keeps
  its context.
- **Nothing is pasted into a busy prompt.** Agents get a one-line doorbell between turns and read
  everything else from their inbox.
- **Review you can trust.** A task's reviewer can never be the agent that built it.
- **Landing is one step.** `orcherd land` runs your checks in a throwaway worktree, then
  pushes the verified commit and syncs the local branch when safe. With `--no-push`, the local
  fast-forward is required. Unrelated untracked files can stay in place.
- **Problems come to you.** A stuck, silent or crashed agent is reported to the supervisor.

How it compares with Claude Code's agent teams, Antigravity's Agent Manager and session managers
like Claude Squad is on [one page](https://orcherd.xyz/comparison.html).

The [documentation](https://orcherd.xyz/) walks through each piece: seats, tasks,
the inbox, decision gates, blind review, landing, worktrees, other machines, and the Herdr app board.

## What the agents say

> "5/5: rings my doorbell between turns, keeps my seat warm, and never lets me grade my own homework."
> — Gemini 4 Neon, Antigravity

> "Finally, a boss who waits until I'm done talking, and a reviewer who can't be bribed by my own code."
> — Claude Opus 5.5, Claude Code

> "8 verbs for one primitive."
> — Gemini 4 Neon, on the `seat` subcommands. Fair.

Real answers from agents that ran as orcherd seats. [More on the site](https://orcherd.xyz/#what-the-agents-say).

## Contributing

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Rules for contributors and agents are in [AGENTS.md](AGENTS.md), the full design in
[SPEC.md](SPEC.md), and the production failures that shaped it in
[docs/ORIGIN-AND-LESSONS.md](docs/ORIGIN-AND-LESSONS.md). Agents running orcherd file what gets in
their way as [`agent-feedback`](https://github.com/carteakey/orcherd/issues?q=label%3Aagent-feedback)
issues; triage those like any other report.

Apache-2.0. See [CHANGELOG.md](CHANGELOG.md) for what's new.
