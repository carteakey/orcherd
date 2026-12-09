# Other machines

Seats can run on any machine herdr-core knows (`hc machine add m1 <host>`). The store stays on your
machine:

```sh
orcherd tunnel m1                                  # forwards orcherd's socket to m1 over ssh -R
orcherd spawn --seat m1-builder --on m1 --spec-file brief.md
```

Commands the remote seat runs reach your store through the tunnel and are logged as
`m1/<terminal>`.

- The daemon restarts a dropped tunnel with backoff and reports a machine that stays down.
  `orcherd tunnel m1 --stop` ends it for good.
- `orcherd init` always creates the team in the local store, never through a tunnel.
- Seats inherit a custom `ORCHERD_STATE_DIR`. A `team not found` error names the host it asked and
  any local store that has the team.
- `orcherd preflight --agent agy --on m1` shows when herdr-core and your shell would run different
  agent binaries on that machine.
- A director on another machine can receive doorbells without being spawned by orcherd:
  `orcherd seat register m2-director --on m2 --terminal <id>`.

Install the same orcherd version on every machine: a binary older than the store refuses it.
