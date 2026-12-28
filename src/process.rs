//! Running other programs without ever hanging on them.
//!
//! Every tool ohjaa asks something of (toimija, git) can hang.
//! A hang must end as a reported failure, never as a silent wait, so every
//! child runs under a deadline. The child leads its own process group, so a
//! deadline kills everything it started, including helpers that inherited its
//! output pipes and would otherwise keep them open forever.

use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// Long enough for a cold `toimija` or `git` on a large repository.
pub const LOCAL: Duration = Duration::from_secs(60);

/// Set when the person asked ohjaa to stop what it is doing now (a signal while
/// a session is leaving). Every child still running is killed and reported as
/// interrupted, and nothing new is started, so the caller can finish quickly
/// with what it already knows.
static CANCELLED: AtomicBool = AtomicBool::new(false);

pub fn cancelled() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// The last non-empty stderr line, or the exit status when there is none.
    pub fn failure_detail(&self) -> String {
        let stderr = String::from_utf8_lossy(&self.stderr);
        match stderr.trim().lines().last().map(str::trim) {
            Some(line) if !line.is_empty() => line.to_owned(),
            _ => format!("exited {}", self.status),
        }
    }
}

#[cfg(unix)]
fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

#[cfg(not(unix))]
fn own_group(_: &mut Command) {}

/// Kill the child's whole process group (the child leads it).
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `command` with `input` on stdin, killing it and everything it started
/// once `timeout` has passed.
pub fn run(command: &mut Command, input: Option<&[u8]>, timeout: Duration) -> Result<Output> {
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    run_as_given(command, input, timeout)
}

/// [`run`], with `stdin` (a lock, [`FileLock::as_stdin`]) for its stdin.
pub fn run_with_stdin(command: &mut Command, stdin: Stdio, timeout: Duration) -> Result<Output> {
    command.stdin(stdin);
    run_as_given(command, None, timeout)
}

fn run_as_given(command: &mut Command, input: Option<&[u8]>, timeout: Duration) -> Result<Output> {
    let program = command.get_program().to_string_lossy().into_owned();
    if cancelled() {
        anyhow::bail!("{program} was not started: interrupted");
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    own_group(command);
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;

    // Feed stdin and drain both pipes on their own threads, so a child that
    // fills a pipe buffer can never deadlock against us.
    if let Some(bytes) = input {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    // OHJ-007: each pipe is capped at 1 MiB. A child that writes without
    /// bound cannot fill memory; past the cap the tail is dropped and said
    /// on stderr, and the pipe keeps draining so the child never blocks on
    /// a full one. `failure_detail` and the time bound are unchanged.
    const CHILD_OUTPUT_CAP: usize = 1 << 20;
    let drain = |mut pipe: Box<dyn Read + Send>, name: &str| {
        let (sender, receiver) = mpsc::channel();
        let name = name.to_owned();
        let program = program.clone();
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if buffer.len() + n > CHILD_OUTPUT_CAP {
                            let keep = CHILD_OUTPUT_CAP.saturating_sub(buffer.len());
                            buffer.extend_from_slice(&chunk[..keep]);
                            eprintln!(
                                "ohjaa: {program}: {name} past {CHILD_OUTPUT_CAP} bytes truncated; the tail is not read"
                            );
                            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..n]);
                    }
                    Err(_) => break,
                }
            }
            let _ = sender.send(buffer);
        });
        receiver
    };
    let stdout = drain(
        Box::new(child.stdout.take().expect("piped stdout")),
        "stdout",
    );
    let stderr = drain(
        Box::new(child.stderr.take().expect("piped stderr")),
        "stderr",
    );

    let deadline = Instant::now() + timeout;
    // Polled from 1 ms, doubling to 20 ms: most children (a `git rev-parse`
    // in a hook that runs on every commit) are done within a few
    // milliseconds, and a fixed 20 ms poll would be most of their cost.
    let mut poll = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancelled() {
            kill_group(&mut child);
            anyhow::bail!("{program} was stopped: interrupted");
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            anyhow::bail!("{program} did not finish within {}s", timeout.as_secs());
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(Duration::from_millis(20));
    };

    // The child has exited, but something it started may still hold the
    // pipes open. Wait for them only until the same deadline.
    // Polled in short steps, so an interruption is noticed here too.
    let collect = |receiver: &mpsc::Receiver<Vec<u8>>| loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left.min(Duration::from_millis(50))) {
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() && !cancelled() => continue,
            other => break other,
        }
    };
    match (collect(&stdout), collect(&stderr)) {
        (Ok(stdout), Ok(stderr)) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        _ => {
            kill_group(&mut child);
            if cancelled() {
                anyhow::bail!("{program} was stopped: interrupted");
            }
            anyhow::bail!(
                "{program} exited, but a process it started kept its output open past {}s",
                timeout.as_secs()
            )
        }
    }
}

/// An exclusive lock on a file, held until it is dropped: flock(2), so it
/// goes with the process however that ends, and a crash never leaves one
/// behind.
#[derive(Debug)]
pub struct FileLock {
    _file: std::fs::File,
}

impl FileLock {
    /// This lock as the stdin of a process ohjaa starts ([`run_with_stdin`]):
    /// a copy of the same open file, so that process holds the lock too, for
    /// as long as it runs, and it is let go only once both have ended. What
    /// that process does under the lock is then never cut loose by ohjaa being
    /// killed. Only its stdin holds it: what it starts with a stdin of its
    /// own (git gives its hooks /dev/null, a daemon closes it) does not. The
    /// file is empty and open to read, so a read from it is at its end.
    pub fn as_stdin(&self) -> std::io::Result<Stdio> {
        Ok(Stdio::from(self._file.try_clone()?))
    }
}

#[derive(Debug)]
pub struct Busy(String);

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Busy {}

/// Take the lock on `path` (made, with its folder, when missing), waiting
/// at most `wait` while another process holds it.
pub fn lock_file(path: &std::path::Path, wait: Duration) -> Result<FileLock> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
        // A lock folder that is a link is refused (point-in-time, like
        // every pathname check above an anchor): two ohjaas must resolve
        // the same folder, and a link could point them at different ones.
        if std::fs::symlink_metadata(parent).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(crate::knowledge::NotDone(format!(
                "nothing is written: {} is a link, and ohjaa writes nothing through it",
                parent.display()
            ))
            .into());
        }
    }
    // One pathname open, as before: every ohjaa must resolve the same path
    // to share the lock, so the resolution is the agreement itself — a held
    // directory descriptor would add a window where a recreated folder
    // leaves the descriptor stale, and nothing else. The final component is
    // opened no-follow on unix: a link planted at the lock's path is
    // refused, never followed to a file two ohjaas would not share.
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd as _;
        let deadline = Instant::now() + wait;
        loop {
            // SAFETY: flock(2) on a descriptor this function owns.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(FileLock { _file: file });
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(error).with_context(|| format!("cannot lock {}", path.display()));
            }
            if Instant::now() >= deadline || cancelled() {
                return Err(Busy(format!(
                    "{} is held by another ohjaa (waited {}s)",
                    path.display(),
                    wait.as_secs()
                ))
                .into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = wait;
        Ok(FileLock { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_file_lock_is_one_holder_at_a_time_and_goes_with_its_holder() {
        let dir = std::env::temp_dir().join(format!("ohjaa-lock-{}", std::process::id()));
        let path = dir.join("sub").join("lock");
        let held = lock_file(&path, Duration::ZERO).unwrap();
        // flock(2) locks an open file, not a process: a second open of it
        // waits like another process would, and gives up when told.
        let started = Instant::now();
        let refused = lock_file(&path, Duration::from_millis(150)).unwrap_err();
        assert!(
            refused.to_string().contains("held by another ohjaa"),
            "{refused}"
        );
        assert_eq!(crate::error_code(&refused), 75);
        assert!(started.elapsed() >= Duration::from_millis(150));
        drop(held);
        let again = lock_file(&path, Duration::from_millis(200)).unwrap();
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_output_past_the_cap_is_truncated_and_never_deadlocks() {
        // WP-09 review: 3 MiB on each pipe, past the 1 MiB cap (OHJ-007).
        // The output is cut at the cap, the child still finishes (the pipe
        // keeps draining past the cap), and the run does not hang.
        let out = run(
            Command::new("sh").args([
                "-c",
                "head -c 3000000 /dev/zero; head -c 3000000 /dev/zero >&2",
            ]),
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 1 << 20, "stdout capped at 1 MiB");
        assert_eq!(out.stderr.len(), 1 << 20, "stderr capped at 1 MiB");
    }

    #[test]
    fn output_and_input_pass_through() {
        let out = run(
            Command::new("sh").args(["-c", "cat; echo err >&2"]),
            Some(b"hello"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout_text(), "hello");
        assert_eq!(out.failure_detail(), "err");
    }

    #[test]
    fn a_hang_is_killed_and_reported() {
        let started = Instant::now();
        let error = run(
            Command::new("sh").args(["-c", "sleep 30"]),
            None,
            Duration::from_millis(200),
        )
        .err()
        .expect("a hang must fail");
        assert!(error.to_string().contains("did not finish"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_helper_holding_the_pipes_cannot_outlive_the_deadline() {
        // The shell exits at once, but its background child keeps stdout open.
        let started = Instant::now();
        let error = run(
            Command::new("sh").args(["-c", "sleep 30 & echo started"]),
            None,
            Duration::from_millis(500),
        )
        .err()
        .expect("a held pipe must fail, not hang");
        assert!(
            error.to_string().contains("kept its output open"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
