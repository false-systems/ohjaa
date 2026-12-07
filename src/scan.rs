//! Asking each repo's toimija who is live.
//!
//! Nothing here interprets liveness for itself: `toimija sessions --json` owns
//! that judgment, and a second opinion about it would be a second source of
//! truth. We parse, we time-stamp, we report.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

/// How much of a scan actually happened. Mirrors toimija's own vocabulary.
///
/// The distinction that matters is `Failed` versus an empty `Available`: the
/// first means we could not look, the second means we looked and found nobody.
/// Rendering the first as the second is the failure this whole stack exists to
/// prevent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    Available,
    Degraded,
    Failed,
}

impl Coverage {
    /// Only an explicit `available` is complete coverage. A missing or
    /// unrecognised status means we cannot say we looked, and a scan that
    /// cannot say it looked must never read as an empty checkout.
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("available") => Coverage::Available,
            Some("failed") => Coverage::Failed,
            _ => Coverage::Degraded,
        }
    }

    /// Why a status is not complete coverage, when toimija did not say.
    fn unexplained(value: Option<&str>) -> Option<String> {
        match value {
            None => Some("toimija did not report its session coverage".to_owned()),
            Some("available" | "failed" | "degraded") => None,
            Some(other) => Some(format!("toimija reported an unknown coverage `{other}`")),
        }
    }
}

/// Where toimija found a session, from the worktree it was asked in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// In the worktree toimija ran in.
    Here,
    /// In another worktree of the same clone (`elsewhere`, `found:
    /// worktree`). A `found` this ohjaa does not know is taken as this: a
    /// session of the clone all the same.
    Worktree,
    /// Opened outside any repository, its declared scope naming the clone
    /// (`elsewhere`, `found: scope`).
    Scope,
}

/// One session, as toimija reports it.
#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub agent: String,
    /// The name and role the session declared, in its own words; `None`
    /// where it declared none or toimija reports none.
    pub name: Option<String>,
    pub role: Option<String>,
    pub worktree: PathBuf,
    pub branch: Option<String>,
    /// The branch its worktree has checked out now, when toimija says.
    pub work: Option<String>,
    pub found: Found,
    pub intent: String,
    pub scope: Vec<String>,
    pub liveness: String,
    pub pid_check: String,
    pub idle_seconds: i64,
}

/// A declared name or role, held to toimija's own rule for one: a single
/// line of at most 40 characters. Anything else is not one toimija wrote, and
/// is left out of a briefing an agent reads.
fn label(raw: Option<String>) -> Option<String> {
    let value = raw?.trim().to_string();
    let odd = value.is_empty()
        || value.chars().count() > 40
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'));
    (!odd).then_some(value)
}

impl Session {
    /// The session as a briefing names it: its agent, then the name and the
    /// role it declared, where it declared them (`codex salmon (reviewer)`).
    pub fn who(&self) -> String {
        let mut who = self.agent.clone();
        if let Some(name) = &self.name {
            who.push(' ');
            who.push_str(name);
        }
        if let Some(role) = &self.role {
            who.push_str(&format!(" ({role})"));
        }
        who
    }

    /// Whether this session may still be working the checkout.
    ///
    /// Deliberately *not* `is_active`. Toimija's `stale` conflates two very
    /// different situations — its own rule is
    /// `if pid == Dead || idle > threshold { Stale }`, and it has a test named
    /// `open_marker_past_threshold_is_stale_even_if_pid_alive`. So an agent
    /// thinking hard for ninety minutes is reported exactly like one whose
    /// process is gone.
    ///
    /// Toimija's separate PID check can prove that the recorded process is
    /// gone. Older versions omit it: keep their stale sessions, since silence
    /// alone is not proof of absence.
    pub fn occupies(&self) -> bool {
        self.liveness != "closed" && self.pid_check != "dead"
    }
}

/// One repo's scan result, or the scan of sessions outside every repo.
#[derive(Debug, Clone)]
pub struct Scan {
    /// The repo scanned; empty for the scan outside every repo.
    pub repo: PathBuf,
    /// This scan is of the sessions toimija opened outside any Git
    /// repository, not of one repo.
    pub outside: bool,
    /// Every session toimija listed: the worktree's own, then those it
    /// lists `elsewhere` (the clone's other worktrees, and sessions outside
    /// any repository whose scope names the clone), each with [`Found`].
    pub sessions: Vec<Session>,
    pub warnings: Vec<String>,
    pub coverage: Coverage,
    /// Why coverage is not complete: toimija's `coverage.reason`, or why the
    /// scan failed.
    pub error: Option<String>,
}

impl Scan {
    fn failed(repo: &Path, error: String) -> Self {
        Scan {
            repo: repo.to_path_buf(),
            outside: false,
            sessions: Vec::new(),
            warnings: Vec::new(),
            coverage: Coverage::Failed,
            error: Some(error),
        }
    }

    /// Every session that may still be working here. See [`Session::occupies`].
    pub fn occupying(&self) -> impl Iterator<Item = &Session> {
        self.sessions.iter().filter(|s| s.occupies())
    }

    /// What the scan covered, for people: the repo's name, or "outside any
    /// repository".
    pub fn name(&self) -> String {
        if self.outside {
            OUTSIDE.to_owned()
        } else {
            self.repo
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// How the scan outside every repository is named to people.
pub const OUTSIDE: &str = "outside any repository";

#[derive(Debug, Deserialize)]
struct Payload {
    #[serde(default)]
    sessions: Vec<RawSession>,
    #[serde(default)]
    elsewhere: Vec<RawSession>,
    #[serde(default)]
    warnings: Vec<RawWarning>,
    #[serde(default)]
    coverage: RawCoverage,
}

/// Toimija emits `{severity, message}` objects; older versions emitted bare
/// strings. The packet contract requires consumers to tolerate both forms and
/// to ignore shapes they do not recognise, so an unknown warning degrades to
/// its raw JSON rather than failing the whole scan.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawWarning {
    Text(String),
    Structured {
        message: String,
        #[serde(default)]
        severity: Option<String>,
    },
    Unknown(serde_json::Value),
}

impl RawWarning {
    fn render(self) -> String {
        match self {
            RawWarning::Text(text) => text,
            RawWarning::Structured { message, severity } => match severity {
                Some(level) if level != "warning" => format!("[{level}] {message}"),
                _ => message,
            },
            RawWarning::Unknown(value) => value.to_string(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawCoverage {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawSession {
    id: String,
    #[serde(default)]
    agent: Vec<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    role: Option<String>,
    worktree: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default)]
    liveness: Option<String>,
    #[serde(default)]
    pid_check: Option<String>,
    #[serde(default)]
    last_seen_at: Option<i64>,
    #[serde(default)]
    work: Option<String>,
    #[serde(default)]
    found: Option<String>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse(repo: &Path, stdout: &str, at: i64) -> Result<Scan, serde_json::Error> {
    let payload: Payload = serde_json::from_str(stdout)?;
    let here = payload.sessions.into_iter().map(|s| (s, true));
    let elsewhere = payload.elsewhere.into_iter().map(|s| (s, false));
    let sessions = here
        .chain(elsewhere)
        .map(|(s, here)| Session {
            id: s.id,
            agent: s
                .agent
                .into_iter()
                .next()
                .unwrap_or_else(|| "unknown".into()),
            name: label(s.name),
            role: label(s.role),
            worktree: PathBuf::from(s.worktree),
            branch: s.branch,
            work: s.work,
            found: match (here, s.found.as_deref()) {
                (true, _) => Found::Here,
                (false, Some("scope")) => Found::Scope,
                (false, _) => Found::Worktree,
            },
            intent: s.intent.unwrap_or_default(),
            scope: s.scope,
            liveness: s.liveness.unwrap_or_else(|| "unknown".into()),
            pid_check: s.pid_check.unwrap_or_else(|| "unknown".into()),
            idle_seconds: match s.last_seen_at {
                Some(seen) if seen > 0 => (at - seen).max(0),
                _ => -1,
            },
        })
        .collect();
    let status = payload.coverage.status.as_deref();
    let coverage = Coverage::parse(status);
    Ok(Scan {
        repo: repo.to_path_buf(),
        outside: false,
        sessions,
        warnings: payload
            .warnings
            .into_iter()
            .map(RawWarning::render)
            .collect(),
        coverage,
        error: Coverage::unexplained(status).or_else(|| {
            (coverage != Coverage::Available)
                .then_some(payload.coverage.reason)
                .flatten()
                .filter(|reason| !reason.trim().is_empty())
        }),
    })
}

/// Ask one repo's toimija who is live. Never fails: a failure is itself a fact.
pub fn scan_repo(repo: &Path) -> Scan {
    scan(
        Command::new("toimija")
            .args(["sessions", "--json"])
            .current_dir(repo),
        repo,
    )
}

/// Ask toimija who is live outside every repository: the sessions `toimija
/// run` opened in folders that are not Git repositories. Run from `/`: the
/// flag, not the folder, chooses them. Never fails, like [`scan_repo`].
pub fn scan_outside() -> Scan {
    let mut scan = scan(
        Command::new("toimija")
            .args(["sessions", "--json", "--outside-repos"])
            .current_dir("/"),
        Path::new(""),
    );
    scan.outside = true;
    scan
}

/// toimija's exit code for an answer it could give only in part.
const PARTIAL: i32 = 4;

fn scan(command: &mut Command, repo: &Path) -> Scan {
    let output = crate::process::run(command, None, crate::process::LOCAL);

    // A toimija that hangs is a failed scan, reported, never a silent wait.
    let output = match output {
        Ok(output) => output,
        Err(error) => return Scan::failed(repo, format!("toimija: {error:#}")),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Exit 4 is toimija's partial answer: what it could read, said partial.
    if output.status.code() == Some(PARTIAL) {
        return match parse(repo, &stdout, now()) {
            Ok(mut scan) => {
                if scan.coverage == Coverage::Available {
                    scan.coverage = Coverage::Degraded;
                }
                if scan.error.is_none() {
                    scan.error = Some(
                        "toimija exited 4: its answer is partial, and says no more".to_owned(),
                    );
                }
                scan
            }
            Err(error) => Scan::failed(
                repo,
                format!("toimija exited 4 (a partial answer) with unreadable output: {error}"),
            ),
        };
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A toimija from before sessions outside repos rejects the flag.
        if stderr.contains("--outside-repos") {
            return Scan::failed(
                repo,
                "this toimija cannot list sessions outside repositories; install a newer one"
                    .to_owned(),
            );
        }
        let last = stderr
            .trim()
            .lines()
            .last()
            .unwrap_or("")
            .trim()
            .to_string();
        let detail = if last.is_empty() {
            format!("toimija exited {}", output.status)
        } else {
            last
        };
        return Scan::failed(repo, detail);
    }

    match parse(repo, &stdout, now()) {
        Ok(scan) => scan,
        Err(error) => Scan::failed(repo, format!("unreadable sessions output: {error}")),
    }
}

/// Render an age without ever claiming freshness it does not have.
pub fn ago(seconds: i64) -> String {
    match seconds {
        s if s < 0 => "never".to_string(),
        s if s < 90 => format!("{s}s ago"),
        s if s < 5400 => format!("{}m ago", s / 60),
        s => format!("{}h ago", s / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "/tmp/r";

    fn payload(sessions: &str) -> String {
        format!(
            r#"{{"sessions":[{sessions}],"warnings":["overlap"],"coverage":{{"status":"available"}}}}"#
        )
    }

    #[test]
    fn active_session_is_parsed() {
        let raw = payload(
            r#"{"id":"1-2","agent":["codex"],"worktree":"/tmp/r","branch":"main",
                "intent":"work","scope":["src/"],"liveness":"active","last_seen_at":90}"#,
        );
        let scan = parse(Path::new(REPO), &raw, 100).unwrap();
        assert_eq!(scan.coverage, Coverage::Available);
        assert_eq!(scan.warnings, vec!["overlap".to_string()]);
        let session = &scan.sessions[0];
        assert_eq!(session.agent, "codex");
        assert_eq!(session.branch.as_deref(), Some("main"));
        assert_eq!(session.idle_seconds, 10);
        assert!(session.occupies());
    }

    /// The name and role a session declared are read as toimija reports
    /// them; one that is not a short single line is not taken for one.
    #[test]
    fn a_declared_name_and_role_are_read_and_an_odd_one_is_left_out() {
        let raw = payload(
            r#"{"id":"1-2","agent":["codex"],"worktree":"/tmp/r","name":"salmon","role":"reviewer"},
               {"id":"3-4","agent":["codex"],"worktree":"/tmp/r","name":"a\nb","role":"  "},
               {"id":"5-6","agent":["codex"],"worktree":"/tmp/r","role":"rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr"},
               {"id":"7-8","agent":["codex"],"worktree":"/tmp/r"}"#,
        );
        let scan = parse(Path::new(REPO), &raw, 100).unwrap();
        assert_eq!(scan.sessions[0].name.as_deref(), Some("salmon"));
        assert_eq!(scan.sessions[0].role.as_deref(), Some("reviewer"));
        assert_eq!(scan.sessions[0].who(), "codex salmon (reviewer)");
        for odd in &scan.sessions[1..] {
            assert_eq!((odd.name.as_deref(), odd.role.as_deref()), (None, None));
            assert_eq!(odd.who(), "codex");
        }
    }

    #[test]
    fn missing_optional_fields_do_not_break_parsing() {
        let raw = payload(r#"{"id":"1-2","worktree":"/tmp/r"}"#);
        let scan = parse(Path::new(REPO), &raw, 100).unwrap();
        let session = &scan.sessions[0];
        assert_eq!(session.agent, "unknown");
        assert_eq!(session.intent, "");
        assert_eq!(session.liveness, "unknown");
        assert_eq!(
            session.idle_seconds, -1,
            "no heartbeat means unknown, not fresh"
        );
        assert!(
            session.occupies(),
            "unknown liveness is not proof of absence"
        );
    }

    #[test]
    fn structured_warnings_are_accepted() {
        // The shape toimija actually emits. A Vec<String> here silently broke
        // four repos until `fleet` reported the failed coverage.
        let raw = r#"{"sessions":[],"warnings":[
            {"severity":"warning","message":"looks stale"},
            {"severity":"error","message":"marker unreadable"},
            "a bare legacy string",
            {"unrecognised":"shape"}
        ],"coverage":{"status":"available"}}"#;
        let scan = parse(Path::new(REPO), raw, 0).unwrap();
        assert_eq!(scan.coverage, Coverage::Available);
        assert_eq!(scan.warnings[0], "looks stale");
        assert_eq!(scan.warnings[1], "[error] marker unreadable");
        assert_eq!(scan.warnings[2], "a bare legacy string");
        assert!(
            scan.warnings[3].contains("unrecognised"),
            "an unknown shape must degrade, never fail the scan"
        );
    }

    #[test]
    fn a_closed_session_does_not_occupy_the_checkout() {
        // An explicit close needs no process evidence.
        let raw = payload(r#"{"id":"1-2","worktree":"/tmp/r","liveness":"closed"}"#);
        let scan = parse(Path::new(REPO), &raw, 100).unwrap();
        assert!(!scan.sessions[0].occupies());
        assert_eq!(scan.occupying().count(), 0);
    }

    #[test]
    fn only_confirmed_dead_processes_are_excluded_from_open_sessions() {
        for (pid_check, occupies) in [
            ("dead", false),
            ("alive", true),
            ("unknown", true),
            ("unrecognised", true),
        ] {
            let raw = payload(&format!(
                r#"{{"id":"1-2","worktree":"/tmp/r","liveness":"stale","pid_check":"{pid_check}"}}"#
            ));
            let scan = parse(Path::new(REPO), &raw, 100).unwrap();
            assert_eq!(scan.sessions[0].pid_check, pid_check);
            assert_eq!(scan.occupying().count(), usize::from(occupies));
        }
    }

    #[test]
    fn unparseable_output_is_an_error_not_an_empty_scan() {
        assert!(parse(Path::new(REPO), "{not json", 0).is_err());
    }

    #[test]
    fn an_unreported_or_unknown_coverage_is_not_complete() {
        for raw in [
            r#"{}"#,
            r#"{"error":"store locked"}"#,
            r#"{"sessions":[],"coverage":{}}"#,
            r#"{"sessions":[],"coverage":{"status":"partial"}}"#,
        ] {
            let scan = parse(Path::new(REPO), raw, 0).unwrap();
            assert_eq!(scan.coverage, Coverage::Degraded, "{raw}");
            assert!(scan.error.is_some(), "{raw}: the reason must be said");
        }
    }

    #[test]
    fn toimija_reported_failed_coverage_is_preserved() {
        let raw = r#"{"sessions":[],"coverage":{"status":"failed"}}"#;
        let scan = parse(Path::new(REPO), raw, 0).unwrap();
        assert_eq!(scan.coverage, Coverage::Failed);
    }

    #[test]
    fn toimija_reported_degraded_coverage_is_preserved() {
        let raw = r#"{"sessions":[],"coverage":{"status":"degraded"}}"#;
        let scan = parse(Path::new(REPO), raw, 0).unwrap();
        assert_eq!(scan.coverage, Coverage::Degraded);
    }

    #[test]
    fn failed_scan_is_not_an_empty_scan() {
        let scan = Scan::failed(Path::new(REPO), "not a Git repository".into());
        assert_eq!(scan.coverage, Coverage::Failed);
        assert!(scan.sessions.is_empty());
        assert!(scan.error.is_some());
    }

    /// toimija lists the clone's other worktrees and the sessions outside
    /// any repository whose scope names it under `elsewhere`, each with how
    /// it was found: every one is a session of the clone, kept.
    #[test]
    fn sessions_toimija_lists_elsewhere_are_kept_with_how_they_were_found() {
        let raw = r#"{"sessions":[{"id":"1-1","worktree":"/tmp/r/linked"}],
            "elsewhere":[
              {"id":"2-2","agent":["codex"],"worktree":"/tmp/r","work":"main","found":"worktree"},
              {"id":"3-3","agent":["claude"],"worktree":"/tmp/notes","scope":["/tmp/r"],"found":"scope"},
              {"id":"4-4","worktree":"/tmp/x","found":"somewhere-new"}
            ],
            "warnings":[],"coverage":{"status":"available"}}"#;
        let scan = parse(Path::new(REPO), raw, 0).unwrap();
        let found: Vec<(&str, Found)> = scan
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.found))
            .collect();
        assert_eq!(
            found,
            [
                ("1-1", Found::Here),
                ("2-2", Found::Worktree),
                ("3-3", Found::Scope),
                ("4-4", Found::Worktree),
            ]
        );
        assert_eq!(scan.sessions[1].work.as_deref(), Some("main"));
        assert_eq!(scan.occupying().count(), 4);
    }

    /// Why coverage is not complete is toimija's `coverage.reason`, never a
    /// warning that happens to come first.
    #[test]
    fn incomplete_coverage_says_toimijas_own_reason() {
        let raw = r#"{"sessions":[],"warnings":["two sessions share a branch"],
            "coverage":{"status":"degraded","reason":"1 session marker(s) unreadable",
            "source":"session marker scan"}}"#;
        let scan = parse(Path::new(REPO), raw, 0).unwrap();
        assert_eq!(scan.coverage, Coverage::Degraded);
        assert_eq!(
            scan.error.as_deref(),
            Some("1 session marker(s) unreadable")
        );
    }

    /// toimija exits 4 when its answer is partial: the answer is read and
    /// said to be partial, never taken for a failure, nor for a whole one.
    #[test]
    fn a_partial_answer_from_toimija_is_read_and_said_partial() {
        let answer = r#"{"sessions":[{"id":"1-1","worktree":"/tmp/r"}],"coverage":{"status":"degraded","reason":"a worktree not read"}}"#;
        let scan = scan(
            Command::new("sh").args(["-c", &format!("echo '{answer}'; exit 4")]),
            Path::new(REPO),
        );
        assert_eq!(scan.coverage, Coverage::Degraded);
        assert_eq!(scan.sessions.len(), 1, "the sessions it could read");
        assert_eq!(scan.error.as_deref(), Some("a worktree not read"));
        // A partial answer that calls itself whole is partial all the same.
        let whole = r#"{"sessions":[],"coverage":{"status":"available"}}"#;
        let scan = scan_with(&format!("echo '{whole}'; exit 4"));
        assert_eq!(scan.coverage, Coverage::Degraded);
        assert!(
            scan.error
                .as_deref()
                .is_some_and(|why| why.contains("partial")),
            "{:?}",
            scan.error
        );
        // Any other failure is a failed scan.
        let scan = scan_with(&format!("echo '{whole}'; exit 1"));
        assert_eq!(scan.coverage, Coverage::Failed);
    }

    fn scan_with(script: &str) -> Scan {
        scan(Command::new("sh").args(["-c", script]), Path::new(REPO))
    }

    #[test]
    fn ago_never_claims_freshness_it_lacks() {
        assert_eq!(ago(-1), "never");
        assert_eq!(ago(5), "5s ago");
        assert_eq!(ago(600), "10m ago");
        assert_eq!(ago(7200), "2h ago");
    }
}
