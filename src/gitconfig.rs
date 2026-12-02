//! What ohjaa reads of git's config and layout: the global excludes file
//! (where `apply` keeps its ignore block), and a checkout's common directory
//! from its files.
//!
//! Facts are read once and passed down: the global config in one `git config
//! --global --includes -z --list --show-origin`, and the common directory
//! from the repository's layout.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::home;
use crate::knowledge::{config_home, expand_home};
use crate::process;

/// The environment a git run of ohjaa's own must not inherit from whatever
/// started ohjaa (git sets these for its hooks and aliases): it would point
/// git at another repository, index or object store. The one list every git
/// of ohjaa's own clears ([`isolate`]).
pub const REPOSITORY_VARS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Config the environment gives git as `git -c` does, named outright.
const INJECTED_CONFIG: [&str; 3] = ["GIT_CONFIG", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"];

/// Remove from `command` what would point ohjaa's git elsewhere: every one
/// of [`REPOSITORY_VARS`], and config the environment injects (a parent
/// git's `-c`, `GIT_CONFIG_KEY_<n>`). Where the person keeps their own
/// config (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`)
/// stays theirs: their identity is read from it.
pub fn isolate(command: &mut Command) -> &mut Command {
    for var in REPOSITORY_VARS.iter().chain(&INJECTED_CONFIG) {
        command.env_remove(var);
    }
    for (var, _) in std::env::vars_os() {
        if injected_config(&var.to_string_lossy()) {
            command.env_remove(var);
        }
    }
    command
}

/// Whether `name` gives git config from the environment, as `git -c` does.
fn injected_config(name: &str) -> bool {
    INJECTED_CONFIG.contains(&name)
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

/// One setting of a `git config -z --list` listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// `file:<path>` and the like, with `--show-origin`.
    pub origin: Option<String>,
    /// As git prints it: section and name lower case, subsection as written.
    pub key: String,
    pub value: String,
}

/// A `git config -z --list [--show-origin]` listing, in git's order (the
/// last of a key is the one that applies).
#[derive(Debug, Default, Clone)]
pub struct Listing(pub Vec<Setting>);

impl Listing {
    pub fn parse(text: &str, with_origin: bool) -> Listing {
        let mut settings = Vec::new();
        let mut origin = None;
        for token in text.split('\0') {
            if with_origin && origin.is_none() {
                origin = Some(token.to_owned());
                continue;
            }
            if token.is_empty() && origin.is_none() {
                continue;
            }
            let (key, value) = token.split_once('\n').unwrap_or((token, ""));
            if !key.is_empty() {
                settings.push(Setting {
                    origin: origin.take(),
                    key: key.to_owned(),
                    value: value.to_owned(),
                });
            }
            origin = None;
        }
        Listing(settings)
    }

    pub fn last(&self, key: &str) -> Option<&Setting> {
        self.0.iter().rev().find(|setting| setting.key == key)
    }
}

/// Run git, returning stdout as it is, or why it failed.
fn listing_of(mut command: Command, args: &[&str]) -> Result<std::result::Result<String, String>> {
    let output = process::run(&mut command, None, process::LOCAL).context("cannot run git")?;
    if output.status.success() {
        return Ok(Ok(output.stdout_text()));
    }
    let _ = args;
    Ok(Err(output.failure_detail()))
}

/// The files `git config --global` reads: `$GIT_CONFIG_GLOBAL`, else
/// `~/.gitconfig` and `$XDG_CONFIG_HOME/git/config`.
pub fn global_files() -> Result<Vec<PathBuf>> {
    if let Some(file) = std::env::var_os("GIT_CONFIG_GLOBAL").filter(|f| !f.is_empty()) {
        return Ok(vec![PathBuf::from(file)]);
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set")?;
    Ok(vec![
        home.join(".gitconfig"),
        config_home()?.join("git").join("config"),
    ])
}

/// Git's global config, read once: every setting, includes followed. Read
/// outside every repository, so no repository's `includeIf` counts as
/// global.
#[derive(Debug, Default)]
pub struct GlobalFacts {
    pub listing: Listing,
}

impl GlobalFacts {
    pub fn read() -> Result<GlobalFacts> {
        let args = [
            "config",
            "--global",
            "--includes",
            "-z",
            "--list",
            "--show-origin",
        ];
        let mut command = Command::new("git");
        command.args(args).current_dir("/");
        isolate(&mut command);
        let files = global_files()?;
        let listing = match listing_of(command, &args)? {
            Ok(text) => Listing::parse(&text, true),
            // No global config file at all is an empty one.
            Err(_) if files.iter().all(|file| !file.exists()) => Listing::default(),
            Err(why) => bail!("git config --global --includes --list failed: {why}"),
        };
        Ok(GlobalFacts { listing })
    }

    /// Git's global excludes file: `core.excludesFile` when set, else
    /// `$XDG_CONFIG_HOME/git/ignore`, else `~/.config/git/ignore`.
    pub fn excludes_file(&self) -> Result<PathBuf> {
        match self
            .listing
            .last("core.excludesfile")
            .filter(|setting| !setting.value.is_empty())
        {
            Some(setting) => Ok(expand_home(&setting.value)),
            None => Ok(config_home()?.join("git").join("ignore")),
        }
    }
}

pub fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The work tree's root and the common git directory of the repository at
/// or above `start`: the nearest directory holding `.git`, read from its
/// layout, not above a `GIT_CEILING_DIRECTORIES` entry. Git is asked (one
/// process) only when the layout does not say, or `GIT_DIR` /
/// `GIT_WORK_TREE` point elsewhere.
pub fn repo_at(start: &Path) -> Result<(PathBuf, PathBuf)> {
    let start = home::absolute(start.to_path_buf());
    let set = |var: &str| std::env::var_os(var).is_some_and(|value| !value.is_empty());
    if !set("GIT_DIR") && !set("GIT_WORK_TREE") {
        let ceilings: Vec<PathBuf> = std::env::var_os("GIT_CEILING_DIRECTORIES")
            .map(|value| std::env::split_paths(&value).collect())
            .unwrap_or_default();
        for dir in start.ancestors() {
            if dir != start && ceilings.iter().any(|ceiling| home::same_path(ceiling, dir)) {
                break;
            }
            if dir.join(".git").exists() {
                if let Some(common) = common_dir_in(dir) {
                    return Ok((dir.to_path_buf(), common));
                }
                break;
            }
        }
    }
    let text = home::git_value(
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
        Some(&start),
    )
    .with_context(|| format!("{} is not inside a git repository", start.display()))?
    .with_context(|| format!("{} is not inside a git repository", start.display()))?;
    let mut lines = text.lines();
    match (lines.next(), lines.next()) {
        (Some(top), Some(common)) => Ok((PathBuf::from(top), PathBuf::from(common))),
        _ => bail!("git named no work tree for {}", start.display()),
    }
}

/// The common git directory of the checkout at `cwd`, as git's on-disk
/// layout names it (gitrepository-layout(5)): `cwd/.git` is the git
/// directory, or a `gitdir: <path>` file names it, and a git directory with
/// a `commondir` file shares that one's. `None` when the layout does not
/// say, and git must be asked.
pub fn common_dir_in(cwd: &Path) -> Option<PathBuf> {
    let dot_git = cwd.join(".git");
    let git_dir = if std::fs::metadata(&dot_git).ok()?.is_dir() {
        dot_git
    } else {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        cwd.join(text.strip_prefix("gitdir:")?.trim())
    };
    // A git directory has its HEAD: a bare `.git` folder says nothing.
    if !git_dir.join("HEAD").is_file() {
        return None;
    }
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => git_dir.join(common.trim()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir,
        Err(_) => return None,
    };
    // Canonical, so a linked worktree's `.git/worktrees/<name>/../..` is the
    // main checkout's `.git` by name. A folder the layout names that is not
    // there says nothing: git is asked.
    std::fs::canonicalize(common).ok()
}

/// The Git repository `path` lies in, canonical. A path not created yet (a
/// file the agent will write) is looked up from its nearest existing
/// directory. `None` when that directory is not inside a repository.
pub fn repo_of(path: &Path) -> Option<PathBuf> {
    let dir = path.ancestors().find(|dir| dir.is_dir())?;
    let mut command = repo_of_command(dir);
    let output = process::run(&mut command, None, process::LOCAL).ok()?;
    if !output.status.success() {
        return None;
    }
    std::fs::canonicalize(output.stdout_text().trim()).ok()
}

/// `git rev-parse --show-toplevel` in `dir`, isolated: the folder named is
/// the one asked about, never the repository the environment names.
fn repo_of_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"]);
    isolate(&mut command);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleared(command: &Command, var: &str) -> bool {
        command
            .get_envs()
            .any(|(key, value)| key == var && value.is_none())
    }

    /// Whatever the environment points git at (a hook's `GIT_DIR`, its
    /// object store, config given with `-c`), ohjaa's own git takes none of
    /// it; where the person keeps their own config stays theirs.
    #[test]
    fn ohjaas_git_takes_no_repository_or_injected_config_from_the_environment() {
        let mut command = Command::new("git");
        isolate(&mut command);
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_NAMESPACE",
            "GIT_PREFIX",
            "GIT_CONFIG",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
        ] {
            assert!(cleared(&command, var), "{var} is cleared");
        }
        for (var, injected) in [
            ("GIT_CONFIG_KEY_0", true),
            ("GIT_CONFIG_VALUE_12", true),
            ("GIT_CONFIG_GLOBAL", false),
            ("GIT_CONFIG_SYSTEM", false),
            ("GIT_CONFIG_NOSYSTEM", false),
        ] {
            assert_eq!(injected_config(var), injected, "{var}");
        }
        // The `--repo` lookup is ohjaa's own git.
        assert!(cleared(&repo_of_command(Path::new("/")), "GIT_DIR"));
        assert!(cleared(
            &repo_of_command(Path::new("/")),
            "GIT_OBJECT_DIRECTORY"
        ));
    }

    #[test]
    fn the_common_dir_is_read_from_the_layout_git_wrote() {
        let root = std::env::temp_dir().join(format!("ohjaa-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("main");
        let linked = root.join("linked");
        std::fs::create_dir_all(main.join(".git/worktrees/linked")).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        for git_dir in [".git", ".git/worktrees/linked"] {
            std::fs::write(main.join(git_dir).join("HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        // A linked worktree, written with relative paths (`--relative-paths`).
        std::fs::write(
            linked.join(".git"),
            "gitdir: ../main/.git/worktrees/linked\n",
        )
        .unwrap();
        std::fs::write(main.join(".git/worktrees/linked/commondir"), "../..\n").unwrap();
        let canonical = |path: PathBuf| std::fs::canonicalize(path).unwrap();
        let common = canonical(main.join(".git"));
        let found = |cwd: &Path| common_dir_in(cwd).map(canonical);
        assert_eq!(found(&main), Some(common.clone()), "the main checkout");
        assert_eq!(found(&linked), Some(common.clone()), "a linked worktree");
        assert_eq!(found(&root), None, "no layout here: ask git");
        let hollow = root.join("hollow");
        std::fs::create_dir_all(hollow.join(".git")).unwrap();
        assert_eq!(found(&hollow), None, "a `.git` with no HEAD: ask git");
        // As it is, not only once resolved: a linked worktree's `commondir`
        // (`../..`) never stays in the path, so the folder it names is the
        // main checkout's `.git` by its own name.
        for cwd in [&main, &linked] {
            let common_dir = common_dir_in(cwd).unwrap();
            assert_eq!(common_dir, common, "{}", cwd.display());
            assert_eq!(common_dir.file_name().unwrap(), ".git");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn listings_are_read_with_and_without_origins() {
        let global = Listing::parse(
            "file:/h/.gitconfig\0core.hookspath\n~/h\0file:/h/inc\0core.excludesfile\n~/x\0\
             file:/h/.gitconfig\0url.git@github.com:.insteadof\ngh:\0file:/h/.gitconfig\0flag.bare\0",
            true,
        );
        assert_eq!(global.0.len(), 4);
        assert_eq!(global.0[1].origin.as_deref(), Some("file:/h/inc"));
        assert_eq!(global.last("core.excludesfile").unwrap().value, "~/x");
        assert_eq!(global.last("flag.bare").unwrap().value, "");
    }
}
