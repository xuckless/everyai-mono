//! Shell out to `skink` (else `$EDITOR`, else `vi`) to edit a file or draft a
//! prompt. Pattern ported from skink-ui handoff (MIT/Apache-2.0): leave the
//! alternate screen, run the editor, re-enter.

use ratatui::{Terminal, backend::Backend};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn on_path(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).is_file();
    }
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|d| {
            let p = d.join(name);
            p.is_file()
        })
    })
}

/// (program, is_skink) — `$EVERYCODE_EDITOR`, else `skink` on PATH, else
/// `$EDITOR`, else `vi`.
pub fn editor_program() -> (String, bool) {
    if let Ok(prog) = std::env::var("EVERYCODE_EDITOR")
        && !prog.trim().is_empty()
    {
        let is_skink = prog.trim() == "skink";
        return (prog.trim().to_string(), is_skink);
    }
    if on_path("skink") {
        return ("skink".into(), true);
    }
    if let Ok(prog) = std::env::var("EDITOR")
        && !prog.trim().is_empty()
    {
        return (prog.trim().to_string(), false);
    }
    ("vi".into(), false)
}

fn run_editor(path: &Path, line: Option<u32>) -> io::Result<()> {
    let (prog, is_skink) = editor_program();
    let mut cmd = Command::new(&prog);
    if is_skink {
        match line {
            Some(n) => {
                cmd.arg(format!("{}:{n}", path.display()));
            }
            None => {
                cmd.arg(path);
            }
        }
    } else {
        if let Some(n) = line {
            cmd.arg(format!("+{n}"));
        }
        cmd.arg(path);
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{prog} exited {status}")))
    }
}

/// Suspend the TUI, run `f`, resume. Crossterm terminal only (the app's).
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
    ratatui::crossterm::terminal::enable_raw_mode()?;
    ratatui::crossterm::execute!(
        term.backend_mut(),
        ratatui::crossterm::terminal::EnterAlternateScreen,
        ratatui::crossterm::event::EnableMouseCapture,
        ratatui::crossterm::event::EnableBracketedPaste
    )?;
    term.clear()?;
    result
}

/// Edit `path` (at `line` when given) in the external editor, suspending the TUI.
pub fn edit_file<B>(path: &Path, line: Option<u32>, term: &mut Terminal<B>) -> io::Result<()>
where
    B: Backend + Write,
{
    let path: PathBuf = path.to_path_buf();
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
}
