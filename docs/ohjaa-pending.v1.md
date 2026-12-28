# Contract: `ohjaa-pending.v1`

> **Status:** spec, 28 December 2026 (WP-12-O; contract register E-13).
> Producer: `ohjaa review --list --json`. Consumers: toimija (`src/pending.rs`
> `read_ohjaa`/`ohjaa_from`), vessa (`src/cockpit.rs` `decisions`), leon
> (`src/brief.rs`).
>
> The document answers: **what waits for a person's decision on this machine,
> and what could not be read?** Failed coverage is never rendered as an empty
> result: unreadable proposals are named in `unreadable` and in the exit code.

## Top-level fields

| Field | Type | Meaning |
| --- | --- | --- |
| `schema` | string | always `ohjaa-pending.v1` |
| `waiting` | array | the proposals waiting for a decision, in review order (may be empty) |
| `unreadable` | array of strings | each proposal that could not be read, named with why (may be empty) |

Both arrays are always present in the emitted document, even when empty.

## A waiting entry (`waiting[]`)

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | the node's id |
| `kind` | string | `decision`, `fact`, `taste` or `lesson` |
| `scope` | string | `repo`, `mine` or `machine` |
| `repo` | string | the repository path, present only for a repo-scoped proposal (omitted otherwise) |
| `title` | string | the body's first non-empty line, or the id when the body has no words |

The order is the review order `ohjaa review` decides in: what each proposal
may repeat (a possible duplicate) is derived now, and each sits right after
that one (`src/duplicates.rs`); inside a repository, that repository's items
come first, then mine and machine, then each other repository's.

## Coverage and exit codes

| Exit | Meaning |
| --- | --- |
| `0` | listed, and every proposal could be read (`unreadable` is empty) |
| `4` | listed in part: each unreadable proposal is named in `unreadable` and on stderr; or nothing is reviewed because what the home's history holds cannot be read — then no document is printed, only the stderr diagnostic |
| `1` | it could not run |
| `2` | wrong usage |

A consumer must accept exit `4` with a document: the readable proposals and
the unreadable are both in the JSON, so neither is thrown away (toimija does
exactly this). Exit `4` with no document means nothing could be listed at
all — a gap, never an empty day.

## How the consumers read it (verified in code)

- **vessa** (`src/cockpit.rs` `decisions`) checks `schema ==
  "ohjaa-pending.v1"` and skips the document otherwise; it reads
  `unreadable[]` as warnings and `waiting[].{kind,id,scope}` as attention
  items.
- **toimija** (`src/pending.rs` `read_ohjaa`) runs the command, accepts exit
  `0` or `4`, and parses `waiting[]` (`id`, `scope`, `repo`, `title`) and
  `unreadable[]` as gaps. It does **not** check the `schema` string — its
  struct ignores unknown fields — so a future `ohjaa-pending.v2` would be
  parsed as v1 until toimija learns it. Registered here so the drift is
  visible, not silent (contract register E-13's migration note).
- **leon** (`src/brief.rs`) runs the command expecting `ohjaa-pending.v1`.

## Rules a consumer relies on

1. A waiting proposal is a request for a person's decision, never a decision
   already made.
2. A missing piece is named in `unreadable`, never guessed and never zero.
3. A consumer that does not understand the document must say so, never
   render it as an empty queue.
