//! The built binary, with an empty environment and a temporary home.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A home, a project and a PATH of its own.
struct World(PathBuf);

impl World {
    fn new() -> World {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("everycode-cli-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home", "project/.git", "bin"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        World(fs::canonicalize(root).unwrap())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = ec_proc::command(env!("CARGO_BIN_EXE_everycode"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("PATH", self.0.join("bin"))
            .current_dir(self.0.join("project"))
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        read(self.command(args).output().unwrap())
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// A Claude Code transcript of this project.
    fn session(&self, id: &str, prompt: &str) {
        let project = self.0.join("project");
        let slug = ec_context::project_slug(&project);
        let line = serde_json::json!({
            "type": "user",
            "sessionId": id,
            "cwd": project,
            "message": {"role": "user", "content": prompt},
        });
        self.write(
            &format!("home/.claude/projects/{slug}/{id}.jsonl"),
            &format!("{line}\n"),
        );
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read(output: Output) -> (i32, String, String) {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        output.status.code().unwrap(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn exit_codes_and_messages() {
    let world = World::new();
    for (args, code, out, err) in [
        (&["--version"][..], 0, "everycode 0.1.0", ""),
        (&["--help"], 0, "Commands:", ""),
        (&["sync", "--help"], 0, "--dry-run", ""),
        (&["--frob"], 2, "", "unknown flag --frob"),
        (&["sesions"], 2, "", "did you mean `sessions`?"),
        (&["run"], 2, "", "nothing to run"),
        (&[], 2, "", "needs a terminal"),
        (&["handoff"], 2, "", "which session?"),
        (&["handoff", "nope"], 1, "", "no session `nope`"),
        (&["-C", "/no/such", "sync"], 2, "", "no such folder"),
        (&["sessions"], 0, "", "No sessions found"),
    ] {
        let (got, stdout, stderr) = world.run(args);
        assert_eq!(got, code, "{args:?}: {stderr}");
        assert!(
            stdout.contains(out) && stderr.contains(err),
            "{args:?}: {stdout}{stderr}"
        );
    }
    let (code, _, err) = read(
        world
            .command(&["doctor"])
            .env_remove("HOME")
            .output()
            .unwrap(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("HOME is not set"), "{err}");
}

#[test]
fn sessions_and_handoff() {
    let world = World::new();
    world.session("11111111-aaaa", "fix the\u{1b}[31m login bug");

    let (code, out, _) = world.run(&["recall", "login"]);
    assert_eq!(code, 0);
    let row: Vec<&str> = out.split("  ").collect();
    assert_eq!(row[..3], ["now", "claude", "project"], "{out}");
    assert!(
        out.ends_with("11111111-aaaa\n") && !out.contains('\u{1b}'),
        "{out:?}"
    );

    let (_, out, _) = world.run(&["sessions", "--json"]);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(value["session_id"], "11111111-aaaa");

    let (code, out, err) = world.run(&["handoff", "11111111-aaaa"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("# Handoff from Claude Code") && out.contains("login bug"),
        "{out}"
    );
}

#[test]
fn a_closed_pipe_ends_quietly() {
    let world = World::new();
    for n in 0..400 {
        world.session(&format!("session-{n:04}"), &"a long prompt ".repeat(40));
    }
    let mut child = world
        .command(&["sessions", "-n", "400", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(first.starts_with('{'), "{first}");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn sync_says_what_it_does() {
    let world = World::new();
    world.write("project/AGENTS.md", "rules\n");
    let link: &Path = &world.0.join("project/CLAUDE.md");

    let (code, out, _) = world.run(&["sync", "--dry-run"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("would link  ") && out.contains("nothing was changed"),
        "{out}"
    );
    assert!(!link.exists());

    let (_, out, _) = world.run(&["sync"]);
    assert!(out.contains("linked  ") && link.is_symlink(), "{out}");
    let (_, out, _) = world.run(&["sync"]);
    assert!(
        out.contains("already linked") && !out.contains("->"),
        "{out}"
    );
}

#[test]
fn doctor_reports_versions_and_how_to_install() {
    let world = World::new();
    for (name, script) in [
        ("claude", "#!/bin/sh\necho '9.9.9 (fake)'\n"),
        // Never answers: the check gives up on it.
        ("codex", "#!/bin/sh\nexec /bin/sleep 30\n"),
    ] {
        let path = world.write(&format!("bin/{name}"), script);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let started = std::time::Instant::now();
    let (code, out, _) = world.run(&["status"]);
    assert_eq!(code, 0);
    assert!(started.elapsed().as_secs() < 15);
    for part in [
        "9.9.9 (fake)",
        "no version",
        "npm install -g opencode-ai",
        "Links",
        "~/.everycode",
        "editor",
    ] {
        assert!(out.contains(part), "{part}: {out}");
    }
}
