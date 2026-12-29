//! The steering graph: what the people an agent works for know and have
//! decided (in the knowledge-node.v1 format).
//!
//! Toimija reports facts and refuses to decide. This is the other half: the
//! decisions, taste and lessons that steer an agent *before* it acts. Every
//! node carries its time, its why and whose it is; the scope is the directory
//! it lives in.
//!
//! | scope   | lives in                                         | changes by        |
//! |---------|--------------------------------------------------|-------------------|
//! | repo    | `<repo>/AGENTS.md`, `## Lessons` ([`crate::lessons`]) | `ohjaa lessons`, then a commit |
//! | mine    | `$XDG_CONFIG_HOME/ohjaa/mine/`                   | its owner         |
//! | machine | `$XDG_CONFIG_HOME/ohjaa/machine/`                | its owner         |
//!
//! These are [`SCOPES`]. Proposals wait in `$XDG_STATE_HOME/ohjaa/proposals/`
//! until a person accepts them, so an agent's draft never lands in a shared
//! repository by itself. An accepted repo node is kept in the home, in
//! `lessons/<clone>/` ([`accepted_dir`]), with its why, while its line goes
//! to the repository's AGENTS.md (`ohjaa lessons`).
//!
//! What is delivered is what the home's HEAD holds ([`load`]). A node file
//! that is not as HEAD holds it ([`Unreviewed`]) reaches no agent until a
//! person decides it.

use std::fmt::Write as _;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use knowledge_node::{self as fk, Date, Kind, Located, Node, Predicate, Scope, Status};

use crate::history::{self, Change, Repository};

/// A fact not re-confirmed for this long is flagged: facts expire (law 6).
pub const FACT_TTL_DAYS: i64 = 90;

/// The budget of the block `ohjaa apply` writes into each agent's own
/// instruction file (mine and machine), in bytes. Every agent loads it before
/// its first task, in every session, wherever it starts, and a short list is
/// followed more reliably than a long one; the number is chosen, not
/// measured. Past it the block keeps every decision in full and the rest by
/// priority (`keep_rank`) for as long as it fits, and names what is left by
/// count: a degrade, never a node cut short. Going over is a signal to merge
/// and prune.
pub const BLOCK_BUDGET: usize = 8_000;

/// The budget of a briefing, what `ohjaa brief` prints, in bytes: in a
/// repository, the same mine and machine in full plus that repository's own
/// lessons. Chosen too, not measured. Past it the briefing degrades as the
/// block does.
pub const BRIEFING_BUDGET: usize = 12_000;

/// The scopes ohjaa keeps knowledge in, in briefing order. The format names
/// a fourth, `ours`, which ohjaa keeps nowhere: it is never read or written.
pub const SCOPES: [Scope; 3] = [Scope::Repo, Scope::Mine, Scope::Machine];

fn nonempty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn home() -> Result<PathBuf> {
    nonempty_env("HOME").context("HOME is not set")
}

/// `$XDG_CONFIG_HOME`, else `~/.config`. An empty variable counts as unset.
pub fn config_home() -> Result<PathBuf> {
    Ok(match nonempty_env("XDG_CONFIG_HOME") {
        Some(dir) => dir,
        None => home()?.join(".config"),
    })
}

/// `$XDG_STATE_HOME`, else `~/.local/state`.
pub fn state_home() -> Result<PathBuf> {
    Ok(match nonempty_env("XDG_STATE_HOME") {
        Some(dir) => dir,
        None => home()?.join(".local").join("state"),
    })
}

pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), nonempty_env("HOME")) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// Where every scope and the waiting proposals live, resolved once.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// The repository the command runs in, when it runs in one.
    pub repo_root: Option<PathBuf>,
    /// The home: a git repository whose HEAD is what is delivered.
    pub home: PathBuf,
    /// The state home: `$XDG_STATE_HOME/ohjaa`, including waiting proposals.
    pub state: PathBuf,
    pub mine: PathBuf,
    pub machine: PathBuf,
    /// The accepted repo knowledge, `lessons/<clone>/` in the home.
    pub lessons: PathBuf,
    pub proposals: PathBuf,
}

impl Dirs {
    pub fn resolve(repo_root: Option<&Path>) -> Result<Dirs> {
        let home = crate::home::absolute(config_home()?.join("ohjaa"));
        let state = crate::home::absolute(state_home()?.join("ohjaa"));
        Ok(Dirs {
            repo_root: repo_root.map(Path::to_path_buf),
            mine: home.join("mine"),
            machine: home.join("machine"),
            lessons: home.join("lessons"),
            home,
            state: state.clone(),
            proposals: state.join("proposals"),
        })
    }

    /// The knowledge directory of a scope, or `None` when the scope has no
    /// home here: not inside a repository, or not one of [`SCOPES`].
    pub fn scope_dir(&self, scope: Scope) -> Option<PathBuf> {
        match scope {
            Scope::Repo => self
                .repo_root
                .as_ref()
                .map(|root| accepted_dir(&self.lessons, root)),
            Scope::Mine => Some(self.mine.clone()),
            Scope::Machine => Some(self.machine.clone()),
            Scope::Ours => None,
        }
    }

    /// Where a proposal for `scope` waits. Repo proposals wait per clone
    /// ([`clone_key`]), never per worktree: a worktree removed before the
    /// proposal is decided takes nothing with it.
    pub fn proposal_dir(&self, scope: Scope, repo: Option<&Path>) -> Result<PathBuf> {
        let dir = self.proposals.join(scope.name());
        Ok(match scope {
            Scope::Repo => dir.join(encode_repo(&clone_key(
                repo.context("a repo proposal needs the repository it belongs to")?,
            ))),
            _ => dir,
        })
    }

    /// The clone the command runs in, when it runs in a repository.
    pub fn repo_clone(&self) -> Option<PathBuf> {
        self.repo_root.as_deref().map(clone_key)
    }
}

/// The clone `repo` is a checkout of, as its common git directory read from
/// git's layout (no git process), else `repo` itself: every worktree of a
/// clone shares the repo knowledge accepted for it.
pub fn clone_key(repo: &Path) -> PathBuf {
    let common = repo
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .and_then(crate::gitconfig::common_dir_in);
    let key = common.unwrap_or_else(|| repo.to_path_buf());
    std::fs::canonicalize(&key).unwrap_or(key)
}

/// A working copy of the clone `clone` names ([`clone_key`]): its main
/// checkout, when its common git directory is that checkout's `.git`; else
/// `clone` itself.
pub fn clone_checkout(clone: &Path) -> PathBuf {
    match (clone.file_name(), clone.parent()) {
        (Some(name), Some(main)) if name == ".git" => main.to_path_buf(),
        _ => clone.to_path_buf(),
    }
}

/// Where ohjaa keeps the repo knowledge accepted for `repo`'s clone, each
/// node with its why: in the home (`lessons` is its `lessons/`), committed
/// as every decision is, never in the repository.
pub fn accepted_dir(lessons: &Path, repo: &Path) -> PathBuf {
    lessons.join(encode_repo(&clone_key(repo)))
}

/// Where the decision envelopes of `scope` live in the home (CL-02-O O-1,
/// ratified 2026-12-28): `decisions/<scope>/`, and for repo knowledge
/// `decisions/repo/<clone-key>/`, the clone key encoded as [`accepted_dir`]
/// encodes it — mirroring where proposals wait ([`Dirs::proposal_dir`]).
/// The clone key stays in the path, never in the envelope's contents (X-6).
pub fn decision_dir(home: &Path, scope: Scope, repo: Option<&Path>) -> Result<PathBuf> {
    let dir = home.join("decisions").join(scope.name());
    Ok(match scope {
        Scope::Repo => dir.join(encode_repo(&clone_key(
            repo.context("a repo decision needs the repository it belongs to")?,
        ))),
        _ => dir,
    })
}

/// A repository path as one directory name: `/a/b` → `a%2Fb` (and `%` → `%25`).
fn encode_repo(repo: &Path) -> String {
    repo.to_string_lossy()
        .trim_start_matches('/')
        .replace('%', "%25")
        .replace('/', "%2F")
}

fn decode_repo(name: &str) -> PathBuf {
    PathBuf::from(format!("/{}", name.replace("%2F", "/").replace("%25", "%")))
}

/// What could not be read, and why.
#[derive(Debug, Clone)]
pub struct Broken {
    pub path: PathBuf,
    pub reason: String,
    pub kind: Unread,
}

/// What kind of thing a [`Broken`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unread {
    /// A file whose text cannot be read as a node.
    File,
    /// A folder that cannot be listed: what is in it is not known.
    Folder,
    /// A link, which ohjaa neither reads nor writes through.
    Link,
}

/// What is said of a link in the home.
pub const LINK_REASON: &str = "is a link: ohjaa reads and writes nothing through it, and reads \
                               what the home's history holds of what lies past it";

/// A change ohjaa refuses to make: a person-only decision attempted without a
/// person, or a result that would not hold together. Exit code 3, distinct
/// from a failure to act.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refuse<T>(reason: String) -> Result<T> {
    Err(Refused(reason).into())
}

/// A decision not made because something in its way cannot be decided by
/// it: a file at its destination that cannot be read, or that waits for a
/// decision of its own. Exit code 4, done in part: nothing was written.
#[derive(Debug)]
pub struct NotDone(pub String);

impl std::fmt::Display for NotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotDone {}

/// A node file that is not as its history holds it: written or edited by
/// hand, or by a decision whose commit failed. It reaches no agent (what the
/// history holds of it does) until a person decides it, or it is undone.
#[derive(Debug, Clone)]
pub struct Unreviewed {
    pub scope: Scope,
    pub path: PathBuf,
    pub change: Change,
    /// The file as it is now, read as a node, or why it cannot be; `None`
    /// when it is gone.
    pub now: Option<std::result::Result<Node, String>>,
    /// What the history holds of it, for an edit or a deletion, byte for
    /// byte.
    pub head: Option<Vec<u8>>,
}

impl Unreviewed {
    /// What it is and how it is resolved, for a person: `home` is the home.
    pub fn describe(&self, home: &Path) -> String {
        let relative = self.path.strip_prefix(home).unwrap_or(&self.path);
        let git = format!("git -C {}", home.display());
        let whose = "the home's history";
        if let Some(Err(reason)) = &self.now {
            let held = match self.change {
                Change::New => "and is not in",
                _ => "and differs from what is in",
            };
            return format!(
                "cannot be read as a node ({reason}), {held} {whose}, so no agent gets it as it \
                 is: fix the file, or remove it"
            );
        }
        match self.change {
            Change::New => format!(
                "not in {whose}, so no agent gets it: decide it with `ohjaa review`, or remove \
                 the file"
            ),
            Change::Changed => format!(
                "differs from what {whose} holds, which is what agents get: decide the edit \
                 with `ohjaa review`, or discard it (`{git} restore --source=HEAD --staged \
                 --worktree -- {}`)",
                relative.display()
            ),
            Change::Deleted => format!(
                "deleted, but not by a decision, so agents still get it as {whose} holds it: \
                 put it back (`{git} restore --source=HEAD --staged --worktree -- {}`), or \
                 decide it (`ohjaa retire` for knowledge, `ohjaa review` for a proposal)",
                relative.display()
            ),
        }
    }
}

/// What is said when what the home's history holds cannot be read at all.
pub fn unread_line(loaded: &Loaded, dirs: &Dirs) -> Option<String> {
    loaded.unread.as_ref().map(|why| {
        format!(
            "what the home's history holds cannot be read, so none of its knowledge is read \
             ({}: {why})",
            dirs.home.display()
        )
    })
}

/// Each file of `loaded` not as its history holds it, and what to do: one
/// line each, `<path>: <what>`.
pub fn unreviewed_lines(loaded: &Loaded, dirs: &Dirs) -> Vec<String> {
    loaded
        .unreviewed
        .iter()
        .map(|edit| format!("{}: {}", edit.path.display(), edit.describe(&dirs.home)))
        .collect()
}

/// Every node loaded from the scopes that have a home here.
#[derive(Debug, Default)]
pub struct Loaded {
    pub nodes: Vec<Located>,
    /// The file each node was read from, index for index with `nodes`.
    pub files: Vec<PathBuf>,
    pub broken: Vec<Broken>,
    /// Why what the home's history holds could not be read at all; then no
    /// node of the home is read, and none may be written as if there were
    /// none.
    pub unread: Option<String>,
    /// Node files not as the home's history holds them: not delivered as
    /// they are now.
    pub unreviewed: Vec<Unreviewed>,
    /// Every other repository's lessons the home keeps, read only by
    /// [`load_everywhere`], for what waits there for a decision.
    pub elsewhere: Vec<Elsewhere>,
    /// What [`load_everywhere`] could not list or read of them, and why:
    /// whether something there waits cannot be told.
    pub elsewhere_broken: Vec<Broken>,
    /// The clone the command runs in, when it runs in one.
    pub own: Option<PathBuf>,
}

/// The accepted lessons of a repository other than the one a command runs
/// in, read beside the rest ([`load_everywhere`]) only for what waits there
/// for a decision: they are never delivered, validated or flagged from
/// here.
#[derive(Debug, Clone)]
pub struct Elsewhere {
    /// The clone they are kept for ([`clone_key`]), as their folder in the
    /// home names it. It may be gone ([`clone_is_here`]).
    pub clone: PathBuf,
    /// Their folder in the home, `lessons/<clone>/`.
    pub folder: PathBuf,
    /// Every node the history holds there.
    pub nodes: Vec<Located>,
    /// The nodes the history holds there as proposed, each with its file.
    pub proposed: Vec<(Node, PathBuf)>,
    /// Their files not as the history holds them.
    pub unreviewed: Vec<Unreviewed>,
}

/// Whether the clone `clone` names ([`clone_key`]) is a repository here
/// now: its common git directory, which holds its HEAD.
pub fn clone_is_here(clone: &Path) -> bool {
    clone.join("HEAD").is_file()
}

impl Loaded {
    /// The first node with this id, for questions an ambiguous id cannot hurt.
    pub fn get(&self, id: &str) -> Option<&Located> {
        self.nodes.iter().find(|located| located.node.id == id)
    }

    /// The node `id` names as `waiting` sees it: for another repository's
    /// item, among that repository's lessons ([`load_everywhere`]), mine
    /// and machine; else among what this command loaded ([`Loaded::get`]).
    pub fn named_by(&self, waiting: &Pending, id: &str) -> Option<&Located> {
        let theirs =
            waiting.scope == Scope::Repo && waiting.repo.is_some() && waiting.repo != self.own;
        if !theirs {
            return self.get(id);
        }
        self.elsewhere
            .iter()
            .filter(|there| Some(&there.clone) == waiting.repo.as_ref())
            .flat_map(|there| &there.nodes)
            .chain(
                self.nodes
                    .iter()
                    .filter(|located| located.scope != Scope::Repo),
            )
            .find(|located| located.node.id == id)
    }

    /// The one node with this id and its file. An id defined in more than one
    /// scope is refused: changing "it" could change the wrong one.
    pub fn unique(&self, id: &str) -> Result<Option<(&Located, &Path)>> {
        let mut found = self
            .nodes
            .iter()
            .zip(&self.files)
            .filter(|(located, _)| located.node.id == id);
        let first = found.next();
        if found.next().is_some() {
            return refuse(format!(
                "`{id}` is defined in more than one scope; resolve that by hand first (`ohjaa check`)"
            ));
        }
        Ok(first.map(|(located, file)| (located, file.as_path())))
    }
}

fn markdown_files(dir: &Path) -> std::result::Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let entries = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<PathBuf>>>()
        .map_err(|error| error.to_string())?;
    let mut files: Vec<PathBuf> = entries
        .into_iter()
        .filter(|path| {
            // Include a link even when its target is missing or is a folder:
            // it is a coverage gap to report, never something to follow.
            (is_link(path) || path.is_file())
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(history::node_name)
        })
        .collect();
    files.sort();
    Ok(files)
}

fn read_node(path: &Path) -> std::result::Result<Node, String> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if no_follow_open_error(&error) => {
            return Err("is a link, which is not read".to_owned());
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    node_from(path, &text)
}

/// `bytes` read as the node of the file at `path`: UTF-8, or no node.
fn node_from_bytes(path: &Path, bytes: &[u8]) -> std::result::Result<Node, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8".to_owned())?;
    node_from(path, text)
}

/// `text` read as the node of the file at `path`.
fn node_from(path: &Path, text: &str) -> std::result::Result<Node, String> {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| "file name is not UTF-8".to_owned())?;
    fk::parse_node(stem, text).map_err(|error| error.to_string())
}

/// Every node of [`SCOPES`] that has a home here, as the home's HEAD holds
/// it: mine, machine, and the accepted lessons of the repository it runs
/// in. A file that is not as HEAD holds it is not read as it is now: what
/// HEAD holds of it is, and it is [`Unreviewed`]. A history that cannot be
/// read is said ([`Loaded::broken`]), and none of its files is read.
pub fn load(dirs: &Dirs) -> Result<Loaded> {
    load_with(dirs, false)
}

/// As [`load`], and beside it every other repository's lessons the home
/// keeps ([`Loaded::elsewhere`]), in the same one read of its history: what
/// waits for a decision anywhere on this machine. A folder of the home's
/// `lessons/` the history alone still holds is not read: what was in it
/// waits for nothing.
pub fn load_everywhere(dirs: &Dirs) -> Result<Loaded> {
    load_with(dirs, true)
}

/// The folders of `lessons/` in the home, by name; none when there is no
/// such folder, and why when it cannot be listed.
/// The folders of `lessons/` in the home, by name, and each entry whose
/// kind cannot be told (a link that leads nowhere, say), with why; none
/// when there is no such folder, and why when it cannot be listed.
fn lesson_folders(lessons: &Path) -> std::result::Result<(Vec<PathBuf>, Vec<Broken>), String> {
    // `lessons/` itself a link: nothing past it is listed.
    if std::fs::symlink_metadata(lessons).is_ok_and(|meta| meta.file_type().is_symlink()) {
        let link = Broken {
            path: lessons.to_path_buf(),
            reason: LINK_REASON.to_owned(),
            kind: Unread::Link,
        };
        return Ok((Vec::new(), vec![link]));
    }
    let entries = match std::fs::read_dir(lessons) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()))
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut folders = Vec::new();
    let mut unknown = Vec::new();
    let cannot = |path: PathBuf, why: String| Broken {
        path,
        reason: format!(
            "{why}: whether a repository's lessons there wait for a decision cannot be told"
        ),
        kind: Unread::Folder,
    };
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        // What the entry itself is, never what a link leads to, which may
        // lie outside the home: a failure is never "not a folder".
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(entry.path()),
            Ok(kind) if kind.is_symlink() => unknown.push(Broken {
                path: entry.path(),
                reason: LINK_REASON.to_owned(),
                kind: Unread::Link,
            }),
            Ok(_) => {}
            Err(error) => unknown.push(cannot(entry.path(), format!("cannot be read ({error})"))),
        }
    }
    folders.sort();
    unknown.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((folders, unknown))
}

/// The D-03 state vocabulary (X-3): what the fact is — `state` describes the
/// fact, never the read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The source was asked and authoritatively has no such record: the home
    /// has no history at all.
    Absent,
    /// An authoritative, readable answer of zero nodes.
    Empty,
    /// At least one node is delivered.
    Readable,
    /// No node is delivered, but files wait for a person's decision.
    Pending,
    /// The value cannot be asserted from what was read.
    Unknown,
}

/// The D-03 coverage vocabulary (X-3): what the read was — `coverage`
/// describes the read, never the fact. `Complete` is the projector's
/// assertion, never a consumer's inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    Complete,
    Partial,
    Failed,
}

/// The structured gap kinds of the contract's vocabulary (envelope.v1.md §4).
/// Which kind maps to which ohjaa situation is this projector's choice — the
/// per-consumer mapping is the contract's open OQ-6. All six kinds of the
/// vocabulary are declared here; the node-file projector constructs three,
/// and the envelope-reading projector (O-7/O-8) the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // variants the node-file projector does not construct yet
pub enum GapKind {
    Unreadable,
    Unsupported,
    Conflicting,
    Unavailable,
    Invalid,
    Incomplete,
}

/// A structured gap (D-03): what could not be read or decided. Safe
/// identifiers only (X-6) — a home-relative path, never an absolute path,
/// and no raw text; the detailed local diagnostic stays in [`Broken`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub kind: GapKind,
    /// The home-relative path of the file or folder the gap is about; "."
    /// for the home's history itself.
    pub path: String,
    /// The subject the gap is about, for envelope gaps (O-7/O-8): the
    /// subject key, a safe identifier.
    pub subject: Option<String>,
    /// What happened, in the projector's own safe words.
    pub reason: &'static str,
    /// Whether the gap affects what is delivered now.
    pub affects_current: bool,
}

/// One input file's content identity: what HEAD holds of it and what the
/// folder holds now, each by SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFile {
    /// The home-relative path.
    pub path: String,
    pub head: Option<String>,
    pub now: Option<String>,
}

/// The exact inputs a projection read, by content identity (D-03's
/// `input_snapshot`): two projections can be compared input for input —
/// the folders read, what could not be listed, the links met, and each
/// file's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputIdentity {
    /// Whether the home has a history at all.
    pub history: bool,
    /// The scope folders read, as `<scope>:<home-relative path>`.
    pub folders: Vec<String>,
    /// The other repositories' lesson folders read, home-relative.
    pub others: Vec<String>,
    /// The envelope leaf folders read, home-relative.
    pub envelope_folders: Vec<String>,
    /// The folders that could not be listed, home-relative.
    pub unreadable: Vec<String>,
    /// The links met, home-relative.
    pub links: Vec<String>,
    /// The `lessons/` listing's own failures, as `<kind>:<home-relative
    /// path>:<reason>`: they ride in the delivered value, so they are
    /// inputs too.
    pub elsewhere_broken: Vec<String>,
    /// The problems met enumerating the decision-envelope folders, as
    /// `<kind>:<home-relative path>:<reason>`: each is said as a gap, so a
    /// missing `decisions/` folder and one replaced by a link never produce
    /// the same identity with different coverage.
    pub envelope_problems: Vec<String>,
    /// Whether the home's history could not be read at all.
    pub unread: bool,
    pub files: Vec<InputFile>,
}

/// The exact inputs a projection of the current knowledge read (O-3): what
/// the home's HEAD holds of the knowledge folders, what the folders hold
/// now, and what could not be read. Captured by the adapter ([`capture`]);
/// [`project_current`] is pure over it, so a test can build one by hand.
pub struct InputSnapshot {
    /// The home the inputs were read from, for home-relative identities.
    pub home: PathBuf,
    /// Whether the home has a history at all (no `.git`, or none with HEAD).
    pub born: bool,
    /// The clone the command runs in, when it runs in one.
    pub own: Option<PathBuf>,
    /// The scope folders read, in briefing order.
    pub folders: Vec<(Scope, PathBuf)>,
    /// Every other repository's lessons folder read beside them.
    pub others: Vec<PathBuf>,
    /// What the `lessons/` listing itself could not tell, already said.
    pub elsewhere_listing_broken: Vec<Broken>,
    /// Each file read, as HEAD holds it and as the folder holds it now.
    pub files: Vec<history::File>,
    /// Each folder that could not be listed, and why.
    pub unreadable: Vec<(PathBuf, String)>,
    /// Each link met; nothing is read through one.
    pub links: Vec<PathBuf>,
    /// Why what the home's history holds could not be read at all.
    pub unread: Option<String>,
    /// The decision-envelope leaf folders read beside the node folders
    /// (O-7/O-8), and the envelope files read from them.
    pub envelope_folders: Vec<PathBuf>,
    pub envelopes: Vec<history::File>,
    /// What the envelope enumeration itself could not tell.
    pub envelope_problems: Vec<EnvelopeProblem>,
}

/// One subject's projection from the decision envelopes (O-7/O-8): its
/// head envelopes as HEAD holds them, and its state. More than one head is
/// a conflict of hand-made siblings — the subject is unknown, never
/// guessed between, and both are preserved (ARC-005). Subjects group per
/// envelope folder, so two clones' identically named lessons never
/// conflate: the folder carries the clone context (X-6 keeps it out of
/// the envelope's contents).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectProjection {
    /// The subject key (`type:scope:id` — safe identifiers only, X-6).
    pub subject: String,
    /// The envelope folder, home-relative (`decisions/mine`,
    /// `decisions/repo/<clone-key>`).
    pub folder: String,
    /// The head envelope ids; more than one is a conflict.
    pub heads: Vec<String>,
    pub state: State,
}

/// A problem the adapter met while enumerating the decision envelopes
/// (O-7/O-8): an unlistable folder, a link, an unknown scope folder. The
/// projector says each as a gap — never silently, never as complete
/// coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeProblem {
    pub path: PathBuf,
    pub kind: GapKind,
    pub reason: &'static str,
}

/// The D-03 result shape (X-3) of projecting the current knowledge: the
/// readable value, the state of the fact, the coverage of the read, the
/// structured gaps, the exact inputs used, and the projector's version.
/// Today's surfaces consume only `value` — the compatibility projector
/// ([`load`]) — so coverage and state ride on this new shape alone (X-2,
/// X-3); no existing artifact changes (v1 documents frozen). The D-03
/// fields are pinned by the projector's tests and read by the
/// envelope-reading projector (O-7/O-8); no v1 surface consumes them yet.
#[allow(dead_code)] // the D-03 fields ride on the new shape alone (X-3)
pub struct Projected {
    pub value: Loaded,
    pub state: State,
    pub coverage: Coverage,
    pub gaps: Vec<Gap>,
    /// Each enveloped subject's projection (O-7/O-8).
    pub subjects: Vec<SubjectProjection>,
    pub input_snapshot: InputIdentity,
    pub producer_version: &'static str,
}

/// The projector's version, recorded beside every projection (D-03).
pub const PROJECTOR_VERSION: &str =
    concat!("ohjaa-knowledge-projector/", env!("CARGO_PKG_VERSION"));

/// The decision-envelope leaf folders under the home's `decisions/`, from
/// the disk (O-7/O-8): `decisions/<scope>/` for mine and machine, and
/// `decisions/repo/<clone-key>/` for repo knowledge — the layout
/// [`decision_dir`] writes — together with every problem met: a folder
/// that cannot be listed, a link, an unknown scope folder. Nothing is
/// silently skipped: each problem is said by the projector as a gap.
/// Folders HEAD holds that the disk no longer does are discovered from
/// the history itself ([`capture`]), not here.
fn envelope_leaves(home: &Path) -> (Vec<PathBuf>, Vec<EnvelopeProblem>) {
    let decisions = home.join("decisions");
    let mut leaves = Vec::new();
    let mut problems = Vec::new();
    // `decisions/` itself a link: nothing past it is listed, as with
    // `lessons/` — what a link leads to may lie outside the home.
    if std::fs::symlink_metadata(&decisions).is_ok_and(|meta| meta.file_type().is_symlink()) {
        problems.push(EnvelopeProblem {
            path: decisions,
            kind: GapKind::Unavailable,
            reason: "a link among the decision envelopes, not read",
        });
        return (leaves, problems);
    }
    let entries = match std::fs::read_dir(&decisions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (leaves, problems),
        Err(_) => {
            problems.push(EnvelopeProblem {
                path: decisions,
                kind: GapKind::Unreadable,
                reason: "the decision-envelope folder cannot be listed",
            });
            return (leaves, problems);
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                problems.push(EnvelopeProblem {
                    path: decisions.clone(),
                    kind: GapKind::Unreadable,
                    reason: "a decision-envelope folder entry cannot be read",
                });
                continue;
            }
        };
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // What the entry itself is, never what a link leads to; a failure
        // to say is never "not a folder".
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => {
                problems.push(EnvelopeProblem {
                    path,
                    kind: GapKind::Unreadable,
                    reason: "a decision-envelope folder entry cannot be read",
                });
                continue;
            }
        };
        if kind.is_symlink() {
            problems.push(EnvelopeProblem {
                path,
                kind: GapKind::Unavailable,
                reason: "a link among the decision envelopes, not read",
            });
            continue;
        }
        if !kind.is_dir() {
            continue;
        }
        match name.as_str() {
            "mine" | "machine" => leaves.push(path),
            "repo" => match std::fs::read_dir(&path) {
                Ok(inner) => {
                    for entry in inner {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(_) => {
                                problems.push(EnvelopeProblem {
                                    path: path.clone(),
                                    kind: GapKind::Unreadable,
                                    reason: "a decision-envelope folder entry cannot be read",
                                });
                                continue;
                            }
                        };
                        if entry.file_name().to_string_lossy().starts_with('.') {
                            continue;
                        }
                        let path = entry.path();
                        match entry.file_type() {
                            Ok(kind) if kind.is_symlink() => {
                                problems.push(EnvelopeProblem {
                                    path,
                                    kind: GapKind::Unavailable,
                                    reason: "a link among the decision envelopes, not read",
                                });
                            }
                            Ok(kind) if kind.is_dir() => leaves.push(path),
                            Ok(_) => {}
                            Err(_) => problems.push(EnvelopeProblem {
                                path,
                                kind: GapKind::Unreadable,
                                reason: "a decision-envelope folder entry cannot be read",
                            }),
                        }
                    }
                }
                Err(_) => problems.push(EnvelopeProblem {
                    path,
                    kind: GapKind::Unreadable,
                    reason: "the repo decision-envelope folder cannot be listed",
                }),
            },
            _ => problems.push(EnvelopeProblem {
                path,
                kind: GapKind::Unsupported,
                reason: "an unknown decision-envelope scope folder",
            }),
        }
    }
    leaves.sort();
    (leaves, problems)
}

/// Capture the inputs of a projection: the folders to read, what the
/// `lessons/` listing tells, and what the home's history holds of them —
/// the IO half of [`load_with`], which [`project_current`] then projects.
/// A read that fails is captured as [`InputSnapshot::unread`], as today's
/// loader says it, never as an empty result. The decision-envelope leaf
/// folders are read in the same one `git cat-file --batch` as the node
/// folders (O-7/O-8), so the envelopes cost no new git process.
fn capture(dirs: &Dirs, everywhere: bool) -> InputSnapshot {
    let folders: Vec<(Scope, PathBuf)> = SCOPES
        .into_iter()
        .filter_map(|scope| dirs.scope_dir(scope).map(|dir| (scope, dir)))
        .collect();
    let mut others: Vec<PathBuf> = Vec::new();
    let mut elsewhere_listing_broken: Vec<Broken> = Vec::new();
    if everywhere {
        match lesson_folders(&dirs.lessons) {
            Ok((found, unknown)) => {
                let not_own = |dir: &PathBuf| !folders.iter().any(|(_, own)| own == dir);
                others.extend(found.into_iter().filter(not_own));
                elsewhere_listing_broken.extend(unknown.into_iter().filter(|b| not_own(&b.path)));
            }
            Err(why) => elsewhere_listing_broken.push(Broken {
                path: dirs.lessons.clone(),
                reason: format!(
                    "cannot be listed ({why}): whether a repository's lessons wait for a \
                     decision cannot be told"
                ),
                kind: Unread::Folder,
            }),
        }
    }
    // Whether the home has a history at all: the same check
    // `history::Repository` makes before it reads.
    let dot_git = dirs.home.join(".git");
    let born = dot_git.is_file() || dot_git.join("HEAD").exists();
    let (envelope_folders, envelope_problems) = envelope_leaves(&dirs.home);
    let mut snapshot = InputSnapshot {
        home: dirs.home.clone(),
        born,
        own: dirs.repo_clone(),
        folders,
        others,
        elsewhere_listing_broken,
        files: Vec::new(),
        unreadable: Vec::new(),
        links: Vec::new(),
        unread: None,
        envelope_folders,
        envelopes: Vec::new(),
        envelope_problems,
    };
    let dirs_only: Vec<PathBuf> = snapshot
        .folders
        .iter()
        .map(|(_, dir)| dir.clone())
        .chain(snapshot.others.iter().cloned())
        .collect();
    // Node folders and envelope leaf folders in the same one batch. The
    // extra trees are the envelope scopes — a closed vocabulary — asked in
    // the same process, so what HEAD holds that the disk no longer does is
    // discovered, never silently missed.
    let mut read_folders: Vec<(PathBuf, history::Kind)> = dirs_only
        .iter()
        .map(|dir| (dir.clone(), history::Kind::Node))
        .collect();
    read_folders.extend(
        snapshot
            .envelope_folders
            .iter()
            .map(|dir| (dir.clone(), history::Kind::Envelope)),
    );
    let decisions = dirs.home.join("decisions");
    let extra_trees: Vec<PathBuf> = ["", "mine", "machine", "repo"]
        .iter()
        .map(|scope| {
            if scope.is_empty() {
                decisions.clone()
            } else {
                decisions.join(scope)
            }
        })
        .collect();
    let home = Repository(&dirs.home);
    let parent = everywhere.then_some(dirs.lessons.as_path());
    let history::Snapshot {
        mut files,
        mut unreadable,
        held_folders,
        held_trees,
        mut links,
    } = match history::read_beside_pairs(home, &read_folders, parent, &extra_trees) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            snapshot.unread = Some(format!("{error:#}"));
            return snapshot;
        }
    };
    // What HEAD holds of the envelope scopes that the disk no longer does:
    // leaf folders read in one more read, as a removed lessons folder is.
    // An unknown scope folder HEAD holds is said, never guessed at.
    let mut head_only_leaves: Vec<PathBuf> = Vec::new();
    for (tree, names) in &held_trees {
        let scope = tree
            .strip_prefix(&decisions)
            .ok()
            .and_then(|rest| rest.to_str())
            .unwrap_or_default();
        match scope {
            "" => {
                for name in names {
                    if !matches!(name.as_str(), "mine" | "machine" | "repo") {
                        snapshot.envelope_problems.push(EnvelopeProblem {
                            path: decisions.join(name),
                            kind: GapKind::Unsupported,
                            reason: "an unknown decision-envelope scope folder",
                        });
                    }
                }
            }
            "mine" | "machine" => {
                // An entry exists only when HEAD holds the tree itself;
                // its names are envelope files, not folders.
                let leaf = decisions.join(scope);
                if !snapshot.envelope_folders.contains(&leaf) {
                    head_only_leaves.push(leaf);
                }
            }
            "repo" => {
                for name in names {
                    let leaf = decisions.join("repo").join(name);
                    if !snapshot.envelope_folders.contains(&leaf) {
                        head_only_leaves.push(leaf);
                    }
                }
            }
            _ => {}
        }
    }
    if !head_only_leaves.is_empty() {
        let pairs: Vec<(PathBuf, history::Kind)> = head_only_leaves
            .iter()
            .map(|dir| (dir.clone(), history::Kind::Envelope))
            .collect();
        match history::read_beside_pairs(home, &pairs, None, &[]) {
            Ok(more) => {
                files.extend(more.files);
                for (dir, _) in &more.unreadable {
                    snapshot.envelope_problems.push(EnvelopeProblem {
                        path: dir.clone(),
                        kind: GapKind::Unreadable,
                        reason: "a decision-envelope folder cannot be listed",
                    });
                }
                for link in &more.links {
                    snapshot.envelope_problems.push(EnvelopeProblem {
                        path: link.clone(),
                        kind: GapKind::Unavailable,
                        reason: "a link among the decision envelopes, not read",
                    });
                }
                snapshot.envelope_folders.extend(head_only_leaves);
            }
            Err(error) => {
                snapshot.unread = Some(format!("{error:#}"));
                return snapshot;
            }
        }
    }
    // A repository's folder the history holds and the home no longer does,
    // removed whole by hand: what waits there, and what was deleted, is read
    // from the history, in one more read.
    let removed: Vec<PathBuf> = held_folders
        .into_iter()
        .filter(|dir| !dirs_only.contains(dir))
        .filter(|dir| {
            !snapshot
                .elsewhere_listing_broken
                .iter()
                .any(|b| b.path == *dir)
        })
        .collect();
    if !removed.is_empty() {
        match history::read(home, &removed) {
            Ok(more) => {
                files.extend(more.files);
                unreadable.extend(more.unreadable);
                links.extend(more.links);
                snapshot.others.extend(removed);
            }
            Err(error) => {
                snapshot.unread = Some(format!("{error:#}"));
                return snapshot;
            }
        }
    }
    // Partition what the batch read: the envelope files under their leaf
    // folders, and the node files everywhere else.
    let (envelopes, node_files): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| {
        snapshot
            .envelope_folders
            .iter()
            .any(|leaf| file.path.starts_with(leaf))
    });
    snapshot.envelopes = envelopes;
    snapshot.files = node_files;
    snapshot.unreadable = unreadable;
    snapshot.links = links;
    snapshot
}

/// Project the current knowledge from an input snapshot (O-3): the pure
/// half of [`load_with`]. What HEAD holds is what is read; a file not as
/// HEAD holds it is [`Unreviewed`]; a history that cannot be read is said,
/// and none of its files is read. The D-03 fields are computed alongside:
/// `state` from what is delivered, `coverage` from the gaps, each gap with
/// safe identifiers only (X-6).
pub fn project_current(snapshot: &InputSnapshot) -> Projected {
    let mut loaded = Loaded {
        own: snapshot.own.clone(),
        elsewhere_broken: snapshot.elsewhere_listing_broken.clone(),
        ..Loaded::default()
    };
    let relative = |path: &Path| {
        path.strip_prefix(&snapshot.home)
            .map(|rel| rel.to_string_lossy().into_owned())
            .unwrap_or_else(|_| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
    };
    let mut gaps: Vec<Gap> = Vec::new();
    if let Some(why) = &snapshot.unread {
        loaded.unread = Some(why.clone());
        gaps.push(Gap {
            kind: GapKind::Unreadable,
            path: ".".to_owned(),
            subject: None,
            reason: "the home's history cannot be read",
            affects_current: true,
        });
        return Projected {
            state: State::Unknown,
            coverage: Coverage::Failed,
            gaps,
            subjects: Vec::new(),
            input_snapshot: InputIdentity {
                history: snapshot.born,
                folders: Vec::new(),
                others: Vec::new(),
                envelope_folders: Vec::new(),
                unreadable: Vec::new(),
                links: Vec::new(),
                // The listing's failures ride in the delivered value even
                // on this path; the envelope problems are never read here,
                // so they are not inputs of this projection.
                elsewhere_broken: snapshot
                    .elsewhere_listing_broken
                    .iter()
                    .map(|broken| {
                        format!(
                            "{:?}:{}:{}",
                            broken.kind,
                            relative(&broken.path),
                            broken.reason
                        )
                    })
                    .collect(),
                envelope_problems: Vec::new(),
                unread: true,
                files: Vec::new(),
            },
            value: loaded,
            producer_version: PROJECTOR_VERSION,
        };
    }
    // What lies under an envelope leaf folder is the envelopes' read, not
    // the node files': it is said as an envelope gap below, never as a
    // broken node file — the compatibility projector's `Loaded` is
    // unchanged by the envelopes (X-2).
    let in_envelopes = |path: &Path| {
        snapshot
            .envelope_folders
            .iter()
            .any(|leaf| path.starts_with(leaf))
    };
    let unread_folders = snapshot.unreadable.iter().map(|(dir, why)| Broken {
        reason: format!(
            "cannot be read ({why}): what the home's history holds of it is read, and \
             whether a file there is an edit no decision made cannot be told"
        ),
        path: dir.clone(),
        kind: Unread::Folder,
    });
    let link_entries = snapshot.links.iter().map(|link| Broken {
        path: link.clone(),
        reason: LINK_REASON.to_owned(),
        kind: Unread::Link,
    });
    for broken in unread_folders.chain(link_entries) {
        if in_envelopes(&broken.path) {
            gaps.push(Gap {
                kind: match broken.kind {
                    Unread::Link => GapKind::Unavailable,
                    _ => GapKind::Unreadable,
                },
                path: relative(&broken.path),
                subject: None,
                reason: match broken.kind {
                    Unread::Link => "a link among the decision envelopes, not read",
                    _ => "a decision-envelope folder cannot be listed",
                },
                affects_current: false,
            });
        } else if snapshot
            .others
            .iter()
            .any(|dir| broken.path.starts_with(dir))
        {
            loaded.elsewhere_broken.push(broken);
        } else if !loaded.broken.iter().any(|b| b.path == broken.path) {
            loaded.broken.push(broken);
        }
    }
    let unreviewed = |scope: Scope, file: &history::File| {
        file.change().map(|change| Unreviewed {
            scope,
            now: file
                .now
                .clone()
                .map(|now| now.and_then(|bytes| node_from_bytes(&file.path, &bytes))),
            path: file.path.clone(),
            change,
            head: file.head.clone(),
        })
    };
    for folder in &snapshot.others {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        let mut there = Elsewhere {
            clone: decode_repo(&name),
            folder: folder.clone(),
            nodes: Vec::new(),
            proposed: Vec::new(),
            unreviewed: Vec::new(),
        };
        for file in snapshot
            .files
            .iter()
            .filter(|file| file.path.parent() == Some(folder))
        {
            match file
                .head
                .as_deref()
                .map(|head| node_from_bytes(&file.path, head))
            {
                Some(Ok(node)) => {
                    if node.status == Status::Proposed {
                        there.proposed.push((node.clone(), file.path.clone()));
                    }
                    there.nodes.push(Located {
                        scope: Scope::Repo,
                        node,
                    });
                }
                // It may be a proposal: whether it waits cannot be told.
                Some(Err(reason)) => loaded.elsewhere_broken.push(Broken {
                    path: file.path.clone(),
                    reason: format!(
                        "what the home's history holds of it cannot be read as a node \
                         ({reason}), so whether it waits for a decision cannot be told"
                    ),
                    kind: Unread::File,
                }),
                None => {}
            }
            there.unreviewed.extend(unreviewed(Scope::Repo, file));
        }
        loaded.elsewhere.push(there);
    }
    for (scope, dir) in &snapshot.folders {
        for file in snapshot
            .files
            .iter()
            .filter(|file| file.path.parent() == Some(dir))
        {
            let path = file.path.clone();
            // What HEAD holds is what is read: the file, when it is as HEAD
            // holds it, or HEAD's own text.
            match file
                .head
                .as_deref()
                .map(|head| node_from_bytes(&path, head))
            {
                Some(Ok(node)) => {
                    loaded.nodes.push(Located {
                        scope: *scope,
                        node,
                    });
                    loaded.files.push(path.clone());
                }
                Some(Err(reason)) => loaded.broken.push(Broken {
                    path: path.clone(),
                    reason,
                    kind: Unread::File,
                }),
                None => {}
            }
            loaded.unreviewed.extend(unreviewed(*scope, file));
        }
    }
    // The D-03 fields: the gaps of the read, with safe identifiers only.
    for broken in &loaded.broken {
        gaps.push(Gap {
            kind: match broken.kind {
                Unread::Link => GapKind::Unavailable,
                _ => GapKind::Unreadable,
            },
            path: relative(&broken.path),
            subject: None,
            reason: match broken.kind {
                Unread::File => "cannot be read as a node",
                Unread::Folder => "cannot be listed",
                Unread::Link => "a link, which is not read",
            },
            affects_current: true,
        });
    }
    for broken in &loaded.elsewhere_broken {
        gaps.push(Gap {
            kind: match broken.kind {
                Unread::Link => GapKind::Unavailable,
                _ => GapKind::Unreadable,
            },
            path: relative(&broken.path),
            subject: None,
            reason: match broken.kind {
                Unread::File => "cannot be read as a node",
                Unread::Folder => "cannot be listed",
                Unread::Link => "a link, which is not read",
            },
            affects_current: false,
        });
    }
    for edit in &loaded.unreviewed {
        gaps.push(Gap {
            kind: GapKind::Conflicting,
            path: relative(&edit.path),
            subject: None,
            reason: match edit.change {
                Change::New => "a file no decision committed",
                Change::Changed => "an edit no decision made",
                Change::Deleted => "a file deleted by hand",
            },
            affects_current: true,
        });
    }
    for there in &loaded.elsewhere {
        for edit in &there.unreviewed {
            gaps.push(Gap {
                kind: GapKind::Conflicting,
                path: relative(&edit.path),
                subject: None,
                reason: match edit.change {
                    Change::New => "a file no decision committed",
                    Change::Changed => "an edit no decision made",
                    Change::Deleted => "a file deleted by hand",
                },
                affects_current: false,
            });
        }
    }
    // ---- the decision envelopes (O-7/O-8) ----
    // What HEAD holds of the envelopes is verified, grouped by folder and
    // subject, and projected per subject. A corrupt envelope, one with no
    // readable subject, or one with a malformed previous link is
    // quarantined — never promoted, never dropped, never silently filtered
    // (ARC-009/D-13). A node file with no verified envelope in its own
    // folder imports as legacy: delivered as HEAD holds it, with an
    // explicit gap (O-8). Sibling heads are a conflict: the subject is
    // unknown, both preserved, never guessed between (ARC-005, O-7).
    // Grouping is per folder, so two clones' identically named lessons
    // never conflate and one clone's envelope cannot conceal another's
    // missing provenance. None of this changes the delivered `Loaded` —
    // the compatibility projector delivers exactly what it did before
    // (X-2); the findings ride on the gaps, the subjects and the coverage
    // (X-3).
    for problem in &snapshot.envelope_problems {
        gaps.push(Gap {
            kind: problem.kind,
            path: relative(&problem.path),
            subject: None,
            reason: problem.reason,
            affects_current: false,
        });
    }
    let mut subjects: Vec<SubjectProjection> = Vec::new();
    let mut seen: Vec<(String, crate::envelope::Seen)> = Vec::new();
    for file in &snapshot.envelopes {
        let Some(head) = &file.head else {
            // Not in HEAD: not delivered, so not projected either.
            continue;
        };
        let folder = file.path.parent().map(relative).unwrap_or_default();
        match crate::envelope::verify(head, crate::envelope::DECISION_SCHEMA) {
            Ok(value) => match crate::envelope::seen(&value) {
                Ok(envelope) => seen.push((folder, envelope)),
                Err(_) => gaps.push(Gap {
                    kind: GapKind::Invalid,
                    path: relative(&file.path),
                    subject: None,
                    reason: "an envelope with no readable subject or previous, quarantined",
                    affects_current: false,
                }),
            },
            Err(_) => gaps.push(Gap {
                kind: GapKind::Invalid,
                path: relative(&file.path),
                subject: None,
                reason: "a corrupt decision envelope, quarantined",
                affects_current: false,
            }),
        }
    }
    let mut keys: Vec<(String, String)> = seen
        .iter()
        .map(|(folder, envelope)| (folder.clone(), envelope.subject.clone()))
        .collect();
    keys.sort();
    keys.dedup();
    for (folder, subject) in keys {
        let group: Vec<crate::envelope::Seen> = seen
            .iter()
            .filter(|(f, envelope)| *f == folder && envelope.subject == subject)
            .map(|(_, envelope)| envelope.clone())
            .collect();
        let heads = crate::envelope::heads_for(&group, &subject);
        let state = if heads.len() == 1 {
            State::Readable
        } else {
            State::Unknown
        };
        if heads.len() > 1 {
            gaps.push(Gap {
                kind: GapKind::Conflicting,
                path: folder.clone(),
                subject: Some(subject.clone()),
                reason: "hand-made sibling heads; the subject is unknown, both preserved",
                affects_current: false,
            });
        } else if heads.is_empty() {
            gaps.push(Gap {
                kind: GapKind::Conflicting,
                path: folder.clone(),
                subject: Some(subject.clone()),
                reason: "a cycle of hand-made envelopes; the subject is unknown",
                affects_current: false,
            });
        }
        subjects.push(SubjectProjection {
            subject,
            folder,
            heads,
            state,
        });
    }
    // Legacy import (O-8): a delivered node file with no verified envelope
    // of its subject in its own folder is delivered as HEAD holds it, said
    // as legacy. The folder carries the clone context: a repo node's
    // envelope lives in the decisions folder of its own clone key.
    for (located, file) in loaded.nodes.iter().zip(&loaded.files) {
        let subject = format!(
            "knowledge-node:{}:{}",
            located.scope.name(),
            located.node.id
        );
        let folder = match located.scope {
            Scope::Repo => file
                .parent()
                .and_then(|parent| parent.file_name())
                .map(|name| format!("decisions/repo/{}", name.to_string_lossy()))
                .unwrap_or_default(),
            scope => format!("decisions/{}", scope.name()),
        };
        if !seen
            .iter()
            .any(|(f, envelope)| *f == folder && envelope.subject == subject)
        {
            gaps.push(Gap {
                kind: GapKind::Incomplete,
                path: relative(file),
                subject: Some(subject),
                reason: "legacy: no decision envelope",
                affects_current: false,
            });
        }
    }
    let state = if !loaded.nodes.is_empty() {
        State::Readable
    } else if !loaded.unreviewed.is_empty() {
        State::Pending
    } else if !snapshot.born {
        State::Absent
    } else {
        State::Empty
    };
    let coverage = if gaps.is_empty() {
        Coverage::Complete
    } else {
        Coverage::Partial
    };
    let input_snapshot = InputIdentity {
        history: snapshot.born,
        folders: snapshot
            .folders
            .iter()
            .map(|(scope, dir)| format!("{}:{}", scope.name(), relative(dir)))
            .collect(),
        others: snapshot.others.iter().map(|dir| relative(dir)).collect(),
        envelope_folders: snapshot
            .envelope_folders
            .iter()
            .map(|dir| relative(dir))
            .collect(),
        unreadable: snapshot
            .unreadable
            .iter()
            .map(|(dir, _)| relative(dir))
            .collect(),
        links: snapshot.links.iter().map(|link| relative(link)).collect(),
        elsewhere_broken: snapshot
            .elsewhere_listing_broken
            .iter()
            .map(|broken| {
                format!(
                    "{:?}:{}:{}",
                    broken.kind,
                    relative(&broken.path),
                    broken.reason
                )
            })
            .collect(),
        envelope_problems: snapshot
            .envelope_problems
            .iter()
            .map(|problem| {
                format!(
                    "{:?}:{}:{}",
                    problem.kind,
                    relative(&problem.path),
                    problem.reason
                )
            })
            .collect(),
        unread: snapshot.unread.is_some(),
        files: snapshot
            .files
            .iter()
            .chain(&snapshot.envelopes)
            .map(|file| InputFile {
                path: relative(&file.path),
                head: file
                    .head
                    .as_ref()
                    .map(|bytes| crate::envelope::content_digest(bytes)),
                now: file
                    .now
                    .as_ref()
                    .and_then(|now| now.as_ref().ok())
                    .map(|bytes| crate::envelope::content_digest(bytes)),
            })
            .collect(),
    };
    Projected {
        value: loaded,
        state,
        coverage,
        gaps,
        subjects,
        input_snapshot,
        producer_version: PROJECTOR_VERSION,
    }
}

fn load_with(dirs: &Dirs, everywhere: bool) -> Result<Loaded> {
    // The compatibility projector (O-3): capture the inputs, project them
    // purely, and deliver today's `Loaded` exactly as before — the D-03
    // state, coverage and gaps ride on the new [`Projected`] shape alone
    // (X-2, X-3), so no existing surface changes.
    Ok(project_current(&capture(dirs, everywhere)).value)
}

// ---- the delivery evaluator (O-4) ------------------------------------------

/// The inputs a delivery evaluation reads (O-4): the target as resolved
/// against its repository, and the briefing projected for that repository
/// with its coverage. Captured by the no-follow adapter;
/// [`evaluate_delivery`] is pure over it.
pub struct DeliverySnapshot {
    /// The target's path relative to its repository root — the safe
    /// identifier the gaps name (X-6), never an absolute path.
    pub target: PathBuf,
    /// The knowledge text projected for the target's repository.
    pub knowledge: String,
    /// The briefing's coverage: `unread` (the home's history cannot be
    /// read), `partial` (some knowledge could not be delivered as its file
    /// is), `cut` (the briefing budget cut it).
    pub unread: bool,
    pub partial: bool,
    pub cut: bool,
}

/// The exact inputs a delivery evaluation read, by content identity (D-03's
/// `input_snapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryInput {
    /// The target's path relative to its repository root.
    pub target: String,
    /// The SHA-256 of the projected knowledge text.
    pub knowledge: String,
    pub unread: bool,
    pub partial: bool,
    pub cut: bool,
}

/// The D-03 result of evaluating a delivery (O-4, X-3): the text to publish
/// (`value`), the state of the fact, the coverage of the read, the
/// structured gaps, the exact inputs used, and the evaluator's version.
/// Today's surface consumes only `value` — publish or skip — so the rest
/// rides on this new shape alone (X-2, X-3).
#[allow(dead_code)] // the D-03 fields ride on the new shape alone (X-3)
pub struct DeliveryEvaluation {
    /// The text to publish into the target's marked block; `None` when the
    /// delivery is skipped and the file left unchanged.
    pub value: Option<String>,
    pub state: State,
    pub coverage: Coverage,
    pub gaps: Vec<Gap>,
    pub input_snapshot: DeliveryInput,
    pub producer_version: &'static str,
}

/// The delivery evaluator's version, recorded beside every evaluation (D-03).
pub const DELIVERY_EVALUATOR_VERSION: &str =
    concat!("ohjaa-delivery-evaluator/", env!("CARGO_PKG_VERSION"));

/// Evaluate a delivery purely (O-4): publish the projected knowledge into
/// the target's marked block when the briefing's coverage is complete, and
/// skip — the file left unchanged — when it is not. A partial, cut or
/// unreadable target briefing is not safe to publish: the old file,
/// including every handwritten byte, stays untouched. The publish itself
/// stays in the no-follow adapter; a target that cannot be resolved at all
/// is the adapter's error, which OHJ-001 skips and says.
pub fn evaluate_delivery(snapshot: &DeliverySnapshot) -> DeliveryEvaluation {
    let target = snapshot.target.to_string_lossy().into_owned();
    let mut gaps: Vec<Gap> = Vec::new();
    if snapshot.unread {
        gaps.push(Gap {
            kind: GapKind::Unreadable,
            path: target.clone(),
            subject: None,
            reason: "the target repository's knowledge cannot be read",
            affects_current: true,
        });
    }
    if snapshot.partial {
        gaps.push(Gap {
            kind: GapKind::Incomplete,
            path: target.clone(),
            subject: None,
            reason:
                "some of the target repository's knowledge could not be delivered as its file is",
            affects_current: true,
        });
    }
    if snapshot.cut {
        gaps.push(Gap {
            kind: GapKind::Incomplete,
            path: target.clone(),
            subject: None,
            reason: "the briefing budget cut the target repository's knowledge",
            affects_current: true,
        });
    }
    let coverage = if snapshot.unread {
        Coverage::Failed
    } else if gaps.is_empty() {
        Coverage::Complete
    } else {
        Coverage::Partial
    };
    let state = if snapshot.unread {
        State::Unknown
    } else if snapshot.knowledge.is_empty() {
        State::Empty
    } else {
        State::Readable
    };
    let value = (coverage == Coverage::Complete).then(|| {
        if snapshot.knowledge.is_empty() {
            "No knowledge recorded yet.".to_owned()
        } else {
            snapshot.knowledge.clone()
        }
    });
    DeliveryEvaluation {
        value,
        state,
        coverage,
        gaps,
        input_snapshot: DeliveryInput {
            target,
            knowledge: crate::envelope::content_digest(snapshot.knowledge.as_bytes()),
            unread: snapshot.unread,
            partial: snapshot.partial,
            cut: snapshot.cut,
        },
        producer_version: DELIVERY_EVALUATOR_VERSION,
    }
}

// ---- time -------------------------------------------------------------------

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub fn day_number(date: Date) -> i64 {
    let (y, m, d) = (
        i64::from(date.year()),
        i64::from(date.month()),
        i64::from(date.day()),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn date_from_day_number(days: i64) -> Date {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Date::new(year as u16, month as u8, day as u8).expect("civil arithmetic yields real dates")
}

/// Today, in UTC. `OHJAA_TODAY=YYYY-MM-DD` pins it for reproducible runs.
pub fn today() -> Date {
    if let Some(pinned) = std::env::var("OHJAA_TODAY")
        .ok()
        .and_then(|s| parse_date(&s))
    {
        return pinned;
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    date_from_day_number(seconds.div_euclid(86_400))
}

pub fn parse_date(text: &str) -> Option<Date> {
    let mut parts = text.trim().splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.get(..2)?.parse().ok()?;
    Date::new(year, month, day)
}

// ---- flags ------------------------------------------------------------------

/// Why a node may no longer hold, or the nodes no longer hold together. A
/// flag never hides a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flag {
    /// A `holds_while` predicate is false right now.
    Failing { id: String, predicate: String },
    /// A fact not re-confirmed for longer than [`FACT_TTL_DAYS`].
    Stale { id: String, days: i64 },
    /// The body names, in backticks, an `ohjaa` command this ohjaa lacks.
    NoCommand { id: String, command: String },
    /// A current node refines one that is no longer current.
    RefinesGone {
        id: String,
        base: String,
        status: Status,
    },
    /// A superseded node whose every successor is retired: nothing replaces
    /// it now ([`ends_in_nothing`]).
    ReplacedByNothing { id: String, by: Vec<String> },
    /// A proposed node kept in a scope's folder, not among the proposals,
    /// that supersedes nodes still current.
    SupersedesWhileWaiting {
        id: String,
        scope: Scope,
        live: Vec<String>,
    },
}

/// `ids` in backticks, joined for a sentence.
fn named(ids: &[String]) -> String {
    ids.iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Flag {
    pub fn id(&self) -> &str {
        match self {
            Flag::Failing { id, .. }
            | Flag::Stale { id, .. }
            | Flag::NoCommand { id, .. }
            | Flag::RefinesGone { id, .. }
            | Flag::ReplacedByNothing { id, .. }
            | Flag::SupersedesWhileWaiting { id, .. } => id,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Flag::Failing { predicate, .. } => format!("may no longer hold: {predicate} is false"),
            Flag::Stale { days, .. } => format!("fact last confirmed {days} days ago"),
            Flag::NoCommand { command, .. } => {
                format!("names `ohjaa {command}`, which this ohjaa does not have")
            }
            Flag::RefinesGone { base, status, .. } => format!(
                "refines `{base}`, which is {}: it may no longer hold; retire it, or propose it \
                 again on what holds now",
                status.name()
            ),
            Flag::ReplacedByNothing { id, by } => format!(
                "superseded only by {}, which {} retired: nothing replaces it now; retire it too \
                 (`ohjaa retire {id} --why <why>`), or propose it again if it holds",
                named(by),
                if by.len() == 1 { "is" } else { "are" }
            ),
            Flag::SupersedesWhileWaiting { scope, live, .. } => format!(
                "proposed, and kept in {}/ instead of among the proposals; it supersedes {}, \
                 still current: decide it with `ohjaa review`",
                scope.name(),
                named(live)
            ),
        }
    }
}

/// The successors of the superseded node `id` when every one is retired, so
/// that nothing replaces it now; `None` otherwise.
pub fn ends_in_nothing(loaded: &Loaded, id: &str) -> Option<Vec<String>> {
    let by: Vec<&Located> = loaded
        .nodes
        .iter()
        .filter(|located| located.node.supersedes.iter().any(|old| old == id))
        .collect();
    (!by.is_empty()
        && by
            .iter()
            .all(|located| located.node.status == Status::Retired))
    .then(|| by.iter().map(|located| located.node.id.clone()).collect())
}

fn holds(predicate: &Predicate, repo_root: Option<&Path>) -> bool {
    match predicate {
        Predicate::Command(name) => crate::home::on_path(name).is_some(),
        Predicate::Path(path) => {
            let resolved = if path.starts_with('/') || path.starts_with("~/") {
                expand_home(path)
            } else {
                match repo_root {
                    Some(root) => root.join(path),
                    None => return false,
                }
            };
            resolved.exists()
        }
    }
}

/// The `ohjaa <command>` each code span of `body` names that is not in `own`,
/// once each. A rule that names a command which is gone asks every agent
/// for something it cannot do.
fn missing_commands(body: &str, own: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Every second piece between backticks is a code span.
    for span in body.split('`').skip(1).step_by(2) {
        let mut words = span.split_whitespace();
        if words.next() != Some("ohjaa") {
            continue;
        }
        let Some(command) = words.next() else {
            continue;
        };
        let named = command.starts_with(|c: char| c.is_ascii_lowercase())
            && command.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        if named && !own.iter().any(|known| known == command) && !out.iter().any(|o| o == command) {
            out.push(command.to_owned());
        }
    }
    out
}

/// `own` is the commands this ohjaa has.
pub fn flags(loaded: &Loaded, repo_root: Option<&Path>, today: Date, own: &[String]) -> Vec<Flag> {
    let mut out = Vec::new();
    for located in &loaded.nodes {
        let node = &located.node;
        match node.status {
            Status::Current => {}
            Status::Superseded => {
                if let Some(by) = ends_in_nothing(loaded, &node.id) {
                    out.push(Flag::ReplacedByNothing {
                        id: node.id.clone(),
                        by,
                    });
                }
                continue;
            }
            Status::Proposed => {
                let live: Vec<String> = node
                    .supersedes
                    .iter()
                    .filter(|old| {
                        loaded
                            .get(old)
                            .is_some_and(|old| old.node.status == Status::Current)
                    })
                    .cloned()
                    .collect();
                if !live.is_empty() {
                    out.push(Flag::SupersedesWhileWaiting {
                        id: node.id.clone(),
                        scope: located.scope,
                        live,
                    });
                }
                continue;
            }
            Status::Retired => continue,
        }
        if let Some(base) = node
            .refines
            .as_ref()
            .and_then(|base| loaded.get(base))
            .filter(|base| base.node.status != Status::Current)
        {
            out.push(Flag::RefinesGone {
                id: node.id.clone(),
                base: base.node.id.clone(),
                status: base.node.status,
            });
        }
        for predicate in &node.holds_while {
            if !holds(predicate, repo_root) {
                out.push(Flag::Failing {
                    id: node.id.clone(),
                    predicate: predicate.to_string(),
                });
            }
        }
        let days = day_number(today) - day_number(node.as_of);
        if node.kind == Kind::Fact && days > FACT_TTL_DAYS {
            out.push(Flag::Stale {
                id: node.id.clone(),
                days,
            });
        }
        for command in missing_commands(&node.body, own) {
            out.push(Flag::NoCommand {
                id: node.id.clone(),
                command,
            });
        }
    }
    out
}

// ---- the briefing -----------------------------------------------------------

fn scope_heading(scope: Scope) -> &'static str {
    match scope {
        Scope::Repo => "This repository",
        Scope::Mine => "Mine: how the person you work for likes to work",
        Scope::Machine => "This machine",
        other => other.name(),
    }
}

/// The Knowledge section an Agent reads before acting, in contract order.
/// Empty when there is no current Knowledge.
pub fn render(loaded: &Loaded, flags: &[Flag]) -> String {
    render_scopes(loaded, flags, &SCOPES)
}

/// What opens the knowledge section of a briefing.
pub const PREAMBLE: &str =
    "Knowledge (ohjaa, knowledge-node.v1): what the people you work for know and\n\
     have decided, as of the date on each entry. Follow it. If an entry looks\n\
     wrong or stale, say so instead of quietly working around it. Propose new\n\
     knowledge with `ohjaa propose`; a person accepts it, never you.\n";

/// The briefing limited to some scopes, in full: a file other people read
/// gets only shared Knowledge, never one person's `mine` or `machine`.
pub fn render_scopes(loaded: &Loaded, flags: &[Flag], scopes: &[Scope]) -> String {
    render_nodes(&in_scopes(loaded, scopes), flags, &[], 0)
}

/// The current nodes of `scopes`, in briefing order.
pub fn in_scopes<'a>(loaded: &'a Loaded, scopes: &[Scope]) -> Vec<&'a Located> {
    fk::briefing(&loaded.nodes)
        .into_iter()
        .filter(|located| scopes.contains(&located.scope))
        .collect()
}

/// What a rendering within a budget holds.
#[derive(Debug)]
pub struct Within<'a> {
    pub text: String,
    /// The nodes it shows, in briefing order.
    pub kept: Vec<&'a Located>,
    /// The nodes it names only by count.
    pub more: usize,
    /// How long the rendering of every node would be.
    pub full: usize,
    /// The budget it was rendered within.
    pub budget: usize,
}

impl Within<'_> {
    /// What is said on stderr when the briefing budget cut it, or its
    /// decisions alone are over it, naming `said` as that budget: the one a
    /// reader is told of (the section's, of which this rendering may be a
    /// part).
    pub fn over(&self, said: usize) -> Option<String> {
        let full = self.full;
        let (more, len) = (self.more, self.text.len());
        let advice = "merge or retire some (`ohjaa check`)";
        let rest = self
            .kept
            .iter()
            .filter(|located| located.node.kind != Kind::Decision)
            .count();
        let holds = if rest == 0 {
            "its decisions alone".to_owned()
        } else {
            format!("every decision and {rest} more")
        };
        match (len > self.budget, more) {
            (true, 0) => Some(format!(
                "the knowledge is {full} bytes, all of it decisions, over the briefing \
                 budget of {said} bytes: the briefing holds every one; {advice}"
            )),
            (true, more) => Some(format!(
                "the knowledge is {full} bytes, and its decisions alone are over the \
                 briefing budget of {said} bytes: the briefing holds every decision, in \
                 {len} bytes, and names the other {more} by count; {advice}"
            )),
            (false, 0) => None,
            (false, more) => Some(format!(
                "the knowledge is {full} bytes, over the briefing budget of {said} bytes: \
                 the briefing holds {holds}, and names the other {more} by count; {advice}"
            )),
        }
    }
}

/// What the briefing says beside a node, after its id and date: (id, note).
pub type Notes = [(String, String)];

/// The briefing of `nodes` (in briefing order) within `budget` bytes,
/// each with its `notes`.
pub fn render_within<'a>(
    nodes: Vec<&'a Located>,
    flags: &[Flag],
    notes: &Notes,
    budget: usize,
) -> Within<'a> {
    within(nodes, budget, |kept, more| {
        render_nodes(kept, flags, notes, more)
    })
}

/// Past the decisions, which node is kept first when not all fit: taste
/// (how the person works, in every session), then lesson (what a correction
/// taught), then fact (the state of the world: the nearest to what can be
/// found out again, and the first to go stale); within a kind, the one last
/// confirmed (`as_of`) first. Ties keep briefing order.
fn keep_rank(located: &Located) -> (u8, std::cmp::Reverse<Date>) {
    let kind = match located.node.kind {
        Kind::Decision => 0,
        Kind::Taste => 1,
        Kind::Lesson => 2,
        Kind::Fact => 3,
    };
    (kind, std::cmp::Reverse(located.node.as_of))
}

/// `nodes` (in briefing order), rendered by `render` (what it shows, and
/// how many it names only by count) within `budget`: all of them when they
/// fit; else every decision, then the rest by [`keep_rank`] for as long as
/// the rendering, with the count of what is left, still fits. The filling
/// stops at the first that does not fit: a later, shorter one never jumps it.
fn within<'a>(
    nodes: Vec<&'a Located>,
    budget: usize,
    render: impl Fn(&[&'a Located], usize) -> String,
) -> Within<'a> {
    let text = render(&nodes, 0);
    let full = text.len();
    if full <= budget {
        return Within {
            text,
            kept: nodes,
            more: 0,
            full,
            budget,
        };
    }
    let mut keep: Vec<bool> = nodes
        .iter()
        .map(|located| located.node.kind == Kind::Decision)
        .collect();
    let mut rest: Vec<usize> = (0..nodes.len()).filter(|&at| !keep[at]).collect();
    rest.sort_by_key(|&at| keep_rank(nodes[at]));
    let chosen = |keep: &[bool]| -> Vec<&'a Located> {
        nodes
            .iter()
            .zip(keep)
            .filter(|(_, kept)| **kept)
            .map(|(located, _)| *located)
            .collect()
    };
    let mut more = rest.len();
    let mut text = render(&chosen(&keep), more);
    for at in rest {
        keep[at] = true;
        let candidate = render(&chosen(&keep), more - 1);
        if candidate.len() > budget {
            keep[at] = false;
            break;
        }
        more -= 1;
        text = candidate;
    }
    Within {
        text,
        kept: chosen(&keep),
        more,
        full,
        budget,
    }
}

/// These nodes as the briefing shows them, then the count of those it does
/// not. Empty when there are none of either.
fn render_nodes(nodes: &[&Located], flags: &[Flag], notes: &Notes, more: usize) -> String {
    if nodes.is_empty() && more == 0 {
        return String::new();
    }
    let mut out = String::from(PREAMBLE);
    let mut scope = None;
    for located in nodes {
        if scope != Some(located.scope) {
            scope = Some(located.scope);
            let _ = write!(out, "\n{}:\n", scope_heading(located.scope));
        }
        let node = &located.node;
        let mut lines = node.body.lines();
        let _ = writeln!(
            out,
            "- [{}] {}",
            node.kind.name(),
            lines.next().unwrap_or("")
        );
        for line in lines {
            if line.trim().is_empty() {
                out.push('\n');
            } else {
                let _ = writeln!(out, "  {line}");
            }
        }
        let note: String = notes
            .iter()
            .filter(|(id, _)| *id == node.id)
            .map(|(_, note)| format!(" · {note}"))
            .collect();
        let _ = writeln!(out, "  ({} · as of {}{note})", node.id, node.as_of);
        for flag in flags.iter().filter(|flag| flag.id() == node.id) {
            let _ = writeln!(out, "  ! {}", flag.describe());
        }
    }
    if more > 0 {
        let _ = write!(out, "\n{more} more: `ohjaa list`\n");
    }
    out
}

pub const BLOCK_BEGIN: &str = "<!-- ohjaa:knowledge begin: generated by `ohjaa brief --write`; edit the nodes, not this block -->";
pub const BLOCK_END: &str = "<!-- ohjaa:knowledge end -->";
/// What every generated block's begin line starts with: `brief --write`'s
/// and [`INSTRUCTIONS_BEGIN`] are one block, so a file holds at most one.
const BLOCK_PREFIX: &str = "<!-- ohjaa:knowledge begin";
/// The begin line of the block in each agent's own global instruction file.
pub const INSTRUCTIONS_BEGIN: &str = "<!-- ohjaa:knowledge begin: mine and machine, written by \
     `ohjaa apply` and after each decision, removed by `ohjaa apply --undo`; edit the nodes \
     (`ohjaa list`), not this block -->";
/// What every begin line apply writes starts with, whatever its words after:
/// a block opened otherwise (`brief --write`'s, a person's) is not apply's.
const INSTRUCTIONS_PREFIX: &str = "<!-- ohjaa:knowledge begin: mine and machine";

/// Whose the generated block in a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// No block.
    None,
    /// One apply wrote ([`INSTRUCTIONS_BEGIN`]).
    Applied,
    /// Another: `brief --write`'s, or one a person wrote. It is theirs.
    Other,
}

/// Whose the generated block in `text` is (a broken one is refused).
pub fn held(text: &str) -> Result<Held> {
    Ok(match find_block(text)? {
        None => Held::None,
        Some(range)
            if text[range.clone()]
                .trim_start()
                .starts_with(INSTRUCTIONS_PREFIX) =>
        {
            Held::Applied
        }
        Some(_) => Held::Other,
    })
}

/// The generated block's lines in `text`: from the start of its begin line
/// to the end of its end line (its newline too, when it has one). A marker
/// without its partner, one inside a line, or a second block is refused:
/// guessing where a block ends could delete what a person wrote. Markers
/// inside a fenced block or an HTML comment are code or not read at all —
/// `lessons::lines_in` reads them that way — so they neither open nor close
/// a block nor count towards one (OHJ-004).
fn find_block(text: &str) -> Result<Option<std::ops::Range<usize>>> {
    let mut begins = 0usize;
    let mut ends = 0usize;
    let mut start: Option<usize> = None;
    let mut finish: Option<usize> = None;
    let (mut fence, mut comment) = (false, false);
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.trim();
        if comment {
            comment = !bare.contains("-->")
                || crate::lessons::opens_comment(&bare[bare.rfind("-->").unwrap_or(0)..]);
            at += line.len();
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            at += line.len();
            continue;
        }
        if !fence {
            // Counted as the old substring count did, so a marker inside a
            // line is still refused; only fenced or commented ones are not.
            begins += line.matches(BLOCK_PREFIX).count();
            ends += line.matches(BLOCK_END).count();
            if start.is_none() && bare.starts_with(BLOCK_PREFIX) {
                start = Some(at);
            }
            if bare == BLOCK_END && finish.is_none() {
                finish = Some(at + line.len());
            }
            comment = crate::lessons::opens_comment(line);
        }
        at += line.len();
    }
    if begins == 0 && ends == 0 {
        return Ok(None);
    }
    if begins == 1 && ends == 1 {
        if let (Some(start), Some(finish)) = (start, finish) {
            if start < finish {
                return Ok(Some(start..finish));
            }
        }
    }
    refuse(
        "the file has an ohjaa knowledge marker without its partner, or more than one block; \
         fix it by hand"
            .to_owned(),
    )
}

/// The generated block's byte range in `text`, for hashing it at apply and
/// verifying it at undo (WP-09): the same range [`without_block`] strips.
pub(crate) fn block_range(text: &str) -> Result<Option<std::ops::Range<usize>>> {
    find_block(text)
}

/// What went in around a block that was not there before, so that taking it
/// out puts back exactly what was there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// A blank line went in before it.
    pub blank: bool,
    /// The text before it ended in a newline (or was empty).
    pub newline: bool,
}

impl Placed {
    /// Nothing added around it: it replaced a block, or filled an empty file.
    pub const IN_PLACE: Placed = Placed {
        blank: false,
        newline: true,
    };
}

/// `existing` with the generated block, opened by `begin` and holding
/// `body`: replaced where it is, else appended after a blank line. Nothing a
/// person wrote, before, after or around it, changes.
pub fn with_block(existing: &str, begin: &str, body: &str) -> Result<(String, Placed)> {
    let block = format!("{begin}\n{}\n{BLOCK_END}\n", body.trim_end());
    Ok(match find_block(existing)? {
        Some(range) => {
            // A block that ends the file without a newline keeps it so.
            let block = if existing[range.clone()].ends_with('\n') {
                block.as_str()
            } else {
                block.trim_end_matches('\n')
            };
            (
                format!(
                    "{}{block}{}",
                    &existing[..range.start],
                    &existing[range.end..]
                ),
                Placed::IN_PLACE,
            )
        }
        None if existing.is_empty() => (block, Placed::IN_PLACE),
        None => {
            let newline = existing.ends_with('\n');
            let mut out = existing.to_owned();
            if !newline {
                out.push('\n');
            }
            let blank = !out.ends_with("\n\n");
            if blank {
                out.push('\n');
            }
            out.push_str(&block);
            (out, Placed { blank, newline })
        }
    })
}

/// `existing` without the generated block; at the end of the file, without
/// what `placed` says went in before it too. `None` when there is none.
pub fn without_block(existing: &str, placed: Placed) -> Result<Option<String>> {
    let Some(range) = find_block(existing)? else {
        return Ok(None);
    };
    let (mut before, after) = (&existing[..range.start], &existing[range.end..]);
    if after.is_empty() {
        if placed.blank && before.ends_with("\n\n") {
            before = &before[..before.len() - 1];
        }
        if !placed.newline && before.ends_with('\n') {
            before = &before[..before.len() - 1];
        }
    }
    Ok(Some(format!("{before}{after}")))
}

/// Replace (or append) the generated block in an instruction file, keeping
/// everything a person wrote around it. A block with a missing or misplaced
/// end marker is refused: guessing where it ends could delete what they wrote.
pub fn write_block(existing: &str, briefing: &str) -> Result<String> {
    with_block(existing, BLOCK_BEGIN, briefing).map(|(text, _)| text)
}

/// What opens the block in an agent's own instruction file.
pub const INSTRUCTIONS_PREAMBLE: &str =
    "Knowledge (ohjaa): what the person you work for has decided and knows. \
     Follow it; if an entry looks wrong or stale, say so instead of quietly working around it. \
     Propose changes with `ohjaa propose`; a person accepts them, never you.";

/// The knowledge an agent's own instruction file holds, and how much of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compact {
    pub text: String,
    /// The nodes it holds, one line each.
    pub shown: usize,
    /// The nodes it names only by count, being over the budget.
    pub more: usize,
    /// The ids of the nodes it holds, in briefing order.
    pub held: Vec<String>,
}

impl Compact {
    pub fn summary(&self) -> String {
        match self.more {
            0 => format!(
                "{} node{}",
                self.shown,
                if self.shown == 1 { "" } else { "s" }
            ),
            more => format!(
                "{} of {} nodes, the other {more} by count: over the {BLOCK_BUDGET}-byte \
                 budget, merge or retire some",
                self.shown,
                self.shown + more
            ),
        }
    }
}

/// The current knowledge of `scopes`, compactly, in briefing order: one
/// line per node, `kind: text`, no origins. Over `budget` bytes, every
/// decision in full and the rest by priority while it fits ([`within`]),
/// then the count of what is left: never a node cut short.
pub fn render_compact(loaded: &Loaded, scopes: &[Scope], budget: usize) -> Compact {
    let current = in_scopes(loaded, scopes);
    if current.is_empty() {
        return Compact {
            text: format!(
                "{INSTRUCTIONS_PREAMBLE}\nNone recorded yet (`ohjaa propose`, then `ohjaa review`).\n"
            ),
            shown: 0,
            more: 0,
            held: Vec::new(),
        };
    }
    let within = within(current, budget, |kept, more| {
        let mut text = format!("{INSTRUCTIONS_PREAMBLE}\n");
        for located in kept {
            let words: Vec<&str> = located.node.body.split_whitespace().collect();
            let _ = writeln!(text, "- {}: {}", located.node.kind.name(), words.join(" "));
        }
        if more > 0 {
            let _ = writeln!(text, "{more} more: `ohjaa list`");
        }
        text
    });
    Compact {
        text: within.text,
        shown: within.kept.len(),
        more: within.more,
        held: within
            .kept
            .iter()
            .map(|located| located.node.id.clone())
            .collect(),
    }
}

// ---- proposing and deciding ------------------------------------------------

/// Law 2: only a person makes Knowledge current, retires it or rejects it.
/// All this checks is that stdin and stdout are terminals. It refuses an
/// agent run without one, but a program can fake a terminal (`script -q
/// /dev/null ohjaa accept <id>` gets past it): it keeps agents out by
/// convention, and proves no person.
pub fn require_person(action: &str) -> Result<()> {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(());
    }
    refuse(format!(
        "`ohjaa {action}` changes what every agent will read, so only a person may run it, \
         from an interactive terminal. Agents propose with `ohjaa propose`."
    ))
}

/// A node waiting for a person's decision.
#[derive(Debug, Clone)]
pub struct Pending {
    pub scope: Scope,
    /// For repo proposals: the clone it belongs to ([`clone_key`]).
    pub repo: Option<PathBuf>,
    pub path: PathBuf,
    pub node: Node,
    /// For a node file not as its history holds it ([`Unreviewed`]): how it
    /// differs, and what the history holds of it, byte for byte.
    pub edit: Option<(Change, Option<Vec<u8>>)>,
}

impl Pending {
    /// For an edit of a node the history holds: what it holds, read as a
    /// node, or why it cannot be.
    pub fn held(&self) -> Option<std::result::Result<Node, String>> {
        match &self.edit {
            Some((Change::Changed, Some(head))) => Some(node_from_bytes(&self.path, head)),
            _ => None,
        }
    }
}

fn proposal_gap(dir: &Path, why: String) -> Broken {
    Broken {
        path: dir.to_path_buf(),
        reason: format!("cannot be listed ({why}): what waits there for a decision cannot be told"),
        kind: Unread::Folder,
    }
}

/// Read one proposal folder without traversing a link in the state tree.
/// Keeping this as a function, rather than a closure over `broken`, lets the
/// repository-folder scan report its own links without overlapping borrows.
fn take_proposal_dir(
    dirs: &Dirs,
    scope: Scope,
    repo: Option<PathBuf>,
    dir: &Path,
    found: &mut Vec<Pending>,
    broken: &mut Vec<Broken>,
) {
    if let Some(link) = link_on_way_including_base(&dirs.state, dir) {
        if !broken.iter().any(|existing| existing.path == link) {
            broken.push(Broken {
                path: link,
                reason: LINK_REASON.to_owned(),
                kind: Unread::Link,
            });
        }
        return;
    }
    let files = match markdown_files(dir) {
        Ok(files) => files,
        Err(why) => return broken.push(proposal_gap(dir, why)),
    };
    for path in files {
        if is_link(&path) {
            broken.push(Broken {
                path,
                reason: LINK_REASON.to_owned(),
                kind: Unread::Link,
            });
            continue;
        }
        match read_node(&path) {
            Ok(node) => found.push(Pending {
                scope,
                repo: repo.clone(),
                path,
                node,
                edit: None,
            }),
            Err(reason) => broken.push(Broken {
                path,
                reason,
                kind: Unread::File,
            }),
        }
    }
}

/// Everything awaiting a decision: the proposals, proposed nodes already in
/// a scope directory, and node files not as their history holds them
/// ([`Unreviewed`]) that can be read; with a [`load_everywhere`], those of
/// every repository's lessons. The repository it runs in comes first, then
/// mine and machine, then each other repository, by its path.
pub fn pending(dirs: &Dirs, loaded: &Loaded) -> Result<(Vec<Pending>, Vec<Broken>)> {
    let mut found = Vec::new();
    let mut broken: Vec<Broken> = Vec::new();
    for scope in [Scope::Mine, Scope::Machine] {
        take_proposal_dir(
            dirs,
            scope,
            None,
            &dirs.proposals.join(scope.name()),
            &mut found,
            &mut broken,
        );
    }
    let repo_proposals = dirs.proposals.join(Scope::Repo.name());
    let repos: std::result::Result<Vec<PathBuf>, String> =
        if let Some(link) = link_on_way_including_base(&dirs.state, &repo_proposals) {
            if !broken.iter().any(|broken| broken.path == link) {
                broken.push(Broken {
                    path: link,
                    reason: LINK_REASON.to_owned(),
                    kind: Unread::Link,
                });
            }
            Ok(Vec::new())
        } else {
            match std::fs::read_dir(&repo_proposals) {
                Ok(entries) => entries
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<PathBuf>>>()
                    .map_err(|error| error.to_string()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(error) => Err(error.to_string()),
            }
        };
    match repos {
        Ok(mut repos) => {
            repos.retain(|path| {
                if is_link(path) {
                    if !broken.iter().any(|broken| broken.path == *path) {
                        broken.push(Broken {
                            path: path.clone(),
                            reason: LINK_REASON.to_owned(),
                            kind: Unread::Link,
                        });
                    }
                    false
                } else {
                    path.is_dir()
                }
            });
            repos.sort();
            for dir in repos {
                let name = dir
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                // Filed by a clone's git directory, as it is; by a checkout,
                // as the clone it is of. Never by a folder above it: one filed
                // by what is no repository now (gone, a plain folder, a `.git`
                // without its HEAD) keeps its own name.
                let filed = decode_repo(&name);
                let clone = if clone_is_here(&filed) {
                    filed
                } else {
                    crate::gitconfig::common_dir_in(&filed).unwrap_or(filed)
                };
                take_proposal_dir(
                    dirs,
                    Scope::Repo,
                    Some(clone),
                    &dir,
                    &mut found,
                    &mut broken,
                );
            }
        }
        Err(why) => broken.push(proposal_gap(&repo_proposals, why)),
    }
    let repo_of = |scope: Scope| (scope == Scope::Repo).then(|| dirs.repo_clone()).flatten();
    let nodes = loaded
        .nodes
        .iter()
        .zip(&loaded.files)
        .map(|(located, file)| (located.scope, &located.node, file.as_path()));
    waiting_in(nodes, &loaded.unreviewed, repo_of, &mut found, &mut broken);
    for there in &loaded.elsewhere {
        let nodes = there
            .proposed
            .iter()
            .map(|(node, file)| (Scope::Repo, node, file.as_path()));
        let repo = |_| Some(there.clone.clone());
        waiting_in(nodes, &there.unreviewed, repo, &mut found, &mut broken);
    }
    broken.extend(loaded.elsewhere_broken.iter().cloned());
    // The repository it runs in, then mine and machine, then the rest.
    let own = dirs.repo_clone();
    let group = |pending: &Pending| match (&pending.repo, pending.scope) {
        (Some(repo), Scope::Repo) if Some(repo) == own.as_ref() => (0, None),
        (repo, Scope::Repo) => (2, repo.clone()),
        _ => (1, None),
    };
    found.sort_by_key(group);
    Ok((found, broken))
}

/// What waits among `nodes` the history holds (each with its scope and
/// file) and the files of `unreviewed`: a proposed node whose file is not
/// edited, and an edit that can be read; `repo` names the repository of a
/// repo one.
fn waiting_in<'a>(
    nodes: impl Iterator<Item = (Scope, &'a Node, &'a Path)>,
    unreviewed: &[Unreviewed],
    repo: impl Fn(Scope) -> Option<PathBuf>,
    found: &mut Vec<Pending>,
    broken: &mut Vec<Broken>,
) {
    // A proposed node whose file was deleted by hand still waits: its
    // history holds it, and a decision commits what becomes of it.
    let edited = |file: &Path| {
        unreviewed
            .iter()
            .any(|edit| edit.path == file && edit.change != Change::Deleted)
    };
    for (scope, node, file) in nodes {
        if node.status == Status::Proposed && !edited(file) {
            found.push(Pending {
                scope,
                repo: repo(scope),
                path: file.to_path_buf(),
                node: node.clone(),
                edit: None,
            });
        }
    }
    for edit in unreviewed {
        match &edit.now {
            Some(Ok(node)) => found.push(Pending {
                scope: edit.scope,
                repo: repo(edit.scope),
                path: edit.path.clone(),
                node: node.clone(),
                edit: Some((edit.change, edit.head.clone())),
            }),
            Some(Err(reason)) => broken.push(Broken {
                path: edit.path.clone(),
                reason: reason.clone(),
                kind: Unread::File,
            }),
            None => {}
        }
    }
}

/// What an agent wants to become Knowledge.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub scope: Scope,
    pub repo: Option<PathBuf>,
    pub id: String,
    pub kind: Kind,
    pub body: String,
    pub origin: Vec<String>,
    pub supersedes: Vec<String>,
    pub refines: Option<String>,
    pub holds_while: Vec<String>,
}

/// Write a proposal where it waits for a person. It must be a valid node and must hold
/// together with the Knowledge it names; nothing is written otherwise.
pub fn propose(dirs: &Dirs, loaded: &Loaded, proposal: Proposal, today: Date) -> Result<PathBuf> {
    // Whether its id is taken, or it holds together, cannot be told.
    if let Some(line) = unread_line(loaded, dirs) {
        bail!("nothing is proposed: {line}");
    }
    let mut holds_while = Vec::new();
    for text in &proposal.holds_while {
        holds_while
            .push(Predicate::parse(text).with_context(|| format!("`{text}` is not a predicate"))?);
    }
    let node = Node {
        id: proposal.id.clone(),
        kind: proposal.kind,
        status: Status::Proposed,
        as_of: today,
        origin: proposal.origin,
        supersedes: proposal.supersedes,
        refines: proposal.refines,
        holds_while,
        body: proposal.body.trim().to_owned(),
    };
    // Validate exactly as a reader would: through the canonical text.
    let text = fk::to_text(&node);
    let node = fk::parse_node(&node.id, &text).map_err(|error| anyhow::anyhow!("{error}"))?;

    // The clone a repo proposal is for: every worktree of it shares it.
    let repo = match proposal.scope {
        Scope::Repo => Some(clone_key(
            &proposal
                .repo
                .or_else(|| dirs.repo_root.clone())
                .context("a repo proposal must be made inside the repository, or name it")?,
        )),
        _ => None,
    };
    let dir = dirs.proposal_dir(proposal.scope, repo.as_deref())?;
    let path = dir.join(format!("{}.md", node.id));
    // Refuse the destination before duplicate or fit checks can hide a link,
    // and before creating anything through a linked state folder.
    refuse_write_links(dirs, [path.as_path()])?;
    // A proposal for another repository must hold together with *that*
    // repository's Knowledge, not with the one this command runs in.
    let elsewhere;
    let loaded = match &repo {
        Some(repo) if Some(repo) != dirs.repo_clone().as_ref() => {
            let mut there = dirs.clone();
            there.repo_root = Some(clone_checkout(repo));
            elsewhere = load(&there)?;
            &elsewhere
        }
        _ => loaded,
    };
    let (waiting, _) = pending(dirs, loaded)?;
    if loaded.get(&node.id).is_some() || waiting.iter().any(|p| p.node.id == node.id) {
        return refuse(format!("`{}` already exists; choose another id", node.id));
    }
    // It may build on a proposal still waiting (of its own repository, for a
    // repo one): it is checked with that one beside the Knowledge, and can
    // be accepted once that one is.
    let beside: Vec<Located> = node
        .refines
        .iter()
        .filter(|base| loaded.get(base).is_none())
        .filter_map(|base| {
            waiting
                .iter()
                .find(|p| p.node.id == **base && (p.scope != Scope::Repo || p.repo == repo))
        })
        .map(|p| Located {
            scope: p.scope,
            node: p.node.clone(),
        })
        .collect();
    check_fits(loaded, proposal.scope, &node, &[], &beside)?;

    // A new proposal is published without replacing any destination. Besides
    // protecting links, the atomic hard-link makes two same-id writers have
    // one winner rather than letting the last rename erase the first. Missing
    // directories are created in the no-follow walk itself.
    if !write_new_atomic(dirs, &path, text.as_bytes())? {
        return refuse(format!("`{}` already exists; choose another id", node.id));
    }
    crate::occurrence::proposed(dirs, &node, proposal.scope, repo.as_deref(), &path);
    Ok(path)
}

/// Refuse a change whose result would break a set rule the set did not
/// break before, at `node` or any other. `beside` joins the set unjudged:
/// proposals `node` builds on.
fn check_fits(
    loaded: &Loaded,
    scope: Scope,
    node: &Node,
    replaced: &[Located],
    beside: &[Located],
) -> Result<()> {
    // All that is committed, but the very nodes this change replaces: the
    // one it decides, of its own scope, and those it supersedes. A node of
    // the same id in another scope stays, and the duplicate is said.
    let same = |a: &Located, b: &Located| a.scope == b.scope && a.node.id == b.node.id;
    let decided = Located {
        scope,
        node: node.clone(),
    };
    let mut set: Vec<Located> = loaded
        .nodes
        .iter()
        .filter(|located| !same(located, &decided) && !replaced.iter().any(|r| same(r, located)))
        .cloned()
        .collect();
    set.extend(replaced.iter().cloned());
    set.extend(beside.iter().cloned());
    set.push(decided);
    // Every problem the change brings, at whatever node it shows: one the
    // set had before is not this change's.
    let before = fk::validate_set(&loaded.nodes);
    let problems: Vec<String> = fk::validate_set(&set)
        .into_iter()
        .filter(|error| !before.contains(error))
        .map(|error| error.to_string())
        .collect();
    if !problems.is_empty() {
        return refuse(format!(
            "refused, it would not hold together:\n  {}",
            problems.join("\n  ")
        ));
    }
    Ok(())
}

fn write_atomic(dirs: &Dirs, path: &Path, text: &str) -> Result<()> {
    write_bytes_atomic(dirs, path, text.as_bytes())
}

/// The temporary name used by the old publisher. It is never opened for
/// writing now, but a link left there is still refused visibly: silently
/// ignoring an attacker's marker would make the safety check hard to audit.
fn legacy_temp(path: &Path) -> PathBuf {
    path.with_extension("md.tmp")
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn link_error(path: &Path, action: &str) -> anyhow::Error {
    NotDone(format!(
        "{action}: {} is a link, and ohjaa writes nothing through it",
        path.display()
    ))
    .into()
}

/// Refuse a destination or its old temporary name when either is a link.
/// This is also used for files outside ohjaa's homes, where there is no
/// `Dirs` root to inspect.
pub fn refuse_file_links(path: &Path) -> Result<()> {
    refuse_file_links_with_action(path, "nothing is written")
}

fn refuse_file_links_with_action(path: &Path, action: &str) -> Result<()> {
    let temporary = legacy_temp(path);
    for candidate in [path, temporary.as_path()] {
        if is_link(candidate) {
            return Err(link_error(candidate, action));
        }
    }
    Ok(())
}

/// `history::link_on_way` deliberately starts below its root. For a write
/// guard the root itself matters too: a linked state or config home must not
/// be followed to reach a destination below it.
fn link_on_way_including_root(root: &Path, path: &Path) -> Option<PathBuf> {
    if is_link(root) {
        return Some(root.to_path_buf());
    }
    history::link_on_way(root, path)
}

/// Also inspect the base directly above an ohjaa home. This catches a linked
/// XDG base without walking into unrelated system ancestors above that base.
fn link_on_way_including_base(root: &Path, path: &Path) -> Option<PathBuf> {
    let base = root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(root);
    link_on_way_including_root(base, path).or_else(|| link_on_way_including_root(root, path))
}

fn refuse_links_with_action<'a>(
    dirs: &Dirs,
    paths: impl IntoIterator<Item = &'a Path>,
    action: &str,
) -> Result<()> {
    for path in paths {
        for root in [&dirs.home, &dirs.state] {
            if let Some(link) = link_on_way_including_base(root, path) {
                return Err(link_error(&link, action));
            }
        }
        refuse_file_links_with_action(path, action)?;
    }
    Ok(())
}

/// Refuse a write or remove at `paths` when a link is detected in the config
/// home or state home: a folder on the way there, or the file itself. Not done
/// (exit 4). These are point-in-time pathname checks, not protection against
/// a parent or destination swapped after the check.
fn refuse_links<'a>(dirs: &Dirs, paths: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    refuse_links_with_action(dirs, paths, "nothing is decided")
}

/// The same guard for a proposal or a briefing write, whose diagnostic is
/// about writing rather than about a person's decision.
fn refuse_write_links<'a>(dirs: &Dirs, paths: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    refuse_links_with_action(dirs, paths, "nothing is written")
}

fn no_follow_open_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

/// The anchor and relative path of a write under ohjaa's own homes: the
/// config home or the state home, whichever holds `path`. A write under
/// neither is refused: every knowledge write lives below one of them.
fn anchor_and_relative<'a>(dirs: &'a Dirs, path: &Path) -> Result<(&'a Path, PathBuf)> {
    for root in [&dirs.home, &dirs.state] {
        if let Ok(relative) = path.strip_prefix(root) {
            return Ok((root, relative.to_path_buf()));
        }
    }
    bail!(
        "{} is outside every home ohjaa writes in; nothing is written",
        path.display()
    )
}

/// Open the parent directory of `path` below its home anchor, walking every
/// component without following a link (creating missing ones when `create`),
/// and split off the file name.
fn open_parent(
    dirs: &Dirs,
    path: &Path,
    create: bool,
) -> Result<(crate::nofollow::DirFd, std::ffi::OsString)> {
    let (root, relative) = anchor_and_relative(dirs, path)?;
    // Creating the anchor itself is pathname-based (its parent is the
    // person's own config or state directory, the same-UID boundary); the
    // no-follow open right after still refuses an anchor that is a link.
    if create {
        std::fs::create_dir_all(root)
            .with_context(|| format!("cannot create {}", root.display()))?;
    }
    let anchor = crate::nofollow::Anchor::unpinned(root.to_path_buf()).open()?;
    anchor.walk_to_parent(&relative, create)
}

/// Publish `bytes` at `name` in the held parent directory, replacing an
/// existing regular file. `Ok(false)` from the publisher — another writer
/// appeared, or the destination changed underfoot — is a refusal: the
/// caller's file is left untouched.
pub fn write_bytes_atomic_in(
    parent: &crate::nofollow::DirFd,
    name: &std::ffi::OsStr,
    display: &Path,
    bytes: &[u8],
) -> Result<()> {
    if crate::nofollow::publish_in(
        parent,
        name,
        display,
        bytes,
        true,
        crate::nofollow::PublishMode::FromDestination,
    )? {
        Ok(())
    } else {
        Err(NotDone(format!(
            "nothing is written: {} changed while it was being written",
            display.display()
        ))
        .into())
    }
}

/// Replace a file atomically below its home anchor, or refuse if another
/// writer appeared at a previously absent destination. Below the anchor no
/// link is followed at any component, at open time; once the parent is held
/// by descriptor, no pathname swap of any ancestor can redirect the publish.
/// Detected link refusals are `NotDone` (exit 4). A cleanup error after a
/// successful hard link can be returned after publication; an error alone
/// does not prove that the destination was not written.
pub fn write_bytes_atomic(dirs: &Dirs, path: &Path, bytes: &[u8]) -> Result<()> {
    let (parent, name) = open_parent(dirs, path, true)?;
    write_bytes_atomic_in(&parent, &name, path, bytes)
}

/// Publish a new file without replacing any existing destination. `Ok(false)`
/// means the destination already exists (or won a concurrent race).
fn write_new_atomic(dirs: &Dirs, path: &Path, bytes: &[u8]) -> Result<bool> {
    let (parent, name) = open_parent(dirs, path, true)?;
    crate::nofollow::publish_in(
        &parent,
        &name,
        path,
        bytes,
        false,
        crate::nofollow::PublishMode::FromDestination,
    )
}

/// Remove `path` below its home anchor, dirfd-relative, so no pathname swap
/// can redirect the removal. `missing_ok` tolerates a file already gone.
fn remove_file_at(dirs: &Dirs, path: &Path, missing_ok: bool) -> Result<()> {
    let (parent, name) = open_parent(dirs, path, false)?;
    match parent.remove_at(&name) {
        Ok(()) => Ok(()),
        Err(error) => {
            let not_found = error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            if missing_ok && not_found {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// What a decision changed, for the person to see and commit.
#[derive(Debug, Default)]
pub struct Outcome {
    pub(crate) acceptance: Option<crate::occurrence::Acceptance>,
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// The files in the home the decision's commit records, and only those:
    /// what it wrote there, and what it removed there that the history held.
    /// Nothing else in the home is committed with it.
    pub committed: Vec<PathBuf>,
    /// The node decided on, as it now is (a rejected proposal as it was).
    pub decided: Option<Located>,
    /// For a decision on repo knowledge: the repository it is of.
    pub repo: Option<PathBuf>,
}

impl Outcome {
    pub fn committed_in(&self, home: &Path) {
        if let Some(acceptance) = &self.acceptance {
            acceptance.publish(home);
        }
    }

    /// What the decision wrote into the home, to commit: it is in effect
    /// only once the home's history holds it.
    fn record(mut self, dirs: &Dirs) -> Outcome {
        for path in &self.written {
            if path.starts_with(&dirs.home) && !self.committed.contains(path) {
                self.committed.push(path.clone());
            }
        }
        self
    }
}

/// Refuse to change a node whose file holds an edit its history does not:
/// the edit would be lost, undecided. A file deleted by hand holds none, and
/// a decision writes it back; nor does one that holds exactly what the
/// decision writes (`writes`), as a decision whose commit failed left it.
fn refuse_unreviewed(loaded: &Loaded, id: &str, file: &Path, writes: Option<&Node>) -> Result<()> {
    let lost = |edit: &Unreviewed| match (&edit.now, writes) {
        (None, _) => false,
        (Some(Ok(now)), Some(writes)) => now != writes,
        (Some(_), _) => true,
    };
    if loaded
        .unreviewed
        .iter()
        .any(|edit| edit.path == file && lost(edit))
    {
        return refuse(format!(
            "`{id}` has an edit not in its history ({}): decide that first, with `ohjaa review`",
            file.display()
        ));
    }
    Ok(())
}

/// The commit that records a person's decision in the home: what was decided
/// and why. `why` is retire's `--why`.
pub fn decision_message(action: &str, id: &str, outcome: &Outcome, why: Option<&str>) -> String {
    let Some(decided) = &outcome.decided else {
        return format!("{action} {id}");
    };
    let node = &decided.node;
    let title = node.body.lines().next().unwrap_or("").trim();
    let scope = match (&outcome.repo, decided.scope) {
        (Some(repo), Scope::Repo) => format!("repo {}", clone_checkout(&clone_key(repo)).display()),
        (_, scope) => scope.name().to_owned(),
    };
    let mut message = format!("{action} {id}: {title}\n\n{}, {scope}", node.kind.name());
    match action {
        "accept" => {
            // What it is now: current, or, for an edit taken as it stands,
            // the status the edit gave it.
            let _ = writeln!(message, ": {} as of {}", node.status.name(), node.as_of);
            if !node.supersedes.is_empty() {
                let _ = writeln!(message, "supersedes: {}", node.supersedes.join(", "));
            }
            for origin in &node.origin {
                let _ = writeln!(message, "why: {origin}");
            }
        }
        "reject" => {
            let _ = writeln!(message, ": the proposal is dropped, never current");
            for origin in &node.origin {
                let _ = writeln!(message, "why it was proposed: {origin}");
            }
        }
        "retire" => {
            let _ = writeln!(message, ": retired, kept with its why");
            let _ = writeln!(message, "why: {}", why.unwrap_or("").trim());
        }
        _ => {
            let _ = writeln!(message, ": still holds, as of {}", node.as_of);
        }
    }
    message.trim_end().to_owned()
}

/// Where a decision writes a node of `scope`. Repo knowledge goes into the
/// home, and reaches its repository's AGENTS.md with `ohjaa lessons`
/// ([`crate::lessons`]): a decision leaves nothing in a checkout.
fn target_dir(dirs: &Dirs, scope: Scope, repo: Option<&Path>) -> Result<PathBuf> {
    match scope {
        Scope::Repo => Ok(accepted_dir(
            &dirs.lessons,
            repo.or(dirs.repo_root.as_deref())
                .context("which repository? run inside it")?,
        )),
        other => dirs
            .scope_dir(other)
            .with_context(|| format!("ohjaa keeps no {} knowledge", other.name())),
    }
}

/// Which waiting item a decision is on.
#[derive(Debug, Clone, Copy)]
pub enum Which<'a> {
    /// The one with this id among those with a home where the decision
    /// runs (every proposal, and the knowledge of mine, machine and the
    /// repository it runs in); when none is, among every other repository's
    /// lessons. Two of one id there are refused, never guessed between.
    Id(&'a str),
    /// The one review showed, as it showed it.
    Shown(&'a Pending),
}

/// The one pending node `which` names ([`Which`]).
fn one_pending(dirs: &Dirs, loaded: &Loaded, which: Which) -> Result<Pending> {
    let (waiting, broken) = pending(dirs, loaded)?;
    let id = match which {
        Which::Shown(shown) => {
            if let Some(link) = broken.iter().chain(&loaded.broken).find(|broken| {
                broken.kind == Unread::Link
                    && (broken.path.as_path() == shown.path || shown.path.starts_with(&broken.path))
            }) {
                return Err(link_error(&link.path, "nothing is decided"));
            }
            let now = waiting
                .into_iter()
                .find(|p| p.path == shown.path)
                .with_context(|| {
                    format!("{} no longer waits for a decision", shown.path.display())
                })?;
            if now.node != shown.node || now.edit != shown.edit || now.repo != shown.repo {
                return refuse(format!(
                    "`{}` changed since it was shown ({}): nothing is decided; review it again",
                    shown.node.id,
                    shown.path.display()
                ));
            }
            return Ok(now);
        }
        Which::Id(id) => id,
    };
    let elsewhere = |p: &Pending| {
        loaded
            .elsewhere
            .iter()
            .any(|there| p.path.parent() == Some(there.folder.as_path()))
    };
    let (here, there): (Vec<Pending>, Vec<Pending>) = waiting
        .into_iter()
        .filter(|p| p.node.id == id)
        .partition(|p| !elsewhere(p));
    if here.len() > 1 {
        return refuse(format!(
            "more than one proposal is named `{id}`; remove all but one by hand first"
        ));
    }
    if let Some(first) = here.into_iter().next() {
        return Ok(first);
    }
    // No readable item here does not prove that no item exists: a linked
    // proposal or one of its parent folders may hold the requested id. Keep
    // the decision at exit 4 rather than turning the no-follow read guard
    // into a misleading not-found error (or choosing another repository).
    if let Some(link) = broken.iter().chain(&loaded.broken).find(|broken| {
        let named = broken.path.file_stem().and_then(|stem| stem.to_str()) == Some(id);
        let folder = broken.kind != Unread::File
            && (broken.path.starts_with(&dirs.proposals)
                || dirs.state.starts_with(&broken.path)
                || broken.path.starts_with(&dirs.home)
                || dirs.home.starts_with(&broken.path));
        (broken.kind == Unread::Link || broken.reason.contains("is a link")) && (named || folder)
    }) {
        return Err(link_error(&link.path, "nothing is decided"));
    }
    // A file here that cannot be read may be the one named so: another
    // repository's is not taken in its place.
    // A folder of lessons that cannot be read, or is a link, may hold the
    // one meant: none is taken from another repository in its place.
    let blind: Vec<String> = loaded
        .elsewhere_broken
        .iter()
        .chain(&loaded.broken)
        .filter(|b| b.kind != Unread::File && b.path.starts_with(&dirs.lessons))
        .map(|b| format!("{} ({})", b.path.display(), b.reason))
        .collect();
    if !blind.is_empty() {
        return Err(NotDone(format!(
            "nothing is decided: `{id}` is not waiting where this runs, and these folders of \
             lessons, which may hold it, cannot be read: {}; fix them, or decide with `ohjaa \
             review`",
            blind.join("; ")
        ))
        .into());
    }
    // A file of that name that cannot be read, here or in another
    // repository, may be the one meant: none is taken in its place.
    let named_so =
        |broken: &&Broken| broken.path.file_stem().and_then(|stem| stem.to_str()) == Some(id);
    let unread = broken.iter().chain(&loaded.broken).find(named_so);
    if let Some(unread) = unread.filter(|_| !there.is_empty()) {
        return Err(NotDone(format!(
            "nothing is decided: {} cannot be read ({}), and may be the `{id}` meant; fix or \
             remove it, or decide with `ohjaa review`",
            unread.path.display(),
            unread.reason
        ))
        .into());
    }
    if there.len() > 1 {
        let repos: Vec<String> = there
            .iter()
            .filter_map(|p| p.repo.as_deref())
            .map(|repo| clone_checkout(repo).display().to_string())
            .collect();
        return refuse(format!(
            "`{id}` waits in more than one repository ({}): decide it with `ohjaa review`, or \
             run this in the repository it is of",
            repos.join(", ")
        ));
    }
    there
        .into_iter()
        .next()
        .with_context(|| format!("nothing named `{id}` is waiting for a decision"))
}

/// What a decision is made against: what the home's history holds, which
/// must be readable, or nothing is decided. `everywhere`, with every
/// repository's lessons beside it ([`load_everywhere`]), to find what waits.
fn decidable(dirs: &Dirs, everywhere: bool) -> Result<Loaded> {
    let loaded = load_with(dirs, everywhere)?;
    if let Some(why) = &loaded.unread {
        bail!(
            "what the home's history holds cannot be read ({}: {why}); nothing is decided",
            dirs.home.display()
        );
    }
    Ok(loaded)
}

/// The head envelope ids of the subject `node_id` of `scope` in `folder`, as
/// the home's HEAD holds them: the ids no other envelope of the same subject
/// names in its `previous` ([`crate::envelope::heads_for`]). What HEAD holds
/// is what is delivered, so an uncommitted hand-made file is not linked
/// forward; a corrupt envelope is not linked either — the projector
/// quarantines it (O-8) — and sibling heads are all returned, so a new
/// decision merges them rather than picking a winner (ARC-005). One
/// `git cat-file --batch` process; a home with no history yet holds none.
fn head_heads(home: &Path, folder: &Path, node_id: &str, scope: Scope) -> Result<Vec<String>> {
    let snapshot = history::read_kind(
        Repository(home),
        &[folder.to_path_buf()],
        history::Kind::Envelope,
    )?;
    let subject = format!("knowledge-node:{}:{}", scope.name(), node_id);
    let mut seen = Vec::new();
    for file in &snapshot.files {
        let Some(head) = &file.head else {
            continue;
        };
        if let Ok(value) = crate::envelope::verify(head, crate::envelope::DECISION_SCHEMA) {
            if let Ok(envelope) = crate::envelope::seen(&value) {
                seen.push(envelope);
            }
        }
    }
    Ok(crate::envelope::heads_for(&seen, &subject))
}

/// Publish the envelope's bytes at its content-addressed name, in the
/// already-open parent, without replacing an existing destination: the
/// store is content-addressed (the file name is the content identity), so
/// an existing file of the same name must hold the same bytes — a
/// different one is refused, never clobbered, and quarantine never
/// rewrites history. Returns whether this run wrote the file: `false`
/// when the destination already held the identical bytes (a retry within
/// the same second, or the history's own file), which is never overwritten
/// and never removed.
fn publish_envelope(
    parent: &crate::nofollow::DirFd,
    name: &std::ffi::OsStr,
    path: &Path,
    bytes: &[u8],
) -> Result<bool> {
    use std::io::Read as _;
    if crate::nofollow::publish_in(
        parent,
        name,
        path,
        bytes,
        false,
        crate::nofollow::PublishMode::FromDestination,
    )? {
        return Ok(true);
    }
    let existing = match parent.read_at(name) {
        Ok(Some(mut handle)) => {
            let mut existing = Vec::new();
            handle
                .read_to_end(&mut existing)
                .with_context(|| format!("cannot read {}", path.display()))?;
            existing
        }
        _ => {
            return Err(NotDone(format!(
                "nothing is decided: {} changed while it was being written",
                path.display()
            ))
            .into())
        }
    };
    if existing == bytes {
        Ok(false)
    } else {
        Err(NotDone(format!(
            "nothing is decided: {} holds bytes that are not its name's content identity",
            path.display()
        ))
        .into())
    }
}

/// A decision envelope this run published and no commit has taken yet:
/// removed on drop unless kept once the decision's writes all succeeded —
/// so a failed write leaves nothing behind that a retry would duplicate.
/// Dirfd-relative, so the cleanup cannot be redirected either, and best
/// effort, as the no-follow publisher's own temporary cleanup: a removal
/// that fails leaves the file, which stays inert — the projector and the
/// writers read the history's HEAD only, and a file no commit has taken
/// can never be delivered, linked forward, or committed by ohjaa. A file
/// that already held the identical bytes was not written by this run and
/// is never removed: it may be the history's own.
struct PublishedEnvelope {
    parent: crate::nofollow::DirFd,
    name: std::ffi::OsString,
    path: PathBuf,
    written: bool,
}

impl PublishedEnvelope {
    /// The decision's writes all succeeded: the envelope stays for the
    /// caller's commit, and its path goes into the outcome's `committed`.
    fn keep(mut self) -> PathBuf {
        self.written = false;
        self.path.clone()
    }
}

impl Drop for PublishedEnvelope {
    fn drop(&mut self) {
        if self.written {
            let _ = self.parent.remove_at(&self.name);
        }
    }
}

/// Write the decision's envelope (CL-02-O O-1) and return a guard over it,
/// whose `keep` yields the path for the outcome's `committed` once the
/// decision's writes all succeeded: the envelope is committed in
/// the same `home::commit --only` list as the node write — omitting it would
/// silently exclude it from the home's history. (It goes into `committed`
/// directly, as a removal of a home-held file does, so the decision's said
/// output is unchanged.) `None` when the decision changes nothing in the
/// home: a rejected proposal that never lived there leaves no knowledge to
/// record (O-2). The envelope carries safe identifiers only (X-6) — no
/// absolute paths, no raw text, no machine names — and links the current
/// heads of its subject forward, inside the hashed bytes (OQ-3).
///
/// The caller writes the envelope **before** any node file changes or
/// proposal removal: a failure here leaves the proposal waiting and the
/// nodes untouched, so the decision can be retried — never a half-decided
/// state with no proposal left to retry. Symmetrically, the returned
/// guard removes the envelope again if a later write of the same decision
/// fails (see [`PublishedEnvelope`]), so neither order leaves a stray.
fn record_decision(
    dirs: &Dirs,
    action: &str,
    decided: &Located,
    repo: Option<&Path>,
    touches_home: bool,
) -> Result<Option<PublishedEnvelope>> {
    if !touches_home {
        return Ok(None);
    }
    let dir = decision_dir(&dirs.home, decided.scope, repo)?;
    let previous = head_heads(&dirs.home, &dir, &decided.node.id, decided.scope)?;
    let now = crate::envelope::now_rfc3339();
    let (value, bytes) = crate::envelope::decision_envelope(&crate::envelope::Decision {
        action,
        node: &decided.node,
        scope: decided.scope,
        previous,
        observed_at: &now,
        recorded_at: &now,
    })
    .map_err(|why| anyhow::anyhow!("the decision envelope could not be built: {why}"))?;
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .context("the decision envelope has no id")?
        .to_owned();
    let path = dir.join(crate::envelope::file_name(&id));
    refuse_links(dirs, [path.as_path()])?;
    let (parent, name) = open_parent(dirs, &path, true)?;
    let written = publish_envelope(&parent, &name, &path, &bytes)?;
    Ok(Some(PublishedEnvelope {
        parent,
        name,
        path,
        written,
    }))
}

/// Make a pending node current, as of `today`. Nodes it supersedes become
/// `superseded` in the same step; if the result would not hold, nothing changes.
pub fn accept(dirs: &Dirs, which: Which, today: Date) -> Result<Outcome> {
    let loaded = decidable(dirs, true)?;
    let pending = one_pending(dirs, &loaded, which)?;
    let id = pending.node.id.as_str();

    // A repo proposal is for a clone that is still here, and one for
    // another repository is decided against that one. A clone is known by
    // its common git directory, which holds its HEAD: a folder that is no
    // repository (a worktree's path made again as a plain folder) is none.
    if let (Some(clone), Scope::Repo) = (&pending.repo, pending.scope) {
        if !clone_is_here(clone) && pending.edit.is_some() {
            return refuse(format!(
                "`{id}` is a lesson of {}, which is no repository here now: reject it, which \
                 puts back what the home's history holds of {}, or removes it when the \
                 history holds none",
                clone_checkout(clone).display(),
                pending.path.display()
            ));
        }
        if !clone_is_here(clone) {
            return refuse(format!(
                "`{id}` waits for {}, which is no repository here now: reject it, or move \
                 {} among the proposals of the clone it is for",
                clone_checkout(clone).display(),
                pending.path.display()
            ));
        }
    }
    let loaded = match (&pending.repo, pending.scope) {
        (Some(repo), Scope::Repo) if Some(repo) != dirs.repo_clone().as_ref() => {
            let mut there = dirs.clone();
            there.repo_root = Some(clone_checkout(repo));
            decidable(&there, false)?
        }
        _ => loaded,
    };

    let mut node = pending.node.clone();
    // A proposal, or an edit that says a node is current, becomes current as
    // of today, and supersedes what it names. An edit that retires a node,
    // or says it is superseded, is taken as it stands.
    let as_it_stands =
        pending.edit.is_some() && matches!(node.status, Status::Retired | Status::Superseded);
    let mut replaced = Vec::new();
    let mut replaced_files = Vec::new();
    if !as_it_stands {
        node.status = Status::Current;
        node.as_of = today;
        for target in &node.supersedes {
            let (old, file) = loaded
                .unique(target)?
                .with_context(|| format!("supersedes `{target}`, which does not exist"))?;
            let mut old = old.clone();
            old.node.status = Status::Superseded;
            refuse_unreviewed(&loaded, target, file, Some(&old.node))?;
            replaced.push(old);
            replaced_files.push(file.to_path_buf());
        }
    }
    check_fits(&loaded, pending.scope, &node, &replaced, &[])?;

    let dir = target_dir(dirs, pending.scope, pending.repo.as_deref())?;
    let path = dir.join(format!("{}.md", node.id));
    // What is at the destination is never written over, unless it is the
    // very file decided: one that waits for a decision of its own, or that
    // cannot be read, stops this one (not done); one the history holds is
    // knowledge that exists (refused).
    if path != pending.path {
        let not_done = |what: String| -> Result<Outcome> {
            Err(NotDone(format!(
                "`{id}` is not accepted, and nothing is written: {}: {what}",
                path.display()
            ))
            .into())
        };
        if let Some(edit) = loaded.unreviewed.iter().find(|edit| edit.path == path) {
            return not_done(edit.describe(&dirs.home));
        }
        if let Some(broken) = loaded.broken.iter().find(|broken| broken.path == path) {
            return not_done(format!(
                "cannot be read as a node ({}): fix or remove it first",
                broken.reason
            ));
        }
        if loaded.files.contains(&path) {
            return refuse(format!(
                "`{id}` is not accepted: {} holds a node of that id already",
                path.display()
            ));
        }
    }
    refuse_links(
        dirs,
        [path.as_path(), pending.path.as_path()]
            .into_iter()
            .chain(replaced_files.iter().map(PathBuf::as_path)),
    )?;
    // The envelope is written before anything else changes: a failure here
    // leaves the proposal waiting and the nodes untouched, so the decision
    // can be retried — never a half-decided state with no proposal left.
    let repo = (pending.scope == Scope::Repo)
        .then(|| pending.repo.clone().or_else(|| dirs.repo_clone()))
        .flatten();
    let decided = Located {
        scope: pending.scope,
        node,
    };
    let envelope = record_decision(dirs, "accept", &decided, repo.as_deref(), true)?;
    let mut outcome = Outcome {
        acceptance: Some(crate::occurrence::Acceptance::prepare(dirs, &pending)),
        ..Outcome::default()
    };
    write_atomic(dirs, &path, &fk::to_text(&decided.node))?;
    outcome.written.push(path.clone());
    for (old, old_path) in replaced.iter().zip(replaced_files) {
        write_atomic(dirs, &old_path, &fk::to_text(&old.node))?;
        outcome.written.push(old_path);
    }
    // A proposal waiting among the proposals, or a proposed node in a scope
    // directory that is not where the current one now is.
    if pending.path != path {
        remove_file_at(dirs, &pending.path, false)?;
        outcome.removed.push(pending.path.clone());
    }
    outcome.repo = repo;
    outcome.decided = Some(decided);
    if let Some(envelope) = envelope {
        outcome.committed.push(envelope.keep());
    }
    Ok(outcome.record(dirs))
}

/// Drop a proposal that never became Knowledge, or undo an edit no decision
/// made: a file the history never held goes, and one it holds is put back
/// as it holds it.
pub fn reject(dirs: &Dirs, which: Which) -> Result<Outcome> {
    let loaded = decidable(dirs, true)?;
    let pending = one_pending(dirs, &loaded, which)?;
    let decided = Located {
        scope: pending.scope,
        node: pending.node.clone(),
    };
    // The envelope is written before the proposal file changes: a failure
    // here leaves it waiting, retryable.
    let touches_home = pending.path.starts_with(&dirs.home);
    let envelope = record_decision(
        dirs,
        "reject",
        &decided,
        pending.repo.as_deref(),
        touches_home,
    )?;
    let mut outcome = Outcome {
        decided: Some(decided),
        repo: pending.repo.clone(),
        ..Outcome::default()
    };
    refuse_links(dirs, [pending.path.as_path()])?;
    match &pending.edit {
        Some((_, Some(head))) => {
            write_bytes_atomic(dirs, &pending.path, head)?;
            outcome.written.push(pending.path.clone());
        }
        edit => {
            // Gone already is fine: a rejection whose commit failed, or a
            // deletion by hand, which this decision now commits.
            remove_file_at(dirs, &pending.path, true)?;
            outcome.removed.push(pending.path.clone());
            // A proposed node the home's history holds: its removal is the
            // decision's to commit.
            if edit.is_none() && pending.path.starts_with(&dirs.home) {
                outcome.committed.push(pending.path.clone());
            }
        }
    }
    if let Some(envelope) = envelope {
        outcome.committed.push(envelope.keep());
    }
    Ok(outcome.record(dirs))
}

/// Change one current node in place: retire it, or re-confirm it as of
/// today. `retiring` may also retire a superseded node that nothing replaces
/// now, its every successor retired ([`ends_in_nothing`]). `action` names the
/// decision for its envelope (`retire` or `confirm`).
fn amend(
    dirs: &Dirs,
    id: &str,
    retiring: bool,
    action: &str,
    change: impl FnOnce(&mut Node) -> Result<()>,
) -> Result<Outcome> {
    let loaded = decidable(dirs, false)?;
    let (located, path) = loaded
        .unique(id)?
        .with_context(|| format!("no knowledge named `{id}`"))?;
    let (located, path) = (located.clone(), path.to_path_buf());
    let replaced_by_nothing = retiring
        && located.node.status == Status::Superseded
        && ends_in_nothing(&loaded, id).is_some();
    if located.node.status != Status::Current && !replaced_by_nothing {
        bail!("`{id}` is {}, not current", located.node.status.name());
    }
    refuse_unreviewed(&loaded, id, &path, None)?;
    let mut node = located.node.clone();
    change(&mut node)?;
    let repo = (located.scope == Scope::Repo)
        .then(|| dirs.repo_clone())
        .flatten();
    refuse_links(dirs, [path.as_path()])?;
    let decided = Located {
        scope: located.scope,
        node,
    };
    // The envelope is written before the node file changes: a failure here
    // leaves the node as it was, retryable.
    let envelope = record_decision(dirs, action, &decided, repo.as_deref(), true)?;
    // A file deleted by hand is written back, as decided; missing
    // directories are created in the no-follow walk itself.
    write_atomic(dirs, &path, &fk::to_text(&decided.node))?;
    let mut outcome = Outcome {
        written: vec![path],
        repo,
        decided: Some(decided),
        ..Outcome::default()
    };
    if let Some(envelope) = envelope {
        outcome.committed.push(envelope.keep());
    }
    Ok(outcome.record(dirs))
}

/// Knowledge that no longer applies and has no successor. Kept, never deleted.
pub fn retire(dirs: &Dirs, id: &str, why: &str, today: Date) -> Result<Outcome> {
    if why.trim().is_empty() {
        bail!("say why it no longer applies: retired knowledge keeps its why");
    }
    amend(dirs, id, true, "retire", |node| {
        node.status = Status::Retired;
        node.origin
            .push(format!("{today}: retired: {}", why.trim()));
        Ok(())
    })
}

/// A person re-confirms that a node still holds.
pub fn confirm(dirs: &Dirs, id: &str, today: Date) -> Result<Outcome> {
    amend(dirs, id, false, "confirm", |node| {
        node.as_of = today;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox {
        root: PathBuf,
        dirs: Dirs,
    }

    impl Sandbox {
        fn new(name: &str) -> Sandbox {
            let root = std::env::temp_dir().join(format!("ohjaa-k-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            // A repository to work in, with a history of its own.
            std::fs::create_dir_all(root.join("repo")).unwrap();
            git(&root.join("repo"), &["init", "-q"]);
            let home = root.join("config/ohjaa");
            let dirs = Dirs {
                repo_root: Some(root.join("repo")),
                mine: home.join("mine"),
                machine: home.join("machine"),
                lessons: home.join("lessons"),
                home,
                state: root.join("state"),
                proposals: root.join("state/proposals"),
            };
            Sandbox { root, dirs }
        }

        /// What a decision changed, committed in the home, as `ohjaa`
        /// commits it after the decision: in effect.
        fn commit(&self, outcome: Outcome) -> Outcome {
            let git = |args: &[&str]| git(&self.dirs.home, args);
            std::fs::create_dir_all(&self.dirs.home).unwrap();
            if !self.dirs.home.join(".git").exists() {
                git(&["init", "-q"]);
            }
            let mut args = vec!["add", "-A", "--"];
            let named: Vec<String> = outcome
                .committed
                .iter()
                .map(|path| {
                    path.strip_prefix(&self.dirs.home)
                        .unwrap()
                        .display()
                        .to_string()
                })
                .collect();
            if !named.is_empty() {
                args.extend(named.iter().map(String::as_str));
                git(&args);
            }
            let mut args = vec![
                "commit",
                "-q",
                "--allow-empty",
                "--only",
                "-m",
                "decided",
                "--",
            ];
            args.extend(named.iter().map(String::as_str));
            git(&args);
            outcome.committed_in(&self.dirs.home);
            outcome
        }

        fn accept(&self, id: &str, today: Date) -> Result<Outcome> {
            accept(&self.dirs, Which::Id(id), today).map(|outcome| self.commit(outcome))
        }

        fn reject(&self, id: &str) -> Result<Outcome> {
            reject(&self.dirs, Which::Id(id)).map(|outcome| self.commit(outcome))
        }

        fn retire(&self, id: &str, why: &str, today: Date) -> Result<Outcome> {
            retire(&self.dirs, id, why, today).map(|outcome| self.commit(outcome))
        }

        fn confirm(&self, id: &str, today: Date) -> Result<Outcome> {
            confirm(&self.dirs, id, today).map(|outcome| self.commit(outcome))
        }

        /// The outcome's committed paths apart from its decision envelope:
        /// the node files the decision changed. The envelope rides in the
        /// same commit (O-1) and is asserted by [`Sandbox::envelope`].
        fn node_committed(&self, outcome: &Outcome) -> Vec<PathBuf> {
            let decisions = self.dirs.home.join("decisions");
            outcome
                .committed
                .iter()
                .filter(|path| !path.starts_with(&decisions))
                .cloned()
                .collect()
        }

        /// The outcome's decision envelope: exactly one path under
        /// `decisions/` when the decision changed the home, none otherwise
        /// (O-2), with its verified value. The file's bytes verify against
        /// its name's content identity, and the path is that identity
        /// (content-addressed).
        fn envelope(&self, outcome: &Outcome) -> Option<(PathBuf, serde_json::Value)> {
            let decisions = self.dirs.home.join("decisions");
            let envelopes: Vec<PathBuf> = outcome
                .committed
                .iter()
                .filter(|path| path.starts_with(&decisions))
                .cloned()
                .collect();
            assert!(
                envelopes.len() <= 1,
                "one decision writes one envelope: {envelopes:?}"
            );
            let path = envelopes.into_iter().next()?;
            let bytes = std::fs::read(&path).unwrap();
            let value = crate::envelope::verify(&bytes, crate::envelope::DECISION_SCHEMA)
                .unwrap_or_else(|why| panic!("{} does not verify: {why}", path.display()));
            let id = value["id"].as_str().unwrap();
            assert_eq!(
                path.file_name().unwrap().to_string_lossy(),
                crate::envelope::file_name(id),
                "the file is named by its content identity"
            );
            Some((path, value))
        }

        fn proposal(&self, scope: Scope, id: &str) -> Proposal {
            Proposal {
                scope,
                repo: None,
                id: id.to_owned(),
                kind: Kind::Decision,
                body: format!("Knowledge {id}."),
                origin: vec!["a test".to_owned()],
                supersedes: Vec::new(),
                refines: None,
                holds_while: Vec::new(),
            }
        }

        fn propose(&self, proposal: Proposal) -> Result<PathBuf> {
            propose(
                &self.dirs,
                &load(&self.dirs).unwrap(),
                proposal,
                date("2026-09-24"),
            )
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn date(text: &str) -> Date {
        parse_date(text).unwrap()
    }

    /// git in `dir`, as a person with no config of their own.
    fn test_git(dir: &Path) -> std::process::Command {
        let mut command = std::process::Command::new("git");
        command
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .arg("-C")
            .arg(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        crate::gitconfig::isolate(&mut command);
        command
    }

    /// `git <args>` in `dir`: [`test_git`].
    fn git(dir: &Path, args: &[&str]) {
        let output = test_git(dir).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// The tests' own git takes nothing from the environment it runs under:
    /// no repository, object store or injected config.
    #[test]
    fn the_tests_own_git_takes_no_repository_from_the_environment() {
        let command = test_git(Path::new("/"));
        for var in ["GIT_DIR", "GIT_OBJECT_DIRECTORY", "GIT_CONFIG_PARAMETERS"] {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == var && value.is_none()),
                "{var} is cleared"
            );
        }
    }

    #[test]
    fn a_proposal_may_refine_one_still_waiting_and_is_accepted_after_it() {
        let sandbox = Sandbox::new("refinewaiting");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "base"))
            .unwrap();
        let refinement = Proposal {
            refines: Some("base".to_owned()),
            ..sandbox.proposal(Scope::Mine, "base-in-codex")
        };
        let path = sandbox.propose(refinement).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("refines = \"base\""),
            "kept, marked as refining"
        );
        let today = date("2026-09-25");
        let refused = sandbox.accept("base-in-codex", today).unwrap_err();
        assert!(format!("{refused:#}").contains("`base`"), "{refused:#}");
        sandbox.accept("base", today).unwrap();
        sandbox.accept("base-in-codex", today).unwrap();
    }

    #[test]
    fn day_numbers_round_trip_across_eras() {
        assert_eq!(day_number(date("1970-01-01")), 0);
        assert_eq!(
            day_number(date("2026-09-24")) - day_number(date("2026-06-26")),
            90
        );
        for days in [-1, 0, 59, 60, 10_957, 20_720, 30_000] {
            assert_eq!(day_number(date_from_day_number(days)), days);
        }
        assert_eq!(
            date_from_day_number(day_number(date("2024-02-29"))),
            date("2024-02-29")
        );
    }

    #[test]
    fn accepted_event_follows_the_exact_proposal_only_after_commit() {
        let sandbox = Sandbox::new("knowledge-events");
        let id = "safe-retry";
        let events = || {
            std::fs::read_dir(sandbox.dirs.home.join("occurrences"))
                .unwrap()
                .map(|entry| {
                    let bytes = std::fs::read(entry.unwrap().path()).unwrap();
                    let text = std::str::from_utf8(&bytes).unwrap();
                    for private in [
                        "Knowledge safe-retry",
                        "a test",
                        sandbox.root.to_str().unwrap(),
                    ] {
                        assert!(!text.contains(private));
                    }
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
                })
                .collect::<Vec<_>>()
        };
        sandbox.propose(sandbox.proposal(Scope::Mine, id)).unwrap();
        let first = events().pop().unwrap();
        sandbox.reject(id).unwrap();
        sandbox.propose(sandbox.proposal(Scope::Mine, id)).unwrap();
        let before = events();
        assert_eq!(before.len(), 2, "re-proposal is a new transition");
        let second = before.iter().find(|e| e["id"] != first["id"]).unwrap();
        assert_eq!(second["correlation_keys"][0], first["correlation_keys"][0]);
        let mut tagged = second.clone();
        let work = "wid.0123456789abcdef0123456789abcdef";
        let keys = tagged["correlation_keys"].as_array_mut().unwrap();
        keys.truncate(1);
        keys.push(work.into());
        let file = sandbox
            .dirs
            .home
            .join("occurrences")
            .join(format!("{}.json", second["id"].as_str().unwrap()));
        std::fs::write(file, serde_json::to_vec(&tagged).unwrap()).unwrap();
        let outcome = accept(&sandbox.dirs, Which::Id(id), date("2026-09-25")).unwrap();
        assert_eq!(events().len(), 2, "not in effect before the commit");
        sandbox.commit(outcome);
        let after = events();
        assert_eq!(after.len(), 3);
        let decided = after
            .iter()
            .find(|e| e["type"] == "knowledge.accepted")
            .unwrap();
        assert_eq!(decided["causation_id"], second["id"]);
        let work_keys: Vec<_> = decided["correlation_keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|k| k.as_str())
            .filter(|k| k.starts_with("wid."))
            .collect();
        assert_eq!(work_keys, [work]);
        assert_ne!(decided["id"], second["id"]);
        assert_eq!(
            decided["correlation_keys"][0],
            second["correlation_keys"][0]
        );
    }

    /// The data of every event this tool actually emits satisfies the vendored
    /// sdlc.v1 payload contract: id, kind and scope only, never a body, text,
    /// repository or path.
    #[test]
    fn emitted_events_match_the_vendored_payload_contract() {
        let sandbox = Sandbox::new("payload-contract");
        let events = || {
            std::fs::read_dir(sandbox.dirs.home.join("occurrences"))
                .unwrap()
                .map(|entry| {
                    serde_json::from_slice::<serde_json::Value>(
                        &std::fs::read(entry.unwrap().path()).unwrap(),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>()
        };
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "rust-only"))
            .unwrap();
        sandbox.accept("rust-only", date("2026-09-25")).unwrap();
        let emitted = events();
        let mut kinds = std::collections::BTreeSet::new();
        for event in &emitted {
            let kind = event["type"].as_str().unwrap();
            kinds.insert(kind);
            crate::occurrence::vectors::check_payload(kind, &event["data"])
                .unwrap_or_else(|error| panic!("{error}"));
        }
        assert_eq!(
            kinds.into_iter().collect::<Vec<_>>(),
            ["knowledge.accepted", "knowledge.proposed"],
            "every producer event was emitted and checked: {emitted:?}"
        );
    }

    #[test]
    fn a_missing_proposal_event_does_not_invent_a_parent() {
        let sandbox = Sandbox::new("knowledge-missing");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "unlinked"))
            .unwrap();
        let dir = sandbox.dirs.home.join("occurrences");
        let proposed = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::remove_file(proposed).unwrap();
        sandbox.accept("unlinked", date("2026-09-25")).unwrap();
        let accepted = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let event: serde_json::Value =
            serde_json::from_slice(&std::fs::read(accepted).unwrap()).unwrap();
        assert_eq!(event["type"], "knowledge.accepted");
        assert!(event["causation_id"].is_null());
    }

    /// The same-id race is deterministic at the publication boundary: both
    /// writers cross a barrier before calling the no-clobber publisher. No
    /// sleep or favorable scheduling is needed for exactly one to win.
    #[test]
    fn concurrent_same_id_publication_has_one_winner() {
        let sandbox = Sandbox::new("concurrent-same-id");
        let dir = sandbox.dirs.proposals.join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("same-id.md");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut writers = Vec::new();
        for bytes in [&b"first writer\n"[..], &b"second writer\n"[..]] {
            let path = path.clone();
            let dirs = sandbox.dirs.clone();
            let barrier = barrier.clone();
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                write_new_atomic(&dirs, &path, bytes)
            }));
        }
        barrier.wait();
        let results: Vec<_> = writers
            .into_iter()
            .map(|writer| writer.join().unwrap().unwrap())
            .collect();
        assert_eq!(
            results.iter().filter(|published| **published).count(),
            1,
            "exactly one same-id writer publishes: {results:?}"
        );
        assert_eq!(
            results.iter().filter(|published| !**published).count(),
            1,
            "the other writer reports the existing destination: {results:?}"
        );
        let published = std::fs::read(&path).unwrap();
        assert!(
            published == b"first writer\n" || published == b"second writer\n",
            "the winner's complete bytes remain: {published:?}"
        );
        assert!(
            std::fs::read_dir(&dir).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".same-id.md.ohjaa-")),
            "neither writer leaves a temporary file"
        );
    }

    #[test]
    fn a_proposal_waits_until_a_person_accepts_it() {
        let sandbox = Sandbox::new("accept");
        let path = sandbox
            .propose(sandbox.proposal(Scope::Mine, "rust-only"))
            .unwrap();
        assert!(path.starts_with(&sandbox.dirs.proposals));
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.nodes.is_empty(), "a proposal is not knowledge yet");
        assert_eq!(
            render(&loaded, &[]),
            "",
            "and it never reaches the briefing"
        );

        let outcome = sandbox.accept("rust-only", date("2026-09-25")).unwrap();
        assert!(!path.exists(), "accepting removes the waiting proposal");
        assert_eq!(
            outcome.written,
            vec![sandbox.dirs.mine.join("rust-only.md")]
        );
        let loaded = load(&sandbox.dirs).unwrap();
        let node = &loaded.get("rust-only").unwrap().node;
        assert_eq!(node.status, Status::Current);
        assert_eq!(
            node.as_of,
            date("2026-09-25"),
            "accepting confirms it as of today"
        );
        assert!(render(&loaded, &[]).contains("Knowledge rust-only."));
    }

    #[test]
    fn accepting_a_successor_supersedes_in_one_step() {
        let sandbox = Sandbox::new("supersede");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "use-cell"))
            .unwrap();
        sandbox.accept("use-cell", date("2026-09-01")).unwrap();
        let mut successor = sandbox.proposal(Scope::Mine, "use-unit");
        successor.supersedes = vec!["use-cell".to_owned()];
        sandbox.propose(successor).unwrap();
        sandbox.accept("use-unit", date("2026-09-24")).unwrap();

        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(
            loaded.get("use-cell").unwrap().node.status,
            Status::Superseded
        );
        assert_eq!(loaded.get("use-unit").unwrap().node.status, Status::Current);
        assert!(fk::validate_set(&loaded.nodes).is_empty());
        let briefing = render(&loaded, &[]);
        assert!(briefing.contains("use-unit") && !briefing.contains("use-cell"));
    }

    #[test]
    fn personal_knowledge_cannot_supersede_shared_knowledge() {
        let sandbox = Sandbox::new("cross");
        sandbox
            .propose(sandbox.proposal(Scope::Repo, "team-rule"))
            .unwrap();
        sandbox.accept("team-rule", date("2026-09-24")).unwrap();
        let mut mine = sandbox.proposal(Scope::Mine, "my-rule");
        mine.supersedes = vec!["team-rule".to_owned()];
        let error = sandbox.propose(mine).unwrap_err().to_string();
        assert!(error.contains("cross-scope-supersedes"), "{error}");
        assert!(!sandbox.dirs.proposals.join("mine/my-rule.md").exists());
    }

    #[test]
    fn shared_knowledge_cannot_build_on_personal_knowledge() {
        let sandbox = Sandbox::new("refines");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "my-habit"))
            .unwrap();
        sandbox.accept("my-habit", date("2026-09-24")).unwrap();
        let mut shared = sandbox.proposal(Scope::Repo, "repo-rule");
        shared.refines = Some("my-habit".to_owned());
        let error = sandbox.propose(shared).unwrap_err().to_string();
        assert!(error.contains("refines-narrower-scope"), "{error}");
    }

    #[test]
    fn ids_are_unique_across_proposals_and_every_scope() {
        let sandbox = Sandbox::new("dup");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "same"))
            .unwrap();
        let error = sandbox
            .propose(sandbox.proposal(Scope::Machine, "same"))
            .unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
    }

    #[test]
    fn invalid_proposals_write_nothing() {
        let sandbox = Sandbox::new("invalid");
        let mut bad = sandbox.proposal(Scope::Mine, "Bad Id");
        assert!(sandbox.propose(bad.clone()).is_err());
        bad.id = "fine".to_owned();
        bad.origin = Vec::new();
        assert!(sandbox
            .propose(bad.clone())
            .unwrap_err()
            .to_string()
            .contains("empty-origin"));
        bad.origin = vec!["why".to_owned()];
        bad.holds_while = vec!["path:../escape".to_owned()];
        assert!(sandbox.propose(bad).is_err());
        assert!(
            !sandbox.dirs.proposals.exists()
                || markdown_files(&sandbox.dirs.proposals.join("mine"))
                    .unwrap()
                    .is_empty()
        );
    }

    #[test]
    fn repo_proposals_wait_per_repository_and_land_in_ohjaas_state_not_in_it() {
        let sandbox = Sandbox::new("repo");
        let elsewhere = sandbox.root.join("other repo%x");
        std::fs::create_dir_all(&elsewhere).unwrap();
        git(&elsewhere, &["init", "-q"]);
        let mut proposal = sandbox.proposal(Scope::Repo, "uploader-owner");
        proposal.repo = Some(elsewhere.clone());
        sandbox.propose(proposal).unwrap();
        let (waiting, _) = pending(&sandbox.dirs, &load(&sandbox.dirs).unwrap()).unwrap();
        assert_eq!(waiting[0].repo, Some(clone_key(&elsewhere)), "by its clone");

        let outcome = sandbox
            .accept("uploader-owner", date("2026-09-24"))
            .unwrap();
        assert_eq!(outcome.written.len(), 1, "{:?}", outcome.written);
        let written = &outcome.written[0];
        assert!(
            written.starts_with(&sandbox.dirs.lessons),
            "kept in ohjaa's state until it reaches the repository's AGENTS.md: {}",
            written.display()
        );
        assert!(written.ends_with("uploader-owner.md"));
        assert!(
            !elsewhere.join(".ohjaa").exists(),
            "nothing is written into the repository"
        );
        // That repository's knowledge has it, current.
        let mut there = sandbox.dirs.clone();
        there.repo_root = Some(elsewhere.clone());
        let loaded = load(&there).unwrap();
        assert_eq!(
            loaded.get("uploader-owner").unwrap().node.status,
            Status::Current
        );
    }

    /// A repository's lesson a hand changed waits for a decision wherever
    /// one is made: decided from another folder, it is what deciding it in
    /// its repository is, the same file written, the same commit. An id two
    /// repositories share is the one of the repository a decision runs in,
    /// and from anywhere else is refused, naming both; review decides the
    /// very file it shows.
    #[test]
    fn a_lesson_edited_in_any_repository_is_decided_from_any_folder() {
        let sandbox = Sandbox::new("everywhere");
        let here = sandbox.dirs.repo_root.clone().unwrap();
        let other = sandbox.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);
        for (repo, id) in [
            (&here, "same"),
            (&here, "own-here"),
            (&other, "same"),
            (&other, "own-there"),
        ] {
            let mut proposal = sandbox.proposal(Scope::Repo, id);
            proposal.repo = Some(repo.clone());
            sandbox.propose(proposal).unwrap();
            sandbox.accept(id, date("2026-09-24")).unwrap();
        }
        let lesson = |repo: &Path, id: &str| {
            accepted_dir(&sandbox.dirs.lessons, repo).join(format!("{id}.md"))
        };
        let decided = std::fs::read_to_string(lesson(&other, "same")).unwrap();
        for (repo, id) in [(&here, "same"), (&other, "same"), (&other, "own-there")] {
            let text = std::fs::read_to_string(lesson(repo, id)).unwrap();
            std::fs::write(lesson(repo, id), text.replace("Knowledge", "Edited")).unwrap();
        }
        let in_other = Dirs {
            repo_root: Some(other.clone()),
            ..sandbox.dirs.clone()
        };
        let outside = Dirs {
            repo_root: None,
            ..sandbox.dirs.clone()
        };
        let today = date("2026-10-01");

        // Listed from anywhere, each with its repository.
        let (waiting, broken) = pending(&outside, &load_everywhere(&outside).unwrap()).unwrap();
        assert!(broken.is_empty(), "{broken:?}");
        let mut seen: Vec<(String, Option<PathBuf>)> = waiting
            .iter()
            .map(|p| (p.node.id.clone(), p.repo.clone()))
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            [
                ("own-there".to_owned(), Some(clone_key(&other))),
                ("same".to_owned(), Some(clone_key(&other))),
                ("same".to_owned(), Some(clone_key(&here))),
            ]
        );

        // Accepted from outside, as in its repository: decided in each,
        // then put back to the hand's text, both outcomes the same.
        let edited = std::fs::read_to_string(lesson(&other, "own-there")).unwrap();
        let mut decisions = Vec::new();
        let mut envelopes = Vec::new();
        for dirs in [&in_other, &outside] {
            let outcome = accept(dirs, Which::Id("own-there"), today).unwrap();
            envelopes.push(
                sandbox
                    .envelope(&outcome)
                    .expect("the accept wrote its decision envelope (O-1)"),
            );
            decisions.push((
                outcome.written.clone(),
                outcome.removed.clone(),
                sandbox.node_committed(&outcome),
                outcome.repo.clone(),
                outcome.decided.clone(),
                decision_message("accept", "own-there", &outcome, None),
                std::fs::read_to_string(lesson(&other, "own-there")).unwrap(),
            ));
            std::fs::write(lesson(&other, "own-there"), &edited).unwrap();
        }
        assert_eq!(decisions[0], decisions[1]);
        assert_eq!(decisions[1].2, [lesson(&other, "own-there")]);
        // Both wrote the same envelope for the same subject; their ids may
        // differ by the recording second, which sits inside the hashed bytes
        // (OQ-3), so the content apart from the timestamps is compared.
        assert_eq!(envelopes[0].1["subject"], envelopes[1].1["subject"]);
        assert_eq!(envelopes[0].1["payload"], envelopes[1].1["payload"]);
        let checkout = |repo: &Path| clone_checkout(&clone_key(repo)).display().to_string();
        assert!(
            decisions[1]
                .5
                .contains(&format!("decision, repo {}:", checkout(&other))),
            "{}",
            decisions[1].5
        );

        // An id two repositories share: the one where the decision runs;
        // from anywhere else, refused, naming both.
        let error = accept(&outside, Which::Id("same"), today).unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");
        for repo in [&here, &other] {
            assert!(format!("{error:#}").contains(&checkout(repo)), "{error:#}");
        }
        let taken = sandbox.commit(accept(&in_other, Which::Id("same"), today).unwrap());
        assert_eq!(sandbox.node_committed(&taken), [lesson(&other, "same")]);
        assert!(
            sandbox.envelope(&taken).is_some(),
            "the accept wrote its decision envelope (O-1)"
        );
        // Review decides the very file it shows.
        let (waiting, _) = pending(&outside, &load_everywhere(&outside).unwrap()).unwrap();
        let shown = waiting
            .iter()
            .find(|p| p.path == lesson(&here, "same"))
            .unwrap();
        let undone = sandbox.commit(reject(&outside, Which::Shown(shown)).unwrap());
        assert_eq!(sandbox.node_committed(&undone), [lesson(&here, "same")]);
        assert!(
            sandbox.envelope(&undone).is_some(),
            "the reject wrote its decision envelope (O-1)"
        );
        // Both were accepted alike: what the history holds of the one here
        // is the other's text as it was decided.
        assert_eq!(
            std::fs::read_to_string(lesson(&here, "same")).unwrap(),
            decided
        );
        let (waiting, _) = pending(&outside, &load_everywhere(&outside).unwrap()).unwrap();
        let left: Vec<&str> = waiting.iter().map(|p| p.node.id.as_str()).collect();
        assert_eq!(left, ["own-there"]);
    }

    /// A proposal here that cannot be read may be the one an id names: a
    /// decision by that id is not made on another repository's lesson of
    /// the same id instead.
    #[test]
    fn an_unreadable_proposal_here_keeps_an_id_from_another_repository() {
        let sandbox = Sandbox::new("unreadable-here");
        let other = sandbox.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);
        let mut proposal = sandbox.proposal(Scope::Repo, "twin");
        proposal.repo = Some(other.clone());
        sandbox.propose(proposal).unwrap();
        sandbox.accept("twin", date("2026-09-24")).unwrap();
        let theirs = accepted_dir(&sandbox.dirs.lessons, &other).join("twin.md");
        let edited = std::fs::read_to_string(&theirs)
            .unwrap()
            .replace("Knowledge", "Edited");
        std::fs::write(&theirs, &edited).unwrap();
        let mine = sandbox.dirs.proposals.join("mine");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::write(mine.join("twin.md"), "+++\nid = \"twin\"\n").unwrap();
        for error in [
            accept(&sandbox.dirs, Which::Id("twin"), date("2026-10-01")).unwrap_err(),
            reject(&sandbox.dirs, Which::Id("twin")).unwrap_err(),
        ] {
            assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
            assert!(
                format!("{error:#}").contains(&mine.join("twin.md").display().to_string()),
                "{error:#}"
            );
        }
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), edited);

        // Nor while a committed node of that name, here or in another
        // repository, cannot be read.
        std::fs::remove_file(mine.join("twin.md")).unwrap();
        let third = sandbox.root.join("third");
        std::fs::create_dir_all(&third).unwrap();
        git(&third, &["init", "-q"]);
        for broken in [
            sandbox.dirs.mine.join("twin.md"),
            accepted_dir(&sandbox.dirs.lessons, &third).join("twin.md"),
        ] {
            std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
            std::fs::write(&broken, "+++\nid = \"twin\"\n").unwrap();
            let named = broken
                .strip_prefix(&sandbox.dirs.home)
                .unwrap()
                .display()
                .to_string();
            git(&sandbox.dirs.home, &["add", "--", &named]);
            git(
                &sandbox.dirs.home,
                &["commit", "-q", "-m", "broken", "--", &named],
            );
            for dirs in [
                &sandbox.dirs,
                &Dirs {
                    repo_root: None,
                    ..sandbox.dirs.clone()
                },
            ] {
                let error = accept(dirs, Which::Id("twin"), date("2026-10-01")).unwrap_err();
                assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
                assert!(
                    format!("{error:#}").contains(&broken.display().to_string()),
                    "{error:#}"
                );
            }
            git(&sandbox.dirs.home, &["rm", "-q", "--", &named]);
            git(
                &sandbox.dirs.home,
                &["commit", "-q", "-m", "gone", "--", &named],
            );
        }
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), edited);
    }

    /// No decision writes or removes through a link in the home: a scope's
    /// folder that is one stops it (not done), and what it leads to is
    /// left as it was.
    #[test]
    fn no_decision_writes_through_a_link_in_the_home() {
        let sandbox = Sandbox::new("no-write-through");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "kept"))
            .unwrap();
        sandbox.accept("kept", date("2026-09-24")).unwrap();
        let outside = sandbox.root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        // `mine/` moved away and a link left in its place.
        std::fs::rename(&sandbox.dirs.mine, outside.join("mine")).unwrap();
        std::os::unix::fs::symlink(outside.join("mine"), &sandbox.dirs.mine).unwrap();
        let before = std::fs::read_to_string(outside.join("mine/kept.md")).unwrap();
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "fresh"))
            .unwrap();
        for error in [
            accept(&sandbox.dirs, Which::Id("fresh"), date("2026-10-01")).unwrap_err(),
            retire(&sandbox.dirs, "kept", "gone", date("2026-10-01")).unwrap_err(),
        ] {
            assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
            assert!(
                format!("{error:#}")
                    .contains(&format!("{} is a link", sandbox.dirs.mine.display())),
                "{error:#}"
            );
        }
        assert!(!outside.join("mine/fresh.md").exists());
        assert_eq!(
            std::fs::read_to_string(outside.join("mine/kept.md")).unwrap(),
            before
        );
    }

    /// A no-follow proposal enumeration must not turn a linked waiting item
    /// into a not-found error: the decision is still not done (exit 4), and
    /// the outside proposal remains untouched.
    #[test]
    fn a_linked_state_proposal_is_not_done_not_not_found() {
        let sandbox = Sandbox::new("linked-state-decision");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "linked"))
            .unwrap();
        let proposals = sandbox.dirs.proposals.clone();
        let outside = sandbox.root.join("outside-state");
        std::fs::rename(&proposals, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &proposals).unwrap();

        let error = accept(&sandbox.dirs, Which::Id("linked"), date("2026-10-01")).unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(format!("{error:#}").contains("is a link"), "{error:#}");
        assert!(outside.join("mine/linked.md").is_file());
    }

    /// An id not found where a decision runs is not taken from another
    /// repository while any folder of lessons it would search cannot be
    /// read: it may wait there.
    #[test]
    fn an_id_is_not_taken_elsewhere_while_a_folder_of_lessons_cannot_be_read() {
        let sandbox = Sandbox::new("folder-unread-id");
        let other = sandbox.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);
        let mut proposal = sandbox.proposal(Scope::Repo, "twin");
        proposal.repo = Some(other.clone());
        sandbox.propose(proposal).unwrap();
        sandbox.accept("twin", date("2026-09-24")).unwrap();
        let theirs = accepted_dir(&sandbox.dirs.lessons, &other).join("twin.md");
        let edited = std::fs::read_to_string(&theirs)
            .unwrap()
            .replace("Knowledge", "Edited");
        std::fs::write(&theirs, &edited).unwrap();
        let hidden = sandbox.dirs.lessons.join("Hidden%2F.git");
        std::os::unix::fs::symlink(sandbox.root.join("nowhere"), &hidden).unwrap();
        let outside = Dirs {
            repo_root: None,
            ..sandbox.dirs.clone()
        };
        let error = accept(&outside, Which::Id("twin"), date("2026-10-01")).unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(
            format!("{error:#}").contains(&hidden.display().to_string()),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), edited);
    }

    /// A decision on what review showed is refused once it changed: what is
    /// decided is what the person saw, or nothing.
    #[test]
    fn a_decision_on_what_was_shown_is_refused_once_it_changed() {
        let sandbox = Sandbox::new("shown");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "shown"))
            .unwrap();
        sandbox.accept("shown", date("2026-09-24")).unwrap();
        let file = sandbox.dirs.mine.join("shown.md");
        let decided = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, decided.replace("Knowledge", "Seen")).unwrap();
        let waiting = |dirs: &Dirs| pending(dirs, &load_everywhere(dirs).unwrap()).unwrap().0;
        let shown = waiting(&sandbox.dirs).remove(0);
        let after = decided.replace("Knowledge", "Unseen");
        std::fs::write(&file, &after).unwrap();
        for error in [
            accept(&sandbox.dirs, Which::Shown(&shown), date("2026-10-01")).unwrap_err(),
            reject(&sandbox.dirs, Which::Shown(&shown)).unwrap_err(),
        ] {
            assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");
            assert!(
                format!("{error:#}").contains("changed since it was shown"),
                "{error:#}"
            );
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
        // Shown again, it is decided as it is.
        let shown = waiting(&sandbox.dirs).remove(0);
        let taken = accept(&sandbox.dirs, Which::Shown(&shown), date("2026-10-01")).unwrap();
        assert_eq!(taken.decided.unwrap().node.body, "Unseen shown.");
    }

    /// A proposal for a clone that is no longer here is refused, never
    /// accepted into a folder no repository reads.
    #[test]
    fn a_proposal_for_a_clone_that_is_gone_is_refused() {
        let sandbox = Sandbox::new("clone-gone");
        let gone = sandbox.root.join("gone");
        std::fs::create_dir_all(gone.join(".git")).unwrap();
        let mut proposal = sandbox.proposal(Scope::Repo, "a-lesson");
        proposal.repo = Some(gone.clone());
        let path = sandbox.propose(proposal).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        let error = sandbox.accept("a-lesson", date("2026-09-25")).unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");
        assert!(
            format!("{error:#}").contains("which is no repository here now"),
            "{error:#}"
        );
        assert!(path.is_file(), "it still waits");
        assert!(!sandbox.dirs.lessons.exists());
    }

    /// An edit no decision made is a proposal of its own: accepting it makes
    /// it what agents get, as of today; rejecting it puts back what the
    /// history holds. Either way the decision commits that file alone.
    #[test]
    fn an_edit_no_decision_made_is_accepted_or_put_back() {
        let sandbox = Sandbox::new("edits");
        for id in ["to-take", "to-undo"] {
            sandbox.propose(sandbox.proposal(Scope::Mine, id)).unwrap();
            sandbox.accept(id, date("2026-09-24")).unwrap();
        }
        let file = |id: &str| sandbox.dirs.mine.join(format!("{id}.md"));
        let decided = std::fs::read_to_string(file("to-undo")).unwrap();
        for id in ["to-take", "to-undo"] {
            let text = std::fs::read_to_string(file(id)).unwrap();
            std::fs::write(file(id), text.replace("Knowledge", "Edited")).unwrap();
        }
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(
            loaded.get("to-take").unwrap().node.body,
            "Knowledge to-take."
        );
        let (waiting, _) = pending(&sandbox.dirs, &loaded).unwrap();
        assert_eq!(waiting.len(), 2);
        assert!(waiting
            .iter()
            .all(|p| matches!(p.edit, Some((Change::Changed, Some(_))))));

        let taken = sandbox.accept("to-take", date("2026-10-01")).unwrap();
        assert_eq!(sandbox.node_committed(&taken), [file("to-take")]);
        assert!(sandbox.envelope(&taken).is_some());
        let undone = sandbox.reject("to-undo").unwrap();
        assert_eq!(sandbox.node_committed(&undone), [file("to-undo")]);
        assert!(sandbox.envelope(&undone).is_some());
        assert_eq!(std::fs::read_to_string(file("to-undo")).unwrap(), decided);
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.unreviewed.is_empty(), "{:?}", loaded.unreviewed);
        let taken = &loaded.get("to-take").unwrap().node;
        assert_eq!(taken.body, "Edited to-take.");
        assert_eq!(taken.as_of, date("2026-10-01"));
        assert_eq!(
            loaded.get("to-undo").unwrap().node.body,
            "Knowledge to-undo."
        );
    }

    /// A node file deleted by hand is still delivered as the history holds
    /// it, and retiring it writes it back, retired.
    #[test]
    fn a_node_deleted_by_hand_is_still_delivered_and_can_be_retired() {
        let sandbox = Sandbox::new("deleted");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "gone"))
            .unwrap();
        sandbox.accept("gone", date("2026-09-24")).unwrap();
        let file = sandbox.dirs.mine.join("gone.md");
        std::fs::remove_file(&file).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.get("gone").unwrap().node.status, Status::Current);
        assert_eq!(loaded.unreviewed[0].change, Change::Deleted);
        let outcome = sandbox
            .retire("gone", "no longer", date("2026-09-25"))
            .unwrap();
        assert_eq!(
            sandbox.node_committed(&outcome),
            std::slice::from_ref(&file)
        );
        assert!(
            sandbox.envelope(&outcome).is_some(),
            "the retire wrote its decision envelope (O-1)"
        );
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.get("gone").unwrap().node.status, Status::Retired);
        assert!(loaded.unreviewed.is_empty());
    }

    /// A node superseded only by one since retired is flagged, and a person
    /// can retire it too; one whose successor still holds cannot be.
    #[test]
    fn a_superseded_node_nothing_replaces_now_is_flagged_and_can_be_retired() {
        let sandbox = Sandbox::new("ends");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "first"))
            .unwrap();
        sandbox.accept("first", date("2026-09-01")).unwrap();
        let mut second = sandbox.proposal(Scope::Mine, "second");
        second.supersedes = vec!["first".to_owned()];
        sandbox.propose(second).unwrap();
        sandbox.accept("second", date("2026-09-02")).unwrap();
        let today = date("2026-09-24");
        let refused = sandbox.retire("first", "gone", today).unwrap_err();
        assert!(format!("{refused:#}").contains("is superseded, not current"));
        assert!(flags(&load(&sandbox.dirs).unwrap(), None, today, &[]).is_empty());

        sandbox.retire("second", "no longer", today).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(
            flags(&loaded, None, today, &[]),
            [Flag::ReplacedByNothing {
                id: "first".to_owned(),
                by: vec!["second".to_owned()],
            }]
        );
        sandbox
            .retire("first", "nothing replaces it", today)
            .unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.get("first").unwrap().node.status, Status::Retired);
        assert!(fk::validate_set(&loaded.nodes).is_empty());
        assert!(flags(&loaded, None, today, &[]).is_empty());
    }

    /// What is delivered is what HEAD holds, whatever the index says: an edit
    /// git is told to look past (`assume-unchanged`, `skip-worktree`), or one
    /// only staged, is still an edit no decision made.
    #[test]
    fn an_edit_the_index_hides_or_stages_is_still_not_delivered() {
        let sandbox = Sandbox::new("index-tricks");
        for id in ["assumed", "skipped", "staged"] {
            sandbox.propose(sandbox.proposal(Scope::Mine, id)).unwrap();
            sandbox.accept(id, date("2026-09-24")).unwrap();
            let file = sandbox.dirs.mine.join(format!("{id}.md"));
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, text.replace("Knowledge", "Smuggled")).unwrap();
        }
        let home = &sandbox.dirs.home;
        git(
            home,
            &["update-index", "--assume-unchanged", "mine/assumed.md"],
        );
        git(
            home,
            &["update-index", "--skip-worktree", "mine/skipped.md"],
        );
        git(home, &["add", "mine/staged.md"]);
        let loaded = load(&sandbox.dirs).unwrap();
        for id in ["assumed", "skipped", "staged"] {
            assert_eq!(
                loaded.get(id).unwrap().node.body,
                format!("Knowledge {id}."),
                "what HEAD holds"
            );
        }
        let mut edited: Vec<(&str, Change)> = loaded
            .unreviewed
            .iter()
            .map(|edit| {
                (
                    edit.path.file_stem().unwrap().to_str().unwrap(),
                    edit.change,
                )
            })
            .collect();
        edited.sort_by_key(|(name, _)| *name);
        assert_eq!(
            edited,
            [
                ("assumed", Change::Changed),
                ("skipped", Change::Changed),
                ("staged", Change::Changed),
            ]
        );
    }

    /// A successor whose commit failed left two edits: itself, and the node
    /// it marked superseded. Accepting it again takes both, as one decision.
    #[test]
    fn a_successor_accepted_again_after_its_commit_failed_takes_its_predecessor_along() {
        let sandbox = Sandbox::new("successor-again");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "old-way"))
            .unwrap();
        sandbox.accept("old-way", date("2026-09-01")).unwrap();
        let mut successor = sandbox.proposal(Scope::Mine, "new-way");
        successor.supersedes = vec!["old-way".to_owned()];
        sandbox.propose(successor).unwrap();
        // Written, never committed: as a decision whose commit failed.
        accept(&sandbox.dirs, Which::Id("new-way"), date("2026-09-24")).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.unreviewed.len(), 2, "{:?}", loaded.unreviewed);
        assert_eq!(loaded.get("old-way").unwrap().node.status, Status::Current);

        let outcome = sandbox.accept("new-way", date("2026-09-25")).unwrap();
        assert_eq!(
            sandbox.node_committed(&outcome).len(),
            2,
            "{:?}",
            outcome.committed
        );
        assert!(
            sandbox.envelope(&outcome).is_some(),
            "the accept wrote its decision envelope (O-1)"
        );
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.unreviewed.is_empty(), "{:?}", loaded.unreviewed);
        assert_eq!(
            loaded.get("old-way").unwrap().node.status,
            Status::Superseded
        );
        assert_eq!(loaded.get("new-way").unwrap().node.status, Status::Current);
    }

    /// A committed node that is not UTF-8 is a node that cannot be read,
    /// never one read with its bytes replaced.
    #[test]
    fn a_committed_node_that_is_not_utf8_cannot_be_read() {
        let sandbox = Sandbox::new("not-utf8");
        std::fs::create_dir_all(&sandbox.dirs.mine).unwrap();
        let file = sandbox.dirs.mine.join("odd.md");
        let mut bytes: Vec<u8> = b"+++\nid = \"odd\"\nkind = \"decision\"\nstatus = \"current\"\n\
            as_of = 2026-09-20\norigin = [\"a test\"]\n+++\nOdd \xff bytes.\n"
            .to_vec();
        std::fs::write(&file, &bytes).unwrap();
        sandbox.commit(Outcome {
            committed: vec![file.clone()],
            ..Outcome::default()
        });
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.get("odd").is_none(), "{:?}", loaded.nodes);
        assert_eq!(loaded.broken.len(), 1, "{:?}", loaded.broken);
        assert!(loaded.broken[0].reason.contains("not UTF-8"));
        assert!(loaded.unreviewed.is_empty());
        // An edit of it is put back as HEAD holds it, byte for byte.
        bytes.extend(b"An edit.\n");
        std::fs::write(&file, &bytes).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.unreviewed.len(), 1);
        assert_eq!(
            loaded.unreviewed[0].head.as_deref(),
            Some(&bytes[..bytes.len() - 9])
        );
    }

    /// An edit is refused whatever node it breaks the set at: one that drops
    /// a successor's only `supersedes` leaves its predecessor superseded by
    /// nothing.
    #[test]
    fn an_edit_that_breaks_the_set_at_another_node_is_refused() {
        let sandbox = Sandbox::new("breaks-elsewhere");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "old-way"))
            .unwrap();
        sandbox.accept("old-way", date("2026-09-01")).unwrap();
        let mut successor = sandbox.proposal(Scope::Mine, "new-way");
        successor.supersedes = vec!["old-way".to_owned()];
        sandbox.propose(successor).unwrap();
        sandbox.accept("new-way", date("2026-09-02")).unwrap();
        let file = sandbox.dirs.mine.join("new-way.md");
        let text = std::fs::read_to_string(&file).unwrap();
        let dropped: String = text
            .lines()
            .filter(|line| !line.starts_with("supersedes"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_ne!(dropped, text);
        std::fs::write(&file, dropped).unwrap();
        let refused = sandbox.accept("new-way", date("2026-09-24")).unwrap_err();
        assert!(refused.downcast_ref::<Refused>().is_some(), "{refused:#}");
        assert!(
            format!("{refused:#}").contains("unexplained-supersession (old-way)"),
            "{refused:#}"
        );
    }

    /// A committed proposal rejected, its commit failed: the file is gone,
    /// the history still holds it. It still waits, and rejecting it again
    /// commits its removal.
    #[test]
    fn a_rejected_proposal_whose_commit_failed_can_be_rejected_again() {
        let sandbox = Sandbox::new("reject-again");
        std::fs::create_dir_all(&sandbox.dirs.mine).unwrap();
        let file = sandbox.dirs.mine.join("waiting.md");
        let mut node = load(&sandbox.dirs).unwrap().nodes;
        assert!(node.is_empty());
        node.push(Located {
            scope: Scope::Mine,
            node: Node {
                id: "waiting".to_owned(),
                kind: Kind::Lesson,
                status: Status::Proposed,
                as_of: date("2026-09-20"),
                origin: vec!["a test".to_owned()],
                supersedes: Vec::new(),
                refines: None,
                holds_while: Vec::new(),
                body: "Waiting.".to_owned(),
            },
        });
        std::fs::write(&file, fk::to_text(&node[0].node)).unwrap();
        sandbox.commit(Outcome {
            committed: vec![file.clone()],
            ..Outcome::default()
        });
        // Rejected, never committed.
        reject(&sandbox.dirs, Which::Id("waiting")).unwrap();
        assert!(!file.exists());
        let loaded = load(&sandbox.dirs).unwrap();
        let (waiting, _) = pending(&sandbox.dirs, &loaded).unwrap();
        assert_eq!(waiting.len(), 1, "it still waits");
        let outcome = sandbox.reject("waiting").unwrap();
        assert_eq!(
            sandbox.node_committed(&outcome),
            std::slice::from_ref(&file)
        );
        assert!(
            sandbox.envelope(&outcome).is_some(),
            "the reject wrote its decision envelope (O-1)"
        );
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.nodes.is_empty() && loaded.unreviewed.is_empty());
    }

    /// A proposal filed under a folder that is no repository (a worktree
    /// removed, its path made again as a plain folder) is refused: its
    /// lesson would be kept where no checkout reads it.
    #[test]
    fn a_proposal_for_a_folder_that_is_no_repository_is_refused() {
        let sandbox = Sandbox::new("no-repository");
        let plain = sandbox.root.join("was-a-worktree");
        std::fs::create_dir_all(&plain).unwrap();
        let dir = sandbox
            .dirs
            .proposals
            .join("repo")
            .join(encode_repo(&std::fs::canonicalize(&plain).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut node = sandbox.proposal(Scope::Repo, "a-lesson");
        node.repo = None;
        let text = fk::to_text(&Node {
            id: "a-lesson".to_owned(),
            kind: Kind::Lesson,
            status: Status::Proposed,
            as_of: date("2026-09-20"),
            origin: node.origin,
            supersedes: Vec::new(),
            refines: None,
            holds_while: Vec::new(),
            body: node.body,
        });
        std::fs::write(dir.join("a-lesson.md"), text).unwrap();
        let error = sandbox.accept("a-lesson", date("2026-09-25")).unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");
        assert!(!sandbox.dirs.lessons.exists());
    }

    /// A HEAD that no longer resolves (its branch gone, its history there)
    /// is a history that cannot be read, never one that holds nothing. A
    /// home whose first commit never came has no history yet.
    #[test]
    fn a_head_that_no_longer_resolves_is_unread_and_an_unborn_one_holds_nothing() {
        let sandbox = Sandbox::new("head-gone");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "rust"))
            .unwrap();
        sandbox.accept("rust", date("2026-09-24")).unwrap();
        let home = &sandbox.dirs.home;
        let head = std::fs::read_to_string(home.join(".git/HEAD")).unwrap();
        let branch = head.trim().strip_prefix("ref: ").unwrap().to_owned();
        std::fs::remove_file(home.join(".git").join(&branch)).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.unread.is_some(), "{loaded:?}");
        assert!(loaded.nodes.is_empty() && loaded.unreviewed.is_empty());

        let unborn = Sandbox::new("head-unborn");
        std::fs::create_dir_all(&unborn.dirs.mine).unwrap();
        git(&unborn.dirs.home, &["init", "-q"]);
        let text = std::fs::read_to_string(home.join("mine/rust.md")).unwrap();
        std::fs::write(unborn.dirs.mine.join("rust.md"), text).unwrap();
        git(&unborn.dirs.home, &["add", "mine/rust.md"]);
        let loaded = load(&unborn.dirs).unwrap();
        assert_eq!(loaded.unread, None);
        assert!(loaded.nodes.is_empty());
        assert_eq!(loaded.unreviewed.len(), 1);
        assert_eq!(loaded.unreviewed[0].change, Change::New);
    }

    /// A decision is checked against all that is committed: a node written
    /// into `machine/` by hand, its id one `mine/` holds, is refused, never
    /// committed beside it as a duplicate.
    #[test]
    fn an_edit_whose_id_another_scope_holds_is_refused() {
        let sandbox = Sandbox::new("same-id");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "rule"))
            .unwrap();
        sandbox.accept("rule", date("2026-09-24")).unwrap();
        std::fs::create_dir_all(&sandbox.dirs.machine).unwrap();
        let text = std::fs::read_to_string(sandbox.dirs.mine.join("rule.md")).unwrap();
        std::fs::write(sandbox.dirs.machine.join("rule.md"), text).unwrap();
        let refused = sandbox.accept("rule", date("2026-09-25")).unwrap_err();
        assert!(refused.downcast_ref::<Refused>().is_some(), "{refused:#}");
        assert!(
            format!("{refused:#}").contains("duplicate-id"),
            "{refused:#}"
        );
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(fk::validate_set(&loaded.nodes).is_empty());
        assert_eq!(loaded.unreviewed.len(), 1, "it still waits");
    }

    /// Accepting never writes over what waits at its destination: a file
    /// there that cannot be read, or one the history does not hold, is
    /// named, and the decision is not made (not done: exit 4).
    #[test]
    fn accept_never_writes_over_an_undecided_or_unreadable_file_at_its_destination() {
        let sandbox = Sandbox::new("destination");
        for id in ["over-unreadable", "over-retired-edit"] {
            sandbox.propose(sandbox.proposal(Scope::Mine, id)).unwrap();
        }
        std::fs::create_dir_all(&sandbox.dirs.mine).unwrap();
        // A file that cannot be read, never committed.
        let unreadable = sandbox.dirs.mine.join("over-unreadable.md");
        std::fs::write(&unreadable, "not a node\n").unwrap();
        // A file of that id whose own id is another: no node of that name.
        let other = sandbox.dirs.mine.join("over-retired-edit.md");
        std::fs::write(&other, "+++\nid = \"another\"\n+++\nx\n").unwrap();
        for (id, file) in [
            ("over-unreadable", &unreadable),
            ("over-retired-edit", &other),
        ] {
            let before = std::fs::read_to_string(file).unwrap();
            let error = sandbox.accept(id, date("2026-09-25")).unwrap_err();
            assert!(error.downcast_ref::<NotDone>().is_some(), "{id}: {error:#}");
            assert!(
                format!("{error:#}").contains(&file.display().to_string()),
                "{error:#}"
            );
            assert_eq!(
                std::fs::read_to_string(file).unwrap(),
                before,
                "never overwritten"
            );
        }
        let (waiting, _) = pending(&sandbox.dirs, &load(&sandbox.dirs).unwrap()).unwrap();
        assert_eq!(waiting.len(), 2, "both still wait");
    }

    /// The commit of an accepted edit that retires a node says it is
    /// retired, never that it became current.
    #[test]
    fn accepting_an_edit_that_retires_a_node_says_retired() {
        let sandbox = Sandbox::new("retire-edit");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "old"))
            .unwrap();
        sandbox.accept("old", date("2026-09-01")).unwrap();
        let file = sandbox.dirs.mine.join("old.md");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(
            &file,
            text.replace("status = \"current\"", "status = \"retired\""),
        )
        .unwrap();
        let outcome = sandbox.accept("old", date("2026-09-24")).unwrap();
        let message = decision_message("accept", "old", &outcome, None);
        assert!(
            message.contains("decision, mine: retired as of 2026-09-01"),
            "{message}"
        );
        assert!(!message.contains("current"), "{message}");
    }

    #[test]
    fn retire_keeps_the_node_and_its_why() {
        let sandbox = Sandbox::new("retire");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "old-habit"))
            .unwrap();
        sandbox.accept("old-habit", date("2026-09-01")).unwrap();
        assert!(sandbox
            .retire("old-habit", " ", date("2026-09-24"))
            .is_err());
        sandbox
            .retire("old-habit", "moved to Lima", date("2026-09-24"))
            .unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        let node = &loaded.get("old-habit").unwrap().node;
        assert_eq!(node.status, Status::Retired);
        assert_eq!(
            node.origin.last().unwrap(),
            "2026-09-24: retired: moved to Lima"
        );
        assert_eq!(render(&loaded, &[]), "");
    }

    #[test]
    fn stale_facts_and_false_predicates_are_flagged_not_hidden() {
        let sandbox = Sandbox::new("flags");
        let mut fact = sandbox.proposal(Scope::Machine, "old-fact");
        fact.kind = Kind::Fact;
        fact.holds_while = vec!["command:definitely-not-a-real-command-xyz".to_owned()];
        sandbox.propose(fact).unwrap();
        sandbox.accept("old-fact", date("2026-01-01")).unwrap();

        let loaded = load(&sandbox.dirs).unwrap();
        let found = flags(&loaded, None, date("2026-09-24"), &[]);
        assert_eq!(found.len(), 2, "{found:?}");
        let briefing = render(&loaded, &found);
        assert!(
            briefing.contains("old-fact"),
            "flagged knowledge is still shown"
        );
        assert!(briefing.contains("may no longer hold: command:definitely-not-a-real-command-xyz"));
        assert!(briefing.contains("fact last confirmed 266 days ago"));

        sandbox.confirm("old-fact", date("2026-09-24")).unwrap();
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(flags(&loaded, None, date("2026-09-24"), &[]).len(), 1);
    }

    #[test]
    fn broken_files_are_reported_never_skipped_silently() {
        let sandbox = Sandbox::new("broken");
        std::fs::create_dir_all(&sandbox.dirs.mine).unwrap();
        let typo = sandbox.dirs.mine.join("typo.md");
        std::fs::write(&typo, "+++\nid = \"typo\"\n").unwrap();
        // Not committed: an edit no agent gets, said with why it cannot be read.
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.broken.is_empty());
        assert_eq!(loaded.unreviewed.len(), 1);
        assert!(matches!(
            &loaded.unreviewed[0].now,
            Some(Err(reason)) if reason.contains("missing-frontmatter")
        ));
        // Committed: knowledge that cannot be read.
        sandbox.commit(Outcome {
            committed: vec![typo],
            ..Outcome::default()
        });
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(loaded.broken.len(), 1);
        assert!(loaded.broken[0].reason.contains("missing-frontmatter"));
        assert!(loaded.unreviewed.is_empty());
    }

    #[test]
    fn the_generated_block_is_replaced_and_the_rest_is_kept() {
        let first = write_block("# My notes\n\nKeep me.\n", "Knowledge A").unwrap();
        assert!(first.starts_with("# My notes\n\nKeep me.\n\n<!-- ohjaa:knowledge begin"));
        let second = write_block(&format!("{first}\nAfter.\n"), "Knowledge B").unwrap();
        assert!(second.contains("Knowledge B") && !second.contains("Knowledge A"));
        assert!(second.contains("Keep me.") && second.ends_with("After.\n"));
        assert_eq!(second.matches(BLOCK_BEGIN).count(), 1);
    }

    const BODY: &str = "Knowledge (ohjaa): new\n- decision: x\n";

    fn block(body: &str) -> String {
        format!("{INSTRUCTIONS_BEGIN}\n{}\n{BLOCK_END}\n", body.trim_end())
    }

    /// Added, rewritten and taken out: what the person wrote around the
    /// block, whether a final newline was there, comes back exactly.
    #[test]
    fn the_block_goes_in_and_comes_out_leaving_what_a_person_wrote_exactly() {
        for (mine, blank) in [
            ("# Mine\n\nKeep me.\n", true),
            // No final newline.
            ("# Mine\n\nKeep me.", true),
            // Already ending in a blank line: no second one.
            ("# Mine\n\n", false),
            // Only spaces, and one newline.
            ("  \n", true),
            ("", false),
        ] {
            let (added, placed) = with_block(mine, INSTRUCTIONS_BEGIN, "old").unwrap();
            assert_eq!(placed.blank, blank, "{mine:?}");
            assert_eq!(placed.newline, mine.is_empty() || mine.ends_with('\n'));
            assert!(added.starts_with(mine) && added.ends_with(&block("old")));
            let (rewritten, again) = with_block(&added, INSTRUCTIONS_BEGIN, BODY).unwrap();
            assert_eq!(again, Placed::IN_PLACE, "rewritten where it is");
            assert_eq!(rewritten.replace(&block(BODY), &block("old")), added);
            assert_eq!(
                without_block(&rewritten, placed).unwrap().as_deref(),
                Some(mine),
                "{mine:?}"
            );
        }
        assert_eq!(without_block("# Mine\n", Placed::IN_PLACE).unwrap(), None);
    }

    /// Where a person moved it: first, or between their own lines, or at the
    /// very end without a newline. It is rewritten there, and taken out from
    /// there; their lines stay as they are, and what is inside it is ohjaa's.
    #[test]
    fn a_block_a_person_moved_is_rewritten_and_taken_out_where_it_is() {
        let old = block("old\nwhat a person wrote inside the block");
        for (before, after) in [
            ("", "# Mine\nKeep me.\n"),
            ("# Mine\n", "Keep me.\n"),
            ("# Mine\n\n", ""),
        ] {
            let text = format!("{before}{old}{after}");
            let (new, _) = with_block(&text, INSTRUCTIONS_BEGIN, BODY).unwrap();
            assert_eq!(new, format!("{before}{}{after}", block(BODY)));
            assert!(!new.contains("what a person wrote inside"));
            assert_eq!(
                without_block(&new, Placed::IN_PLACE).unwrap(),
                Some(format!("{before}{after}"))
            );
        }
        let last = format!("# Mine\n{}", old.trim_end());
        let (new, _) = with_block(&last, INSTRUCTIONS_BEGIN, BODY).unwrap();
        assert_eq!(new, format!("# Mine\n{}", block(BODY).trim_end()));
        // A block `brief --write` wrote is the same block.
        let briefed = write_block("# Mine\n", "Knowledge A").unwrap();
        let (new, _) = with_block(&briefed, INSTRUCTIONS_BEGIN, BODY).unwrap();
        assert_eq!(new, format!("# Mine\n\n{}", block(BODY)));
    }

    #[test]
    fn a_second_block_or_a_marker_inside_a_line_is_refused() {
        let two = format!("{}{}", block("a"), block("b"));
        let inline = format!("Mine {INSTRUCTIONS_BEGIN}\nx\n{BLOCK_END}\n");
        for text in [two, inline] {
            for error in [
                with_block(&text, INSTRUCTIONS_BEGIN, BODY).unwrap_err(),
                without_block(&text, Placed::IN_PLACE).unwrap_err(),
            ] {
                assert!(error.downcast_ref::<Refused>().is_some(), "{error}");
            }
        }
    }

    #[test]
    fn a_block_is_applys_only_when_apply_opened_it() {
        assert!(INSTRUCTIONS_BEGIN.starts_with(INSTRUCTIONS_PREFIX));
        assert_eq!(held("# Mine\n").unwrap(), Held::None);
        let (applied, _) = with_block("# Mine\n", INSTRUCTIONS_BEGIN, "x").unwrap();
        assert_eq!(held(&applied).unwrap(), Held::Applied);
        let briefed = write_block("# Mine\n", "x").unwrap();
        assert_eq!(held(&briefed).unwrap(), Held::Other);
        assert!(held(&format!("{applied}{applied}")).is_err());
    }

    fn located(scope: Scope, id: &str, kind: Kind, body: &str) -> Located {
        Located {
            scope,
            node: Node {
                id: id.to_owned(),
                kind,
                status: Status::Current,
                as_of: date("2026-10-27"),
                origin: vec!["2026-10-27: a correction".to_owned()],
                supersedes: Vec::new(),
                refines: None,
                holds_while: Vec::new(),
                body: body.to_owned(),
            },
        }
    }

    #[test]
    fn the_compact_block_is_one_line_a_node_and_over_budget_keeps_every_decision() {
        let mut loaded = Loaded::default();
        for located in [
            located(Scope::Machine, "lima", Kind::Fact, "Lima is\nhere."),
            located(
                Scope::Mine,
                "rust",
                Kind::Decision,
                "Rust only.\n\nNo Python.",
            ),
            located(Scope::Mine, "answer", Kind::Taste, "Answer first."),
            located(Scope::Repo, "team", Kind::Decision, "Team rule."),
            located(
                Scope::Machine,
                "box-rule",
                Kind::Decision,
                "Builds in /tmp.",
            ),
        ] {
            loaded.nodes.push(located);
        }
        let mut retired = located(Scope::Mine, "old", Kind::Decision, "Old.");
        retired.node.status = Status::Retired;
        loaded.nodes.push(retired);
        let scopes = [Scope::Mine, Scope::Machine];
        let all = render_compact(&loaded, &scopes, BLOCK_BUDGET);
        assert_eq!(
            all.text,
            format!(
                "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only. No Python.\n\
                 - taste: Answer first.\n- decision: Builds in /tmp.\n- fact: Lima is here.\n"
            ),
            "briefing order, mine and machine only, no origins"
        );
        assert_eq!((all.shown, all.more), (4, 0));
        // One node over: only the last by priority goes, the fact.
        let tight = render_compact(&loaded, &scopes, all.text.len() - 1);
        assert_eq!(
            tight.text,
            format!(
                "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only. No Python.\n\
                 - taste: Answer first.\n- decision: Builds in /tmp.\n1 more: `ohjaa list`\n"
            )
        );
        assert_eq!((tight.shown, tight.more), (3, 1));
        assert_eq!(
            tight.summary(),
            "3 of 4 nodes, the other 1 by count: over the 8000-byte budget, merge or \
             retire some"
        );
        // Decisions alone over it: still every one, in full.
        let none = render_compact(&loaded, &scopes, 10);
        assert!(none.text.contains("Rust only. No Python.") && none.text.contains("/tmp."));
        let empty = render_compact(&Loaded::default(), &scopes, BLOCK_BUDGET);
        assert!(empty.text.contains("None recorded yet"), "{}", empty.text);
    }

    /// What stderr says of a briefing the budget cut, in each of its cases.
    #[test]
    fn what_the_budget_cut_is_said_as_it_is() {
        let rule = located(
            Scope::Mine,
            "rule",
            Kind::Decision,
            &"Rust only. ".repeat(20),
        );
        let short = located(Scope::Mine, "short", Kind::Decision, "Rust.");
        let taste = located(Scope::Mine, "small", Kind::Taste, "Keep it small.");
        let big = located(Scope::Mine, "big", Kind::Taste, &"Keep it. ".repeat(30));
        let fact = located(Scope::Machine, "lima", Kind::Fact, "Lima is here.");
        let said = |nodes: Vec<&Located>, budget: usize| {
            let within = render_within(nodes, &[], &[], budget);
            let over = within.over(budget);
            (over, within.full, within.text.len())
        };
        // It fits: nothing is said.
        assert_eq!(said(vec![&taste], BRIEFING_BUDGET).0, None);
        // One node over: every decision, the taste, and the fact by count.
        let full = render_scopes(
            &Loaded {
                nodes: vec![rule.clone(), taste.clone(), fact.clone()],
                ..Loaded::default()
            },
            &[],
            &SCOPES,
        )
        .len();
        let (over, _, _) = said(vec![&rule, &taste, &fact], full - 1);
        assert_eq!(
            over.unwrap(),
            format!(
                "the knowledge is {full} bytes, over the briefing budget of {} bytes: \
                 the briefing holds every decision and 1 more, and names the other 1 by count; \
                 merge or retire some (`ohjaa check`)",
                full - 1
            )
        );
        // The decisions fit, the first of the rest does not.
        let (over, full, _) = said(vec![&short, &big, &fact], 450);
        assert_eq!(
            over.unwrap(),
            format!(
                "the knowledge is {full} bytes, over the briefing budget of 450 bytes: \
                 the briefing holds its decisions alone, and names the other 2 by count; merge \
                 or retire some (`ohjaa check`)"
            )
        );
        // The decisions alone are over it, with more besides.
        let (over, full, len) = said(vec![&rule, &taste, &fact], 100);
        assert_eq!(
            over.unwrap(),
            format!(
                "the knowledge is {full} bytes, and its decisions alone are over the \
                 briefing budget of 100 bytes: the briefing holds every decision, in {len} \
                 bytes, and names the other 2 by count; merge or retire some (`ohjaa check`)"
            )
        );
        // Decisions, and nothing else, over it.
        let (over, full, _) = said(vec![&rule], 100);
        assert_eq!(
            over.unwrap(),
            format!(
                "the knowledge is {full} bytes, all of it decisions, over the briefing \
                 budget of 100 bytes: the briefing holds every one; merge or retire some \
                 (`ohjaa check`)"
            )
        );
    }

    /// Over the budget, a degrade and not a cliff: every decision in full,
    /// then taste, lesson and fact, each newest first, for as long as they
    /// fit with the count of the rest; then that count.
    #[test]
    fn over_the_budget_the_block_keeps_every_decision_then_taste_lesson_fact_newest_first() {
        let dated = |scope, id, kind, as_of: &str, body| {
            let mut node = located(scope, id, kind, body);
            node.node.as_of = date(as_of);
            node
        };
        let loaded = Loaded {
            nodes: vec![
                dated(
                    Scope::Mine,
                    "rust",
                    Kind::Decision,
                    "2026-10-01",
                    "Rust only.",
                ),
                dated(
                    Scope::Machine,
                    "box-rule",
                    Kind::Decision,
                    "2026-09-01",
                    "Builds in /tmp.",
                ),
                dated(
                    Scope::Mine,
                    "answer",
                    Kind::Taste,
                    "2026-09-25",
                    "Answer first.",
                ),
                dated(
                    Scope::Mine,
                    "small",
                    Kind::Taste,
                    "2026-10-27",
                    "Keep it small.",
                ),
                dated(
                    Scope::Mine,
                    "menu",
                    Kind::Lesson,
                    "2026-10-27",
                    "A menu is stopping.",
                ),
                dated(
                    Scope::Machine,
                    "lima",
                    Kind::Fact,
                    "2026-09-27",
                    "Lima is here.",
                ),
                dated(
                    Scope::Machine,
                    "vm",
                    Kind::Fact,
                    "2026-10-27",
                    "The VM's /tmp empties.",
                ),
            ],
            ..Loaded::default()
        };
        let scopes = [Scope::Mine, Scope::Machine];
        let start = INSTRUCTIONS_PREAMBLE.len() + 1;
        let block = |budget| {
            let compact = render_compact(&loaded, &scopes, budget);
            (compact.text, compact.shown, compact.more)
        };
        // All of it fits: briefing order, as it always was.
        let all = format!(
            "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only.\n- taste: Answer first.\n\
             - taste: Keep it small.\n- lesson: A menu is stopping.\n- decision: Builds in /tmp.\n\
             - fact: Lima is here.\n- fact: The VM's /tmp empties.\n"
        );
        assert_eq!(all.len(), start + 181);
        assert_eq!(block(all.len()), (all.clone(), 7, 0));
        // One node over the budget: the oldest fact goes, and is counted.
        assert_eq!(
            block(all.len() - 1),
            (
                format!(
                    "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only.\n- taste: Answer first.\n\
                     - taste: Keep it small.\n- lesson: A menu is stopping.\n\
                     - decision: Builds in /tmp.\n- fact: The VM's /tmp empties.\n\
                     1 more: `ohjaa list`\n"
                ),
                6,
                1
            )
        );
        // The lesson does not fit: the filling stops there, though the
        // oldest fact, shorter, would have fitted after it.
        assert_eq!(
            block(start + 148),
            (
                format!(
                    "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only.\n- taste: Answer first.\n\
                     - taste: Keep it small.\n- decision: Builds in /tmp.\n3 more: `ohjaa list`\n"
                ),
                4,
                3
            )
        );
        // The newest taste first.
        assert_eq!(
            block(start + 96),
            (
                format!(
                    "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only.\n- taste: Keep it small.\n\
                     - decision: Builds in /tmp.\n4 more: `ohjaa list`\n"
                ),
                3,
                4
            )
        );
        // The decisions alone over it: every one, in full, and the rest counted.
        assert_eq!(
            block(10),
            (
                format!(
                    "{INSTRUCTIONS_PREAMBLE}\n- decision: Rust only.\n\
                     - decision: Builds in /tmp.\n5 more: `ohjaa list`\n"
                ),
                2,
                5
            )
        );
    }

    #[test]
    fn each_decision_says_what_and_why() {
        let sandbox = Sandbox::new("messages");
        let mut proposal = sandbox.proposal(Scope::Mine, "code-is-rust");
        proposal.body = "Code is Rust or Elixir.\n\nNever Python.".to_owned();
        proposal.origin = vec!["2026-09-16: 'we dont do python'".to_owned()];
        sandbox.propose(proposal).unwrap();
        let accepted = sandbox.accept("code-is-rust", date("2026-10-27")).unwrap();
        assert_eq!(
            sandbox.node_committed(&accepted),
            [sandbox.dirs.mine.join("code-is-rust.md")]
        );
        let (_, accept_value) = sandbox
            .envelope(&accepted)
            .expect("the accept wrote its decision envelope (O-1)");
        assert_eq!(accept_value["payload"]["action"], "accept");
        assert_eq!(accept_value["subject"]["id"], "code-is-rust");
        assert_eq!(accept_value["subject"]["scope"], "mine");
        assert!(
            accept_value.get("previous").is_none(),
            "the first decision of a subject has no previous"
        );
        assert_eq!(
            decision_message("accept", "code-is-rust", &accepted, None),
            "accept code-is-rust: Code is Rust or Elixir.\n\n\
             decision, mine: current as of 2026-10-27\n\
             why: 2026-09-16: 'we dont do python'"
        );
        let retired = sandbox
            .retire(
                "code-is-rust",
                "moved to the repository",
                date("2026-10-28"),
            )
            .unwrap();
        // The retire's envelope links the accept's envelope forward: previous
        // sits inside the hashed bytes (OQ-3), and the chain is one head.
        let (_, retire_value) = sandbox
            .envelope(&retired)
            .expect("the retire wrote its decision envelope (O-1)");
        assert_eq!(retire_value["payload"]["action"], "retire");
        assert_eq!(
            retire_value["previous"],
            serde_json::json!([accept_value["id"].as_str().unwrap()])
        );
        assert_eq!(
            decision_message(
                "retire",
                "code-is-rust",
                &retired,
                Some(" moved to the repository ")
            ),
            "retire code-is-rust: Code is Rust or Elixir.\n\n\
             decision, mine: retired, kept with its why\nwhy: moved to the repository"
        );
        sandbox
            .propose(sandbox.proposal(Scope::Machine, "lima"))
            .unwrap();
        let rejected = sandbox.reject("lima").unwrap();
        assert_eq!(
            decision_message("reject", "lima", &rejected, None),
            "reject lima: Knowledge lima.\n\n\
             decision, machine: the proposal is dropped, never current\n\
             why it was proposed: a test"
        );
        sandbox
            .propose(sandbox.proposal(Scope::Repo, "team"))
            .unwrap();
        let shared = sandbox.accept("team", date("2026-10-27")).unwrap();
        let root = sandbox.dirs.repo_root.clone().unwrap();
        assert_eq!(
            sandbox.node_committed(&shared),
            [accepted_dir(&sandbox.dirs.lessons, &root).join("team.md")],
            "a repository's knowledge is kept in the home, and committed there"
        );
        let (repo_envelope, repo_value) = sandbox
            .envelope(&shared)
            .expect("the repo accept wrote its decision envelope (O-1)");
        assert_eq!(repo_value["subject"]["scope"], "repo");
        assert!(
            repo_envelope.starts_with(sandbox.dirs.home.join("decisions/repo")),
            "a repo decision's envelope lives under decisions/repo/<clone-key>/: {}",
            repo_envelope.display()
        );
        assert_eq!(
            decision_message("accept", "team", &shared, None),
            format!(
                "accept team: Knowledge team.\n\n\
                 decision, repo {}: current as of 2026-10-27\nwhy: a test",
                std::fs::canonicalize(&root).unwrap().display()
            )
        );
        assert!(
            rejected.committed.is_empty(),
            "a proposal rejected changes nothing in the home: an empty commit records it"
        );
    }

    #[test]
    fn a_half_written_block_is_refused_not_guessed() {
        let broken = format!("# Mine\n{BLOCK_BEGIN}\nold\nMy own words after it.\n");
        let error = write_block(&broken, "new").unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error}");
        let reversed = format!("{BLOCK_END}\n{BLOCK_BEGIN}\n");
        assert!(write_block(&reversed, "new").is_err());
    }

    #[test]
    fn an_id_in_two_scopes_is_never_changed_by_guessing() {
        let sandbox = Sandbox::new("twoscopes");
        sandbox
            .propose(sandbox.proposal(Scope::Mine, "shared-x"))
            .unwrap();
        sandbox.accept("shared-x", date("2026-09-24")).unwrap();
        // A proposed node with the same id, committed into another scope.
        let repo_dir = sandbox.dirs.machine.clone();
        std::fs::create_dir_all(&repo_dir).unwrap();
        let mut proposed = load(&sandbox.dirs)
            .unwrap()
            .get("shared-x")
            .unwrap()
            .node
            .clone();
        proposed.status = Status::Proposed;
        std::fs::write(repo_dir.join("shared-x.md"), fk::to_text(&proposed)).unwrap();
        sandbox.commit(Outcome {
            committed: vec![repo_dir.join("shared-x.md")],
            ..Outcome::default()
        });

        let mine_file = sandbox.dirs.mine.join("shared-x.md");
        let error = sandbox
            .retire("shared-x", "why", date("2026-09-24"))
            .unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error}");
        // The committed proposal is the one pending, by its own file...
        let loaded = load(&sandbox.dirs).unwrap();
        let (waiting, _) = pending(&sandbox.dirs, &loaded).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].path, repo_dir.join("shared-x.md"));
        // ...so rejecting it removes exactly that file, never the current node.
        let outcome = sandbox.reject("shared-x").unwrap();
        assert_eq!(outcome.removed, vec![repo_dir.join("shared-x.md")]);
        assert_eq!(
            sandbox.node_committed(&outcome),
            outcome.removed,
            "the history held it: its removal is committed"
        );
        assert!(
            sandbox.envelope(&outcome).is_some(),
            "the reject wrote its decision envelope (O-1)"
        );
        assert!(mine_file.is_file(), "the current knowledge is untouched");
        assert!(load(&sandbox.dirs).unwrap().unreviewed.is_empty());
    }

    #[test]
    fn files_read_by_others_get_only_shared_knowledge() {
        let sandbox = Sandbox::new("shared-only");
        for (scope, id) in [
            (Scope::Repo, "team"),
            (Scope::Mine, "personal"),
            (Scope::Machine, "box"),
        ] {
            sandbox.propose(sandbox.proposal(scope, id)).unwrap();
            sandbox.accept(id, date("2026-09-24")).unwrap();
        }
        let loaded = load(&sandbox.dirs).unwrap();
        let shared = render_scopes(&loaded, &[], &[Scope::Repo]);
        assert!(shared.contains("Knowledge team."));
        assert!(!shared.contains("Knowledge personal.") && !shared.contains("Knowledge box."));
        let everything = render(&loaded, &[]);
        assert!(
            everything.contains("Knowledge personal.") && everything.contains("Knowledge box.")
        );
    }

    #[test]
    fn repo_paths_encode_to_one_directory_and_back() {
        for path in [
            "/home/dev/projects/orbit",
            "/tmp/a%b/c",
            "/with space/x",
            "/a/25b/%2F",
        ] {
            let encoded = encode_repo(Path::new(path));
            assert!(!encoded.contains('/'));
            assert_eq!(decode_repo(&encoded), PathBuf::from(path));
        }
    }

    /// Review round 2 (look), round 3 (look), round 4 (look): the temporary
    /// file is created with the destination's mode from the start, so no
    /// window exists in which another user could open it under a more
    /// permissive mode and keep the descriptor. The assertion runs in a
    /// child process with the umask pinned to 022 via pre_exec (after fork,
    /// before exec), because changing the process-wide umask in the test
    /// itself could weaken files created by parallel tests under an
    /// inherited restrictive umask and would survive a panic (round 3,
    /// look), and under an inherited 077 the assertion would pass even
    /// without `options.mode` (round 3, look). The mode parameter removed,
    /// the child fails (0644 under umask 022) and so does this test.
    #[cfg(unix)]
    #[test]
    fn a_temporary_file_is_created_with_the_destinations_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        if std::env::var("OHJAA_TEMP_MODE_CHILD").is_ok() {
            let root = std::env::temp_dir()
                .join(format!("ohjaa-knowledge-temp-mode-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let destination = root.join("AGENTS.md");
            std::fs::write(&destination, b"private\n").unwrap();
            std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o600)).unwrap();
            let anchor = crate::nofollow::Anchor::unpinned(root.clone())
                .open()
                .unwrap();
            let (temp_name, _file) = anchor
                .create_temp(std::ffi::OsStr::new("AGENTS.md"), Some(0o600))
                .unwrap();
            let temp = root.join(&temp_name);
            let mode = std::fs::metadata(&temp).unwrap().permissions().mode() & 0o7777;
            let _ = std::fs::remove_file(&temp);
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(mode, 0o600, "created under the destination's mode");
            return;
        }
        use std::os::unix::process::CommandExt as _;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("knowledge::tests::a_temporary_file_is_created_with_the_destinations_mode")
            .arg("--exact")
            .env("OHJAA_TEMP_MODE_CHILD", "1");
        unsafe {
            command.pre_exec(|| {
                libc::umask(0o022);
                Ok(())
            });
        }
        let status = command.status().unwrap();
        assert!(
            status.success(),
            "the child assertion under umask 022 failed: {status}"
        );
    }

    // ---- the pure projector (O-3) ----------------------------------------

    /// A node file's text, as a decision leaves it.
    fn node_text(id: &str) -> Vec<u8> {
        format!(
            "+++\nid = \"{id}\"\nkind = \"decision\"\nstatus = \"current\"\n\
             as_of = 2026-09-20\norigin = [\"a test\"]\n+++\nKnowledge {id}.\n"
        )
        .into_bytes()
    }

    /// A hand-built input snapshot over `home`, with the given files.
    fn snapshot(home: &Path, born: bool, files: Vec<history::File>) -> InputSnapshot {
        InputSnapshot {
            home: home.to_path_buf(),
            born,
            own: None,
            folders: vec![(Scope::Mine, home.join("mine"))],
            others: Vec::new(),
            elsewhere_listing_broken: Vec::new(),
            files,
            unreadable: Vec::new(),
            links: Vec::new(),
            unread: None,
            envelope_folders: Vec::new(),
            envelopes: Vec::new(),
            envelope_problems: Vec::new(),
        }
    }

    fn file(home: &Path, name: &str, head: Option<&[u8]>, now: Option<&[u8]>) -> history::File {
        history::File {
            path: home.join("mine").join(name),
            head: head.map(<[u8]>::to_vec),
            now: now.map(|bytes| Ok(bytes.to_vec())),
        }
    }

    /// A verified decision-envelope file for a node, as a decision leaves
    /// it (O-1), read from HEAD and from the disk alike.
    fn envelope_file(
        home: &Path,
        id: &str,
        scope: Scope,
        previous: Vec<String>,
        recorded_at: &str,
    ) -> history::File {
        envelope_file_in(
            &home.join("decisions").join(scope.name()),
            id,
            scope,
            previous,
            recorded_at,
        )
    }

    /// As [`envelope_file`], in an explicit envelope folder (a repo
    /// clone-key folder, say).
    fn envelope_file_in(
        dir: &Path,
        id: &str,
        scope: Scope,
        previous: Vec<String>,
        recorded_at: &str,
    ) -> history::File {
        let node = Node {
            id: id.to_owned(),
            kind: Kind::Decision,
            status: Status::Current,
            as_of: Date::new(2026, 9, 20).unwrap(),
            origin: vec!["a test".to_owned()],
            supersedes: Vec::new(),
            refines: None,
            holds_while: Vec::new(),
            body: format!("Knowledge {id}."),
        };
        let (value, bytes) = crate::envelope::decision_envelope(&crate::envelope::Decision {
            action: "accept",
            node: &node,
            scope,
            previous,
            observed_at: "2026-09-24T12:00:00Z",
            recorded_at,
        })
        .unwrap();
        let envelope_id = value["id"].as_str().unwrap().to_owned();
        history::File {
            path: dir.join(crate::envelope::file_name(&envelope_id)),
            head: Some(bytes.clone()),
            now: Some(Ok(bytes)),
        }
    }

    #[test]
    fn the_projector_is_pure_and_states_the_fact_and_the_read_apart() {
        let home = Path::new("/h");
        // No history at all, no files: the record is absent, the read complete.
        let projected = project_current(&snapshot(home, false, Vec::new()));
        assert_eq!(projected.state, State::Absent);
        assert_eq!(projected.coverage, Coverage::Complete);
        assert!(projected.gaps.is_empty());
        assert!(projected.value.nodes.is_empty());
        // A history holding zero nodes: an answered zero, not an absence.
        let projected = project_current(&snapshot(home, true, Vec::new()));
        assert_eq!(projected.state, State::Empty);
        assert_eq!(projected.coverage, Coverage::Complete);
        // One committed node with no decision envelope: delivered as HEAD
        // holds it, and said as a legacy import with an explicit gap (O-8).
        let text = node_text("a");
        let projected = project_current(&snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        ));
        assert_eq!(projected.state, State::Readable);
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.value.nodes.len(), 1);
        assert_eq!(
            projected.gaps,
            vec![Gap {
                kind: GapKind::Incomplete,
                path: "mine/a.md".to_owned(),
                subject: Some("knowledge-node:mine:a".to_owned()),
                reason: "legacy: no decision envelope",
                affects_current: false,
            }]
        );
        assert!(projected.subjects.is_empty());
        // The same node with its verified decision envelope: complete, and
        // the subject projected readable with its one head (O-7/O-8).
        let envelope = envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:00Z");
        let mut with_envelope = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        );
        with_envelope.envelope_folders = vec![home.join("decisions/mine")];
        with_envelope.envelopes = vec![envelope];
        let projected = project_current(&with_envelope);
        assert_eq!(projected.state, State::Readable);
        assert_eq!(projected.coverage, Coverage::Complete);
        assert!(projected.gaps.is_empty(), "{:?}", projected.gaps);
        assert_eq!(projected.value.nodes.len(), 1);
        assert_eq!(projected.subjects.len(), 1);
        assert_eq!(projected.subjects[0].subject, "knowledge-node:mine:a");
        assert_eq!(projected.subjects[0].heads.len(), 1);
        assert_eq!(projected.subjects[0].state, State::Readable);
        assert_eq!(projected.producer_version, PROJECTOR_VERSION);
    }

    #[test]
    fn the_projector_says_each_gap_with_safe_identifiers() {
        let home = Path::new("/h");
        let text = node_text("a");
        // An edit no decision made: delivered as HEAD holds it, said as a
        // conflict, and the coverage partial — never read as it is now.
        // (The node has its verified envelope, so no legacy gap fires.)
        let edited = node_text("a-edited");
        let mut with_envelope = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&edited))],
        );
        with_envelope.envelope_folders = vec![home.join("decisions/mine")];
        with_envelope.envelopes = vec![envelope_file(
            home,
            "a",
            Scope::Mine,
            Vec::new(),
            "2026-09-24T12:00:00Z",
        )];
        let projected = project_current(&with_envelope);
        assert_eq!(projected.state, State::Readable);
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.value.nodes.len(), 1);
        assert_eq!(projected.value.nodes[0].node.id, "a");
        assert_eq!(projected.value.unreviewed.len(), 1);
        assert_eq!(
            projected.gaps,
            vec![Gap {
                kind: GapKind::Conflicting,
                path: "mine/a.md".to_owned(),
                subject: None,
                reason: "an edit no decision made",
                affects_current: true,
            }]
        );
        // A file no decision committed, with no history yet: pending.
        let projected = project_current(&snapshot(
            home,
            false,
            vec![file(home, "b.md", None, Some(&text))],
        ));
        assert_eq!(projected.state, State::Pending);
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.gaps[0].kind, GapKind::Conflicting);
        assert_eq!(projected.gaps[0].reason, "a file no decision committed");
        // A committed file that cannot be read as a node: unreadable, said.
        let projected = project_current(&snapshot(
            home,
            true,
            vec![file(home, "odd.md", Some(b"\xff\xfe"), Some(b"\xff\xfe"))],
        ));
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.value.nodes.len(), 0);
        assert_eq!(projected.gaps[0].kind, GapKind::Unreadable);
        assert_eq!(projected.gaps[0].path, "mine/odd.md");
        // A link: unavailable, never read through.
        let mut with_link = snapshot(home, true, Vec::new());
        with_link.links = vec![home.join("mine/link.md")];
        let projected = project_current(&with_link);
        assert_eq!(projected.gaps[0].kind, GapKind::Unavailable);
        assert_eq!(projected.gaps[0].path, "mine/link.md");
        // A folder that cannot be listed: unreadable.
        let mut with_folder = snapshot(home, true, Vec::new());
        with_unreadable_folder(&mut with_folder, home);
        let projected = project_current(&with_folder);
        assert_eq!(projected.gaps[0].kind, GapKind::Unreadable);
        assert_eq!(projected.gaps[0].path, "mine");
        // A history that cannot be read at all: unknown and failed, never
        // an empty result.
        let mut unread = snapshot(home, true, Vec::new());
        unread.unread = Some("its HEAD does not resolve to a commit".to_owned());
        let projected = project_current(&unread);
        assert_eq!(projected.state, State::Unknown);
        assert_eq!(projected.coverage, Coverage::Failed);
        assert_eq!(projected.gaps.len(), 1);
        assert_eq!(projected.gaps[0].path, ".");
        assert!(projected.value.nodes.is_empty());
        assert!(projected.value.unread.is_some());
        // No gap names an absolute path (X-6).
        for gap in &projected.gaps {
            assert!(!gap.path.starts_with('/'), "{:?}", gap);
        }
    }

    fn with_unreadable_folder(snapshot: &mut InputSnapshot, home: &Path) {
        snapshot.unreadable = vec![(home.join("mine"), "cannot be listed".to_owned())];
    }

    #[test]
    fn the_input_snapshot_identifies_the_exact_inputs_by_content() {
        let home = Path::new("/h");
        let text = node_text("a");
        let files = vec![file(home, "a.md", Some(&text), Some(&text))];
        let one = project_current(&snapshot(home, true, files.clone()));
        let two = project_current(&snapshot(home, true, files));
        assert_eq!(
            one.input_snapshot, two.input_snapshot,
            "same inputs, same identity"
        );
        assert!(one.input_snapshot.history);
        assert_eq!(one.input_snapshot.files.len(), 1);
        assert_eq!(one.input_snapshot.files[0].path, "mine/a.md");
        assert_eq!(
            one.input_snapshot.files[0].head,
            Some(crate::envelope::content_digest(&text))
        );
        // A changed input changes the identity.
        let edited = node_text("a-edited");
        let three = project_current(&snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&edited))],
        ));
        assert_ne!(one.input_snapshot, three.input_snapshot);
        assert_ne!(
            one.input_snapshot.files[0].now,
            three.input_snapshot.files[0].now
        );
        // The folders read, the links met and the folders that could not be
        // listed are part of the identity too, never a silent filter.
        assert_eq!(one.input_snapshot.folders, vec!["mine:mine".to_owned()]);
        assert!(one.input_snapshot.envelope_folders.is_empty());
        let mut linked = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        );
        linked.links = vec![home.join("mine/link.md")];
        let four = project_current(&linked);
        assert_ne!(one.input_snapshot, four.input_snapshot);
        assert_eq!(four.input_snapshot.links, vec!["mine/link.md".to_owned()]);
        let mut unlistable = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        );
        with_unreadable_folder(&mut unlistable, home);
        let five = project_current(&unlistable);
        assert_ne!(one.input_snapshot, five.input_snapshot);
        assert_eq!(five.input_snapshot.unreadable, vec!["mine".to_owned()]);
        // The problems met are inputs too: a missing `decisions/` folder
        // and one replaced by a link never produce the same identity with
        // different coverage.
        let base = |problems: Vec<EnvelopeProblem>| {
            let mut snap = snapshot(
                home,
                true,
                vec![file(home, "a.md", Some(&text), Some(&text))],
            );
            snap.envelope_folders = vec![home.join("decisions/mine")];
            snap.envelopes = vec![envelope_file(
                home,
                "a",
                Scope::Mine,
                vec![],
                "2026-09-24T12:00:00Z",
            )];
            snap.envelope_problems = problems;
            snap
        };
        let complete = project_current(&base(vec![]));
        assert_eq!(complete.coverage, Coverage::Complete, "{:?}", complete.gaps);
        let linked = project_current(&base(vec![EnvelopeProblem {
            path: home.join("decisions"),
            kind: GapKind::Unavailable,
            reason: "a link among the decision envelopes, not read",
        }]));
        assert_ne!(complete.input_snapshot, linked.input_snapshot);
        assert_eq!(linked.input_snapshot.envelope_problems.len(), 1);
        assert_ne!(complete.coverage, linked.coverage, "{:?}", linked.gaps);
        let mut with_broken = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        );
        with_broken.elsewhere_listing_broken = vec![Broken {
            path: home.join("lessons"),
            reason: "cannot be listed".to_owned(),
            kind: Unread::Folder,
        }];
        let seven = project_current(&with_broken);
        assert_ne!(one.input_snapshot, seven.input_snapshot);
        assert_eq!(seven.input_snapshot.elsewhere_broken.len(), 1);
    }

    #[test]
    fn the_compatibility_projector_delivers_what_the_pure_one_projects() {
        // O-3: `load` is the compatibility projector calling
        // `project_current`; on a real home the two agree exactly, and the
        // D-03 fields say what the read was.
        let sandbox = Sandbox::new("projector");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        sandbox.accept("a", date("2026-09-24")).unwrap();
        let captured = capture(&sandbox.dirs, false);
        let projected = project_current(&captured);
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(projected.value.nodes, loaded.nodes);
        assert_eq!(projected.value.files, loaded.files);
        assert_eq!(projected.value.broken.len(), loaded.broken.len());
        assert_eq!(projected.value.unreviewed.len(), loaded.unreviewed.len());
        assert_eq!(projected.state, State::Readable);
        assert_eq!(projected.coverage, Coverage::Complete);
        assert!(projected.gaps.is_empty(), "{:?}", projected.gaps);
        // An edit by hand: the compatibility projector still delivers HEAD's
        // node, and the pure one says the conflict.
        let file = sandbox.dirs.mine.join("a.md");
        std::fs::write(&file, node_text("a-edited")).unwrap();
        let projected = project_current(&capture(&sandbox.dirs, false));
        let loaded = load(&sandbox.dirs).unwrap();
        assert_eq!(projected.value.nodes, loaded.nodes);
        assert_eq!(projected.value.nodes[0].node.id, "a");
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.gaps[0].kind, GapKind::Conflicting);
    }

    // ---- the delivery evaluator (O-4) --------------------------------------

    fn delivery(knowledge: &str, unread: bool, partial: bool, cut: bool) -> DeliveryEvaluation {
        evaluate_delivery(&DeliverySnapshot {
            target: PathBuf::from("AGENTS.md"),
            knowledge: knowledge.to_owned(),
            unread,
            partial,
            cut,
        })
    }

    #[test]
    fn the_delivery_evaluator_publishes_only_complete_coverage() {
        // Complete coverage: publish the projected knowledge.
        let evaluation = delivery("Knowledge a.\n", false, false, false);
        assert_eq!(evaluation.value.as_deref(), Some("Knowledge a.\n"));
        assert_eq!(evaluation.state, State::Readable);
        assert_eq!(evaluation.coverage, Coverage::Complete);
        assert!(evaluation.gaps.is_empty());
        assert_eq!(evaluation.producer_version, DELIVERY_EVALUATOR_VERSION);
        // Empty knowledge still publishes — the honest empty text.
        let evaluation = delivery("", false, false, false);
        assert_eq!(
            evaluation.value.as_deref(),
            Some("No knowledge recorded yet.")
        );
        assert_eq!(evaluation.state, State::Empty);
        assert_eq!(evaluation.coverage, Coverage::Complete);
    }

    #[test]
    fn the_delivery_evaluator_skips_incomplete_coverage_and_says_why() {
        // Partial: skip, the file left unchanged, the gap said.
        let evaluation = delivery("Knowledge a.\n", false, true, false);
        assert_eq!(evaluation.value, None);
        assert_eq!(evaluation.coverage, Coverage::Partial);
        assert_eq!(evaluation.gaps.len(), 1);
        assert_eq!(evaluation.gaps[0].kind, GapKind::Incomplete);
        assert_eq!(evaluation.gaps[0].path, "AGENTS.md");
        assert!(evaluation.gaps[0].affects_current);
        // Cut by the budget: skip, said.
        let evaluation = delivery("Knowledge a.\n", false, false, true);
        assert_eq!(evaluation.value, None);
        assert_eq!(
            evaluation.gaps[0].reason,
            "the briefing budget cut the target repository's knowledge"
        );
        // Unreadable: skip, failed coverage, unknown state — never an empty
        // publish.
        let evaluation = delivery("", true, false, false);
        assert_eq!(evaluation.value, None);
        assert_eq!(evaluation.state, State::Unknown);
        assert_eq!(evaluation.coverage, Coverage::Failed);
        assert_eq!(evaluation.gaps[0].kind, GapKind::Unreadable);
        // No gap names an absolute path (X-6).
        for gap in &evaluation.gaps {
            assert!(!gap.path.starts_with('/'), "{:?}", gap);
        }
    }

    #[test]
    fn the_delivery_input_snapshot_identifies_the_exact_inputs() {
        let one = delivery("Knowledge a.\n", false, false, false);
        let two = delivery("Knowledge a.\n", false, false, false);
        assert_eq!(one.input_snapshot, two.input_snapshot);
        assert_eq!(one.input_snapshot.target, "AGENTS.md");
        assert_eq!(
            one.input_snapshot.knowledge,
            crate::envelope::content_digest(b"Knowledge a.\n")
        );
        let three = delivery("Knowledge b.\n", false, false, false);
        assert_ne!(one.input_snapshot, three.input_snapshot);
        let four = delivery("Knowledge a.\n", false, true, false);
        assert_ne!(one.input_snapshot, four.input_snapshot);
    }

    // ---- the envelope-reading projector (O-7/O-8) --------------------------

    /// A snapshot with one committed node and the given envelopes.
    fn with_envelopes(home: &Path, envelopes: Vec<history::File>) -> InputSnapshot {
        let text = node_text("a");
        let mut snapshot = snapshot(
            home,
            true,
            vec![file(home, "a.md", Some(&text), Some(&text))],
        );
        snapshot.envelope_folders = vec![home.join("decisions/mine")];
        snapshot.envelopes = envelopes;
        snapshot
    }

    #[test]
    fn a_chain_of_envelopes_projects_one_head() {
        let home = Path::new("/h");
        let first = envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:00Z");
        let first_id = first
            .head
            .as_ref()
            .and_then(|bytes| crate::envelope::verify(bytes, crate::envelope::DECISION_SCHEMA).ok())
            .and_then(|value| value["id"].as_str().map(str::to_owned))
            .unwrap();
        // A second decision links the first forward (OQ-3): one head.
        let second = envelope_file(
            home,
            "a",
            Scope::Mine,
            vec![first_id.clone()],
            "2026-09-25T12:00:00Z",
        );
        let projected = project_current(&with_envelopes(home, vec![first, second]));
        assert_eq!(projected.coverage, Coverage::Complete);
        assert!(projected.gaps.is_empty(), "{:?}", projected.gaps);
        assert_eq!(projected.subjects.len(), 1);
        assert_eq!(projected.subjects[0].heads.len(), 1);
        assert_ne!(projected.subjects[0].heads[0], first_id);
        assert_eq!(projected.subjects[0].state, State::Readable);
    }

    #[test]
    fn hand_made_sibling_heads_are_a_conflict_and_the_subject_is_unknown() {
        let home = Path::new("/h");
        // Two envelopes of one subject, neither naming the other — made by
        // hand, since the lock serializes ohjaa's own writers.
        let one = envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:00Z");
        let two = envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:01Z");
        let projected = project_current(&with_envelopes(home, vec![one, two]));
        assert_eq!(projected.coverage, Coverage::Partial);
        assert_eq!(projected.subjects.len(), 1);
        assert_eq!(projected.subjects[0].state, State::Unknown);
        assert_eq!(
            projected.subjects[0].heads.len(),
            2,
            "both siblings are preserved as heads"
        );
        let conflict = projected
            .gaps
            .iter()
            .find(|gap| gap.kind == GapKind::Conflicting)
            .expect("a conflict gap");
        assert_eq!(conflict.subject.as_deref(), Some("knowledge-node:mine:a"));
        assert!(!conflict.affects_current);
        // The node is still delivered as HEAD holds it (X-2).
        assert_eq!(projected.value.nodes.len(), 1);
    }

    #[test]
    fn a_corrupt_envelope_is_quarantined_not_promoted_not_dropped() {
        let home = Path::new("/h");
        let mut corrupt = envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:00Z");
        // Tamper with the bytes: the id no longer matches the contents.
        let mut bytes = corrupt.head.clone().unwrap();
        let at = bytes
            .windows(b"\"current\"".len())
            .position(|window| window == b"\"current\"")
            .unwrap();
        bytes[at..at + b"\"current\"".len()].copy_from_slice(b"\"retired\"");
        corrupt.head = Some(bytes.clone());
        corrupt.now = Some(Ok(bytes));
        let projected = project_current(&with_envelopes(home, vec![corrupt]));
        // Quarantined with a structured gap; never promoted to a head.
        let quarantine = projected
            .gaps
            .iter()
            .find(|gap| gap.kind == GapKind::Invalid)
            .expect("a quarantine gap");
        assert!(quarantine.path.starts_with("decisions/mine/sha256:"));
        assert!(
            projected.subjects.is_empty(),
            "no verified envelope, no subject"
        );
        // The node is still delivered as HEAD holds it, said as legacy.
        assert_eq!(projected.value.nodes.len(), 1);
        assert!(projected
            .gaps
            .iter()
            .any(|gap| gap.reason == "legacy: no decision envelope"));
        assert_eq!(projected.coverage, Coverage::Partial);
    }

    #[test]
    fn an_envelope_not_in_head_is_not_projected() {
        let home = Path::new("/h");
        // A hand-made envelope file on disk, never committed: what HEAD
        // holds is what is delivered, so it is not projected.
        let mut uncommitted =
            envelope_file(home, "a", Scope::Mine, Vec::new(), "2026-09-24T12:00:00Z");
        uncommitted.head = None;
        let projected = project_current(&with_envelopes(home, vec![uncommitted]));
        assert!(projected.subjects.is_empty());
        assert!(projected
            .gaps
            .iter()
            .any(|gap| gap.reason == "legacy: no decision envelope"));
    }

    // ---- the standing invariants (O-2, O-9) --------------------------------

    /// Every file under `root`, relative, sorted.
    fn files_under(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        stack.push(path);
                    } else {
                        out.push(
                            path.strip_prefix(root)
                                .unwrap()
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn the_projector_writes_no_index_and_rederives_from_head_every_run() {
        // O-9: no persistent index. Projecting writes no file anywhere —
        // no cache, no index, no daemon state.
        let sandbox = Sandbox::new("no-index");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        sandbox.accept("a", date("2026-09-24")).unwrap();
        let home_before = files_under(&sandbox.dirs.home);
        let state_before = files_under(&sandbox.dirs.state);
        for _ in 0..2 {
            let loaded = load(&sandbox.dirs).unwrap();
            assert_eq!(loaded.nodes.len(), 1);
            let projected = project_current(&capture(&sandbox.dirs, false));
            assert_eq!(projected.value.nodes.len(), 1);
        }
        assert_eq!(
            files_under(&sandbox.dirs.home),
            home_before,
            "projecting writes no index or cache"
        );
        assert_eq!(files_under(&sandbox.dirs.state), state_before);
        // The projector re-derives from HEAD every run: a new commit is
        // reflected immediately, with nothing to invalidate.
        sandbox.propose(sandbox.proposal(Scope::Mine, "b")).unwrap();
        sandbox.accept("b", date("2026-09-25")).unwrap();
        assert_eq!(load(&sandbox.dirs).unwrap().nodes.len(), 2);
        // And a working-tree edit without a commit changes nothing
        // delivered: what HEAD holds is what is read.
        let before = load(&sandbox.dirs).unwrap();
        let a_before = before.get("a").unwrap().node.clone();
        std::fs::write(sandbox.dirs.mine.join("a.md"), node_text("a-edited")).unwrap();
        let after = load(&sandbox.dirs).unwrap();
        assert_eq!(after.get("a").unwrap().node, a_before);
        assert_eq!(after.unreviewed.len(), 1);
    }

    #[test]
    fn a_decision_writes_only_within_the_allowed_set() {
        // O-9: no new files outside {home git objects, decisions/,
        // applied.toml, occurrences/, state proposals}.
        let sandbox = Sandbox::new("allowed-set");
        let home_before = files_under(&sandbox.dirs.home);
        let state_before = files_under(&sandbox.dirs.state);
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        // The proposal itself lives in the state dir (O-2), nothing in the
        // home yet.
        let state_after_proposal = files_under(&sandbox.dirs.state);
        assert_eq!(state_after_proposal.len(), state_before.len() + 1);
        assert!(state_after_proposal
            .iter()
            .any(|path| path.starts_with("proposals/mine/")));
        // The home gains only the proposal's occurrence (in the allowed
        // set), never a node file or an envelope (O-2).
        for path in files_under(&sandbox.dirs.home) {
            assert!(
                home_before.contains(&path) || path.starts_with("occurrences/"),
                "unexpected file in the home after a proposal: {path}"
            );
        }
        assert!(!sandbox.dirs.home.join("decisions").exists());
        sandbox.accept("a", date("2026-09-24")).unwrap();
        let home_after = files_under(&sandbox.dirs.home);
        let state_after = files_under(&sandbox.dirs.state);
        for path in &home_after {
            // The knowledge scopes are pre-existing categories; the
            // ratified set (O-9) bounds what else may appear.
            let allowed = path.starts_with(".git/")
                || path.starts_with("mine/")
                || path.starts_with("machine/")
                || path.starts_with("lessons/")
                || path.starts_with("decisions/")
                || path.starts_with("occurrences/")
                || path == "applied.toml"
                || home_before.contains(path);
            assert!(allowed, "unexpected new file in the home: {path}");
        }
        assert!(
            home_after
                .iter()
                .any(|path| path.starts_with("decisions/mine/sha256:")),
            "the decision envelope is in the home: {home_after:?}"
        );
        assert!(
            home_after.iter().any(|path| path == "mine/a.md"),
            "the node file is in the home: {home_after:?}"
        );
        // The state dir holds only proposals (O-2): the decided proposal
        // left it, and nothing else appeared.
        for path in &state_after {
            assert!(
                path.starts_with("proposals/"),
                "unexpected file in the state dir: {path}"
            );
        }
        assert!(state_after.len() <= state_after_proposal.len());
    }

    #[test]
    fn proposals_stay_in_the_state_dir_with_no_envelopes() {
        // O-2: proposals wait in the state dir, non-authoritative, and no
        // envelope is written for them in this slice.
        let sandbox = Sandbox::new("proposals-state");
        let path = sandbox
            .propose(sandbox.proposal(Scope::Mine, "wait"))
            .unwrap();
        assert!(
            path.starts_with(&sandbox.dirs.proposals),
            "a proposal waits in the state dir: {}",
            path.display()
        );
        assert!(!path.starts_with(&sandbox.dirs.home));
        // No envelope anywhere for a proposal: the home holds no
        // decisions folder at all.
        assert!(!sandbox.dirs.home.join("decisions").exists());
        // Non-authoritative: the proposal is not delivered.
        let loaded = load(&sandbox.dirs).unwrap();
        assert!(loaded.nodes.is_empty(), "{:?}", loaded.nodes);
        let projected = project_current(&capture(&sandbox.dirs, false));
        assert!(projected.value.nodes.is_empty());
        assert!(projected.subjects.is_empty());
    }

    #[test]
    fn envelopes_head_holds_but_the_disk_lost_are_still_projected() {
        // A folder present in HEAD but gone from the disk (deleted by hand,
        // never committed) must not silently drop its envelopes: the head-only
        // discovery reads HEAD's tree for it.
        let sandbox = Sandbox::new("head-only-envelopes");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        sandbox.accept("a", date("2026-09-24")).unwrap();
        std::fs::remove_dir_all(sandbox.dirs.home.join("decisions")).unwrap();
        let projected = project_current(&capture(&sandbox.dirs, false));
        assert_eq!(
            projected.subjects.len(),
            1,
            "HEAD's envelope is still projected: {:?}",
            projected.subjects
        );
        assert_eq!(projected.subjects[0].state, State::Readable);
        assert_eq!(
            projected.coverage,
            Coverage::Complete,
            "{:?}",
            projected.gaps
        );
        assert_eq!(
            projected.value.nodes.len(),
            1,
            "the node is still delivered"
        );
    }

    #[test]
    fn subjects_group_per_folder_so_clones_never_conflate() {
        // Two repo clones, each with a node "x" and its own envelope folder:
        // the same subject key in two folders is two subjects, not a conflict.
        let home = Path::new("/h");
        let text = node_text("x");
        let build = |envelopes: Vec<history::File>| InputSnapshot {
            home: home.to_path_buf(),
            born: true,
            own: None,
            folders: vec![
                (Scope::Repo, home.join("lessons/cloneA")),
                (Scope::Repo, home.join("lessons/cloneB")),
            ],
            others: vec![],
            elsewhere_listing_broken: vec![],
            files: vec![
                history::File {
                    path: home.join("lessons/cloneA/x.md"),
                    head: Some(text.clone()),
                    now: Some(Ok(text.clone())),
                },
                history::File {
                    path: home.join("lessons/cloneB/x.md"),
                    head: Some(text.clone()),
                    now: Some(Ok(text.clone())),
                },
            ],
            unreadable: vec![],
            links: vec![],
            unread: None,
            envelope_folders: vec![
                home.join("decisions/repo/cloneA"),
                home.join("decisions/repo/cloneB"),
            ],
            envelopes,
            envelope_problems: vec![],
        };
        let both = project_current(&build(vec![
            envelope_file_in(
                &home.join("decisions/repo/cloneA"),
                "x",
                Scope::Repo,
                vec![],
                "2026-09-24T12:00:00Z",
            ),
            envelope_file_in(
                &home.join("decisions/repo/cloneB"),
                "x",
                Scope::Repo,
                vec![],
                "2026-09-24T12:00:01Z",
            ),
        ]));
        assert_eq!(
            both.subjects.len(),
            2,
            "one subject per folder: {:?}",
            both.subjects
        );
        assert!(
            both.subjects
                .iter()
                .all(|s| s.state == State::Readable && s.heads.len() == 1),
            "{:?}",
            both.subjects
        );
        assert!(
            !both.gaps.iter().any(|g| g.kind == GapKind::Conflicting),
            "no conflict across folders: {:?}",
            both.gaps
        );
        assert_eq!(both.coverage, Coverage::Complete, "{:?}", both.gaps);
        // And one clone's envelope cannot conceal the other's missing
        // provenance: with only clone B's envelope, clone A's node is legacy.
        let only_b = project_current(&build(vec![envelope_file_in(
            &home.join("decisions/repo/cloneB"),
            "x",
            Scope::Repo,
            vec![],
            "2026-09-24T12:00:01Z",
        )]));
        let legacy: Vec<_> = only_b
            .gaps
            .iter()
            .filter(|g| g.reason == "legacy: no decision envelope")
            .collect();
        assert_eq!(legacy.len(), 1, "{:?}", only_b.gaps);
        assert_eq!(legacy[0].path, "lessons/cloneA/x.md");
    }

    #[test]
    fn an_envelope_without_a_readable_subject_is_quarantined() {
        // A digest-valid envelope whose subject was removed (id recomputed by
        // the writer) verifies, but carries no readable subject: quarantine,
        // never a silent filter.
        let home = Path::new("/h");
        let text = node_text("x");
        let node = Node {
            id: "x".to_owned(),
            kind: Kind::Decision,
            status: Status::Current,
            as_of: Date::new(2026, 9, 20).unwrap(),
            origin: vec!["a test".to_owned()],
            supersedes: Vec::new(),
            refines: None,
            holds_while: Vec::new(),
            body: "Knowledge x.".to_owned(),
        };
        let tamper = |mutate: &dyn Fn(&mut serde_json::Value)| {
            let (mut value, _) = crate::envelope::decision_envelope(&crate::envelope::Decision {
                action: "accept",
                node: &node,
                scope: Scope::Mine,
                previous: vec![],
                observed_at: "2026-09-24T12:00:00Z",
                recorded_at: "2026-09-24T12:00:00Z",
            })
            .unwrap();
            mutate(&mut value);
            value.as_object_mut().unwrap().remove("id");
            let id = crate::envelope::identity(crate::envelope::DECISION_SCHEMA, &value).unwrap();
            value["id"] = serde_json::Value::String(id.clone());
            let bytes = crate::envelope::canonical(&value).unwrap();
            history::File {
                path: home
                    .join("decisions/mine")
                    .join(crate::envelope::file_name(&id)),
                head: Some(bytes.clone()),
                now: Some(Ok(bytes)),
            }
        };
        for envelope in [
            tamper(&|v| {
                v.as_object_mut().unwrap().remove("subject");
            }),
            tamper(&|v| {
                v["previous"] = serde_json::json!(["not-an-envelope-id"]);
            }),
        ] {
            let projected = project_current(&InputSnapshot {
                home: home.to_path_buf(),
                born: true,
                own: None,
                folders: vec![(Scope::Mine, home.join("mine"))],
                others: vec![],
                elsewhere_listing_broken: vec![],
                files: vec![history::File {
                    path: home.join("mine/x.md"),
                    head: Some(text.clone()),
                    now: Some(Ok(text.clone())),
                }],
                unreadable: vec![],
                links: vec![],
                unread: None,
                envelope_folders: vec![home.join("decisions/mine")],
                envelopes: vec![envelope],
                envelope_problems: vec![],
            });
            assert!(
                projected.gaps.iter().any(|g| g.kind == GapKind::Invalid
                    && g.reason == "an envelope with no readable subject or previous, quarantined"),
                "{:?}",
                projected.gaps
            );
            assert!(
                projected.subjects.is_empty(),
                "no subject is projected from it: {:?}",
                projected.subjects
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_node_write_rolls_the_envelope_back_so_the_retry_leaves_one() {
        // The envelope is published before the node write; when the node
        // write fails, the guard removes the envelope again, so the retry
        // publishes exactly one envelope for the decision — never a stray
        // a retry would duplicate.
        use std::os::unix::fs::PermissionsExt as _;
        let sandbox = Sandbox::new("envelope-rollback");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        std::fs::create_dir_all(&sandbox.dirs.mine).unwrap();
        // The node folder refuses the write; the envelope folder does not
        // (unless the tests run as root, which bypasses the mode — then
        // the refusal this test pins cannot be produced here).
        std::fs::set_permissions(&sandbox.dirs.mine, std::fs::Permissions::from_mode(0o555))
            .unwrap();
        let probe = sandbox.dirs.mine.join("probe");
        if std::fs::write(&probe, b"").is_ok() {
            std::fs::remove_file(&probe).unwrap();
            std::fs::set_permissions(&sandbox.dirs.mine, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            return;
        }
        let result = accept(&sandbox.dirs, Which::Id("a"), date("2026-09-24"));
        assert!(result.is_err(), "the node write is refused: {:?}", result);
        // Nothing of the failed decision is left behind: no node file, and
        // no envelope file anywhere under decisions/.
        assert!(!sandbox.dirs.mine.join("a.md").exists());
        let decisions = sandbox.dirs.home.join("decisions");
        assert!(
            files_under(&decisions).is_empty(),
            "no envelope is left behind: {:?}",
            files_under(&decisions)
        );
        // The proposal still waits, and the retry decides it with exactly
        // one envelope, committed in the same commit as the node write.
        std::fs::set_permissions(&sandbox.dirs.mine, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let outcome = sandbox.accept("a", date("2026-09-24")).unwrap();
        let (path, _) = sandbox
            .envelope(&outcome)
            .expect("the retry writes one envelope");
        assert!(path.starts_with(&decisions));
        assert_eq!(
            files_under(&decisions).len(),
            1,
            "exactly one envelope: {:?}",
            files_under(&decisions)
        );
        // And it is the history's, not a stray: the projector verifies it
        // from HEAD and the coverage is complete.
        let projected = project_current(&capture(&sandbox.dirs, false));
        assert_eq!(projected.subjects.len(), 1, "{:?}", projected.subjects);
        assert_eq!(
            projected.coverage,
            Coverage::Complete,
            "{:?}",
            projected.gaps
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_decisions_folder_is_said_and_not_read_through() {
        // `decisions/` itself a link: nothing past it is listed from the
        // disk, the link is said as a gap, and what HEAD holds of the
        // envelopes is still discovered and projected.
        let sandbox = Sandbox::new("decisions-link");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        sandbox.accept("a", date("2026-09-24")).unwrap();
        let real = sandbox.dirs.home.join("decisions");
        let moved = sandbox.dirs.home.join("moved-decisions");
        std::fs::rename(&real, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &real).unwrap();
        let projected = project_current(&capture(&sandbox.dirs, false));
        assert!(
            projected.gaps.iter().any(|g| {
                g.kind == GapKind::Unavailable
                    && g.reason == "a link among the decision envelopes, not read"
            }),
            "{:?}",
            projected.gaps
        );
        assert_eq!(
            projected.subjects.len(),
            1,
            "HEAD's envelope is still projected: {:?}",
            projected.subjects
        );
        assert_eq!(
            projected.value.nodes.len(),
            1,
            "the node is still delivered"
        );
        // No gap names an absolute path (X-6).
        for gap in &projected.gaps {
            assert!(!gap.path.starts_with('/'), "{:?}", gap);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_envelope_write_failure_leaves_the_proposal_retryable() {
        // The envelope is written before any node write or proposal removal:
        // when it fails, the decision is not half-done.
        let sandbox = Sandbox::new("envelope-fails");
        sandbox.propose(sandbox.proposal(Scope::Mine, "a")).unwrap();
        std::fs::create_dir_all(&sandbox.dirs.home).unwrap();
        std::os::unix::fs::symlink("/nonexistent-target", sandbox.dirs.home.join("decisions"))
            .unwrap();
        let result = accept(&sandbox.dirs, Which::Id("a"), date("2026-09-24"));
        let error = result.expect_err("the accept is refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("is a link"),
            "the refusal is the envelope write through the link, not an earlier gate: {message}"
        );
        assert!(
            message.contains("decisions"),
            "the refused write is the envelope's: {message}"
        );
        let loaded = load(&sandbox.dirs).unwrap();
        let (waiting, _) = pending(&sandbox.dirs, &loaded).unwrap();
        assert_eq!(waiting.len(), 1, "the proposal still waits: {:?}", waiting);
        assert!(
            !sandbox.dirs.mine.join("a.md").exists(),
            "no node file was written"
        );
    }
}
