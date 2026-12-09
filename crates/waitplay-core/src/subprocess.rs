// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Runs the short-lived helper programs (`ps`, `lsof`, `tmux`, `osascript`, `wezterm cli`, ...) that session discovery and the jump use.
//!
//! Port of `SubprocessRunner`: every call has a hard deadline, so a wedged child can never stall the caller; a child that outlives it is
//! killed. Nothing goes through a shell (a program and an argument list), the child gets no input and no console window, and its output
//! is drained on other threads so a child that prints more than a pipe holds cannot block on us, nor we on it. A stream a grandchild
//! keeps open after the child is gone is given a short grace period and then abandoned instead of waited for.

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The deadline of a helper command: `ps`, `tmux` and `tty` finish in milliseconds, a call still running after this has wedged.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a stream that is still open after the child is gone is waited for (a grandchild may hold it).
const DRAIN_GRACE: Duration = Duration::from_secs(1);
/// The most output kept from one child; the rest is read and thrown away.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(5);

/// The outcome of a child that was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The exit code; `None` when the child was killed (by the deadline or by a signal).
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// The deadline passed and the child was killed.
    pub timed_out: bool,
}

impl Outcome {
    pub fn success(&self) -> bool {
        self.status == Some(0) && !self.timed_out
    }
}

/// Reads a stream to its end on its own thread; the text arrives on the returned channel.
fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("wp-drain".into()).spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if kept.len() < MAX_OUTPUT {
                        kept.extend_from_slice(&buf[..n.min(MAX_OUTPUT - kept.len())]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(kept);
    });
    rx
}

/// Starts `program` with `args` and waits for it, at most `timeout`. `None` when it cannot be started at all.
pub fn run<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S], timeout: Duration) -> Option<Outcome> {
    run_with(program, args, timeout, None)
}

/// [`run`] in the folder `dir`. For a program that reads project settings from its working directory (a coding agent's CLI would run the
/// hooks of whatever repository the app happened to be started in): give it a folder of ours.
pub fn run_in<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S], timeout: Duration, dir: &std::path::Path) -> Option<Outcome> {
    run_with(program, args, timeout, Some(dir))
}

fn run_with<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S], timeout: Duration, dir: Option<&std::path::Path>) -> Option<Outcome> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let out = drain(child.stdout.take()?);
    let err = child.stderr.take().map(drain);

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            Ok(None) => {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = out.recv_timeout(DRAIN_GRACE).unwrap_or_default();
    let error_bytes = err.and_then(|rx| rx.recv_timeout(DRAIN_GRACE).ok()).unwrap_or_default();
    Some(Outcome { status, stdout: String::from_utf8_lossy(&bytes).into_owned(), stderr: String::from_utf8_lossy(&error_bytes).into_owned(), timed_out })
}

/// The trimmed standard output of `program`; `None` when it cannot be started, exits with an error, takes longer than `timeout` or
/// prints nothing.
pub fn output<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S], timeout: Duration) -> Option<String> {
    trimmed_stdout(run(program, args, timeout)?)
}

/// [`output`] in the folder `dir` (see [`run_in`]).
pub fn output_in<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S], timeout: Duration, dir: &std::path::Path) -> Option<String> {
    trimmed_stdout(run_in(program, args, timeout, dir)?)
}

fn trimmed_stdout(outcome: Outcome) -> Option<String> {
    if !outcome.success() {
        return None;
    }
    let text = outcome.stdout.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn shell(script: &str) -> (&'static str, Vec<String>) {
        ("cmd", vec!["/C".into(), script.into()])
    }
    #[cfg(not(windows))]
    fn shell(script: &str) -> (&'static str, Vec<String>) {
        ("sh", vec!["-c".into(), script.into()])
    }

    #[test]
    fn a_finished_child_gives_its_output_and_status() {
        let (p, a) = shell("echo hello");
        let o = run(p, &a, Duration::from_secs(10)).unwrap();
        assert!(o.success());
        assert_eq!(o.stdout.trim(), "hello");
        assert!(!o.timed_out);
        assert_eq!(output(p, &a, Duration::from_secs(10)).as_deref(), Some("hello"));
    }

    #[test]
    fn a_failing_child_has_no_output_value() {
        let (p, a) = shell("exit 3");
        let o = run(p, &a, Duration::from_secs(10)).unwrap();
        assert_eq!(o.status, Some(3));
        assert!(!o.success());
        assert_eq!(output(p, &a, Duration::from_secs(10)), None);
    }

    #[test]
    fn a_program_that_does_not_exist_is_not_started() {
        assert!(run("definitely-not-a-program-wp", &["x"], Duration::from_secs(1)).is_none());
    }

    #[test]
    fn a_wedged_child_is_killed_at_the_deadline() {
        #[cfg(windows)]
        let (p, a) = shell("ping -n 20 127.0.0.1 >nul");
        #[cfg(not(windows))]
        let (p, a) = shell("sleep 20");
        let started = Instant::now();
        let o = run(p, &a, Duration::from_millis(300)).unwrap();
        assert!(o.timed_out);
        assert_eq!(o.status, None);
        assert!(started.elapsed() < Duration::from_secs(8), "the deadline must not be waited past: {:?}", started.elapsed());
        assert_eq!(output(p, &a, Duration::from_millis(100)), None);
    }

    #[test]
    fn a_lot_of_output_does_not_stall_the_child() {
        #[cfg(windows)]
        let (p, a) = shell("for /L %i in (1,1,3000) do @echo line %i of some output that is long enough to fill a pipe");
        #[cfg(not(windows))]
        let (p, a) = shell("i=0; while [ $i -lt 3000 ]; do echo line $i of some output that is long enough to fill a pipe; i=$((i+1)); done");
        let o = run(p, &a, Duration::from_secs(20)).unwrap();
        assert!(o.success());
        assert!(o.stdout.lines().count() >= 3000);
    }
}
