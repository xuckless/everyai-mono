//! Shell out to an external editor (`skink`, `$EVERYCODE_EDITOR`, `$EDITOR`,
//! else `vi`) to edit a file or draft a prompt. Pattern ported from
//! skink-ui handoff (MIT/Apache-2.0): leave the alternate screen, run the
//! editor, re-enter.
//!
//! Resolution returns an argv *prefix* (program + its own flags), never a
//! shell string: `"code --wait"` execs `code` with `--wait` as an argument.
//! Env values are split on whitespace (`split_whitespace`); there is no
//! quoting support, so paths containing spaces cannot be given there.

use ratatui::{Terminal, backend::Backend};
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(name).is_file()))
}

/// Does `prog` (first token) exist: as a file when it contains `/`,
/// otherwise via `lookup` (PATH search in production).
fn program_exists(prog: &str, lookup: &impl Fn(&str) -> bool) -> bool {
    if prog.contains('/') {
        Path::new(prog).is_file()
    } else {
        lookup(prog)
    }
}

/// Resolve an argv prefix from explicit env candidates, then `skink` on
/// PATH, then `vi`. An env candidate whose program does not exist falls
/// through to the next; `vi` is returned unchecked as the last resort
/// (the caller turns a missing `vi` into an error).
fn resolve_from(envs: &[Option<&str>], path_lookup: impl Fn(&str) -> bool) -> Vec<String> {
    for env in envs.iter().flatten() {
        let tokens: Vec<String> = env.split_whitespace().map(str::to_string).collect();
        if let Some(first) = tokens.first()
            && program_exists(first, &path_lookup)
        {
            return tokens;
        }
    }
    if path_lookup("skink") {
        return vec!["skink".to_string()];
    }
    vec!["vi".to_string()]
}

/// Single-env-candidate resolution (see [`resolve_from`]): the env value
/// split on whitespace when its program exists, else `skink` on PATH,
/// else `vi`.
pub fn resolve(env_editor: Option<&str>, path_lookup: impl Fn(&str) -> bool) -> Vec<String> {
    resolve_from(&[env_editor], path_lookup)
}

/// Production resolution: `$EVERYCODE_EDITOR`, else `$EDITOR`, else
/// `skink` on PATH, else `vi`; error when even `vi` is missing.
fn editor_argv() -> io::Result<Vec<String>> {
    let everycode_editor = std::env::var("EVERYCODE_EDITOR").ok();
    let editor = std::env::var("EDITOR").ok();
    let argv = resolve_from(&[everycode_editor.as_deref(), editor.as_deref()], on_path);
    let first = argv.first().map(String::as_str).unwrap_or_default();
    if !program_exists(first, &on_path) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no editor found (last resort {first:?} is not installed)"),
        ));
    }
    Ok(argv)
}

/// Legacy shape kept for compatibility: `(joined argv prefix, is_skink)`.
/// Prefer building the real argv via [`argv_for`]-style prefix handling.
pub fn editor_program() -> (String, bool) {
    let argv = resolve_from(
        &[
            std::env::var("EVERYCODE_EDITOR").ok().as_deref(),
            std::env::var("EDITOR").ok().as_deref(),
        ],
        on_path,
    );
    let is_skink = argv
        .first()
        .is_some_and(|first| editor_kind(first) == EditorKind::Skink);
    (argv.join(" "), is_skink)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorKind {
    Skink,
    VsCodeFamily,
    /// vi-family default: `+line path` (also correct for emacs/nano).
    Other,
}

/// Kind by the program's file name (directories stripped), matched by
/// substring: `skink` → `path:line`; VS Code family → `--goto path:line`;
/// anything else → `+line path`.
fn editor_kind(program: &str) -> EditorKind {
    let base = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    if base.contains("skink") {
        EditorKind::Skink
    } else if ["code-insiders", "codium", "cursor", "windsurf", "code"]
        .iter()
        .any(|kind| base.contains(kind))
    {
        EditorKind::VsCodeFamily
    } else {
        EditorKind::Other
    }
}

/// Append the file (and line, when given) argument(s) for `prefix`'s kind.
fn argv_for_prefix(prefix: &[String], path: &Path, line: Option<u32>) -> Vec<String> {
    let mut argv: Vec<String> = prefix.to_vec();
    match argv
        .first()
        .map(|p| editor_kind(p))
        .unwrap_or(EditorKind::Other)
    {
        EditorKind::Skink => match line {
            Some(n) => argv.push(format!("{}:{n}", path.display())),
            None => argv.push(path.display().to_string()),
        },
        EditorKind::VsCodeFamily => {
            if let Some(n) = line {
                argv.push("--goto".to_string());
                argv.push(format!("{}:{n}", path.display()));
            } else {
                argv.push(path.display().to_string());
            }
        }
        EditorKind::Other => {
            if let Some(n) = line {
                argv.push(format!("+{n}"));
            }
            argv.push(path.display().to_string());
        }
    }
    argv
}

/// Full argv for `program` (split on whitespace: no quoting support),
/// `path`, and optional `line`, by editor kind (see [`editor_kind`]).
pub fn argv_for(program: &str, path: &Path, line: Option<u32>) -> Vec<String> {
    let prefix: Vec<String> = program.split_whitespace().map(str::to_string).collect();
    argv_for_prefix(&prefix, path, line)
}

fn run_editor(path: &Path, line: Option<u32>) -> io::Result<()> {
    let argv = argv_for_prefix(&editor_argv()?, path, line);
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("empty editor argv"))?;
    let status = Command::new(prog).args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{prog} exited {status}")))
    }
}

/// Best-effort terminal restore after the editor ran: re-enable raw mode,
/// re-enter the alternate screen (with capture/paste), clear. Every step
/// is attempted even when an earlier one fails; the first failure wins.
fn restore<B>(term: &mut Terminal<B>) -> io::Result<()>
where
    B: Backend + Write,
{
    let mut first_err: Option<io::Error> = None;
    let mut step = |r: io::Result<()>| {
        if let Err(e) = r
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    };
    step(ratatui::crossterm::terminal::enable_raw_mode());
    step(ratatui::crossterm::execute!(
        term.backend_mut(),
        ratatui::crossterm::terminal::EnterAlternateScreen,
        ratatui::crossterm::event::EnableMouseCapture,
        ratatui::crossterm::event::EnableBracketedPaste
    ));
    step(term.clear());
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Suspend the TUI, run `f`, resume. The restore is always attempted
/// (even when `f` fails to spawn the editor); an editor failure is
/// reported as-is, a restore failure only when the editor succeeded.
/// Crossterm terminal only (the app's).
pub fn suspend_edit<B, F>(term: &mut Terminal<B>, f: F) -> io::Result<()>
where
    B: Backend + Write,
    F: FnOnce() -> io::Result<()>,
{
    ratatui::crossterm::terminal::disable_raw_mode()?;
    ratatui::crossterm::execute!(
        term.backend_mut(),
        ratatui::crossterm::terminal::LeaveAlternateScreen,
        ratatui::crossterm::event::DisableMouseCapture,
        ratatui::crossterm::event::DisableBracketedPaste
    )?;
    let _ = term.show_cursor();
    let result = f();
    let restored = restore(term);
    match result {
        Err(e) => Err(e),
        Ok(()) => restored,
    }
}

/// Edit `path` (at `line` when given) in the external editor, suspending the TUI.
pub fn edit_file<B>(path: &Path, line: Option<u32>, term: &mut Terminal<B>) -> io::Result<()>
where
    B: Backend + Write,
{
    let path = path.to_path_buf();
    suspend_edit(term, || run_editor(&path, line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_resolution_falls_back() {
        // With env cleared (best effort: tests share process env, so only
        // assert the shape, not the exact winner).
        let (prog, is_skink) = editor_program();
        assert!(!prog.is_empty());
        if prog == "skink" {
            assert!(is_skink);
        }
    }

    #[test]
    fn argv_splitting_table() {
        // Env string → argv prefix (split_whitespace, no quoting).
        let lookup = |name: &str| matches!(name, "code" | "vi" | "skink");
        assert_eq!(resolve(Some("code --wait"), lookup), ["code", "--wait"]);
        assert_eq!(
            resolve(Some("  code\t--wait  "), lookup),
            ["code", "--wait"]
        );
        assert_eq!(resolve(Some(""), lookup), ["skink"]);
        assert_eq!(resolve(None, lookup), ["skink"]);
    }

    #[test]
    fn missing_env_program_falls_through() {
        let only_vi = |name: &str| name == "vi";
        assert_eq!(resolve(Some("no-such-editor-xyz"), only_vi), ["vi"]);
        assert_eq!(resolve(Some("/no/such/editor --flag"), only_vi), ["vi"]);

        // $EDITOR is tried before auto-detected skink; an uninstalled
        // $EVERYCODE_EDITOR falls through to it.
        let nano_first = |name: &str| matches!(name, "nano" | "skink" | "vi");
        assert_eq!(
            resolve_from(&[Some("gone-editor"), Some("nano")], nano_first),
            ["nano"]
        );
    }

    #[test]
    fn line_arg_forms_by_kind() {
        let path = Path::new("src/main.rs");
        // skink: `path:line` as a single arg; bare path without a line.
        assert_eq!(argv_for("skink", path, Some(7)), ["skink", "src/main.rs:7"]);
        assert_eq!(argv_for("skink", path, None), ["skink", "src/main.rs"]);
        assert_eq!(
            argv_for("/usr/local/bin/skink", path, Some(7)),
            ["/usr/local/bin/skink", "src/main.rs:7"]
        );
        // VS Code family: `--goto path:line`.
        for prog in [
            "code",
            "code --wait",
            "/usr/bin/codium",
            "code-insiders",
            "cursor",
            "windsurf",
        ] {
            let argv = argv_for(prog, path, Some(7));
            assert_eq!(argv[argv.len() - 2], "--goto", "{prog}");
            assert_eq!(argv[argv.len() - 1], "src/main.rs:7", "{prog}");
        }
        assert_eq!(
            argv_for("code --wait", path, None),
            ["code", "--wait", "src/main.rs"]
        );
        // Known default (emacs) and vi-family: `+line path`.
        assert_eq!(
            argv_for("emacs", path, Some(7)),
            ["emacs", "+7", "src/main.rs"]
        );
        assert_eq!(argv_for("vi", path, Some(7)), ["vi", "+7", "src/main.rs"]);
        assert_eq!(
            argv_for("nano", path, Some(7)),
            ["nano", "+7", "src/main.rs"]
        );
        assert_eq!(argv_for("vi", path, None), ["vi", "src/main.rs"]);
    }
}
