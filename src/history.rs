//! What a git history holds of the knowledge files, against what the folder
//! holds now.
//!
//! The home delivers what its HEAD holds: a node takes effect only once it
//! is committed there ([`crate::home::commit`]), so a file written into
//! `mine/` by hand, or edited after it was committed, reaches no agent until
//! a person decides it. What HEAD holds is read from HEAD itself, never from
//! the index, so nothing the index says (an edit staged, or one git is told
//! to look past with `assume-unchanged` or `skip-worktree`) passes for
//! committed: one `git cat-file --batch` reads HEAD, each folder's tree and
//! each file in it, and a second, only when HEAD holds a file the folder no
//! longer does, reads that one. A HEAD that does not resolve is a history
//! that cannot be read, unless its first commit never came.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::process;

/// How a file differs from what HEAD holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// HEAD holds no such file: it was never committed.
    New,
    /// HEAD holds the file, and the folder holds another text.
    Changed,
    /// HEAD holds the file, and the folder does not.
    Deleted,
}

/// One node file of a folder asked about: what HEAD holds of it, and what
/// the folder holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    /// HEAD's bytes; `None` when HEAD holds no such file.
    pub head: Option<Vec<u8>>,
    /// The folder's bytes; `None` when the folder holds none, an error when
    /// it cannot be read.
    pub now: Option<std::result::Result<Vec<u8>, String>>,
}

impl File {
    /// How the folder's file differs from HEAD's; `None` when it is as HEAD
    /// holds it.
    pub fn change(&self) -> Option<Change> {
        match (&self.head, &self.now) {
            (None, _) => Some(Change::New),
            (Some(_), None) => Some(Change::Deleted),
            (Some(head), Some(Ok(now))) if head == now => None,
            (Some(_), Some(_)) => Some(Change::Changed),
        }
    }
}

/// The home's repository: `<home>/.git`, whatever encloses the home.
#[derive(Debug, Clone, Copy)]
pub struct Repository<'a>(pub &'a Path);

impl Repository<'_> {
    fn root(&self) -> &Path {
        self.0
    }

    /// Whether there is a history to read: a home with no `.git` has none.
    fn born(&self) -> bool {
        let dot_git = self.0.join(".git");
        dot_git.is_file() || dot_git.join("HEAD").exists()
    }

    /// The home's git directory: `.git`, or the one a `.git` file names.
    fn git_dir(&self) -> Option<PathBuf> {
        let dot_git = self.0.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        let text = std::fs::read_to_string(&dot_git).ok()?;
        Some(self.0.join(text.trim().strip_prefix("gitdir:")?.trim()))
    }

    /// Whether HEAD names a branch that has never had a commit, as a home
    /// whose first commit failed: HEAD names a ref that is in neither the
    /// ref files nor `packed-refs`, and HEAD's reflog is empty, as it never
    /// moved. A branch gone after commits leaves its reflog: that history is
    /// one that cannot be read, never one that holds nothing. What cannot be
    /// told (a detached HEAD that does not resolve, refs in a reftable) is
    /// not unborn either.
    fn unborn(&self) -> bool {
        let Some(git_dir) = self.git_dir() else {
            return false;
        };
        let common = std::fs::read_to_string(git_dir.join("commondir"))
            .map(|common| git_dir.join(common.trim()))
            .unwrap_or_else(|_| git_dir.clone());
        let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
            return false;
        };
        let Some(name) = head.trim().strip_prefix("ref: ") else {
            return false;
        };
        let in_files = common.join(name).exists() || git_dir.join(name).exists();
        let packed = std::fs::read_to_string(common.join("packed-refs"))
            .unwrap_or_default()
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some(name));
        let moved =
            std::fs::metadata(git_dir.join("logs").join("HEAD")).is_ok_and(|log| log.len() > 0);
        !in_files && !packed && !moved && !common.join("reftable").exists()
    }

    /// `git cat-file --batch` on the home's repository.
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .arg("--git-dir")
            .arg(self.0.join(".git"))
            .args(["cat-file", "--batch"])
            .current_dir(self.root());
        crate::gitconfig::isolate(&mut command);
        command
    }

    fn cat_file(&self, requests: &[String]) -> Result<Vec<Option<Object>>> {
        let mut command = self.command();
        let input: String = requests
            .iter()
            .map(|request| format!("{request}\n"))
            .collect();
        let output = process::run(&mut command, Some(input.as_bytes()), process::LOCAL)
            .context("cannot run git")?;
        if !output.status.success() {
            bail!("git cat-file failed: {}", output.failure_detail());
        }
        let objects = parse_batch(&output.stdout)?;
        if objects.len() != requests.len() {
            bail!(
                "git cat-file answered {} of {} requests",
                objects.len(),
                requests.len()
            );
        }
        Ok(objects)
    }
}

/// An object `git cat-file --batch` printed: its type, its bytes, and how
/// long an object id is, in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Object {
    kind: String,
    bytes: Vec<u8>,
    id_len: usize,
}

/// What [`read`] found.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    pub files: Vec<File>,
    /// Each folder that could not be listed, and why: what HEAD holds of it
    /// is read as it is, and whether a file there is an edit cannot be told.
    pub unreadable: Vec<(PathBuf, String)>,
    /// The folders HEAD holds in the parent [`read_beside`] asked about.
    pub held_folders: Vec<PathBuf>,
    /// Each extra tree asked about ([`read_beside_pairs`]), with the
    /// directory names HEAD holds in it: how a reader discovers what HEAD
    /// holds that the disk no longer does.
    pub held_trees: Vec<(PathBuf, Vec<String>)>,
    /// Each link met: a folder asked about, a folder above it inside the
    /// repository, or a node file. Nothing is read through one: what HEAD
    /// holds of what lies past it is read as it is.
    pub links: Vec<PathBuf>,
}

/// The node files of each of `folders` (inside the repository's root), as
/// HEAD holds them and as each folder holds them now, folder by folder,
/// each in name order. A file is a `*.md` of the folder itself whose name
/// does not begin with a dot ([`node_name`]). A home with no history holds
/// none of them, and no git is run.
pub fn read(repository: Repository, folders: &[PathBuf]) -> Result<Snapshot> {
    read_beside(repository, folders, None)
}

/// As [`read`], taking the files [`Kind`] accepts instead of node files.
pub fn read_kind(repository: Repository, folders: &[PathBuf], kind: Kind) -> Result<Snapshot> {
    read_beside_pairs(repository, &with_kind(folders, kind), None, &[])
}

/// Each folder paired with the [`Kind`] of files it is read for.
fn with_kind(folders: &[PathBuf], kind: Kind) -> Vec<(PathBuf, Kind)> {
    folders
        .iter()
        .map(|folder| (folder.clone(), kind))
        .collect()
}

/// As [`read`], and, in the same process, the folders HEAD holds in
/// `parent` ([`Snapshot::held_folders`]): those a folder of it no longer
/// holds on disk included.
pub fn read_beside(
    repository: Repository,
    folders: &[PathBuf],
    parent: Option<&Path>,
) -> Result<Snapshot> {
    read_beside_pairs(repository, &with_kind(folders, Kind::Node), parent, &[])
}

/// As [`read_beside`], with each folder read for the [`Kind`] of files it
/// is paired with — node folders and decision-envelope folders in the same
/// one `git cat-file --batch` process (O-7/O-8), so reading the envelopes
/// costs no new git process.
pub fn read_beside_pairs(
    repository: Repository,
    folders: &[(PathBuf, Kind)],
    parent: Option<&Path>,
    extra_trees: &[PathBuf],
) -> Result<Snapshot> {
    let root = repository.root();
    let mut unreadable: Vec<(PathBuf, String)> = Vec::new();
    let mut links: Vec<PathBuf> = Vec::new();
    // Folders behind a link are not listed, and a file that is one is not
    // read: what HEAD holds of them is what is read.
    let mut linked: Vec<PathBuf> = Vec::new();
    let mut on_disk: Vec<Vec<String>> = Vec::new();
    for (dir, kind) in folders {
        if let Some(link) = link_on_way(root, dir) {
            if !links.contains(&link) {
                links.push(link);
            }
            linked.push(dir.clone());
            on_disk.push(Vec::new());
            continue;
        }
        match names_in(dir, *kind) {
            Ok((names, file_links)) => {
                for name in file_links {
                    links.push(dir.join(&name));
                    linked.push(dir.join(name));
                }
                on_disk.push(names);
            }
            Err(why) => {
                unreadable.push((dir.clone(), why));
                on_disk.push(Vec::new());
            }
        }
    }
    let blind = |path: &Path| {
        linked.iter().any(|link| path == link)
            || path.parent().is_some_and(|dir| {
                linked.iter().any(|link| link == dir)
                    || unreadable.iter().any(|(unread, _)| unread == dir)
            })
    };
    let now = |path: &Path| read_no_link(path);
    if !repository.born() {
        return Ok(Snapshot {
            files: unborn(folders, &on_disk, now),
            unreadable,
            held_folders: Vec::new(),
            held_trees: Vec::new(),
            links,
        });
    }
    let relative = |path: &Path| -> String {
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    };
    // HEAD itself, then each folder's tree, then each file the folder holds
    // now. A HEAD that does not resolve answers every one `missing`: it is
    // asked first, so that is never read as a history that holds nothing.
    let mut requests: Vec<String> = vec!["HEAD^{commit}".to_owned()];
    if let Some(parent) = parent {
        requests.push(format!("HEAD:{}", relative(parent)));
    }
    for tree in extra_trees {
        requests.push(format!("HEAD:{}", relative(tree)));
    }
    for ((dir, _), names) in folders.iter().zip(&on_disk) {
        requests.push(format!("HEAD:{}", relative(dir)));
        for name in names {
            requests.push(format!("HEAD:{}", relative(&dir.join(name))));
        }
    }
    let blob = |object: Option<Object>| {
        object
            .filter(|object| object.kind == "blob")
            .map(|object| object.bytes)
    };
    let mut answers = repository.cat_file(&requests)?.into_iter();
    if answers.next().flatten().is_none() {
        if repository.unborn() {
            return Ok(Snapshot {
                files: unborn(folders, &on_disk, now),
                unreadable,
                held_folders: Vec::new(),
                held_trees: Vec::new(),
                links,
            });
        }
        bail!("its HEAD does not resolve to a commit");
    }
    let mut held_folders = Vec::new();
    if let Some(parent) = parent {
        if let Some(tree) = answers
            .next()
            .flatten()
            .filter(|object| object.kind == "tree")
        {
            held_folders.extend(
                tree_entries(&tree, |mode| mode == "40000")?
                    .into_iter()
                    .map(|name| parent.join(name)),
            );
        }
    }
    let mut held_trees: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for tree in extra_trees {
        let object = answers.next().flatten();
        if let Some(object) = object.filter(|object| object.kind == "tree") {
            let names = tree_entries(&object, |mode| mode == "40000")?;
            held_trees.push((tree.clone(), names));
        }
    }
    let mut files: Vec<File> = Vec::new();
    for ((dir, kind), names) in folders.iter().zip(&on_disk) {
        let tree = answers
            .next()
            .flatten()
            .filter(|object| object.kind == "tree");
        let held = tree
            .map(|tree| tree_names(&tree, *kind))
            .transpose()?
            .unwrap_or_default();
        let mut folder: Vec<File> = Vec::new();
        for name in names {
            let path = dir.join(name);
            folder.push(File {
                now: now(&path),
                head: blob(answers.next().flatten()),
                path,
            });
        }
        // What HEAD holds that the folder no longer does: read below.
        for name in held.iter().filter(|name| !names.contains(name)) {
            folder.push(File {
                path: dir.join(name),
                head: None,
                now: None,
            });
        }
        folder.sort_by(|a, b| a.path.cmp(&b.path));
        files.extend(folder);
    }
    let gone: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.head.is_none() && file.now.is_none())
        .map(|(at, _)| at)
        .collect();
    if !gone.is_empty() {
        let requests: Vec<String> = gone
            .iter()
            .map(|at| format!("HEAD:{}", relative(&files[*at].path)))
            .collect();
        for (at, object) in gone.iter().zip(repository.cat_file(&requests)?) {
            files[*at].head = blob(object);
            // A folder that could not be listed, or a link: its files taken
            // as HEAD holds them, which is what is read either way.
            if blind(&files[*at].path) {
                files[*at].now = files[*at].head.clone().map(Ok);
            }
        }
        // A name the tree holds that is no file after all holds nothing.
        files.retain(|file| file.head.is_some() || file.now.is_some());
    }
    Ok(Snapshot {
        files,
        unreadable,
        held_folders,
        held_trees,
        links,
    })
}

/// The first link on the way from `root` down to `path`, `path` itself
/// included: the folders between them, or it. `None` past what exists, or
/// when `path` is not inside `root`.
pub fn link_on_way(root: &Path, path: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(root).ok()?;
    let mut at = root.to_path_buf();
    for part in rest.components() {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => return Some(at),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

/// The bytes of the file at `path`, never through a link: one is an error
/// that says so; `None` when there is no such file.
fn read_no_link(path: &Path) -> Option<std::result::Result<Vec<u8>, String>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Some(Err("is a link, which is not read".to_owned()))
        }
        Err(error) => return Some(Err(error.to_string())),
    };
    let mut bytes = Vec::new();
    Some(
        file.read_to_end(&mut bytes)
            .map(|_| bytes)
            .map_err(|error| error.to_string()),
    )
}

/// The files of `folders` as a home with no history holds them: each one
/// the folder holds is new.
fn unborn(
    folders: &[(PathBuf, Kind)],
    on_disk: &[Vec<String>],
    now: impl Fn(&Path) -> Option<std::result::Result<Vec<u8>, String>>,
) -> Vec<File> {
    folders
        .iter()
        .zip(on_disk)
        .flat_map(|((dir, _), names)| {
            names.iter().map(|name| {
                let path = dir.join(name);
                File {
                    now: now(&path),
                    path,
                    head: None,
                }
            })
        })
        .collect()
}

/// The file names of the folder `dir` that `kind` accepts, sorted, and apart
/// those that are links; none when there is no such folder, and why when it
/// cannot be listed.
fn names_in(dir: &Path, kind: Kind) -> std::result::Result<(Vec<String>, Vec<String>), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()))
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut names: Vec<String> = Vec::new();
    let mut links: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !kind.accepts(&name) {
            continue;
        }
        // What the entry itself is: a link is never followed.
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_symlink() {
            links.push(name);
        } else if file_type.is_file() {
            names.push(name);
        }
    }
    names.sort();
    links.sort();
    Ok((names, links))
}

/// Whether `name` can be a node's file name: a `*.md` whose name does not
/// begin with a dot (an editor's or the system's, `.#x.md`, never a node:
/// an id begins with a letter or a digit).
pub fn node_name(name: &str) -> bool {
    name.ends_with(".md") && !name.starts_with('.') && !name.contains('\n')
}

/// Whether `name` can be an envelope's file name: a `*.json` whose name does
/// not begin with a dot. An envelope's name is its id
/// ([`crate::envelope::file_name`]).
pub fn envelope_name(name: &str) -> bool {
    name.ends_with(".json") && !name.starts_with('.') && !name.contains('\n')
}

/// Which files of a folder a read takes: the node files, or the decision
/// envelopes (CL-02-O O-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Node,
    Envelope,
}

impl Kind {
    fn accepts(self, name: &str) -> bool {
        match self {
            Kind::Node => node_name(name),
            Kind::Envelope => envelope_name(name),
        }
    }
}

/// The file names a tree object holds that `kind` accepts: each blob entry
/// (a file, plain or executable) whose name qualifies.
fn tree_names(tree: &Object, kind: Kind) -> Result<Vec<String>> {
    Ok(
        tree_entries(tree, |mode| matches!(mode, "100644" | "100755"))?
            .into_iter()
            .filter(|name| kind.accepts(name))
            .collect(),
    )
}

/// The names of a tree object's entries whose mode `wanted` takes.
fn tree_entries(tree: &Object, wanted: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut rest = tree.bytes.as_slice();
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|byte| *byte == b' ')
            .context("a tree entry without its mode")?;
        let mode = String::from_utf8_lossy(&rest[..space]).into_owned();
        rest = &rest[space + 1..];
        let nul = rest
            .iter()
            .position(|byte| *byte == 0)
            .context("a tree entry without its name's end")?;
        let name = String::from_utf8_lossy(&rest[..nul]).into_owned();
        rest = rest
            .get(nul + 1 + tree.id_len..)
            .context("a tree entry cut short")?;
        if wanted(&mode) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Each object `git cat-file --batch` printed, in order; `None` for one it
/// says is missing.
fn parse_batch(bytes: &[u8]) -> Result<Vec<Option<Object>>> {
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
        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            out.push(None);
            continue;
        }
        let fields: Vec<&str> = header.split(' ').collect();
        let [id, kind, size] = fields[..] else {
            bail!("git cat-file printed `{header}`");
        };
        let size: usize = size.parse().context("git cat-file printed no size")?;
        let body = bytes
            .get(at..at + size)
            .context("git cat-file printed less than it said")?;
        out.push(Some(Object {
            kind: kind.to_owned(),
            bytes: body.to_vec(),
            id_len: id.len() / 2,
        }));
        at += size + 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The history is read from the home's own repository, whatever the
    /// environment points git at (a hook's object store, say).
    #[test]
    fn the_history_reader_takes_no_repository_from_the_environment() {
        let command = Repository(Path::new("/h")).command();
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
    fn a_batch_is_read_object_by_object() {
        let bytes = b"587b blob 2\nx\n\nHEAD:mine/no pe.md missing\n28ce blob 3\nm\nn\n";
        let objects = parse_batch(bytes).unwrap();
        let texts: Vec<Option<&[u8]>> = objects
            .iter()
            .map(|object| object.as_ref().map(|object| object.bytes.as_slice()))
            .collect();
        assert_eq!(texts, [Some(&b"x\n"[..]), None, Some(&b"m\nn"[..])]);
        assert!(parse_batch(b"587b blob 9\nx\n").is_err());
    }

    #[test]
    fn a_tree_names_its_node_files() {
        let id = [7u8; 20];
        let mut bytes = Vec::new();
        for (mode, name) in [
            ("100644", "a.md"),
            ("40000", "dir.md"),
            ("100755", "b.md"),
            ("100644", ".#c.md"),
            ("120000", "link.md"),
            ("100644", "notes.txt"),
        ] {
            bytes.extend(format!("{mode} {name}\0").as_bytes());
            bytes.extend(id);
        }
        let tree = Object {
            kind: "tree".to_owned(),
            bytes,
            id_len: 20,
        };
        assert_eq!(tree_names(&tree, Kind::Node).unwrap(), ["a.md", "b.md"]);
        assert_eq!(
            tree_names(&tree, Kind::Envelope).unwrap(),
            Vec::<String>::new()
        );
        let cut = Object {
            bytes: tree.bytes[..tree.bytes.len() - 3].to_vec(),
            ..tree
        };
        assert!(tree_names(&cut, Kind::Node).is_err());
    }

    #[test]
    fn a_file_differs_from_head_by_its_text() {
        let file = |head: Option<&str>, now: Option<&str>| File {
            path: PathBuf::from("/h/mine/x.md"),
            head: head.map(|head| head.as_bytes().to_vec()),
            now: now.map(|now| Ok(now.as_bytes().to_vec())),
        };
        assert_eq!(file(Some("a"), Some("a")).change(), None);
        assert_eq!(file(Some("a"), Some("b")).change(), Some(Change::Changed));
        assert_eq!(file(Some("a"), None).change(), Some(Change::Deleted));
        assert_eq!(file(None, Some("a")).change(), Some(Change::New));
    }
}
