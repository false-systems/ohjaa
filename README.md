<img src="docs/assets/ohjaa.svg" alt="ohjaa · Shared instructions for agents" width="100%">

# How do I stop repeating the same correction?

**Ohjaa keeps the rules you choose and writes them into the instruction
files your coding agents already read.** Tell Claude Code, Codex, pi and
opencode to ask before adding a dependency, without maintaining four copies
by hand.

## Install

On macOS or Linux (including WSL), use Git and [rustup](https://rustup.rs/).
The checkout pins Rust 1.98.

```sh
git clone https://github.com/false-systems/ohjaa.git
(cd ohjaa &&
  cargo install --locked --path .)
```

Build from source for this workflow. The v0.9.0 binary still uses an older
model for team knowledge.

## See it

You or an agent can propose a rule. This example saves a **pending**
proposal for your account, outside the repository:

```sh
ohjaa propose --scope mine \
  --id ask-before-new-deps \
  --kind decision \
  --origin "Code review" \
  "Ask before adding a dependency."
ohjaa review --list
```

Look for `ask-before-new-deps` in the waiting list. No instruction file
has changed.

<img src="docs/assets/see-it.svg" alt="A proposed rule waits for you to accept it. Existing Ohjaa blocks refresh immediately. Use apply for first setup." width="100%">

## Use

**A person decides.** At your terminal, run `ohjaa review`. Dismiss the
example if you don't want the rule. Accepting it commits the rule to
Ohjaa's local Git history and **immediately updates any instruction
blocks Ohjaa already manages**. Agents should never decide for you.

**First setup:** Ohjaa needs an [existing global instruction file](docs/reference.md#apply-the-agents-own-instruction-files)
outside a Git repository. If your agent has none, create an empty one.
Preview the initial setup, including any other current rules:

```sh
ohjaa apply --dry-run
```

If the preview is right, run `ohjaa apply`. It updates marked blocks in
the agents' global instruction files **and Git's global excludes file**.
Start a new session to pick up the instructions. `ohjaa apply --undo`
reverses those file changes without deleting your decisions.

| Where does the rule belong? | Example | How it reaches an agent |
| --- | --- | --- |
| `mine` | Ask before adding a dependency. | `ohjaa apply` |
| `machine` | Builds run in a local VM. | `ohjaa apply` |
| `repo` | Run this project's integration tests before pushing. | `ohjaa lessons` |

For a repository rule, preview with `ohjaa lessons --dry-run` first. Review
the resulting `AGENTS.md` edit before committing it.

Run `ohjaa list` to see current knowledge, `ohjaa check` to flag entries
that may be stale and `ohjaa doctor` to spot files that differ from what
`apply` would write. [See the briefing](docs/reference.md#the-briefing) for
how long lists are shortened and which decisions are kept in full.

## What it does not do

Ohjaa works locally. It doesn't start agents, run project checks, block
commits or publish rules. An instruction guides the agent; it can't enforce
a policy. The interactive terminal requirement helps prevent accidental
acceptance, but a program can imitate a terminal. [How decisions are recorded](docs/reference.md#agents-propose-a-person-decides).

## How it fits

<img src="docs/assets/loop.svg" alt="Toimija shows where work stopped. Sykli checks a change. Ohjaa supplies rules. Vessa traces a commit." width="100%">

Each tool works on its own. [Try one change with all four](https://github.com/false-systems/toimija/blob/main/docs/first-loop.md) or explore
[Toimija](https://github.com/false-systems/toimija),
[Sykli](https://github.com/false-systems/sykli) and
[Vessa](https://github.com/false-systems/vessa).

## More

[Reference](docs/reference.md) · [Knowledge files](docs/knowledge-node-v1.md) · [Concepts](docs/ontology.md) · [Agent guide](AGENTS.md) · [MIT licence](LICENSE)

<p align="center"><sub>Part of <a href="https://false-systems.com">False Systems</a> · computing as craft</sub></p>
