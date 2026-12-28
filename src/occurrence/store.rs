//! Local Leon store. Keep only complete event files in the shared budget;
//! never follow a link, replace another writer's file or prune unrelated data.
use super::protocol::{Occurrence, BUDGET};
use std::ffi::OsString;
use std::fs;
use std::io::{self};
use std::path::{Path, PathBuf};

use crate::nofollow;

/// The occurrences directory of `home`, when both it and `home` are real
/// directories (never links). Read path: listing and reading stay pathname
/// operations, as WP-01 shipped them.
pub(crate) fn directory(home: &Path) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(home)?.is_dir() {
        return Err(io::Error::other("expected a real knowledge home"));
    }
    let path = home.join("occurrences");
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(io::Error::other("expected a real occurrence directory"));
    }
    Ok(path)
}

pub(crate) fn save(home: &Path, event: &Occurrence) -> Result<(), String> {
    if !super::sdlc::writer(&event.source, &event.occurrence_type) {
        return Err("unrecognized local event producer or type".into());
    }
    publish(home, event).map_err(|error| error.to_string())
}

fn publish(home: &Path, event: &Occurrence) -> io::Result<()> {
    if !event.valid() || event.id.contains(['/', '\\', ':']) {
        return Err(io::Error::other("invalid event id"));
    }
    // Creating the anchor itself is pathname-based, as before; the
    // no-follow open right after refuses a home that is a link.
    fs::create_dir_all(home)?;
    let anchor = nofollow::Anchor::unpinned(home.to_path_buf())
        .open()
        .map_err(io::Error::other)?;
    let dir = anchor
        .walk(Path::new("occurrences"), true)
        .map_err(io::Error::other)?;
    let name = OsString::from(format!("{}.json", event.id));
    let display = home.join("occurrences").join(&name);
    let bytes = serde_json::to_vec(event)?;
    // Published without replacing any destination, dirfd-relative: a
    // uniquely named temporary file, then one atomic no-clobber hard link.
    let published = nofollow::publish_in(
        &dir,
        &name,
        &display,
        &bytes,
        false,
        nofollow::PublishMode::Exact(None),
    )
    .map_err(io::Error::other)?;
    if !published {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", display.display()),
        ));
    }
    prune(&dir, &home.join("occurrences"))
}

/// Evict the oldest records past the budget. The list is a point-in-time
/// pathname read (documented); every read and removal goes through the held
/// directory, so no pathname swap can redirect them.
fn prune(dir: &nofollow::DirFd, listing: &Path) -> io::Result<()> {
    let mut files = Vec::new();
    for entry in fs::read_dir(listing)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") && entry.file_type()?.is_file() {
            match entry.metadata() {
                Ok(meta) => files.push((meta.modified()?, entry.file_name())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
    }
    if files.len() <= BUDGET {
        return Ok(());
    }
    files.sort_unstable();
    let mut kept = 0;
    for (_, name) in files.into_iter().rev() {
        // A concurrent producer may already have evicted this record.
        let file = match dir.read_at(&name) {
            Ok(Some(file)) => file,
            Ok(None) => continue,
            Err(error) => return Err(io::Error::other(error)),
        };
        // Retention needs the envelope, never a copy of the payload.
        let Ok(event) = serde_json::from_reader::<_, Occurrence<serde::de::IgnoredAny>>(
            io::BufReader::new(file),
        ) else {
            continue;
        };
        let stem = Path::new(&name).file_stem().and_then(|s| s.to_str());
        if !event.valid() || stem != Some(event.id.as_str()) {
            continue;
        }
        kept += 1;
        if kept > BUDGET {
            match dir.remove_at(&name) {
                Ok(()) => {}
                Err(error) => {
                    let gone = error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound);
                    if !gone {
                        return Err(io::Error::other(error));
                    }
                }
            }
        }
    }
    Ok(())
}
