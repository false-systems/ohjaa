//! Local, best-effort knowledge transitions. Only the knowledge ID, scope,
//! kind and opaque keys leave the decision path, never text or local paths.
mod protocol;
mod sdlc;
#[cfg(test)]
#[rustfmt::skip]
#[path = "../vendor/sdlc.v1/vectors.rs"]
pub(crate) mod vectors;
mod store;

fn product() -> protocol::Product {
    protocol::Product::new("ohjaa").expect("fixed product name")
}

fn authority() -> [protocol::Relation; 2] {
    ["supports", "invalidates"]
        .map(|r| protocol::Relation::new("sdlc.v1", r).expect("fixed relation"))
}

use crate::knowledge::{Dirs, Pending};
use knowledge_node::{Node, Scope};
use protocol::{Occurrence, Outcome, Severity};
use std::path::Path;
use std::time::UNIX_EPOCH;

// FNV-1a is a stable local discriminator, not authentication. Clone paths
// are the existing scope keys and never appear in the event.
fn item(id: &str, scope: Scope, repo: Option<&Path>) -> String {
    if let (Scope::Repo, Some(repo)) = (scope, repo) {
        let key = repo
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf29ce484222325u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
        format!("repo-{key:016x}-{id}")
    } else {
        format!("{}-{id}", scope.name())
    }
}

// Read the proposal's own version before it is removed. Replacing the
// file, or editing it between proposal and decision, breaks the link.
fn proposal_id(key: &str, path: &Path) -> Option<String> {
    let file = std::fs::symlink_metadata(path).ok()?;
    if !file.is_file() {
        return None;
    }
    let stamp = file
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    #[cfg(unix)]
    let serial = std::os::unix::fs::MetadataExt::ino(&file);
    #[cfg(not(unix))]
    let serial = file
        .created()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("proposed-{key}-{stamp}-{serial}"))
}

fn event(
    kind: &str,
    id: &str,
    node: &Node,
    scope: Scope,
    key: String,
    repo: Option<&Path>,
) -> Occurrence {
    let mut event = Occurrence::raw(
        "ohjaa",
        kind,
        id,
        Severity::Info,
        Outcome::Success,
        serde_json::json!({"id": node.id, "scope": scope.name(), "kind": node.kind.name()}),
    );
    event.correlation_keys.push(key);
    if let Some(operation) = operation(repo) {
        event.correlation_keys.push(operation);
    }
    event
}

fn valid_work_id(id: &str) -> bool {
    id.strip_prefix("wid.").is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn operation(repo: Option<&Path>) -> Option<String> {
    let key = std::env::var("TOIMIJA_SESSION").ok()?;
    let (time, pid) = key.split_once('-')?;
    if ![time, pid]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        || std::env::var("TOIMIJA_WORK_STARTED_ID").ok()? != format!("work-{key}")
    {
        return None;
    }
    let root = std::fs::canonicalize(std::env::var_os("TOIMIJA_REPO_ROOT")?).ok()?;
    if repo.is_some_and(|target| crate::knowledge::clone_key(&root) != target) {
        return None;
    }
    Some(key)
}

fn publish(home: &Path, event: &Occurrence) {
    if let Err(error) = store::save(home, event) {
        eprintln!("ohjaa: occurrence write failed: {error}");
    }
}

pub(crate) fn proposed(dirs: &Dirs, node: &Node, scope: Scope, repo: Option<&Path>, path: &Path) {
    let key = item(&node.id, scope, repo);
    let Some(id) = proposal_id(&key, path) else {
        eprintln!("ohjaa: proposal saved but its event identity could not be read");
        return;
    };
    let mut proposal = event("knowledge.proposed", &id, node, scope, key, repo);
    if let Some(work) = std::env::var("TOIMIJA_WORK_ID")
        .ok()
        .filter(|id| valid_work_id(id))
    {
        proposal.correlation_keys.push(work);
    }
    publish(&dirs.home, &proposal);
}

/// Delayed until the decision's home commit has actually succeeded.
#[derive(Debug)]
pub(crate) struct Acceptance(Occurrence);

impl Acceptance {
    pub(crate) fn prepare(dirs: &Dirs, pending: &Pending) -> Self {
        let repo = pending.repo.as_deref();
        let key = item(&pending.node.id, pending.scope, repo);
        let now = UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        let id = format!("accepted-{key}-{now}-{}", std::process::id());
        let mut accepted = event(
            "knowledge.accepted",
            &id,
            &pending.node,
            pending.scope,
            key.clone(),
            repo,
        );
        if let Some(proposal) = pending
            .edit
            .is_none()
            .then(|| parent(&dirs.home, &pending.path, &key, &accepted))
            .flatten()
        {
            // A later decision belongs to the exact proposal, not the
            // session from which somebody happened to open the queue.
            accepted.causation_id = Some(proposal.id);
            let mut ids = proposal
                .correlation_keys
                .into_iter()
                .skip(1)
                .filter(|k| valid_work_id(k));
            if let (Some(work), None) = (ids.next(), ids.next()) {
                accepted.correlation_keys.push(work);
            }
        }
        Self(accepted)
    }

    pub(crate) fn publish(&self, home: &Path) {
        publish(home, &self.0);
    }
}

fn parent(home: &Path, path: &Path, key: &str, accepted: &Occurrence) -> Option<Occurrence> {
    let id = proposal_id(key, path)?;
    let path = store::directory(home, false)
        .ok()?
        .join(format!("{id}.json"));
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 65536 {
        return None;
    }
    let proposal: Occurrence = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (proposal.valid()
        && proposal.id == id
        && proposal.occurrence_type == "knowledge.proposed"
        && proposal.causation_id.is_none()
        && proposal.data == accepted.data
        && proposal.correlation_keys.first().is_some_and(|k| k == key))
    .then_some(proposal)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clones_and_scopes_do_not_share_an_item_or_expose_paths() {
        let key = item("rule", Scope::Repo, Some(Path::new("/private/a")));
        assert_ne!(
            key,
            item("rule", Scope::Repo, Some(Path::new("/private/b")))
        );
        assert_ne!(key, item("rule", Scope::Mine, None));
        assert!(!key.contains("private"));
    }
}
