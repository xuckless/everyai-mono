//! A harness child process: line-based stdio that never blocks the caller,
//! and an end that takes everything the child started with it.

use ec_proc::Part;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const NOTES_KEPT: usize = 20;
const NOTE_MAX_CHARS: usize = 500;
/// How long a dead child's pipes may stay open (a grandchild can hold them),
/// and how long a child may outlive its own closed stdout.
const LINGER: Duration = Duration::from_millis(500);

/// The last lines the child said outside its protocol, for error messages.
#[derive(Clone, Default)]
struct Notes(Arc<Mutex<VecDeque<String>>>);

impl Notes {
    fn push(&self, line: &str) {
        let line = strip_ansi(line.trim());
        if line.is_empty() {
            return;
        }
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() == NOTES_KEPT {
            kept.pop_front();
        }
        kept.push_back(line.chars().take(NOTE_MAX_CHARS).collect());
    }

    fn tail(&self) -> String {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let skip = kept.len().saturating_sub(4);
        kept.iter()
            .skip(skip)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Drop CSI escape sequences (colours), which harnesses put in their logs.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
        } else if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        }
    }
    out
}

/// Hand every line of `from` to `each`, whatever its length or encoding.
fn read_lines(from: impl Read, mut each: impl FnMut(String) -> bool) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    while matches!(from.read_until(b'\n', &mut line), Ok(n) if n > 0) {
        if !each(String::from_utf8_lossy(&line).trim_end().to_owned()) {
            return;
        }
        line.clear();
    }
}

pub struct Process {
    child: Child,
    part: Part,
    name: String,
    stdin: Option<Sender<String>>,
    lines: Receiver<String>,
    notes: Notes,
    stderr: JoinHandle<()>,
    /// First sign of the end: the child gone, or its stdout closed.
    ending: Option<Instant>,
    over: bool,
}

/// What came out of a [`Process`] since the last look.
#[derive(Default)]
pub struct Output {
    pub lines: Vec<String>,
    /// The process ended, and why. Comes once, after its last line.
    pub exit: Option<String>,
}

impl Process {
    /// Start `program` in `cwd` without the `drop_env` variables. The error
    /// says what to do about it.
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        drop_env: &[&str],
    ) -> Result<Self, String> {
        let name = Path::new(program)
            .file_name()
            .map_or(program.into(), |n| n.to_string_lossy().into_owned());
        if !cwd.is_dir() {
            return Err(format!("The folder {} doesn't exist.", cwd.display()));
        }
        let (part, mut cmd) = Part::command(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in drop_env {
            cmd.env_remove(var);
        }
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            ErrorKind::NotFound => format!("{program} isn't installed or not on PATH."),
            ErrorKind::PermissionDenied => format!("{program} isn't executable."),
            _ => format!("Couldn't start {program}: {e}"),
        })?;

        let (mut to_child, stdout, stderr) =
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(i), Some(o), Some(e)) => (i, o, e),
                _ => unreachable!("all three are piped above"),
            };
        let (stdin, outbox) = channel::<String>();
        thread::spawn(move || {
            for line in outbox {
                if to_child.write_all(line.as_bytes()).is_err() || to_child.flush().is_err() {
                    return;
                }
            }
        });
        let (tx, lines) = channel();
        thread::spawn(move || read_lines(stdout, |l| tx.send(l).is_ok()));
        let notes = Notes::default();
        let sink = notes.clone();
        let stderr = thread::spawn(move || {
            read_lines(stderr, |l| {
                sink.push(&l);
                true
            });
        });
        Ok(Self {
            child,
            part,
            name,
            stdin: Some(stdin),
            lines,
            notes,
            stderr,
            ending: None,
            over: false,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Queue one line for the child. A child that is gone is noticed by
    /// [`poll`](Self::poll), not here.
    pub fn write_line(&self, line: &str) {
        if let Some(stdin) = &self.stdin {
            let _ = stdin.send(format!("{line}\n"));
        }
    }

    /// Remember a stdout line that wasn't protocol, in case it explains the end.
    pub fn note(&self, line: &str) {
        self.notes.push(line);
    }

    pub fn poll(&mut self) -> Output {
        let mut out = Output::default();
        let closed = loop {
            match self.lines.try_recv() {
                Ok(line) => out.lines.push(line),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if self.over || !out.lines.is_empty() {
            return out;
        }
        let status = self.child.try_wait().ok().flatten();
        if !closed && status.is_none() {
            return out;
        }
        let since = *self.ending.get_or_insert_with(Instant::now);
        let settled = closed && status.is_some() && self.stderr.is_finished();
        if settled || since.elapsed() > LINGER {
            let what = match status {
                Some(status) => describe(status),
                None => "closed its output".into(),
            };
            let tail = self.notes.tail();
            let sep = if tail.is_empty() { "." } else { ": " };
            out.exit = Some(format!("{} {what}{sep}{tail}", self.name));
            self.terminate(Duration::ZERO);
        }
        out
    }

    /// End the child and everything it started: ask, wait up to `grace`,
    /// then kill what is left.
    pub fn terminate(&mut self, grace: Duration) {
        if self.over {
            return;
        }
        self.over = true;
        self.stdin = None;
        self.part.end(&mut self.child, grace);
    }

    /// [`terminate`](Self::terminate) without making the caller wait.
    pub fn retire(mut self) {
        thread::spawn(move || self.terminate(Duration::from_secs(1)));
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.terminate(Duration::from_millis(200));
    }
}

fn describe(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return format!("was killed (signal {signal})");
    }
    match status.code() {
        Some(0) | None => "stopped on its own".into(),
        Some(code) => format!("stopped with exit code {code}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Process {
        let args = ["-c".to_owned(), script.to_owned()];
        Process::spawn("sh", &args, Path::new("."), &[]).expect("sh")
    }

    fn until_exit(p: &mut Process) -> Output {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut all = Output::default();
        while all.exit.is_none() && Instant::now() < deadline {
            let now = p.poll();
            all.lines.extend(now.lines);
            all.exit = now.exit;
            thread::sleep(Duration::from_millis(5));
        }
        all
    }

    #[test]
    fn output_and_the_reason_it_ended() {
        let long = "x".repeat(3_000_000);
        for (name, script, lines, reason) in [
            ("clean end", "echo hi", vec!["hi"], "sh stopped on its own."),
            (
                "code and stderr",
                "printf '\\033[31mno key\\033[0m\\n' >&2; exit 3",
                vec![],
                "sh stopped with exit code 3: no key",
            ),
            ("signal", "kill -9 $$", vec![], "sh was killed (signal 9)."),
            (
                "invalid UTF-8 and a last line without a newline",
                "printf 'a\\377b\\nend'",
                vec!["a\u{fffd}b", "end"],
                "sh stopped on its own.",
            ),
            (
                "a grandchild keeps stdout open",
                "sleep 30 & echo hi",
                vec!["hi"],
                "sh stopped on its own.",
            ),
            (
                "a huge line",
                "head -c 3000000 /dev/zero | tr '\\0' x; echo",
                vec![&long],
                "sh stopped on its own.",
            ),
        ] {
            let out = until_exit(&mut sh(script));
            assert!(out.lines == lines, "{name}: {} lines", out.lines.len());
            assert_eq!(out.exit.as_deref(), Some(reason), "{name}");
        }
    }

    #[test]
    fn spawn_errors_say_what_to_do() {
        for (program, cwd, want) in [
            (
                "ec-no-such",
                ".",
                "ec-no-such isn't installed or not on PATH.",
            ),
            ("sh", "/ec/no", "The folder /ec/no doesn't exist."),
            ("/etc/passwd", ".", "/etc/passwd isn't executable."),
        ] {
            let got = Process::spawn(program, &[], Path::new(cwd), &[]).err();
            assert_eq!(got.as_deref(), Some(want));
        }
    }

    #[test]
    fn writing_never_blocks() {
        let p = sh("sleep 30");
        let line = "x".repeat(1 << 20);
        let start = Instant::now();
        for _ in 0..20 {
            p.write_line(&line);
        }
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
