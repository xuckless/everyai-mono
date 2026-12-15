//! Shared stdio pump for harness child processes.
//!
//! Pattern follows Skink's non-blocking poll seam (`skink-ai/src/local.rs`,
//! MIT/Apache-2.0, Copyright the Skink authors): child stdout/stderr are read
//! on helper threads into queues the caller drains with `poll_events` /
//! `try_drain`, so the TUI never blocks on a child.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const STDERR_RING_LEN: usize = 50;
const STDERR_LINE_MAX: usize = 500;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A spawned harness process with piped stdio.
pub struct Process {
    child: Option<Child>,
    stdin: Option<Mutex<ChildStdin>>,
    rx: Receiver<String>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
}

impl Process {
    /// Spawn `program args..` in `cwd`. When `session_env` is `Some`, the
    /// child sees `EVERYCODE_SESSION=<value>`.
    pub fn spawn(
        program: &str,
        args: &[&str],
        cwd: &Path,
        session_env: Option<&str>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(s) = session_env {
            cmd.env("EVERYCODE_SESSION", s);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn {program}: {e}"))?;

        let stdout = child.stdout.take().expect("stdout piped");
        let (tx, rx) = channel::<String>();
        thread::Builder::new()
            .name("ec-harness-stdout".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(l).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("stdout reader thread: {e}"))?;

        let stderr = child.stderr.take().expect("stderr piped");
        let ring = Arc::new(Mutex::new(VecDeque::<String>::new()));
        {
            let ring = Arc::clone(&ring);
            thread::Builder::new()
                .name("ec-harness-stderr".into())
                .spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines() {
                        let Ok(l) = line else { break };
                        let mut truncated: String = l.chars().take(STDERR_LINE_MAX).collect();
                        if truncated.len() < l.len() {
                            truncated.push('…');
                        }
                        let mut g = lock(&ring);
                        if g.len() >= STDERR_RING_LEN {
                            g.pop_front();
                        }
                        g.push_back(truncated);
                    }
                })
                .map_err(|e| format!("stderr reader thread: {e}"))?;
        }

        let stdin = child.stdin.take().map(Mutex::new);
        Ok(Self {
            child: Some(child),
            stdin,
            rx,
            stderr_ring: ring,
        })
    }

    /// Write one line (newline appended) to the child's stdin.
    pub fn write_line(&self, line: &str) -> Result<(), String> {
        let stdin = self.stdin.as_ref().ok_or("child stdin closed")?;
        let mut g = lock(stdin);
        g.write_all(line.as_bytes())
            .and_then(|()| g.write_all(b"\n"))
            .and_then(|()| g.flush())
            .map_err(|e| format!("write to child stdin: {e}"))
    }

    /// Non-blocking drain of the stdout lines queued so far.
    pub fn try_drain(&self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(l) = self.rx.try_recv() {
            out.push(l);
        }
        out
    }

    /// Last `max_chars` characters of captured child stderr (bounded tail).
    pub fn stderr_summary(&self, max_chars: usize) -> String {
        let joined: String = lock(&self.stderr_ring)
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let count = joined.chars().count();
        if count <= max_chars {
            joined
        } else {
            let tail: String = joined.chars().skip(count - max_chars).collect();
            format!("…{tail}")
        }
    }

    /// Drained lines, waiting up to `timeout` for at least the stream to
    /// close. Used by tests/smoke paths; the TUI loop uses `try_drain`.
    pub fn drain_blocking(&self, timeout: Duration) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            match self.rx.recv_timeout(timeout) {
                Ok(l) => out.push(l),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    out.extend(self.try_drain());
                    break;
                }
            }
        }
        out
    }

    /// Last stderr lines (oldest first), capped at [`STDERR_RING_LEN`].
    pub fn stderr_tail(&self) -> Vec<String> {
        lock(&self.stderr_ring).iter().cloned().collect()
    }

    /// OS pid of the child, if it has not been consumed by
    /// [`wait_status`](Self::wait_status) / [`kill`](Self::kill) yet.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    pub fn try_wait(&mut self) -> Option<Result<ExitStatus, String>> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => Some(Ok(status)),
            Ok(None) => None,
            Err(e) => Some(Err(e.to_string())),
        }
    }

    /// Gracefully terminate the child, then force-kill it if it does not
    /// exit within `grace`. (TODO §5.7 process reaper.)
    ///
    /// Contract for adapter `stop()` impls: call this instead of
    /// [`kill`](Self::kill) so a harness child (Codex app-server,
    /// bidirectional Claude, ACP agent, …) gets a chance to flush state
    /// and shut down cleanly — e.g. siblings use
    /// `terminate_graceful(Duration::from_millis(500))` on stop.
    ///
    /// - Unix: send `SIGINT` to the child pid (`/bin/kill -INT <pid>`,
    ///   std-only, no libc dep; spawn failure ignored), then poll
    ///   `try_wait` every 10 ms until the child exits or `grace` elapses.
    ///   On timeout escalate to `Child::kill` (SIGKILL) and reap.
    /// - Non-Unix: `Child::kill` + reap immediately; `grace` is unused.
    ///
    /// Idempotent: safe to call twice, after the child already exited, or
    /// with no child. An already-exited child is never signalled (its pid
    /// may have been reused). The child is left in place with its exit
    /// status cached by std, so [`try_wait`](Self::try_wait) /
    /// [`wait_status`](Self::wait_status) still report it afterwards;
    /// stdin is closed.
    pub fn terminate_graceful(&mut self, grace: Duration) {
        #[cfg(not(unix))]
        let _ = grace;
        if self.child.is_none() {
            self.stdin = None;
            return;
        }
        // Already exited (and reaped by try_wait): never signal its pid.
        let already_exited = match self.child.as_mut().expect("child checked").try_wait() {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(_) => false,
        };
        if already_exited {
            self.stdin = None;
            return;
        }

        #[cfg(unix)]
        {
            let pid = self.pid().expect("child checked");
            let _ = Command::new("/bin/kill")
                .args(["-INT", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let start = Instant::now();
            loop {
                match self.child.as_mut().expect("child checked").try_wait() {
                    Ok(Some(_)) => {
                        self.stdin = None;
                        return;
                    }
                    Ok(None) if start.elapsed() < grace => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    // Grace elapsed, or try_wait failed: escalate below.
                    _ => break,
                }
            }
        }

        // Escalation (and the only path on non-Unix): SIGKILL via
        // Child::kill, then reap in place so the status stays cached.
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stdin = None;
    }

    /// Kill the child (if still running) and reap it.
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Don't signal a pid std has already reaped (it may be reused).
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.stdin = None;
    }

    /// Wait for exit, returning its status.
    pub fn wait_status(&mut self) -> Option<Result<ExitStatus, String>> {
        let mut child = self.child.take()?;
        let r = child.wait().map_err(|e| e.to_string());
        Some(r)
    }
}

impl Drop for Process {
    /// Kill + reap any still-running child, so dropping an adapter (or
    /// `Process` itself) without an explicit stop cannot leak a zombie
    /// or orphan. No-op when the child already exited/was consumed.
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_missing_binary_is_error() {
        match Process::spawn("everycode-no-such-binary-xyz", &[], Path::new("."), None) {
            Err(err) => assert!(err.contains("spawn"), "{err}"),
            Ok(_) => panic!("missing binary must not spawn"),
        }
    }

    #[cfg(unix)]
    fn tmp_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "ec-harness-process-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[cfg(unix)]
    fn wait_until(mut pred: impl FnMut() -> bool, timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if pred() {
                return true;
            }
            if start.elapsed() >= timeout {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// `kill -0` succeeds for live processes and zombies alike, fails
    /// once reaped — a portable (macOS has no /proc) "pid is gone" check.
    #[cfg(unix)]
    fn pid_alive(pid: u32) -> bool {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    #[cfg(unix)]
    #[test]
    fn terminate_graceful_sigint_kills_sleep_before_grace() {
        let mut p = Process::spawn("sleep", &["30"], Path::new("."), None).expect("spawn sleep");
        let pid = p.pid().expect("pid");
        let start = Instant::now();
        p.terminate_graceful(Duration::from_secs(2));
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        assert!(!pid_alive(pid), "pid {pid} should be reaped");
        // sleep dies on SIGINT by default disposition.
        match p.try_wait() {
            Some(Ok(status)) => assert!(!status.success(), "status: {status}"),
            other => panic!("expected exited status, got {other:?}"),
        }
        // Idempotent: a second call (after exit) is a fast no-op and the
        // cached status is still reportable via wait_status.
        let start = Instant::now();
        p.terminate_graceful(Duration::from_millis(500));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(matches!(p.wait_status(), Some(Ok(_))));
    }

    #[cfg(unix)]
    #[test]
    fn terminate_graceful_sigint_runs_trap() {
        // `ready` is only touched after the trap is installed, so waiting
        // for it removes the spawn race. The trap exits 42: only SIGINT
        // (not the SIGKILL escalation) can produce that status + file.
        let int_file = tmp_path("int");
        let ready_file = tmp_path("ready");
        let script = format!(
            "trap \"touch {}; exit 42\" INT; touch {}; while true; do sleep 0.05; done",
            int_file.display(),
            ready_file.display()
        );
        let mut p = Process::spawn("sh", &["-c", &script], Path::new("."), None).expect("spawn sh");
        assert!(
            wait_until(|| ready_file.exists(), Duration::from_secs(2)),
            "trapper never became ready"
        );
        let pid = p.pid().expect("pid");
        let start = Instant::now();
        p.terminate_graceful(Duration::from_secs(2));
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        assert!(int_file.exists(), "SIGINT trap did not run");
        assert!(!pid_alive(pid));
        match p.try_wait() {
            Some(Ok(status)) => assert_eq!(status.code(), Some(42), "status: {status}"),
            other => panic!("expected exit 42, got {other:?}"),
        }
        let _ = std::fs::remove_file(&int_file);
        let _ = std::fs::remove_file(&ready_file);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_graceful_kills_sigint_ignoring_process_after_grace() {
        let ready_file = tmp_path("ign-ready");
        let script = format!(
            "trap '' INT; touch {}; while true; do sleep 0.05; done",
            ready_file.display()
        );
        let mut p = Process::spawn("sh", &["-c", &script], Path::new("."), None).expect("spawn sh");
        assert!(
            wait_until(|| ready_file.exists(), Duration::from_secs(2)),
            "ignoring process never became ready"
        );
        let pid = p.pid().expect("pid");
        let start = Instant::now();
        p.terminate_graceful(Duration::from_millis(300));
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(250),
            "killed too early ({elapsed:?}); grace not honoured"
        );
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        assert!(!pid_alive(pid));
        match p.try_wait() {
            // Killed by SIGKILL escalation: signalled, no exit code.
            Some(Ok(status)) => assert_eq!(status.code(), None, "status: {status}"),
            other => panic!("expected signalled exit, got {other:?}"),
        }
        let _ = std::fs::remove_file(&ready_file);
    }

    #[cfg(unix)]
    #[test]
    fn drop_kills_and_reaps_child() {
        let pid_file = tmp_path("drop-pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
        let p = Process::spawn("sh", &["-c", &script], Path::new("."), None).expect("spawn sh");
        let want = wait_until(
            || {
                std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .is_some()
            },
            Duration::from_secs(2),
        );
        assert!(want, "pid file never written");
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("read pid file")
            .trim()
            .parse()
            .expect("pid file contents");
        assert_eq!(p.pid(), Some(pid), "exec should keep the pid");
        assert!(pid_alive(pid));
        drop(p);
        assert!(
            wait_until(|| !pid_alive(pid), Duration::from_secs(2)),
            "pid {pid} still alive after drop"
        );
        let _ = std::fs::remove_file(&pid_file);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_graceful_after_exit_is_noop() {
        let mut p = Process::spawn("true", &[], Path::new("."), None).expect("spawn true");
        assert!(
            wait_until(
                || matches!(p.try_wait(), Some(Ok(_))),
                Duration::from_secs(2)
            ),
            "true never exited"
        );
        let start = Instant::now();
        p.terminate_graceful(Duration::from_secs(2));
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "signalled a dead pid?"
        );
        match p.wait_status() {
            Some(Ok(status)) => assert!(status.success(), "status: {status}"),
            other => panic!("expected cached success, got {other:?}"),
        }
    }
}
