# Contract: `sdlc.knowledge.proposed` and `sdlc.knowledge.accepted`

> **Status:** spec, 28 December 2026 (WP-12-O; contract register E-18).
> Producer: ohjaa (`src/occurrence.rs`). Consumer: leon, which scans the
> ohjaa home (`leon src/store.rs` `scan("Ohjaa home", …)`, `src/raw.rs`
> reading `<home>/occurrences/*.json` and parsing `("ohjaa",
> "knowledge.proposed" | "knowledge.accepted")`).
>
> The occurrences answer: **a proposal was saved / a decision's home commit
> succeeded, for this knowledge id.** They are raw facts — consistency and
> content identity of evidence, never authorship, execution, permission,
> progress, or provenance (ARC-011, D-12). Only the knowledge id, scope, kind
> and opaque keys leave the decision path, never text or local paths.

## The envelope

Each occurrence is one JSON file, `<home>/occurrences/<id>.json`, in the
vendored false-protocol v0.2.1 envelope (`src/occurrence/protocol.rs`);
unknown fields are refused at the envelope (`deny_unknown_fields`).

| Field | Value |
| --- | --- |
| `id` | see below; the file name is `<id>.json` |
| `timestamp` | RFC 3339 UTC, second precision |
| `source` | `"ohjaa"` |
| `type` | `"knowledge.proposed"` or `"knowledge.accepted"` |
| `severity` | `"info"` |
| `outcome` | `"success"` |
| `correlation_keys` | array of strings, omitted when empty; see below |
| `causation_id` | `knowledge.accepted` only, when the proposal is verified: the proposal occurrence's id |
| `enrichment_state` | `"raw"` |
| `data` | the payload, below |
| `schema_id` | `"sdlc.knowledge.proposed"` / `"sdlc.knowledge.accepted"` — always `"sdlc.<type>"` |
| `schema_version` | `"1"` |

An occurrence is valid only when its id is non-empty, its timestamp is RFC
3339, `schema_id == "sdlc.<type>"`, `schema_version == "1"`, `source ==
"ohjaa"`, and the vendored `sdlc.v1` dictionary lists the event for ohjaa
(`src/occurrence/sdlc.rs`); the store refuses to write anything the
dictionary does not permit ohjaa to produce.

## The payload (`data`)

Exactly three keys, for both kinds:

| Key | Meaning |
| --- | --- |
| `id` | the knowledge node's id |
| `scope` | `repo`, `mine` or `machine` |
| `kind` | `decision`, `fact`, `taste` or `lesson` |

The allowlist is the vendored dictionary's (`vendor/sdlc.v1/sdlc.v1.vectors.json`,
`payloads.knowledge.proposed` / `payloads.knowledge.accepted`): required
`[id, kind, scope]`, no optional keys, and forbidden `repository`, `path`,
`prompt`, `message`, `review_text`, `credentials`, `body`, `text` — payload
contracts are allowlists, and unknown keys are errors. No node text, no
paths, no repository names ever appear in the payload.

## Ids and correlation keys

- **Item key** (first correlation key): `repo-<hash>-<id>` for a repo-scoped
  node, where `<hash>` is FNV-1a-64 over the repository path's bytes (clone
  paths are scope keys and never appear in the event); otherwise
  `<scope>-<id>` (e.g. `mine-rust-only`).
- **`knowledge.proposed` id:** `proposed-<item-key>-<stamp>-<serial>`, where
  `<stamp>`/`<serial>` are the proposal file's modification time and inode
  (creation time off unix) — read before the file is removed, so replacing
  or editing the file between proposal and decision breaks the link rather
  than forging one.
- **`knowledge.accepted` id:** `accepted-<item-key>-<now>-<pid>`.
- **Operation key:** when the command runs inside a toimija session
  (`TOIMIJA_SESSION` of the shape `<digits>-<digits>`, with
  `TOIMIJA_WORK_STARTED_ID == "work-<key>"` and `TOIMIJA_REPO_ROOT` naming
  the same clone for a repo-scoped node), the session key is added — a
  correlation, never proof of causation.
- **Work id:** a valid `TOIMIJA_WORK_ID` (`wid.` + 32 lowercase hex) is added
  to `knowledge.proposed`; `knowledge.accepted` carries over a single valid
  work id from the proposal it causally follows.
- **`causation_id`:** `knowledge.accepted` names the proposal occurrence only
  when the proposal file is unchanged since it was saved and the stored
  proposal occurrence verifies (valid envelope, matching id and type, no
  causation of its own, same payload, same item key). A later decision
  belongs to the exact proposal, not to the session somebody happened to
  open the queue from.

## When each is published

- **`knowledge.proposed`** is emitted when the proposal is saved. It is
  best-effort: a write failure is said on stderr and never blocks the
  proposal.
- **`knowledge.accepted`** is prepared at decision time and published **only
  after the decision's home commit has actually succeeded** — acceptance is
  effective only once the home's history records it.

The store publishes no-clobber (a uniquely named temporary file, then one
atomic no-clobber hard link, dirfd-relative, never following a link), keeps
at most 200 files, evicting the oldest valid occurrences past the budget, and
never replaces another writer's file.

## Rules a consumer relies on

1. An occurrence is a raw fact of consistency, never proof of authorship,
   execution, permission, progress, or provenance; a correlation key is a
   pointer, never causation.
2. `knowledge.accepted` without a succeeding home commit does not exist;
   acceptance is effective only in the home's history.
3. A missing or unreadable occurrence is a gap, never a zero count.
