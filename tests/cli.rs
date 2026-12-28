//! CLI integration tests: the real binary against a stub `toimija` on PATH, in
//! a sandboxed HOME and XDG config/state, so no test ever reads or writes the
//! person's real knowledge.
//!
//! The stub differentiates per repo by cwd (`*broken*`) and per invocation by
//! environment, so one script covers the fleet and its refusals.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const STUB: &str = r#"#!/bin/sh
printf '%s|%s\n' "$PWD" "$*" >> "$OHJAA_STUB_CALLS"
case "$PWD" in
  *broken*) echo "boom: not a Git repository" >&2; exit 1;;
esac
case "$1" in
  sessions)
    case " $* " in
      *" --outside-repos "*)
        if [ -n "${OHJAA_STUB_NO_OUTSIDE:-}" ]; then
          echo "error: unexpected argument '--outside-repos' found" >&2
          echo "For more information, try '--help'." >&2
          exit 2
        fi
        cat "${OHJAA_STUB_OUTSIDE_SESSIONS:?}"
        exit 0;;
    esac
    if [ -n "${OHJAA_STUB_SESSIONS_EXIT:-}" ]; then
      echo "stub failure on demand" >&2
      exit "$OHJAA_STUB_SESSIONS_EXIT"
    fi
    cat "${OHJAA_STUB_SESSIONS:?}"
    exit 0;;
  enter)
    if [ "$*" = "enter --identity --json" ]; then cat "${OHJAA_STUB_IDENTITY:?}"; exit 0; fi
    echo "toimija stub: not expected: $*" >&2
    exit 2;;
esac
exit 0
"#;

/// A session payload exactly as `toimija sessions --json` emits it.
fn sessions_json(sessions: &str, coverage: &str) -> String {
    format!(
        "{{\"sessions\":[{sessions}],\"warnings\":[],\"coverage\":{{\"status\":\"{coverage}\"}}}}"
    )
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Write an executable that no process holds open for writing when it runs.
/// Linux refuses to exec a file any process has open for writing (ETXTBSY),
/// and a child another test thread forks holds a copy of every descriptor
/// this process has open until that child execs: a file written here, then
/// closed, even renamed, can still be open for writing in such a child at
/// the moment it is run. So this process writes only the text, beside it,
/// and `cp`, a process of its own that forks nothing, writes the executable.
fn write_executable(path: &Path, text: impl AsRef<str>) {
    let name = path.file_name().unwrap().to_string_lossy();
    let source = path.with_file_name(format!(".{name}.text"));
    fs::write(&source, text.as_ref()).unwrap();
    let copied = Command::new("cp").arg(&source).arg(path).status().unwrap();
    assert!(copied.success(), "cp {}", path.display());
    fs::remove_file(&source).unwrap();
    make_mode(path, 0o755);
}

fn make_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions).unwrap();
}

/// git in `cwd` for a test's own repositories, isolated from whatever runs
/// the tests: no repository, index or object store the environment names
/// (a hook's `GIT_DIR`, say), and no config but the repository's own.
fn test_git(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd);
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ] {
        command.env_remove(var);
    }
    // Config given by the environment as GIT_CONFIG_KEY_<n> and the like.
    for (var, _) in std::env::vars_os() {
        if var.to_string_lossy().starts_with("GIT_CONFIG") {
            command.env_remove(var);
        }
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

fn run_git(repo: &Path, args: &[&str]) {
    let status = test_git(repo).args(args).status().unwrap();
    assert!(
        status.success(),
        "git {args:?} failed in {}",
        repo.display()
    );
}

fn output_of(command: &mut Command) -> (String, String, Option<i32>) {
    let output = command.output().unwrap();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

struct Fixture {
    dir: PathBuf,
    stub_dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ohjaa-cli-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let stub_dir = dir.join("bin");
        fs::create_dir_all(&stub_dir).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        let stub = stub_dir.join("toimija");
        write_executable(&stub, STUB);
        let fixture = Fixture { dir, stub_dir };
        // Default: an empty, fully available scan, in repos and outside them.
        fixture.set_sessions(&sessions_json("", "available"));
        fixture.set_outside_sessions(&sessions_json("", "available"));
        fixture
    }

    fn set_sessions(&self, json: &str) {
        fs::write(self.dir.join("sessions.json"), json).unwrap();
    }

    /// What `toimija sessions --outside-repos` reports.
    fn set_outside_sessions(&self, json: &str) {
        fs::write(self.dir.join("outside.json"), json).unwrap();
    }

    /// The real binary run from `folder`, where no repository can be found.
    fn ohjaa_in(&self, folder: &Path) -> Command {
        let mut command = self.ohjaa();
        command
            .current_dir(folder)
            .env("GIT_CEILING_DIRECTORIES", &self.dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        command
    }

    /// What `toimija enter --identity --json` reports.
    fn set_identity(&self, json: &str) {
        fs::write(self.dir.join("identity.json"), json).unwrap();
    }

    /// A directory toimija-prepared for fleet discovery.
    fn make_repo(&self, name: &str) -> PathBuf {
        let repo = self.dir.join(name);
        fs::create_dir_all(repo.join(".toimija")).unwrap();
        repo
    }

    /// A real Git repository (cmd_run requires one).
    fn make_git_repo(&self, name: &str) -> PathBuf {
        let repo = self.make_repo(name);
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["config", "user.email", "ohjaa@example.invalid"]);
        run_git(&repo, &["config", "user.name", "Ohjaa Test"]);
        run_git(&repo, &["commit", "--allow-empty", "-m", "init"]);
        repo
    }

    /// The real binary with the stubbed PATH, and a sandboxed HOME and XDG dirs.
    fn ohjaa(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ohjaa"));
        command
            .env_remove("TOIMIJA_WORK_ID")
            .env_remove("TOIMIJA_SESSION")
            .env_remove("TOIMIJA_WORK_STARTED_ID")
            .env_remove("TOIMIJA_REPO_ROOT");
        let path = std::env::var_os("PATH").unwrap_or_default();
        command.env(
            "PATH",
            std::env::join_paths(
                std::iter::once(self.stub_dir.clone()).chain(std::env::split_paths(&path)),
            )
            .unwrap(),
        );
        command
            .env("HOME", self.dir.join("home"))
            // The agents' own stores, read at leaving, are the sandbox HOME's.
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("OPENCODE_CONFIG_DIR")
            // Nor the ids of the agent running these tests, if one is.
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("PI_SESSION_ID")
            // Nor the modes in which it reads no instruction file of its own.
            .env_remove("CLAUDE_CODE_SIMPLE")
            .env_remove("CLAUDE_CODE_SAFE_MODE")
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("OHJAA_TODAY", "2026-09-24")
            .env("OHJAA_STUB_CALLS", self.dir.join("calls.txt"))
            .env("OHJAA_STUB_SESSIONS", self.dir.join("sessions.json"))
            .env("OHJAA_STUB_OUTSIDE_SESSIONS", self.dir.join("outside.json"))
            .env("OHJAA_STUB_IDENTITY", self.dir.join("identity.json"));
        command
    }

    /// Write a current node into a folder, as an accepted node is: in the
    /// home, committed there, which is what makes it delivered.
    fn node(&self, dir: &Path, id: &str, kind: &str, body: &str) {
        self.node_as_of(dir, id, kind, "2026-09-20", body);
    }

    /// A current node as of `as_of`, as [`Fixture::node`] writes one.
    fn node_as_of(&self, dir: &Path, id: &str, kind: &str, as_of: &str, body: &str) {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join(format!("{id}.md"));
        fs::write(
            &file,
            format!(
                "+++\nid = \"{id}\"\nkind = \"{kind}\"\nstatus = \"current\"\n\
                 as_of = {as_of}\norigin = [\"a test\"]\n+++\n{body}\n"
            ),
        )
        .unwrap();
        if file.starts_with(self.home_dir()) {
            self.commit_home(&file);
        }
    }

    /// The home: `$XDG_CONFIG_HOME/ohjaa`.
    fn home_dir(&self) -> PathBuf {
        self.dir.join("config/ohjaa")
    }

    /// Where the home keeps the accepted knowledge of `repo`'s clone.
    fn lessons_of(&self, repo: &Path) -> PathBuf {
        let git = repo.join(".git");
        let clone = fs::canonicalize(if git.exists() {
            git
        } else {
            repo.to_path_buf()
        })
        .unwrap();
        let name = clone
            .to_string_lossy()
            .trim_start_matches('/')
            .replace('%', "%25")
            .replace('/', "%2F");
        self.home_dir().join("lessons").join(name)
    }

    /// An accepted repo node of `repo`, as [`Fixture::node`] writes one.
    fn repo_node(&self, repo: &Path, id: &str, kind: &str, body: &str) {
        self.node(&self.lessons_of(repo), id, kind, body);
    }

    /// `file` committed in the home, as a decision commits it.
    /// git in the sandbox's home, as the person it stands for: their HOME
    /// and XDG folders, and [`test_git`]'s isolation.
    fn home_git(&self) -> Command {
        let mut command = test_git(&self.home_dir());
        command
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
            .env("HOME", self.dir.join("home"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_STATE_HOME", self.dir.join("state"));
        command
    }

    fn commit_home(&self, file: &Path) {
        let home = self.home_dir();
        let git = |args: &[&str]| {
            let status = self.home_git().args(args).status().unwrap();
            assert!(status.success(), "git {args:?} in the home");
        };
        if !home.join(".git").exists() {
            git(&["init", "-q"]);
        }
        let named = file
            .strip_prefix(&home)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        git(&["add", "-A", "--", &named]);
        git(&["commit", "-q", "-m", "decided", "--", &named]);
    }

    fn cleanup(self) {
        fs::remove_dir_all(self.dir).ok();
    }
}

/// What opens every knowledge section of a briefing.
const KNOWLEDGE_PREAMBLE: &str =
    "Knowledge (ohjaa, knowledge-node.v1): what the people you work for know and\n\
     have decided, as of the date on each entry. Follow it. If an entry looks\n\
     wrong or stale, say so instead of quietly working around it. Propose new\n\
     knowledge with `ohjaa propose`; a person accepts it, never you.\n";

/// The block `ohjaa apply` writes into an agent's own instruction file,
/// holding these lines.
fn applied_block(lines: &[&str]) -> String {
    format!(
        "<!-- ohjaa:knowledge begin: mine and machine, written by `ohjaa apply` and after each \
         decision, removed by `ohjaa apply --undo`; edit the nodes (`ohjaa list`), not this \
         block -->\nKnowledge (ohjaa): what the person you work for has decided and knows. \
         Follow it; if an entry looks wrong or stale, say so instead of \
         quietly working around it. Propose changes with `ohjaa propose`; a person accepts \
         them, never you.\n{}\n<!-- ohjaa:knowledge end -->\n",
        lines.join("\n")
    )
}

#[test]
fn an_agent_proposes_and_only_a_person_accepts() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("propose");
    let repo = fixture.make_git_repo("work");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "rust-only",
                "--kind",
                "decision",
                "--origin",
                "2026-09-16: 'we dont do python'",
                "Code",
                "is",
                "Rust.",
            ])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let waiting = fixture.dir.join("state/ohjaa/proposals/mine/rust-only.md");
    assert!(
        waiting.is_file(),
        "the proposal waits outside every repository"
    );
    assert!(fs::read_to_string(&waiting)
        .unwrap()
        .contains("status = \"proposed\""));

    let (stdout, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("No knowledge recorded yet"),
        "a proposal is not knowledge: {stdout}"
    );

    let (stdout, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["review", "--list"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("rust-only") && stdout.contains("we dont do python"),
        "{stdout}"
    );

    // Tests run without a terminal, exactly like an agent.
    for decision in [
        vec!["accept", "rust-only"],
        vec!["reject", "rust-only"],
        vec!["review"],
    ] {
        let (_, stderr, code) = output_of(fixture.ohjaa().args(&decision).current_dir(&repo));
        assert_eq!(code, Some(3), "{decision:?}: {stderr}");
        assert!(stderr.contains("only a person may"), "{stderr}");
    }
    assert!(waiting.is_file(), "a refused decision changes nothing");
    assert!(!fixture.dir.join("config/ohjaa/mine/rust-only.md").exists());
    fixture.cleanup();
}

/// A proposal emits one `knowledge.proposed` occurrence under the home.
#[test]
fn a_proposal_emits_a_knowledge_proposed_occurrence() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("occurrence");
    let repo = fixture.make_git_repo("work");
    let (_, stderr, code) = output_of(
        fixture
            .ohjaa()
            .env("TOIMIJA_WORK_ID", "wid.0123456789abcdef0123456789abcdef")
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "rust-only",
                "--kind",
                "decision",
                "--origin",
                "a test",
                "Code is Rust.",
            ])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let files: Vec<_> = fs::read_dir(fixture.home_dir().join("occurrences"))
        .unwrap()
        .collect();
    assert_eq!(files.len(), 1);
    let path = files[0].as_ref().unwrap().path();
    let occurrence: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap_or_else(|e| panic!("occurrence: {e}")))
            .unwrap();
    assert_eq!(occurrence["source"], "ohjaa");
    assert_eq!(occurrence["type"], "knowledge.proposed");
    assert_eq!(
        occurrence["id"],
        path.file_stem().unwrap().to_str().unwrap()
    );
    assert!(occurrence["id"]
        .as_str()
        .unwrap()
        .starts_with("proposed-mine-rust-only-"));
    assert_eq!(occurrence["schema_id"], "sdlc.knowledge.proposed");
    assert_eq!(occurrence["correlation_keys"][0], "mine-rust-only");
    assert_eq!(
        occurrence["correlation_keys"][1],
        "wid.0123456789abcdef0123456789abcdef"
    );
    assert_eq!(occurrence["data"]["scope"], "mine");
    assert_eq!(occurrence["data"]["kind"], "decision");
    fixture.cleanup();
}

#[test]
fn repo_events_only_correlate_a_matching_launch() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("knowledge-operation");
    let here = fixture.make_git_repo("here");
    let other = fixture.make_git_repo("other");
    for (id, root, session, start, linked) in [
        ("here", &here, "100-42", "work-100-42", true),
        ("other", &other, "100-42", "work-100-42", false),
        ("invalid", &here, "wrong", "work-wrong", false),
        ("mismatch", &here, "100-42", "work-101-42", false),
    ] {
        let (_, stderr, code) = output_of(
            fixture
                .ohjaa()
                .current_dir(&here)
                .env("TOIMIJA_SESSION", session)
                .env("TOIMIJA_WORK_STARTED_ID", start)
                .env("TOIMIJA_REPO_ROOT", root)
                .args([
                    "propose", "--scope", "repo", "--id", id, "--kind", "decision", "--origin",
                    "a test", "Test.",
                ]),
        );
        assert_eq!(code, Some(0), "{stderr}");
        let event = fs::read_dir(fixture.home_dir().join("occurrences"))
            .unwrap()
            .map(|entry| {
                serde_json::from_slice::<serde_json::Value>(
                    &fs::read(entry.unwrap().path()).unwrap(),
                )
                .unwrap()
            })
            .find(|e| e["data"]["id"] == id)
            .unwrap();
        let keys = event["correlation_keys"].as_array().unwrap();
        assert_eq!(keys.len(), if linked { 2 } else { 1 }, "{id}");
        if linked {
            assert_eq!(keys[1], session);
        }
    }
    fixture.cleanup();
}

#[test]
fn retention_only_removes_old_raw_knowledge_events() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("knowledge-budget");
    let repo = fixture.make_git_repo("work");
    let dir = fixture.home_dir().join("occurrences");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..201 {
        let event = serde_json::json!({
            "id":i.to_string(), "source":"ohjaa", "type":"knowledge.proposed", "severity":"info",
            "timestamp":"2026-01-01T00:00:00Z", "schema_id":"sdlc.knowledge.proposed", "schema_version":"1",
            "enrichment_state":if i == 200 { "entity_resolved" } else { "raw" }, "data":{}
        });
        let path = dir.join(format!("{i}.json"));
        fs::write(&path, event.to_string()).unwrap();
        if i == 0 || i == 200 {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
                .unwrap();
        }
    }
    fs::write(dir.join("notes.json"), "{}").unwrap();
    fs::write(dir.join("broken.json"), "{").unwrap();
    let (_, stderr, code) = output_of(fixture.ohjaa().current_dir(&repo).args([
        "propose", "--scope", "mine", "--id", "new-item", "--kind", "decision", "--origin",
        "a test", "Test.",
    ]));
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!dir.join("0.json").exists());
    assert!(dir.join("200.json").is_file());
    assert_eq!(fs::read_to_string(dir.join("notes.json")).unwrap(), "{}");
    assert_eq!(fs::read_to_string(dir.join("broken.json")).unwrap(), "{");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 203);
    fixture.cleanup();
}

#[test]
fn an_unwritable_store_does_not_block_a_proposal() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("occurrence-blocked");
    let repo = fixture.make_git_repo("work");
    fs::create_dir_all(fixture.home_dir()).unwrap();
    let blocked = fixture.home_dir().join("occurrences");
    fs::write(&blocked, "reserved").unwrap();
    let (_, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args([
                "propose", "--scope", "mine", "--id", "rule", "--kind", "decision", "--origin",
                "a test", "Test.",
            ])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.contains("occurrence write failed"));
    assert_eq!(fs::read_to_string(blocked).unwrap(), "reserved");
    assert!(fixture
        .dir
        .join("state/ohjaa/proposals/mine/rule.md")
        .is_file());
    fixture.cleanup();
}

/// D-16 regression for WP-01 O1: the old fixed `<id>.md.tmp` publication
/// followed this link and overwrote its outside target. The unique no-follow
/// publisher must refuse the planted temporary link with exit 4, name it on
/// stderr, preserve both the link and its target, and leave no destination or
/// temporary publication behind.
#[test]
fn no_proposal_is_written_through_a_temporary_file_link() {
    // A safety invariant must not pass vacuously: without Git this test
    // fails loudly instead of skipping.
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("propose-tmp-link");
    let repo = fixture.make_git_repo("work");
    let proposals = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&proposals).unwrap();
    let outside = fixture.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.md");
    let original = "VICTIM-ORIGINAL-BYTES\n";
    fs::write(&victim, original).unwrap();
    let destination = proposals.join("audit-link.md");
    let temporary = proposals.join("audit-link.md.tmp");
    std::os::unix::fs::symlink(&victim, &temporary).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "audit-link",
                "--kind",
                "fact",
                "--origin",
                "audit reproduction",
                "Replacement body.",
            ])
            .current_dir(&repo),
    );

    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        original,
        "nothing is written where the temporary file's link points: {stdout}{stderr}"
    );
    assert_eq!(
        code,
        Some(4),
        "a proposal whose temporary file is a link is refused under D-16: {stdout}{stderr}"
    );
    assert!(
        stderr.contains("is a link") && stderr.contains("audit-link"),
        "the refusal names the link: {stderr}"
    );
    assert!(
        fs::symlink_metadata(&destination).is_err(),
        "no proposal and no link is left at the destination"
    );
    assert!(
        fs::symlink_metadata(&temporary).is_ok_and(|meta| meta.file_type().is_symlink()),
        "the refused temporary link is not destroyed"
    );
    assert_eq!(
        fs::read_dir(&proposals).unwrap().count(),
        1,
        "no unique temporary file or proposal is left behind"
    );
    fixture.cleanup();
}

/// D-16 destination variant: a proposal must never replace a linked `<id>.md`.
/// The refusal is visible with exit 4 and names the link; the link and the
/// outside bytes it points to remain exactly as they were.
#[test]
fn no_proposal_replaces_a_link_at_its_destination() {
    // A safety invariant must not pass vacuously: without Git this test
    // fails loudly instead of skipping.
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("propose-dest-link");
    let repo = fixture.make_git_repo("work");
    let proposals = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&proposals).unwrap();
    let outside = fixture.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.md");
    let original = "VICTIM-ORIGINAL-BYTES\n";
    fs::write(&victim, original).unwrap();
    let destination = proposals.join("audit-link.md");
    std::os::unix::fs::symlink(&victim, &destination).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "audit-link",
                "--kind",
                "fact",
                "--origin",
                "audit reproduction",
                "Replacement body.",
            ])
            .current_dir(&repo),
    );

    // The rename does not follow the destination link, so what it points to
    // is not written even today; what is missing today is the refusal.
    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        original,
        "nothing is written where the destination link points: {stdout}{stderr}"
    );
    assert_eq!(
        code,
        Some(4),
        "a proposal whose destination is a link is refused under D-16: {stdout}{stderr}"
    );
    assert!(
        stderr.contains("is a link") && stderr.contains("audit-link"),
        "the refusal names the link: {stderr}"
    );
    assert!(
        fs::symlink_metadata(&destination).is_ok_and(|meta| meta.file_type().is_symlink()),
        "the destination link is left as it was, not replaced"
    );
    assert_eq!(fs::read_link(&destination).unwrap(), victim);
    assert_eq!(
        fs::read_dir(&proposals).unwrap().count(),
        1,
        "no unique temporary file or proposal is left beside the refused link"
    );
    fixture.cleanup();
}

/// D-16 also covers the state root itself, not just links in the config home.
/// A linked proposals folder is neither read nor used as a publication path.
#[test]
fn no_proposal_is_written_through_a_linked_state_folder() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("propose-state-link");
    let repo = fixture.make_git_repo("work");
    let state = fixture.dir.join("state/ohjaa");
    let proposals = state.join("proposals");
    let outside = fixture.dir.join("outside-proposals");
    let (outside_proposal, original) = waiting_proposal(
        &outside.join("mine"),
        "audit-link",
        "OUTSIDE-PROPOSAL-MUST-NOT-BE-READ",
    );
    fs::create_dir_all(&state).unwrap();
    std::os::unix::fs::symlink(&outside, &proposals).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo)
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "audit-link",
                "--kind",
                "fact",
                "--origin",
                "audit reproduction",
                "Replacement body.",
            ])
            .current_dir(&repo),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("is a link") && stderr.contains("proposals"),
        "the state link is named: {stderr}"
    );
    assert_eq!(fs::read(&outside_proposal).unwrap(), original.as_bytes());
    assert_eq!(fs::read_link(&proposals).unwrap(), outside);
    assert!(!stdout.contains("proposed audit-link"), "{stdout}");
    fixture.cleanup();
}

/// Knowledge comes from three scopes alone: the repository's, mine and
/// machine. A team checkout named the way an earlier ohjaa read one (a file
/// `ours` in the home, or `OHJAA_OURS`) is nothing to this one: its nodes are
/// not briefed, listed or checked, and no proposal goes there.
#[test]
fn knowledge_comes_only_from_the_repository_mine_and_machine() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("three-scopes");
    let repo = fixture.make_git_repo("work");
    let (named, set) = (fixture.dir.join("named"), fixture.dir.join("set"));
    fs::create_dir_all(fixture.dir.join("config/ohjaa")).unwrap();
    fs::write(
        fixture.dir.join("config/ohjaa/ours"),
        format!("{}\n", named.display()),
    )
    .unwrap();
    fixture.node(&named.join("knowledge"), "named-rule", "decision", "Named.");
    fixture.node(&set.join("knowledge"), "set-rule", "decision", "Set.");
    fixture.repo_node(&repo, "repo-rule", "decision", "Repository rule.");
    let config = fixture.dir.join("config/ohjaa");
    fixture.node(&config.join("mine"), "my-rule", "decision", "My rule.");
    fixture.node(&config.join("machine"), "box-rule", "fact", "Box fact.");
    let run = |args: &[&str]| {
        output_of(
            fixture
                .ohjaa()
                .env("OHJAA_OURS", &set)
                .args(args)
                .current_dir(&repo),
        )
    };

    let (brief, stderr, code) = run(&["brief", "--knowledge-only"]);
    assert_eq!(code, Some(0), "{stderr}");
    for said in ["Repository rule.", "My rule.", "Box fact."] {
        assert!(brief.contains(said), "{said}: {brief}");
    }
    assert!(
        !brief.contains("Named.") && !brief.contains("Set."),
        "{brief}"
    );
    let (list, stderr, code) = run(&["list", "--all"]);
    assert_eq!(code, Some(0), "{stderr}");
    let ids: Vec<&str> = list
        .lines()
        .filter(|line| !line.starts_with(' '))
        .filter_map(|line| line.split_whitespace().nth(3))
        .collect();
    assert_eq!(ids, ["repo-rule", "my-rule", "box-rule"], "{list}");
    let (check, stderr, code) = run(&["check"]);
    assert_eq!(code, Some(0), "{check}{stderr}");
    let mut scopes: Vec<&str> = check
        .lines()
        .filter_map(|line| line.strip_prefix("scope"))
        .filter_map(|rest| rest.split_whitespace().next())
        .collect();
    scopes.dedup();
    assert_eq!(scopes, ["repo", "mine", "machine"], "{check}");
    assert!(check.contains("summary  3 current,"), "{check}");

    let (_, stderr, code) = run(&[
        "propose", "--scope", "ours", "--id", "team", "--kind", "decision", "--origin", "why",
        "Team.",
    ]);
    assert_eq!(code, Some(2), "wrong usage: {stderr}");
    assert!(
        stderr.contains("`ours` is not a scope: repo, mine or machine"),
        "{stderr}"
    );
    assert!(!fixture.dir.join("state/ohjaa/proposals").exists());
    fixture.cleanup();
}

#[test]
fn a_proposal_that_would_not_hold_is_refused_and_written_nowhere() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("refuse");
    let repo = fixture.make_git_repo("work");
    fixture.repo_node(&repo, "team-rule", "decision", "Shared.");
    let (_, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args([
                "propose",
                "--scope",
                "mine",
                "--id",
                "my-override",
                "--kind",
                "decision",
                "--origin",
                "why",
                "--supersedes",
                "team-rule",
                "Mine instead.",
            ])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(3), "{stderr}");
    assert!(stderr.contains("cross-scope-supersedes"), "{stderr}");
    assert!(!fixture
        .dir
        .join("state/ohjaa/proposals/mine/my-override.md")
        .exists());
    fixture.cleanup();
}

#[test]
fn the_briefing_orders_knowledge_by_scope_then_kind() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("order");
    let repo = fixture.make_git_repo("work");
    fixture.node(
        &fixture.dir.join("config/ohjaa/machine"),
        "lima",
        "fact",
        "Lima is here.",
    );
    fixture.node(
        &fixture.dir.join("config/ohjaa/mine"),
        "answer-first",
        "taste",
        "Answer first.",
    );
    fixture.repo_node(&repo, "uploader", "fact", "Sam owns the uploader.");
    fixture.node(
        &fixture.dir.join("config/ohjaa/mine"),
        "plain",
        "taste",
        "Plain English.",
    );
    fixture.node(
        &fixture.dir.join("config/ohjaa/mine"),
        "rust",
        "decision",
        "Rust only.",
    );
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let order: Vec<usize> = [
        "Sam owns",
        "Rust only.",
        "Answer first.",
        "Plain English.",
        "Lima is here.",
    ]
    .iter()
    .map(|text| {
        stdout
            .find(text)
            .unwrap_or_else(|| panic!("{text} missing: {stdout}"))
    })
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{stdout}");
    assert!(stdout.contains("(rust · as of 2026-09-20)"), "{stdout}");
    fixture.cleanup();
}

/// Over its budget (12,000 bytes) the briefing degrades: every decision in
/// full, then taste, lesson and fact, each newest first, while they fit
/// with the count of the rest, then that count, and exits 4. One node over:
/// only the oldest fact goes.
#[test]
fn the_briefing_keeps_every_decision_then_fills_its_budget_by_priority() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("briefing-budget");
    let repo = fixture.make_git_repo("work");
    let (mine, machine) = (
        fixture.dir.join("config/ohjaa/mine"),
        fixture.dir.join("config/ohjaa/machine"),
    );
    let long = |sentence: &str, times: usize| sentence.repeat(times).trim_end().to_owned();
    let (small, answer, menu, vm, lima) = (
        long("Keep it small. ", 172),
        long("Answer first. ", 187),
        long("A menu is stopping. ", 129),
        long("The VM empties its tmp. ", 108),
        long("Lima is here. ", 187),
    );
    fixture.node(&mine, "rust", "decision", "Rust only.");
    fixture.node(&machine, "tmp", "decision", "Builds in /tmp.");
    fixture.node_as_of(&mine, "small", "taste", "2026-09-20", &small);
    fixture.node_as_of(&mine, "answer", "taste", "2026-09-10", &answer);
    fixture.node_as_of(&mine, "menu", "lesson", "2026-09-20", &menu);
    fixture.node_as_of(&machine, "vm", "fact", "2026-09-20", &vm);
    fixture.node_as_of(&machine, "lima", "fact", "2026-09-10", &lima);
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "{KNOWLEDGE_PREAMBLE}\nMine: how the person you work for likes to work:\n\
             - [decision] Rust only.\n  (rust · as of 2026-09-20)\n\
             - [taste] {answer}\n  (answer · as of 2026-09-10)\n\
             - [taste] {small}\n  (small · as of 2026-09-20)\n\
             - [lesson] {menu}\n  (menu · as of 2026-09-20)\n\
             \nThis machine:\n- [decision] Builds in /tmp.\n  (tmp · as of 2026-09-20)\n\
             - [fact] {vm}\n  (vm · as of 2026-09-20)\n\
             \n1 more: `ohjaa list`\n"
        )
    );
    assert!(
        stderr.contains(
            "the briefing holds every decision and 4 more, and names the other 1 by count; \
             merge or retire some (`ohjaa check`)"
        ),
        "{stderr}"
    );
    fixture.cleanup();
}

/// The agent's own instruction file holds mine and machine, current, byte
/// for byte the block apply would write now: the briefing leaves them out
/// and says where they are. Otherwise it carries them and says why, each in
/// one line, and a flag on a node it left out is still said.
#[test]
fn the_briefing_leaves_out_what_the_agents_own_file_holds_current() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("own-file");
    let repo = fixture.make_git_repo("work");
    let (mine, machine) = (
        fixture.dir.join("config/ohjaa/mine"),
        fixture.dir.join("config/ohjaa/machine"),
    );
    fixture.node(&mine, "rust", "decision", "Rust only.");
    fixture.node(&mine, "small", "taste", "Keep it small.");
    fixture.node(&machine, "lima", "fact", "Lima is here.");
    let file = fixture.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let current = applied_block(&[
        "- decision: Rust only.",
        "- taste: Keep it small.",
        "- fact: Lima is here.",
    ]);
    fs::write(&file, format!("# My notes\n\n{current}")).unwrap();
    let brief = |agent: &str| {
        let (stdout, stderr, code) = output_of(
            fixture
                .ohjaa()
                .args(["brief", "--knowledge-only", "--agent", agent])
                .current_dir(&repo),
        );
        assert_eq!(code, Some(0), "{stderr}");
        stdout
    };
    let file_shown = file.display().to_string();
    assert_eq!(
        brief("claude"),
        format!(
            "Mine and machine (3 nodes) are not repeated here: \
             Claude Code has them from its own instructions, {file_shown}, whose ohjaa block is \
             current.\n"
        )
    );
    // The agent as a path: its file name says which it is.
    assert_eq!(brief("/opt/bin/claude"), brief("claude"));
    // A flag the block cannot carry: that node is repeated, with its flag.
    fs::write(
        machine.join("lima.md"),
        "+++\nid = \"lima\"\nkind = \"fact\"\nstatus = \"current\"\nas_of = 2026-09-20\n\
         origin = [\"a test\"]\nholds_while = [\"command:no-such-command-ohjaa-test\"]\n+++\n\
         Lima is here.\n",
    )
    .unwrap();
    fixture.commit_home(&machine.join("lima.md"));
    assert_eq!(
        brief("claude"),
        format!(
            "{KNOWLEDGE_PREAMBLE}\nThis machine:\n- [fact] Lima is here.\n  \
             (lima · as of 2026-09-20)\n  ! may no longer hold: \
             command:no-such-command-ohjaa-test is false\n\nMine and machine (3 nodes) are not \
             repeated here: Claude Code has them from its own instructions, {file_shown}, whose \
             ohjaa block is current. Flagged, so repeated above: lima.\n"
        )
    );
    fixture.node(&machine, "lima", "fact", "Lima is here.");
    // No agent ohjaa writes the own file of: the briefing as it always was,
    // and nothing said.
    let full = format!(
        "{KNOWLEDGE_PREAMBLE}\nMine: how the person you work for likes to work:\n\
         - [decision] Rust only.\n  (rust · as of 2026-09-20)\n\
         - [taste] Keep it small.\n  (small · as of 2026-09-20)\n\nThis machine:\n\
         - [fact] Lima is here.\n  (lima · as of 2026-09-20)\n"
    );
    assert_eq!(brief("sh"), full);
    let (unnamed, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!((unnamed, code), (full.clone(), Some(0)), "{stderr}");
    // Carried in full, and why.
    let carried = |agent: &str, why: &str| {
        format!(
            "{full}\nMine and machine are carried here, not left to {agent}'s own \
             instructions: {why}.\n"
        )
    };
    // Stale: what the block holds is not what apply would write now.
    fs::write(
        &file,
        format!(
            "# My notes\n\n{}",
            applied_block(&["- decision: Rust only."])
        ),
    )
    .unwrap();
    assert_eq!(
        brief("claude"),
        carried(
            "Claude Code",
            &format!(
                "the ohjaa block in {file_shown} is not the one `ohjaa apply` would write now"
            )
        )
    );
    // No block.
    fs::write(&file, "# My notes\n").unwrap();
    assert_eq!(
        brief("claude"),
        carried(
            "Claude Code",
            &format!("{file_shown} holds no ohjaa block (`ohjaa apply` writes it)")
        )
    );
    // A block apply did not write.
    fs::write(
        &file,
        "# My notes\n\n<!-- ohjaa:knowledge begin: generated by `ohjaa brief --write`; edit the \
         nodes, not this block -->\nRust only.\n<!-- ohjaa:knowledge end -->\n",
    )
    .unwrap();
    assert_eq!(
        brief("claude"),
        carried(
            "Claude Code",
            &format!(
                "the ohjaa block in {file_shown} is not apply's: `ohjaa brief --write` or the \
                 person wrote it"
            )
        )
    );
    // Two blocks: not one block ohjaa can read.
    fs::write(&file, format!("{current}\n{current}")).unwrap();
    assert_eq!(
        brief("claude"),
        carried(
            "Claude Code",
            &format!(
                "{file_shown} cannot be read as one ohjaa block (the file has an ohjaa knowledge \
                 marker without its partner, or more than one block; fix it by hand)"
            )
        )
    );
    // A file that cannot be read at all (unless the tests run as root).
    fs::write(&file, &current).unwrap();
    make_mode(&file, 0o000);
    if fs::read(&file).is_err() {
        assert_eq!(
            brief("claude"),
            carried(
                "Claude Code",
                &format!("{file_shown} cannot be read (Permission denied (os error 13))")
            )
        );
    }
    make_mode(&file, 0o644);
    // No file.
    fs::remove_file(&file).unwrap();
    assert_eq!(
        brief("claude"),
        carried("Claude Code", &format!("{file_shown} does not exist"))
    );
    let codex = fixture.dir.join("home/.codex/AGENTS.md");
    assert_eq!(
        brief("codex"),
        carried("Codex", &format!("{} does not exist", codex.display()))
    );
    // Codex reads its override first, where there is one.
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::write(&codex, &current).unwrap();
    let only_the_line = |file: &Path| {
        format!(
            "Mine and machine (3 nodes) are not repeated here: Codex has them from \
             its own instructions, {}, whose ohjaa block is current.\n",
            file.display()
        )
    };
    assert_eq!(brief("codex"), only_the_line(&codex));
    let wins = codex.with_file_name("AGENTS.override.md");
    fs::write(&wins, "# Override\n").unwrap();
    assert_eq!(
        brief("codex"),
        carried(
            "Codex",
            &format!(
                "{} holds no ohjaa block (`ohjaa apply` writes it)",
                wins.display()
            )
        )
    );
    fixture.cleanup();
}

/// The agent's block and the briefing both cut: the line says how many of
/// the nodes the file does not hold the briefing names only by count.
#[test]
fn the_line_says_how_many_the_briefing_could_only_count() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("both-cut");
    let repo = fixture.make_git_repo("work");
    let (mine, machine) = (
        fixture.dir.join("config/ohjaa/mine"),
        fixture.dir.join("config/ohjaa/machine"),
    );
    fixture.node(&mine, "rust", "decision", "Rust only.");
    let mut lines = vec!["- decision: Rust only.".to_owned()];
    for n in 0..40 {
        let body = format!("Taste {n:02}: {}", "keep it short ".repeat(12))
            .trim_end()
            .to_owned();
        fixture.node(&mine, &format!("t{n:02}"), "taste", &body);
        lines.push(format!("- taste: {body}"));
    }
    let (lima, vm) = (
        "Lima is here. ".repeat(25).trim_end().to_owned(),
        "The VM is slim. ".repeat(22).trim_end().to_owned(),
    );
    fixture.node_as_of(&machine, "lima", "fact", "2026-09-10", &lima);
    fixture.node_as_of(&machine, "vm", "fact", "2026-09-12", &vm);
    // The block: every decision and taste, both facts by count.
    lines.push("2 more: `ohjaa list`".to_owned());
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let file = fixture.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, applied_block(&lines)).unwrap();
    let line = format!(
        "Mine and machine: Claude Code has 41 of their 43 nodes from its own instructions, {}, \
         whose ohjaa block is current; the other 2 are above, 1 of them only by count.",
        file.display()
    );
    // Sized so that the briefing holds the repository's taste (no agent's
    // own file holds a repository's knowledge) and the newer fact, and the
    // older only by count.
    let team = "y".repeat(11_000 - line.len());
    fixture.repo_node(&repo, "team", "taste", &team);
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only", "--agent", "claude"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "{KNOWLEDGE_PREAMBLE}\nThis repository:\n\
             - [taste] {team}\n  (team · as of 2026-09-20 · not yet in AGENTS.md)\n\n\
             This machine:\n- [fact] {vm}\n  \
             (vm · as of 2026-09-12)\n\n1 more: `ohjaa list`\n\n{line}\n"
        )
    );
    fixture.cleanup();
}

/// The one line about mine and machine is part of the knowledge section,
/// and so inside its budget: it takes the room of the last node to fit.
#[test]
fn the_line_about_mine_and_machine_is_inside_the_budget() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("line-budget");
    let repo = fixture.make_git_repo("work");
    let (mine, machine) = (
        fixture.dir.join("config/ohjaa/mine"),
        fixture.dir.join("config/ohjaa/machine"),
    );
    let pi = fixture.dir.join("home/.pi/agent/AGENTS.md");
    let line = format!(
        "Mine and machine are carried here, not left to pi's own instructions: {} does not \
         exist.",
        pi.display()
    );
    // Sized so that the nodes fit the briefing's 12,000 bytes alone, and
    // with the line are 10 over.
    let pad = "x".repeat(11_513 - line.len());
    fixture.node(&mine, "rust", "decision", "Rust only.");
    fixture.node(&mine, "pad", "taste", &pad);
    fixture.node_as_of(&machine, "lima", "fact", "2026-09-10", "Lima is here.");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only", "--agent", "pi"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "{KNOWLEDGE_PREAMBLE}\nMine: how the person you work for likes to work:\n\
             - [decision] Rust only.\n  (rust · as of 2026-09-20)\n- [taste] {pad}\n  \
             (pad · as of 2026-09-20)\n\n1 more: `ohjaa list`\n\n{line}\n"
        )
    );
    assert_eq!(stdout.len(), 12_000 - 35);
    fixture.cleanup();
}

#[test]
fn a_scoped_repositorys_knowledge_alone_still_opens_with_the_preamble() {
    let fixture = Fixture::new("preamble-alone");
    let repo = fixture.make_git_repo("selected");
    fixture.set_identity(r#"{"repo":{"name":"selected","role":"selected role","not_roles":[]}}"#);
    // No mine or machine knowledge at all: only the scoped repository's.
    fixture.repo_node(&repo, "repo-rule", "decision", "Selected repository rule.");
    let (brief, stderr, code) = output_of(fixture.ohjaa_in(&fixture.dir).args([
        "brief",
        "--scope",
        repo.to_str().unwrap(),
    ]));
    assert_eq!(code, Some(0), "{stderr}");
    let preamble = brief
        .find("Knowledge (ohjaa, knowledge-node.v1)")
        .expect(&brief);
    assert_eq!(
        brief
            .matches("Knowledge (ohjaa, knowledge-node.v1)")
            .count(),
        1,
        "{brief}"
    );
    assert!(
        preamble < brief.find("Selected repository rule.").unwrap(),
        "said once, before the first knowledge: {brief}"
    );
    // Its role, as `toimija enter --identity --json` declares it.
    assert!(brief.contains("- selected — selected role ("), "{brief}");
    fixture.cleanup();
}

#[test]
fn check_reports_broken_nodes_and_flags() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("check");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.dir.join("config/ohjaa/mine");
    fixture.node(&mine, "fine", "taste", "Fine.");
    fs::write(mine.join("broken.md"), "no frontmatter\n").unwrap();
    fixture.commit_home(&mine.join("broken.md"));
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(1), "{stdout}");
    assert!(
        stdout.contains("broken.md") && stdout.contains("missing-frontmatter"),
        "{stdout}"
    );

    fs::remove_file(mine.join("broken.md")).unwrap();
    let machine = fixture.dir.join("config/ohjaa/machine");
    fs::create_dir_all(&machine).unwrap();
    fs::write(
        machine.join("old-tool.md"),
        "+++\nid = \"old-tool\"\nkind = \"fact\"\nstatus = \"current\"\nas_of = 2026-01-01\n\
         origin = [\"t\"]\nholds_while = [\"command:no-such-command-ohjaa-test\"]\n+++\nA tool.\n",
    )
    .unwrap();
    fixture.commit_home(&machine.join("old-tool.md"));
    fixture.commit_home(&mine.join("broken.md"));
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "flags alone are not errors: {stdout}");
    assert!(
        stdout.contains("command:no-such-command-ohjaa-test is false"),
        "{stdout}"
    );
    assert!(
        stdout.contains("fact last confirmed 266 days ago"),
        "{stdout}"
    );
    let (_, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["check", "--strict"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(1));
    fixture.cleanup();
}

/// The size and budget `ohjaa check`'s summary gives the repository's
/// briefing (`briefing <size>/<budget>`), when it gives one.
fn briefing_in_summary(stdout: &str) -> Option<(usize, usize)> {
    let summary = stdout.lines().find(|line| line.starts_with("summary"))?;
    let sizes = summary
        .split(", ")
        .find_map(|part| part.strip_prefix("briefing "))?;
    let (size, budget) = sizes.split_once('/')?;
    Some((size.trim().parse().ok()?, budget.trim().parse().ok()?))
}

/// A repository's briefing has a budget of its own, 12,000 bytes: global
/// knowledge and the repository's lessons of about 9,000 bytes are not
/// flagged, and `brief` delivers all of it. `--budget` sets that budget.
#[test]
fn a_repository_briefing_within_its_own_budget_is_not_flagged() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("repo-budget-fits");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.dir.join("config/ohjaa/mine");
    let small = "Keep it small. ".repeat(200).trim_end().to_owned();
    let team = "The team reads this. ".repeat(260).trim_end().to_owned();
    fixture.node(&mine, "rust", "decision", "Rust only.");
    fixture.node(&mine, "small", "taste", &small);
    fixture.repo_node(&repo, "team", "taste", &team);
    let (stdout, stderr, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let (size, budget) = briefing_in_summary(&stdout).unwrap_or_else(|| panic!("{stdout}"));
    assert!(
        (8_500..9_500).contains(&size),
        "about 9,000 bytes: {stdout}"
    );
    assert_eq!(budget, 12_000, "{stdout}");
    assert!(
        !stdout.lines().any(|line| line.starts_with("flag")),
        "nothing is flagged: {stdout}"
    );
    assert!(stdout.contains("0 flag(s)"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "budget   this repository's briefing: {size} of 12000 bytes\n"
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains("budget   the agents' own block (mine and machine): ")
            && stdout.contains(" of 8000 bytes\n"),
        "{stdout}"
    );
    let (brief, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.is_empty(), "nothing over a budget is said: {stderr}");
    assert!(
        brief.contains(&small) && brief.contains(&team) && !brief.contains("more: `ohjaa list`"),
        "every node in full: {brief}"
    );
    // `--budget` sets the repository briefing's budget, and only that.
    let (stdout, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["check", "--budget", "8500"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "flag     this repository's briefing is {size} bytes, over its budget of 8500: \
             merge or retire\n"
        )),
        "{stdout}"
    );
    assert!(
        !stdout.contains("the agents' own block (mine and machine) is"),
        "{stdout}"
    );
    assert_eq!(
        briefing_in_summary(&stdout),
        Some((size, 8_500)),
        "{stdout}"
    );
    fixture.cleanup();
}

/// Over 12,000 bytes a repository's briefing is flagged, as that budget,
/// and `brief` degrades: every decision in full, then taste before lesson,
/// then the count of the rest; it exits 4, since it delivered only part.
#[test]
fn a_repository_briefing_over_its_own_budget_is_flagged_and_degrades() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("repo-budget-over");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.dir.join("config/ohjaa/mine");
    let small = "Keep it small. ".repeat(200).trim_end().to_owned();
    let team = "The team reads this. ".repeat(260).trim_end().to_owned();
    let menu = "A menu is stopping. ".repeat(200).trim_end().to_owned();
    fixture.node(&mine, "rust", "decision", "Rust only.");
    fixture.node(&mine, "small", "taste", &small);
    fixture.repo_node(&repo, "team", "taste", &team);
    fixture.repo_node(&repo, "menu", "lesson", &menu);
    let (stdout, stderr, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "a flag is not an error: {stdout}{stderr}");
    let (size, budget) = briefing_in_summary(&stdout).unwrap_or_else(|| panic!("{stdout}"));
    assert!(size > 12_000 && budget == 12_000, "{stdout}");
    assert!(
        stdout.contains(&format!(
            "flag     this repository's briefing is {size} bytes, over its budget of 12000: \
             merge or retire\n"
        )),
        "{stdout}"
    );
    assert!(
        !stdout.contains("the agents' own block (mine and machine) is"),
        "the agents' block fits its own: {stdout}"
    );
    assert!(stdout.contains("1 flag(s)"), "{stdout}");
    let (_, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["check", "--strict"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(1));
    let (brief, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stderr}");
    assert!(
        brief.contains("- [decision] Rust only.")
            && brief.contains(&small)
            && brief.contains(&team)
            && !brief.contains(&menu)
            && brief.ends_with("\n1 more: `ohjaa list`\n"),
        "{brief}"
    );
    assert!(brief.len() <= 12_000, "{}", brief.len());
    assert!(
        stderr.contains("over the briefing budget of 12000 bytes")
            && stderr.contains("names the other 1 by count"),
        "{stderr}"
    );
    fixture.cleanup();
}

/// The agents' own block keeps its budget of 8,000 bytes: over it, `check`
/// flags it as that budget, in a repository whose briefing fits its own and
/// outside every repository, and `apply` still writes every decision and
/// names the rest by count.
#[test]
fn the_agents_block_over_its_own_budget_is_flagged_inside_a_repository_too() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("block-budget-over");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.dir.join("config/ohjaa/mine");
    let taste = |n: usize| format!("Taste {n}: {}", "Keep it small. ".repeat(185).trim_end());
    fixture.node(&mine, "rust", "decision", "Rust only.");
    for n in 1..=3 {
        fixture.node(&mine, &format!("t{n}"), "taste", &taste(n));
    }
    let flagged = |stdout: &str| {
        let line = stdout
            .lines()
            .find(|line| line.starts_with("flag     the agents' own block"))
            .unwrap_or_else(|| panic!("the block is flagged: {stdout}"));
        let size: usize = line
            .strip_prefix("flag     the agents' own block (mine and machine) is ")
            .and_then(|rest| rest.strip_suffix(" bytes, over its budget of 8000: merge or retire"))
            .and_then(|size| size.parse().ok())
            .unwrap_or_else(|| panic!("{line}"));
        assert!(size > 8_000, "{line}");
        size
    };
    let (stdout, stderr, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let block = flagged(&stdout);
    let (size, budget) = briefing_in_summary(&stdout).unwrap_or_else(|| panic!("{stdout}"));
    assert!(size <= 12_000 && budget == 12_000, "{stdout}");
    assert!(
        !stdout.contains("this repository's briefing is"),
        "{stdout}"
    );
    assert!(stdout.contains("1 flag(s)"), "{stdout}");
    // Outside every repository only the block's budget applies.
    let (outside, _, code) = output_of(fixture.ohjaa_in(&fixture.dir).arg("check"));
    assert_eq!(code, Some(0), "{outside}");
    assert_eq!(flagged(&outside), block);
    assert!(
        outside.contains(&format!(
            "budget   the agents' own block (mine and machine): {block} of 8000 bytes\n"
        )),
        "{outside}"
    );
    assert!(
        !outside.contains("this repository's briefing") && briefing_in_summary(&outside).is_none(),
        "{outside}"
    );
    // The briefing in the repository holds every node in full.
    let (brief, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        (1..=3).all(|n| brief.contains(&taste(n))) && !brief.contains("more: `ohjaa list`"),
        "{brief}"
    );
    // Apply, run in the repository, still holds the block to 8,000 bytes.
    let claude = fixture.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, "# My notes\n").unwrap();
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("apply")
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stderr.contains("over the 8000 bytes an agent's own instruction file holds"),
        "{stderr}"
    );
    let written = fs::read_to_string(&claude).unwrap();
    assert!(
        written.contains("- decision: Rust only.")
            && written.contains(&taste(1))
            && written.contains(&taste(2))
            && !written.contains(&taste(3))
            && written.contains("\n1 more: `ohjaa list`\n"),
        "{written}"
    );
    fixture.cleanup();
}

#[test]
fn brief_write_replaces_only_its_own_block() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("write");
    let repo = fixture.make_git_repo("work");
    fixture.repo_node(&repo, "rust", "decision", "Rust only.");
    let target = repo.join("AGENTS.md");
    let prefix = "# Mine\n\nKeep this line.\n";
    let tail = "\nHandwritten tail without a final newline";
    fs::write(&target, prefix).unwrap();
    for iteration in 0..2 {
        let (_, stderr, code) = output_of(
            fixture
                .ohjaa()
                .args(["brief", "--write"])
                .arg(&target)
                .current_dir(&repo),
        );
        assert_eq!(code, Some(0), "{stderr}");
        if iteration == 0 {
            // Put handwritten bytes after the owned block, so the second
            // write must replace the block in place rather than truncate them.
            let mut with_tail = fs::read_to_string(&target).unwrap();
            with_tail.push_str(tail);
            fs::write(&target, with_tail).unwrap();
        }
    }
    let written = fs::read_to_string(&target).unwrap();
    assert!(written.starts_with(prefix), "{written}");
    assert!(written.ends_with(tail), "{written}");
    assert_eq!(
        written.matches("ohjaa:knowledge begin").count(),
        1,
        "{written}"
    );
    assert!(written.contains("Rust only."), "{written}");
    fixture.cleanup();
}

/// A proposal waiting for a person, written as `ohjaa propose` writes it.
fn waiting_proposal(dir: &Path, id: &str, body: &str) -> (PathBuf, String) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("{id}.md"));
    let text = format!(
        "+++\nid = \"{id}\"\nkind = \"lesson\"\nstatus = \"proposed\"\nas_of = 2026-09-20\n\
         origin = [\"a test\"]\n+++\n{body}\n"
    );
    fs::write(&path, &text).unwrap();
    (path, text)
}

/// Agents propose one lesson several times over. Refusing what looks
/// repeated would drop real lessons for good, and a person is the only one
/// who decides: so each waits, and review shows a possible duplicate right
/// after what it may repeat, saying so. Nothing of that is stored.
#[test]
fn review_shows_a_possible_duplicate_after_what_it_may_repeat() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("review-duplicates");
    let repo = fixture.make_git_repo("work");
    fixture.node(
        &fixture.dir.join("config/ohjaa/mine"),
        "rust-elixir-only",
        "decision",
        "Code is Rust or Elixir.",
    );
    let proposals = fixture.dir.join("state/ohjaa/proposals");
    waiting_proposal(
        &proposals.join("machine"),
        "start-sessions-through-ohjaa-run",
        "Start every agent session through `ohjaa run`.",
    );
    for (scope, id, refines) in [
        ("machine", "start-agents-through-ohjaa-run", None),
        ("mine", "code-is-rust-or-elixir", None),
        (
            "machine",
            "pi-sessions-need-a-wrapper-too",
            Some("start-sessions-through-ohjaa-run"),
        ),
    ] {
        let mut propose = fixture.ohjaa();
        propose
            .args(["propose", "--scope", scope, "--id", id, "--kind", "lesson"])
            .args(["--origin", "a test", "The lesson."])
            .current_dir(&repo);
        if let Some(base) = refines {
            propose.args(["--refines", base]);
        }
        let (stdout, stderr, code) = output_of(&mut propose);
        assert_eq!(code, Some(0), "{id}: {stdout}{stderr}");
    }
    let (listed, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["review", "--list"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let at = |text: &str| {
        listed
            .find(text)
            .unwrap_or_else(|| panic!("{text}\n{listed}"))
    };
    assert!(
        at("\nstart-sessions-through-ohjaa-run  [") < at("\nstart-agents-through-ohjaa-run  [")
            && at("\nstart-agents-through-ohjaa-run  [")
                < at("possible duplicate of: start-sessions-through-ohjaa-run (waiting too)"),
        "{listed}"
    );
    assert!(
        listed
            .contains("possible duplicate of: rust-elixir-only (current: Code is Rust or Elixir.)"),
        "{listed}"
    );
    assert!(
        listed.contains(
            "refines: start-sessions-through-ohjaa-run (waiting too); it can be accepted once \
             that one is"
        ),
        "{listed}"
    );
    assert!(listed.contains("4 waiting"), "{listed}");
    fixture.cleanup();
}

#[test]
fn review_does_not_claim_an_empty_queue_when_a_proposal_is_unreadable() {
    let fixture = Fixture::new("review-unreadable");
    let proposals = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&proposals).unwrap();
    fs::write(proposals.join("broken.md"), "not a knowledge node\n").unwrap();
    let (stdout, stderr, code) = output_of(fixture.ohjaa().args(["review", "--list"]));
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(stderr.contains("unreadable proposal"), "{stderr}");
    assert!(
        stdout.contains("No readable proposals; 1 could not be read"),
        "{stdout}"
    );
    assert!(!stdout.contains("nothing is waiting"), "{stdout}");
    fixture.cleanup();
}

#[test]
fn review_list_json_reports_the_waiting_proposals_fields() {
    let fixture = Fixture::new("review-json-fields");
    let proposals = fixture.dir.join("state/ohjaa/proposals/mine");
    waiting_proposal(
        &proposals,
        "ask-before-deps",
        "Ask before adding a dependency.",
    );
    let (stdout, stderr, code) = output_of(fixture.ohjaa().args(["review", "--list", "--json"]));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let json: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("valid JSON: {e}: {stdout}"));
    assert_eq!(json["schema"], "ohjaa-pending.v1");
    let waiting = json["waiting"].as_array().expect("waiting is an array");
    assert_eq!(waiting.len(), 1, "{json}");
    assert_eq!(waiting[0]["id"], "ask-before-deps");
    assert_eq!(waiting[0]["kind"], "lesson");
    assert_eq!(waiting[0]["scope"], "mine");
    assert_eq!(waiting[0]["title"], "Ask before adding a dependency.");
    assert!(waiting[0].get("repo").is_none(), "{json}");
    assert_eq!(json["unreadable"], serde_json::json!([]));
    fixture.cleanup();
}

#[test]
fn review_list_json_is_empty_when_nothing_waits() {
    let fixture = Fixture::new("review-json-empty");
    let (stdout, stderr, code) = output_of(fixture.ohjaa().args(["review", "--list", "--json"]));
    assert_eq!(code, Some(0), "{stderr}");
    let json: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("valid JSON: {e}: {stdout}"));
    assert_eq!(json["waiting"], serde_json::json!([]));
    assert_eq!(json["unreadable"], serde_json::json!([]));
    fixture.cleanup();
}

#[test]
fn review_list_json_reports_unreadable_proposals_with_exit_4() {
    let fixture = Fixture::new("review-json-unreadable");
    let proposals = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&proposals).unwrap();
    fs::write(proposals.join("broken.md"), "not a knowledge node\n").unwrap();
    let (stdout, stderr, code) = output_of(fixture.ohjaa().args(["review", "--list", "--json"]));
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    let json: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("valid JSON at exit 4: {e}: {stdout}"));
    assert_eq!(json["waiting"], serde_json::json!([]));
    let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(error["code"], 4);
    assert!(error["message"].as_str().unwrap().contains("unreadable"));
    assert!(error.get("cause").is_some());
    assert_eq!(
        json["unreadable"].as_array().map(|a| a.len()),
        Some(1),
        "{json}"
    );
    fixture.cleanup();
}

#[test]
fn review_json_without_list_is_refused() {
    let fixture = Fixture::new("review-json-nolist");
    let (_, stderr, code) = output_of(fixture.ohjaa().args(["review", "--json"]));
    assert_eq!(code, Some(2), "{stderr}");
    let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(error["code"], 2);
    assert!(error["cause"].as_str().unwrap().contains("--list"));
    fixture.cleanup();
}

#[test]
fn a_file_inside_a_repository_gets_only_the_repositorys_knowledge() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("sharedwrite");
    let repo = fixture.make_git_repo("work");
    fixture.repo_node(&repo, "rust", "decision", "Rust only.");
    fixture.node(
        &fixture.dir.join("config/ohjaa/mine"),
        "answer-first",
        "taste",
        "Answer first.",
    );
    fixture.node(
        &fixture.dir.join("config/ohjaa/machine"),
        "lima",
        "fact",
        "Lima is here.",
    );
    let (_, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--write", "AGENTS.md"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stderr.contains("wrote the repository's knowledge into"),
        "{stderr}"
    );
    let written = fs::read_to_string(repo.join("AGENTS.md")).unwrap();
    assert!(written.contains("Rust only."), "{written}");
    assert!(
        !written.contains("Answer first.") && !written.contains("Lima is here."),
        "one person's knowledge never lands in a shared file: {written}"
    );
    fixture.cleanup();
}

/// D-19 regression for WP-01 O2: from repository A, `brief --write` into
/// repository B must resolve B from the target and deliver B's knowledge, not
/// A's. This is intentionally stricter than the earlier characterization,
/// which allowed either a refusal or a write; ratified behavior is delivery.
/// The handwritten prefix outside the owned block must also survive.
#[test]
fn a_file_in_another_repository_never_gets_this_repositorys_knowledge() {
    // A safety invariant must not pass vacuously: without Git this test
    // fails loudly instead of skipping.
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-cross-repo");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    fixture.repo_node(&repo_b, "b-only", "decision", "REPOSITORY-B-ONLY-KNOWLEDGE");

    // Control: from A, a write into A's own file carries A's knowledge, so
    // the fixture delivers knowledge at all.
    let own = repo_a.join("AGENTS.md");
    let (_, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--write"])
            .arg(&own)
            .current_dir(&repo_a),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let written = fs::read_to_string(&own).unwrap();
    assert!(
        written.contains("REPOSITORY-A-ONLY-KNOWLEDGE"),
        "the control write delivers A's knowledge into A's own file: {written}"
    );

    // A→B: the target file is B's own.
    let target = repo_b.join("AGENTS.md");
    let keep = "# Repo B\n\nKeep this line.\n";
    fs::write(&target, keep).unwrap();
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );
    assert_eq!(
        code,
        Some(0),
        "D-19 delivers the target repository's knowledge: {stdout}{stderr}"
    );
    let written = fs::read_to_string(&target).unwrap();
    assert!(
        written.starts_with(keep),
        "every handwritten byte before the owned block is preserved: {written}"
    );
    assert!(
        written.contains("REPOSITORY-B-ONLY-KNOWLEDGE"),
        "a write into B's file carries B's knowledge: {written}"
    );
    assert!(
        !written.contains("REPOSITORY-A-ONLY-KNOWLEDGE"),
        "A's knowledge never lands in B's file: {stdout}{stderr}{written}"
    );
    fixture.cleanup();
}

/// D-19 does not fall back to the launch repository (or to personal knowledge)
/// when the target is outside every repository. Refusal happens before even
/// reading the target, so arbitrary existing bytes remain byte-identical.
#[test]
fn brief_write_outside_a_repository_is_refused_and_left_unchanged() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-outside");
    let repo_a = fixture.make_git_repo("repo-a");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let target = fixture.dir.join("outside.md");
    let original = b"# Outside\r\nKeep these bytes:\x00\xff";
    fs::write(&target, original).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("repository") && stderr.contains("left unchanged"),
        "the outside-target refusal is visible: {stderr}"
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    assert!(!stdout.contains("wrote"), "{stdout}");
    fixture.cleanup();
}

/// A target repository whose knowledge is not fully readable is not treated
/// as an empty or partially deliverable repository. In particular, an
/// unreviewed edit must not be replaced by a generated block (exit 4).
#[test]
fn brief_write_with_incomplete_target_coverage_is_refused_and_left_unchanged() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-coverage");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    fixture.repo_node(&repo_b, "b-only", "decision", "REPOSITORY-B-ONLY-KNOWLEDGE");
    let accepted = fixture.lessons_of(&repo_b).join("b-only.md");
    let edited = fs::read_to_string(&accepted)
        .unwrap()
        .replace("REPOSITORY-B-ONLY-KNOWLEDGE", "UNREVIEWED-TARGET-EDIT");
    fs::write(&accepted, edited).unwrap();
    let target = repo_b.join("AGENTS.md");
    let original = b"# Repo B\r\nKeep every handwritten byte.\r\n";
    fs::write(&target, original).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("coverage is incomplete") && stderr.contains("left unchanged"),
        "the incomplete target coverage is visible: {stderr}"
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    assert!(!stdout.contains("wrote"), "{stdout}");
    fixture.cleanup();
}

/// The brief writer has the same temporary-link guard as proposal publication;
/// its unique temporary name must never turn into a follow of an old fixed name.
#[test]
fn brief_write_refuses_a_temporary_file_link() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-tmp-link");
    let repo = fixture.make_git_repo("work");
    fixture.repo_node(&repo, "repo-rule", "decision", "REPOSITORY-ONLY-KNOWLEDGE");
    let outside = fixture.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.md");
    let original = b"VICTIM-ORIGINAL-BYTES\n";
    fs::write(&victim, original).unwrap();
    let target = repo.join("AGENTS.md");
    let target_original = b"# Handwritten target\n";
    fs::write(&target, target_original).unwrap();
    let temporary = repo.join("AGENTS.md.tmp");
    std::os::unix::fs::symlink(&victim, &temporary).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("is a link") && stderr.contains("AGENTS.md.tmp"),
        "the temporary link is named: {stderr}"
    );
    assert_eq!(fs::read(&victim).unwrap(), original);
    assert_eq!(fs::read(&target).unwrap(), target_original);
    assert_eq!(fs::read_link(&temporary).unwrap(), victim);
    fixture.cleanup();
}

/// D-16/D-19 destination-link variant: the owned-block publisher must not
/// follow a target link. It refuses with exit 4 and names the link, while the
/// outside victim and the link itself remain byte-for-byte and path-for-path
/// unchanged.
#[test]
fn brief_write_never_follows_a_link_at_its_destination() {
    // A safety invariant must not pass vacuously: without Git this test
    // fails loudly instead of skipping.
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-link");
    let repo = fixture.make_git_repo("work");
    fixture.repo_node(&repo, "repo-rule", "decision", "REPOSITORY-ONLY-KNOWLEDGE");
    let outside = fixture.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.md");
    let original = "VICTIM-ORIGINAL-BYTES\n";
    fs::write(&victim, original).unwrap();
    let target = repo.join("AGENTS.md");
    std::os::unix::fs::symlink(&victim, &target).unwrap();

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo),
    );

    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        original,
        "nothing is written where the target link points: {stdout}{stderr}"
    );
    assert_eq!(
        code,
        Some(4),
        "a write whose target is a link is refused under D-16: {stdout}{stderr}"
    );
    assert!(
        stderr.contains("is a link") && stderr.contains("AGENTS.md"),
        "the refusal names the link: {stderr}"
    );
    assert!(
        fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink()),
        "the target link is left as it was"
    );
    assert_eq!(fs::read_link(&target).unwrap(), victim);
    assert!(
        fs::read_dir(&repo).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".AGENTS.md.ohjaa-")),
        "no temporary publication file is left behind"
    );
    fixture.cleanup();
}

/// Review round 1 (blocking): a `..` in the target passed the lexical
/// containment check while the system resolved the escape once missing
/// directories were created, overwriting another repository's handwritten
/// file. The `..` refusal removed, this test goes red by writing into
/// repo B.
#[test]
fn brief_write_refuses_a_dotdot_target_and_leaves_the_other_repository_unchanged() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-dotdot");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let victim = repo_b.join("AGENTS.md");
    let original = b"# Repo B\r\nKeep every handwritten byte.\r\n";
    fs::write(&victim, original).unwrap();
    // Lexically inside A; the system resolves it into B once `missing`
    // is created on the way.
    let target = repo_a.join("missing/../../repo-b/AGENTS.md");

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("..") && stderr.contains("left unchanged"),
        "the refusal names the '..': {stderr}"
    );
    assert_eq!(
        fs::read(&victim).unwrap(),
        original,
        "repo B's handwritten file is untouched: {stdout}{stderr}"
    );
    fixture.cleanup();
}

/// Review round 1 (blocking): only the nearest existing ancestor was
/// checked for links, so a planted intermediate link published through it
/// into another repository without any pathname race. The every-component
/// check removed, this test goes red by writing into repo B through A's
/// planted link.
#[cfg(unix)]
#[test]
fn brief_write_refuses_a_planted_intermediate_link() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-intermediate-link");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let existing = repo_b.join("existing");
    fs::create_dir_all(&existing).unwrap();
    let victim = existing.join("AGENTS.md");
    let original = b"# Repo B existing\r\nKeep every handwritten byte.\r\n";
    fs::write(&victim, original).unwrap();
    let link = repo_a.join("link");
    std::os::unix::fs::symlink(&repo_b, &link).unwrap();
    let target = link.join("existing").join("AGENTS.md");

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("is a link") && stderr.contains("left unchanged"),
        "the refusal names the link on the way: {stderr}"
    );
    assert_eq!(
        fs::read(&victim).unwrap(),
        original,
        "repo B is untouched through A's planted link: {stdout}{stderr}"
    );
    fixture.cleanup();
}

/// Review round 2 (blocking): a link pointing at the other repository's
/// PARENT let the target discover that repository's .git through the link
/// and classify the link as above the root, passing git's agreement check.
/// The reached-through-a-planted-link candidate refusal removed, this test
/// goes red by writing into repo B through A's link.
#[cfg(unix)]
#[test]
fn brief_write_refuses_a_link_pointing_at_the_other_repositorys_parent() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-link-parent");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let victim = repo_b.join("AGENTS.md");
    let original = b"# Repo B\r\nKeep every handwritten byte.\r\n";
    fs::write(&victim, original).unwrap();
    // A/link points at the folder repo B lives in, so the target reaches
    // repo B's .git through the link.
    let link = repo_a.join("link");
    std::os::unix::fs::symlink(&fixture.dir, &link).unwrap();
    let target = link.join("repo-b").join("AGENTS.md");

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("left unchanged"),
        "the refusal is visible: {stderr}"
    );
    assert_eq!(
        fs::read(&victim).unwrap(),
        original,
        "repo B is untouched through A's link to its parent: {stdout}{stderr}"
    );
    fixture.cleanup();
}

/// Review round 3 (look): an external link into a repository subdirectory
/// hid the repository from the lexical ancestor walk, so a planted link
/// inside that subdirectory was classified as system zone and redirected
/// publication into another repository. The real-location classification
/// removed, this test goes red by writing into repo B.
#[cfg(unix)]
#[test]
fn brief_write_refuses_a_planted_link_reached_through_an_external_link() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-external-link");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let sub = repo_a.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let victim = repo_b.join("AGENTS.md");
    let original = b"# Repo B\r\nKeep every handwritten byte.\r\n";
    fs::write(&victim, original).unwrap();
    // An external link into A's subdirectory, and a planted link inside
    // that subdirectory pointing at the folder repo B lives in.
    let external = fixture.dir.join("external");
    std::os::unix::fs::symlink(&sub, &external).unwrap();
    let planted = sub.join("planted");
    std::os::unix::fs::symlink(&fixture.dir, &planted).unwrap();
    let target = external.join("planted").join("repo-b").join("AGENTS.md");

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("left unchanged"),
        "the refusal is visible: {stderr}"
    );
    assert_eq!(
        fs::read(&victim).unwrap(),
        original,
        "repo B is untouched through the planted link inside A: {stdout}{stderr}"
    );
    fixture.cleanup();
}

/// Review round 4 (look): an external link whose own target chain contained
/// a planted link inside repository A hid it from the single-level
/// classification, because canonicalization resolves the hidden link without
/// inspecting it. The chain inspection removed, this test goes red by
/// writing into repo B.
#[cfg(unix)]
#[test]
fn brief_write_refuses_a_link_whose_target_chain_hides_a_planted_link() {
    assert!(
        git_available(),
        "Git is required; this safety test must not pass vacuously"
    );
    let fixture = Fixture::new("brief-write-hidden-chain");
    let repo_a = fixture.make_git_repo("repo-a");
    let repo_b = fixture.make_git_repo("repo-b");
    fixture.repo_node(&repo_a, "a-only", "decision", "REPOSITORY-A-ONLY-KNOWLEDGE");
    let sub = repo_a.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let victim = repo_b.join("AGENTS.md");
    let original = b"# Repo B\r\nKeep every handwritten byte.\r\n";
    fs::write(&victim, original).unwrap();
    // A planted link inside A's subdirectory pointing at the folder repo B
    // lives in, and an external link whose target IS that planted link.
    let planted = sub.join("planted");
    std::os::unix::fs::symlink(&fixture.dir, &planted).unwrap();
    let external = fixture.dir.join("external");
    std::os::unix::fs::symlink(&planted, &external).unwrap();
    let target = external.join("repo-b").join("AGENTS.md");

    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&repo_a)
            .args(["brief", "--write"])
            .arg(&target)
            .current_dir(&repo_a),
    );

    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("left unchanged"),
        "the refusal is visible: {stderr}"
    );
    assert_eq!(
        fs::read(&victim).unwrap(),
        original,
        "repo B is untouched through the hidden chain: {stdout}{stderr}"
    );
    fixture.cleanup();
}

#[test]
fn check_counts_an_unreadable_proposal_as_an_error() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("badproposal");
    let repo = fixture.make_git_repo("work");
    let waiting = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&waiting).unwrap();
    fs::write(waiting.join("half.md"), "+++\nid = \"half\"\n").unwrap();
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(1), "{stdout}");
    assert!(
        stdout.contains("proposal") && stdout.contains("half.md"),
        "{stdout}"
    );
    fixture.cleanup();
}

/// A rule that tells an agent to use an `ohjaa` command this ohjaa does not
/// have asks for what no agent can do: check flags it.
#[test]
fn check_flags_a_current_node_that_names_an_ohjaa_command_this_ohjaa_lacks() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("check-own-commands");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.dir.join("config/ohjaa/mine");
    fixture.node(
        &mine,
        "launch",
        "decision",
        "Start through `ohjaa no-such-command --scope x`. Propose with `ohjaa propose`.",
    );
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "a flag is not an error: {stdout}");
    assert!(
        stdout.contains(
            "flag     launch: names `ohjaa no-such-command`, which this ohjaa does not have"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("`ohjaa propose`"), "{stdout}");
    let (_, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["check", "--strict"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(1));
    fixture.cleanup();
}

/// toimija lists the sessions of every worktree of the clone it runs in, so
/// `brief` asks it once per clone: from a linked worktree, with the main
/// checkout of the same clone in scope too, one `toimija sessions`, and the
/// sessions it lists elsewhere (the main checkout's, and one outside any
/// repository whose scope names the clone) are in the briefing.
#[test]
fn brief_asks_toimija_once_per_clone_and_names_the_sessions_it_lists_elsewhere() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("one-call-per-clone");
    let main = fixture.make_git_repo("widget");
    for name in ["widget-a", "widget-b", "widget-c"] {
        let linked = fixture.dir.join(name);
        run_git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                linked.to_str().unwrap(),
            ],
        );
    }
    let linked = fs::canonicalize(fixture.dir.join("widget-a")).unwrap();
    let main = fs::canonicalize(&main).unwrap();
    fixture.set_identity(r#"{"repo":{"name":"widget","role":"a widget"}}"#);
    fixture.set_sessions(&format!(
        r#"{{"sessions":[],"elsewhere":[
            {{"id":"9-1","agent":["codex"],"worktree":"{main}","work":"main",
              "intent":"fix the main copy","liveness":"active","found":"worktree"}},
            {{"id":"9-2","agent":["claude"],"worktree":"/somewhere/else",
              "scope":["{main}"],"intent":"look across","liveness":"active","found":"scope"}}
           ],"warnings":[],"coverage":{{"status":"available"}}}}"#,
        main = main.display()
    ));
    // The session outside any repository is listed by both: said once.
    fixture.set_outside_sessions(&format!(
        r#"{{"sessions":[{{"id":"9-2","agent":["claude"],"worktree":"/somewhere/else",
            "scope":["{main}"],"intent":"look across","liveness":"active"}}],
            "warnings":[],"coverage":{{"status":"available"}}}}"#,
        main = main.display()
    ));
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--scope"])
            .arg(&main)
            .current_dir(&linked),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let calls = fs::read_to_string(fixture.dir.join("calls.txt")).unwrap();
    let clone_calls: Vec<&str> = calls
        .lines()
        .filter(|call| call.ends_with("|sessions --json"))
        .collect();
    assert_eq!(clone_calls.len(), 1, "one call for the clone: {calls}");
    assert!(
        stdout.contains(&format!(
            "- codex in widget-a, worktree {} on main: \"fix the main copy\"",
            main.display()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains("- claude outside any repository (in /somewhere/else): \"look across\""),
        "{stdout}"
    );
    assert!(
        stdout.contains("2 possibly running session(s):"),
        "{stdout}"
    );
    fixture.cleanup();
}

/// Wrong usage is exit 2, as the reference says, whatever the wrong part
/// is, and nothing is proposed.
#[test]
fn wrong_usage_exits_2_and_proposes_nothing() {
    let fixture = Fixture::new("usage");
    let folder = fixture.dir.join("home");
    for (args, said) in [
        (
            &["--scope", "ours", "--id", "a-rule", "--kind", "lesson"][..],
            "`ours` is not a scope",
        ),
        (
            &["--scope", "mine", "--id", "a-rule", "--kind", "rule"][..],
            "`rule` is not a kind",
        ),
        (
            &["--scope", "mine", "--id", "Bad_Id", "--kind", "lesson"][..],
            "`Bad_Id` is not an id",
        ),
        (
            &[
                "--scope",
                "mine",
                "--id",
                "a-rule",
                "--kind",
                "lesson",
                "--holds-while",
                "podman",
            ][..],
            "`podman` is not a predicate",
        ),
    ] {
        let (stdout, stderr, code) = output_of(
            fixture
                .ohjaa_in(&folder)
                .arg("propose")
                .args(args)
                .args(["--origin", "a test", "A rule."]),
        );
        assert_eq!(code, Some(2), "{args:?}: {stdout}{stderr}");
        assert!(stderr.contains(said), "{args:?}: {stderr}");
    }
    let (stdout, stderr, code) = output_of(fixture.ohjaa_in(&folder).args(["accept", "Bad_Id"]));
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(!fixture.dir.join("state/ohjaa/proposals").exists());
    fixture.cleanup();
}

/// `ohjaa <command> --help` lists the command's exit codes, for every
/// command, as the README and the reference say.
#[test]
fn every_commands_help_lists_its_exit_codes() {
    let fixture = Fixture::new("help");
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("--help"));
    assert_eq!(code, Some(0));
    let commands: Vec<String> = stdout
        .split("Commands:")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_owned)
        .collect();
    assert!(commands.len() >= 12, "{commands:?}");
    for command in commands {
        let (help, _, code) = output_of(fixture.ohjaa().args([&command, "--help"]));
        assert_eq!(code, Some(0), "{command}");
        assert!(help.contains("Exit codes:\n  0  "), "{command}: {help}");
        assert!(help.contains("\n  2  wrong usage"), "{command}: {help}");
        if matches!(
            command.as_str(),
            "review" | "apply" | "accept" | "reject" | "retire" | "confirm"
        ) {
            assert!(help.contains("75  busy"), "{command}: {help}");
        }
    }
    fixture.cleanup();
}

/// `--repo` names the repository of a repo proposal: one that is no
/// repository is refused, and so is `--repo` beside a scope that belongs
/// to none. Both are wrong usage, and nothing waits.
#[test]
fn propose_refuses_a_repo_that_is_not_one_and_a_repo_for_mine_or_machine() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("propose-repo");
    let repo = fixture.make_git_repo("widget");
    let missing = fixture.dir.join("no/such/repo");
    let plain = fixture.dir.join("plain");
    fs::create_dir_all(&plain).unwrap();
    // A folder that only has a `.git` folder in it is no repository either.
    let hollow = fixture.dir.join("hollow");
    fs::create_dir_all(hollow.join(".git")).unwrap();
    // Nor one whose `.git` holds only a HEAD: git says what a repository is.
    let headed = fixture.dir.join("headed");
    fs::create_dir_all(headed.join(".git")).unwrap();
    fs::write(headed.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    for (scope, at, said) in [
        ("repo", missing.clone(), "is not a folder"),
        ("repo", repo.join("not-there"), "is not a folder"),
        ("repo", plain.clone(), "is not inside a git repository"),
        ("repo", hollow.clone(), "is not inside a git repository"),
        ("repo", headed.clone(), "is not inside a git repository"),
        (
            "mine",
            repo.clone(),
            "a mine proposal belongs to no repository",
        ),
        (
            "machine",
            repo.clone(),
            "a machine proposal belongs to no repository",
        ),
    ] {
        let (stdout, stderr, code) = output_of(
            fixture
                .ohjaa_in(&plain)
                .args(["propose", "--scope", scope, "--id", "a-rule"])
                .args(["--kind", "lesson", "--origin", "a test", "--repo"])
                .arg(&at)
                .arg("A rule."),
        );
        assert_eq!(code, Some(2), "{scope} {}: {stdout}{stderr}", at.display());
        assert!(stderr.contains(said), "{stderr}");
    }
    assert!(!fixture.dir.join("state/ohjaa/proposals").exists());
    // A folder inside the repository names it.
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&plain)
            .args(["propose", "--scope", "repo", "--id", "a-rule"])
            .args(["--kind", "lesson", "--origin", "a test", "--repo"])
            .arg(repo.join(".toimija"))
            .arg("A rule."),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    fixture.cleanup();
}

/// What reaches an agent is what the home's history holds. A node written
/// into `mine/` by hand, a committed one edited, and a committed one
/// deleted, none by a decision: list, check, brief and apply give each as
/// the history holds it (the new one not at all), name each with how to
/// resolve it, and exit 4; apply commits none of them.
#[test]
fn only_what_the_homes_history_holds_reaches_an_agent() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("history");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.home_dir().join("mine");
    fixture.node(&mine, "kept", "decision", "Kept as decided.");
    fixture.node(&mine, "edited", "decision", "Edited: the decided words.");
    fixture.node(&mine, "deleted", "decision", "Deleted: still decided.");
    let node = |id: &str, body: &str| {
        format!(
            "+++\nid = \"{id}\"\nkind = \"decision\"\nstatus = \"current\"\nas_of = 2026-12-01\n\
             origin = [\"nobody decided this\"]\n+++\n{body}\n"
        )
    };
    fs::write(mine.join("sneaky.md"), node("sneaky", "Sneaky rule.")).unwrap();
    fs::write(
        mine.join("edited.md"),
        node("edited", "Edited: other words."),
    )
    .unwrap();
    fs::remove_file(mine.join("deleted.md")).unwrap();
    let claude = fixture.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, "# Mine\n").unwrap();
    let named = |text: &str| {
        text.contains(&format!(
            "{}: not in the home's history, so no agent gets it: decide it with `ohjaa \
             review`, or remove the file",
            mine.join("sneaky.md").display()
        )) && text.contains(&format!(
            "{}: differs from what the home's history holds, which is what agents get",
            mine.join("edited.md").display()
        )) && text.contains(&format!(
            "{}: deleted, but not by a decision, so agents still get it as the home's history \
             holds it",
            mine.join("deleted.md").display()
        ))
    };
    let delivered = |text: &str| {
        text.contains("Kept as decided.")
            && text.contains("Edited: the decided words.")
            && text.contains("Deleted: still decided.")
            && !text.contains("Sneaky rule.")
            && !text.contains("Edited: other words.")
    };
    for args in [
        &["list"][..],
        &["brief", "--knowledge-only"][..],
        &["brief"][..],
    ] {
        let (stdout, stderr, code) = output_of(fixture.ohjaa().args(args).current_dir(&repo));
        assert_eq!(code, Some(4), "{args:?}: {stdout}{stderr}");
        assert!(delivered(&stdout), "{args:?}: {stdout}");
        assert!(named(&stderr), "{args:?}: {stderr}");
    }
    let (stdout, stderr, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(named(&stdout), "{stdout}");
    assert!(
        stdout.contains("summary  3 current, 2 waiting for a decision,"),
        "{stdout}"
    );
    // Each waits for a person, said as what it is.
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["review", "--list"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    for (id, said) in [
        (
            "sneaky",
            "written, but not by a decision: not in its history",
        ),
        (
            "edited",
            "changed, but not by a decision: its history holds another version",
        ),
    ] {
        assert!(
            stdout.contains(&format!(
                "    {said}: {}",
                mine.join(format!("{id}.md")).display()
            )),
            "{id}: {stdout}"
        );
    }

    let commits = || {
        let output = fixture
            .home_git()
            .args(["log", "--format=%s", "--name-only"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let before = commits();
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("apply")
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(named(&stdout), "{stdout}");
    assert!(delivered(&fs::read_to_string(&claude).unwrap()));
    let after = commits();
    assert!(after.starts_with("apply: "), "{after}");
    let applied = after.strip_suffix(&before).unwrap();
    assert!(
        applied.contains("applied.toml")
            && !applied.contains("sneaky")
            && !applied.contains("edited")
            && !applied.contains("deleted"),
        "apply commits its record alone: {applied}"
    );
    fixture.cleanup();
}

/// A path as the home and the state folder name a clone's folder.
fn encoded(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches('/')
        .replace('%', "%25")
        .replace('/', "%2F")
}

/// A current lesson as a hand writes one, outside any decision.
fn hand_written(id: &str, body: &str) -> String {
    format!(
        "+++\nid = \"{id}\"\nkind = \"lesson\"\nstatus = \"current\"\nas_of = 2026-09-20\n\
         origin = [\"a test\"]\n+++\n{body}\n"
    )
}

/// What waits for a decision is seen from any folder: the proposals of
/// every scope, and every repository's lessons a hand changed or wrote,
/// each labelled with its repository, and one of a clone that is gone
/// still listed, saying so. Inside a repository its own come first. `check`
/// counts and names the same items, from any folder.
#[test]
fn review_and_check_show_what_waits_in_every_repository_from_any_folder() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("everywhere");
    let alpha = fixture.make_git_repo("alpha");
    let beta = fixture.make_git_repo("beta");
    fixture.repo_node(&alpha, "alpha-builds", "lesson", "Alpha builds in the VM.");
    fixture.repo_node(&beta, "beta-docs", "lesson", "Beta docs live in docs.");
    // Changed and written by hand, none by a decision.
    for (repo, id, body) in [
        (&alpha, "alpha-builds", "Alpha builds in the guest."),
        (&alpha, "alpha-new", "Alpha has a new rule."),
        (&beta, "beta-docs", "Beta docs live in the wiki."),
    ] {
        fs::write(
            fixture.lessons_of(repo).join(format!("{id}.md")),
            hand_written(id, body),
        )
        .unwrap();
    }
    // A clone gone since, once inside alpha's folder: its folder of lessons
    // and a proposal name it, never alpha.
    let root = fs::canonicalize(&fixture.dir).unwrap();
    let gone = root.join("alpha/gone/.git");
    let gone_lessons = fixture.home_dir().join("lessons").join(encoded(&gone));
    fs::create_dir_all(&gone_lessons).unwrap();
    fs::write(
        gone_lessons.join("gone-rule.md"),
        hand_written("gone-rule", "A rule of a gone clone."),
    )
    .unwrap();
    waiting_proposal(
        &fixture
            .dir
            .join("state/ohjaa/proposals/repo")
            .join(encoded(&gone)),
        "gone-proposal",
        "A lesson for a gone clone.",
    );
    // Filed by a worktree whose path is a plain folder in alpha now, and by
    // a clone of which only an empty `.git` is left: neither is alpha's.
    let plain = root.join("alpha/plain");
    let husk = root.join("alpha/husk/.git");
    for (filed, id) in [(&plain, "plain-proposal"), (&husk, "husk-proposal")] {
        fs::create_dir_all(filed).unwrap();
        waiting_proposal(
            &fixture
                .dir
                .join("state/ohjaa/proposals/repo")
                .join(encoded(filed)),
            id,
            "A lesson filed by a folder that is no repository now.",
        );
    }

    // Proposed the usual way, from outside every repository.
    for args in [
        &["--scope", "repo", "--repo", beta.to_str().unwrap()][..],
        &["--scope", "mine"][..],
    ] {
        let id = if args[1] == "repo" {
            "beta-proposal"
        } else {
            "mine-proposal"
        };
        let (stdout, stderr, code) = output_of(
            fixture
                .ohjaa_in(&fixture.dir)
                .arg("propose")
                .args(args)
                .args(["--id", id, "--kind", "lesson", "--origin", "a test"])
                .arg("A proposal."),
        );
        assert_eq!(code, Some(0), "{id}: {stdout}{stderr}");
    }
    let of = |repo: &Path| {
        format!(
            "[lesson · repo · {}]",
            fs::canonicalize(repo).unwrap().display()
        )
    };
    let gone_label = format!(
        "[lesson · repo · {} (no repository here now)]",
        root.join("alpha/gone").display()
    );
    let items = [
        ("alpha-builds", of(&alpha)),
        ("alpha-new", of(&alpha)),
        ("beta-docs", of(&beta)),
        ("beta-proposal", of(&beta)),
        ("mine-proposal", "[lesson · mine]".to_owned()),
        ("gone-rule", gone_label.clone()),
        ("gone-proposal", gone_label),
        (
            "plain-proposal",
            format!(
                "[lesson · repo · {} (no repository here now)]",
                plain.display()
            ),
        ),
        (
            "husk-proposal",
            format!(
                "[lesson · repo · {} (no repository here now)]",
                root.join("alpha/husk").display()
            ),
        ),
    ];

    let (outside, stderr, code) =
        output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"]));
    assert_eq!(code, Some(0), "{outside}{stderr}");
    for (id, label) in &items {
        assert!(
            outside.contains(&format!("\n{id}  {label}\n")),
            "{id} {label}: {outside}"
        );
    }
    assert!(outside.contains("\n9 waiting;"), "{outside}");

    // Inside a repository, its own first, then the rest.
    let (inside, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["review", "--list"])
            .current_dir(&beta),
    );
    assert_eq!(code, Some(0), "{inside}{stderr}");
    let at = |id: &str| {
        inside
            .find(&format!("\n{id}  ["))
            .unwrap_or_else(|| panic!("{id}: {inside}"))
    };
    let first_other = ["alpha-builds", "alpha-new", "mine-proposal", "gone-rule"]
        .map(at)
        .into_iter()
        .chain([at("gone-proposal")])
        .min()
        .unwrap();
    assert!(
        at("beta-docs") < first_other && at("beta-proposal") < first_other,
        "{inside}"
    );
    assert!(inside.contains("\n9 waiting;"), "{inside}");

    // check counts and names the same, wherever it runs.
    for cwd in [&fixture.dir, &beta] {
        let (stdout, stderr, code) = output_of(fixture.ohjaa_in(cwd).arg("check"));
        // A file no decision made, in any repository's lessons: not
        // delivered as it is.
        assert_eq!(code, Some(4), "{}: {stdout}{stderr}", cwd.display());
        assert!(
            stdout.contains(", 9 waiting for a decision,"),
            "{}: {stdout}{stderr}",
            cwd.display()
        );
        for (id, label) in &items {
            assert!(
                stdout.contains(&format!("\nwaiting  {id}  {label}\n")),
                "{} {id}: {stdout}",
                cwd.display()
            );
        }
        // Each hand edit is named for what it is, with its repository.
        let alpha_new = fixture.lessons_of(&alpha).join("alpha-new.md");
        assert!(
            stdout.contains(&format!(
                "edit     {} (lesson of {}): not in the home's history",
                alpha_new.display(),
                fs::canonicalize(&alpha).unwrap().display()
            )),
            "{}: {stdout}",
            cwd.display()
        );
    }
    fixture.cleanup();
}

/// No link in the home is followed: `mine/`, `lessons/`, a clone's folder
/// of lessons, a node file. Each is named as a link (exit 4: check too),
/// nothing it leads to is read, delivered or offered for a decision.
#[test]
fn no_link_in_the_home_is_followed() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("links");
    let repo = fixture.make_git_repo("work");
    let root = fs::canonicalize(&fixture.dir).unwrap();
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("outside-rule.md"),
        hand_written("outside-rule", "Outside the home."),
    )
    .unwrap();
    fs::write(
        outside.join("outside-file.md"),
        hand_written("outside-file", "Outside the home too."),
    )
    .unwrap();
    let home = fixture.home_dir();
    let machine = home.join("machine");
    fixture.node(&machine, "kept", "decision", "Kept as decided.");
    // A node file that is a link, and a whole scope's folder that is one.
    std::os::unix::fs::symlink(
        outside.join("outside-file.md"),
        machine.join("outside-file.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, home.join("mine")).unwrap();
    let said = |text: &str, link: &Path| text.contains(&format!("{}: is a link", link.display()));
    let links = [home.join("mine"), machine.join("outside-file.md")];
    for (args, code) in [
        (&["list"][..], 4),
        (&["brief", "--knowledge-only"][..], 4),
        (&["check"][..], 4),
        (&["review", "--list"][..], 4),
    ] {
        let (stdout, stderr, got) = output_of(fixture.ohjaa().args(args).current_dir(&repo));
        assert_eq!(got, Some(code), "{args:?}: {stdout}{stderr}");
        for link in &links {
            assert!(
                said(&format!("{stdout}{stderr}"), link),
                "{args:?} {link:?}: {stdout}{stderr}"
            );
        }
        // Named, never read: neither what the folder link leads to nor the
        // file link's text.
        assert!(
            !stdout.contains("Outside the home") && !stdout.contains("outside-rule"),
            "{args:?}: {stdout}"
        );
    }
    // `lessons/` itself, and this repository's folder in it, from outside
    // and inside.
    fs::remove_file(home.join("mine")).unwrap();
    fs::remove_file(machine.join("outside-file.md")).unwrap();
    let lessons = home.join("lessons");
    std::os::unix::fs::symlink(&outside, &lessons).unwrap();
    for cwd in [&fixture.dir, &repo] {
        for (args, code) in [(&["review", "--list"][..], 4), (&["check"][..], 4)] {
            let (stdout, stderr, got) = output_of(fixture.ohjaa_in(cwd).args(args));
            assert_eq!(got, Some(code), "{args:?}: {stdout}{stderr}");
            assert!(
                said(&format!("{stdout}{stderr}"), &lessons),
                "{args:?}: {stdout}{stderr}"
            );
            assert!(!stdout.contains("outside-"), "{args:?}: {stdout}");
        }
    }
    fs::remove_file(&lessons).unwrap();
    fs::create_dir_all(&lessons).unwrap();
    let own = fixture.lessons_of(&repo);
    std::os::unix::fs::symlink(&outside, &own).unwrap();
    for args in [&["review", "--list"][..], &["check"][..], &["list"][..]] {
        let (stdout, stderr, got) = output_of(fixture.ohjaa().args(args).current_dir(&repo));
        assert_eq!(got, Some(4), "{args:?}: {stdout}{stderr}");
        assert!(
            said(&format!("{stdout}{stderr}"), &own),
            "{args:?}: {stdout}{stderr}"
        );
        assert!(!stdout.contains("outside-"), "{args:?}: {stdout}");
    }
    fixture.cleanup();
}

/// A folder of proposals that cannot be listed is a gap: review and check
/// name it and say the queue is partial (4), never empty.
#[test]
fn a_folder_of_proposals_that_cannot_be_listed_is_a_gap() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("proposals-gap");
    let beta = fixture.make_git_repo("beta");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&fixture.dir)
            .args([
                "propose",
                "--scope",
                "repo",
                "--repo",
                beta.to_str().unwrap(),
            ])
            .args([
                "--id",
                "beta-proposal",
                "--kind",
                "lesson",
                "--origin",
                "a test",
            ])
            .arg("A proposal."),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let repos = fixture.dir.join("state/ohjaa/proposals/repo");
    let clone = fs::read_dir(&repos)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for folder in [&clone, &repos] {
        make_mode(folder, 0o000);
        let runs = [
            output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"])),
            output_of(fixture.ohjaa_in(&fixture.dir).arg("check")),
        ];
        make_mode(folder, 0o755);
        for (stdout, stderr, code) in runs {
            assert_eq!(code, Some(4), "{}: {stdout}{stderr}", folder.display());
            assert!(
                format!("{stdout}{stderr}")
                    .contains(&format!("{}: cannot be listed", folder.display())),
                "{}: {stdout}{stderr}",
                folder.display()
            );
            assert!(!stdout.contains("nothing is waiting"), "{stdout}");
        }
    }
    fixture.cleanup();
}

/// check keeps exit 1 for a file it cannot read, and says its waiting
/// count is partial, naming what it did not read.
#[test]
fn checks_waiting_count_says_it_is_partial_and_what_was_not_read() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("partial-count");
    let repo = fixture.make_git_repo("work");
    let waiting = fixture.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&waiting).unwrap();
    fs::write(waiting.join("half.md"), "+++\nid = \"half\"\n").unwrap();
    waiting_proposal(&waiting, "whole", "A whole proposal.");
    let (stdout, _, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(1), "{stdout}");
    assert!(
        stdout.contains(&format!(
            ", 1 waiting for a decision (partial: not read: {}),",
            waiting.join("half.md").display()
        )),
        "{stdout}"
    );
    fixture.cleanup();
}

/// A lesson of another repository whose committed text cannot be read is
/// said from any folder: review and check never list what waits as if it
/// were all.
#[test]
fn a_lesson_that_cannot_be_read_in_any_repository_is_said_from_any_folder() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("everywhere-unreadable");
    let alpha = fixture.make_git_repo("alpha");
    let bad = fixture.lessons_of(&alpha).join("bad.md");
    fs::create_dir_all(bad.parent().unwrap()).unwrap();
    fs::write(&bad, "+++\nid = \"bad\"\nkind = \"lesson\"\n").unwrap();
    fixture.commit_home(&bad);
    // And a folder of lessons that cannot be read at all.
    let root = fs::canonicalize(&fixture.dir).unwrap();
    let dangling = fixture
        .home_dir()
        .join("lessons")
        .join(encoded(&root.join("dangling/.git")));
    std::os::unix::fs::symlink(root.join("nowhere"), &dangling).unwrap();
    // And a link to a folder outside the home: never read, so nothing there
    // can be decided, or removed.
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("outside-rule.md"),
        hand_written("outside-rule", "Not the home's."),
    )
    .unwrap();
    let linked = fixture
        .home_dir()
        .join("lessons")
        .join(encoded(&root.join("linked/.git")));
    std::os::unix::fs::symlink(&outside, &linked).unwrap();
    let (stdout, stderr, code) =
        output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"]));
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(!stdout.contains("outside-rule"), "{stdout}");
    for path in [&bad, &dangling, &linked] {
        assert!(
            stderr.contains(&format!("ohjaa: unreadable {}: ", path.display())),
            "{stderr}"
        );
    }
    assert!(!stdout.contains("nothing is waiting"), "{stdout}");
    let (stdout, stderr, code) = output_of(fixture.ohjaa_in(&fixture.dir).arg("check"));
    // The file it cannot read is an error; each link is named a link.
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains(&format!("error    {}: ", bad.display())),
        "{stdout}"
    );
    for path in [&dangling, &linked] {
        assert!(
            stdout.contains(&format!("link     {}: is a link", path.display())),
            "{stdout}"
        );
    }
    assert!(outside.join("outside-rule.md").is_file());
    fixture.cleanup();
}

/// A repository's folder of lessons removed whole by hand still holds, in
/// the home's history, what waits and what was deleted: said from any
/// folder, never an empty queue.
#[test]
fn a_folder_of_lessons_removed_by_hand_is_still_said_from_any_folder() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("everywhere-removed");
    let gamma = fixture.make_git_repo("gamma");
    let lessons = fixture.lessons_of(&gamma);
    fixture.repo_node(&gamma, "gamma-rule", "lesson", "Gamma's rule.");
    let proposed = lessons.join("gamma-proposed.md");
    fs::write(
        &proposed,
        hand_written("gamma-proposed", "Proposed, and committed so.")
            .replace("status = \"current\"", "status = \"proposed\""),
    )
    .unwrap();
    fixture.commit_home(&proposed);
    fs::remove_dir_all(&lessons).unwrap();
    let (stdout, stderr, code) =
        output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"]));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains(&format!(
            "\ngamma-proposed  [lesson · repo · {}]\n",
            fs::canonicalize(&gamma).unwrap().display()
        )),
        "{stdout}"
    );
    let (stdout, stderr, code) = output_of(fixture.ohjaa_in(&fixture.dir).arg("check"));
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stdout.contains(&format!(
            "edit     {} (lesson of {}): deleted, but not by a decision",
            lessons.join("gamma-rule.md").display(),
            fs::canonicalize(&gamma).unwrap().display()
        )),
        "{stdout}"
    );
    assert!(stdout.contains(", 1 waiting for a decision,"), "{stdout}");
    fixture.cleanup();
}

/// A proposal for another repository is marked a possible duplicate of a
/// lesson that repository holds, wherever review runs.
#[test]
fn a_possible_duplicate_of_another_repositorys_lesson_is_said_from_any_folder() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("everywhere-duplicate");
    let beta = fixture.make_git_repo("beta");
    fixture.repo_node(
        &beta,
        "builds-run-in-the-vm",
        "lesson",
        "Builds run in the VM.",
    );
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa_in(&fixture.dir)
            .args([
                "propose",
                "--scope",
                "repo",
                "--repo",
                beta.to_str().unwrap(),
            ])
            .args([
                "--id",
                "builds-run-in-vm",
                "--kind",
                "lesson",
                "--origin",
                "a test",
            ])
            .arg("Builds run in a VM."),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let (stdout, stderr, code) =
        output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"]));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains(
            "possible duplicate of: builds-run-in-the-vm (current: Builds run in the VM.)"
        ),
        "{stdout}"
    );
    fixture.cleanup();
}

/// What another repository's waiting lesson builds on is looked up in that
/// repository (and mine and machine), never in the one review runs in.
#[test]
fn what_a_waiting_lesson_builds_on_is_found_in_its_own_repository() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("everywhere-refines");
    let alpha = fixture.make_git_repo("alpha");
    let beta = fixture.make_git_repo("beta");
    fixture.repo_node(&alpha, "base-rule", "lesson", "Alpha's base.");
    fixture.repo_node(&beta, "base-rule", "lesson", "Beta's base.");
    fixture.repo_node(&beta, "beta-only", "lesson", "Only in beta.");
    for (id, base) in [("builds-on", "base-rule"), ("builds-on-own", "beta-only")] {
        fs::write(
            fixture.lessons_of(&beta).join(format!("{id}.md")),
            format!(
                "+++\nid = \"{id}\"\nkind = \"lesson\"\nstatus = \"current\"\n\
                 as_of = 2026-09-20\norigin = [\"a test\"]\nrefines = \"{base}\"\n+++\n\
                 It builds on {base}.\n"
            ),
        )
        .unwrap();
    }
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["review", "--list"])
            .current_dir(&alpha),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("refines: base-rule (current: Beta's base.)")
            && stdout.contains("refines: beta-only (current: Only in beta.)"),
        "{stdout}"
    );
    assert!(!stdout.contains("Alpha's base."), "{stdout}");
    fixture.cleanup();
}

/// A hand edit is shown as what it changed against what the home's history
/// holds, word by word, marked plainly (no color off a terminal), with a
/// few words around each change and each front-matter field that changed;
/// a node the history never held, whole.
#[test]
fn a_hand_edit_is_shown_as_what_it_changed() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("edit-diff");
    let mine = fixture.home_dir().join("mine");
    let start = "First come many words of a rule that nobody changed at all today, as a \
                 lesson an agent wrote and a person accepted some weeks ago,";
    let end = "and after it many more words that stay exactly as they were decided, \
               which a person deciding the edit has read before.";
    fixture.node(
        &mine,
        "long-rule",
        "decision",
        &format!("{start} so builds run in the VM {end}"),
    );
    fs::write(
        mine.join("long-rule.md"),
        format!(
            "+++\nid = \"long-rule\"\nkind = \"decision\"\nstatus = \"current\"\n\
             as_of = 2026-09-20\norigin = [\"a test\", \"a hand said so\"]\n+++\n\
             {start} so builds run in the guest {end}\n"
        ),
    )
    .unwrap();
    fs::write(
        mine.join("fresh-rule.md"),
        hand_written("fresh-rule", "A fresh rule, every word of it new."),
    )
    .unwrap();
    let (stdout, stderr, code) =
        output_of(fixture.ohjaa_in(&fixture.dir).args(["review", "--list"]));
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let changed = format!(
        "\nlong-rule  [decision · mine]\n    \
         changed, but not by a decision: its history holds another version: {}\n    \
         what changed ([-removed-], {{+added+}}):\n      \
         … builds run in the [-VM-]{{+guest+}} and after it many …\n      \
         origin: {{+a hand said so+}}\n",
        mine.join("long-rule.md").display()
    );
    assert!(stdout.contains(&changed), "{changed}\n---\n{stdout}");
    assert!(
        !stdout.contains("First come"),
        "only what changed: {stdout}"
    );
    assert!(
        stdout.contains("\nfresh-rule  [lesson · mine]\n    A fresh rule, every word of it new.\n"),
        "{stdout}"
    );
    assert!(
        !stdout.contains('\u{1b}'),
        "no color off a terminal: {stdout:?}"
    );
    fixture.cleanup();
}

/// A node that cannot be read is never shown as fine: every command that
/// reads the knowledge names it, and none says it is done or healthy (exit
/// 4; check, whose job it is, counts it an error, exit 1).
#[test]
fn an_unreadable_node_fails_every_command_that_reads_it() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("unreadable");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.home_dir().join("mine");
    fixture.node(&mine, "fine", "decision", "Fine.");
    let bad = mine.join("bad.md");
    fs::write(&bad, "+++\nid = \"bad\"\nkind = \"decision\"\n").unwrap();
    fixture.commit_home(&bad);
    let claude = fixture.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, "# Mine\n").unwrap();
    let named = |text: &str| text.contains(&bad.display().to_string());
    let identity = |command: &mut Command| {
        command
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid");
    };
    for (args, code_wanted) in [
        (&["list"][..], 4),
        (&["brief", "--knowledge-only"][..], 4),
        (&["brief"][..], 4),
        (&["apply"][..], 4),
        (&["apply"][..], 4),
        (&["doctor"][..], 4),
        (&["check"][..], 1),
        // Whether it waits for a decision cannot be told.
        (&["review", "--list"][..], 4),
    ] {
        let mut command = fixture.ohjaa();
        command.args(args).current_dir(&repo);
        identity(&mut command);
        let (stdout, stderr, code) = output_of(&mut command);
        assert_eq!(code, Some(code_wanted), "{args:?}: {stdout}{stderr}");
        assert!(
            named(&stdout) || named(&stderr),
            "{args:?}: {stdout}{stderr}"
        );
        assert!(
            !stdout.contains("ohjaa doctor: healthy") && !stdout.contains("nothing to change;"),
            "{args:?}: {stdout}"
        );
    }
    assert!(fs::read_to_string(&claude)
        .unwrap()
        .contains("- decision: Fine."));
    fixture.cleanup();
}

/// What `check` flags across nodes, each said plainly: a current node that
/// refines one no longer current; a superseded node whose every successor
/// is retired, so nothing replaces it; and a proposed node kept in `mine/`
/// that supersedes one still current. Flags, never errors: `--strict` fails
/// on them. The second is resolved by retiring it.
#[test]
fn check_flags_what_no_longer_holds_together() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("check-set");
    let repo = fixture.make_git_repo("work");
    let mine = fixture.home_dir().join("mine");
    let write = |id: &str, status: &str, extra: &str| {
        let file = mine.join(format!("{id}.md"));
        fs::create_dir_all(&mine).unwrap();
        fs::write(
            &file,
            format!(
                "+++\nid = \"{id}\"\nkind = \"decision\"\nstatus = \"{status}\"\n\
                 as_of = 2026-09-20\norigin = [\"a test\"]\n{extra}+++\nRule {id}.\n"
            ),
        )
        .unwrap();
        fixture.commit_home(&file);
    };
    write("base", "retired", "");
    write("narrower", "current", "refines = \"base\"\n");
    write("first", "superseded", "");
    write("second", "retired", "supersedes = [\"first\"]\n");
    write("live", "current", "");
    write("waiting", "proposed", "supersedes = [\"live\"]\n");
    let (stdout, stderr, code) = output_of(fixture.ohjaa().arg("check").current_dir(&repo));
    assert_eq!(code, Some(0), "flags are not errors: {stdout}{stderr}");
    for said in [
        "flag     narrower: refines `base`, which is retired: it may no longer hold",
        "flag     first: superseded only by `second`, which is retired: nothing replaces it \
         now; retire it too (`ohjaa retire first --why <why>`), or propose it again if it holds",
        "flag     waiting: proposed, and kept in mine/ instead of among the proposals; it \
         supersedes `live`, still current: decide it with `ohjaa review`",
    ] {
        assert!(stdout.contains(said), "{said}\n{stdout}");
    }
    assert!(stdout.contains(", 3 flag(s),"), "{stdout}");
    let (_, _, code) = output_of(
        fixture
            .ohjaa()
            .args(["check", "--strict"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(1));
    // The briefing shows the flag beside the node it is of.
    let (brief, _, _) = output_of(
        fixture
            .ohjaa()
            .args(["brief", "--knowledge-only"])
            .current_dir(&repo),
    );
    assert!(
        brief.contains("  ! refines `base`, which is retired: it may no longer hold"),
        "{brief}"
    );
    fixture.cleanup();
}

/// Repo knowledge is what the home's history holds: a node file in a
/// checkout's `.ohjaa/knowledge/`, where ohjaa once kept accepted lessons,
/// is not read, whether the checkout tracks it or not.
#[test]
fn a_node_file_in_a_checkout_is_not_knowledge() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("checkout-file");
    let repo = fixture.make_git_repo("work");
    let dir = repo.join(".ohjaa/knowledge");
    fs::create_dir_all(&dir).unwrap();
    for id in ["tracked", "untracked"] {
        fs::write(
            dir.join(format!("{id}.md")),
            format!(
                "+++\nid = \"{id}\"\nkind = \"decision\"\nstatus = \"current\"\n\
                 as_of = 2026-09-20\norigin = [\"a test\"]\n+++\nRule {id}.\n"
            ),
        )
        .unwrap();
    }
    run_git(&repo, &["add", "-f", ".ohjaa/knowledge/tracked.md"]);
    run_git(&repo, &["commit", "-q", "-m", "a lesson in the checkout"]);
    for args in [
        &["list", "--all"][..],
        &["check"][..],
        &["brief", "--knowledge-only"][..],
        &["review", "--list"][..],
    ] {
        let (stdout, stderr, code) = output_of(fixture.ohjaa().args(args).current_dir(&repo));
        assert_eq!(code, Some(0), "{args:?}: {stdout}{stderr}");
        assert!(
            !stdout.contains("Rule ") && !stderr.contains(".ohjaa/knowledge"),
            "{args:?}: {stdout}{stderr}"
        );
    }
    fixture.cleanup();
}

/// The git a test runs for its own repositories and home never takes the
/// repository, index or config of whatever runs the tests (a hook sets
/// `GIT_DIR`), and the home's is the sandbox person's: their HOME and XDG
/// folders, and no config but the repository's own.
#[test]
fn a_tests_own_git_ignores_the_repository_and_config_it_runs_under() {
    let fixture = Fixture::new("isolated-git");
    let home_git = fixture.home_git();
    let repo_git = test_git(&fixture.dir);
    let set = |command: &Command, var: &str| {
        command
            .get_envs()
            .find(|(key, _)| *key == var)
            .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
    };
    for command in [&home_git, &repo_git] {
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_CONFIG",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
        ] {
            assert_eq!(set(command, var), Some(None), "{var} is cleared");
        }
        assert_eq!(
            set(command, "GIT_CONFIG_GLOBAL"),
            Some(Some("/dev/null".to_owned()))
        );
        assert_eq!(
            set(command, "GIT_CONFIG_NOSYSTEM"),
            Some(Some("1".to_owned()))
        );
    }
    let own = |path: &str| Some(Some(fixture.dir.join(path).to_string_lossy().into_owned()));
    assert_eq!(set(&home_git, "HOME"), own("home"));
    assert_eq!(set(&home_git, "XDG_CONFIG_HOME"), own("config"));
    fixture.cleanup();
}

#[test]
fn leon_reports_json_usage_without_polluting_stdout() {
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ohjaa"))
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["not-a-command", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["code"], 2);
    assert_eq!(error["message"], "wrong usage");
    assert!(error["cause"].as_str().unwrap().contains("not-a-command"));
    assert_eq!(error.as_object().unwrap().len(), 3);
    let help = run(&["--help"]);
    assert!(String::from_utf8(help.stdout)
        .unwrap()
        .contains("Exit codes: 0 done; 1 failed; 2 wrong usage; 3 refused; 4 partial; 75 busy."));
}

/// `export-sessions` writes the `ohjaa-sessions.v1` document a consumer
/// reads: every session the scans list, each once, named only by its id and
/// agent, with the coverage said in `unreadable`.
#[test]
fn export_sessions_writes_the_document_a_consumer_reads() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-sessions");
    let repo = fixture.make_git_repo("widget");
    fixture.set_sessions(&sessions_json(
        r#"{"id":"1-1","agent":["codex"],"worktree":"/tmp/widget"},
           {"id":"2-2","agent":["claude"],"worktree":"/tmp/widget"}"#,
        "available",
    ));
    // The outside scan lists one session of its own, and one the repo scan
    // already listed: said once.
    fixture.set_outside_sessions(&sessions_json(
        r#"{"id":"2-2","agent":["claude"],"worktree":"/tmp/widget"},
           {"id":"3-3","agent":["pi"],"worktree":"/tmp/notes"}"#,
        "available",
    ));
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("export-sessions")
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("wrote 3 session record(s)"), "{stderr}");
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(value["schema"], "ohjaa-sessions.v1");
    assert_eq!(value["unreadable"], serde_json::json!([]));
    let sessions = value["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3, "{value}");
    let first = &sessions[0];
    assert_eq!(first["id"], "1-1");
    assert_eq!(first["agent"], "codex");
    assert_eq!(first["usage"][0]["agent"], "codex");
    assert_eq!(first["usage"][0]["session_id"], "1-1");
    // The read scope is only these fields: no worktree, no intent, no words.
    let mut keys: Vec<&str> = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["agent", "id", "usage"], "{first}");
    assert!(
        !value.to_string().contains("/tmp/widget"),
        "no worktree path leaves the document: {value}"
    );
    // One `toimija sessions` for the clone, and one for outside any repo.
    let calls = fs::read_to_string(fixture.dir.join("calls.txt")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|call| call.ends_with("|sessions --json"))
            .count(),
        1,
        "{calls}"
    );
    assert_eq!(
        calls
            .lines()
            .filter(|call| call.ends_with("|sessions --json --outside-repos"))
            .count(),
        1,
        "{calls}"
    );
    fixture.cleanup();
}

/// A scan that looked only in part is said in the document's `unreadable`,
/// on stderr, and in the exit code — never rendered as an empty result.
#[test]
fn export_sessions_says_partial_coverage_and_exits_4() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-partial");
    let repo = fixture.make_git_repo("widget");
    fixture.set_sessions(
        r#"{"sessions":[{"id":"1-1","agent":["codex"],"worktree":"/tmp/widget"}],
            "warnings":[],"coverage":{"status":"degraded",
            "reason":"1 session marker(s) unreadable"}}"#,
    );
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("export-sessions")
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(stderr.contains("the export is partial"), "{stderr}");
    assert!(
        stderr.contains("1 session marker(s) unreadable"),
        "{stderr}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(value["sessions"].as_array().unwrap().len(), 1, "{value}");
    let unreadable = value["unreadable"].as_array().unwrap();
    assert_eq!(unreadable.len(), 1, "{value}");
    assert!(
        unreadable[0]
            .as_str()
            .unwrap()
            .contains("1 session marker(s) unreadable"),
        "{value}"
    );
    fixture.cleanup();
}

/// A scan that could not look at all is named in `unreadable` and exits 4;
/// what the other scans read is still written, and nothing unread is
/// rendered as absent.
#[test]
fn export_sessions_names_a_scan_that_could_not_look() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-failed");
    // The stub fails every invocation whose cwd names *broken*.
    let repo = fixture.make_git_repo("broken-widget");
    fixture.set_outside_sessions(&sessions_json(
        r#"{"id":"3-3","agent":["pi"],"worktree":"/tmp/notes"}"#,
        "available",
    ));
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("export-sessions")
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(stderr.contains("boom: not a Git repository"), "{stderr}");
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    // The outside session is still written; the failed scan is named.
    assert_eq!(value["sessions"].as_array().unwrap().len(), 1, "{value}");
    assert_eq!(value["sessions"][0]["id"], "3-3", "{value}");
    let unreadable = value["unreadable"].as_array().unwrap();
    assert!(
        unreadable
            .iter()
            .any(|gap| gap.as_str().unwrap().contains("boom: not a Git repository")),
        "{value}"
    );
    fixture.cleanup();
}

/// A `--scope` that lies in no repository is said, in the document and on
/// stderr, and the export is partial; an old toimija that rejects
/// `--outside-repos` is named the same way.
#[test]
fn export_sessions_names_an_unscoped_scope_and_an_old_toimija() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-unscoped");
    let repo = fixture.make_git_repo("widget");
    let plain = fixture.dir.join("plain-folder");
    fs::create_dir_all(&plain).unwrap();
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("export-sessions")
            .arg("--scope")
            .arg(&plain)
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("is not inside a Git repository"),
        "{stderr}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    assert!(
        value["unreadable"].as_array().unwrap().iter().any(|gap| gap
            .as_str()
            .unwrap()
            .contains("is not inside a Git repository")),
        "{value}"
    );

    // An old toimija that rejects --outside-repos: the outside scan is a
    // named gap, not a silent absence.
    let fixture = Fixture::new("export-old-toimija");
    let repo = fixture.make_git_repo("widget");
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .env("OHJAA_STUB_NO_OUTSIDE", "1")
            .arg("export-sessions")
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    assert!(
        stderr.contains("cannot list sessions outside repositories"),
        "{stderr}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    assert!(
        value["unreadable"].as_array().unwrap().iter().any(|gap| gap
            .as_str()
            .unwrap()
            .contains("cannot list sessions outside repositories")),
        "{value}"
    );
    fixture.cleanup();
}

/// Wrong usage is exit 2: the file to write is named, or the command is not
/// run at all.
#[test]
fn export_sessions_wrong_usage_exits_2() {
    let fixture = Fixture::new("export-usage");
    let (_, _, code) = output_of(fixture.ohjaa().arg("export-sessions"));
    assert_eq!(code, Some(2));
    fixture.cleanup();
}

/// A bare relative file name is made absolute against the current directory:
/// the write anchors at the target's parent, and a bare name has none until
/// it is made absolute.
#[test]
fn export_sessions_accepts_a_bare_relative_file_name() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-bare-name");
    let repo = fixture.make_git_repo("widget");
    fixture.set_sessions(&sessions_json(
        r#"{"id":"1-1","agent":["codex"],"worktree":"/tmp/widget"}"#,
        "available",
    ));
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .args(["export-sessions", "sessions.json"])
            .current_dir(&repo),
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let written = repo.join("sessions.json");
    assert!(written.exists(), "{stderr}");
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&written).unwrap()).unwrap();
    assert_eq!(value["schema"], "ohjaa-sessions.v1", "{value}");
    assert_eq!(value["sessions"].as_array().unwrap().len(), 1, "{value}");
    fixture.cleanup();
}

/// A degraded scan that explains itself only through warnings keeps its
/// diagnostics: every warning is named, so an unrelated warning first does
/// not hide the unreadable-marker diagnostic behind it.
#[test]
fn export_sessions_keeps_a_degraded_scans_warnings_as_its_reason() {
    if !git_available() {
        return;
    }
    let fixture = Fixture::new("export-warning-reason");
    let repo = fixture.make_git_repo("widget");
    fixture.set_sessions(
        r#"{"sessions":[],
            "warnings":["two sessions share a branch",
              "session marker unreadable: /x/session.json (read error: permission denied)"],
            "coverage":{"status":"degraded"}}"#,
    );
    let out = fixture.dir.join("sessions-out.json");
    let (stdout, stderr, code) = output_of(
        fixture
            .ohjaa()
            .arg("export-sessions")
            .arg(&out)
            .current_dir(&repo),
    );
    assert_eq!(code, Some(4), "{stdout}{stderr}");
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    let unreadable = value["unreadable"].as_array().unwrap();
    assert_eq!(unreadable.len(), 1, "{value}");
    let gap = unreadable[0].as_str().unwrap();
    assert!(gap.contains("two sessions share a branch"), "{value}");
    assert!(
        gap.contains("session marker unreadable: /x/session.json"),
        "{value}"
    );
    assert!(!gap.contains("gave no reason"), "{value}");
    fixture.cleanup();
}
