//! The workflow home: `$XDG_CONFIG_HOME/ohjaa` (else `~/.config/ohjaa`).
//!
//! ```text
//! ~/.config/ohjaa/
//!   mine/ machine/   the person's and this machine's knowledge
//!   lessons/<clone>/ each repository's accepted knowledge
//!   decisions/<scope>/…  the decision envelopes (CL-02-O O-1)
//!   applied.toml     what apply changed, for `apply --undo`
//!   .git/            the home's history: a local repository, never pushed,
//!                    one commit per decision and per apply ([`commit`]);
//!                    what its HEAD holds is what is delivered
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::knowledge::config_home;
use crate::process;

/// `$XDG_CONFIG_HOME/ohjaa`, else `~/.config/ohjaa`.
pub fn ohjaa_home() -> Result<PathBuf> {
    Ok(config_home()?.join("ohjaa"))
}

/// Run git and return its trimmed stdout, `Ok(None)` when it exits 1 (git
/// config's "not set"), an error otherwise.
pub fn git_value(args: &[&str], cwd: Option<&Path>) -> Result<Option<String>> {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    value_of(&mut command, args)
}

pub fn value_of(command: &mut Command, args: &[&str]) -> Result<Option<String>> {
    let output = process::run(command, None, process::LOCAL).context("cannot run git")?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout_text().trim().to_owned())),
        Some(1) if output.stderr.is_empty() => Ok(None),
        _ => bail!("git {} failed: {}", args.join(" "), output.failure_detail()),
    }
}

/// How long a change to the home waits for another ohjaa's to finish.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The home's repository folders, from the file system: where its own
/// files go (`git dir`) and where git reads its excludes (`common dir`).
/// `.git` itself, or, when `.git` is a file (a worktree, a submodule), the
/// folder it names and, for a worktree, the common folder that one names.
fn repository_dirs(home: &Path) -> (PathBuf, PathBuf) {
    let dot_git = home.join(".git");
    let named = |base: &Path, file: &Path, prefix: &str| -> Option<PathBuf> {
        let text = std::fs::read_to_string(file).ok()?;
        let named = text
            .trim()
            .strip_prefix(prefix)
            .unwrap_or(text.trim())
            .trim();
        (!named.is_empty()).then(|| base.join(named))
    };
    let Some(git_dir) = dot_git
        .is_file()
        .then(|| named(home, &dot_git, "gitdir:"))
        .flatten()
    else {
        return (dot_git.clone(), dot_git);
    };
    let common = named(&git_dir, &git_dir.join("commondir"), "").unwrap_or_else(|| git_dir.clone());
    (git_dir, common)
}

/// The home's lock, in its repository's own folder (made, when missing,
/// before the repository is), never in the files the history holds: one
/// ohjaa at a time changes the home and commits it, so each decision, apply
/// and adopt is one commit holding its own change, and the agents' block is
/// rendered from what was just decided. A change that has to wait says so;
/// if the wait expires, do not risk mixing two decisions in one commit.
pub fn lock(home: &Path) -> Result<process::FileLock> {
    let path = repository_dirs(home).0.join("ohjaa.lock");
    process::lock_file(&path, std::time::Duration::ZERO).or_else(|error| {
        if !error.is::<process::Busy>() {
            return Err(error);
        }
        eprintln!(
            "ohjaa: waiting for another ohjaa's change to the home ({}) to finish",
            path.display()
        );
        process::lock_file(&path, LOCK_WAIT)
    })
}

const EXCLUDE_BEGIN: &str = "# >>> ohjaa: the home's history holds only what ohjaa keeps here";
const EXCLUDE_END: &str = "# <<< ohjaa";
/// Everything is left out, then what ohjaa keeps in the home is let in
/// (the knowledge scopes, the decision envelopes and apply's record), and
/// what an editor, the Finder or a half-done write leaves among those is
/// left out again.
const EXCLUDE: &[&str] = &[
    "/*",
    "!/mine/",
    "!/machine/",
    "!/lessons/",
    "!/decisions/",
    "!/applied.toml",
    "*.tmp",
    ".*.ohjaa-*",
    ".*.sw?",
    "*~",
    ".#*",
    "\\#*#",
    ".DS_Store",
];

fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// `now` with the allowlist's marked block taken out (and the newline after
/// it), and where it was; `None` when there is none.
fn without_allowlist(now: &str) -> Option<(String, usize)> {
    match (now.find(EXCLUDE_BEGIN), now.find(EXCLUDE_END)) {
        (Some(start), Some(end)) if end > start => {
            let after = &now[end + EXCLUDE_END.len()..];
            let after = after.strip_prefix('\n').unwrap_or(after);
            Some((format!("{}{after}", &now[..start]), start))
        }
        _ => None,
    }
}

/// The allowlist, as a marked block beside anything else in the file git
/// reads it from, kept untracked so the home needs no file of its own: the
/// home's repository's own `info/exclude`, which outranks the person's own
/// excludes file, read below it. A home that is a linked worktree keeps it in
/// its own worktree folder instead (`ohjaa.exclude`), and that file is
/// returned, to give `git add` as its excludes file: git reads the common
/// folder's `info/exclude` for every worktree of the repository, and the
/// allowlist begins by leaving out everything. That file holds the person's
/// own excludes (`person`, read for each commit) and then the allowlist: as
/// the last pattern that matches decides, the allowlist decides wherever it
/// matches, and the person's patterns everywhere else, as they would below
/// `info/exclude`. A block an earlier ohjaa wrote in the shared file is
/// taken out.
fn keep_out_strays(
    home: &Path,
    person: impl FnOnce() -> Result<String>,
) -> Result<Option<PathBuf>> {
    let (git_dir, common) = repository_dirs(home);
    let shared = common.join("info").join("exclude");
    let block = format!("{EXCLUDE_BEGIN}\n{}\n{EXCLUDE_END}\n", EXCLUDE.join("\n"));
    if git_dir != common {
        let now = read_or_empty(&shared)?;
        if let Some((without, _)) = without_allowlist(&now) {
            write_file(&shared, &without, None)?;
        }
        let path = git_dir.join("ohjaa.exclude");
        let mut person = person()?;
        if !person.is_empty() && !person.ends_with('\n') {
            person.push('\n');
        }
        let new = format!(
            "# Written by ohjaa for each commit in its home: the person's own excludes, then\n\
             # the allowlist, which decides wherever it matches.\n{person}{block}"
        );
        if read_or_empty(&path)? != new {
            write_file(&path, &new, None)?;
        }
        return Ok(Some(path));
    }
    let now = read_or_empty(&shared)?;
    let new = match without_allowlist(&now) {
        Some((without, at)) => format!("{}{block}{}", &without[..at], &without[at..]),
        None if now.is_empty() || now.ends_with('\n') => format!("{now}{block}"),
        None => format!("{now}\n{block}"),
    };
    if new != now {
        write_file(&shared, &new, None)?;
    }
    Ok(None)
}

/// The person's own excludes file, as git finds it for the home: its
/// `core.excludesFile` (from any of git's configs), else git's default,
/// `$XDG_CONFIG_HOME/git/ignore`, else `~/.config/git/ignore`; its text, or
/// nothing when there is none. One git process.
fn person_excludes(home: &Path) -> Result<String> {
    let args = ["config", "--path", "--get", "core.excludesFile"];
    let mut command = Command::new("git");
    command
        .arg("--git-dir")
        .arg(home.join(".git"))
        .args(args)
        .current_dir(home);
    crate::gitconfig::isolate(&mut command);
    let file = match value_of(&mut command, &args)? {
        Some(file) => Some(PathBuf::from(file)),
        None => std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|home| !home.is_empty())
                    .map(|home| PathBuf::from(home).join(".config"))
            })
            .map(|dir| dir.join("git").join("ignore")),
    };
    match file {
        Some(file) => read_or_empty(&file),
        None => Ok(String::new()),
    }
}

/// What the home's git is run with, every time, so that nothing it can start
/// beside itself outlives it: the home's lock is held by that git
/// ([`home_git`]), and a process left running would hold up every later
/// change to the home. Nothing here changes what is committed.
const HOME_GIT: &[&str] = &[
    // No signing: gpg starts its agent, which lives on, and a prompt must
    // not hold up a decision. Nothing verifies a local history.
    "commit.gpgsign=false",
    // No fsmonitor: git's own daemon (`core.fsmonitor=true`) detaches and
    // lives on, and a command there is run with git's stdin, the lock.
    "core.fsmonitor=false",
    // No hook from a hooks folder: the home's own, one a template copied,
    // or one git's config names. (The home is made with no template.)
    "core.hooksPath=/dev/null",
    // No automatic gc or maintenance, which run detached by default
    // (gc.autoDetach, maintenance.autoDetach). Turned off, not kept in the
    // foreground: a history this small never needs either, and a run in the
    // foreground would hold the lock for as long as it takes.
    "gc.auto=0",
    "maintenance.auto=false",
    // No hook from git's config (`hook.<name>.command`) for any event an
    // init, an add or a commit fires, where git has this switch (after
    // 2.54). An older git runs such a hook with /dev/null as its stdin, so
    // nothing it leaves holds the lock.
    "hook.pre-commit.enabled=false",
    "hook.prepare-commit-msg.enabled=false",
    "hook.commit-msg.enabled=false",
    "hook.post-commit.enabled=false",
    "hook.post-index-change.enabled=false",
    "hook.reference-transaction.enabled=false",
];

/// `git <args>` in the home, with [`HOME_GIT`]; with `repository`, on the
/// home's own repository whatever git would find from there (an enclosing
/// dotfiles repository, say). It holds the home's lock too, when ohjaa
/// holds it, as its stdin ([`process::FileLock::as_stdin`]): a git that
/// outlives a killed ohjaa still commits under it, and what git starts with
/// a stdin of its own does not hold it.
fn home_git(
    home: &Path,
    args: &[&str],
    repository: bool,
    lock: Option<&process::FileLock>,
) -> Result<()> {
    let mut command = Command::new("git");
    if repository {
        command
            .arg("--git-dir")
            .arg(home.join(".git"))
            .arg("--work-tree")
            .arg(home);
    }
    for setting in HOME_GIT {
        command.args(["-c", setting]);
    }
    command.args(args).current_dir(home);
    crate::gitconfig::isolate(&mut command);
    let output = match lock {
        Some(lock) => {
            let stdin = lock.as_stdin().context("cannot give git the home's lock")?;
            process::run_with_stdin(&mut command, stdin, process::LOCAL)
        }
        None => process::run(&mut command, None, process::LOCAL),
    }
    .context("cannot run git")?;
    if !output.status.success() {
        // Named by its subcommand, after any `-c <setting>`.
        let mut named = args;
        while let ["-c", _, rest @ ..] = named {
            named = rest;
        }
        bail!(
            "git {} failed: {}",
            named.first().copied().unwrap_or_default(),
            output.failure_detail()
        );
    }
    Ok(())
}

/// The home's history: `paths`, the files in the home one decision or apply
/// changed, and nothing else, committed as one commit with `message` (empty
/// when they are none, or as the history holds them), under the home's
/// [`lock`], which the caller holds and passes (`None` when it went on
/// without it), so each git here holds it too. A file nobody decided (one
/// written into `mine/` by hand, an edit, whatever is staged) is never
/// committed with it: what the history holds is what agents get. A path
/// that is gone must be one the history or the index holds. The home is a
/// local git repository (no remote; ohjaa never pushes), made by its first
/// commit unless the home already is one; the allowlist in its
/// `info/exclude` keeps a stray file out of a `git add` there. A commit is
/// the person's, with the identity any commit of theirs takes from git's
/// config, and never signed: nothing verifies a local history, and a
/// signing prompt must not hold up a decision. Two git processes (`add`,
/// `commit`; one when `paths` is empty), and `init` once before the first; a
/// history this small never needs git's maintenance. A failure is the
/// caller's to say.
pub fn commit(
    home: &Path,
    message: &str,
    lock: Option<&process::FileLock>,
    paths: &[PathBuf],
) -> Result<()> {
    let dot_git = home.join(".git");
    // A `.git` folder without HEAD holds only the home's lock: no repository yet.
    if !dot_git.is_file() && !dot_git.join("HEAD").exists() {
        std::fs::create_dir_all(home)
            .with_context(|| format!("cannot create {}", home.display()))?;
        // No template (`init.templateDir`): no hook is copied in.
        home_git(home, &["init", "-q", "--template="], false, lock)?;
    }
    let excludes = keep_out_strays(home, || person_excludes(home))?
        .map(|file| format!("core.excludesFile={}", file.display()));
    // Each path by name, as it is: no pattern in it means more.
    let named: Vec<String> = paths
        .iter()
        .filter_map(|path| path.strip_prefix(home).ok())
        .map(|path| format!(":(literal){}", path.display()))
        .collect();
    if !named.is_empty() {
        let mut add: Vec<&str> = Vec::new();
        if let Some(excludes) = &excludes {
            add.extend(["-c", excludes]);
        }
        add.extend(["add", "-A", "--"]);
        add.extend(named.iter().map(String::as_str));
        home_git(home, &add, true, lock)?;
    }
    // `--only`: these paths as they are now, and whatever else is staged
    // left out; with none, an empty commit that records the decision.
    let mut commit = vec![
        "commit",
        "-q",
        "--allow-empty",
        "--only",
        "-m",
        message,
        "--",
    ];
    commit.extend(named.iter().map(String::as_str));
    home_git(home, &commit, true, lock)
}

/// [`commit`] of `paths`, said by `who`: what was committed on stdout, or on
/// stderr why nothing was. Never an error: what was changed stands either
/// way.
pub fn commit_and_say(
    home: &Path,
    message: &str,
    who: &str,
    lock: Option<&process::FileLock>,
    paths: &[PathBuf],
) {
    let subject = message.lines().next().unwrap_or_default();
    match commit(home, message, lock, paths) {
        Ok(()) => println!("{who}: committed in {}: {subject}", home.display()),
        Err(error) => eprintln!(
            "{who}: warning: \"{subject}\" stands, but is not in the history of {}: {error:#}; \
             the next commit there takes it in",
            home.display()
        ),
    }
}

/// zsh's startup file: `$ZDOTDIR/.zshrc`, else `~/.zshrc`.
pub fn zshrc() -> Result<PathBuf> {
    let dir = std::env::var_os("ZDOTDIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from)
        })
        .context("HOME is not set")?;
    Ok(dir.join(".zshrc"))
}

/// `path` made absolute against the current directory, never resolved.
pub fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// Two paths name the same place, whether or not either exists.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let clean = |path: &Path| {
        std::fs::canonicalize(path).unwrap_or_else(|_| {
            PathBuf::from(path.to_string_lossy().trim_end_matches('/').to_owned())
        })
    };
    clean(a) == clean(b)
}

/// Replace `path`'s contents without a moment where it is half written. A
/// symbolic link (a dotfiles checkout) is written through, never replaced,
/// and the file keeps its permissions.
pub fn write_file(path: &Path, contents: &str, mode: Option<u32>) -> Result<()> {
    write_checked(path, contents, mode, |_| Ok(()))
}

/// [`write_file`], with `check` run on the written temporary file before it
/// replaces `path`; a failed check leaves `path` as it was.
///
/// The write is anchored at the target's parent directory, pinned to the
/// identity read after the canonicalization: a directory swapped since is
/// refused. The temporary file is uniquely named and opened no-follow, the
/// mode is applied by `fchmod` on the held file before any content is
/// written, and the publish is dirfd-relative, so no pathname swap can
/// redirect it. A link that appears at the destination after the
/// canonicalization is refused, not replaced; a destination another writer
/// created meanwhile is never clobbered.
pub fn write_checked(
    path: &Path,
    contents: &str,
    mode: Option<u32>,
    check: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    // A symbolic link (a dotfiles checkout) is written through, never
    // replaced: the target is canonicalized here, as policy, and the write
    // then goes to that canonical path through the no-follow core. When the
    // file does not exist yet, the canonicalization fails, so the directory
    // is canonicalized instead and the name joined: a first write into a
    // dotfiles directory that is itself a link still goes through the
    // person's own link rather than being refused by the no-follow anchor.
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(_) => match path
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
        {
            Some(dir) => dir.join(path.file_name().unwrap_or_default()),
            None => path.to_path_buf(),
        },
    };
    let dir = target
        .parent()
        .with_context(|| format!("{} has no directory", target.display()))?;
    // Creating the anchor itself is pathname-based (its parent is the
    // person's own directory, the same-UID boundary); the pinned no-follow
    // open right after still refuses a directory swapped since.
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let anchor = crate::nofollow::Anchor {
        path: dir.to_path_buf(),
        identity: crate::nofollow::identity_of(dir)?,
    }
    .open()?;
    let name = target
        .file_name()
        .with_context(|| format!("{} has no file name", target.display()))?;
    // The mode: the parameter, else the destination's own, read without
    // following a link; applied before any content is written.
    #[cfg(unix)]
    let mode = mode.or_else(|| {
        anchor
            .metadata_at(name)
            .ok()
            .flatten()
            .map(|meta| meta.mode)
    });
    #[cfg(not(unix))]
    let _ = mode;
    match crate::nofollow::publish_in_checked(
        &anchor,
        name,
        &target,
        contents.as_bytes(),
        true,
        crate::nofollow::PublishMode::Exact(mode),
        check,
    )? {
        true => Ok(()),
        false => Err(crate::knowledge::NotDone(format!(
            "nothing is written: {} changed while it was being written",
            target.display()
        ))
        .into()),
    }
}

/// Remove `path`, dirfd-relative below its parent anchor, so no pathname
/// swap can redirect the removal. A file already gone is not an error; a
/// parent that is a link is refused, never followed.
pub fn remove_file(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .with_context(|| format!("{} has no directory", path.display()))?;
    let anchor = crate::nofollow::Anchor::unpinned(parent.to_path_buf()).open()?;
    let name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?;
    match anchor.remove_at(name) {
        Ok(()) => Ok(()),
        Err(error) => {
            let gone = error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            if gone {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// The first `name` on PATH, as the shell finds it: made absolute, never
/// resolved, so `~/.cargo/bin/ohjaa` stays that and a reinstall keeps the
/// launcher line working.
pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| crate::gitconfig::executable(path))
        .map(|path| std::path::absolute(&path).unwrap_or(path))
}

/// `path` quoted for a POSIX shell.
pub fn quote_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first write into a dotfiles directory that is itself a link (the
    /// file does not exist yet, so the target cannot be canonicalized):
    /// the write goes through the person's own link, as the dotfiles
    /// policy promises, instead of being refused by the no-follow anchor.
    #[cfg(unix)]
    #[test]
    fn a_first_write_into_a_linked_dotfiles_directory_goes_through_the_link() {
        let dir = std::env::temp_dir().join(format!("ohjaa-linkdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("real-dotfiles");
        std::fs::create_dir_all(&real).unwrap();
        let linked = dir.join(".claude");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let file = linked.join("CLAUDE.md");
        write_file(&file, "# Mine\n", None).unwrap();
        assert_eq!(
            std::fs::read_to_string(real.join("CLAUDE.md")).unwrap(),
            "# Mine\n"
        );
        assert!(
            std::fs::symlink_metadata(&linked)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is written through, never replaced"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A home whose `.git` is a file (a linked worktree of another
    /// repository): the lock goes in the folder it names, and so does the
    /// allowlist, since the common folder's `info/exclude` is read for every
    /// worktree of that repository (#65's re-review); a block an earlier
    /// ohjaa left there is taken out, and the person's own lines stay.
    /// Neither is ever in the files the history holds.
    #[test]
    fn a_home_whose_git_is_a_file_keeps_its_lock_and_allowlist_out_of_its_files() {
        let dir = std::env::temp_dir().join(format!("ohjaa-gitfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, store) = (dir.join("home"), dir.join("store"));
        std::fs::create_dir_all(store.join("worktrees/home")).unwrap();
        std::fs::create_dir_all(store.join("info")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".git"), "gitdir: ../store/worktrees/home\n").unwrap();
        std::fs::write(store.join("worktrees/home/commondir"), "../..\n").unwrap();
        let earlier = format!("{EXCLUDE_BEGIN}\n{}\n{EXCLUDE_END}\n", EXCLUDE.join("\n"));
        std::fs::write(
            store.join("info/exclude"),
            format!("# the person's\n*.log\n{earlier}build/\n"),
        )
        .unwrap();
        let (git_dir, common) = repository_dirs(&home);
        assert_eq!(git_dir, home.join("../store/worktrees/home"));
        assert_eq!(common, home.join("../store/worktrees/home").join("../.."));
        let lock = lock(&home).expect("the lock");
        assert!(store.join("worktrees/home/ohjaa.lock").is_file());
        drop(lock);
        for _ in 0..2 {
            let given = keep_out_strays(&home, || Ok("*.orig".to_owned())).unwrap();
            assert_eq!(given, Some(git_dir.join("ohjaa.exclude")));
        }
        let shared = std::fs::read_to_string(store.join("info/exclude")).unwrap();
        assert_eq!(shared, "# the person's\n*.log\nbuild/\n");
        // The person's own excludes, then the allowlist, which decides
        // wherever it matches.
        let exclude = std::fs::read_to_string(store.join("worktrees/home/ohjaa.exclude")).unwrap();
        assert_eq!(exclude.matches(EXCLUDE_BEGIN).count(), 1, "{exclude}");
        let (person, allowlist) = exclude.split_once(EXCLUDE_BEGIN).unwrap();
        assert!(person.ends_with("\n*.orig\n"), "{exclude}");
        assert!(allowlist.trim_end().ends_with(EXCLUDE_END), "{exclude}");
        let names: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [".git"], "nothing of ohjaa's among the home's files");
        // A plain home: both are its `.git`.
        let plain = dir.join("plain");
        assert_eq!(
            repository_dirs(&plain),
            (plain.join(".git"), plain.join(".git"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
