# Herdr app board

```sh
orcherd mod install
```

This adds a team board to the [Herdr desktop app](https://github.com/herdrdev/herdr-app). It lists
open decisions first, then seats with live status and unread counts, tasks by state, and every other
team's live agents grouped by team. Beside them runs a live bulletin in full markdown, with new
posts marked. Click an agent to jump to its tab.

- Open it from the palette with **Orcherd: team board**.
- Its **freeze** button (click twice) stops the whole team. See [freeze and pause](primitives/freeze-and-pause.md).
- It posts a notification for each new question.

## Where seats show up

- Each team gets its own Herdr space, named after the team, and the seats you spawn open there as
  tabs. `--no-ui` keeps a seat headless.
- In the Agents list, a local seat nests under its team's live supervisor (`--no-parent` keeps it
  flat). It still outlives the supervisor's program and gets nothing typed into it but doorbells.
  Switch the list to **Grouped by space** to see agents grouped by team.
- Seats on other machines stay headless and appear under that machine in the Spaces view, grouped
  by repo, with each `<repo>-wt/<seat>` worktree under its main checkout.
