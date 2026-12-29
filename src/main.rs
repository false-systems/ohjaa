//! ohjaa: steering knowledge for agents.
//!
//! Toimija reports facts and refuses to decide. Ohjaa holds the other half:
//! the graph of what the people an agent works for know and have decided
//! (knowledge-node.v1), and it hands that graph to every
//! agent *before* it acts, together with the live perimeter of the fleet.
//! Agents may propose Knowledge; a person accepts it, at an interactive
//! terminal. That check keeps agents out by convention: a program can fake
//! a terminal ([`knowledge::require_person`]).

mod apply;
mod doctor;
mod duplicates;
mod envelope;
mod export;
mod flat_toml;
mod gitconfig;
mod harness;
mod history;
mod home;
mod instructions;
mod knowledge;
mod lessons;
mod nofollow;
mod occurrence;
mod perimeter;
mod process;
mod repo_docs;
mod scan;
mod word_diff;

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use knowledge_node::{self as fk, Kind, Scope, Status};

use knowledge::{Dirs, Outcome, Proposal};
use scan::{scan_repo, Scan};

/// The command was used wrongly: an argument that is not what it names.
const USAGE: i32 = 2;
/// The launch or the change was refused.
const REFUSED: i32 = 3;
/// At least one repo could not be scanned, so absence proves nothing.
const INCOMPLETE: i32 = 4;

/// Wrong usage found once the arguments are read (exit 2), as clap's own is.
#[derive(Debug)]
pub struct Usage(pub String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

fn scope_value(name: &str) -> std::result::Result<Scope, String> {
    knowledge::SCOPES
        .into_iter()
        .find(|scope| scope.name() == name)
        .ok_or_else(|| format!("`{name}` is not a scope: repo, mine or machine"))
}

fn kind_value(name: &str) -> std::result::Result<Kind, String> {
    Kind::from_name(name)
        .ok_or_else(|| format!("`{name}` is not a kind: decision, fact, taste or lesson"))
}

fn id_value(id: &str) -> std::result::Result<String, String> {
    if fk::is_valid_id(id) {
        Ok(id.to_owned())
    } else {
        Err(format!(
            "`{id}` is not an id: lowercase letters and digits, in words joined by `-`"
        ))
    }
}

fn predicate_value(text: &str) -> std::result::Result<String, String> {
    fk::Predicate::parse(text)
        .map(|_| text.to_owned())
        .ok_or_else(|| format!("`{text}` is not a predicate: `command:<name>` or `path:<path>`"))
}

fn why_value(text: &str) -> std::result::Result<String, String> {
    if text.trim().is_empty() {
        Err("say why it no longer applies: retired knowledge keeps its why".to_owned())
    } else {
        Ok(text.to_owned())
    }
}

#[derive(Parser)]
#[command(
    name = "ohjaa",
    version,
    about = "Steering knowledge for agents, handed to them before they act.",
    long_about = "Toimija reports facts and refuses to decide. Ohjaa holds what the people \
                  an agent works for know and have decided, and writes it into each \
                  agent's own instruction file. Agents propose; a person accepts, at an \
                  interactive terminal. That check keeps agents out by convention, not proof: \
                  a program can fake a terminal.",
    after_help = "Exit codes: 0 done; 1 failed; 2 wrong usage; 3 refused; 4 partial; 75 busy.\nUse ohjaa <command> --help for details."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the briefing an agent gets here, or write its knowledge into
    /// instruction files for agents launched some other way.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  printed, or written\n  \
        1  it could not run, or a file could not be written\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  printed, but not all of it could be seen: a knowledge file that cannot be\n     \
           read, or that its history does not hold as it is (agents get what the\n     \
           history holds), a --scope\n     \
           that is in no repository, a repository whose role toimija cannot say, or\n     \
           sessions toimija could list only in part; or the knowledge is over the\n     \
           briefing budget, so some nodes are named only by count; each is said\n\n\
        For --write, 4 also means the target is outside a repository, its own\n     \
        repository or required knowledge coverage cannot be determined, or a\n     \
        temporary/destination link is detected before publication and refused.\n     \
        These point-in-time checks do not cover every parent/destination race;\n     \
        see docs/reference.md. The target's own repository supplies knowledge,\n     \
        never the cwd's.\n\n\
        The briefing budget is 12000 bytes: every agent reads its briefing before its\n\
        first task, and a short one is followed more reliably (the number is chosen,\n\
        not measured). Past it the briefing holds every decision in full, then taste,\n\
        lesson and fact while they fit, and names the rest by count."
    ))]
    Brief {
        /// Only the knowledge, without the live perimeter.
        #[arg(long)]
        knowledge_only: bool,
        /// Include knowledge and context for these repositories (repeatable).
        #[arg(long, value_name = "PATH", conflicts_with = "write")]
        scope: Vec<String>,
        /// The agent the briefing is for (claude, codex, pi, opencode): what
        /// that agent's own instruction file holds current is left out,
        /// unless its environment says it will not read the file, and the
        /// briefing says where the rest comes from.
        #[arg(long, value_name = "COMMAND", conflicts_with = "write")]
        agent: Option<String>,
        /// Write the target repository's knowledge as a generated block into
        /// this file (repeatable), keeping handwritten bytes outside the block
        /// in the non-racing case. Outside targets, incomplete coverage, a
        /// path naming `..` and detected links are exit 4 before publication;
        /// pathname-race limits are documented in docs/reference.md.
        #[arg(long, value_name = "FILE")]
        write: Vec<PathBuf>,
    },
    /// List the knowledge that applies here.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  listed\n  \
        1  it could not run\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  listed in part: a node file could not be read, or is not as its history\n     \
           holds it (listed as the history holds it); each is named"
    ))]
    List {
        /// Include superseded and retired knowledge.
        #[arg(long)]
        all: bool,
    },
    /// Propose knowledge. It waits until a person accepts it.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  proposed: it waits for a person, outside every repository\n  \
        1  it could not run\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  3  refused: the id is taken, or it would not hold together with the knowledge\n",
        "  4  not proposed: what the home's history holds cannot be read, so whether the\n     \
           id is taken cannot be told; or a state, temporary or destination link\n     \
           is detected before publication and refused (that detected link and its\n     \
           target are left unchanged). Pathname swaps after a check are not\n     \
           comprehensively prevented; see docs/reference.md"
    ))]
    Propose {
        /// repo, mine or machine.
        #[arg(long, value_parser = scope_value)]
        scope: Scope,
        /// kebab-case id, unique across every scope.
        #[arg(long, value_parser = id_value)]
        id: String,
        /// decision, fact, taste or lesson.
        #[arg(long, value_parser = kind_value)]
        kind: Kind,
        /// Why it exists: the correction, decision or outcome behind it (repeatable).
        #[arg(long, required = true)]
        origin: Vec<String>,
        /// The node this narrows or builds on.
        #[arg(long, value_parser = id_value)]
        refines: Option<String>,
        /// Nodes this replaces (repeatable; same scope only).
        #[arg(long, value_parser = id_value)]
        supersedes: Vec<String>,
        /// A fact that must stay true: `command:<name>` or `path:<path>` (repeatable).
        #[arg(long = "holds-while", value_parser = predicate_value)]
        holds_while: Vec<String>,
        /// For repo scope only: a folder of the repository, when not the
        /// current one.
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,
        /// What an agent should know. `-` reads it from stdin.
        #[arg(required = true, num_args = 1..)]
        body: Vec<String>,
    },
    /// Go through what waits for a decision on this machine, from any folder,
    /// and decide each (a person, at a terminal): the proposals of every
    /// scope, and every repository's lessons a hand changed or wrote.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  reviewed, or nothing waits\n  \
        1  it could not run\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  3  refused: not at an interactive terminal\n  \
        4  reviewed in part: a proposal could not be read, or a decision could not be\n     \
           made; each is said. Or nothing reviewed: what the home's history holds\n     \
           cannot be read\n",
        " 75  busy: the home is locked; earlier decisions still stand"
    ))]
    Review {
        /// Only list what is waiting; decide nothing.
        #[arg(long)]
        list: bool,
        /// Emit the waiting list as JSON instead of text (with `--list`).
        #[arg(long, requires = "list")]
        json: bool,
    },
    /// Make a proposal current. A person only. A repo proposal's line then
    /// goes into its repository's AGENTS.md with `ohjaa lessons`.
    #[command(after_help = DECIDE_EXIT)]
    Accept {
        #[arg(value_parser = id_value)]
        id: String,
    },
    /// Drop a proposal. A person only.
    #[command(after_help = DECIDE_EXIT)]
    Reject {
        #[arg(value_parser = id_value)]
        id: String,
    },
    /// Retire knowledge that no longer applies. It is kept, with its why.
    #[command(after_help = DECIDE_EXIT)]
    Retire {
        #[arg(value_parser = id_value)]
        id: String,
        #[arg(long, value_parser = why_value)]
        why: String,
    },
    /// Re-confirm that knowledge still holds, as of today. A person only.
    #[command(after_help = DECIDE_EXIT)]
    Confirm {
        #[arg(value_parser = id_value)]
        id: String,
    },
    /// Write the repository's lessons into the AGENTS.md of the working copy
    /// it runs in (or one named), for you to commit and push: current repo
    /// knowledge in, retired and superseded out. Nothing is committed or sent.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  written, or nothing to change\n  \
        1  it could not run: not in a repository, or AGENTS.md cannot be read whole\n     \
           (one that is not UTF-8 is never written over), or is a link that leads\n     \
           outside the working copy\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  written, but a repo node could not be read, or its file is not as its\n     \
           history holds it: AGENTS.md keeps what it holds of one, gets what the\n     \
           history holds of the other, and each is named\n\n\
        It writes one file, <working copy>/AGENTS.md, its `## Lessons` section alone:\n\
        one line per node, each marked with its id. A line of its id written by hand\n\
        is replaced; every other line stays as it is."
    ))]
    Lessons {
        /// A folder of the working copy. Default: the current folder.
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        /// Say what would change, and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Validate every node, and flag what may no longer hold.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  every node is valid; a flag is said, and does not count without --strict\n  \
        1  it could not run, or it found errors (with --strict, flags too)\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  every node is valid, but a node file is not as its history holds it (any\n     \
           repository's lessons too): each is an `edit` line, saying how to resolve it\n\n\
        Each item waiting for a decision anywhere on this machine is a `waiting` line,\n\
        named as `ohjaa review --list` names it.\n\n\
        Two budgets, each measured on a `budget` line and flagged when over. Every agent\n\
        loads this knowledge before its first task, in every session, and a short list\n\
        is followed more reliably; the numbers are chosen, not measured.\n  \
        the agents' own block    8000 bytes: mine and machine, as `ohjaa apply` writes\n                           \
        them into each agent's own instruction file\n  \
        a repository's briefing  12000 bytes (--budget): what `ohjaa brief` prints\n                           \
        there, mine and machine in full plus the repository's\n                           \
        lessons; measured only inside a repository"
    ))]
    Check {
        /// The repository briefing's budget to check against, in bytes. The
        /// agents' own block keeps its 8000, as apply holds it; outside a
        /// repository this changes nothing.
        #[arg(long, default_value_t = knowledge::BRIEFING_BUDGET)]
        budget: usize,
        /// Exit non-zero on flags too, not only on errors.
        #[arg(long)]
        strict: bool,
    },
    /// Write the knowledge into each agent's own instruction file, and the
    /// ignore block into git's global excludes. Idempotent; --undo takes it
    /// all back.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  applied, undone, or nothing to change\n  \
        1  a change could not be made\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  applied, except an agent's own instruction file apply cannot write (a\n     \
           block it cannot tell from the rest): each is named, with why, on every\n     \
           apply and dry run until it is fixed by hand; `ohjaa doctor` names it too;\n     \
           or a node file the home's history does not hold as it is: the block holds\n     \
           what the history holds, and the file is named, never committed; or --undo\n     \
           did not take back all applied.toml holds, and kept the rest\n \
        75  busy: the home is locked; no change applied\n\n\
        Writes in the home (~/.config/ohjaa):\n  \
        applied.toml  what apply changes outside the home, kept before each change\n  \
        .git/         the home's history: what apply changed, one commit (made on\n                \
        the home's first commit; never pushed)\n\
        Changes outside it, and nothing else:\n  \
        git's global excludes  a block marked \"ohjaa apply\" holding .sykli/ .ohjaa/\n  \
        each agent's own       a block marked \"ohjaa:knowledge\" holding mine and machine\n  \
        instruction file       knowledge, in each that exists outside every repository:\n                         \
        ~/.claude/CLAUDE.md, ~/.codex/AGENTS.md, ~/.pi/agent/AGENTS.md,\n                         \
        ~/.config/opencode/AGENTS.md (none is created); each decision\n                         \
        rewrites it where it is\n  \
        ~/.zshrc               only taken out of it: the line an earlier apply wrote, which ran\n                         \
        `ohjaa shell-init`, a command this ohjaa does not have\n\
        --undo puts the changes back as they were, and removes applied.toml; the\n\
        history stays.\n\n\
        The block's budget is 8000 bytes, since every agent loads it in every session\n\
        (`ohjaa check --help` says more): past it the block holds every decision in\n\
        full, then taste, lesson and fact while they fit, names the rest by count, and\n\
        apply says so.\n\n\
        Checks before a push are sykli's: `sykli hook install --pre-push` in each\n\
        repository."
    ))]
    Apply {
        /// Print every change, and make none.
        #[arg(long)]
        dry_run: bool,
        /// Take back what apply changed outside the home.
        #[arg(long)]
        undo: bool,
    },
    /// Report what differs from what `apply` would make it. Read-only.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  healthy\n  \
        1  it could not run\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  drift: a line marked DRIFT says what, and what fixes it"
    ))]
    Doctor,
    /// Write the sessions ohjaa can see right now as an `ohjaa-sessions.v1`
    /// document: the linked-session-records file a consumer reads with
    /// `--input` (vessa does). Read-only; it changes nothing but the file
    /// it is pointed at.
    #[command(after_help = concat!(
        "Exit codes:\n  \
        0  written, and every scan was whole\n  \
        1  it could not run, or the file could not be written\n",
        "  2  wrong usage: an argument that is not what it names\n",
        "  4  written, but not whole: a scan could not look, or looked only in\n     \
           part, or a --scope lies in no repository; each gap is named in the\n     \
           file's `unreadable`, on stderr, and here\n\
        \n\
        The scans are the ones `ohjaa brief` makes: the clone this folder belongs\n\
        to, each `--scope` clone, each once, and the sessions outside any\n\
        repository, all through `toimija sessions --json`. The records name\n\
        only what ohjaa read there: each session's id and agent, exactly as\n\
        toimija reports them — no worktree, no intent, no transcript words.\n\
        The `unreadable` gaps are diagnostics in ohjaa's own words and may\n\
        name the path asked or the file that failed. A consumer links a\n\
        record by an exact agent and session id match and says what matches\n\
        nothing; a linked id is correlation, never proof of intent, progress,\n\
        or causation. The format is specified in docs/ohjaa-sessions.v1.md."
    ))]
    ExportSessions {
        /// Also scan the clone this repository belongs to (repeatable).
        #[arg(long, value_name = "PATH")]
        scope: Vec<String>,
        /// The file to write the document to.
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

/// The exit codes of a person's decision.
const DECIDE_EXIT: &str = concat!(
    "Exit codes:\n  \
    0  decided\n  \
    1  it could not run: nothing of that name, or a file could not be written\n",
    "  2  wrong usage: an argument that is not what it names\n",
    "  3  refused: not at an interactive terminal, or the result would not hold together\n",
    "  4  decided, but not committed in the home, so not in effect: agents get what\n     \
       the home's history holds, and `ohjaa review` decides it again; or not decided:\n     \
       a file at its destination waits for a decision of its own, or cannot be read\n",
    " 75  busy: the home is locked; the decision was not made"
);

/// A briefing write's target, resolved from the target rather than from the
/// command's current directory.
struct BriefTarget {
    file: PathBuf,
    dirs: Dirs,
    /// The repository root as resolved and agreed with git, and the
    /// target's path below it: the anchor the write walks from.
    root: PathBuf,
    suffix: PathBuf,
    /// The root's `(dev, ino)` as discovered; a root swapped before the
    /// write is refused by the pin.
    identity: Option<(u64, u64)>,
}

fn brief_target_error(file: &Path, why: impl std::fmt::Display) -> anyhow::Error {
    knowledge::NotDone(format!(
        "not writing {}: {why}; the file is left unchanged",
        file.display()
    ))
    .into()
}

/// Whether `link` lies inside a repository: some ancestor of it begins
/// one (.git, a directory or a worktree's gitfile), checked both
/// lexically and at the link's real location — its parent directory
/// resolved — because the link itself may be reached through another
/// link (review round 3, look: an external link into a repository
/// subdirectory hid the repository from the lexical walk, and a planted
/// link inside it was classified as system zone). The ancestor checks
/// may themselves cross links; that only affects the classification of
/// nested-link setups, and the git agreement check in `brief_target`
/// still applies.
fn inside_repository(link: &Path) -> bool {
    fn ancestor_begins_repository(mut at: Option<&Path>) -> bool {
        while let Some(dir) = at {
            if dir.as_os_str().is_empty() {
                break;
            }
            if let Ok(meta) = std::fs::symlink_metadata(dir.join(".git")) {
                if !meta.file_type().is_symlink() {
                    return true;
                }
            }
            at = dir.parent();
        }
        false
    }
    if ancestor_begins_repository(link.parent()) {
        return true;
    }
    if let Some(parent) = link.parent() {
        if let Ok(real) = std::fs::canonicalize(parent) {
            if ancestor_begins_repository(Some(real.as_path())) {
                return true;
            }
        }
    }
    false
}

/// Whether the resolution chain of `link` reaches a link inside a
/// repository: the link itself, or any link in its target chain, classified
/// by `inside_repository` (review round 4, look: an external link whose own
/// target contained a planted link hid it from a single-level check, because
/// canonicalization resolves the hidden link without inspecting it). The
/// chain is bounded like the system's own symlink depth.
fn chain_reaches_planted_link(link: &Path) -> bool {
    let mut current = link.to_path_buf();
    for _ in 0..40 {
        if inside_repository(&current) {
            return true;
        }
        let Ok(target) = std::fs::read_link(&current) else {
            return false;
        };
        current = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .map(|parent| parent.join(&target))
                .unwrap_or(target)
        };
    }
    false
}

/// Resolve the repository and knowledge dirs of one `brief --write` target.
/// No cwd repository is consulted. The given path must not name `..`: a
/// lexical containment check cannot see where the system resolves it once
/// missing directories are created (review round 1, blocking). Every
/// component on the way from the repository root to the target is then
/// checked with `symlink_metadata`, so a planted link below the root —
/// including an intermediate one the nearest-existing-ancestor check used
/// to sail through — is refused rather than followed (review round 1,
/// blocking). Links above the root are the system zone (macOS's /var,
/// /tmp): `canonicalize` resolves them, and git must name the same
/// repository, so a link that redirects the target into another repository
/// makes the two disagree and is refused. These are point-in-time checks,
/// not a guarantee against a pathname swapped after the check.
fn brief_target(file: &Path) -> Result<BriefTarget> {
    let file = home::absolute(file.to_path_buf());
    if file
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(brief_target_error(
            &file,
            "its path names '..', and ohjaa writes nothing through it; name the target without '..'",
        ));
    }
    // Do this before git or a read can follow the destination link.
    knowledge::refuse_file_links(&file)?;
    let parent = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .with_context(|| format!("{} has no directory", file.display()))?;
    // Walk up to the filesystem root, verifying every prefix's final
    // component and recording every link and every prefix that begins a
    // repository (.git, a directory or a worktree's gitfile).
    let mut links: Vec<PathBuf> = Vec::new();
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut at = parent.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => links.push(at.clone()),
            Ok(meta) if meta.is_dir() => {
                let dotgit = at.join(".git");
                if let Ok(meta) = std::fs::symlink_metadata(&dotgit) {
                    if !meta.file_type().is_symlink() {
                        candidates.push(at.clone());
                    }
                }
            }
            Ok(_) => {
                return Err(brief_target_error(
                    &file,
                    format!("{} is not a directory", at.display()),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot inspect {}", at.display()))
                    .map_err(|error| brief_target_error(&file, format!("{error:#}")));
            }
        }
        match at.parent() {
            Some(next) if !next.as_os_str().is_empty() => at = next.to_path_buf(),
            _ => break,
        }
    }
    // The root is the nearest repository prefix that no recorded link
    // reaches through from inside another repository. A link above a
    // candidate is the system zone (macOS's /var, /tmp) only when it lies
    // outside every repository; a link inside a repository is planted, and
    // a candidate reached through it — where its .git was discovered
    // through the link — is refused (review round 2, blocking: a link
    // pointing at another repository's parent let the target discover that
    // repository's .git through the link and classify the link as above
    // the root).
    let root_given = candidates
        .iter()
        .find(|candidate| {
            !links
                .iter()
                .any(|link| candidate.starts_with(link) && chain_reaches_planted_link(link))
        })
        .cloned()
        .ok_or_else(|| {
            brief_target_error(
                &file,
                "its repository cannot be determined (the target is outside a repository, or every candidate is reached through a planted link)",
            )
        })?;
    // A link at or below the root is on the way to the target.
    if let Some(link) = links.iter().find(|link| link.starts_with(&root_given)) {
        return Err(brief_target_error(
            &file,
            format!(
                "{} is a link on the way to the target, and ohjaa writes nothing through it",
                link.display()
            ),
        ));
    }
    let suffix = file
        .strip_prefix(&root_given)
        .with_context(|| format!("cannot resolve {}", file.display()))
        .map_err(|error| brief_target_error(&file, format!("{error:#}")))?
        .to_path_buf();
    let root = std::fs::canonicalize(&root_given)
        .with_context(|| format!("cannot resolve {}", root_given.display()))
        .map_err(|error| brief_target_error(&file, format!("{error:#}")))?;
    // Git resolves links its own way; it must name the same repository.
    let git_root = gitconfig::repo_of(&file).ok_or_else(|| {
        brief_target_error(
            &file,
            "its repository cannot be determined (git could not resolve it)",
        )
    })?;
    if git_root != root {
        return Err(brief_target_error(
            &file,
            "its repository as named and as git resolves it disagree, and ohjaa writes nothing through it",
        ));
    }
    let canonical = root.join(&suffix);
    knowledge::refuse_file_links(&canonical)?;
    let dirs = Dirs::resolve(Some(&root))?;
    // The root's identity as discovered and agreed with git, pinned for the
    // write: a root replaced since then is not the repository ohjaa resolved.
    // A root whose identity cannot be read is refused here, not written
    // unpinned later.
    let identity = nofollow::identity_of(&root)
        .map_err(|error| brief_target_error(&file, format!("{error:#}")))?;
    Ok(BriefTarget {
        file: canonical,
        dirs,
        root,
        suffix,
        identity,
    })
}

/// The root of the working copy the command runs in, from its layout: git
/// is asked only when the layout does not say ([`gitconfig::repo_at`]).
fn git_root() -> Option<PathBuf> {
    let here = std::env::current_dir().ok()?;
    gitconfig::repo_at(&here).ok().map(|(root, _)| root)
}

/// What to say about an incomplete scan: the failure if there was one, else
/// the first warning, else the bare verdict.
fn coverage_detail(scan: &Scan) -> &str {
    scan.error
        .as_deref()
        .or_else(|| scan.warnings.first().map(String::as_str))
        .unwrap_or("degraded coverage")
}

// ---- knowledge --------------------------------------------------------------

fn dirs() -> Result<Dirs> {
    Dirs::resolve(git_root().as_deref())
}

/// A knowledge section of a briefing.
struct Briefed {
    text: String,
    /// Where mine and machine come from, and where this repository's lessons
    /// are, said once after all the knowledge.
    source: Option<String>,
    /// Whether some knowledge could not be delivered as its file is: a file
    /// that cannot be read, or one its history does not hold as it is, each
    /// said on stderr.
    partial: bool,
    /// Whether what the home's history holds could not be read at all: the
    /// section is then no knowledge only because none could be read.
    unread: bool,
    /// Whether the briefing budget cut it: some nodes are named only by
    /// count, as stderr says.
    cut: bool,
}

/// The line that says the repository's AGENTS.md holds `count` of its
/// lessons, and `agent` reads it (`how`), so the briefing does not repeat
/// them.
fn lessons_line(count: usize, agents_md: &Path, agent: &str, how: &str) -> String {
    format!(
        "This repository's lessons ({count} node{}) are not repeated here: {agent} reads its \
         AGENTS.md ({}), which holds them in its {} section ({how}).",
        if count == 1 { "" } else { "s" },
        agents_md.display(),
        lessons::HEADING
    )
}

/// The knowledge section of the briefing for these scopes, within its
/// budget (the one line about mine and machine included), and exactly which
/// nodes it delivers. For `agent`, the agent's command and its arguments: when that agent reads its own instruction file
/// and the file holds mine and machine current, the briefing leaves out
/// what the file holds, but for a flagged node, and carries what it does
/// not; either way that is said, in one line. Broken files are reported on
/// stderr, out loud, and so is a briefing the budget cut; a flag is shown
/// beside its node. With `in_agents_md`, the repository's own lessons that
/// its AGENTS.md holds are left to it, but for a flagged one, and that is
/// said in one line too; every other repo node says why it is not left to
/// AGENTS.md (not yet in it, or in other words).
fn knowledge_briefing_for(
    dirs: &Dirs,
    scopes: &[Scope],
    agent: Option<(&str, &[String])>,
    in_agents_md: bool,
) -> Result<Briefed> {
    let loaded = knowledge::load(dirs)?;
    for broken in &loaded.broken {
        eprintln!(
            "ohjaa: unreadable knowledge {}: {}",
            broken.path.display(),
            broken.reason
        );
    }
    let unreviewed: Vec<String> = knowledge::unreviewed_lines(&loaded, dirs)
        .into_iter()
        .zip(&loaded.unreviewed)
        .filter(|(_, edit)| scopes.contains(&edit.scope))
        .map(|(line, _)| line)
        .chain(knowledge::unread_line(&loaded, dirs))
        .collect();
    for line in &unreviewed {
        eprintln!("ohjaa: not delivered as it is: {line}");
    }
    for error in fk::validate_set(&loaded.nodes) {
        eprintln!("ohjaa: knowledge does not hold together: {error}");
    }
    let flags = knowledge::flags(
        &loaded,
        dirs.repo_root.as_deref(),
        knowledge::today(),
        &own_commands(),
    );
    let home = instructions::OWN_FILE_SCOPES;
    let current = knowledge::in_scopes(&loaded, scopes);
    // What the agent's own file holds (mine and machine), as it
    // would hold it now, and whether it does.
    let own = agent
        .filter(|_| current.iter().any(|located| home.contains(&located.scope)))
        .and_then(|(agent, args)| {
            let compact = knowledge::render_compact(&loaded, &home, knowledge::BLOCK_BUDGET);
            instructions::source(agent, args, &compact).map(|source| (source, compact))
        });
    let left_out = match &own {
        Some((instructions::Source::OwnFile { file, .. }, compact)) => Some((file, compact)),
        _ => None,
    };
    let flagged = |id: &str| flags.iter().any(|flag| flag.id() == id);
    // What the agent's own file holds, when the briefing leaves it to it.
    let held = |located: &fk::Located| {
        left_out.is_some_and(|(_, compact)| {
            home.contains(&located.scope) && compact.held.contains(&located.node.id)
        })
    };
    // Where each of this repository's own nodes stands: in its AGENTS.md as
    // checked out, which the agent reads, or not yet.
    // OHJ-005: an AGENTS.md that cannot be read is said, and the briefing
    // is partial — never an empty map that reads as "no lessons there".
    let mut standing_unread = false;
    let standing = if scopes.contains(&Scope::Repo) {
        match lessons::Standing::read(dirs) {
            Ok(standing) => standing,
            Err(error) => {
                eprintln!("ohjaa: {error:#}; what this repository's AGENTS.md holds is unknown");
                standing_unread = true;
                None
            }
        }
    } else {
        None
    };
    let in_file: Vec<&fk::Located> = current
        .iter()
        .copied()
        .filter(|located| {
            located.scope == Scope::Repo
                && standing
                    .as_ref()
                    .is_some_and(|standing| standing.in_agents_md(&located.node))
        })
        .collect();
    // Whether the agent is shown to read that file: only then are they left
    // to it (repo_docs). An agent not named, or not known to, gets them.
    let reads = (in_agents_md && !in_file.is_empty())
        .then(|| {
            let root = dirs.repo_root.as_deref()?;
            let launch = std::env::current_dir().unwrap_or_else(|_| root.to_path_buf());
            let end = in_file
                .iter()
                .filter_map(|located| standing.as_ref()?.end_of(&located.node))
                .max()
                .unwrap_or(0);
            Some(repo_docs::reads(agent, root, &launch, end))
        })
        .flatten();
    let left_to_file = matches!(reads, Some(repo_docs::Reads::Yes { .. }));
    let in_lessons = |located: &fk::Located| {
        left_to_file && in_file.iter().any(|held| std::ptr::eq(*held, located))
    };
    let shown: Vec<&fk::Located> = current
        .iter()
        .copied()
        .filter(|located| !held(located) || flagged(&located.node.id))
        .filter(|located| !in_lessons(located) || flagged(&located.node.id))
        .collect();
    let notes: Vec<(String, String)> = shown
        .iter()
        .filter(|located| located.scope == Scope::Repo)
        .filter_map(|located| {
            let note = standing.as_ref()?.note(&located.node);
            Some((located.node.id.clone(), note.to_owned()))
        })
        .collect();
    let lessons = match (&reads, standing.as_ref()) {
        (Some(repo_docs::Reads::Yes { agent, how }), Some(standing)) => {
            Some(lessons_line(in_file.len(), &standing.agents_md, agent, how))
        }
        (Some(repo_docs::Reads::No { why }), _) => Some(format!(
            "This repository's lessons are carried here, though its AGENTS.md holds {} of them: \
             {why}.",
            in_file.len()
        )),
        _ => None,
    };
    // What AGENTS.md as checked out still says of a node retired or
    // superseded, while its removal waits: said, whatever reads the file.
    let still = standing
        .as_ref()
        .map(|standing| standing.still_said(&loaded))
        .unwrap_or_default();
    let lessons = {
        let lines: Vec<String> = lessons.into_iter().chain(still).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    };
    // The lines are part of the section, so their room is kept first: as
    // long as the longest they can come to.
    let repeatable: Vec<&str> = shown
        .iter()
        .filter(|located| held(located))
        .map(|located| located.node.id.as_str())
        .collect();
    let room = own.as_ref().map_or(0, |(source, compact)| {
        source_line(source, compact, &repeatable, compact.more).len() + 2
    }) + lessons.as_ref().map_or(0, |line| line.len() + 2);
    let within = knowledge::render_within(
        shown,
        &flags,
        &notes,
        knowledge::BRIEFING_BUDGET.saturating_sub(room),
    );
    if let Some(over) = within.over(knowledge::BRIEFING_BUDGET) {
        eprintln!("ohjaa: {over}");
    }
    let kept = |located: &fk::Located| within.kept.iter().any(|kept| std::ptr::eq(*kept, located));
    let source = own.as_ref().map(|(source, compact)| {
        let repeated: Vec<&str> = within
            .kept
            .iter()
            .filter(|located| held(located))
            .map(|located| located.node.id.as_str())
            .collect();
        let counted = current
            .iter()
            .filter(|located| home.contains(&located.scope) && !held(located) && !kept(located))
            .count();
        source_line(source, compact, &repeated, counted)
    });
    let source = match (lessons, source) {
        (Some(lessons), Some(source)) => Some(format!("{lessons}\n{source}")),
        (lessons, source) => lessons.or(source),
    };
    // A file that cannot be read, of what this briefing holds: a section of
    // repo knowledge alone holds no mine or machine.
    let personal = |path: &Path| path.starts_with(&dirs.mine) || path.starts_with(&dirs.machine);
    let broken = loaded
        .broken
        .iter()
        .any(|broken| !personal(&broken.path) || scopes.iter().any(|scope| *scope != Scope::Repo));
    Ok(Briefed {
        cut: within.more > 0,
        text: within.text,
        source,
        partial: !unreviewed.is_empty() || broken || standing_unread,
        unread: loaded.unread.is_some(),
    })
}

/// The one line about where mine and machine come from. For the agent's own
/// file: how many nodes it holds, and when it holds not all of them, that
/// the others are above, `counted` of them only by count; `repeated`, the
/// ones it holds that are above too, being flagged.
fn source_line(
    source: &instructions::Source,
    compact: &knowledge::Compact,
    repeated: &[&str],
    counted: usize,
) -> String {
    let flagged = if repeated.is_empty() {
        String::new()
    } else {
        format!(" Flagged, so repeated above: {}.", repeated.join(", "))
    };
    match source {
        instructions::Source::OwnFile { agent, file } if compact.more == 0 => format!(
            "Mine and machine ({} node{}) are not repeated here: {agent} has them from its own \
             instructions, {}, whose ohjaa block is current.{flagged}",
            compact.shown,
            if compact.shown == 1 { "" } else { "s" },
            file.display()
        ),
        instructions::Source::OwnFile { agent, file } => format!(
            "Mine and machine: {agent} has {} of their {} nodes from its own instructions, {}, \
             whose ohjaa block is current; the other {} {} above{}.{flagged}",
            compact.shown,
            compact.shown + compact.more,
            file.display(),
            compact.more,
            if compact.more == 1 { "is" } else { "are" },
            if counted == 0 {
                String::new()
            } else {
                format!(", {counted} of them only by count")
            }
        ),
        instructions::Source::Briefing { agent, why } => {
            format!(
                "Mine and machine are carried here, not left to {agent}'s own instructions: {why}."
            )
        }
    }
}

/// This repository's and the person's knowledge once, plus the knowledge of
/// each named repo, then where mine and machine come from for `agent` (see
/// [`knowledge_briefing_for`]). No keyword filter is allowed to hide a
/// binding decision. The launch repository's lessons its AGENTS.md holds
/// are left to it, which the agent reads; a scoped repository's are
/// carried, since the agent is not working there and need not read its
/// AGENTS.md.
/// The text, whether some knowledge could not be delivered as it is (or
/// whole: the briefing budget cut it), and whether none could be read at
/// all.
fn knowledge_for_work(
    dirs: &Dirs,
    scoped: &[PathBuf],
    agent: Option<(&str, &[String])>,
) -> Result<(String, bool, bool)> {
    let Briefed {
        mut text,
        source,
        mut partial,
        unread,
        cut,
    } = knowledge_briefing_for(dirs, &knowledge::SCOPES, agent, true)?;
    partial |= cut;
    for repo in scoped {
        let mut scoped_dirs = dirs.clone();
        scoped_dirs.repo_root = Some(repo.clone());
        let Briefed {
            text: knowledge,
            source: still,
            partial: scoped_partial,
            cut: scoped_cut,
            ..
        } = knowledge_briefing_for(&scoped_dirs, &[Scope::Repo], None, false)?;
        partial |= scoped_partial || scoped_cut;
        // The preamble is said once, before the first knowledge of all; each
        // repository adds its section, with what its AGENTS.md still says of
        // a lesson no longer current.
        let mut knowledge = knowledge
            .strip_prefix(knowledge::PREAMBLE)
            .unwrap_or(&knowledge)
            .trim_start_matches('\n')
            .to_owned();
        if let Some(still) = still {
            knowledge.push_str(&still);
            knowledge.push('\n');
        }
        if !knowledge.is_empty() {
            if text.is_empty() {
                text.push_str(knowledge::PREAMBLE);
            }
            text.push_str(&format!(
                "\nScoped repository {}:\n{knowledge}",
                repo.display()
            ));
        }
    }
    if !scoped.is_empty() && text.len() > knowledge::BRIEFING_BUDGET {
        eprintln!(
            "ohjaa: combined scoped knowledge briefing is {} bytes, over the briefing budget \
             of {} bytes: each repository's section keeps its decisions in full within a \
             budget of its own; merge or retire nodes",
            text.len(),
            knowledge::BRIEFING_BUDGET
        );
    }
    if let Some(source) = source {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&source);
        text.push('\n');
    }
    Ok((text, partial || unread, unread))
}

fn selected_perimeter(
    root: &Path,
    in_repo: bool,
    scoped: &[PathBuf],
    mut scans: Vec<Scan>,
    mut outside: Scan,
) -> perimeter::Perimeter {
    let selected: Vec<_> = in_repo
        .then(|| root.to_path_buf())
        .into_iter()
        .chain(scoped.iter().cloned())
        .collect();
    let folder = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    outside.sessions.retain(|s| {
        std::fs::canonicalize(&s.worktree).is_ok_and(|p| p == folder)
            || selected.iter().any(|repo| scope_reaches(s, repo))
    });
    scans.push(outside);
    perimeter::scoped_view(&selected, scans)
}

fn scoped_perimeter_text(view: &perimeter::Perimeter, here: &Path) -> String {
    format!("{}\n\nOnly the launch repository, declared scope and sessions reaching them are included.\nOther repositories were not scanned. Use `toimija sessions` in one for who is live there;\nafter expanding scope, use `ohjaa brief --scope <path>`.\nUse the delivered facts instead of repeating discovery. Refresh session observations\nbefore editing if work has moved on since this briefing.\n", perimeter::briefing(view, here))
}

/// One `brief --write` target: the repository's knowledge written into its
/// file. `Ok(false)` when coverage was incomplete (said inside, file left
/// unchanged); `Err` when the target itself could not be resolved, read or
/// written — the caller skips it, says so, and continues (OHJ-001).
fn brief_write_target(file: &Path) -> Result<bool> {
    // D-19: the target names its own repository. In particular, a command
    // launched in A and pointed into B delivers B's knowledge, never A's,
    // and a target outside every repository is refused.
    let BriefTarget {
        file,
        dirs,
        root,
        suffix,
        identity,
    } = brief_target(file)?;
    let briefed = knowledge_briefing_for(&dirs, &[Scope::Repo], None, false).map_err(|error| {
        brief_target_error(
            &file,
            format!("target repository knowledge coverage cannot be determined: {error:#}"),
        )
    })?;
    // O-4: the delivery is evaluated purely — publish when the briefing's
    // coverage is complete, skip when it is not — and the publish itself
    // stays here, in the no-follow adapter. A partial or unreadable target
    // briefing is not safe to publish: the old file, including every
    // handwritten byte, stays untouched.
    let evaluation = knowledge::evaluate_delivery(&knowledge::DeliverySnapshot {
        target: suffix.clone(),
        knowledge: briefed.text,
        unread: briefed.unread,
        partial: briefed.partial,
        cut: briefed.cut,
    });
    let Some(text) = evaluation.value else {
        eprintln!(
            "ohjaa: not writing {}: target repository knowledge coverage is incomplete; the file is left unchanged",
            file.display()
        );
        return Ok(false);
    };
    // The write is anchored at the root brief_target resolved and git
    // agreed with, pinned to the identity discovered then: a root swapped
    // since is refused. Below the root no link is followed at any
    // component, at open time; missing directories are created in the walk
    // itself; and once the parent is held by descriptor, no pathname swap
    // can redirect the read or the publish.
    let anchor = nofollow::Anchor {
        path: root,
        identity,
    }
    .open()
    .map_err(|error| brief_target_error(&file, format!("{error:#}")))?;
    let (parent, name) = anchor
        .walk_to_parent(&suffix, true)
        .map_err(|error| brief_target_error(&file, format!("{error:#}")))?;
    let existing = match parent
        .read_at(&name)
        .map_err(|error| brief_target_error(&file, format!("{error:#}")))?
    {
        Some(mut handle) => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut handle, &mut text)
                .with_context(|| format!("cannot read {}", file.display()))?;
            text
        }
        None => String::new(),
    };
    let updated = knowledge::write_block(&existing, &text)
        .with_context(|| format!("not writing {}", file.display()))?;
    knowledge::write_bytes_atomic_in(&parent, &name, &file, updated.as_bytes())
        .with_context(|| format!("cannot write {}", file.display()))?;
    Ok(true)
}

fn cmd_brief(
    knowledge_only: bool,
    write: &[PathBuf],
    scope: &[String],
    agent: Option<&str>,
) -> Result<i32> {
    if !write.is_empty() {
        let mut partial = false;
        for file in write {
            // OHJ-001: a hard target error skips this target and says so;
            // the remaining targets are still written, and the result is
            // partial — one bad target never aborts the rest.
            match brief_write_target(file) {
                Ok(true) => eprintln!(
                    "ohjaa: wrote the repository's knowledge into {}",
                    file.display()
                ),
                Ok(false) => partial = true,
                Err(error) => {
                    eprintln!("ohjaa: {error:#}; the remaining targets are still written");
                    partial = true;
                }
            }
        }
        return Ok(if partial { INCOMPLETE } else { 0 });
    }
    let dirs = dirs()?;
    let (scoped, unscoped) = scoped_repos(scope, dirs.repo_root.as_deref());
    let (knowledge, partial, unread) =
        knowledge_for_work(&dirs, &scoped, agent.map(|agent| (agent, &[][..])))?;
    for path in &unscoped {
        eprintln!("ohjaa: --scope {path} is not inside a Git repository; no repository knowledge or context was read there");
    }
    let here = dirs.repo_root.clone().unwrap_or(std::env::current_dir()?);
    if unread {
        println!(
            "The knowledge could not be read: what the home's history holds cannot be read. \
             Ask the person you work for to run `ohjaa check`."
        );
    }
    if knowledge.is_empty() && !unread {
        println!("No knowledge recorded yet (`ohjaa propose`, then `ohjaa review`).");
    } else {
        print!("{knowledge}");
    }
    if knowledge_only {
        return Ok(if unscoped.is_empty() && !partial {
            0
        } else {
            INCOMPLETE
        });
    }
    // One `toimija sessions` per clone: toimija lists every worktree of the
    // clone it runs in, and the sessions outside any repository whose scope
    // names one of them.
    let mut clones: Vec<PathBuf> = Vec::new();
    let scans = dirs
        .repo_root
        .iter()
        .chain(&scoped)
        .filter(|repo| {
            let clone = knowledge::clone_key(repo);
            let first = !clones.contains(&clone);
            clones.push(clone);
            first
        })
        .map(|p| scan_repo(p))
        .collect();
    let view = selected_perimeter(
        &here,
        dirs.repo_root.is_some(),
        &scoped,
        scans,
        scan::scan_outside(),
    );
    println!("\n{}", scoped_perimeter_text(&view, &here));
    // An incomplete perimeter, or knowledge not delivered as its file is,
    // is said with the exit code.
    Ok(if unscoped.is_empty() && !partial {
        view.exit_code()
    } else {
        INCOMPLETE
    })
}

fn cmd_list(all: bool) -> Result<i32> {
    let dirs = dirs()?;
    let loaded = knowledge::load(&dirs)?;
    let mut nodes: Vec<&fk::Located> = loaded
        .nodes
        .iter()
        .filter(|l| all || l.node.status == Status::Current)
        .collect();
    nodes.sort_by(|a, b| {
        (a.scope, a.node.kind, &a.node.id).cmp(&(b.scope, b.node.kind, &b.node.id))
    });
    // Where each of this repository's own current nodes stands: in its
    // AGENTS.md, or not yet.
    let mut standing_unread = false;
    let standing = match lessons::Standing::read(&dirs) {
        Ok(standing) => standing,
        Err(error) => {
            eprintln!("ohjaa: {error:#}; what this repository's AGENTS.md holds is unknown");
            standing_unread = true;
            None
        }
    };
    for located in &nodes {
        let node = &located.node;
        println!(
            "{:<8} {:<10} {:<9} {:<32} {}  {}",
            located.scope.name(),
            node.status.name(),
            node.kind.name(),
            node.id,
            node.as_of,
            node.body.lines().next().unwrap_or("")
        );
        let status = (located.scope == Scope::Repo && node.status == Status::Current)
            .then(|| standing.as_ref().map(|standing| standing.status(node)))
            .flatten();
        if let Some(status) = status {
            println!("{:<8} {status}", "");
        }
    }
    if nodes.is_empty() && loaded.unread.is_none() {
        println!("no knowledge here yet");
    }
    for broken in &loaded.broken {
        eprintln!(
            "ohjaa: unreadable {}: {}",
            broken.path.display(),
            broken.reason
        );
    }
    let unreviewed: Vec<String> = knowledge::unreviewed_lines(&loaded, &dirs)
        .into_iter()
        .chain(knowledge::unread_line(&loaded, &dirs))
        .collect();
    for line in &unreviewed {
        eprintln!("ohjaa: not listed as it is: {line}");
    }
    // Something could not be read, or not as it is: listed in part.
    Ok(
        if loaded.broken.is_empty() && unreviewed.is_empty() && !standing_unread {
            0
        } else {
            INCOMPLETE
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn cmd_propose(
    scope: Scope,
    id: &str,
    kind: Kind,
    origin: &[String],
    refines: Option<&str>,
    supersedes: &[String],
    holds_while: &[String],
    repo: Option<&Path>,
    body: &[String],
) -> Result<i32> {
    let body = if body == ["-"] {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        text
    } else {
        body.join(" ")
    };
    // `--repo` names the repository of a repo proposal, and only that.
    let repo = match (scope, repo) {
        (Scope::Repo, Some(path)) => Some(repository_named(path)?),
        (_, Some(_)) => {
            return Err(Usage(format!(
                "--repo names the repository of a repo proposal; a {} proposal belongs to no \
                 repository: leave --repo out",
                scope.name()
            ))
            .into())
        }
        (_, None) => None,
    };
    let dirs = dirs()?;
    let loaded = knowledge::load(&dirs)?;
    // Whether its id is taken, or it holds together, cannot be told.
    if let Some(line) = knowledge::unread_line(&loaded, &dirs) {
        eprintln!("ohjaa: nothing is proposed: {line}");
        return Ok(INCOMPLETE);
    }
    let proposal = Proposal {
        scope,
        repo,
        id: id.to_owned(),
        kind,
        body,
        origin: origin.to_vec(),
        supersedes: supersedes.to_vec(),
        refines: refines.map(str::to_owned),
        holds_while: holds_while.to_vec(),
    };
    let path = knowledge::propose(&dirs, &loaded, proposal, knowledge::today())?;
    println!("proposed {id}: waiting for a person to accept it");
    eprintln!("ohjaa: {}", path.display());
    Ok(0)
}

/// The root of the repository `path`, a folder in it, names, as git says
/// (one process: what a person names is checked by git, not guessed from
/// the layout): a path that is no folder, or a folder in no repository, is
/// wrong usage.
fn repository_named(path: &Path) -> Result<PathBuf> {
    if !path.is_dir() {
        return Err(Usage(format!("--repo {} is not a folder", path.display())).into());
    }
    gitconfig::repo_of(path).ok_or_else(|| {
        Usage(format!(
            "--repo {} is not inside a git repository",
            path.display()
        ))
        .into()
    })
}

fn report(outcome: &Outcome) {
    for path in &outcome.written {
        println!("  wrote   {}", path.display());
    }
    for path in &outcome.removed {
        println!("  removed {}", path.display());
    }
}

/// The home's lock, held across a decision: its write, its commit and the
/// agents' block, so decisions made at once are a commit each, in turn.
fn decision_lock() -> Result<process::FileLock> {
    home::lock(&home::absolute(home::ohjaa_home()?))
}

/// After a person's decision on repo knowledge (an accept, a retirement, a
/// confirmation): how its line reaches the repository's AGENTS.md.
fn say_lessons(outcome: &Outcome) {
    if let Some(repo) = outcome.repo.as_deref() {
        review_text(
            "  ",
            &format!(
                "Run `ohjaa lessons` in a working copy of {} to bring its AGENTS.md in line, \
                 then commit and push it like any change.",
                knowledge::clone_checkout(repo).display()
            ),
        );
    }
}

fn cmd_decide(action: &str, id: &str, why: Option<&str>) -> Result<i32> {
    knowledge::require_person(action)?;
    let lock = decision_lock()?;
    let dirs = dirs()?;
    let today = knowledge::today();
    let (outcome, done) = match action {
        "accept" => (
            knowledge::accept(&dirs, knowledge::Which::Id(id), today)?,
            "accepted",
        ),
        "reject" => (
            knowledge::reject(&dirs, knowledge::Which::Id(id))?,
            "rejected",
        ),
        "retire" => (
            knowledge::retire(&dirs, id, why.unwrap_or(""), today)?,
            "retired",
        ),
        "confirm" => (knowledge::confirm(&dirs, id, today)?, "confirmed"),
        other => bail!("unknown decision `{other}`"),
    };
    println!("{done} {id}");
    report(&outcome);
    let in_effect = after_decision(action, id, &outcome, why, Some(&lock), false);
    if action != "reject" && in_effect {
        say_lessons(&outcome);
    }
    Ok(if in_effect { 0 } else { INCOMPLETE })
}

/// What follows a person's decision: one commit in the home's history of
/// what the decision changed there, and nothing else, under the home's
/// `lock` the decision holds; then the agents' own instruction files get
/// their knowledge block rewritten where it is, from what the history now
/// holds. Whether the decision is in effect: one whose commit fails left
/// what it wrote as a file the history does not hold, which no agent gets
/// until it is decided again.
fn after_decision(
    action: &str,
    id: &str,
    outcome: &Outcome,
    why: Option<&str>,
    lock: Option<&process::FileLock>,
    concise: bool,
) -> bool {
    let message = knowledge::decision_message(action, id, outcome, why);
    let subject = message.lines().next().unwrap_or_default();
    let committed = home::ohjaa_home().map(home::absolute).and_then(|home| {
        home::commit(&home, &message, lock, &outcome.committed)?;
        outcome.committed_in(&home);
        Ok(home)
    });
    // Captured before the match below moves `committed` (WP-09 review round 2).
    let record_home = committed.as_ref().ok().cloned();
    let in_effect = match committed {
        Ok(_) if concise => {
            println!("  Saved in your local history.");
            true
        }
        Ok(home) => {
            println!("  committed in {}: {subject}", home.display());
            true
        }
        // Nothing of it is in the home: it stands, unrecorded.
        Err(error) if outcome.committed.is_empty() => {
            eprintln!(
                "ohjaa: warning: the decision stands, but \"{subject}\" is not in the home's \
                 history: {error:#}"
            );
            true
        }
        Err(error) => {
            eprintln!(
                "ohjaa: \"{subject}\" is not committed in the home, so it is not in effect: \
                 agents get what the home's history holds. Once git can commit there, decide it \
                 again with `ohjaa review`. {error:#}"
            );
            false
        }
    };
    // WP-09 review: sync may have refreshed recorded block hashes in
    // applied.toml, which lives inside the home. Read it before, and commit
    // the refresh with the decision afterwards, so the home never sits dirty
    // and the committed recovery record is never stale. A byte-compare
    // avoids an empty commit when nothing changed.
    let record_before = record_home
        .as_ref()
        .and_then(|home| std::fs::read(crate::apply::record_path(home)).ok());
    for said in instructions::sync(concise) {
        if concise {
            review_text("  ", &said);
        } else {
            println!("  {said}");
        }
    }
    if let Some(home) = &record_home {
        let path = crate::apply::record_path(home);
        if std::fs::read(&path).ok() != record_before {
            let message = format!("applied record: block hashes after {subject}");
            if let Err(error) = home::commit(home, &message, lock, &[path]) {
                eprintln!(
                    "ohjaa: warning: the applied record was not committed ({error:#}); \
                     the home may be dirty"
                );
            }
        }
    }
    in_effect
}

/// A repository a waiting item is of, for a person: its working copy, and
/// said so when it is no repository here now.
fn repository_label(clone: &Path) -> String {
    let checkout = knowledge::clone_checkout(clone).display().to_string();
    if knowledge::clone_is_here(clone) {
        checkout
    } else {
        format!("{checkout} (no repository here now)")
    }
}

/// A waiting item as review and check name it: its id, its kind, its
/// scope and, for a repo one, its repository.
fn waiting_label(pending: &knowledge::Pending) -> String {
    let place = match &pending.repo {
        Some(repo) => format!("{} · {}", pending.scope.name(), repository_label(repo)),
        None => pending.scope.name().to_owned(),
    };
    format!(
        "{}  [{} · {}]",
        pending.node.id,
        pending.node.kind.name(),
        place
    )
}

/// A file that could not be read for what waits, named for what it is:
/// a proposal, or a node or folder of the home.
fn unreadable_line(dirs: &Dirs, broken: &knowledge::Broken) -> String {
    let what = if broken.path.starts_with(&dirs.proposals) {
        "proposal "
    } else {
        ""
    };
    format!("{what}{}: {}", broken.path.display(), broken.reason)
}

/// What review cannot read, so whether it waits cannot be told: what
/// [`knowledge::pending`] could not read, and the knowledge's own files
/// that cannot be read.
fn unreadable_for_review(
    loaded: &knowledge::Loaded,
    broken: Vec<knowledge::Broken>,
) -> Vec<knowledge::Broken> {
    let mut all = broken;
    for broken in &loaded.broken {
        if !all.iter().any(|b| b.path == broken.path) {
            all.push(broken.clone());
        }
    }
    all
}

/// Whether to paint what changed: stdout is a terminal that shows color,
/// and `NO_COLOR` does not ask for none.
fn color() -> bool {
    std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb")
}

/// How what changed is marked, said once above it.
const CHANGE_MARKS: &str = "([-removed-], {+added+})";

/// For a node a hand changed: what it changed against what the home's
/// history holds, one line each ([`word_diff`]); the file's whole text
/// against the history's when what the history holds is no node.
fn what_changed(pending: &knowledge::Pending) -> Option<Vec<String>> {
    let lines = match pending.held()? {
        Ok(held) => word_diff::node_changes(&held, &pending.node, color()),
        Err(_) => {
            let head = match &pending.edit {
                Some((_, Some(head))) => String::from_utf8_lossy(head).into_owned(),
                _ => String::new(),
            };
            let said = word_diff::words(&head, &fk::to_text(&pending.node), color());
            said.is_empty().then(Vec::new).unwrap_or_else(|| vec![said])
        }
    };
    let lines: Vec<String> = lines
        .iter()
        .flat_map(|line| line.lines())
        .map(str::to_owned)
        .collect();
    Some(if lines.is_empty() {
        vec!["nothing in its words or fields: only its spacing or layout".to_owned()]
    } else {
        lines
    })
}

/// A waiting item for `review --list`, or in full (`whole`) for review's
/// details: an edit of a node the history holds is shown as what it
/// changed, and, in full, whole as well.
fn show_pending(
    pending: &knowledge::Pending,
    duplicate_of: Option<&str>,
    loaded: &knowledge::Loaded,
    waiting: &[knowledge::Pending],
    whole: bool,
) {
    let node = &pending.node;
    println!("\n{}", waiting_label(pending));
    let changes = what_changed(pending);
    if whole || changes.is_none() {
        for line in node.body.lines() {
            println!("    {line}");
        }
        for why in &node.origin {
            println!("    why: {why}");
        }
    }
    match &pending.edit {
        Some((history::Change::Changed, _)) => println!(
            "    changed, but not by a decision: its history holds another version: {}",
            pending.path.display()
        ),
        Some(_) => println!(
            "    written, but not by a decision: not in its history: {}",
            pending.path.display()
        ),
        None => {}
    }
    if let Some(changes) = changes {
        println!("    what changed {CHANGE_MARKS}:");
        for line in changes {
            println!("      {line}");
        }
    }
    show_pending_relationships(pending, duplicate_of, loaded, waiting, false);
}

fn show_pending_relationships(
    pending: &knowledge::Pending,
    duplicate_of: Option<&str>,
    loaded: &knowledge::Loaded,
    waiting: &[knowledge::Pending],
    plain: bool,
) {
    let node = &pending.node;
    // What a node it names is now, where the item is (another repository's
    // in that repository): current, still waiting, or gone.
    let named = |id: &str| loaded.named_by(pending, id);
    let waits_too = |id: &str| {
        waiting
            .iter()
            .any(|p| p.node.id == id && (p.scope != Scope::Repo || p.repo == pending.repo))
    };
    let standing = |id: &str| {
        if let Some(located) = named(id).filter(|l| l.node.status != Status::Proposed) {
            let first = located.node.body.lines().next().unwrap_or("");
            format!("{id} ({}: {first})", located.node.status.name())
        } else if waits_too(id) {
            format!("{id} (waiting too)")
        } else {
            format!("{id} (no longer here)")
        }
    };
    if let Some(base) = &node.refines {
        let waits = named(base).is_none() && waits_too(base);
        let relation = format!(
            "{}{}",
            standing(base),
            if waits {
                "; it can be accepted once that one is"
            } else {
                ""
            }
        );
        if plain {
            review_text("  Extends: ", &relation);
        } else {
            println!("    refines: {relation}");
        }
    }
    if !node.supersedes.is_empty() {
        if plain {
            review_text(
                "  Replaces on acceptance: ",
                &node
                    .supersedes
                    .iter()
                    .map(|id| standing(id))
                    .collect::<Vec<_>>()
                    .join("; "),
            );
        } else {
            println!("    supersedes: {}", node.supersedes.join(", "));
        }
    }
    if let Some(of) = duplicate_of {
        let relation = format!("{} (their titles are near; you decide)", standing(of));
        if plain {
            review_text("  May repeat existing knowledge: ", &relation);
        } else {
            println!("    possible duplicate of: {relation}");
        }
    }
}

/// Preserve the text being decided on, including literal spacing and code
/// indentation. Let the terminal soft-wrap: reflowing words changes literals.
fn review_text(prefix: &str, text: &str) {
    for line in text.lines() {
        println!("{prefix}{line}");
    }
}

fn review_title(id: &str) -> String {
    let words = id.replace('-', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => words,
    }
}

fn show_review_card(pending: &knowledge::Pending, index: usize, total: usize) {
    let node = &pending.node;
    println!("\n── Review {index} of {total} ──\n");
    println!("  {}", review_title(&node.id));
    let (scope, effect) = match pending.scope {
        Scope::Mine => (
            "Personal",
            "Accept to use this in your future agent sessions, across repositories.",
        ),
        Scope::Machine => (
            "This machine's",
            "Accept to use this in future agent sessions on this machine.",
        ),
        Scope::Repo => (
            "Repository",
            "Accept to keep it for the repository named below; `ohjaa lessons` in a working \
             copy of it then writes it into its AGENTS.md, for you to commit.",
        ),
        other => (other.name(), "Accept to make it current."),
    };
    println!("  {scope} {}\n", node.kind.name());
    // A node a hand changed: what it changed, short; `d` shows it whole.
    if let Some(changes) = what_changed(pending) {
        println!("  What changed against your history {CHANGE_MARKS}:");
        for line in changes {
            println!("    {line}");
        }
    } else {
        review_text("  ", &node.body);
        println!("\n  Why this was proposed");
        for why in &node.origin {
            review_text("    ", why);
        }
    }
    println!();
    // A file no decision put in the history: written or changed by hand, or
    // by a decision whose commit failed. Agents do not get it as it is.
    match &pending.edit {
        Some((history::Change::Changed, _)) => review_text(
            "  ",
            &format!(
                "Changed, but not by a decision: your history holds another version of it, \
                 which is what agents get ({}). Accept to make this one what they get; reject \
                 to put back what your history holds. Details (d) show it whole.",
                pending.path.display()
            ),
        ),
        Some(_) => review_text(
            "  ",
            &format!(
                "Written, but not by a decision: it is not in your history, so no agent gets it \
                 ({}). Reject removes the file.",
                pending.path.display()
            ),
        ),
        None => {}
    }
    review_text("  ", effect);
    if let Some(repo) = &pending.repo {
        review_text("  Repository: ", &repository_label(repo));
    }
}

/// The waiting list as `ohjaa review --list --json` reports it.
#[derive(serde::Serialize)]
struct PendingJson {
    schema: &'static str,
    waiting: Vec<WaitingJson>,
    unreadable: Vec<String>,
}

/// One proposal waiting for a decision, named for a machine reader.
#[derive(serde::Serialize)]
struct WaitingJson {
    id: String,
    kind: String,
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// Its first line, for a one-line listing.
    title: String,
}

/// A proposal's first line, or its id when it has no words.
fn node_title(id: &str, body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_owned())
}

fn cmd_review(list: bool, json: bool) -> Result<i32> {
    let dirs = dirs()?;
    // What waits anywhere on this machine: every repository's too.
    let loaded = knowledge::load_everywhere(&dirs)?;
    // What waits beside the history cannot be told, nor decided against it.
    if let Some(line) = knowledge::unread_line(&loaded, &dirs) {
        diagnostic(INCOMPLETE, "ohjaa: nothing is reviewed", Some(&line));
        return Ok(INCOMPLETE);
    }
    let (waiting, broken) = knowledge::pending(&dirs, &loaded)?;
    let broken = unreadable_for_review(&loaded, broken);
    // What each may repeat, derived now, and each right after that one.
    let marks = duplicates::possible_duplicates(&loaded, &waiting, dirs.repo_clone().as_deref());
    let reviewed = duplicates::review_order(waiting.iter().cloned().zip(marks).collect());
    for broken in &broken {
        diagnostic(
            INCOMPLETE,
            &format!("ohjaa: unreadable {}", unreadable_line(&dirs, broken)),
            None,
        );
    }
    if list && json {
        let report = PendingJson {
            schema: "ohjaa-pending.v1",
            waiting: reviewed
                .iter()
                .map(|(pending, _)| WaitingJson {
                    id: pending.node.id.clone(),
                    kind: pending.node.kind.name().to_owned(),
                    scope: pending.scope.name().to_owned(),
                    repo: pending.repo.as_ref().map(|path| path.display().to_string()),
                    title: node_title(&pending.node.id, &pending.node.body),
                })
                .collect(),
            unreadable: broken
                .iter()
                .map(|broken| unreadable_line(&dirs, broken))
                .collect(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(if broken.is_empty() { 0 } else { INCOMPLETE });
    }
    if waiting.is_empty() {
        if broken.is_empty() {
            println!("nothing is waiting for a decision");
            return Ok(0);
        }
        println!("No readable proposals; {} could not be read. Fix the files reported above, then run `ohjaa review` again.", broken.len());
        return Ok(INCOMPLETE);
    }
    let mut incomplete = !broken.is_empty();
    if list {
        for (pending, of) in &reviewed {
            show_pending(pending, of.as_deref(), &loaded, &waiting, false);
        }
        println!(
            "\n{} waiting; decide with `ohjaa review` at a terminal",
            waiting.len()
        );
        return Ok(if incomplete { INCOMPLETE } else { 0 });
    }
    knowledge::require_person("review")?;
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let today = knowledge::today();
    println!("Review knowledge proposals — nothing changes until you accept or reject.");
    println!(
        "Reject dismisses a proposal. Skip or Enter leaves it for later. Quit keeps the rest."
    );
    let (mut accepted, mut rejected, mut skipped) = (0, 0, 0);
    'proposals: for (index, (listed, of)) in reviewed.iter().enumerate() {
        // Earlier choices may have made a referenced proposal current.
        let current = knowledge::load_everywhere(&dirs)?;
        if knowledge::unread_line(&current, &dirs).is_some() {
            break 'proposals;
        }
        let (still_waiting, _) = knowledge::pending(&dirs, &current)?;
        // Shown as it is now, and decided only as shown: an earlier choice,
        // or a hand, may have decided or changed it since it was listed.
        let Some(pending) = still_waiting.iter().find(|p| p.path == listed.path) else {
            println!(
                "\n  {}: no longer waits for a decision.",
                review_title(&listed.node.id)
            );
            continue;
        };
        show_review_card(pending, index + 1, reviewed.len());
        show_pending_relationships(pending, of.as_deref(), &current, &still_waiting, true);
        let accepting = loop {
            print!("\n  [a]ccept  [r]eject  [s]kip  [d]etails  [q]uit > ");
            std::io::stdout().flush()?;
            let Some(answer) = lines.next().transpose()? else {
                break 'proposals;
            };
            match answer.trim().to_ascii_lowercase().as_str() {
                "a" | "accept" => break true,
                "r" | "reject" => break false,
                "s" | "skip" | "" => {
                    skipped += 1;
                    println!("  Skipped; still waiting for your decision.");
                    continue 'proposals;
                }
                "q" | "quit" => break 'proposals,
                "d" | "details" => {
                    show_pending(pending, of.as_deref(), &current, &still_waiting, true);
                    println!("  Proposal file: {}", pending.path.display());
                }
                _ => println!("  Choose one action: a, r, s, d or q, then Enter. Nothing changed."),
            }
        };
        let id = &pending.node.id;
        // Held for the decision, never while the person thinks.
        let lock = decision_lock().with_context(|| format!(
            "review stopped before deciding {}: {accepted} accepted, {rejected} rejected, {skipped} skipped",
            review_title(id)
        ))?;
        let action = if accepting { "accept" } else { "reject" };
        // The very file shown: another repository may wait with its id too.
        let which = knowledge::Which::Shown(pending);
        let result = if accepting {
            knowledge::accept(&dirs, which, today)
        } else {
            knowledge::reject(&dirs, which)
        };
        match result {
            Ok(outcome) => {
                println!(
                    "  {}: {}",
                    if action == "accept" {
                        "Accepted"
                    } else {
                        "Rejected"
                    },
                    review_title(id)
                );
                if outcome.repo.is_some() {
                    report(&outcome);
                }
                let in_effect = after_decision(action, id, &outcome, None, Some(&lock), true);
                drop(lock);
                // Counted once it is in effect: one not committed waits still.
                if !in_effect {
                    incomplete = true;
                } else if action == "accept" {
                    accepted += 1;
                    say_lessons(&outcome);
                } else {
                    rejected += 1;
                }
            }
            Err(error) => {
                incomplete = true;
                println!("  Could not {action} this proposal: {error:#}");
            }
        }
    }
    let now = knowledge::load_everywhere(&dirs)?;
    // What still waits cannot be told: never said as nothing.
    if let Some(line) = knowledge::unread_line(&now, &dirs) {
        println!(
            "\nReview stopped: {accepted} accepted, {rejected} rejected, {skipped} skipped; what \
             still waits cannot be told."
        );
        eprintln!("ohjaa: {line}");
        return Ok(INCOMPLETE);
    }
    let (remaining, unreadable) = knowledge::pending(&dirs, &now)?;
    let unreadable = unreadable_for_review(&now, unreadable);
    println!("\nReview finished: {accepted} accepted, {rejected} rejected, {skipped} skipped; {} still waiting.", remaining.len());
    if !unreadable.is_empty() {
        println!(
            "{} more proposal file(s) could not be read; the waiting count is incomplete.",
            unreadable.len()
        );
    }
    for broken in unreadable {
        incomplete = true;
        eprintln!("ohjaa: unreadable {}", unreadable_line(&dirs, &broken));
    }
    if !remaining.is_empty() {
        println!("Continue with `ohjaa review`.");
    }
    println!("Inspect saved knowledge with `ohjaa list`.");
    Ok(if incomplete { INCOMPLETE } else { 0 })
}

/// The commands this ohjaa has, as clap knows them.
fn own_commands() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_owned())
        .chain(["help".to_owned()])
        .collect()
}

/// One of check's lines for what could not be read: an `error` for a file
/// (whether it is one), an `unread` folder or a `link`, gaps in what is
/// known.
fn say_unread(dirs: &Dirs, broken: &knowledge::Broken) -> bool {
    let line = unreadable_line(dirs, broken);
    match broken.kind {
        knowledge::Unread::File => println!("error    {line}"),
        knowledge::Unread::Folder => println!("unread   {line}"),
        knowledge::Unread::Link => println!("link     {line}"),
    }
    broken.kind == knowledge::Unread::File
}

fn cmd_check(budget: usize, strict: bool) -> Result<i32> {
    let dirs = dirs()?;
    // Every repository's lessons beside, for what waits there: only this
    // repository's knowledge, mine and machine are checked.
    let loaded = knowledge::load_everywhere(&dirs)?;
    let mut errors = 0;
    // A file that cannot be read is an error; a folder that cannot be
    // listed, or a link, a gap in what is known: each said for what it is.
    let mut gaps = 0;
    for broken in &loaded.broken {
        if say_unread(&dirs, broken) {
            errors += 1;
        } else {
            gaps += 1;
        }
    }
    if let Some(line) = knowledge::unread_line(&loaded, &dirs) {
        println!("error    {line}");
        errors += 1;
    }
    // A node file not as its history holds it: not delivered as it is. A
    // lesson's is named with its repository, this one's and every other's.
    let edit_line = |edit: &knowledge::Unreviewed, repo: Option<&Path>| {
        let path = edit.path.display();
        let what = edit.describe(&dirs.home);
        match repo {
            Some(repo) => format!("{path} (lesson of {}): {what}", repository_label(repo)),
            None => format!("{path}: {what}"),
        }
    };
    let own = dirs.repo_clone();
    let mut unreviewed: Vec<String> = loaded
        .unreviewed
        .iter()
        .map(|edit| edit_line(edit, own.as_deref().filter(|_| edit.scope == Scope::Repo)))
        .collect();
    for there in &loaded.elsewhere {
        for edit in &there.unreviewed {
            unreviewed.push(edit_line(edit, Some(&there.clone)));
        }
    }
    for line in &unreviewed {
        println!("edit     {line}");
    }
    for error in fk::validate_set(&loaded.nodes) {
        println!("error    {error}");
        errors += 1;
    }
    let flags = knowledge::flags(
        &loaded,
        dirs.repo_root.as_deref(),
        knowledge::today(),
        &own_commands(),
    );
    for flag in &flags {
        println!("flag     {}: {}", flag.id(), flag.describe());
    }
    // The agents' own block, whole, as apply would write it were there no
    // budget; it is held to its own wherever check runs.
    let block = knowledge::render_compact(&loaded, &instructions::OWN_FILE_SCOPES, usize::MAX)
        .text
        .len();
    let block_over = block > knowledge::BLOCK_BUDGET;
    if block_over {
        println!(
            "flag     the agents' own block (mine and machine) is {block} bytes, over its \
             budget of {}: merge or retire",
            knowledge::BLOCK_BUDGET
        );
    }
    // In a repository, its briefing in full: mine and machine, and its own
    // lessons. Outside every repository there is none.
    let briefing = dirs
        .repo_root
        .is_some()
        .then(|| knowledge::render(&loaded, &flags).len());
    let briefing_over = briefing.is_some_and(|size| size > budget);
    if let Some(size) = briefing.filter(|_| briefing_over) {
        println!(
            "flag     this repository's briefing is {size} bytes, over its budget of {budget}: \
             merge or retire"
        );
    }
    let over = usize::from(block_over) + usize::from(briefing_over);
    let (waiting, broken_proposals) = knowledge::pending(&dirs, &loaded)?;
    // An edit that cannot be read is said on its `edit` line.
    let edited = |path: &Path| {
        loaded
            .unreviewed
            .iter()
            .chain(loaded.elsewhere.iter().flat_map(|there| &there.unreviewed))
            .any(|edit| edit.path == path)
    };
    let said_already = |path: &Path| loaded.broken.iter().any(|b| b.path == path);
    for broken in broken_proposals
        .iter()
        .filter(|broken| !edited(&broken.path) && !said_already(&broken.path))
    {
        if say_unread(&dirs, broken) {
            errors += 1;
        } else {
            gaps += 1;
        }
    }
    // What the waiting count could not see: everything not read.
    let mut not_read: Vec<String> = Vec::new();
    for broken in loaded.broken.iter().chain(&broken_proposals) {
        let path = broken.path.display().to_string();
        if !not_read.contains(&path) {
            not_read.push(path);
        }
    }
    let partial = if not_read.is_empty() {
        String::new()
    } else {
        format!(" (partial: not read: {})", not_read.join(", "))
    };
    // Each waiting for a decision, named as `ohjaa review --list` names it.
    for pending in &waiting {
        println!("waiting  {}", waiting_label(pending));
    }
    let current = loaded
        .nodes
        .iter()
        .filter(|l| l.node.status == Status::Current)
        .count();
    for scope in knowledge::SCOPES {
        match (scope, dirs.scope_dir(scope), dirs.repo_root.as_deref()) {
            (Scope::Repo, Some(accepted), Some(root)) => println!(
                "scope    {:<8} {} ({}), accepted in {}",
                scope.name(),
                root.join("AGENTS.md").display(),
                lessons::HEADING,
                accepted.display()
            ),
            (_, Some(dir), _) => println!("scope    {:<8} {}", scope.name(), dir.display()),
            (_, None, _) => println!("scope    {:<8} (no home here)", scope.name()),
        }
    }
    println!(
        "budget   the agents' own block (mine and machine): {block} of {} bytes",
        knowledge::BLOCK_BUDGET
    );
    if let Some(size) = briefing {
        println!("budget   this repository's briefing: {size} of {budget} bytes");
    }
    println!(
        "summary  {current} current, {} waiting for a decision{partial}, {errors} error(s), {} \
         flag(s){}",
        waiting.len(),
        flags.len() + over,
        briefing
            .map(|size| format!(", briefing {size}/{budget}"))
            .unwrap_or_default()
    );
    Ok(
        if errors > 0 || (strict && (!flags.is_empty() || over > 0)) {
            1
        } else if !unreviewed.is_empty() || gaps > 0 {
            INCOMPLETE
        } else {
            0
        },
    )
}

// ---- the briefing's scope ------------------------------------------------------

/// A `--scope` path as given: a relative path is taken from the current
/// directory, `~/` from the home directory.
fn scope_path(raw: &str) -> PathBuf {
    let path = knowledge::expand_home(raw);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// The repositories `--scope` names, other than `launch`, each once and
/// canonical; and the scope paths that lie in no repository (see
/// [`scope_path`]).
fn scoped_repos(scope: &[String], launch: Option<&Path>) -> (Vec<PathBuf>, Vec<String>) {
    let launch = launch.and_then(|path| std::fs::canonicalize(path).ok());
    let mut repos: Vec<PathBuf> = Vec::new();
    let mut unscoped = Vec::new();
    for raw in scope {
        match gitconfig::repo_of(&scope_path(raw)) {
            Some(repo) if launch.as_ref() == Some(&repo) => {}
            Some(repo) => {
                if !repos.contains(&repo) {
                    repos.push(repo);
                }
            }
            None => unscoped.push(raw.clone()),
        }
    }
    (repos, unscoped)
}

/// Whether a session's declared scope reaches `dir`: a scope path inside it,
/// or one that contains it. A relative scope path is the session's own, taken
/// from its worktree.
fn scope_reaches(session: &scan::Session, dir: &Path) -> bool {
    session.scope.iter().any(|raw| {
        let path = knowledge::expand_home(raw);
        let path = if path.is_absolute() {
            path
        } else {
            session.worktree.join(path)
        };
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        path.starts_with(dir) || dir.starts_with(&path)
    })
}

/// Keep diagnostics off stdout: it may already hold a receipt or a partial report.
fn json_requested() -> bool {
    std::env::args_os()
        .skip(1)
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--json")
}

fn diagnostic(code: i32, message: &str, cause: Option<&str>) {
    if json_requested() {
        eprintln!(
            "{}",
            serde_json::json!({"code":code,"message":message,"cause":cause})
        );
    } else if let Some(why) = cause {
        eprintln!("{message}: {why}");
    } else {
        eprintln!("{message}");
    }
}

fn usage(error: clap::Error) -> ! {
    if error.use_stderr() && json_requested() {
        diagnostic(2, "wrong usage", Some(error.to_string().trim()));
        std::process::exit(2);
    }
    error.exit()
}

fn error_code(error: &anyhow::Error) -> i32 {
    if error.is::<knowledge::Refused>() {
        REFUSED
    } else if error.is::<Usage>() {
        USAGE
    } else if error.is::<knowledge::NotDone>() {
        INCOMPLETE
    } else if error.is::<process::Busy>() {
        75
    } else {
        1
    }
}

fn main() {
    let cli = Cli::try_parse().unwrap_or_else(|e| usage(e));
    let result = match &cli.command {
        Cmd::Brief {
            knowledge_only,
            write,
            scope,
            agent,
        } => cmd_brief(*knowledge_only, write, scope, agent.as_deref()),
        Cmd::List { all } => cmd_list(*all),
        Cmd::Propose {
            scope,
            id,
            kind,
            origin,
            refines,
            supersedes,
            holds_while,
            repo,
            body,
        } => cmd_propose(
            *scope,
            id,
            *kind,
            origin,
            refines.as_deref(),
            supersedes,
            holds_while,
            repo.as_deref(),
            body,
        ),
        Cmd::Review { list, json } => cmd_review(*list, *json),
        Cmd::Accept { id } => cmd_decide("accept", id, None),
        Cmd::Reject { id } => cmd_decide("reject", id, None),
        Cmd::Retire { id, why } => cmd_decide("retire", id, Some(why)),
        Cmd::Confirm { id } => cmd_decide("confirm", id, None),
        Cmd::Check { budget, strict } => cmd_check(*budget, *strict),
        Cmd::Lessons { path, dry_run } => match path {
            Some(path) => lessons::write(path, *dry_run),
            None => std::env::current_dir()
                .context("cannot tell the current folder")
                .and_then(|here| lessons::write(&here, *dry_run)),
        },
        Cmd::Apply { dry_run, undo } => {
            if *undo {
                apply::undo(*dry_run)
            } else {
                apply::apply(*dry_run)
            }
        }
        Cmd::Doctor => doctor::doctor(),
        Cmd::ExportSessions { scope, file } => {
            dirs().and_then(|dirs| export::export_sessions(&dirs, scope, file))
        }
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            let code = error_code(&error);
            diagnostic(code, "ohjaa", Some(&format!("{error:#}")));
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(worktree: &str, scope: &[&str]) -> scan::Session {
        scan::Session {
            id: "1-1".into(),
            agent: "claude".into(),
            name: None,
            role: None,
            worktree: PathBuf::from(worktree),
            branch: None,
            work: None,
            found: scan::Found::Here,
            intent: String::new(),
            scope: scope.iter().map(|path| (*path).to_owned()).collect(),
            liveness: "active".into(),
            pid_check: "alive".into(),
            idle_seconds: 0,
        }
    }

    /// The rule ohjaa holds a session's declared scope to, and toimija too:
    /// a scope path inside a repository reaches it, and so does one that
    /// contains it; a sibling whose name only begins the same does not.
    #[test]
    fn a_scope_reaches_a_repository_it_names_or_contains() {
        let repo = Path::new("/nowhere/projects/widget");
        for (scope, reaches) in [
            ("/nowhere/projects/widget/src", true),
            ("/nowhere/projects/widget", true),
            ("/nowhere/projects", true),
            ("/", true),
            ("/nowhere/projects/widget-other", false),
            ("/nowhere/projects/wid", false),
            ("/elsewhere", false),
        ] {
            assert_eq!(
                scope_reaches(&session("/tmp", &[scope]), repo),
                reaches,
                "{scope}"
            );
        }
        // A relative scope path is the session's own, from where it works.
        assert!(scope_reaches(
            &session("/nowhere/projects", &["widget/src"]),
            repo
        ));
        assert!(!scope_reaches(&session("/nowhere", &["widget"]), repo));
    }

    /// Git in the fixture's ohjaa home, read-only, with the environment's
    /// git config kept out (`gitconfig::isolate`), as `home_git` does.
    #[cfg(test)]
    fn git_in(home: &Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        command.arg("-C").arg(home).args(args);
        crate::gitconfig::isolate(&mut command);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// WP-09 review round 2: a decision commits what it changed, and then
    /// `instructions::sync` rewrites the agents' knowledge blocks — which
    /// refreshes the recorded block hashes in `applied.toml`, inside the
    /// home. Before the fix that refresh was left uncommitted: the home sat
    /// dirty and the committed recovery record was stale (RED). The scenario
    /// runs in a child process with the environment pointed at a fixture,
    /// because every piece of it reads the environment; the parent spawns
    /// this same test with the fixture's variables, as `knowledge::tests`
    /// does for the umask.
    #[test]
    fn a_decision_commits_the_record_refresh_its_sync_made() {
        if std::env::var("OHJAA_AFTER_DECISION_CHILD").is_ok() {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            let config = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
            // The person's git identity, where git reads its global config.
            let git_config = config.join("git");
            std::fs::create_dir_all(&git_config).unwrap();
            std::fs::write(
                git_config.join("config"),
                "[user]\n\tname = T\n\temail = t@example.invalid\n",
            )
            .unwrap();
            let dirs = Dirs::resolve(None).unwrap();
            std::fs::create_dir_all(&dirs.mine).unwrap();
            let node = |id: &str, body: &str| {
                format!(
                    "+++\nid = \"{id}\"\nkind = \"decision\"\nstatus = \"current\"\n\
                     as_of = 2026-10-27\norigin = [\"the origin, never in the block\"]\n+++\n{body}\n"
                )
            };
            // A current node, committed as a person's accept leaves it.
            let a = dirs.mine.join("a.md");
            std::fs::write(&a, node("a", "Code is Rust.")).unwrap();
            crate::home::commit(&dirs.home, "accept a", None, std::slice::from_ref(&a)).unwrap();
            // The agent's own instruction file, hand-written.
            let claude = home.join(".claude/CLAUDE.md");
            std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
            std::fs::write(&claude, "# Global instructions\n\nKeep me.\n").unwrap();
            // Apply writes the knowledge block and the record, and commits
            // what it changed in the home.
            assert_eq!(crate::apply::apply(false).unwrap(), 0);
            let record = crate::apply::record_path(&dirs.home);
            assert!(record.is_file(), "apply wrote the record");
            // A second node arrives. The decision commits it, and sync then
            // rewrites the block, refreshing the record's hash for it.
            let b = dirs.mine.join("b.md");
            std::fs::write(&b, node("b", "Tests first.")).unwrap();
            let outcome = Outcome {
                acceptance: None,
                written: vec![b.clone()],
                removed: Vec::new(),
                committed: vec![b.clone()],
                decided: None,
                repo: None,
            };
            assert!(after_decision("accept", "b", &outcome, None, None, false));
            // The block was rewritten, so the refresh really happened.
            let now = std::fs::read_to_string(&claude).unwrap();
            assert!(
                now.contains("Tests first."),
                "sync rewrote the block: {now}"
            );
            // And the refresh is committed: the history names it, the home
            // is clean, and the committed record is the current one.
            let log = git_in(&dirs.home, &["log", "--format=%s"]);
            assert!(
                log.contains("applied record: block hashes after accept b"),
                "the refresh is committed: {log}"
            );
            let status = git_in(&dirs.home, &["status", "--porcelain"]);
            assert!(status.is_empty(), "the home is clean: {status}");
            let at_head = git_in(&dirs.home, &["show", "HEAD:applied.toml"]);
            let on_disk = std::fs::read_to_string(&record).unwrap();
            assert_eq!(at_head, on_disk, "the committed record is the current one");
            return;
        }
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return; // no git here, as the integration tests assume
        }
        let root =
            std::env::temp_dir().join(format!("ohjaa-after-decision-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("tests::a_decision_commits_the_record_refresh_its_sync_made")
            .arg("--exact")
            .current_dir(&root)
            .env("OHJAA_AFTER_DECISION_CHILD", "1")
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            // WP-09 review round 3: whatever the parent's environment holds,
            // every agent folder and the shell's startup file stay under the
            // fixture's HOME — the real `apply` this scenario runs must
            // never reach the person's own files.
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("ZDOTDIR")
            // `isolate` keeps these for ohjaa's own git on purpose (the
            // person's identity is read from them), so the child clears
            // them itself: the fixture's git config is the XDG one above.
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_SYSTEM")
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(status.success(), "the child scenario failed: {status}");
    }
}
