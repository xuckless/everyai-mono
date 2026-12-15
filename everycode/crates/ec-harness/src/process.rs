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
use std::time::Duration;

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

    pub fn try_wait(&mut self) -> Option<Result<ExitStatus, String>> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => Some(Ok(status)),
            Ok(None) => None,
            Err(e) => Some(Err(e.to_string())),
        }
    }

    /// Kill the child (if still running) and reap it.
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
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
}
