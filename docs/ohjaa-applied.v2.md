# Contract: `ohjaa-applied.v2` (current) and `ohjaa-applied.v1` (legacy)

> **Status:** spec, 28 December 2026 (WP-12-O; contract register E-14).
> Producer and consumer: ohjaa itself — `ohjaa apply` writes the record,
> `ohjaa apply --undo` reads it. Intra-tool, but versioned and dual-read, so
> the format is specified here.
>
> **v2 is current** since WP-09 landed on main (PR #146, merge `4682c9f`,
> 2026-12-28): every managed block carries a hash, and undo verifies it
> before stripping. **v1 is legacy**: records without hashes, read as legacy
> with the limitation said. The register was drafted before the landing and
> names v1; the code on main is the authority.
>
> The file answers: **what did apply change outside the home, so that undo
> can put back exactly what was there?** It is placement and recovery
> metadata, not knowledge authority; stale data cannot restore wrong bytes.

## The file

`applied.toml` in the home (`~/.config/ohjaa/applied.toml`), written by
`ohjaa apply` before each change it makes (so an apply that fails midway can
still be undone), and removed by `ohjaa apply --undo` once everything is
taken back. It is written in ohjaa's flat TOML subset (`src/flat_toml.rs`):
comment lines, blank lines, and `key = "value"` pairs at the top level —
valid TOML that any TOML reader reads the same way; anything outside the
subset is an error naming its line, never skipped.

```toml
# What `ohjaa apply` changed outside the home, so that `ohjaa apply --undo`
# puts back exactly what was there. Written by apply; removed by --undo.
schema = "ohjaa-applied.v2"
ignore_file = "/Users/yair/.config/git/ignore"
ignore_blank = "false"
ignore_newline = "true"
ignore_hash = "fnv1a64:0123456789abcdef"
instructions_claude = "/Users/yair/.claude/CLAUDE.md"
instructions_claude_blank = "true"
instructions_claude_newline = "true"
instructions_claude_hash = "fnv1a64:fedcba9876543210"
```

## `schema`

| Value | Meaning |
| --- | --- |
| `ohjaa-applied.v2` | current: every recorded block carries a `_hash`; undo verifies each hash before stripping the block |
| `ohjaa-applied.v1` | legacy: no block hashes; undo verifies what it can — the markers and flags alone — and says so on stderr |
| absent | read as v2 (a record with no schema key predates the key) |
| anything else | an error naming the file: "unknown record schema …; fix it by hand or remove it" — never guessed |

The schema passes through on write: a legacy record stays labeled
`ohjaa-applied.v1` until every recorded block carries a hash, so no block is
ever stripped under a v2 label that implies a verification it did not get. A
new record is v2. Unknown keys pass through unread and are written back.

## Keys

All values are strings; flags are the words `"true"` / `"false"`.

| Key | Meaning |
| --- | --- |
| `ignore_file` | git's global excludes file the ignore block was written into |
| `ignore_created` | the file did not exist before apply |
| `ignore_blank` | apply added a blank line before the block |
| `ignore_newline` | the file ended with a final newline before apply |
| `ignore_folder` | the outermost folder apply made for the file; undo takes it out again once nothing else is in it |
| `ignore_hash` | v2: the hash of the ignore block as apply wrote it |
| `zshrc`, `zshrc_replaced`, `zshrc_blank`, `zshrc_newline`, `zshrc_created` | the `~/.zshrc` line an earlier apply wrote (which ran `ohjaa shell-init`, a command this ohjaa does not have), the lines it replaced, and the placement flags; apply takes the line out, undo puts back what it replaced |
| `instructions_<agent>` | the first instruction file apply wrote a knowledge block into, for the agent `<agent>` (e.g. `instructions_claude`) |
| `instructions_<agent>_2`, `_3`, … | each further file of the same agent, in its own numbered slot (the agent's folder moved between applies) |
| `<slot>_blank`, `<slot>_newline` | placement flags of that slot's file |
| `<slot>_hash` | v2: the hash of that slot's managed block as last written |

## The block hash (v2)

`fnv1a64:<16 lowercase hex>` — a stable 64-bit FNV-1a over the managed
block's bytes (begin marker line through end marker line, each followed by
`\n`), spelled out in full so it is stable across versions and platforms. It
is an **edit tripwire kept in the person's own home, not a security
boundary**: the block as apply wrote it is hashed at apply and verified at
undo, so an edit inside the block is refused rather than destroyed.

Placement flags (`_blank`, `_newline`, `_created`) are **first-wins**: undo
restores what the *first* apply added around the block. A `_hash` is
**last-wins**: it tracks the latest write, so a re-apply that changed the
block does not make every later undo refuse. When ohjaa itself rewrites a
block (a decision, a brief), `refresh_block_hash` updates the recorded hash
— the tripwire catches person edits, not ohjaa's own writes.

## Undo's verification and refusal

- **v2:** before stripping a block, undo re-reads it and compares its hash
  with the recorded one. A mismatch — the block changed since apply wrote
  it — is refused, not destroyed: the block is left in place, said on
  stderr, its exact record keys stay so a later undo can take it back, and
  the exit code is 4 (partial). Key sets, not prefixes: the slot
  `instructions_claude` never keeps the unrelated `instructions_claude_2`.
- **v1 legacy:** no hashes exist; undo verifies the markers and flags alone,
  says so on stderr ("the record is ohjaa-applied.v1 (legacy)…"), and any
  hashes written since (by a later apply's refresh) are verified.
- A key absent from the record says nothing was changed there: for the
  ignore file and `~/.zshrc` it is kept as it is, never guessed.
- **The instruction files are the exception.** Undo also examines the file
  each agent reads *now*, even when no slot records it (the agent's folder
  may have moved since apply). A block there carrying apply's own begin
  marker (`<!-- ohjaa:knowledge begin: mine and machine`) is taken back in
  place — verified by that marker alone, with no recorded hash — while any
  other block (`brief --write`'s, a person's) is left untouched and said.
  A recorded file that cannot be read as a whole refuses undo; any other
  unreadable file is said and skipped, and the rest is undone.

## Rules a reader relies on

1. The record is recovery metadata, never knowledge authority; what it
   cannot verify, it says, and refuses rather than destroys.
2. A missing key means "no change recorded" for the ignore file and
   `~/.zshrc` — never "no change happened"; the instruction files are read
   as they are now, marked blocks and all (see above).
3. An unknown schema is an error naming the file, never a guess.
