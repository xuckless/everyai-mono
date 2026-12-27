//! Nothing outlives everycode, however it ends. The agent here starts the
//! programs that are hardest to find and hardest to end.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// `$1` is a folder; each program in it runs under its own path. All are deaf to
/// every signal that can be ignored.
const AGENT: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
trap '' TERM HUP INT QUIT
./deaf child &
setsid ./deaf session &
(setsid nohup ./deaf orphan >/dev/null 2>&1 &)
(setsid env -i PATH="$PATH" ./deaf bare >/dev/null 2>&1 &)
./deaf breeder &
sleep 0.6
touch ready
[ -e finish ] && exit 0
exec ./deaf agent
"#;
const DEAF: &str = r#"#!/bin/sh
trap '' TERM HUP INT QUIT PIPE USR1 USR2 ALRM TSTP TTIN TTOU
while :; do
    [ "$1" = breeder ] && (setsid ./deaf young & )
    [ "$1" = young ] && { sleep 5; exit; }
    sleep 0.05
done
"#;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        for pid in running(&self.0) {
            kill("-KILL", pid);
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn dir(name: &str) -> Dir {
    let dir = std::env::temp_dir().join(format!("ec-closure-{}-{name}", std::process::id()));
    fs::create_dir_all(dir.join("home")).unwrap();
    for (file, text) in [("agent", AGENT), ("deaf", DEAF)] {
        fs::write(dir.join(file), text).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(dir.join(file), mode).unwrap();
    }
    Dir(dir)
}

fn kill(signal: &str, pid: u32) {
    let _ = ec_proc::command("kill")
        .args([signal, &pid.to_string()])
        .stderr(Stdio::null())
        .status();
}

/// Every process working in `dir`, zombies aside, that isn't everycode.
fn running(dir: &Path) -> Vec<u32> {
    let dir = fs::canonicalize(dir).unwrap();
    let all = fs::read_dir("/proc").unwrap().flatten();
    all.filter(|e| fs::read_link(e.path().join("cwd")).is_ok_and(|cwd| cwd == dir))
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

fn everycode(dir: &Path) -> Child {
    // Not marked by this test, so that it stands on its own.
    ec_proc::command(env!("CARGO_BIN_EXE_everycode"))
        .env_remove("EVERYCODE_RUN")
        .args(["run", "-H", "acp", "--no-sync", "--binary"])
        .arg(dir.join("agent"))
        .arg("hi")
        .env("HOME", dir.join("home"))
        .current_dir(dir.join("home"))
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn nothing_left(dir: &Path, name: &str) {
    let start = Instant::now();
    while !running(dir).is_empty() {
        let left: Vec<String> = running(dir)
            .iter()
            .filter_map(|pid| fs::read_to_string(format!("/proc/{pid}/cmdline")).ok())
            .map(|c| c.replace('\0', " "))
            .collect();
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{name}: {left:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // And nothing comes back.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        running(dir),
        Vec::<u32>::new(),
        "{name}: something came back"
    );
}

#[test]
fn nothing_outlives_everycode() {
    for signal in ["-KILL", "-ABRT", "-TERM", "-HUP", "-INT", "finish"] {
        let dir = dir(signal);
        if signal == "finish" {
            fs::write(dir.0.join("finish"), "").unwrap();
        }
        let mut child = everycode(&dir.0);
        until("the agent starts", || dir.0.join("ready").exists());
        if signal != "finish" {
            assert!(running(&dir.0).len() > 5, "{signal}: the programs run");
            kill(signal, child.id());
        }
        child.wait().unwrap();
        nothing_left(&dir.0, signal);
    }
}

/// Killed together with its watcher: the next everycode cleans up.
#[test]
fn the_next_start_ends_what_a_double_kill_left() {
    let dir = dir("double");
    let mut child = everycode(&dir.0);
    until("the agent starts", || dir.0.join("ready").exists());
    let children = fs::read_to_string(format!("/proc/{0}/task/{0}/children", child.id())).unwrap();
    let watcher = children.split_whitespace().find(|pid| {
        fs::read_to_string(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.contains("__watch"))
    });
    kill("-KILL", watcher.expect("a watcher").parse().unwrap());
    kill("-KILL", child.id());
    child.wait().unwrap();
    assert!(!running(&dir.0).is_empty(), "nobody has cleaned up yet");
    let next = tempfile_run(&dir.0);
    assert!(next, "the next one runs");
    // What cleared its environment has no mark, and its parent is gone.
    until("marked programs still run", || {
        running(&dir.0).iter().all(|pid| {
            let env = fs::read_to_string(format!("/proc/{pid}/environ")).unwrap_or_default();
            !env.contains("EVERYCODE_RUN")
        })
    });
}

fn tempfile_run(dir: &Path) -> bool {
    ec_proc::command(env!("CARGO_BIN_EXE_everycode"))
        .env_remove("EVERYCODE_RUN")
        .args(["sessions"])
        .env("HOME", dir.join("home"))
        .current_dir("/")
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
