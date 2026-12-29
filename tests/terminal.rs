//! A person.s decisions at a real terminal: a job-control shell (zsh, else
//! bash) on a pseudo-terminal of its own, driven as a person would.
//!
//! Sandboxed like the CLI tests: HOME, XDG_CONFIG_HOME, XDG_STATE_HOME,
//! GIT_CONFIG_GLOBAL and PATH; no real toimija or ohjaa
//! state. Skipped, and said so, where there is no shell, pty or git; in CI
//! (`CI` set) that fails instead, so an image without them cannot go green.

#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Never the real toimija: no sessions anywhere, no identity.
const TOIMIJA_STUB: &str = r#"#!/bin/sh
case "$1" in
  sessions) echo '{"sessions":[],"warnings":[],"coverage":{"status":"available"}}';;
  enter) echo '{}';;
esac
"#;

struct Terminal {
    master: fs::File,
    output: Arc<Mutex<Vec<u8>>>,
    mark: usize,
    shell: Child,
    dir: PathBuf,
}

/// A job-control shell this machine has.
fn shell() -> Option<(&'static str, Vec<&'static str>, &'static str)> {
    let on_path = |name: &str| {
        ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"]
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|path| path.is_file())
    };
    if on_path("zsh").is_some() {
        Some(("zsh", vec!["-f", "-i"], "TTYP%# "))
    } else if on_path("bash").is_some() {
        Some(("bash", vec!["--norc", "--noprofile", "-i"], "TTYP$ "))
    } else {
        None
    }
}

/// Write an executable that no process holds open for writing when it runs.
/// Linux refuses to exec a file any process has open for writing (ETXTBSY),
/// and a child another test thread forks holds a copy of every descriptor
/// this process has open until that child execs: a file written here, then
/// closed, even renamed, can still be open for writing in such a child at
/// the moment it is run. So this process writes only the text, beside it,
/// and `cp`, a process of its own that forks nothing, writes the executable.
fn write_executable(path: &Path, text: &str) {
    let name = path.file_name().unwrap().to_string_lossy();
    let source = path.with_file_name(format!(".{name}.text"));
    fs::write(&source, text).unwrap();
    let copied = Command::new("cp").arg(&source).arg(path).status().unwrap();
    assert!(copied.success(), "cp {}", path.display());
    fs::remove_file(&source).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Whether a committed path is a decision envelope named by its content
/// identity (CL-02-O O-1): `decisions/…/sha256:<64 lowercase hex>.json`.
fn is_decision_envelope(path: &str) -> bool {
    let Some(below) = path.strip_prefix("decisions/") else {
        return false;
    };
    let Some(file) = below.rsplit('/').next() else {
        return false;
    };
    let Some(id) = file.strip_suffix(".json") else {
        return false;
    };
    let Some(hex) = id.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Every `sha256:<64 lowercase hex>` in `text` replaced by a placeholder: a
/// decision envelope's id depends on its recording second, which sits inside
/// the hashed bytes (OQ-3), so two otherwise identical decisions name
/// different envelope files.
fn without_envelope_ids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("sha256:") {
        out.push_str(&rest[..at]);
        let hex = &rest[at + "sha256:".len()..];
        let len = hex
            .bytes()
            .take_while(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            .count();
        if len == 64 {
            out.push_str("sha256:<envelope>");
            rest = &hex[64..];
        } else {
            out.push_str("sha256:");
            rest = hex;
        }
    }
    out.push_str(rest);
    out
}

fn git(dir: &Path, args: &[&str], home: &Path) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        // Never the repository of whatever runs the tests.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A terminal test this machine cannot run: skipped, and said so; in CI
/// (`CI` set and not empty) it fails instead, so a CI image without a
/// shell, a pty or git cannot pass them without running them.
fn skip(why: &str) -> Option<Terminal> {
    skip_under(std::env::var_os("CI"), why)
}

fn skip_under(ci: Option<std::ffi::OsString>, why: &str) -> Option<Terminal> {
    if ci.is_some_and(|ci| !ci.is_empty()) {
        panic!("{why}: the terminal tests cannot run here, and CI is set");
    }
    eprintln!("skipped: {why}");
    None
}

#[test]
fn a_terminal_test_that_cannot_run_fails_in_ci_and_is_skipped_elsewhere() {
    assert!(skip_under(None, "no pty").is_none());
    assert!(skip_under(Some("".into()), "no pty").is_none());
    let in_ci = std::panic::catch_unwind(|| skip_under(Some("true".into()), "no pty"));
    assert!(in_ci.is_err(), "skipped in CI");
}

impl Terminal {
    /// A shell on a pty of its own (its controlling terminal), in a sandbox
    /// with a git repository to work in. `None` (said) where this machine
    /// has no shell with job control, no pty or no git; see [`skip`].
    fn new(tag: &str) -> Option<Terminal> {
        let Some((shell, args, prompt)) = shell() else {
            return skip("no zsh or bash for a job-control shell");
        };
        if Command::new("git").arg("--version").output().is_err() {
            return skip("no git");
        }
        // SAFETY: plain pty setup calls on fds this function owns.
        let (master, slave) = unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            if master < 0 || libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
                return skip("no pty");
            }
            let name = libc::ptsname(master);
            if name.is_null() {
                return skip("no pty name");
            }
            let slave = std::ffi::CStr::from_ptr(name).to_owned();
            (master, slave)
        };
        let dir = std::env::temp_dir().join(format!(
            "ohjaa-tty-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for sub in ["home", "config", "state/ohjaa", "bin", "work"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let dir = fs::canonicalize(&dir).unwrap();
        write_executable(&dir.join("bin/toimija"), TOIMIJA_STUB);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ohjaa"), dir.join("bin/ohjaa")).unwrap();
        // The weekly report is not due: nothing but the session is read.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        fs::write(dir.join("state/ohjaa/report-at"), format!("{now_ms}\n")).unwrap();
        fs::write(
            dir.join("state/ohjaa/report-shown-at"),
            format!("{now_ms}\n"),
        )
        .unwrap();
        let home = dir.join("home");
        fs::write(home.join("gitconfig"), "").unwrap();
        let work = dir.join("work");
        git(&work, &["init", "-q", "-b", "main"], &home);
        git(
            &work,
            &["commit", "-q", "--allow-empty", "-m", "init"],
            &home,
        );

        let slave_path = slave.clone();
        let mut command = Command::new(shell);
        command
            .args(&args)
            .env_clear()
            .current_dir(&work)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    dir.join("bin").display()
                ),
            )
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("TERM", "dumb")
            .env("PS1", prompt)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: between fork and exec, only async-signal-safe calls: a new
        // session, the pty as its controlling terminal, on fds 0 to 2.
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let fd = libc::open(slave_path.as_ptr(), libc::O_RDWR);
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::ioctl(fd, libc::TIOCSCTTY as _, 0);
                for target in 0..3 {
                    libc::dup2(fd, target);
                }
                if fd > 2 {
                    libc::close(fd);
                }
                Ok(())
            });
        }
        let shell = command.spawn().unwrap();
        // SAFETY: the master fd is this function's own.
        let master = unsafe { fs::File::from_raw_fd(master) };
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reader = master.try_clone().unwrap();
        let sink = Arc::clone(&output);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buffer[..n]);
            }
        });
        let _ = slave;
        let mut terminal = Terminal {
            master,
            output,
            mark: 0,
            shell,
            dir,
        };
        assert!(
            terminal.expect(&prompt[..4], 10),
            "no prompt: {}",
            terminal.all()
        );
        Some(terminal)
    }

    fn all(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Only what was said from here on counts for `expect`.
    fn mark(&mut self) {
        self.mark = self.output.lock().unwrap().len();
    }

    fn send(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).unwrap();
        self.master.flush().unwrap();
    }

    /// A line typed at the shell, Enter included, counted from here on.
    fn type_line(&mut self, line: &str) {
        self.mark();
        self.send(&format!("{line}\r"));
    }

    /// Whether `text` is said on the terminal within `seconds`, since the
    /// mark.
    fn expect(&mut self, text: &str, seconds: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline {
            let said = {
                let output = self.output.lock().unwrap();
                String::from_utf8_lossy(&output[self.mark.min(output.len())..]).into_owned()
            };
            if said.contains(text) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The shell is at its prompt and answers: `echo` of a sum it works out,
    /// so the typed line never matches itself.
    fn shell_answers(&mut self, seconds: u64) -> bool {
        self.type_line("echo SHELL-$((40+2))-OK");
        self.expect("SHELL-42-OK", seconds)
    }

    fn report(&self) -> String {
        format!("--- terminal ---\n{}", self.all())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.shell.kill();
        let _ = self.shell.wait();
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

// ---- a person's decisions, at a terminal ------------------------------------

#[test]
fn review_preserves_literal_spacing_indentation_and_long_code_lines() {
    let Some(mut tty) = Terminal::new("review-literal-layout") else {
        return;
    };
    let long_line = format!("`{}  end`", "long-literal-".repeat(12));
    let body = format!(
        "Require exactly `left  right`, not `left right`.\n\n\
         ```text\n    indented  literal  \n\ttabbed\tliteral\n```\n\n{long_line}"
    );
    let proposals = tty.dir.join("state/ohjaa/proposals/mine");
    fs::create_dir_all(&proposals).unwrap();
    fs::write(
        proposals.join("literal-layout.md"),
        format!(
            "+++\nid = \"literal-layout\"\nkind = \"lesson\"\nstatus = \"proposed\"\n\
             as_of = 2026-10-30\norigin = [\"Synthetic layout fixture\"]\n+++\n{body}\n"
        ),
    )
    .unwrap();
    tty.type_line("ohjaa review");
    assert!(tty.expect("[a]ccept", 10), "{}", tty.report());
    let card = tty.all()[tty.mark..].replace("\r\n", "\n");
    tty.send("q\r");
    assert!(tty.shell_answers(10), "{}", tty.report());
    for line in body.lines() {
        assert!(
            card.contains(&format!("  {line}\n")),
            "the decision card changed proposal text {line:?}:\n{card}"
        );
    }
    assert!(tty.history().is_empty());
}

#[test]
fn review_invalid_input_keeps_the_same_proposal_and_quit_keeps_the_rest() {
    let Some(mut tty) = Terminal::new("review-input") else {
        return;
    };
    fs::write(
        tty.dir.join("home/gitconfig"),
        "[user]\nname = Test Person\nemail = person@example.invalid\n",
    )
    .unwrap();
    for id in ["first-rule", "second-rule"] {
        let (code, said) = tty.run(&format!(
            "ohjaa propose --scope mine --id {id} --kind lesson \
             --origin 'Synthetic review fixture' 'Keep review choices explicit.'"
        ));
        assert_eq!(code, Some(0), "{said}");
    }
    tty.type_line("ohjaa review");
    assert!(tty.expect("[a]ccept", 10), "{}", tty.report());
    tty.mark();
    tty.send("aq\r");
    assert!(tty.expect("Choose one action", 5), "{}", tty.report());
    assert!(!tty.all()[tty.mark..].contains("Second rule"));
    assert!(!tty.config().join("mine/first-rule.md").exists());
    tty.mark();
    tty.send("d\r");
    assert!(tty.expect("Proposal file:", 5), "{}", tty.report());
    assert!(tty.all()[tty.mark..].contains("first-rule.md"));
    tty.send("\r");
    assert!(tty.expect("Review 2 of 2", 5), "{}", tty.report());
    tty.send("q\r");
    assert!(tty.shell_answers(10), "{}", tty.report());
    let said = tty.all();
    assert!(
        said.contains("0 accepted, 0 rejected, 1 skipped; 2 still waiting"),
        "{said}"
    );
    assert!(tty.history().is_empty());
    tty.type_line("ohjaa review");
    assert!(tty.expect("[a]ccept", 10), "{}", tty.report());
    tty.send("\u{4}");
    assert!(tty.shell_answers(10), "{}", tty.report());
    let said = tty.all();
    assert!(
        said.contains("0 accepted, 0 rejected, 0 skipped; 2 still waiting"),
        "{said}"
    );
    assert!(tty.history().is_empty());
    tty.type_line("ohjaa review");
    assert!(tty.expect("[a]ccept", 10), "{}", tty.report());
    tty.send("R\r");
    assert!(tty.expect("Review 2 of 2", 10), "{}", tty.report());
    tty.send("q\r");
    assert!(tty.shell_answers(10), "{}", tty.report());
    assert!(tty
        .all()
        .contains("0 accepted, 1 rejected, 0 skipped; 1 still waiting"));
    assert_eq!(tty.history().len(), 1);
}

#[test]
fn review_shows_a_readable_card_and_concise_success_without_hiding_history_failure() {
    let Some(mut tty) = Terminal::new("review-card") else {
        return;
    };
    fs::write(
        tty.dir.join("home/gitconfig"),
        "[user]\nname = Test Person\nemail = person@example.invalid\n",
    )
    .unwrap();
    let claude = tty.dir.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, "# Test instructions\n<!-- ohjaa:knowledge begin: mine and machine -->\nold\n<!-- ohjaa:knowledge end -->\n").unwrap();
    let (code, said) = tty.run(
        "ohjaa propose --scope mine --id readable-review --kind lesson \
         --origin 'Synthetic review fixture' 'Keep each choice easy to understand.'",
    );
    assert_eq!(code, Some(0), "{said}");
    tty.type_line("ohjaa review");
    assert!(tty.expect("[a]ccept", 10), "{}", tty.report());
    let card = tty.all()[tty.mark..].to_owned();
    assert!(card.contains("Review 1 of 1"), "{card}");
    assert!(card.contains("Readable review"), "{card}");
    assert!(card.contains("Personal lesson"), "{card}");
    assert!(card.contains("Why this was proposed"), "{card}");
    assert!(card.contains("Synthetic review fixture"), "{card}");
    tty.send("a\r");
    assert!(tty.shell_answers(15), "{}", tty.report());
    let said = tty.all();
    assert!(said.contains("Accepted: Readable review"), "{said}");
    assert!(said.contains("Saved in your local history."), "{said}");
    assert!(!said.contains("  wrote   "), "{said}");
    assert!(!said.contains("  removed "), "{said}");
    assert!(!said.contains("  committed in "), "{said}");
    assert!(
        said.contains("Updated agent instructions: Claude Code."),
        "{said}"
    );
    assert!(!said.contains("rewrote the knowledge block"), "{said}");
    assert!(fs::read_to_string(&claude)
        .unwrap()
        .contains("Keep each choice easy to understand."));
    assert_eq!(tty.history().len(), 1);
    eprintln!("Synthetic terminal preview:\n{said}");

    // A full saved history can exceed the instruction block's text budget:
    // the shorter confirmation must still say that coverage is partial.
    // Keep these long rules older than the short rules accepted by this test.
    // A fixed future date made their priority change when UTC crossed it.
    for n in 0..40 {
        let id = format!("synthetic-rule-{n:02}");
        fs::write(tty.config().join("mine").join(format!("{id}.md")), format!(
            "+++\nid = \"{id}\"\nkind = \"lesson\"\nstatus = \"current\"\nas_of = 1970-01-01\norigin = [\"Synthetic coverage fixture\"]\n+++\n{}\n",
            "A synthetic rule kept only for the review coverage test. ".repeat(8)
        )).unwrap();
    }
    // Committed, as accepted: only what the home's history holds is delivered.
    tty.home_git(&["add", "-A", "--", "mine"]);
    tty.home_git(&["commit", "-q", "-m", "accept the synthetic rules"]);

    let (code, said) = tty.run(
        "ohjaa propose --scope mine --id another-rule --kind lesson \
         --origin 'Synthetic review fixture' 'Make the next choice explicit too.'",
    );
    assert_eq!(code, Some(0), "{said}");
    let lock = tty.config().join(".git/index.lock");
    fs::write(&lock, "a synthetic competing git operation\n").unwrap();
    let (code, said) = tty.review(&["a"]);
    assert_eq!(code, Some(4), "a decision not committed: {said}");
    // The accept could not be committed: said, and not in effect. The
    // agents' block holds what the history holds, its coverage said.
    let words = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains(
            "\"accept another-rule: Make the next choice explicit too.\" is not committed in \
             the home, so it is not in effect"
        ),
        "{said}"
    );
    assert!(words.contains("Agent instructions include 17 of 41 saved rules in full; 24 are only named by count because the text exceeds 8000 bytes."), "{said}");
    assert!(
        words.contains("Review finished: 0 accepted, 0 rejected, 0 skipped; 1 still waiting."),
        "{said}"
    );
    assert!(words.contains("No saved knowledge was removed."), "{said}");
    assert!(!fs::read_to_string(&claude)
        .unwrap()
        .contains("Make the next choice explicit too."));
    assert_eq!(tty.history().len(), 2);
    // Once git can, a person decides it again: then it is in effect.
    fs::remove_file(&lock).unwrap();
    let (code, said) = tty.review(&["a"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("Written, but not by a decision"), "{said}");
    assert_eq!(tty.history().len(), 3);
    assert!(fs::read_to_string(&claude)
        .unwrap()
        .contains("Make the next choice explicit too."));
}

impl Terminal {
    /// `line` run at the shell and waited for; its exit status and what it
    /// said. The status is echoed with a sum the shell works out, so the
    /// typed line never matches itself.
    fn run(&mut self, line: &str) -> (Option<i32>, String) {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(100);
        let n = RUN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.type_line(&format!("{line}; echo \"STATUS-$?-END$(({n}*1))\""));
        let end = format!("-END{n}");
        assert!(self.expect(&end, 30), "{line}: {}", self.report());
        let said = {
            let output = self.output.lock().unwrap();
            String::from_utf8_lossy(&output[self.mark.min(output.len())..]).into_owned()
        };
        let at = said.find(&end).unwrap();
        let code = said[..at]
            .rfind("STATUS-")
            .and_then(|start| said[start + "STATUS-".len()..at].parse().ok());
        (code, said[..at].to_owned())
    }

    fn config(&self) -> PathBuf {
        self.dir.join("config/ohjaa")
    }

    /// `ohjaa review` at the shell, each of `answers` given at its card in
    /// turn: its exit status and all it said.
    fn review(&mut self, answers: &[&str]) -> (Option<i32>, String) {
        self.review_from(None, answers)
    }

    /// [`Terminal::review`], run in the folder `from` when one is given.
    fn review_from(&mut self, from: Option<&Path>, answers: &[&str]) -> (Option<i32>, String) {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(500);
        let n = RUN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let review = match from {
            Some(dir) => format!("(cd '{}' && ohjaa review)", dir.display()),
            None => "ohjaa review".to_owned(),
        };
        self.type_line(&format!("{review}; echo \"STATUS-$?-END$(({n}*1))\""));
        let start = self.mark;
        for answer in answers {
            assert!(self.expect("[a]ccept", 15), "{}", self.report());
            self.mark();
            self.send(&format!("{answer}\r"));
        }
        self.mark = start;
        let end = format!("-END{n}");
        assert!(self.expect(&end, 30), "{}", self.report());
        let said = {
            let output = self.output.lock().unwrap();
            String::from_utf8_lossy(&output[start.min(output.len())..]).into_owned()
        };
        let at = said.find(&end).unwrap();
        let code = said[..at]
            .rfind("STATUS-")
            .and_then(|from| said[from + "STATUS-".len()..at].parse().ok());
        (code, said[..at].to_owned())
    }

    /// git in the home, as the person's, outside the shell.
    fn home_git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.config())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .env("HOME", self.dir.join("home"))
            .env("GIT_CONFIG_GLOBAL", self.dir.join("home/gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// The home's history, newest first: each commit's message.
    fn history(&self) -> Vec<String> {
        let git_dir = self.config().join(".git");
        if !git_dir.exists() {
            return Vec::new();
        }
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["log", "--format=%B%x00"])
            .current_dir(&self.dir)
            .env("HOME", self.dir.join("home"))
            .env("GIT_CONFIG_GLOBAL", self.dir.join("home/gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .map(|commit| commit.trim().to_owned())
            .filter(|commit| !commit.is_empty())
            .collect()
    }

    /// The git processes a command started, from git's trace2 events.
    fn git_starts(&self, trace: &Path) -> Vec<String> {
        let events = fs::read_to_string(trace).unwrap_or_default();
        events
            .lines()
            .filter(|line| line.contains("\"event\":\"start\""))
            .map(str::to_owned)
            .collect()
    }
}

/// Every decision a person makes on the home's knowledge (mine, machine) is
/// one commit in the home's history, saying what and why: the first makes
/// the history (`git init`), each costs two git processes (`add -A`,
/// `commit`). The agents' own instruction files get their block rewritten
/// where it is, and one without a block gets none. A commit that fails is
/// said, and the decision stands; the next commit takes it in.
#[test]
fn each_decision_is_one_commit_in_the_home_and_rewrites_the_agents_block() {
    let Some(mut tty) = Terminal::new("decide") else {
        return;
    };
    let home = tty.dir.join("home");
    fs::write(
        home.join("gitconfig"),
        "[user]\n\tname = A Person\n\temail = person@example.invalid\n",
    )
    .unwrap();
    // As an apply left it, and the person moved it: a block between their
    // lines, and a last line without a newline.
    let claude = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    let block = |body: &str| {
        format!(
            "<!-- ohjaa:knowledge begin: mine and machine, written by `ohjaa apply` and after \
             each decision, removed by `ohjaa apply --undo`; edit the nodes (`ohjaa list`), not \
             this block -->\nKnowledge (ohjaa): what the person you work for has decided and \
             knows. Follow it; if an entry looks wrong or stale, say so instead \
             of quietly working around it. Propose changes with `ohjaa propose`; a person \
             accepts them, never you.\n{body}<!-- ohjaa:knowledge end -->\n"
        )
    };
    let (before, after) = ("# Mine\n\nKeep me.\n\n", "\nAfter me.");
    fs::write(&claude, format!("{before}{}{after}", block("old\n"))).unwrap();
    // One the person wrote with `brief --write`: theirs, never rewritten.
    let codex = home.join(".codex/AGENTS.md");
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    let briefed = "# Codex\n<!-- ohjaa:knowledge begin: generated by `ohjaa brief --write`; \
                   edit the nodes, not this block -->\nall scopes\n<!-- ohjaa:knowledge end -->\n";
    fs::write(&codex, briefed).unwrap();
    let pi = home.join(".pi/agent/AGENTS.md");
    fs::create_dir_all(pi.parent().unwrap()).unwrap();
    fs::write(&pi, "# pi, no block\n").unwrap();

    for (scope, id, kind, body) in [
        (
            "mine",
            "code-is-rust",
            "decision",
            "Code is Rust or Elixir.",
        ),
        ("mine", "answer-first", "taste", "Answer first."),
        ("machine", "lima", "fact", "Lima is here."),
        ("mine", "short-answers", "taste", "Short answers."),
        ("mine", "be-brief", "taste", "Be brief."),
    ] {
        let (code, said) = tty.run(&format!(
            "ohjaa propose --scope {scope} --id {id} --kind {kind} \
             --origin '2026-09-16: we said so' {body}"
        ));
        assert_eq!(code, Some(0), "{said}");
    }
    assert!(tty.history().is_empty(), "a proposal is no decision");

    // The first decision makes the history.
    let trace = tty.dir.join("trace-accept.json");
    let (code, said) = tty.run(&format!(
        "GIT_TRACE2_EVENT={} ohjaa accept code-is-rust",
        trace.display()
    ));
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains(&format!(
            "committed in {}: accept code-is-rust: Code is Rust or Elixir.",
            tty.config().display()
        )),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "rewrote the knowledge block in {}",
            claude.display()
        )),
        "{said}"
    );
    assert_eq!(
        fs::read_to_string(&claude).unwrap(),
        format!(
            "{before}{}{after}",
            block("- decision: Code is Rust or Elixir.\n")
        ),
        "rewritten where it was, every other byte kept"
    );
    assert_eq!(
        fs::read_to_string(&codex).unwrap(),
        briefed,
        "a block apply did not write is the person's"
    );
    assert!(
        said.contains(&format!(
            "left the knowledge block in {}: apply did not write it",
            codex.display()
        )),
        "{said}"
    );
    assert_eq!(
        fs::read_to_string(&pi).unwrap(),
        "# pi, no block\n",
        "a file without the block gets none"
    );
    let history = tty.history();
    assert_eq!(history.len(), 1, "{history:#?}");
    assert!(
        history[0].starts_with(
            "accept code-is-rust: Code is Rust or Elixir.\n\ndecision, mine: current as of "
        ) && history[0].ends_with("\nwhy: 2026-09-16: we said so"),
        "{history:#?}"
    );
    // Its git: the repository here is found from its layout, and the home
    // has no history to read yet; the home's first commit (`init`, `add`,
    // `commit`, and no maintenance after it); then what the history holds
    // (`cat-file`), for the agents' block.
    let starts = tty.git_starts(&trace);
    let has = |starts: &[String], word: &str| {
        starts
            .iter()
            .any(|line| line.contains(&format!("\"{word}\"")))
    };
    assert!(
        has(&starts, "init") && has(&starts, "add") && has(&starts, "commit"),
        "{starts:#?}"
    );
    assert!(has(&starts, "cat-file"), "{starts:#?}");
    assert!(!has(&starts, "maintenance"), "{starts:#?}");
    assert_eq!(starts.len(), 3 + 1, "{starts:#?}");

    // A later decision: what the history holds, read before and after it,
    // and its commit; this one changed nothing in the home, so nothing is
    // added.
    let trace = tty.dir.join("trace-reject.json");
    let (code, said) = tty.run(&format!(
        "GIT_TRACE2_EVENT={} ohjaa reject answer-first",
        trace.display()
    ));
    assert_eq!(code, Some(0), "{said}");
    let starts = tty.git_starts(&trace);
    assert!(
        has(&starts, "commit") && has(&starts, "cat-file") && !has(&starts, "init"),
        "{starts:#?}"
    );
    assert_eq!(starts.len(), 2 + 1, "a decision's budget: {starts:#?}");
    let history = tty.history();
    assert_eq!(
        history[0],
        "reject answer-first: Answer first.\n\n\
         taste, mine: the proposal is dropped, never current\n\
         why it was proposed: 2026-09-16: we said so",
        "{history:#?}"
    );

    let (code, said) = tty.run("ohjaa retire code-is-rust --why 'moved to the team'");
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = tty.run("ohjaa accept lima && ohjaa confirm lima");
    assert_eq!(code, Some(0), "{said}");
    let history = tty.history();
    assert_eq!(history.len(), 5, "{history:#?}");
    assert!(
        history[2].starts_with("retire code-is-rust: Code is Rust or Elixir.\n\n")
            && history[2].ends_with("\nwhy: moved to the team"),
        "{history:#?}"
    );
    assert!(history[1].starts_with("accept lima: Lima is here."));
    assert!(
        history[0].starts_with("confirm lima: Lima is here.\n\nfact, machine: still holds"),
        "{history:#?}"
    );
    assert_eq!(
        fs::read_to_string(&claude).unwrap(),
        format!("{before}{}{after}", block("- fact: Lima is here.\n")),
        "the retired decision is gone from the block"
    );

    // A decision whose commit fails is not in effect: said, exit 4, and
    // the agents' block holds what the history holds.
    let lock = tty.config().join(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let (code, said) = tty.run("ohjaa accept short-answers");
    assert_eq!(code, Some(4), "not in effect: {said}");
    assert!(
        said.contains(
            "\"accept short-answers: Short answers.\" is not committed in the home, so it is \
             not in effect"
        ),
        "{said}"
    );
    assert!(!fs::read_to_string(&claude)
        .unwrap()
        .contains("- taste: Short answers.\n"));
    assert_eq!(tty.history().len(), 5);
    fs::remove_file(&lock).unwrap();

    // `review` decides it again, beside what waits; each decision is its
    // own commit, holding its own node and nothing else.
    let (code, said) = tty.review(&["a", "a"]);
    assert_eq!(code, Some(0), "{said}");
    let history = tty.history();
    assert_eq!(history.len(), 7, "{history:#?}");
    // Each of the last two commits holds its own node's file, and only it.
    let mut subjects = Vec::new();
    for at in 0..2 {
        let output = Command::new("git")
            .args(["show", "--name-only", "--format=%s", &format!("HEAD~{at}")])
            .current_dir(tty.config())
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut lines = shown.lines().filter(|line| !line.is_empty());
        let subject = lines.next().unwrap_or_default().to_owned();
        let files: Vec<&str> = lines.collect();
        let own = match subject.as_str() {
            "accept be-brief: Be brief." => "mine/be-brief.md",
            "accept short-answers: Short answers." => "mine/short-answers.md",
            other => panic!("HEAD~{at} is `{other}`: {shown}"),
        };
        // O-1: the decision's envelope is committed in the same commit as
        // the node write — never silently excluded — and nothing else is.
        assert_eq!(files.len(), 2, "HEAD~{at}: {shown}");
        assert!(files.contains(&own), "HEAD~{at}: {shown}");
        assert!(
            files.iter().any(|file| is_decision_envelope(file)),
            "HEAD~{at} holds no decision envelope named by its content identity: {shown}"
        );
        subjects.push(subject);
    }
    subjects.sort();
    subjects.dedup();
    assert_eq!(subjects.len(), 2, "{subjects:?}");
    assert!(fs::read_to_string(&claude)
        .unwrap()
        .contains("- taste: Short answers.\n"));
}

/// Eight decisions at once (eight jobs of one shell, each at the terminal):
/// one lock in the home holds each decision's write, its commit and the
/// agents' block, so each is exactly one commit, holding its own node and
/// nothing else, and the block ends with all eight.
#[test]
fn eight_decisions_at_once_are_eight_commits_each_its_own() {
    let Some(mut tty) = Terminal::new("eight") else {
        return;
    };
    let home = tty.dir.join("home");
    fs::write(
        home.join("gitconfig"),
        "[user]\n\tname = A Person\n\temail = person@example.invalid\n",
    )
    .unwrap();
    let claude = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(
        &claude,
        "# Mine\n\n<!-- ohjaa:knowledge begin: mine and machine, written by `ohjaa apply` \
         and after each decision, removed by `ohjaa apply --undo`; edit the nodes (`ohjaa \
         list`), not this block -->\nold\n<!-- ohjaa:knowledge end -->\n",
    )
    .unwrap();
    let (code, said) = tty.run(
        "for i in 1 2 3 4 5 6 7 8; do ohjaa propose --scope mine --id par-$i --kind taste \
         --origin 'said once' Parallel $i. || break; done",
    );
    assert_eq!(code, Some(0), "{said}");

    let (code, said) =
        tty.run("for i in 1 2 3 4 5 6 7 8; do ohjaa accept par-$i & done; wait; echo ALL-WAITED");
    assert_eq!(code, Some(0), "{said}");
    assert!(!said.contains("warning"), "{said}");
    let history = tty.history();
    assert_eq!(
        history.len(),
        8,
        "eight decisions, eight commits: {history:#?}"
    );
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(tty.config().join(".git"))
        .args(["log", "--name-status", "--format=@%s"])
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut seen = Vec::new();
    for commit in log.split('@').filter(|commit| !commit.trim().is_empty()) {
        let mut lines = commit.lines().filter(|line| !line.trim().is_empty());
        let subject = lines.next().unwrap();
        let files: Vec<&str> = lines.collect();
        let n = subject
            .strip_prefix("accept par-")
            .and_then(|rest| rest.split(':').next())
            .unwrap_or_else(|| panic!("{subject}"));
        assert!(subject.ends_with(&format!(": Parallel {n}.")), "{subject}");
        // O-1: each commit holds its own node and its own decision envelope,
        // and nothing else.
        assert_eq!(files.len(), 2, "{subject}: {log}");
        assert!(
            files.contains(&format!("A\tmine/par-{n}.md").as_str()),
            "{subject} holds its own node: {log}"
        );
        assert!(
            files
                .iter()
                .any(|file| is_decision_envelope(file.trim_start_matches("A\t"))),
            "{subject} holds its own decision envelope: {log}"
        );
        seen.push(n.to_owned());
    }
    seen.sort();
    assert_eq!(seen, ["1", "2", "3", "4", "5", "6", "7", "8"], "{log}");
    let written = fs::read_to_string(&claude).unwrap();
    for n in 1..=8 {
        assert!(
            written.contains(&format!("- taste: Parallel {n}.\n")),
            "{written}"
        );
    }
}

/// A repo proposal is filed by the clone it is made in, not by the worktree:
/// a worktree removed before the proposal is decided takes nothing with it,
/// and the lesson a person accepts is the clone's, read in its every
/// worktree.
#[test]
fn a_lesson_proposed_in_a_worktree_removed_before_it_is_accepted_is_the_clones() {
    let Some(mut tty) = Terminal::new("worktree-gone") else {
        return;
    };
    let home = tty.dir.join("home");
    fs::write(
        home.join("gitconfig"),
        "[user]\n\tname = A Person\n\temail = person@example.invalid\n",
    )
    .unwrap();
    let work = tty.dir.join("work");
    let linked = tty.dir.join("wt-e");
    git(
        &work,
        &["worktree", "add", "-q", "-b", "e", linked.to_str().unwrap()],
        &home,
    );
    let (code, said) = tty.run(&format!(
        "(cd {} && ohjaa propose --scope repo --id builds-in-lima --kind lesson \
         --origin 'a correction' Builds run in Lima.)",
        linked.display()
    ));
    assert_eq!(code, Some(0), "{said}");
    git(
        &work,
        &["worktree", "remove", linked.to_str().unwrap()],
        &home,
    );
    let (code, said) = tty.run("ohjaa accept builds-in-lima");
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains(&format!(
            "Run `ohjaa lessons` in a working copy of {}",
            work.display()
        )),
        "{said}"
    );
    let (code, said) = tty.run("ohjaa list");
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains("repo     current    lesson    builds-in-lima"),
        "the clone's own lesson: {said}"
    );
}

/// A repository's lesson changed by hand waits for `ohjaa review` and
/// `ohjaa accept` wherever they run, and deciding it from another folder is
/// what deciding it in its repository is: the same file, the same commit.
#[test]
fn a_lesson_changed_by_hand_is_decided_from_any_folder_as_in_its_repository() {
    let Some(mut tty) = Terminal::new("decide-anywhere") else {
        return;
    };
    let home = tty.dir.join("home");
    fs::write(
        home.join("gitconfig"),
        "[user]\n\tname = A Person\n\temail = person@example.invalid\n",
    )
    .unwrap();
    let work = tty.dir.join("work");
    let ids = ["cli-rule", "inside-rule", "outside-rule", "undone-rule"];
    for id in ids {
        let (code, said) = tty.run(&format!(
            "ohjaa propose --scope repo --id {id} --kind lesson --origin 'a correction' \
             Rule {id} as decided. && ohjaa accept {id}"
        ));
        assert_eq!(code, Some(0), "{said}");
    }
    let config = tty.config();
    let lessons_of = |repo: &Path| {
        let clone = repo.join(".git").to_string_lossy().into_owned();
        config.join("lessons").join(
            clone
                .trim_start_matches('/')
                .replace('%', "%25")
                .replace('/', "%2F"),
        )
    };
    let lessons = lessons_of(&work);
    let file = |id: &str| lessons.join(format!("{id}.md"));
    let decided = fs::read_to_string(file("undone-rule")).unwrap();
    for id in ids {
        let text = fs::read_to_string(file(id)).unwrap();
        fs::write(file(id), text.replace("as decided.", "as a hand wrote it.")).unwrap();
    }

    // What a hand changed, word by word: painted at a terminal that can,
    // marked plainly at one that cannot, or when NO_COLOR says not to.
    let (code, said) = tty.run("TERM=xterm-256color ohjaa review --list");
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains(
            "Rule inside-rule as \u{1b}[31m[-decided.-]\u{1b}[0m\u{1b}[32m{+a hand wrote \
             it.+}\u{1b}[0m"
        ),
        "{said:?}"
    );
    let (code, said) = tty.run("NO_COLOR=1 TERM=xterm-256color ohjaa review --list");
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains("Rule inside-rule as [-decided.-]{+a hand wrote it.+}"),
        "{said:?}"
    );
    assert!(!said.contains("\u{1b}[31m"), "{said:?}");

    // From the home folder, by its id; in the repository, by review; from
    // the home folder again, by review.
    let (code, said) = tty.run(&format!(
        "(cd '{}' && ohjaa accept cli-rule)",
        home.display()
    ));
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = tty.review(&["a", "q"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains("Accepted: Inside rule"),
        "its own first: {said}"
    );
    assert!(
        said.contains("What changed against your history ([-removed-], {+added+}):")
            && said.contains("    Rule inside-rule as [-decided.-]{+a hand wrote it.+}"),
        "the card says what changed: {said}"
    );
    let (code, said) = tty.review_from(Some(&home), &["a", "r"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains(&format!("Repository: {}", work.display())),
        "{said}"
    );
    assert!(said.contains("Accepted: Outside rule"), "{said}");
    assert!(said.contains("Rejected: Undone rule"), "{said}");
    assert!(said.contains("0 still waiting"), "{said}");

    // Each commit as `git show` gives it, its own id taken out, and the
    // decision envelope's content identity with it (O-1: the envelope rides
    // in the same commit as the node write; its id depends on the recording
    // second, inside the hashed bytes per OQ-3).
    let shown = |at: usize, id: &str| {
        let output = Command::new("git")
            .args([
                "show",
                "--name-status",
                "--format=%B",
                &format!("HEAD~{at}"),
            ])
            .current_dir(tty.config())
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        without_envelope_ids(&String::from_utf8_lossy(&output.stdout).replace(id, "<id>"))
    };
    assert_eq!(tty.history().len(), ids.len() * 2);
    let named = format!(
        "\nM\tlessons/{}/<id>.md",
        lessons.file_name().unwrap().to_string_lossy()
    );
    let inside = shown(2, "inside-rule");
    assert!(
        inside.starts_with(&format!(
            "accept <id>: Rule <id> as a hand wrote it.\n\nlesson, repo {}: current as of ",
            work.display()
        )) && inside.contains(&named),
        "{inside}"
    );
    assert_eq!(
        shown(1, "outside-rule"),
        inside,
        "by review, from the home folder"
    );
    assert_eq!(
        shown(3, "cli-rule"),
        inside,
        "by its id, from the home folder"
    );
    // Put back as the history holds it: the commit changes no file.
    let undone = shown(0, "undone-rule");
    assert!(
        undone.starts_with(&format!(
            "reject <id>: Rule <id> as a hand wrote it.\n\nlesson, repo {}: ",
            work.display()
        )),
        "{undone}"
    );
    assert_eq!(fs::read_to_string(file("undone-rule")).unwrap(), decided);

    // Two repositories' lessons of one id, both changed by hand: review,
    // from the home folder, decides each card's own file.
    let second = tty.dir.join("second");
    fs::create_dir_all(&second).unwrap();
    git(&second, &["init", "-q", "-b", "main"], &home);
    for repo in [&work, &second] {
        let (code, said) = tty.run(&format!(
            "(cd '{}' && ohjaa propose --scope repo --id shared-rule --kind lesson \
             --origin 'a correction' Shared as decided. && ohjaa accept shared-rule)",
            repo.display()
        ));
        assert_eq!(code, Some(0), "{said}");
        let shared = lessons_of(repo).join("shared-rule.md");
        let text = fs::read_to_string(&shared).unwrap();
        fs::write(&shared, text.replace("as decided.", "as a hand wrote it.")).unwrap();
    }
    let (code, said) = tty.review_from(Some(&home), &["a", "a"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(said.matches("Accepted: Shared rule").count(), 2, "{said}");
    assert!(said.contains("0 still waiting"), "{said}");
}

/// A history that cannot be read by the end of a review is said: the
/// review is incomplete, never a queue with nothing left in it.
#[test]
fn a_history_unreadable_by_the_end_of_a_review_is_said() {
    let Some(mut tty) = Terminal::new("review-unread") else {
        return;
    };
    fs::write(
        tty.dir.join("home/gitconfig"),
        "[user]\n\tname = A Person\n\temail = person@example.invalid\n",
    )
    .unwrap();
    let (code, said) = tty.run(
        "ohjaa propose --scope mine --id first-rule --kind lesson --origin 'a test' First. && \
         ohjaa accept first-rule && ohjaa propose --scope mine --id second-rule --kind lesson \
         --origin 'a test' Second.",
    );
    assert_eq!(code, Some(0), "{said}");
    tty.type_line("ohjaa review; echo \"STATUS-$?-END$((700*1))\"");
    let start = tty.mark;
    assert!(tty.expect("[a]ccept", 15), "{}", tty.report());
    // The home's HEAD names a commit no more, while the person reads.
    fs::write(
        tty.config().join(".git/HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
    tty.send("s\r");
    tty.mark = start;
    assert!(tty.expect("-END700", 30), "{}", tty.report());
    let said = tty.all();
    let said = &said[start..];
    assert!(said.contains("STATUS-4-END700"), "{said}");
    assert!(
        said.contains("what the home's history holds cannot be read"),
        "{said}"
    );
}
