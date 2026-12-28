//! `ohjaa export-sessions`: the `ohjaa-sessions.v1` linked-session-records
//! document ([`docs/ohjaa-sessions.v1.md`](../docs/ohjaa-sessions.v1.md)).
//!
//! The document states which sessions ohjaa can see right now, through its
//! one registered session read — `toimija sessions --json` — each as one
//! linked record, with every gap said in `unreadable`. A consumer links a
//! record to a session it read by an exact agent and session id match in the
//! record's `usage` references, and says what matches nothing; a linked id
//! is correlation, never proof of intent, progress, or causation.
//!
//! The records name only what ohjaa read: each session's id and agent,
//! exactly as `toimija sessions --json` reports them (the agent is the
//! argv's first element — normally the program's name, and a path when the
//! session was launched by one, as toimija recorded it). No worktree, no
//! intent, no scope, no transcript words. The `unreadable` gap statements
//! are diagnostics in ohjaa's own words and may name the path that was asked
//! or the file that failed, as every ohjaa diagnostic does (ohjaa-pending.v1's
//! `unreadable` names proposal paths the same way). Failed coverage is never
//! rendered as an empty result: a scan that could not look, or looked only in
//! part, is named in `unreadable`, on stderr, and in the exit code.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::home;
use crate::knowledge::{self, Dirs};
use crate::scan::{self, Coverage, Scan};

/// The schema string the consumer's parser requires exactly.
pub const SCHEMA: &str = "ohjaa-sessions.v1";

/// One linked session record: the session as ohjaa read it, and the
/// references a consumer matches exactly.
#[derive(Debug, serde::Serialize)]
struct Record {
    id: String,
    agent: String,
    usage: Vec<Receipt>,
}

/// One reference to a session, named exactly as ohjaa read it.
#[derive(Debug, serde::Serialize)]
struct Receipt {
    agent: String,
    session_id: String,
}

/// The `ohjaa-sessions.v1` document.
#[derive(Debug, serde::Serialize)]
struct Document {
    schema: &'static str,
    sessions: Vec<Record>,
    unreadable: Vec<String>,
}

/// The document for the sessions `scans` hold — each once, by its agent and
/// id — with `gaps` said in `unreadable`.
fn document(scans: &[Scan], gaps: Vec<String>) -> Document {
    let mut seen = BTreeSet::new();
    let mut sessions = Vec::new();
    for scan in scans {
        for session in &scan.sessions {
            if seen.insert((session.agent.clone(), session.id.clone())) {
                sessions.push(Record {
                    id: session.id.clone(),
                    agent: session.agent.clone(),
                    usage: vec![Receipt {
                        agent: session.agent.clone(),
                        session_id: session.id.clone(),
                    }],
                });
            }
        }
    }
    Document {
        schema: SCHEMA,
        sessions,
        unreadable: gaps,
    }
}

/// Write the document to `file`. The scans are the perimeter `ohjaa brief`
/// scans: the clone the command runs in, each `--scope` clone, each once,
/// and the sessions outside any repository.
pub fn export_sessions(dirs: &Dirs, scope: &[String], file: &std::path::Path) -> Result<i32> {
    // A bare relative name is made absolute against the current directory
    // first: the write anchors at the target's parent, and a bare name has
    // none until it is made absolute.
    let file = home::absolute(file.to_path_buf());
    let (scoped, unscoped) = crate::scoped_repos(scope, dirs.repo_root.as_deref());
    let mut clones: Vec<PathBuf> = Vec::new();
    let mut repos: Vec<PathBuf> = Vec::new();
    for repo in dirs.repo_root.iter().chain(&scoped) {
        let clone = knowledge::clone_key(repo);
        if !clones.contains(&clone) {
            clones.push(clone);
            repos.push(repo.clone());
        }
    }
    let mut scans: Vec<Scan> = repos.iter().map(|repo| scan::scan_repo(repo)).collect();
    scans.push(scan::scan_outside());

    // Every gap is said three times: in the document's `unreadable`, on
    // stderr, and in the exit code. Nothing unread is rendered as absent.
    let mut gaps: Vec<String> = Vec::new();
    for raw in &unscoped {
        let line =
            format!("--scope {raw} is not inside a Git repository; no sessions were read there");
        eprintln!("ohjaa: {line}");
        gaps.push(line);
    }
    for scan in &scans {
        if scan.coverage != Coverage::Available {
            // Why the scan is not whole: toimija's own coverage reason,
            // else every warning it gave — an unrelated warning first must
            // not hide the unreadable-marker diagnostic behind it — else the
            // bare verdict. No diagnostic toimija gave is discarded.
            let why = match &scan.error {
                Some(reason) => reason.clone(),
                None if !scan.warnings.is_empty() => scan.warnings.join("; "),
                None => "toimija reported partial coverage and gave no reason".to_owned(),
            };
            let line = format!("{}: {why}", scan.name());
            crate::diagnostic(
                crate::INCOMPLETE,
                &format!("ohjaa: the export is partial: {line}"),
                None,
            );
            gaps.push(line);
        }
    }

    let document = document(&scans, gaps);
    let complete = document.unreadable.is_empty();
    let mut text = serde_json::to_string_pretty(&document)?;
    text.push('\n');
    home::write_file(&file, &text, None)
        .with_context(|| format!("cannot write {}", file.display()))?;
    eprintln!(
        "ohjaa: wrote {} session record(s) to {}{}",
        document.sessions.len(),
        file.display(),
        if complete {
            ""
        } else {
            "; not every scan was whole, as said above"
        }
    );
    Ok(if complete { 0 } else { crate::INCOMPLETE })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Found, Session};

    fn session(id: &str, agent: &str) -> Session {
        Session {
            id: id.to_owned(),
            agent: agent.to_owned(),
            name: None,
            role: None,
            worktree: PathBuf::from("/tmp/r"),
            branch: None,
            work: None,
            found: Found::Here,
            intent: String::new(),
            scope: Vec::new(),
            liveness: "active".to_owned(),
            pid_check: "alive".to_owned(),
            idle_seconds: 0,
        }
    }

    fn scan(sessions: Vec<Session>) -> Scan {
        Scan {
            repo: PathBuf::from("/tmp/r"),
            outside: false,
            sessions,
            warnings: Vec::new(),
            coverage: Coverage::Available,
            error: None,
        }
    }

    /// The field names the consumer reads (vessa `src/import.rs` `parse_export`
    /// and `link`): `/schema`, `/sessions`, `/unreadable`, and per record
    /// `/id` and `/usage[].{agent,session_id}`. A rename here breaks the
    /// consumer silently, so a test pins them.
    #[test]
    fn the_v1_document_keeps_the_field_names_its_reader_uses() {
        let document = document(
            &[scan(vec![session("1-1", "codex")])],
            vec!["a gap".to_owned()],
        );
        let value = serde_json::to_value(&document).unwrap();
        assert_eq!(value["schema"], "ohjaa-sessions.v1");
        assert_eq!(value["sessions"][0]["id"], "1-1");
        assert_eq!(value["sessions"][0]["agent"], "codex");
        assert_eq!(value["sessions"][0]["usage"][0]["agent"], "codex");
        assert_eq!(value["sessions"][0]["usage"][0]["session_id"], "1-1");
        assert_eq!(value["unreadable"][0], "a gap");
        // The read scope is only these fields: no worktree, no intent, no words.
        fn keys(value: &serde_json::Value) -> Vec<String> {
            let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort_unstable();
            keys
        }
        assert_eq!(keys(&value), ["schema", "sessions", "unreadable"]);
        assert_eq!(keys(&value["sessions"][0]), ["agent", "id", "usage"]);
        assert_eq!(
            keys(&value["sessions"][0]["usage"][0]),
            ["agent", "session_id"]
        );
    }

    /// A session two scans list — the clone's own and the outside one — is
    /// one record, not two; the same id under another agent is another
    /// session and stays.
    #[test]
    fn a_session_listed_twice_is_one_record() {
        let document = document(
            &[
                scan(vec![session("1-1", "codex"), session("2-2", "claude")]),
                scan(vec![session("1-1", "codex"), session("1-1", "pi")]),
            ],
            Vec::new(),
        );
        let ids: Vec<(&str, &str)> = document
            .sessions
            .iter()
            .map(|record| (record.id.as_str(), record.agent.as_str()))
            .collect();
        assert_eq!(ids, [("1-1", "codex"), ("2-2", "claude"), ("1-1", "pi")]);
        assert!(document.unreadable.is_empty());
    }
}
