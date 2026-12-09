# Freeze and pause

## Freeze the team

When work must stop now (a destructive command, a wrong target, a bad data write):

```sh
orcherd freeze --reason "Wrong database: stop all writes"
orcherd unfreeze
```

A freeze:

- notifies every seat with a `notice`, and interrupts seats that are mid-turn
- refuses new spawns, claims, assignments and task reopens until `unfreeze`, and every refused
  caller sees the reason

A bulletin post is the wrong tool for this: busy seats only read it late.

## Pause one seat

To interrupt and hold a single busy worker without stopping the team:

```sh
orcherd seat pause worker2 --reason "Wait for the schema change"
orcherd seat resume worker2
```

A paused seat gets no doorbells and is left out of `@all` broadcasts until it's resumed.

## Stop versus pause

`seat pause` keeps the terminal and its context for later. `seat stop` ends the seat's terminal
and settles its dispatch. Use it when the seat should start fresh, or move to another repo.
