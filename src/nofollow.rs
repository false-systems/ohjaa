//! Component-wise no-follow resolution for every path ohjaa writes through.
//!
//! WP-01 (#140) refused detected links with point-in-time pathname checks;
//! its own documentation named the residual: a parent or destination
//! pathname swapped after the check could still redirect a write. This
//! module closes that class structurally, per the owner decision recorded
//! in the plan register (WP-01 endgame):
//!
//! - Every write is **anchored** at a trusted root ([`Anchor`]): ohjaa's
//!   own home or state directory, or a repository root a command resolved
//!   and agreed with git earlier in the same run. A from-root walk is
//!   impossible on macOS (`/var`, `/tmp` are themselves links), so callers
//!   supply the anchor.
//! - Below the anchor, [`DirFd::walk`] opens every component with
//!   `openat(O_NOFOLLOW|O_DIRECTORY)`: a link at any component is refused
//!   **at open time**, not by inspection. Missing directories are created
//!   with `mkdirat` in the same walk, so creation cannot be redirected
//!   either.
//! - Once the parent directory is held by descriptor, every operation is
//!   dirfd-relative ([`publish_in`], [`DirFd::remove_at`], …): no pathname
//!   swap of any ancestor can redirect it. `renameat` over a destination
//!   link replaces the link rather than following it, and `linkat` never
//!   clobbers (`EEXIST`).
//! - A repository anchor swapped after discovery is refused by a dev+ino
//!   pin ([`Anchor::identity`]), verified when the anchor is opened; a
//!   pinned anchor whose identity cannot be read is refused, not skipped.
//! - The temporary file's identity is re-verified before the publish, so an
//!   entry swapped for a link mid-write is refused, never published.
//!
//! One window remains by construction: between the final destination check
//! and the `renameat`, a destination symlink installed in that instant is
//! replaced by the rename (its target is never written — rename does not
//! follow it); no syscall offers a rename that fails on a symlink
//! destination.
//!
//! Residuals, documented and unchanged from WP-01's accepted boundary:
//! components **above** an anchor resolve by pathname (the person's own
//! home and config directories — the same-UID boundary); creating an
//! anchor itself is pathname-based; read paths keep WP-01's
//! classification; the home's git history runs git, which resolves its
//! own way. Off unix this module keeps the pathname behavior WP-01
//! shipped (there is no `O_NOFOLLOW` in std there); unix is the hardened
//! platform.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};

use crate::knowledge::NotDone;

/// A trusted root a write is anchored at, optionally pinned to the
/// directory identity discovered earlier in the same run.
pub struct Anchor {
    pub path: PathBuf,
    /// `(dev, ino)` of the anchor as discovered; verified on [`Anchor::open`].
    pub identity: Option<(u64, u64)>,
}

impl Anchor {
    /// An anchor whose identity was not recorded (ohjaa's own homes: their
    /// prefix is the person's own configuration, the same-UID boundary).
    pub fn unpinned(path: PathBuf) -> Anchor {
        Anchor {
            path,
            identity: None,
        }
    }

    /// Open the anchor: never a link itself, and — when pinned — still the
    /// exact directory that was discovered.
    pub fn open(&self) -> Result<DirFd> {
        let dir = DirFd::open_anchor(&self.path)?;
        if let Some(want) = self.identity {
            match dir.identity() {
                Some(got) if got == want => {}
                Some(_) => {
                    return Err(NotDone(format!(
                        "nothing is written: {} changed while it was being written; the directory ohjaa resolved is no longer the one in place",
                        self.path.display()
                    ))
                    .into());
                }
                None => {
                    // On unix the identity read is an fstat on the held
                    // descriptor: None means it failed, and a pinned anchor
                    // that cannot be verified is refused, never silently
                    // proceeds. Off unix there is no identity to read.
                    #[cfg(unix)]
                    return Err(NotDone(format!(
                        "nothing is written: {} cannot be verified; the directory ohjaa resolved is not readable",
                        self.path.display()
                    ))
                    .into());
                }
            }
        }
        Ok(dir)
    }
}

/// The `(dev, ino)` of `path`'s final component, read without following a
/// link: the identity an [`Anchor`] pins. Off unix there is no identity to
/// read (`Ok(None)`); on unix a failed lookup is an error, so a discovery
/// that cannot record the pin refuses instead of silently proceeding
/// unpinned.
pub fn identity_of(path: &Path) -> Result<Option<(u64, u64)>> {
    #[cfg(unix)]
    {
        std::fs::symlink_metadata(path)
            .map(|meta| Some(dev_ino_of(&meta)))
            .with_context(|| format!("cannot read the identity of {}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}

/// What a directory entry is, read without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// The metadata a publication decision needs, from `fstatat`
/// (`AT_SYMLINK_NOFOLLOW`) on unix.
#[derive(Debug, Clone, Copy)]
pub struct EntryMeta {
    pub kind: EntryKind,
    /// Permission bits (`& 0o7777`); 0 off unix, where mode handling is
    /// cfg'd out of the callers anyway.
    pub mode: u32,
    /// `(dev, ino)` of the entry; `None` off unix.
    pub identity: Option<(u64, u64)>,
}

impl EntryMeta {
    pub fn is_file(&self) -> bool {
        self.kind == EntryKind::File
    }

    pub fn is_symlink(&self) -> bool {
        self.kind == EntryKind::Symlink
    }
}

/// The mode a temporary file is created and set with before any content is
/// written.
pub enum PublishMode {
    /// The destination's own mode, read without following a link; a new
    /// destination keeps the system default. (The knowledge core.)
    FromDestination,
    /// An exact mode, or the system default when `None`. (`home::write_file`.)
    Exact(Option<u32>),
}

/// A directory held by descriptor. Every operation through it is relative
/// to the directory **itself**, so swapping any pathname above it cannot
/// redirect the operation. `display` names the directory in error messages
/// only; it is never used to resolve anything.
pub struct DirFd {
    #[cfg(unix)]
    fd: std::os::unix::io::RawFd,
    #[cfg(not(unix))]
    path: PathBuf,
    display: PathBuf,
}

impl DirFd {
    /// Open `path` as an anchor: a single `open(O_NOFOLLOW|O_DIRECTORY)`,
    /// so the anchor itself is never a link. Components above it resolve by
    /// pathname (the documented same-UID residual).
    pub fn open_anchor(path: &Path) -> Result<DirFd> {
        #[cfg(unix)]
        {
            let c = c_string(path.as_os_str())?;
            // SAFETY: `c` is a valid C string; the returned fd is owned here.
            let fd = unsafe {
                libc::open(
                    c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                if is_link_path(path) {
                    return Err(link_refusal(path, "on the way to the target"));
                }
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
            Ok(DirFd {
                fd,
                display: path.to_path_buf(),
            })
        }
        #[cfg(not(unix))]
        {
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(link_refusal(path, "on the way to the target"));
                }
                Ok(meta) if !meta.is_dir() => {
                    bail!("{} is not a directory", path.display());
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot open {}", path.display()));
                }
            }
            Ok(DirFd {
                path: path.to_path_buf(),
                display: path.to_path_buf(),
            })
        }
    }

    /// The `(dev, ino)` of the held directory; `None` off unix.
    pub fn identity(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `stat` is a valid out-buffer; `self.fd` is owned here.
            if unsafe { libc::fstat(self.fd, &mut stat) } == 0 {
                return Some(dev_ino(&stat));
            }
            None
        }
        #[cfg(not(unix))]
        {
            let _ = self;
            None
        }
    }

    /// Walk `rel` component by component, refusing a link at any component
    /// at open time. With `create`, a missing component is made with
    /// `mkdirat` in the same walk. `rel` must be relative and name no
    /// `.`/`..`/root/prefix component.
    pub fn walk(&self, rel: &Path, create: bool) -> Result<DirFd> {
        let components = normal_components(rel)?;
        let mut current = self.dup()?;
        for component in &components {
            match current.open_dir_at(component) {
                Ok(next) => current = next,
                Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
                    current.make_dir_at(component)?;
                    current = current.open_dir_at(component).map_err(|error| {
                        classify_dir_open_error(&current.display, component, error)
                    })?;
                }
                Err(error) => {
                    return Err(classify_dir_open_error(&current.display, component, error));
                }
            }
        }
        Ok(current)
    }

    /// Walk to the parent directory of `rel` and split off its file name:
    /// the `(parent, name)` every publication operates on.
    pub fn walk_to_parent(&self, rel: &Path, create: bool) -> Result<(DirFd, OsString)> {
        let name = rel
            .file_name()
            .with_context(|| format!("{} has no file name", rel.display()))?
            .to_os_string();
        let parent_rel = rel
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(""));
        let parent = self.walk(parent_rel, create)?;
        Ok((parent, name))
    }

    /// Create a uniquely named temporary file beside a destination, with a
    /// no-follow open of its own final component and without reusing another
    /// writer's name. Created with `mode` from the start (umask applies), so
    /// no window exists in which another user could hold it under a more
    /// permissive mode; the caller applies the exact mode by `fchmod` on the
    /// returned file before writing. Returns the temp name (for the
    /// dirfd-relative publish) and the file.
    pub fn create_temp(&self, dest_name: &OsStr, mode: Option<u32>) -> Result<(OsString, File)> {
        for _ in 0..128 {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let temp_name = OsString::from(format!(
                ".{}.ohjaa-{}-{nanos}-{sequence}.tmp",
                dest_name.to_string_lossy(),
                std::process::id()
            ));
            match self.create_file_at(&temp_name, mode) {
                Ok(file) => return Ok((temp_name, file)),
                Err(error) => {
                    if self.is_link_at(&temp_name) || no_follow_open_error(&error) {
                        return Err(link_refusal(
                            &self.display.join(&temp_name),
                            "as a temporary file",
                        ));
                    }
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        // A regular-file collision is safe to retry with a
                        // fresh name; a link was refused above, unopened.
                        continue;
                    }
                    return Err(error).with_context(|| {
                        format!(
                            "cannot create a temporary file in {}",
                            self.display.display()
                        )
                    });
                }
            }
        }
        bail!(
            "cannot create a unique temporary file in {}",
            self.display.display()
        )
    }

    /// The metadata of `name` in this directory, without following a link;
    /// `None` when it does not exist.
    pub fn metadata_at(&self, name: &OsStr) -> Result<Option<EntryMeta>> {
        #[cfg(unix)]
        {
            let c = c_string(name)?;
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `c` and `stat` are valid; `self.fd` is owned here.
            let rc =
                unsafe { libc::fstatat(self.fd, c.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(error).with_context(|| {
                    format!("cannot inspect {}", self.display.join(name).display())
                });
            }
            Ok(Some(entry_meta_from_stat(&stat)))
        }
        #[cfg(not(unix))]
        {
            match std::fs::symlink_metadata(self.path.join(name)) {
                Ok(meta) => Ok(Some(EntryMeta {
                    kind: if meta.file_type().is_symlink() {
                        EntryKind::Symlink
                    } else if meta.is_file() {
                        EntryKind::File
                    } else if meta.is_dir() {
                        EntryKind::Directory
                    } else {
                        EntryKind::Other
                    },
                    mode: 0,
                    identity: None,
                })),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error)
                    .with_context(|| format!("cannot inspect {}", self.path.join(name).display())),
            }
        }
    }

    /// Whether `name` in this directory is a link, without following it.
    pub fn is_link_at(&self, name: &OsStr) -> bool {
        self.metadata_at(name)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.is_symlink())
    }

    /// `renameat`: replace `to` with `from`, both in this directory. A link
    /// at `to` is replaced, never followed.
    pub fn rename_at(&self, from: &OsStr, to: &OsStr) -> Result<()> {
        #[cfg(unix)]
        {
            let from_c = c_string(from)?;
            let to_c = c_string(to)?;
            // SAFETY: both C strings are valid; `self.fd` is owned here.
            if unsafe { libc::renameat(self.fd, from_c.as_ptr(), self.fd, to_c.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error()).with_context(|| {
                    format!("cannot replace {}", self.display.join(to).display())
                });
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::rename(self.path.join(from), self.path.join(to))
                .with_context(|| format!("cannot replace {}", self.path.join(to).display()))
        }
    }

    /// `linkat`: publish `from` as `to` without clobbering — `Ok(false)`
    /// when `to` already exists.
    pub fn link_at(&self, from: &OsStr, to: &OsStr) -> Result<bool> {
        #[cfg(unix)]
        {
            let from_c = c_string(from)?;
            let to_c = c_string(to)?;
            // SAFETY: both C strings are valid; `self.fd` is owned here.
            if unsafe { libc::linkat(self.fd, from_c.as_ptr(), self.fd, to_c.as_ptr(), 0) } != 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::AlreadyExists {
                    return Ok(false);
                }
                return Err(error).with_context(|| {
                    format!("cannot publish {}", self.display.join(to).display())
                });
            }
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            match std::fs::hard_link(self.path.join(from), self.path.join(to)) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                Err(error) => Err(error)
                    .with_context(|| format!("cannot publish {}", self.path.join(to).display())),
            }
        }
    }

    /// `unlinkat`: remove `name` from this directory. Strict: a missing
    /// name is an error (callers that tolerate it map `NotFound`).
    pub fn remove_at(&self, name: &OsStr) -> Result<()> {
        #[cfg(unix)]
        {
            let c = c_string(name)?;
            // SAFETY: `c` is valid; `self.fd` is owned here.
            if unsafe { libc::unlinkat(self.fd, c.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error()).with_context(|| {
                    format!("cannot remove {}", self.display.join(name).display())
                });
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::remove_file(self.path.join(name))
                .with_context(|| format!("cannot remove {}", self.path.join(name).display()))
        }
    }

    /// Open `name` for reading with a no-follow open of its final component;
    /// `Ok(None)` when it does not exist. A link is a visible refusal.
    pub fn read_at(&self, name: &OsStr) -> Result<Option<File>> {
        #[cfg(unix)]
        {
            use std::os::unix::io::FromRawFd as _;
            let c = c_string(name)?;
            // SAFETY: `c` is valid; `self.fd` is owned here; the returned fd
            // is owned by the returned File.
            let fd = unsafe {
                libc::openat(
                    self.fd,
                    c.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }
                if self.is_link_at(name) || no_follow_open_error(&error) {
                    return Err(link_refusal(&self.display.join(name), "in the way"));
                }
                return Err(error)
                    .with_context(|| format!("cannot read {}", self.display.join(name).display()));
            }
            // SAFETY: `fd` was just returned by openat and is owned here.
            Ok(Some(unsafe { File::from_raw_fd(fd) }))
        }
        #[cfg(not(unix))]
        {
            match std::fs::OpenOptions::new()
                .read(true)
                .open(self.path.join(name))
            {
                Ok(file) => Ok(Some(file)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => {
                    if self.is_link_at(name) {
                        return Err(link_refusal(&self.path.join(name), "in the way"));
                    }
                    Err(error)
                        .with_context(|| format!("cannot read {}", self.path.join(name).display()))
                }
            }
        }
    }

    #[cfg(unix)]
    fn create_file_at(&self, name: &OsStr, mode: Option<u32>) -> io::Result<File> {
        use std::os::unix::io::FromRawFd as _;
        let c =
            c_string(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        // SAFETY: `c` is valid; `self.fd` is owned here; the returned fd is
        // owned by the returned File.
        let fd = unsafe {
            libc::openat(
                self.fd,
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                // C variadic promotion: mode_t is u16 on macOS, which cannot
                // be passed to a variadic; the u32 promotes cleanly on both.
                mode.unwrap_or(0o666),
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by openat and is owned here.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    #[cfg(not(unix))]
    fn create_file_at(&self, name: &OsStr, _mode: Option<u32>) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
    }

    #[cfg(unix)]
    fn open_dir_at(&self, name: &OsStr) -> io::Result<DirFd> {
        let c =
            c_string(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        // SAFETY: `c` is valid; `self.fd` is owned here.
        let fd = unsafe {
            libc::openat(
                self.fd,
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(DirFd {
            fd,
            display: self.display.join(name),
        })
    }

    #[cfg(not(unix))]
    fn open_dir_at(&self, name: &OsStr) -> io::Result<DirFd> {
        let path = self.path.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                Err(io::Error::new(io::ErrorKind::Other, "is a link"))
            }
            Ok(meta) if !meta.is_dir() => {
                Err(io::Error::new(io::ErrorKind::Other, "not a directory"))
            }
            Ok(_) => Ok(DirFd {
                display: path.clone(),
                path,
            }),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn make_dir_at(&self, name: &OsStr) -> Result<()> {
        let c = c_string(name)?;
        // SAFETY: `c` is valid; `self.fd` is owned here.
        if unsafe { libc::mkdirat(self.fd, c.as_ptr(), 0o777) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                // A racer made it; the open that follows judges what it is.
                return Ok(());
            }
            return Err(error)
                .with_context(|| format!("cannot create {}", self.display.join(name).display()));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn make_dir_at(&self, name: &OsStr) -> Result<()> {
        std::fs::create_dir(self.path.join(name))
            .or_else(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .with_context(|| format!("cannot create {}", self.path.join(name).display()))
    }

    fn dup(&self) -> Result<DirFd> {
        #[cfg(unix)]
        {
            // Open "." relative to the held descriptor: the same directory,
            // a new descriptor, no pathname involved.
            self.open_dir_at(OsStr::new("."))
                .map_err(anyhow::Error::new)
        }
        #[cfg(not(unix))]
        {
            Ok(DirFd {
                path: self.path.clone(),
                display: self.display.clone(),
            })
        }
    }
}

#[cfg(unix)]
impl Drop for DirFd {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is owned by this value and closed exactly once.
        unsafe { libc::close(self.fd) };
    }
}

impl std::fmt::Debug for DirFd {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DirFd")
            .field("display", &self.display)
            .finish()
    }
}

/// The components of `rel`, which must be relative and name no `.`, `..`,
/// root or prefix component: a lexical containment check cannot see where
/// the system resolves those once directories are created.
fn normal_components(rel: &Path) -> Result<Vec<OsString>> {
    if rel.is_absolute() {
        bail!(
            "{} is absolute; a walk takes a relative path",
            rel.display()
        );
    }
    let mut components = Vec::new();
    for component in rel.components() {
        match component {
            std::path::Component::Normal(name) => components.push(name.to_os_string()),
            other => bail!(
                "{} names {:?}, and ohjaa writes nothing through it; name the target without it",
                rel.display(),
                other
            ),
        }
    }
    Ok(components)
}

/// Publish `bytes` at `name` in the held parent directory: a uniquely named
/// temporary file, written and mode-set before any content is visible, then
/// made visible atomically — by `renameat` when replacing an existing
/// regular file, by `linkat` (never clobbering) otherwise. Every operation
/// is dirfd-relative, so no pathname swap of any ancestor can redirect it.
///
/// Returns `Ok(false)` when another writer appeared at a previously absent
/// destination, or the destination changed underfoot; the caller must not
/// overwrite that writer's file. A link at the destination — at either
/// check — is a visible refusal, never replaced and never followed. A
/// cleanup error after a successful hard link can be returned even though
/// the destination is already visible.
pub fn publish_in(
    parent: &DirFd,
    name: &OsStr,
    display: &Path,
    bytes: &[u8],
    replace: bool,
    mode: PublishMode,
) -> Result<bool> {
    publish_in_checked(parent, name, display, bytes, replace, mode, |_| Ok(()))
}

/// [`publish_in`], with `check` run on the written temporary file (named by
/// its pathname beside the destination) before it is published; a failed
/// check leaves the destination as it was.
pub fn publish_in_checked(
    parent: &DirFd,
    name: &OsStr,
    display: &Path,
    bytes: &[u8],
    replace: bool,
    mode: PublishMode,
    check: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    use std::io::Write as _;

    let existing = parent.metadata_at(name)?;
    if let Some(meta) = &existing {
        if meta.is_symlink() {
            return Err(link_refusal(display, "at the destination"));
        }
        if !meta.is_file() {
            return Err(NotDone(format!(
                "nothing is written: {} is not a regular file",
                display.display()
            ))
            .into());
        }
    }
    if !replace && existing.is_some() {
        return Ok(false);
    }

    // The mode the temporary file is created and set with, before any
    // content is written, so private contents are never held under a more
    // permissive mode than the destination itself, not even for a moment.
    #[cfg(unix)]
    let (create_mode, exact_mode): (Option<u32>, Option<u32>) = match mode {
        PublishMode::FromDestination => {
            let dest = existing.as_ref().map(|meta| meta.mode);
            (dest, dest)
        }
        PublishMode::Exact(mode) => (mode, mode),
    };
    #[cfg(not(unix))]
    let (create_mode, exact_mode): (Option<u32>, Option<u32>) = {
        let _ = &mode;
        (None, None)
    };

    let (temp_name, mut file) = parent.create_temp(name, create_mode)?;
    // The cleanup is armed from the moment the file exists, so every early
    // return below — a failed mode set, a failed identity read, a failed
    // check — removes the temporary file instead of leaving it behind.
    let mut cleanup = TempCleanup {
        parent,
        name: temp_name.clone(),
        armed: true,
    };
    // The temporary file's identity, read from the held descriptor before it
    // is closed: the publish re-verifies the name still names this file, so
    // an entry swapped for a link (or another file) while the bytes were
    // being written is refused, never published.
    #[cfg(unix)]
    let temp_identity: Option<(u64, u64)> = {
        use std::os::unix::fs::MetadataExt as _;
        // A failed read refuses: on unix the verification is always active,
        // never silently disabled by a metadata error.
        let meta = file
            .metadata()
            .with_context(|| format!("cannot read the temporary file for {}", display.display()))?;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let temp_identity: Option<(u64, u64)> = None;
    #[cfg(unix)]
    if let Some(exact) = exact_mode {
        use std::os::unix::fs::PermissionsExt as _;
        // fchmod on the held file: no pathname, no window.
        file.set_permissions(std::fs::Permissions::from_mode(exact))
            .with_context(|| format!("cannot set the mode of {}", display.display()))?;
    }
    #[cfg(not(unix))]
    let _ = exact_mode;
    file.write_all(bytes)
        .with_context(|| format!("cannot write {}", display.display()))?;
    drop(file);

    let temp_path = display
        .parent()
        .map(|parent| parent.join(&temp_name))
        .unwrap_or_else(|| PathBuf::from(&temp_name));
    check(&temp_path)?;

    // The temporary file must still be the file ohjaa wrote: same identity,
    // not a link. A swapped entry is refused, and the cleanup removes what
    // is there only within this held directory.
    match parent.metadata_at(&temp_name)? {
        Some(meta) if meta.is_symlink() => {
            // Not our file anymore: the cleanup stays disarmed so the
            // detected link is left alone, as every link refusal promises.
            cleanup.armed = false;
            return Err(link_refusal(&temp_path, "as a temporary file"));
        }
        Some(meta) if temp_identity.is_some() && meta.identity != temp_identity => {
            cleanup.armed = false;
            return Err(NotDone(format!(
                "nothing is written: the temporary file for {} changed while it was being written",
                display.display()
            ))
            .into());
        }
        None => {
            cleanup.armed = false;
            return Err(NotDone(format!(
                "nothing is written: the temporary file for {} disappeared while it was being written",
                display.display()
            ))
            .into());
        }
        _ => {}
    }

    // The destination may have changed while the temporary file was written.
    // Recheck without following a link, immediately before publishing, on the
    // same held directory: a link installed after the first check is refused,
    // not replaced, and no pathname swap can redirect the publish itself.
    let now = parent.metadata_at(name)?;
    if now.as_ref().is_some_and(|meta| meta.is_symlink()) {
        return Err(link_refusal(display, "at the destination"));
    }
    let replace_existing = replace && existing.is_some();
    if replace_existing {
        match now {
            Some(meta) if meta.is_file() => {
                parent.rename_at(&temp_name, name)?;
                cleanup.armed = false;
                return Ok(true);
            }
            _ => return Ok(false),
        }
    }

    match parent.link_at(&temp_name, name)? {
        true => {
            parent
                .remove_at(&temp_name)
                .with_context(|| format!("cannot remove {}", temp_path.display()))?;
            cleanup.armed = false;
            Ok(true)
        }
        false => {
            // Fresh read: the winner may be a link installed after `now`.
            if parent.is_link_at(name) {
                Err(link_refusal(display, "at the destination"))
            } else {
                Ok(false)
            }
        }
    }
}

/// Removes the temporary file on drop unless disarmed after a successful
/// publish. Dirfd-relative, so cleanup cannot be redirected either.
struct TempCleanup<'a> {
    parent: &'a DirFd,
    name: OsString,
    armed: bool,
}

impl Drop for TempCleanup<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.parent.remove_at(&self.name);
        }
    }
}

/// The refusal every link detection maps to: not done (exit 4), naming the
/// link. `where_` describes the link's role in the message.
fn link_refusal(display: &Path, where_: &str) -> anyhow::Error {
    NotDone(format!(
        "nothing is written: {} is a link {where_}, and ohjaa writes nothing through it",
        display.display()
    ))
    .into()
}

/// Map a failed directory open to the visible refusal when the component is
/// a link (any errno — `ELOOP`, `ENOTDIR` — is judged by what is actually
/// there, without following it), else to the os error.
fn classify_dir_open_error(display: &Path, component: &OsStr, error: io::Error) -> anyhow::Error {
    let path = display.join(component);
    if is_link_path(&path) {
        return link_refusal(&path, "on the way to the target");
    }
    anyhow::Error::new(error).context(format!("cannot open {}", path.display()))
}

fn is_link_path(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

#[cfg(unix)]
fn no_follow_open_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
fn no_follow_open_error(_error: &io::Error) -> bool {
    false
}

#[cfg(unix)]
fn c_string(name: &OsStr) -> Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(name.as_bytes())
        .with_context(|| format!("{:?} names a NUL byte, which no path component can", name))
}

#[cfg(not(unix))]
fn c_string(name: &OsStr) -> Result<std::ffi::CString> {
    std::ffi::CString::new(name.to_string_lossy().as_bytes())
        .with_context(|| format!("{:?} names a NUL byte, which no path component can", name))
}

/// The `(dev, ino)` of a stat, written per platform so no build sees a
/// same-type cast: macOS has `dev_t` as i32 and `ino_t` as u64, Linux has
/// both as u64.
#[cfg(unix)]
fn dev_ino(stat: &libc::stat) -> (u64, u64) {
    #[cfg(target_os = "macos")]
    {
        (stat.st_dev as u64, stat.st_ino)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (stat.st_dev, stat.st_ino)
    }
}

/// The permission bits of a stat, per platform as dev_ino: macOS has
/// `mode_t` as u16 (the cast is needed), Linux as u32 (it is not).
#[cfg(unix)]
fn mode_of(stat: &libc::stat) -> u32 {
    #[cfg(target_os = "macos")]
    {
        (stat.st_mode & 0o7777) as u32
    }
    #[cfg(not(target_os = "macos"))]
    {
        stat.st_mode & 0o7777
    }
}

/// The same for a `std::fs::Metadata` (already `u64` on both platforms).
#[cfg(unix)]
fn dev_ino_of(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (meta.dev(), meta.ino())
}

#[cfg(unix)]
fn entry_meta_from_stat(stat: &libc::stat) -> EntryMeta {
    let kind = match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG => EntryKind::File,
        libc::S_IFDIR => EntryKind::Directory,
        libc::S_IFLNK => EntryKind::Symlink,
        _ => EntryKind::Other,
    };
    EntryMeta {
        kind,
        mode: mode_of(stat),
        identity: Some(dev_ino(stat)),
    }
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn sandbox(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ohjaa-nf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A planted link at any component below the anchor is refused at open
    /// time, in create mode too: the walk never follows it and never creates
    /// anything on its target's side.
    #[test]
    fn a_link_below_the_anchor_is_refused_at_the_walk() {
        let root = sandbox("walk-link");
        let outside = root.join("outside");
        let anchor_path = root.join("anchor");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(anchor_path.join("realdir")).unwrap();
        std::os::unix::fs::symlink(&outside, anchor_path.join("linkdir")).unwrap();
        std::os::unix::fs::symlink(&outside, anchor_path.join("realdir/link2")).unwrap();
        let anchor = Anchor::unpinned(anchor_path).open().unwrap();

        // At the first component, with directory creation on.
        let error = anchor
            .walk_to_parent(Path::new("linkdir/sub/file.md"), true)
            .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(format!("{error:#}").contains("linkdir"), "{error:#}");

        // At a deeper component, below a real directory.
        let error = anchor
            .walk_to_parent(Path::new("realdir/link2/sub/file.md"), true)
            .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(format!("{error:#}").contains("link2"), "{error:#}");

        // Nothing was created on the link target's side.
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    /// A walk names no `..`, no `.`, no absolute path: lexical containment
    /// cannot see where the system resolves those once directories exist.
    #[test]
    fn a_walk_refuses_parent_dir_and_absolute_paths() {
        let root = sandbox("walk-policy");
        let anchor = Anchor::unpinned(root.clone()).open().unwrap();
        assert!(anchor.walk(Path::new("../escape"), true).is_err());
        assert!(anchor.walk(Path::new("./dot"), true).is_err());
        assert!(anchor.walk(&root.join("absolute"), true).is_err());
    }

    /// The money vector: once the parent is held by descriptor, swapping its
    /// pathname cannot redirect the publish. The real directory moves aside
    /// and a link to the attacker's directory takes its place; the write
    /// still lands in the pinned directory, and the attacker's stays empty.
    #[test]
    fn a_parent_swapped_after_the_walk_cannot_redirect_the_publish() {
        let root = sandbox("parent-swap");
        let anchor_path = root.join("anchor");
        let sub = anchor_path.join("sub");
        let moved = anchor_path.join("sub-moved");
        let attacker = root.join("attacker");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&attacker).unwrap();
        let anchor = Anchor::unpinned(anchor_path).open().unwrap();
        let (parent, name) = anchor
            .walk_to_parent(Path::new("sub/file.md"), false)
            .unwrap();

        std::fs::rename(&sub, &moved).unwrap();
        std::os::unix::fs::symlink(&attacker, &sub).unwrap();

        let published = publish_in(
            &parent,
            &name,
            &sub.join("file.md"),
            b"bytes\n",
            true,
            PublishMode::FromDestination,
        )
        .unwrap();
        assert!(published);
        assert_eq!(std::fs::read(moved.join("file.md")).unwrap(), b"bytes\n");
        assert_eq!(std::fs::read_dir(&attacker).unwrap().count(), 0);
    }

    /// The same swap cannot redirect a removal: the file goes from the
    /// pinned directory, and the attacker's namesake survives.
    #[test]
    fn a_parent_swapped_after_the_walk_cannot_redirect_a_removal() {
        let root = sandbox("remove-swap");
        let anchor_path = root.join("anchor");
        let sub = anchor_path.join("sub");
        let moved = anchor_path.join("sub-moved");
        let attacker = root.join("attacker");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&attacker).unwrap();
        std::fs::write(sub.join("victim.md"), b"mine\n").unwrap();
        std::fs::write(attacker.join("victim.md"), b"attacker's\n").unwrap();
        let anchor = Anchor::unpinned(anchor_path).open().unwrap();
        let (parent, _) = anchor
            .walk_to_parent(Path::new("sub/victim.md"), false)
            .unwrap();

        std::fs::rename(&sub, &moved).unwrap();
        std::os::unix::fs::symlink(&attacker, &sub).unwrap();

        parent.remove_at(OsStr::new("victim.md")).unwrap();
        assert!(!moved.join("victim.md").exists());
        assert_eq!(
            std::fs::read(attacker.join("victim.md")).unwrap(),
            b"attacker's\n"
        );
    }

    /// A root replaced after discovery — by a real directory, which
    /// O_NOFOLLOW alone would not catch — is refused by the dev+ino pin.
    #[test]
    fn an_anchor_replaced_after_discovery_is_refused_by_the_pin() {
        let root = sandbox("anchor-pin");
        let anchor_path = root.join("anchor");
        std::fs::create_dir_all(&anchor_path).unwrap();
        let identity = identity_of(&anchor_path)
            .unwrap()
            .expect("unix reads an identity");

        std::fs::rename(&anchor_path, root.join("anchor-moved")).unwrap();
        std::fs::create_dir_all(&anchor_path).unwrap();

        let error = Anchor {
            path: anchor_path,
            identity: Some(identity),
        }
        .open()
        .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(
            format!("{error:#}").contains("changed while it was being written"),
            "{error:#}"
        );
    }

    /// A link installed at the destination while the temporary file was
    /// being written — between the first check and the publish — is refused
    /// and preserved, and its target is never written. The check hook is the
    /// interposition point, so the vector needs no race.
    #[test]
    fn a_link_installed_mid_publish_is_refused_and_preserved() {
        let root = sandbox("dest-link");
        let anchor_path = root.join("anchor");
        let victim = root.join("victim.md");
        std::fs::create_dir_all(&anchor_path).unwrap();
        std::fs::write(&victim, b"precious\n").unwrap();
        let anchor = Anchor::unpinned(anchor_path.clone()).open().unwrap();
        let (parent, name) = anchor.walk_to_parent(Path::new("dest.md"), false).unwrap();
        let display = anchor_path.join("dest.md");

        let error = publish_in_checked(
            &parent,
            &name,
            &display,
            b"evil\n",
            true,
            PublishMode::FromDestination,
            |_temp| {
                std::os::unix::fs::symlink(&victim, &display).unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(
            std::fs::symlink_metadata(&display)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is preserved, not replaced"
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious\n");
    }

    /// The temporary file's entry swapped for a link while the bytes were
    /// being written — at the check hook, the interposition point — is
    /// refused: the link is never published as the destination, and the
    /// link's target is never written.
    #[test]
    fn a_temporary_file_swapped_for_a_link_mid_publish_is_refused() {
        let root = sandbox("temp-swap");
        let anchor_path = root.join("anchor");
        let victim = root.join("victim.md");
        std::fs::create_dir_all(&anchor_path).unwrap();
        std::fs::write(&victim, b"precious\n").unwrap();
        let anchor = Anchor::unpinned(anchor_path.clone()).open().unwrap();
        let (parent, name) = anchor.walk_to_parent(Path::new("dest.md"), false).unwrap();
        let display = anchor_path.join("dest.md");

        let swapped = std::cell::RefCell::new(None);
        let error = publish_in_checked(
            &parent,
            &name,
            &display,
            b"evil\n",
            true,
            PublishMode::FromDestination,
            |temp| {
                // The attacker replaces the temporary entry with a link.
                std::fs::remove_file(temp).unwrap();
                std::os::unix::fs::symlink(&victim, temp).unwrap();
                *swapped.borrow_mut() = Some(temp.to_path_buf());
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert!(
            !display.exists() && !std::fs::symlink_metadata(&display).is_ok(),
            "nothing is published at the destination"
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious\n");
        // The replacement link is left alone: the cleanup must not delete an
        // entry that is no longer ohjaa's file (this assertion fails with the
        // cleanup left armed).
        let swapped = swapped.borrow().clone().expect("the hook ran");
        assert!(
            std::fs::symlink_metadata(&swapped)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the detected link survives the refusal: {swapped:?}"
        );
    }

    /// A link planted at the destination before the publish is refused the
    /// same way, and no temporary file is left behind.
    #[test]
    fn a_link_at_the_destination_is_refused_and_no_temp_is_left() {
        let root = sandbox("dest-link-early");
        let anchor_path = root.join("anchor");
        let victim = root.join("victim.md");
        std::fs::create_dir_all(&anchor_path).unwrap();
        std::fs::write(&victim, b"precious\n").unwrap();
        std::os::unix::fs::symlink(&victim, anchor_path.join("dest.md")).unwrap();
        let anchor = Anchor::unpinned(anchor_path.clone()).open().unwrap();
        let (parent, name) = anchor.walk_to_parent(Path::new("dest.md"), false).unwrap();

        let error = publish_in(
            &parent,
            &name,
            &anchor_path.join("dest.md"),
            b"evil\n",
            true,
            PublishMode::FromDestination,
        )
        .unwrap_err();
        assert!(error.downcast_ref::<NotDone>().is_some(), "{error:#}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious\n");
        let leftovers: Vec<_> = std::fs::read_dir(&anchor_path)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary file is left: {leftovers:?}"
        );
    }
}
