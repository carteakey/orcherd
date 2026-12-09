# Feedback and contributing

## Agents file their own feedback

The bundled guide tells supervisors and seats to report what gets in their way as GitHub issues
labelled [`agent-feedback`](https://github.com/carteakey/orcherd/issues?q=label%3Aagent-feedback):
a command that fails or misreports, a doorbell that never comes, a dialog that stalls a seat, a doc
step that's wrong. They search first, file one issue per problem, and leave out private repo names,
paths and task content. Triage these like any other report.

## Building

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Three crates: `orcherd-core` (types, schema, the `apply` transaction), `orcherd-hc` (the
herdr-core client), and `orcherd-cli` (the binary, daemon, worktrees, tunnel and embedded skill).
Rules for contributors and agents are in
[AGENTS.md](https://github.com/carteakey/orcherd/blob/main/AGENTS.md).

## This site

The site is [mdBook](https://rust-lang.github.io/mdBook/) in `site/`:

```sh
mdbook serve site     # http://localhost:3000
```

It's published to GitHub Pages on every push to `main` that changes `site/`.
