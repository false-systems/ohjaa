# ohjaa's contracts

> **Status:** register, 28 December 2026 (WP-12-O, companion to the
> false-brain contract register §6.3/§6.7 and §10). This file registers every
> contract edge ohjaa produces or reads, and points to the spec of each.
> Per the owner's OQ-7 answer, the reads are registered here with their read
> scope; the workspace-wide read-scope register itself is produced in
> false-brain.
>
> **The consistency rule** (register §3) applies to every edge below: a
> document, record or occurrence establishes consistency and content identity
> of evidence — never execution, authorship, permission, progress, or
> provenance.

## Produced

| Contract | Producer | Consumers | Spec |
| --- | --- | --- | --- |
| `ohjaa-pending.v1` | `ohjaa review --list --json` | toimija (pending), vessa (cockpit), leon (brief) | [ohjaa-pending.v1.md](ohjaa-pending.v1.md) |
| `ohjaa-applied.v2` (current), `ohjaa-applied.v1` (legacy, dual-read) | `ohjaa apply` | ohjaa `apply --undo` (intra-tool) | [ohjaa-applied.v2.md](ohjaa-applied.v2.md) |
| `ohjaa-sessions.v1` | `ohjaa export-sessions <file>` | vessa (`--input`) | [ohjaa-sessions.v1.md](ohjaa-sessions.v1.md) |
| `knowledge-node.v1` | the home's node files, written by ohjaa's decisions | ohjaa; vessa (briefing text line `Knowledge (ohjaa, knowledge-node.v1):`) | [knowledge-node-v1.md](knowledge-node-v1.md); reference implementation `crates/knowledge-node`, frozen fixtures `fixtures/knowledge-node.v1/` — never edited; a change to what a valid node is means `knowledge-node.v2` |
| `sdlc.knowledge.proposed`, `sdlc.knowledge.accepted` | ohjaa's decision path (`src/occurrence.rs`) | leon (Ohjaa home scan) | [knowledge-occurrences.md](knowledge-occurrences.md) |
| Briefing text and block marks (prose contract, D-14) | `ohjaa brief`, `brief --write`, `lessons` | vessa (import), repo files | `docs/reference.md`; the marks are `<!-- ohjaa:knowledge begin: … -->` blocks and `<!-- lesson: ` lines. Per the owner's OQ-4 answer, **vessa follows ohjaa's actual markers** — ohjaa's marks do not change (WP-12-V pins the reads on vessa's side) |

## Read (read-scope register, per the owner's OQ-7 answer)

| Read | Version | Where ohjaa reads it | Read scope |
| --- | --- | --- | --- |
| `toimija sessions --json` (and `--outside-repos`) | **unversioned** — no `schema` field exists (register E-11) | `src/scan.rs` (`scan_repo`, `scan_outside`); used by `brief`'s perimeter and by `export-sessions` | the sessions toimija lists (`id`, `agent`, `name`, `role`, `worktree`, `branch`, `work`, `intent`, `scope`, `liveness`, `pid_check`, `last_seen_at`, `found`), plus `warnings[]` and `coverage{status,reason}`. Toimija owns the judgment; ohjaa parses and reports, and keeps stale sessions of older toimija versions rather than pruning on silence. **The shape changes only through a version/negotiation path (D-10, OQ-5 — WP-12-T's scope), with dual-read consumers; registered here before any change.** |
| `toimija enter --identity --json` | `toimija-identity.v1` (register E-08) | `src/perimeter.rs` | the repository's identity packet (`repo` object); any failure degrades to an unknown role, never a guess |
| `harness.v1` profiles | `harness.v1` (register E-26) | `src/harness.rs` | only ohjaa's own facet, `instructions`; discovery paths are toimija's |
| git (local CLI) | n/a | `src/gitconfig.rs`, `src/home.rs`, `src/history.rs` | repository layout, git's global config, the home's history — read-only, counted in the git-process budgets (`tests/config_home.rs`) |

Ohjaa reads no other tool's private state: no receipts, no session markers,
no transcripts (vessa is the one reader of agent conversations), no other
tool's state directories.

## Where the specs live

Each produced contract has its spec beside this file; the false-brain
contract register (E-13…E-18) cites them. A shape change to any produced
contract means a new version, dual-read during negotiation, and no silent
legacy removal (D-10; the WP-12 migration rule).
