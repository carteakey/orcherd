# Quickstart

## Install

orcherd runs on macOS and Linux (Windows support is coming later). You need [herdr-core](https://github.com/herdrdev/herdr-core) (`hc`, Apache-2.0) on your `PATH`: orcherd starts every agent in an `hc` terminal.

```sh
# just the core: installs herdr-core and `hc`, no UI
curl -fsSL https://releases.herdr.dev/core/install.sh | sh

# or the full Herdr app, which also installs herdr-core if you don't have it
# (needed for the `orcherd mod install` team board)
curl -fsSL https://releases.herdr.dev/app/install.sh | sh

hc ls   # check that it runs
```

Then install orcherd:

```sh
brew install carteakey/tap/orcherd   # macOS or Linux
orcherd skills install               # teaches your agents the commands
orcherd mod install                  # optional: the Herdr app team board
```

Prefer not to use Homebrew? Download a binary for macOS (Apple silicon or Intel) or Linux (x86_64
or arm64) from [Releases](https://github.com/carteakey/orcherd/releases/latest), or build from a
clone:

```sh
git clone https://github.com/carteakey/orcherd && cd orcherd
cargo install --path crates/orcherd-cli --root ~/.local
```

`skills install` puts the skill where Claude Code and `~/.agents/skills` agents find it. Homebrew
can't write to those folders itself, so run it once after installing. Seats on other harnesses don't
need it to finish a task: every inbox read ends with a `Next` line naming the command to run.

## Let an agent run it

orcherd is meant to be driven by agents. With the skill installed, open your agent in your repo and
ask for a team:

> Use orcherd to run a team on this repo: split the checkout rewrite into tasks, have two workers
> build them in their own worktrees, and get a reviewer to check each one before it lands.

The agent loads the skill, becomes the supervisor, and runs the commands below for you. The rest
of this page shows the same setup by hand.

Claude Code, Codex and OpenCode are the well-tested agents. Antigravity and ZCode are experimental:
Antigravity can stall on permission and sign-in prompts, and ZCode's busy/idle status is unreliable,
which delays doorbells.

Reinstalling while teams run is safe: the daemon switches to the new binary by itself and the store
migrates on first open. A binary older than the store refuses it rather than touching it, so update
every machine together.

## Run a team by hand

```sh
# In your repo: a supervisor, a reviewer, a planner and three workers
orcherd init --name shop --template review-crew --goal "Ship the checkout rewrite"

# Two tasks; the second waits for the first
orcherd task create --title "Cart API" --spec-file briefs/cart.md --reviewer reviewer
orcherd task create --title "Checkout UI" --spec-file briefs/ui.md --deps <task-1>

# Start a worker in its own worktree on the first task
orcherd spawn --seat worker1 --agent claude --worktree new-child --task <task-1>

# Keep doorbells flowing
orcherd daemon start
```

From there the agents drive it. Watch with `orcherd status`, read the audit trail with
`orcherd log`, and open the team board in the Herdr app (**Orcherd: team board** in the palette).

## Where next

- [How it works](how-it-works.md) and [how the primitives fit together](primitives/overview.md)
- [Configuration](configuration.md) for `.orcherd.toml`, and [other machines](machines.md)
- [Commands](commands.md), and the full CLI contract in [SPEC.md](https://github.com/carteakey/orcherd/blob/main/SPEC.md#8-complete-cli-contract-orcherd)
