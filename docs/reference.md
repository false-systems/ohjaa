# ohjaa reference

Exit codes: 0 done; 1 failed; 2 wrong usage; 3 refused; 4 partial; 75 busy.
A lock timeout exits 75 before that change is written. In interactive review,
earlier decisions stay committed; the error reports how far the review got.
With `--json`, command errors on stderr have `code`, `message` and `cause`.
A report on stdout can still carry warnings. A partial report is not complete.


This is the detail behind the [README](../README.md): what knowledge is, what
each command does, and where ohjaa keeps what. `ohjaa <command> --help` gives
the flags and exit codes of each command.

Contents:

- [Knowledge](#knowledge)
- [Commands](#commands)
- [Agents propose, a person decides](#agents-propose-a-person-decides)
- [Apply: the agents' own instruction files](#apply-the-agents-own-instruction-files)
- [The briefing](#the-briefing)
- [Repo knowledge: the repository's own AGENTS.md](#repo-knowledge-the-repositorys-own-agentsmd)
- [Check: keeping it true](#check-keeping-it-true)
- [Boundaries in full](#boundaries-in-full)
- [Tests](#tests)
- [What it will never do](#what-it-will-never-do)

## Knowledge

Knowledge is what the people an agent works for know and have decided:
decisions, facts, taste and lessons. Each piece is a node, one per file, in
the [`knowledge-node.v1`](knowledge-node-v1.md)
format: TOML frontmatter, then the body an agent reads.

```
+++
id = "containers-run-in-podman"
kind = "fact"
status = "current"
as_of = 2026-11-10
origin = ["an agent tried docker twice and stalled"]
holds_while = ["command:podman"]
+++
Containers run in podman on this machine. There is no docker.
```

- `kind` is `decision`, `fact`, `taste` or `lesson`.
- `status` is `proposed`, `current`, `superseded` or `retired`.
- `origin` is why the node exists: the correction, decision or outcome
  behind it.
- `holds_while` names what must stay true for the node to hold:
  `command:<name>` (a command on PATH) or `path:<path>`.
- `refines` names a node this one narrows or builds on; `supersedes` names
  nodes of the same scope that it replaces.

A node's scope, meaning whose it is, is the directory it lives in:

| Scope | Lives in | Changes by |
|---|---|---|
| repo | `<repo>/AGENTS.md`, its `## Lessons` section; the home keeps each node, with its why, in `lessons/<clone>/` | a person's decision, then `ohjaa lessons` in a working copy and a commit |
| mine | `mine/` in the home | a person's decision |
| machine | `machine/` in the home | a person's decision |

The home is `$XDG_CONFIG_HOME/ohjaa`, by default `~/.config/ohjaa`. The state
folder is `$XDG_STATE_HOME/ohjaa`, by default `~/.local/state/ohjaa`, and
holds only the proposals.

**A node takes effect only once it is committed in the home.** The home is a
local git repository, and what reaches an agent is what its HEAD holds:
`accept`, `retire` and `confirm` write a node and commit it there. A node
file the history does not hold as it is (one written into `mine/` by hand,
one edited or deleted, or one a decision wrote whose commit failed) reaches
no agent as it is: agents get what the history holds of it, or nothing.
`check`, `brief`, `apply`, `doctor`, `list` and `lessons` name each such
file, say how to resolve it (decide it with `ohjaa review`, or undo the
edit), and exit 4. `apply` never commits one. This keeps out an edit by
mistake, not an agent set on it: an agent with shell access to this account
can still commit in the home itself. `git -C ~/.config/ohjaa log` is the
record of what was decided, and by whom.

Knowledge is ordered **repo → mine → machine**, then **decision → fact →
taste → lesson**. A personal node never supersedes a shared one, and shared
knowledge never builds on personal knowledge. The format also defines a
fourth scope, `ours`, for a team's knowledge; ohjaa keeps none, and reads and
writes only the three above. Ohjaa defines the format and those rules in
[knowledge-node-v1.md](knowledge-node-v1.md). The reference implementation
is the crate `crates/knowledge-node` (package `ohjaa-knowledge-node`), and the golden fixtures are in
`fixtures/knowledge-node.v1/`. [ontology.md](ontology.md) says what the
concepts mean.

## Commands

| Command | What it does |
|---|---|
| `ohjaa apply` | Writes the knowledge into each agent's own instruction file, and an ignore block into git's global excludes. `--dry-run`, `--undo`. |
| `ohjaa doctor` | Reports what differs from what `apply` would make it. Read-only. |
| `ohjaa propose` | Proposes a node. It waits until a person decides. |
| `ohjaa review` | Goes through what waits for a decision, from any folder, one at a time; a hand edit as what it changed. A person only. `--list` only lists them; `--list --json` emits the waiting list as `ohjaa-pending.v1`. |
| `ohjaa accept <id>`, `reject <id>` | Decide one proposal. A person only. |
| `ohjaa retire <id> --why <why>` | Retires a current node, or a superseded one whose every successor is retired. It is kept, with its why. A person only. |
| `ohjaa confirm <id>` | Confirms that a node still holds, as of today. A person only. |
| `ohjaa list` | Lists the knowledge that applies here. `--all` includes superseded and retired nodes. |
| `ohjaa check` | Validates every node, and flags what may no longer hold. `--strict`, `--budget`. |
| `ohjaa lessons [<path>]` | Writes the repository's lessons into the `AGENTS.md` of the working copy it runs in, or the one `<path>` is in, for you to commit. `--dry-run`. |
| `ohjaa brief` | Prints the briefing for the repository it runs in. `--scope`, `--agent`, `--knowledge-only`, `--write`. |
| `ohjaa export-sessions <file>` | Writes the sessions ohjaa can see right now as an `ohjaa-sessions.v1` document — linked session records with explicit coverage — for a consumer to read with `--input`. `--scope`. Read-only; it changes nothing but the file it is pointed at. [Spec](ohjaa-sessions.v1.md). |

Exit codes mean the same everywhere: `0` done; `1` it could not run, or
`check` found errors; `2` wrong usage; `3` refused; `4` done in part, or
something could not be read or written safely. Ohjaa never shows a failed read
as an empty result, or as done: a node that cannot be read is named by every
command that reads it, and `list`, `brief`, `apply` and `doctor` exit 4
(`check` counts it an error). When a proposal or `brief --write` detects a
link, an outside or unresolvable target, or incomplete target knowledge
coverage before publication, it exits 4 and does not publish that target.
These are detected-condition guarantees, not protection against every
pathname race; see [Pathname and cleanup limits](#pathname-and-cleanup-limits).

## Agents propose, a person decides

```bash
ohjaa propose --scope mine --id code-is-rust --kind decision \
      --origin "said three times in one week: 'we do not use Python here'" \
      "Code is Rust."
ohjaa review
```

- `ohjaa propose` writes a proposal to `proposals/` in the state folder,
  **outside every repository**. An agent's draft never lands in a shared
  repository by itself. The body can come from stdin (`-`). `--repo <path>`
  names the repository of a repo proposal when it is not the current one: a
  folder in it. A path in no repository, and `--repo` with `mine` or
  `machine`, are wrong usage.
- Proposal publication is anchored at the state home and walks every
  component below it without following a link, at open time; missing
  directories are created in the same walk. The temporary file is uniquely
  named and opened no-follow, and the publication (atomic no-clobber hard
  link for a new file, atomic rename for an existing regular file) is
  dirfd-relative, so no pathname swap of any ancestor can redirect it. A link
  detected in the state tree, at the old temporary name, at any component
  below the anchor, or at the destination — before or during publication — is
  named and refused with exit 4; the detected link and its target are left
  alone. Two cooperative writers for the same destination and id have one
  winner, not a last-writer overwrite. See
  [Pathname and cleanup limits](#pathname-and-cleanup-limits) for what remains
  pathname-based.
- `ohjaa review` lists, beside the proposals, each node file the home's
  history does not hold as it is: accepting it makes it what agents get
  (current as of today, unless the file retires the node), and rejecting it
  removes a new file, or puts back what the history holds.
- It does so from any folder, for everything waiting on this machine: the
  proposals of every scope and of every repository, and every repository's
  lessons in the home (`lessons/<clone>/`) that a hand changed or wrote.
  Inside a repository, that repository's come first, then mine and machine,
  then each other repository's. Deciding a repository's item from another
  folder writes and commits exactly what deciding it in that repository does.
- `ohjaa review` (but `review --list`), `accept`, `reject`, `retire` and
  `confirm` refuse to run unless stdin and stdout are terminals. That is the whole check: it refuses
  an agent run without a terminal, as agents usually run, and proves no
  person (see below).
- Accepting a node that supersedes another marks the old node `superseded`
  in the same step, and refuses outright if the result would not hold
  together. Nothing is deleted: retired and superseded knowledge keeps its
  time and its why.
- Repo knowledge then goes into the repository's own `AGENTS.md` with
  `ohjaa lessons`, and the person commits and pushes it like any change,
  through the repository's own review.

**How strong the person-only guard is.** It stops a careless agent. It does
not stop a determined one: a program can fake a terminal (`script -q
/dev/null ohjaa accept <id>` gets past it). The terminal check is a line an
honest agent does not cross, not a lock. Mine and machine have no other
gate. What an agent gets is what the home's history holds, so a file written
there by hand is not enough; a commit there is, and the history shows it.
Repo knowledge reaches a repository only in a commit, through that
repository's own checks and review.

### Review

`ohjaa review` shows one numbered proposal at a time: a readable title, its
scope, the complete rule and its sources, and what accepting it does.
Original spacing and code indentation are kept. Replacements, refinements and
possible duplicates are shown before the choice.

Each item is labelled with its scope and, for a repository's, the working
copy of its clone: `beta-docs  [lesson · repo · /home/you/projects/beta]`.
One whose clone is gone (its folder removed, or no repository now) is still
listed under the name it was filed by, never a repository above it, marked
`(no repository here now)`:
accepting it is refused, and rejecting it removes the proposal, or puts back
what the home's history holds of a lesson.

A node a hand changed is shown as what it changed against what the home's
history holds: the words of its text removed and added, with a few words
around each change and `…` for the rest, then each front-matter field that
changed, a list whose order changed shown whole as it was and as it is.
Spacing other than one space between words (indentation, two spaces, a tab)
is compared with the word after it. They are marked as git's plain word
diff marks them, readable without color, and painted red and green when
stdout is a terminal that shows color (`NO_COLOR` turns that off):

```
long-rule  [decision · mine]
    changed, but not by a decision: its history holds another version: ~/.config/ohjaa/mine/long-rule.md
    what changed ([-removed-], {+added+}):
      … builds run in the [-VM-]{+guest+} and after it many …
      origin: {+a hand said so+}
```

At a review card, `d` shows it whole. A node the history never held is
shown whole, as a proposal is.

- Type `a` to accept, `r` to dismiss, `s` or Enter to leave it for later,
  `d` for the original identifier and proposal file, or `q` to stop. Full
  action names and uppercase work too.
- Invalid input (`aq`, say) changes nothing and asks again. End of input
  stops without skipping the rest.
- Each decision is saved at once, with a short confirmation. A failure to
  write the history or an agent's instruction file is shown.
- Review decides the very file it shows, as it showed it: one changed since
  is refused, to be reviewed again. `ohjaa accept <id>` and `reject
  <id>` take the one of that id among the proposals and the knowledge with a
  home where they run (mine, machine, the repository it runs in); only when
  none is, the one among every other repository's lessons. Two of one id
  there are refused, naming their repositories: decide them with `ohjaa
  review`, or in the repository. So is any, not done (exit 4), while a
  folder of lessons it would search, or a file of that name, cannot be read.
- A folder of proposals that cannot be listed is a gap: review names it and
  exits 4, never an empty queue.
- The final summary counts the decisions and the proposals still waiting.
- `review --list` is read-only.
- Unreadable proposals make the review incomplete (exit 4), never an empty
  or complete queue; so does a node of the home, any repository's lessons
  too, whose committed text cannot be read, as it may be one waiting.

### Possible duplicates

Agents propose one lesson several times over, and every proposal costs a
person a review. A proposal whose title says mostly what the title of a
present node of its own scope says (of the same repository, for a repo one)
is shown right after that node, and marked a *possible duplicate* of it.
Present means current, or proposed and waiting before it.

- A node's title is its id: its words, lowercased, without filler (`a`,
  `the`, `and`, `with`, …), each with one common ending cut (`-ing`, `-ed`,
  `-es`, `-s`, `-e`).
- Two titles are near when they share at least two words, and the shared
  words are at least 60% of both (Dice's coefficient, 2·shared / (a + b) ≥
  0.6).
- The node a proposal refines, and those it supersedes, are not compared.

Nothing of this is stored, and nothing is refused: two distinct lessons can
have near titles. The person decides.

### The home's history

Proposals append the optional `TOIMIJA_WORK_ID` (`wid.` plus 32 lowercase
hex digits) as a local correlation key. Acceptance inherits that ID only
through a validated, unchanged proposal, never from the reviewer's current
work. This does not change the knowledge node or grant permission to accept.

The local `occurrences/` directory in the home retains up to 200 raw
knowledge events outside the decision history. A saved proposal emits
`knowledge.proposed`. An acceptance emits `knowledge.accepted` only after
the decision commit succeeds. The two events have different IDs. Their
first correlation key identifies the scoped item (including an opaque
clone discriminator for repo knowledge). A matching Toimija operation is
a separate key. The proposal file's version identifies the parent when
that record is still available; otherwise the link is omitted.

Events include the node ID, scope and kind, not the path, body or origin.
A storage failure warns without changing the decision. The vendored
`sdlc.v1` dictionary restricts what Ohjaa can publish. The raw event
envelope is vendored from FALSE v0.2.1, with no build dependency. Neither makes
a proposal current or authorize an agent to accept it.

Mine, machine and each repository's accepted lessons are versioned in the
home itself. The home is a local git repository with no remote. Ohjaa makes
it with its first commit, or uses the repository the home already is, and
never pushes it.

- Each decision (`accept`, `reject`, `retire`, `confirm`, and each one
  `review` makes) is one commit, with your git identity, saying what and
  why: `accept code-is-rust: Code is Rust.`, then the kind, the scope (for a
  repo node, its repository) and each `why:` of its origin. A retirement
  carries its `--why`. A rejected proposal changed nothing in the home: its
  commit is empty.
- `ohjaa apply` and `apply --undo` commit `applied.toml` the same way.
- A commit holds the files its decision or apply changed, named one by one,
  and nothing else: no stray file, no edit no decision made, nothing staged
  by hand.
- A decision that changed the home and whose commit fails (another git
  holds the index, no identity) is not in effect. It is said, and exits 4;
  what it wrote waits as a file the history does not hold, for `ohjaa
  review` to decide again. A rejected proposal changed nothing there: it
  stands, and that its commit failed is said.
- `git -C ~/.config/ohjaa log` is the history of what you decided.

Each decision that changes the home also writes a **decision envelope**:
`ohjaa-knowledge-decision.v1`, a content-addressed JSON document named by
its identity — `decisions/<scope>/sha256:<64 hex>.json`, and for repo
knowledge `decisions/repo/<clone-key>/sha256:<64 hex>.json` — committed in
the same commit as the node write, so it can never be silently left out of
the history. The envelope is written before the node file changes and
before the proposal is removed: when its write fails, nothing has changed
and the decision can be retried; and when a later write of the same
decision fails, the envelope is removed again, best effort through the
same no-follow walk the publish used — a removal that fails leaves the
file, which stays inert, since the projector and the writers read the
history's HEAD only. The envelope follows the shared CL-01
canonical form (compact
sorted-key JSON, no floats, no duplicate keys; the identity is SHA-256 over
the schema ID, a zero byte and the canonical bytes, with the `id` field
excluded from its own hash). It carries safe identifiers only — the node's
id, kind, status, date and supersedes, the action and the scope — never the
node's text, never an absolute path, never a machine name; the clone key
stays in the file's path. Each envelope links the previous heads of its
subject forward, so the envelopes of one subject form a chain ohjaa never
branches (the home's lock serializes its writers); hand-made siblings are
preserved and reported as a conflict, never guessed between. Envelopes are
append-only by ohjaa — a new decision is a new file, never an edit — and a
corrupt one is quarantined with a said gap, never rewritten. Envelopes are
read from the home's HEAD and from the disk alike — a folder HEAD still
holds but the disk has lost is read from HEAD — and each folder's envelopes
answer only for that folder's nodes: the same subject in two clones'
folders is two subjects, never a conflict, and one clone's envelope cannot
conceal another's missing provenance. The
reconciliation with the home's history stays as it was: the home remains
your local git repository, which you can rewrite by hand; ohjaa never does,
and `occurrences/` stays outside the commit allowlist. A node file with no
envelope is delivered exactly as before, said as a legacy import. None of
this changes what any command prints or exits today; the coverage and state
the projector derives ride on its new result shape alone.

One change happens at a time. Each decision, with its write, its commit and
the rewrite of the agents' blocks, holds the home's lock (`.git/ohjaa.lock`),
and so does apply. Decisions made at once become one commit each, in turn.

- The home's git holds the lock for as long as it runs. An ohjaa killed while
  it commits leaves its git to finish, in a process group of its own, and the
  next change waits for that git.
- The home's git runs no hook, no fsmonitor, no automatic gc or maintenance,
  and no signing, so nothing it starts keeps the lock after it. A hook that
  git's config defines by name (`hook.<name>.command`) still runs under git
  2.54, which has no switch for all of them. Git gives it `/dev/null` for
  stdin, so it cannot hold the lock either.
- An allowlist in the repository's own `.git/info/exclude` lets in only
  what ohjaa keeps there: `mine/`, `machine/`, `lessons/`, `decisions/`
  and `applied.toml`. The home holds no `.gitignore`. A `.DS_Store`, an editor's
  swap file or a file of your own beside them is never committed. A file
  whose name begins with a dot is never read as a node.

The readers and writers detect planted links in the home and state proposal
tree: `mine/`, `machine/`, `lessons/`, a clone's folder of lessons,
`proposals/` and its scope folders, node or proposal files, and publication
temporary files. A link detected before the relevant read, write, or remove
is named and refused as incomplete coverage (exit 4 where partial coverage is
reported); what the home's history holds is read instead, and nothing past a
detected link is offered for a decision. A detected `brief --write`
destination or temporary link is refused before publication, without
replacing that detected link or changing its target.

Every write and remove below the home or state anchor is component-wise
no-follow and dirfd-relative (see [Pathname and cleanup limits](#pathname-and-cleanup-limits));
the detections above remain as defense in depth and for the read paths, which
stay pathname-based.

A home whose `.git` is a file (a worktree) keeps the lock in the folder that
file names. A linked worktree keeps the allowlist there too, as
`ohjaa.exclude`, which the home's `git add` is given as its excludes file.
That file takes the global excludes file's place for that one command, so it
holds your own excludes file's lines (`core.excludesFile`, else
`~/.config/git/ignore`), read for each commit, and then the allowlist. The
repository's shared `info/exclude` is still read above both.

## Apply: the agents' own instruction files

Ohjaa keeps what it writes for you in its home and applies it from outside.
Apply installs nothing on a repository and writes nothing into a checkout.

```
~/.config/ohjaa/                    the home ($XDG_CONFIG_HOME/ohjaa)
  mine/ machine/                    knowledge
  lessons/<clone>/                  each repository's accepted knowledge
  decisions/<scope>/…               each decision's envelope (see below)
  applied.toml                      what apply changed outside the home, for --undo
  occurrences/                      raw knowledge events, outside the history
  .git/                             the home's history; never pushed
~/.config/git/ignore                git's global excludes (or core.excludesFile):
                                    a block marked "ohjaa apply" holding .sykli/ and .ohjaa/
each agent's own instruction file   a block marked "ohjaa:knowledge"
```

```bash
ohjaa apply --dry-run     # every change, none made
ohjaa apply               # make them, then commit in the home
ohjaa apply --undo        # put back what apply changed; the history stays
ohjaa doctor              # read-only; exits 4 on drift
```

`apply` makes two changes outside the home, and nothing else:

- **The knowledge block.** Mine and machine go into each agent's own
  global instruction file, from one source, the nodes as the home's history
  holds them.
- **The ignore block.** A marked block in git's global excludes file ignores
  `.sykli/` (sykli's receipts) and `.ohjaa/` (where an earlier ohjaa kept
  accepted lessons, untracked in a checkout), in every repository.

Every change is planned before any is made, and each is recorded in
`applied.toml` before it is made. So `--undo` puts back exactly what was
there, a missing final newline included, even after an apply that failed
midway. A folder apply made for git's excludes file goes with the file,
once nothing else is in it. What the record holds that `--undo` cannot take back stays in it,
and undo exits 4.

**The terminal's line, taken out.** An earlier ohjaa wrote one line into
`~/.zshrc` (`[[ -x <ohjaa> ]] && eval "$(<ohjaa> shell-init zsh)"`, under a
comment that names ohjaa). It runs `ohjaa shell-init`, which this ohjaa does
not have, so every new terminal would say so. `apply` takes that line out,
with its comment and the blank line it put before it, and its record forgets
it. The lines it once replaced (an earlier ohjaa launcher) are not put back.
`ohjaa doctor` reports such a line as drift, and `apply --undo` still takes
it back exactly as that apply recorded it. A line you wrote yourself that
runs `ohjaa shell-init` is yours: take it out by hand.

### Where each agent's block goes

Every agent reads its own global instruction file wherever it starts. Codex
and opencode stop at a repository's root, so a file in the folder above your
repositories does not reach them. `ohjaa apply` writes the block into each of
these that exists, and creates none:

| Agent | Its global instruction file (the first that exists) |
|---|---|
| Claude Code | `$CLAUDE_CONFIG_DIR` (else `~/.claude`)`/CLAUDE.md` |
| Codex | `$CODEX_HOME` (else `~/.codex`)`/AGENTS.override.md`, `AGENTS.md` |
| pi | `$PI_CODING_AGENT_DIR` (else `~/.pi/agent`)`/AGENTS.override.md`, `AGENTS.md`, `AGENTS.MD`, `CLAUDE.md`, `CLAUDE.MD` |
| opencode | `$OPENCODE_CONFIG_DIR` (else `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`)`/AGENTS.md` |

An agent that is set up but has no such file is named: create the file, even
empty, and apply again. A file inside a git repository gets no block: one
person's knowledge never goes into a file a repository shares. A bare
dotfiles repository (`git --git-dir=<dir> --work-tree=~`) has no `.git` above
the file, so ohjaa cannot see that the file is in it. Put a block of your own
in such a file and ohjaa leaves it alone.

The block is one line per current node, `kind: text`, in knowledge order,
without origins:

```
<!-- ohjaa:knowledge begin: mine and machine, written by `ohjaa apply` and after each decision, … -->
Knowledge (ohjaa): what the person you work for has decided and knows. …
- decision: Code is Rust.
- fact: Containers run in podman on this machine. There is no docker.
<!-- ohjaa:knowledge end -->
```

- Past its budget, 8,000 bytes ([The budget](#the-budget)), the block keeps
  every decision in full, then taste, lesson and fact while they fit, then
  counts the rest (``30 more: `ohjaa list` ``). Apply says so.
- After each decision the block is rewritten where it is, and only there. A
  block you take out stays out until the next apply.
- Apply records every file it writes a block into. Undo takes back each one,
  whatever the agents' variables say when undo runs.
- A block apply did not write (one from `brief --write`, or your own) is
  yours. Apply, each decision and undo leave it as it is and say so. A file
  holds one block.
- A file apply cannot read as a whole (two blocks, a marker without its
  partner) is named and skipped. The rest is applied, and apply exits 4. Every
  later apply, dry run and `ohjaa doctor` names the file again until you fix
  it by hand.

## The briefing

`ohjaa brief` prints the knowledge and context for the repository it runs
in. It is what an agent gets when it asks, and, in a repository, what
`ohjaa check` measures against the briefing's budget.

```bash
ohjaa brief                          # this repository
ohjaa brief --scope ../other-repo    # and the knowledge and context of another
ohjaa brief --agent codex            # leave out what Codex already reads
ohjaa brief --knowledge-only         # without the live perimeter
ohjaa brief --write notes/AGENTS.md  # write the knowledge as a block into a file
```

- Global knowledge is delivered once, not repeated for each repository.
- Every repository named by `--scope` adds its repo knowledge, labelled with
  its path, within a briefing budget of its own. A scope repository that is
  missing makes `brief` exit 4, never an empty success.
- `--write <file>` resolves the target file's own Git worktree and writes only
  that repository's knowledge as a generated block into an instruction file
  such as `CLAUDE.md` or `AGENTS.md`. The command's current repository never
  selects the knowledge: from repository A, a target in repository B receives
  B's knowledge. When checked before publication, a target outside a
  repository, or one whose repository or required knowledge coverage cannot
  be determined (including unreadable or unreviewed target knowledge), is
  refused visibly with exit 4 and is not published. A target whose path names
  `..` is refused with exit 4 (name it without `..`): a lexical containment
  check cannot see where the system resolves it once missing directories are
  created. Every component on the way from the repository root to the target
  is checked for links, so a planted intermediate link below the root is
  refused rather than followed; a link the target is reached through is
  refused when its resolution chain reaches a link inside a repository,
  checked at each link's real location as well as lexically, so an external
  link cannot hide a planted link inside a repository, whether directly or
  inside its own target chain (review rounds 1–4). Links above the root are
  the system zone (macOS's /var, /tmp) and are resolved, and git must name
  the same repository the walk found, so a link that redirects the target
  into another repository makes the two disagree and is refused.
- The write replaces only ohjaa's owned block and preserves every handwritten
  byte outside it in the non-racing case. The write is anchored at the
  repository root the walk found and git agreed with, pinned to that
  directory's identity as discovered: a root replaced before the write is
  refused with exit 4. Below the root, every component is opened without
  following a link, at open time, and missing directories are created in the
  same walk; the target read and the publication both go through the held
  parent directory, so no pathname swap of any ancestor can redirect either.
  Publication uses a unique same-directory temporary file opened no-follow,
  then atomic no-clobber publication for a new file or atomic rename for an
  existing regular file. A temporary or destination link — detected before
  publication or installed while the temporary file was being written — is
  refused with exit 4 and left alone; see
  [Pathname and cleanup limits](#pathname-and-cleanup-limits).
- No keyword matcher drops a decision.

### Pathname and cleanup limits

WP-01's guards were point-in-time pathname checks, and independent review
reproduced a parent swap against them: changing a brief target's parent
between a real directory and a symlink to an outside directory won the
guard/publication window and the outside directory received the knowledge
block. The component-wise no-follow rewrite (#142) closes that class
structurally for every write and remove:

- Every write is anchored at a trusted root — the config home, the state
  home, or a repository root resolved and agreed with git earlier in the same
  run — and every component below the anchor is opened with
  `openat(O_NOFOLLOW|O_DIRECTORY)`: a link at any component is refused at open
  time, not by inspection, and missing directories are created with `mkdirat`
  in the same walk.
- Once the parent directory is held by descriptor, the temporary file, the
  destination checks, the publish (`renameat`/`linkat`) and the cleanup
  (`unlinkat`) are all dirfd-relative: no pathname swap of any ancestor can
  redirect them. A destination link installed while the temporary file was
  being written is refused and preserved, never replaced.
- A repository anchor replaced after discovery — even by a real directory,
  which `O_NOFOLLOW` alone would not catch — is refused by a dev+ino pin
  verified when the anchor is opened.
- The temporary file's identity is re-verified before the publish, so an
  entry swapped for a link while the bytes were being written is refused,
  never published.
- The lock folder's link check is point-in-time, like every pathname check
  above an anchor: a folder swapped for a link between the check and the
  open can still redirect lock creation. The lock is the one operation
  whose agreement IS pathname resolution — every ohjaa must resolve the
  same path to share the lock — so it opens by pathname in one syscall
  rather than through a held descriptor.
- Two windows remain by construction, both between a check and the
  publish operation itself: a destination symlink installed between the
  final destination check and the `renameat` is replaced by the rename
  (its target is never written — rename does not follow it), and a
  temporary-name swap in the same instant before `renameat`/`linkat`
  publishes the substituted entry. Closing them would need operations
  that fail on a symlink at the destination or the source, which no
  syscall offers; the racer needs same-UID write access to the directory
  and could write the victim directly.

What remains pathname-based, by design:

- Components **above** an anchor resolve by pathname. For ohjaa's own homes
  that is the person's own config and state directories; for a repository
  anchor it is the root's own prefix. This is the same-UID boundary WP-01
  accepted: the racer needs write access to those directories and could write
  the victim directly, so it is not a privilege-boundary crossing.
- Creating an anchor itself (a first-run home, a lock's folder) is
  pathname-based; the no-follow open immediately after still refuses an
  anchor that is a link.
- Read paths (node and proposal reads, instruction and lesson discovery, the
  occurrence prune's directory listing) keep WP-01's point-in-time
  classification; the prune's removals go through the held directory.
- The home's git history runs git, which resolves pathnames its own way.
- Off unix there is no `O_NOFOLLOW` in std; those builds keep the pathname
  behavior. (The Windows target did not compile at WP-01's merge either —
  `history.rs` uses `std::os::unix` unconditionally — so this changes no
  supported platform.)

After `linkat` succeeds, a cleanup `unlinkat` failure can still be returned
even though the destination is already visible; there is no distinct
published-with-cleanup-warning result yet. Changing that post-publication
error semantics needs an owner gate; the compatible proposal is to report the
destination as published and emit an explicit cleanup warning, never a generic
error implying that no write occurred.

Two smaller disposition items remain visible. An outside-parent link can be
reported as “repository cannot be determined” instead of naming the link,
because repository resolution precedes parent canonicalization. By-id
decisions fail closed with exit 4 when proposal links make coverage
ambiguous, including when a link is not proven to hold the requested id.
These are diagnostic and availability limits, not expanded behavior.

### The budget

Every agent loads its knowledge before its first task, in every session,
and a short list is followed more reliably than a long one. So ohjaa holds
the knowledge to two budgets. The numbers are chosen, not measured.

| Budget | Bytes | What it holds |
|---|---|---|
| The agents' own block | 8,000 | Mine and machine, one line a node, as `ohjaa apply` writes them into each agent's own instruction file. Every session loads it, wherever it starts. |
| A repository's briefing | 12,000 | What `ohjaa brief` prints there: mine and machine in full, plus the repository's lessons. |

`ohjaa brief` holds to the briefing's budget wherever it runs. Outside every
repository its briefing is mine and machine alone, which the block's budget
already keeps small. Each `--scope` section has a briefing budget of its
own.

Past its budget, the block or the briefing degrades the same way, and says
so on stderr. It keeps every decision in full, then the rest by priority
while it fits: taste, then lesson, then fact, each with the most recently
confirmed first. The filling stops at the first node that does not fit, and
it ends with the count of the rest (``3 more: `ohjaa list` ``). No node is
cut short. A briefing cut this way makes `brief` exit 4: it delivered only
part.

`ohjaa check` measures all of each, whatever an agent's own file already
holds, and flags each one over its budget, naming it. It measures the block
everywhere and the briefing only inside a repository:

```
budget   the agents' own block (mine and machine): 6348 of 8000 bytes
budget   this repository's briefing: 9702 of 12000 bytes
```

`check --budget <bytes>` checks the repository's briefing against another
number. The block keeps its 8,000, as apply holds it. The fix for either is
to merge or retire nodes.

### What an agent already reads is not repeated

`ohjaa brief --agent <agent>` reads that agent's own global instruction file,
found where the agent finds it, and compares its block with the block apply
would write now, byte for byte. When the two are the same, the briefing
leaves out what the block holds and says where it is:

```
Mine and machine (41 nodes) are not repeated here: Claude Code has them from its own instructions, /home/you/.claude/CLAUDE.md, whose ohjaa block is current.
```

A block over its own budget names some nodes only by count. The briefing
carries those, and the line says so. A flagged node is repeated with its
flag, since the block carries no flags.

The briefing carries all of mine and machine, and its one line says
why, when:

- the file is missing, holds no block, holds a block apply did not write,
  holds a stale one, or cannot be read;
- the folder the file is in is not an absolute path (a relative
  `CLAUDE_CONFIG_DIR`, say): the agent resolves it where it starts, so ohjaa
  cannot tell which file it reads;
- the agent's own variables say it will not read the file:
  - Claude Code 2.1.311 with `CLAUDE_CODE_SIMPLE` or `CLAUDE_CODE_SAFE_MODE`
    set truthy, `CLAUDE_CODE_DISABLE_CLAUDE_MDS` set at all, or an empty
    `CLAUDE_CONFIG_DIR`;
  - opencode 2.1.4 leaves its instructions to its background service unless
    it runs `--standalone`. That service reads them with the environment it
    started with, so when `OPENCODE_CONFIG_DIR` or `XDG_CONFIG_HOME` is set
    it may read another file than the one ohjaa checked;
  - Codex 0.164.0 and pi 1.2.0 have no variable that skips the file.

`ohjaa brief --agent` knows the environment, not the arguments the agent is
started with. An agent started with an option that skips its instruction
files (`claude --bare`, `pi --no-context-files`) gets no block, and ohjaa
cannot see that. For any command but `claude`, `codex`, `pi` and `opencode`
nothing is said.


### The perimeter

Without `--knowledge-only`, the briefing ends with the perimeter: what the
launch repository and each scoped one is, and who is working there.

- Each repository's role comes from its own `.toimija/repo.yaml`, through
  `toimija enter --identity --json` in it. A role that cannot be derived
  is said, never guessed, and `brief` exits 4.
- Who is working comes from `toimija sessions --json`, asked once for each
  clone: toimija lists the sessions of every worktree of the clone, and
  those outside every repository whose scope names it. `toimija sessions
  --json --outside-repos` adds the sessions outside every repository that
  work in the folder `brief` runs in, or whose scope names a folder inside
  the launch or a scoped repository, or one that contains it. A session
  listed twice is said once.
- A session is named by its agent, then the name and role it declared to
  toimija, where toimija reports them: `codex salmon (reviewer)`. They are
  the session's own words, and ohjaa checks neither. One that is not a
  single line of at most 40 characters is left out.
- A listing toimija gives only in part (exit 4) is used, and said to be
  partial, with toimija's own reason.
- A session toimija reports as `stale` stays visible, with its age: "quiet
  for ninety minutes" and "gone" look the same from outside.
- A scan that failed is not a scan that found nothing: it is said as
  incomplete, with why, and `brief` exits 4.

Other repositories are not scanned. The perimeter is derived when asked and
never stored, so it cannot be staler than the moment it was computed.

## Repo knowledge: the repository's own AGENTS.md

Every agent reads a repository's `AGENTS.md`, so that is where repo knowledge
goes. When you accept a repo proposal, ohjaa keeps the node in the home,
committed there, and writes nothing into the repository. `ohjaa lessons`, in a working copy of
that repository, then writes its line into the `## Lessons` section of the
working copy's `AGENTS.md`. You read it, commit it and push it like any
change, through the repository's own checks.

```bash
ohjaa lessons --dry-run      # what would change in this working copy's AGENTS.md
ohjaa lessons                # write it; commit and push it yourself
ohjaa lessons ../widget/src  # the working copy that folder is in
```

**The node** is kept in the home, with its why: `lessons/<clone>/<id>.md`,
where `<clone>` is the clone's common git directory, so every worktree of it
shares them. What the home's history holds is what is read. Nothing in a
checkout is read as knowledge: a `.ohjaa/knowledge/` folder where an earlier
ohjaa kept accepted lessons is not.

**The line**, one per node, holds its body on one line, marked with its id:

```
## Lessons

<!-- This repository's accepted knowledge: one line per node, each marked with its id, … -->

- <!-- lesson: widget-uses-rust --> **decision**: Widget code is Rust. (as of 2026-10-27)
```

- A current node's line is written; a retired or superseded node's line is
  taken out.
- A line is replaced by its id wherever it is. A confirmation moves its
  date. A second line of the same id goes.
- A new line goes after the last of the section's. The section is added at
  the end of the file when there is none, and `AGENTS.md` is made when there
  is none.
- Your own lines, and a line of an id ohjaa does not know, stay as they are.
  So does the line of a node whose file cannot be read: it is named, and
  `ohjaa lessons` exits 4.
- Writing the same nodes again changes nothing.
- Ohjaa's own words there (its marks and the section's intro) name no tool,
  and no why goes with a line. A line is the node's text as a person
  accepted it: ohjaa checks it for nothing, so a line that names a tool or a
  private repository is yours to reword before you commit it.
- `AGENTS.md` is read whole or not at all. A file that is not UTF-8 is never
  written over, and neither is a link that leads outside the working copy,
  or to no file.
- Nothing is committed, pushed or sent. Ohjaa makes no network call and runs
  no `gh`: what reaches the repository is what you commit.

### What the briefing does with repo knowledge

The briefing reads the repository's `AGENTS.md` as the working copy holds it. A line inside
a code fence or an HTML comment does not count. The nodes whose lines the
file holds, as they are now, are left to the file, **only for an agent shown
to read that file**, and one line says so:

```
This repository's lessons (14 nodes) are not repeated here: Codex reads its AGENTS.md (/home/you/projects/widget/AGENTS.md), which holds them in its ## Lessons section (its lessons end within the 32768 bytes of project instructions Codex reads).
```

Any other agent gets them carried, and the line says why. A flagged node is
always carried. A node whose line in the file differs from the node (older,
or edited by hand) is carried too, marked `AGENTS.md holds another line of
it`.

| Agent | Left to AGENTS.md when | Carried when |
|---|---|---|
| Claude Code 2.1.311 | a `CLAUDE.md`, `.claude/CLAUDE.md` or `CLAUDE.local.md` at the root, or between it and the launch folder, imports the root's `AGENTS.md` (`@AGENTS.md` in its text, outside frontmatter, code, HTML comments and HTML blocks), **and** it starts at the root or has approved imports from outside the launch folder; or its settings turn on the built-in plugin that reads `AGENTS.md` | otherwise: no `CLAUDE.md`, a prose mention only, a launch in a subfolder without that approval, or a variable or setting that skips project instructions |
| Codex 0.164.0 | always, within its cap | an `AGENTS.override.md` at the root; the last lesson's line ends past `project_doc_max_bytes` (32768 by default) |
| pi 1.2.0 | always | an `AGENTS.override.md` at the root |
| opencode 2.1.4 | always | `OPENCODE_DISABLE_PROJECT_CONFIG` or `OPENCODE_CONFIG_PROJECT_DISABLE` is set |
| Mistral Vibe 3.2.7 | always — its built-in profile declares `reads: AGENTS.md` with no adapter and no cap | a global or repository profile overrides the declaration |
| Profile without an adapter | `instructions.reads` is `AGENTS.md` or `both` and the last lesson fits within any `max_bytes` cap | otherwise |
| No matching profile, or `brief` without `--agent` | never | always |

Use the program name, not a path, in a `harness.v1` profile. A launch by
path still looks up the program by its final name.

Until the working copy's `AGENTS.md` holds a node's line as it is now, the
briefing carries the node, marked beside its id `not yet in AGENTS.md`.
`ohjaa list` says, under each current repo node, where it is: `in AGENTS.md
(<path>)`, or what `ohjaa lessons` would do.

A line `AGENTS.md` still holds of a retired or superseded node is named for
every agent:

```
AGENTS.md still says `widget-uses-rust`, but it was retired on 2026-10-28 (the widget is gone); `ohjaa lessons` takes its line out: do not follow it.
```

## Check: keeping it true

`ohjaa check` validates every node and the rules across them. It also flags
what may no longer hold:

- a `holds_while` predicate that is false right now;
- a **fact** not confirmed for 90 days (`ohjaa confirm <id>`);
- a node whose text names, in backticks, an `ohjaa` command that this ohjaa
  does not have: the rule asks for what no agent can do;
- a current node that refines one no longer current: what it builds on is
  gone;
- a superseded node whose every successor is retired: nothing replaces it
  now. Retire it too (`ohjaa retire` takes a superseded node then), or
  propose it again;
- a proposed node kept in a scope's folder instead of among the proposals
  that supersedes a node still current: decide it with `ohjaa review`;
- the agents' own block over its budget of 8,000 bytes, and, inside a
  repository, its briefing over its budget of 12,000 (`--budget` sets that
  one; see [The budget](#the-budget)).

Check also counts and names what waits for a decision, from any folder, as
`ohjaa review --list` does: a `waiting` line each, labelled the same way, and
the summary's count. A node file of the home not as its history holds it,
in any repository's lessons too, is an `edit` line, a lesson's with its
repository, and check then exits 4. So does a folder it cannot list (an
`unread` line) or a link (a `link` line); a file it cannot read stays an
error (exit 1). Whatever it could not read, the count says it is partial and
names it: `3 waiting for a decision (partial: not read: <path>)`.

A flag never hides a node. The briefing shows the node with the flag beside
it. `check --strict` exits non-zero on flags too, not only on errors. Ohjaa
never changes a node itself: rewording, confirming and retiring stay a
person's.

What check does not detect: it checks the format, the set rules (one id
across the scopes, references that exist, supersession within a scope, no
cycles) and the flags above, never what nodes say. Two current nodes that contradict each other
pass, and so do two current nodes that both supersede the same node.

## Boundaries in full

`AGENTS.md` and `.toimija/repo.yaml` carry these boundaries in short. This
is each in full, with what ohjaa keeps where.

- **One binary.** The `ohjaa` crate produces a single `ohjaa` binary. The
  knowledge-node format has a crate of its own beside it,
  `crates/knowledge-node`, which depends only on `toml`. Ohjaa's other
  dependencies are `anyhow`, `clap`, `serde`, `serde_json`, `libc` (file
  locks, process groups, the local time zone) and `serde_yaml` (the
  harness.v1 profiles, `src/harness.rs`). Every addition needs a reason.
- **Ohjaa holds knowledge; toimija reports facts.** Ohjaa never
  reimplements what toimija derives. It runs toimija's CLI and reads its
  `--json`.
- **Ohjaa stores knowledge, in git.** Repo knowledge is in the
  repository's own `AGENTS.md`, and in the home's history with its why.
  Mine and machine are in the home's history too. What is delivered is what
  that history holds. Everything else is derived when
  asked. There is no cache, no knowledge index and no daemon.
- **The workflow lives in the home, outside every repository.** Outside the
  home, `ohjaa apply` changes only a marked block in git's global excludes
  file and a marked block in each agent's own global instruction file that
  already exists outside every repository, and takes out of `~/.zshrc` the
  line an earlier apply wrote. Two commands write into a checkout, where
  they are pointed, and neither checks for a person, so an agent can run
  either: `ohjaa lessons` writes the `## Lessons` section of the working
  copy's `AGENTS.md`, and `ohjaa brief --write <file>` a marked block in that
  file. Brief resolves the target file's own repository and holds only that
  repository's knowledge; an outside target or incomplete target coverage
  detected before publication is refused with exit 4 and is not published.
  Either successful write is a working-copy change, read and committed like
  any other. A third command writes a file where it is pointed, anywhere,
  and checks for no person either: `ohjaa export-sessions <file>` writes an
  `ohjaa-sessions.v1` document of the sessions ohjaa can see, derived when
  asked, whose records name only session ids and agents — no worktree, no
  intent, no transcript words (its `unreadable` gaps are diagnostics and may
  name the path asked or the file that failed). No hook or config of a repository is written. The
  [pathname-race limitation](#pathname-and-cleanup-limits) applies to these
  checks.
- **Ohjaa checks nothing and refuses nothing for the workflow.** The checks
  a commit must pass, and refusing a push without them, are sykli's: `sykli
  run` proves a commit from the repository's own `sykli.json`, and `sykli
  hook install --pre-push` installs the hook that refuses. Ohjaa runs no
  check and installs no hook.
- **Ohjaa runs no sessions.** Agents start as they are typed and read the
  knowledge from their own instruction files. The note for the next agent is
  `toimija handover`. What agents used is vessa's.
- **Agents propose; a person makes knowledge current**, retires it or
  rejects it, at an interactive terminal: a check that keeps agents out by
  convention, not proof. Ohjaa's own words in a repository (its marks and
  the Lessons section's intro) name no tool; each line is a node's text as a
  person accepted it. All of it goes into a working copy, never sent: a
  person reads it before it is committed.
- **Cross-repo yes, messaging no.** There is no request and response between
  agents, no presence and no dispatch.
- **No network and no gh.** Every command works from the filesystem and
  local CLIs: git, and toimija for the briefing's perimeter.
- **Failed coverage is never shown as an empty result.** If a scan could
  not look, it says so and exits non-zero.

### What the state folder holds

Everything is under `$XDG_STATE_HOME/ohjaa`:

| Path | Holds | If deleted |
|---|---|---|
| `proposals/` | proposals waiting for a person: `mine/`, `machine/`, and `repo/<clone>/`, by the clone's common git directory, so a worktree removed before its proposal is decided takes nothing with it | the proposals are lost |

The state root and everything below `proposals/` have the same detected-link
guards as the config home. A proposal folder or file detected as a link is
reported as incomplete coverage (exit 4) and is not offered for a decision;
proposal publication also refuses detected temporary and destination links
before publication. These guarantees are limited to detected links and
cooperative operations, subject to [Pathname and cleanup limits](#pathname-and-cleanup-limits).

Accepted knowledge is in the home, never in the state folder. An ohjaa
before this one kept accepted repo knowledge in the state folder's
`lessons/<clone>/`, which this one does not read: to keep it, move each
`lessons/<clone>/` folder into the home's `lessons/`, then commit that
folder there and nothing else:

```bash
git -C ~/.config/ohjaa add -f -- lessons
git -C ~/.config/ohjaa commit --only -m "Move accepted lessons into the home" -- lessons
```

`-f`, since an earlier home's allowlist may not let `lessons/` in yet;
`--only`, so nothing else staged there is committed with them.

### Few git processes

Git is slow to start, so ohjaa counts the git processes it starts.

- Reading the knowledge costs one: `git cat-file --batch` in the home, for
  what its HEAD holds, read from HEAD itself and never from the index
  (`brief` reads it once more for each repository `--scope` names). Only
  when HEAD holds a node file the folder no longer does, one more. A home
  with no history yet costs none.
- `apply` and `doctor` read git's global config in one process, then the
  knowledge, and no clone.
- The home's history costs two per commit (`add` and `commit`; only
  `commit` when the decision changed nothing there), and one more once, the
  home's `git init`. A decision reads the knowledge before it, and again
  after its commit, for the agents' blocks.
- `review` and `check` read every repository's lessons in the home with
  that same one process, never one a repository: two more only when a
  repository's folder there was removed whole, which the history still
  holds.
- The agents' instruction files are read and written without git.
- `brief` and `lessons` find the repository from its layout, and ask git only
  when the layout does not say. Each `brief --write` target also resolves its
  own repository with git (one lookup for an existing parent), never from the
  command's cwd; the target repository's knowledge is then read separately.
- `export-sessions` finds the repository from its layout like `brief`, asks
  git once per `--scope` path, and reads no knowledge: the sessions are
  toimija's answer, not git's.

`tests/config_home.rs` holds these budgets.

## Tests

`cargo test` runs against stand-ins for toimija, gh and the agents, in a
sandboxed home, never the person's own. With `cargo fmt --check` and
`cargo clippy --all-targets -- -D warnings`, it is what CI runs.

The same three are the repository's `sykli.json`, the contract `sykli run`
runs on a person's machine, with every input file it reads listed and pinned
in `sykli.lock`. A new source or test file goes into each task's inputs,
followed by `sykli lock sykli.json`, or `sykli run` refuses.

| Suite | What it sandboxes |
|---|---|
| `tests/cli.rs` | the commands, against stand-in tools and a home in a temporary folder |
| `tests/config_home.rs` | apply, undo and doctor, in a temporary `HOME`; the git process budgets |
| `tests/terminal.rs` | a person's decisions, on a pty of the test's own |
| `tests/lessons.rs` | repo knowledge in a working copy's `AGENTS.md`, with a local bare repository as its origin, and a stand-in gh that no test may see called |
| `tests/instructions.rs` | that `CLAUDE.md` imports `AGENTS.md`, and that both stay small |
| `tests/repo_config.rs` | that toimija can parse `.toimija/repo.yaml`, and that git ignores toimija's working files |
| `crates/knowledge-node/tests/conformance.rs` | nothing: it runs the golden fixtures in `fixtures/knowledge-node.v1/` through the format's crate, and pins their bytes by a digest |

A test writes a stand-in, or any file it then runs, only through its crate's
`write_executable`, which has `cp` write it. Linux refuses to run a file
that any process holds open for writing (`Text file busy`). A child that
another test thread forks holds a copy of every descriptor the test process
has open until that child execs. So a file the test process wrote itself can
still be open for writing in such a child at the moment it runs.

## What it will never do

- **No messaging between agents, no request and response, no presence.** A
  message from an agent that has since died is a silent lie. Knowledge is
  not a message: it carries its time, its why and whose it is, and a person
  reviewed it.
- **No scheduler and no dispatch.** Claiming work stays in GitHub issues and
  pull requests.
