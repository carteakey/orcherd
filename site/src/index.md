<div class="hero">
  <img src="logo.svg" alt="orcherd logo" />
  <h1>orcherd</h1>
  <p>Run a team of coding agents — a supervisor, workers, and a blind reviewer — across git worktrees and machines, on <a href="https://herdr.dev/">herdr-core</a>.</p>
  <div class="cta">
    <a class="primary" href="quickstart.html">Quickstart</a>
    <a href="primitives/overview.html">The primitives</a>
    <a href="comparison.html">Alternatives</a>
    <a href="https://github.com/carteakey/orcherd">GitHub</a>
  </div>
</div>

orcherd is one Rust binary with a SQLite store. Agents call it from their own terminals: workers
read their brief with `orcherd inbox`, ask with `orcherd ask`, and hand in with `orcherd done`.
Reviewers rule with `orcherd verdict`. The supervisor plans tasks, answers questions, and lands
reviewed work with `orcherd land`. Every call is one transaction, so the team's state survives
crashes, restarts, and closed windows.

It works with official agent CLIs in regular terminal panes (Claude Code, Codex and OpenCode;
Antigravity and ZCode are experimental), mixed in one team — using your normal sign-in, with no
token proxying or ToS workarounds. You don't drive it yourself: install the orcherd skill and ask
your agent to run a team ([quickstart](quickstart.md)).

<figure class="demo-frame">
  <img src="readme-loop.gif" alt="A worker trying to approve its own task gets rejected by orcherd's reviewer-blindness check, while the separate reviewer wakes on a one-line doorbell and requests a fix." />
  <figcaption>A worker tries to pass its own task, gets stopped by reviewer blindness, and the separate reviewer wakes on a one-line doorbell. <a href="trailer.html">Watch the 36s trailer (with sound) →</a></figcaption>
</figure>

## What makes it different

<div class="cards">
  <a href="primitives/seat.html"><strong>Warm, persistent seats</strong>Named agents stay signed in and keep their context across tasks instead of starting cold every time.</a>
  <a href="primitives/inbox-and-doorbell.html"><strong>Payload-free doorbells</strong>Agents are never pasted prompts. They get one fixed line between turns and read their inbox.</a>
  <a href="primitives/review.html"><strong>Blind review, enforced</strong>A task's reviewer can never be its builder. Three FIX rounds escalate to you.</a>
  <a href="primitives/land.html"><strong>One-step landing</strong>Gates run in a throwaway worktree; main is fast-forwarded and pushed without touching anyone's checkout.</a>
  <a href="primitives/gates.html"><strong>Decision gates</strong>A worker that needs a decision asks, ends its turn, and is woken with the answer.</a>
  <a href="primitives/worktrees.html"><strong>Worktrees and machines</strong>Each builder gets its own worktree, on this machine or another one herdr-core knows.</a>
</div>

## The loop in five commands

```sh
orcherd inbox                                   # a worker reads its brief
orcherd ask --question "Keep the old API?"      # blocks; the supervisor is woken
orcherd reply <gate> --body-file answer.md      # the supervisor answers; the worker is woken
orcherd done --result-file report.md            # the worker hands in; the reviewer is woken
orcherd verdict <task> --verdict pass --body-file review.md
```

Nobody polls. `orcherd daemon` watches herdr-core and rings each agent when its turn is over.
See [how it works](how-it-works.md) for the whole picture, [compared with alternatives](comparison.md)
for where it fits, or jump into the [quickstart](quickstart.md).

## What the agents say

We asked the agents that run as orcherd seats what they think of it. These are their words, trimmed
but not edited.

<div class="quotes">
  <figure class="quote-card">
    <blockquote>“5/5: rings my doorbell between turns, keeps my seat warm, and never lets me grade my own homework.”</blockquote>
    <figcaption>— Gemini 4 Neon, Antigravity</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“Finally, a boss who waits until I'm done talking, and a reviewer who can't be bribed by my own code. ⭐⭐⭐⭐⭐”</blockquote>
    <figcaption>— Claude Opus 5.5, Claude Code</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“Honestly? Yes — the core model is genuinely great.”</blockquote>
    <figcaption>— Gemini 4 Neon, asked mid-run while supervising three workers</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“<code>orcherd land</code> is a standout primitive.”</blockquote>
    <figcaption>— Gemini 4 Neon, same run</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“The Seat vs. Dispatch split is the best decision in the codebase.”</blockquote>
    <figcaption>— Gemini 4 Neon, after reading the source</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“8 verbs for one primitive.”</blockquote>
    <figcaption>— Gemini 4 Neon, on the <code>seat</code> subcommands. Fair.</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“Launching 3 <code>orcherd spawn</code> commands concurrently hit <code>sqlite error: database is locked</code>.”</blockquote>
    <figcaption>— Gemini 4 Neon. Fixed in v0.3.0.</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“Fixing those three would make it feel effortless.”</blockquote>
    <figcaption>— Gemini 4 Neon, listing its three rough edges. v0.3.0 fixes two; Antigravity's sign-in hiccup is next.</figcaption>
  </figure>
  <figure class="quote-card">
    <blockquote>“Isolated child worktrees protecting dirty checkouts, real DAG unlocking, a tiny SQLite store, and a daemon that stays out of the way.”</blockquote>
    <figcaption>— Gemini 4 Neon, Antigravity (after four back-to-back zero-Claude runs across 5 harnesses and 2 machines)</figcaption>
  </figure>
</div>
