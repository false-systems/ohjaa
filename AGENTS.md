# Agent guide

Run `toimija enter` first in this repo, and again after HEAD or the branch changes: it tells you where the work stands. Under `toimija run` your launch prompt already carries it.

This is **ohjaa**. Toimija reports facts and refuses to decide; ohjaa holds what people decided and know (knowledge-node.v1) and writes it into each agent's own instruction file. It runs no sessions and no checks: the gate is sykli's, from each repository's own `sykli.json`. Keep changes small: the value of this repo is what it refuses to become. `docs/reference.md` says how each command behaves, and its "Boundaries in full" says what ohjaa keeps where; the README is the short introduction for a person.

## Boundaries

These mirror `.toimija/repo.yaml`; keep both in sync.

- One `ohjaa` binary, and beside it the crate of the knowledge-node format, `crates/knowledge-node`. Dependencies: anyhow, clap, serde, serde_json and libc; the format's crate, toml; serde_yaml for the harness.v1 profiles (`src/harness.rs`); sha2 for the CL-01 canonical envelope identity of decision envelopes (`src/envelope.rs`, owner-approved 2026-12-28, CL-02-O O-5). Every addition needs a reason.
- Ohjaa holds Knowledge; toimija reports facts. Never reimplement what toimija derives: shell out to its CLI and read its --json.
- Ohjaa stores Knowledge, in git. Everything else is derived when asked: no cache, no knowledge index and no daemon.
- The workflow lives in the home (~/.config/ohjaa), outside every repository. Two commands write into a checkout, where they are pointed, and neither checks for a person: `ohjaa lessons` (the `## Lessons` section of its AGENTS.md) and `ohjaa brief --write <file>` (a marked block in that file; in a repository, only its own knowledge). Either is a working-copy change, committed like any other. A third writes a file where it is pointed, anywhere, and checks for no person either: `ohjaa export-sessions <file>` (an `ohjaa-sessions.v1` document of the sessions ohjaa can see, derived when asked, whose records name only session ids and agents). No hook or config of a repository is written.
- Ohjaa checks nothing and refuses nothing for the workflow: the checks a commit must pass, and refusing a push without them, are sykli's, through the repository's own hooks.
- Agents propose; a person makes Knowledge current, retires it or rejects it, at an interactive terminal: a check that keeps agents out by convention, not proof (a program can fake a terminal). Ohjaa's own words in a repository (its marks, the Lessons section's intro) name no tool; each line is a node's text as a person accepted it. All of it goes into a working copy, never sent: a person reads it before it is committed.
- Cross-repo yes, messaging no: no request/response between agents, no presence, no dispatch.
- No network and no gh: every command works from the filesystem and local CLIs (git, toimija).
- Failed coverage is never rendered as an empty result. If a scan could not look, it says so and exits non-zero.

## Working here

- Output for a person is plain and contextual: name the repository or session, say what happened or is missing, and show how to see more or act.
- Never run `ohjaa accept`, `reject`, `retire`, `confirm` or `review` for a person, or fake a terminal to get past them, except in a test's own sandbox. Propose with `ohjaa propose`.
- Before you finish, leave `toimija handover` for the next agent: what is unfinished, what it needs to know, what surprised you.
- `knowledge-node.v1` is frozen: never edit `fixtures/knowledge-node.v1/`. A change to what a valid node is makes a new format version, with fixtures of its own.
- Tests never touch the person's real state (the "Tests" section of `docs/reference.md` says what each suite sandboxes), and write a file they will run only through `write_executable`.
- The gate is this repository's own `sykli.json`, pinned by `sykli.lock`: `sykli run` proves HEAD. After adding a source or test file, add it to every task's inputs and run `sykli lock sykli.json`. A new git process on a hot path needs its budget in `tests/config_home.rs`.
- Prefer Rust or Elixir/Erlang; Python and Go are allowed, not preferred.
- To update a branch under review, merge `origin/main` into it; never rebase or force-push it. `toimija sessions` shows who else is live.

## Validation

`cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; then `sykli run`, the gate.

## Lessons

<!-- This repository's accepted knowledge: one line per node, each marked with its id. A line changed here by hand is replaced the next time it is written: change a lesson where it is decided. -->

