# Contract: `ohjaa-sessions.v1`

> **Status:** spec, 28 December 2026. Producer: `ohjaa export-sessions
> [--scope <path>]… <file>` (new in WP-12-O; no producer existed before —
> contract register E-17, owner answer OQ-4). Consumer: vessa, which takes the
> file with `--input` (`vessa src/import.rs` `parse_export`, `link`).
>
> The document answers: **which sessions can ohjaa see right now, and what
> could it not read?** It is a session-link envelope with explicit coverage:
> a linked id is correlation, never proof of intent, progress, or causation.

## Top-level fields

| Field | Type | Meaning |
| --- | --- | --- |
| `schema` | string | always `ohjaa-sessions.v1`; the consumer requires exactly this string and refuses anything else |
| `sessions` | array | one linked record per session ohjaa can read (may be empty) |
| `unreadable` | array of strings | every gap in the coverage, each said in ohjaa's own words (may be empty) |

Both arrays are always present, even when empty: the consumer reads them
unconditionally and treats a missing one as an error, never as zero.

## A linked record (`sessions[]`)

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | the session's id, exactly as `toimija sessions --json` reports it |
| `agent` | string | the session's agent, exactly as toimija reports it (the argv's first element; `unknown` when toimija names none) |
| `usage` | array | the references a consumer matches: one receipt, `{ "agent", "session_id" }`, naming the same session exactly as ohjaa read it |

A record names **only** what ohjaa read: the session's id and agent, exactly
as `toimija sessions --json` reports them. The agent is the argv's first
element — normally the program's name, and a path when the session was
launched by one, as toimija recorded it. No worktree, no repository path, no
intent, no scope, no transcript words. This is the registered read scope of
the export's **records** (contract register E-17's open gap, registered here
per the owner's OQ-7 answer).

The `unreadable` gap statements are a different channel: diagnostics in
ohjaa's own words, and they may name the path that was asked (`--scope`) or
the file that failed — as every ohjaa diagnostic does, and as
`ohjaa-pending.v1`'s `unreadable` names proposal paths. They carry no
session data.

A session two scans list — the clone's own scan and the outside-repositories
scan, say — is one record, not two; records are deduplicated by their
`(agent, id)` pair. The same id under two different agents is two sessions
and stays two records.

## Where the sessions come from

The scans are the ones `ohjaa brief` makes, through ohjaa's one registered
session read, `toimija sessions --json` (contract register E-11):

- the clone the command runs in (when it runs in one),
- each `--scope <path>` clone, each clone once,
- the sessions outside any repository (`toimija sessions --json
  --outside-repos`).

Toimija owns the judgment of who is live and already leaves out sessions
whose process is provably gone; ohjaa parses, and reports what it parsed. A
`--scope` path that lies in no repository is a named gap, not a silent skip.

## Coverage and exit codes

Failed coverage is never rendered as an empty result. Every gap is said
three times: in the document's `unreadable`, on stderr, and in the exit code.

| Exit | Meaning |
| --- | --- |
| `0` | written, and every scan was whole (`unreadable` is empty) |
| `1` | it could not run, or the file could not be written; no document is written |
| `2` | wrong usage |
| `4` | written, but not whole: a scan could not look, or looked only in part, or a `--scope` lies in no repository; each gap is named in `unreadable` |

A scan that could not look at all still leaves the document written with
what the other scans read, and names itself in `unreadable` — what could not
be read is said, never rendered as absent. The gap names the scan and why it
is not whole: toimija's own coverage reason, else the first warning it gave,
else the bare verdict — a degraded scan that explains itself only through
warnings keeps its diagnostic. The file is written whole, in one publish,
only after the document is built; a bare relative file name is made absolute
against the current directory first.

## How the consumer reads it (pinned by vessa)

Vessa's `parse_export` (`vessa src/import.rs:881-900`) requires `schema ==
"ohjaa-sessions.v1"`, reads `sessions[]` and `unreadable[]`, and refuses the
file otherwise — a refused file is a warning, never counted as zero. Its
`link` (`vessa src/import.rs:809-833`) attaches a record to each session it
read whose `(agent, id)` exactly equals a receipt's `(agent, session_id)`,
and warns for every record that names no session it read and for every
`unreadable` entry. It never echoes a record's contents other than its `id`.

**Known gap — two identity spaces.** Ohjaa names sessions by toimija's
marker id (`<unix-secs>-<pid>`); vessa links against the agent-native session
ids it reads from transcripts. The two spaces are distinct (E-11 is
unversioned; D-07 owns the native grammar), so a link fires only where the
identities agree, and everything unmatched is said by the consumer, never
guessed. Ohjaa does not read agent transcripts — vessa is the one reader of
agent conversations — so ohjaa cannot name native ids itself.

## Rules a consumer relies on

1. A linked id is correlation, never proof of intent, progress, or causation.
2. A missing piece is said in `unreadable`, never guessed and never zero.
3. A consumer that does not understand the document must say so, never
   render it as an empty listing.
4. The field names above are pinned by a test in `src/export.rs`
   (`the_v1_document_keeps_the_field_names_its_reader_uses`); renaming one
   breaks the consumer silently, so a rename means a new schema version.
