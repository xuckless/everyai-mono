//! Every process everycode starts, and its end.
//!
//! Nothing everycode started may outlive it, nor anything those programs
//! started. Two things make a process ours: it carries our mark in its
//! environment, which children inherit, or it was seen under one that is ours.
//! Between them they find programs that detach, change session or clear their
//! environment.
//!
//! [`Guard`] runs a second everycode that watches the first. It holds one end of
//! a pipe, so it learns of the end however that comes, a crash and `kill -9`
//! included, and then ends all that is left.

#[cfg(not(unix))]
compile_error!("everycode runs on Linux and macOS");

use rustix::process::{Pid, Signal, kill_process};
use std::collections::HashMap;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Marks, separated by commas: one for each everycode around the process, and
/// one with `#n` for the [`Part`] it belongs to.
const MARKS: &str = "EVERYCODE_RUN";
/// The hidden argument that makes everycode the watcher.
pub const WATCH: &str = "__watch";
/// How often the watcher looks for new processes.
const LOOK: Duration = Duration::from_millis(250);
/// Between asking and killing, once everycode is gone.
const GRACE: Duration = Duration::from_secs(1);
/// How long everycode waits for the killing. The watcher goes on after that:
/// a process stuck in the kernel dies when the kernel lets go of it.
const KILLING: Duration = Duration::from_secs(10);

/// A process, told apart from a later one with the same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Id {
    pid: u32,
    start: u64,
}

struct Proc {
    id: Id,
    parent: u32,
}

impl Id {
    fn mark(self) -> String {
        format!("{}.{}", self.pid, self.start)
    }

    fn parse(mark: &str) -> Option<Self> {
        let (pid, start) = mark.split('#').next()?.split_once('.')?;
        Some(Self {
            pid: pid.parse().ok()?,
            start: start.parse().ok()?,
        })
    }
}

fn own() -> Id {
    static OWN: OnceLock<Id> = OnceLock::new();
    *OWN.get_or_init(|| {
        let pid = std::process::id();
        system::processes()
            .into_iter()
            .map(|p| p.id)
            .find(|id| id.pid == pid)
            .unwrap_or(Id { pid, start: 0 })
    })
}

fn marked(program: &str, own_marks: &str) -> Command {
    let outer = std::env::var(MARKS).unwrap_or_default();
    let sep = if outer.is_empty() { "" } else { "," };
    #[allow(clippy::disallowed_methods)] // The one place.
    let mut cmd = Command::new(program);
    cmd.env(MARKS, format!("{outer}{sep}{own_marks}"));
    cmd
}

/// The only way to make a command here: whatever it starts ends with us.
pub fn command(program: &str) -> Command {
    marked(program, &own().mark())
}

/// A program that can be ended on its own, with all it started.
pub struct Part {
    mark: String,
}

impl Part {
    pub fn command(program: &str) -> (Self, Command) {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let run = own().mark();
        let mark = format!("{run}#{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let cmd = marked(program, &format!("{run},{mark}"));
        (Self { mark }, cmd)
    }

    /// Ask the program itself, give all of it `grace` to go, then kill what is
    /// left. Returns when nothing is.
    pub fn end(&self, child: &mut Child, grace: Duration) {
        let mut family = Family::new(self.mark.clone(), child.id());
        let mut left = family.alive();
        if !grace.is_zero() {
            // The group: a wrapper script doesn't pass signals on.
            let group = Pid::from_child(child);
            let _ = rustix::process::kill_process_group(group, Signal::Term);
            let deadline = Instant::now() + grace;
            while !left.is_empty() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
                let _ = child.try_wait();
                left = family.alive();
            }
        }
        family.kill(Some(KILLING));
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The processes that are ours, by mark or by descent, remembered across looks:
/// one whose parent has gone is still ours.
struct Family {
    mark: String,
    /// Everything under it is ours, whatever its environment.
    root: u32,
    /// Whether the root itself is ours to end.
    with_root: bool,
    known: HashMap<Id, bool>,
}

impl Family {
    fn new(mark: String, root: u32) -> Self {
        Self {
            mark,
            root,
            with_root: true,
            known: HashMap::new(),
        }
    }

    fn alive(&mut self) -> Vec<Id> {
        let all = system::processes();
        let spared =
            |id: &Id| id.pid == std::process::id() || (!self.with_root && id.pid == self.root);
        let mut ours: HashMap<u32, bool> = HashMap::new();
        for p in &all {
            let known = match self.known.get(&p.id) {
                Some(known) => *known,
                // One that is just starting can't say yet: ask again next time.
                None => system::marks(p.id.pid).is_some_and(|marks| {
                    let marked = marks.split(',').any(|m| belongs(m, &self.mark));
                    self.known.insert(p.id, marked);
                    marked
                }),
            };
            ours.insert(p.id.pid, known || p.id.pid == self.root);
        }
        // Parents may come after their children in the table.
        loop {
            let mut more = false;
            for p in &all {
                if !ours[&p.id.pid] && ours.get(&p.parent) == Some(&true) {
                    ours.insert(p.id.pid, true);
                    more = true;
                }
            }
            if !more {
                break;
            }
        }
        self.known.retain(|id, _| ours.contains_key(&id.pid));
        let mut alive = Vec::new();
        for p in all.iter().filter(|p| ours[&p.id.pid]) {
            if !spared(&p.id) {
                self.known.insert(p.id, true);
                alive.push(p.id);
            }
        }
        alive
    }

    /// Kill all of it, again and again, until two looks in a row find nothing.
    /// Each round freezes everything first: neither signal can be caught or
    /// ignored, and what is frozen can't start more in the meantime.
    fn kill(&mut self, limit: Option<Duration>) {
        let start = Instant::now();
        let mut empty = 0;
        while empty < 2 && limit.is_none_or(|l| start.elapsed() < l) {
            let mut left = self.alive();
            empty = if left.is_empty() { empty + 1 } else { 0 };
            let mut frozen = 0;
            while left.len() > frozen {
                frozen = left.len();
                signal(&left, Signal::Stop);
                left = self.alive();
            }
            signal(&left, Signal::Kill);
            // Often at first, then without keeping the processor busy.
            let pause = start.elapsed().as_millis() / 10;
            thread::sleep(Duration::from_millis(pause.clamp(10, 1000) as u64));
        }
    }
}

/// Whether a process with mark `m` is part of `of`.
fn belongs(m: &str, of: &str) -> bool {
    m.strip_prefix(of)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('#'))
}

fn signal(to: &[Id], signal: Signal) {
    for id in to {
        if let Some(pid) = i32::try_from(id.pid).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, signal);
        }
    }
}

/// Ends everything when dropped, or when this process dies.
pub struct Guard {
    watcher: Child,
    pipe: Option<ChildStdin>,
}

impl Guard {
    pub fn start() -> io::Result<Self> {
        let own = own();
        system::adopt_orphans();
        #[allow(clippy::disallowed_methods)] // Unmarked: it must not end itself.
        let mut watcher = Command::new(std::env::current_exe()?)
            .args([WATCH, &own.mark()])
            .current_dir("/")
            // Out of reach of what the terminal sends to our group.
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            pipe: watcher.stdin.take(),
            watcher,
        })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.pipe = None;
        let deadline = Instant::now() + GRACE + KILLING;
        while matches!(self.watcher.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The watcher: follow the everycode with this mark, and end what it leaves.
pub fn watch(mark: &str) {
    let Some(main) = Id::parse(mark) else {
        return;
    };
    let ignored = Arc::default();
    for s in [
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ] {
        let _ = signal_hook::flag::register(s, Arc::clone(&ignored));
    }
    let (tx, over) = channel::<()>();
    thread::spawn(move || {
        let _ = io::stdin().read_to_end(&mut Vec::new());
        drop(tx);
    });
    thread::spawn(sweep);
    let mut family = Family::new(mark.to_owned(), main.pid);
    family.with_root = false;
    loop {
        let left = family.alive();
        if over.recv_timeout(LOOK) == Err(RecvTimeoutError::Disconnected) {
            signal(&left, Signal::Term);
            break;
        }
    }
    let deadline = Instant::now() + GRACE;
    while !family.alive().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    family.kill(None);
}

/// End what an everycode left that was killed together with its watcher.
fn sweep() {
    let all = system::processes();
    let lives = |id: Id| all.iter().any(|p| p.id == id);
    let mut dead: Vec<Id> = all
        .iter()
        .filter(|p| system::same_numbers(p.id.pid))
        .filter_map(|p| system::marks(p.id.pid))
        .flat_map(|marks| marks.split(',').filter_map(Id::parse).collect::<Vec<_>>())
        .filter(|id| !lives(*id))
        .collect();
    dead.sort_by_key(|id| (id.pid, id.start));
    dead.dedup();
    for id in dead {
        // No root: its number may be another program's by now.
        Family::new(id.mark(), 0).kill(None);
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Id, MARKS, Pid, Proc};
    use std::fs;
    use std::io::ErrorKind;

    /// A program whose parent ends becomes our child instead of init's, so that
    /// detaching doesn't hide it. Those that end stay zombies until we do:
    /// reaping them here could take the exit status of a child someone waits for.
    pub fn adopt_orphans() {
        let _ = rustix::process::set_child_subreaper(Pid::from_raw(1));
    }

    /// Whether process numbers mean the same to `pid` as to us. In a container
    /// they don't.
    pub fn same_numbers(pid: u32) -> bool {
        let space = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/pid")).ok();
        space(&pid.to_string()).is_some_and(|s| Some(s) == space("self"))
    }

    /// Every process that hasn't ended (zombies have).
    pub fn processes() -> Vec<Proc> {
        let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|e| {
                let pid = e.file_name().to_str()?.parse().ok()?;
                let stat = fs::read_to_string(e.path().join("stat")).ok()?;
                // The name in brackets may hold anything, brackets included.
                let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
                let ended = matches!(*fields.first()?, "Z" | "X");
                (!ended).then_some(Proc {
                    id: Id {
                        pid,
                        start: fields.get(19)?.parse().ok()?,
                    },
                    parent: fields.get(1)?.parse().ok()?,
                })
            })
            .collect()
    }

    /// The marks of a process, empty when it has none. `None` while it starts a
    /// program: its environment can't be read then.
    pub fn marks(pid: u32) -> Option<String> {
        let env = match fs::read(format!("/proc/{pid}/environ")) {
            // Another user's.
            Err(e) if e.kind() == ErrorKind::PermissionDenied => return Some(String::new()),
            env => env.ok().filter(|e| !e.is_empty())?,
        };
        let var = env
            .split(|b| *b == 0)
            .find_map(|v| v.strip_prefix(MARKS.as_bytes())?.strip_prefix(b"="));
        Some(String::from_utf8_lossy(var.unwrap_or_default()).into_owned())
    }
}

#[cfg(not(target_os = "linux"))]
mod system {
    use super::{Id, MARKS, Proc};
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::process::Stdio;

    /// Only Linux can.
    pub const fn adopt_orphans() {}

    pub const fn same_numbers(_pid: u32) -> bool {
        true
    }

    fn ps(args: &[&str]) -> String {
        #[allow(clippy::disallowed_methods)] // Short, and used to find ourselves.
        let out = super::Command::new("/bin/ps")
            .args(args)
            // Start times are compared as text, also between everycodes.
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        out.map_or_else(
            |_| String::new(),
            |o| String::from_utf8_lossy(&o.stdout).into_owned(),
        )
    }

    /// Every process that hasn't ended (zombies have).
    pub fn processes() -> Vec<Proc> {
        ps(&["-A", "-o", "pid=,ppid=,stat=,lstart="])
            .lines()
            .filter_map(|line| {
                let mut cols = line.split_whitespace();
                let pid = cols.next()?.parse().ok()?;
                let parent = cols.next()?.parse().ok()?;
                let ended = cols.next()?.starts_with('Z');
                let mut start = DefaultHasher::new();
                cols.for_each(|c| c.hash(&mut start));
                (!ended).then_some(Proc {
                    id: Id {
                        pid,
                        start: start.finish(),
                    },
                    parent,
                })
            })
            .collect()
    }

    pub fn marks(pid: u32) -> Option<String> {
        let all = ps(&["-Eww", "-o", "command=", "-p", &pid.to_string()]);
        let var = all
            .split_whitespace()
            .find_map(|v| v.strip_prefix(MARKS)?.strip_prefix('='));
        (!all.is_empty()).then(|| var.unwrap_or_default().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_tell_runs_and_parts_apart() {
        for (mark, of, want) in [
            ("12.5", "12.5", true),
            ("12.5#3", "12.5", true),
            ("12.5#3", "12.5#3", true),
            ("12.5#31", "12.5#3", false),
            ("12.55", "12.5", false),
            ("12.5", "12.5#3", false),
        ] {
            assert_eq!(belongs(mark, of), want, "{mark} in {of}");
        }
        let id = Id { pid: 12, start: 5 };
        assert_eq!(Id::parse("12.5#3"), Some(id));
        assert_eq!(Id::parse(&id.mark()), Some(id));
        assert_eq!(Id::parse("x"), None);
    }
}
