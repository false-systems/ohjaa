//! What a git history holds of the knowledge files, against what the folder
//! holds now.
//!
//! The home delivers what its HEAD holds: a node takes effect only once it
//! is committed there ([`crate::home::commit`]), so a file written into
//! `mine/` by hand, or edited after it was committed, reaches no agent until
//! a person decides it. One `git status` says which files differ from HEAD,
//! and, only when one does, one `git cat-file --batch` reads what HEAD holds
//! of each.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::process;

/// How a file differs from what HEAD holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// HEAD holds no such file: it was never committed (untracked, ignored,
    /// or only staged).
    New,
    /// HEAD holds the file, and the folder (or the index) holds another text.
    Changed,
    /// HEAD holds the file, and the folder does not.
    Deleted,
}

/// One file that is not as HEAD holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Differs {
    pub change: Change,
    /// HEAD's text of it, for [`Change::Changed`] and [`Change::Deleted`].
    pub head: Option<String>,
}

/// What differs from HEAD under the paths asked about, by absolute path.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    /// False when the repository has no history yet: every file is new.
    pub born: bool,
    pub differs: BTreeMap<PathBuf, Differs>,
    /// Folders git lists whole, HEAD holding nothing in them.
    pub new_folders: Vec<PathBuf>,
}

/// What [`Snapshot::of`] says of a file in a folder HEAD holds nothing of.
const NEW: Differs = Differs {
    change: Change::New,
    head: None,
};

impl Snapshot {
    /// How `path` differs from HEAD; `None` when it is as HEAD holds it.
    /// With no history, every file is new.
    pub fn of(&self, path: &Path) -> Option<&Differs> {
        if !self.born || self.new_folders.iter().any(|dir| path.starts_with(dir)) {
            return Some(&NEW);
        }
        self.differs.get(path)
    }

    /// The files HEAD holds that the folder `dir` no longer does.
    pub fn deleted_in<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = (&'a Path, &'a str)> {
        self.differs.iter().filter_map(move |(path, differs)| {
            let head = differs.head.as_deref()?;
            (differs.change == Change::Deleted && path.parent() == Some(dir))
                .then_some((path.as_path(), head))
        })
    }
}

/// Where the repository is, for git: the home's own (its `.git`, whatever
/// encloses it), or the checkout a folder is in.
#[derive(Debug, Clone, Copy)]
pub enum Repository<'a> {
    /// `<home>/.git`, with `<home>` its work tree.
    Home(&'a Path),
    /// The repository `git -C <root>` finds.
    Checkout(&'a Path),
}

impl Repository<'_> {
    fn root(&self) -> &Path {
        match self {
            Repository::Home(root) | Repository::Checkout(root) => root,
        }
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        match self {
            Repository::Home(home) => {
                command
                    .arg("--git-dir")
                    .arg(home.join(".git"))
                    .arg("--work-tree")
                    .arg(home);
            }
            Repository::Checkout(root) => {
                command.arg("-C").arg(root);
            }
        }
        // Read only: no index refresh written, no fsmonitor started.
        command
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .current_dir(self.root());
        for var in crate::gitconfig::REPO_ENV {
            command.env_remove(var);
        }
        command
    }
}

/// What differs from HEAD under `paths` (relative to the repository's root):
/// one `git status`, and a `git cat-file --batch` when a file HEAD holds
/// differs. A home with no `.git` has no history, and no git is run.
pub fn read(repository: Repository, paths: &[String]) -> Result<Snapshot> {
    let root = repository.root();
    if let Repository::Home(home) = repository {
        let dot_git = home.join(".git");
        if !dot_git.is_file() && !dot_git.join("HEAD").exists() {
            return Ok(Snapshot::default());
        }
    }
    let mut status = repository.git();
    status.args([
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
        // Each ignored file by name, not its folder.
        "--ignored=traditional",
        "--no-renames",
        "--ignore-submodules=all",
        "--",
    ]);
    status.args(paths);
    let output = process::run(&mut status, None, process::LOCAL).context("cannot run git")?;
    if !output.status.success() {
        bail!("git status failed: {}", output.failure_detail());
    }
    let entries = parse_status(&output.stdout_text());
    let mut snapshot = Snapshot {
        born: true,
        ..Snapshot::default()
    };
    let mut wanted: Vec<(PathBuf, String)> = Vec::new();
    for (relative, in_head) in entries {
        let path = root.join(&relative);
        if relative.ends_with('/') {
            snapshot.new_folders.push(path);
            continue;
        }
        let on_disk = path.exists();
        let change = match (in_head, on_disk) {
            (false, _) => Change::New,
            (true, true) => Change::Changed,
            (true, false) => Change::Deleted,
        };
        if change != Change::New && !relative.contains('\n') {
            wanted.push((path.clone(), relative));
        }
        snapshot
            .differs
            .insert(path, Differs { change, head: None });
    }
    if wanted.is_empty() {
        return Ok(snapshot);
    }
    let mut cat = repository.git();
    cat.args(["cat-file", "--batch"]);
    let input: String = wanted
        .iter()
        .map(|(_, relative)| format!("HEAD:{relative}\n"))
        .collect();
    let output =
        process::run(&mut cat, Some(input.as_bytes()), process::LOCAL).context("cannot run git")?;
    if !output.status.success() {
        bail!("git cat-file failed: {}", output.failure_detail());
    }
    for ((path, _), text) in wanted.iter().zip(parse_batch(&output.stdout)?) {
        let differs = snapshot.differs.get_mut(path).expect("asked for it");
        match text {
            Some(text) => differs.head = Some(text),
            // HEAD holds no such file after all (an unmerged one): new.
            None => differs.change = Change::New,
        }
    }
    Ok(snapshot)
}

/// Each path `git status --porcelain=v2 -z` lists, and whether HEAD holds it.
fn parse_status(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut tokens = text.split('\0').filter(|token| !token.is_empty());
    while let Some(token) = tokens.next() {
        let (kind, rest) = token.split_once(' ').unwrap_or((token, ""));
        match kind {
            // `1 XY sub mH mI mW hH hI path`
            "1" => {
                let fields: Vec<&str> = rest.splitn(8, ' ').collect();
                if let [_, _, _, _, _, head, _, path] = fields[..] {
                    out.push((path.to_owned(), head.bytes().any(|byte| byte != b'0')));
                }
            }
            // `2 XY sub mH mI mW hH hI Xscore path`, then the path it came
            // from: renames are off, and one is taken as changed all the same.
            "2" => {
                let fields: Vec<&str> = rest.splitn(9, ' ').collect();
                if let [_, _, _, _, _, head, _, _, path] = fields[..] {
                    out.push((path.to_owned(), head.bytes().any(|byte| byte != b'0')));
                }
                tokens.next();
            }
            // `u XY sub m1 m2 m3 mW h1 h2 h3 path`: unmerged, HEAD asked.
            "u" => {
                if let Some(path) = rest.splitn(10, ' ').nth(9) {
                    out.push((path.to_owned(), true));
                }
            }
            "?" | "!" => out.push((rest.to_owned(), false)),
            _ => {}
        }
    }
    out
}

/// The text of each object `git cat-file --batch` printed, in order; `None`
/// for one it says is missing.
fn parse_batch(bytes: &[u8]) -> Result<Vec<Option<String>>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let end = bytes[at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| at + offset)
            .context("git cat-file printed half a header")?;
        let header = String::from_utf8_lossy(&bytes[at..end]).into_owned();
        at = end + 1;
        let fields: Vec<&str> = header.split(' ').collect();
        match fields[..] {
            [_, "blob", size] => {
                let size: usize = size.parse().context("git cat-file printed no size")?;
                let body = bytes
                    .get(at..at + size)
                    .context("git cat-file printed less than it said")?;
                out.push(Some(String::from_utf8_lossy(body).into_owned()));
                at += size + 1;
            }
            [.., "missing"] | [.., "ambiguous"] => out.push(None),
            _ => bail!("git cat-file printed `{header}`"),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_says_which_paths_head_holds() {
        let text = "1 .D N... 100644 100644 000000 28ce 28ce machine/m.md\0\
                    1 .M N... 100644 100644 100644 587b 587b mine/a b.md\0\
                    1 A. N... 000000 100644 100644 0000000000 b478 mine/s.md\0\
                    ? mine/b.md\0! mine/ig.md\0\
                    u UU N... 100644 100644 100644 100644 h1 h2 h3 mine/u.md\0";
        assert_eq!(
            parse_status(text),
            [
                ("machine/m.md".to_owned(), true),
                ("mine/a b.md".to_owned(), true),
                ("mine/s.md".to_owned(), false),
                ("mine/b.md".to_owned(), false),
                ("mine/ig.md".to_owned(), false),
                ("mine/u.md".to_owned(), true),
            ]
        );
    }

    #[test]
    fn a_batch_is_read_object_by_object() {
        let bytes = b"587b blob 2\nx\n\nHEAD:mine/nope.md missing\n28ce blob 3\nm\nn\n";
        assert_eq!(
            parse_batch(bytes).unwrap(),
            [Some("x\n".to_owned()), None, Some("m\nn".to_owned())]
        );
        assert!(parse_batch(b"587b blob 9\nx\n").is_err());
    }
}
