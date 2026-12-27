//! Run an external editor (`$EVERYCODE_EDITOR`, `$EDITOR`, else `skink`, else
//! `vi`) or a foreground command with the interface suspended. Pattern ported
//! from skink-ui handoff (MIT/Apache-2.0).
//!
//! Commands are argv, never a shell string. Env values are split like a shell
//! would, so quoted paths with spaces work.

use crate::{paste::tokens, terminal};
use ratatui::{Terminal, backend::Backend};
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

/// How an editor is told the line to open at.
#[derive(Clone, Copy)]
enum Line {
    /// `+N path`: vi, emacs, nano.
    Plus,
    /// `path:N`
    Colon,
    /// `--goto path:N`
    Goto,
}

/// Editors that differ from `+N path`, by file name: (name, line form, the flag
/// that makes it wait until the file is closed).
const EDITORS: &[(&str, Line, Option<&str>)] = &[
    ("skink", Line::Colon, None),
    ("hx", Line::Colon, None),
    ("helix", Line::Colon, None),
    ("zed", Line::Colon, Some("--wait")),
    ("subl", Line::Colon, Some("--wait")),
    ("code", Line::Goto, Some("--wait")),
    ("code-insiders", Line::Goto, Some("--wait")),
    ("codium", Line::Goto, Some("--wait")),
    ("cursor", Line::Goto, Some("--wait")),
    ("windsurf", Line::Goto, Some("--wait")),
];

/// The argv prefix (program and its flags) of the first candidate whose
/// program `exists`, else `skink` when it does, else `vi`.
pub fn resolve(envs: &[Option<&str>], exists: impl Fn(&str) -> bool) -> Vec<String> {
    envs.iter()
        .flatten()
        .map(|env| tokens(env))
        .find(|argv| argv.first().is_some_and(|p| exists(p)))
        .unwrap_or_else(|| vec![if exists("skink") { "skink" } else { "vi" }.to_string()])
}

/// The full argv that opens `path`, at `line` when given, and waits.
pub fn argv_for(prefix: &[String], path: &Path, line: Option<u32>) -> Vec<String> {
    let name = prefix
        .first()
        .and_then(|p| Path::new(p).file_stem())
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let (form, wait) = EDITORS
        .iter()
        .find(|e| e.0 == name)
        .map_or((Line::Plus, None), |e| (e.1, e.2));
    let mut argv = prefix.to_vec();
    if let Some(flag) = wait
        && !argv.iter().any(|a| a == flag || a == "-w")
    {
        argv.push(flag.to_string());
    }
    let path = path.display().to_string();
    match (line, form) {
        (None, _) => argv.push(path),
        (Some(n), Line::Plus) => argv.extend([format!("+{n}"), path]),
        (Some(n), Line::Colon) => argv.push(format!("{path}:{n}")),
        (Some(n), Line::Goto) => argv.extend(["--goto".to_string(), format!("{path}:{n}")]),
    }
    argv
}

fn exists(program: &str) -> bool {
    if program.contains('/') {
        Path::new(program).is_file()
    } else {
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(program).is_file()))
    }
}

/// The editor [`edit_file`] would start; `None` when none is installed.
pub fn editor() -> Option<String> {
    let prefix = chosen();
    prefix.first().filter(|p| exists(p))?;
    Some(prefix.join(" "))
}

fn chosen() -> Vec<String> {
    let ours = std::env::var("EVERYCODE_EDITOR").ok();
    let editor = std::env::var("EDITOR").ok();
    resolve(&[ours.as_deref(), editor.as_deref()], exists)
}

fn command(argv: &[String]) -> io::Result<Command> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("no command to run"))?;
    let mut command = ec_proc::command(program);
    command.args(args);
    Ok(command)
}

fn run(mut command: Command) -> io::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|e| io::Error::new(e.kind(), format!("could not start {program}: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program}: {status}")))
    }
}

/// Leave the interface, run `f`, come back. It comes back even when `f` or the
/// leaving fails; `f`'s error wins.
fn suspended<B: Backend + Write>(
    term: &mut Terminal<B>,
    f: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let result = terminal::leave(term.backend_mut()).and_then(|()| f());
    let back = terminal::enter(term.backend_mut()).and_then(|()| term.clear());
    result.and(back)
}

/// Edit `path` (at `line` when given) in the external editor.
pub fn edit_file<B: Backend + Write>(
    path: &Path,
    line: Option<u32>,
    term: &mut Terminal<B>,
) -> io::Result<()> {
    let command = command(&argv_for(&chosen(), path, line))?;
    suspended(term, || run(command))
}

/// Run a command in the foreground in `cwd`, then wait for Enter so its output
/// can be read.
pub fn run_in_terminal<B: Backend + Write>(
    argv: &[String],
    cwd: &Path,
    term: &mut Terminal<B>,
) -> io::Result<()> {
    let mut command = command(argv)?;
    command.current_dir(cwd);
    suspended(term, || {
        let result = run(command);
        let mut out = io::stdout();
        if let Err(e) = &result {
            writeln!(out, "\n{e}")?;
        }
        write!(out, "\nPress Enter to return to everycode")?;
        out.flush()?;
        io::stdin().read_line(&mut String::new())?;
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_order_and_quoting() {
        let there = |name: &str| ["code", "nano", "skink", "/my apps/ed"].contains(&name);
        for (envs, want) in [
            (vec![Some("code --wait")], vec!["code", "--wait"]),
            (vec![Some("  nano\t-w  ")], vec!["nano", "-w"]),
            (vec![Some("\"/my apps/ed\" -x")], vec!["/my apps/ed", "-x"]),
            (vec![Some("'/my apps/ed'")], vec!["/my apps/ed"]),
            (vec![Some("gone"), Some("nano")], vec!["nano"]),
            (vec![Some(""), None], vec!["skink"]),
        ] {
            assert_eq!(resolve(&envs, there), want, "{envs:?}");
        }
        assert_eq!(resolve(&[Some("gone")], |_| false), ["vi"]);
    }

    #[test]
    fn line_and_wait_forms() {
        for (prefix, line, want) in [
            ("vi", Some(7), "vi +7 a.rs"),
            ("emacs", Some(7), "emacs +7 a.rs"),
            ("vi", None, "vi a.rs"),
            ("/usr/bin/skink", Some(7), "/usr/bin/skink a.rs:7"),
            ("hx", Some(7), "hx a.rs:7"),
            ("code", Some(7), "code --wait --goto a.rs:7"),
            ("code -w", None, "code -w a.rs"),
            ("cursor --wait", None, "cursor --wait a.rs"),
            ("zed", Some(7), "zed --wait a.rs:7"),
            ("opencode-editor", Some(7), "opencode-editor +7 a.rs"),
        ] {
            let got = argv_for(&tokens(prefix), Path::new("a.rs"), line);
            assert_eq!(got.join(" "), want, "{prefix}");
        }
    }

    #[test]
    fn failures_name_the_program() {
        assert!(command(&[]).is_err());
        for argv in [vec!["/no/such/program"], vec!["false"]] {
            let argv: Vec<String> = argv.into_iter().map(String::from).collect();
            let error = run(command(&argv).unwrap()).unwrap_err().to_string();
            assert!(error.contains(&argv[0]), "{error}");
        }
    }
}
