//! Ratatui interface for `everycode` — a TUI in no way worse than a GUI.
//!
//! Patterns ported from skink-ui (MIT/Apache-2.0): tabs, top menu bar,
//! context-aware right-click menus, splits, fuzzy picker, theme, OSC-52
//! clipboard, editor shell-out. Layout follows OpenCode's home/session routes.

pub mod app;
pub mod banner;
pub mod clip;
pub mod code_view;
pub mod composer;
pub mod context_menu;
pub mod diff_view;
pub mod editor_exec;
pub mod home;
pub mod markdown;
pub mod menubar;
pub mod paste;
pub mod picker;
pub mod picture;
pub mod session_view;
pub mod splits;
pub mod tabs;
pub mod theme;

pub use app::{App, EditorRequest};
pub use clip::set as clip_set;

use ec_context::HarnessId;
use ec_harness::Effort;
use ratatui::crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct TuiConfig {
    pub cwd: PathBuf,
    pub harness: HarnessId,
    pub binary: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub mode: Option<String>,
    pub seed_prompt: Option<String>,
}

pub fn banner() -> &'static str {
    "everycode"
}

fn handle_editor<B>(term: &mut Terminal<B>, app: &mut App, req: EditorRequest)
where
    B: ratatui::backend::Backend + Write,
{
    match req {
        EditorRequest::Edit(path, line) => {
            if let Err(e) = editor_exec::edit_file(&path, line, term) {
                app.notice(format!("editor failed: {e}"));
            }
        }
        EditorRequest::Draft(path) => {
            if let Err(e) = editor_exec::edit_file(&path, None, term) {
                app.notice(format!("editor failed: {e}"));
            }
            app.reload_draft(&path);
        }
    }
}

/// Full TUI loop. Syncs context links non-destructively first (create-only,
/// adopt=false). Requires a real terminal on stdin and stdout.
pub fn run(cfg: TuiConfig) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "everycode TUI needs a terminal (use sync/status/recall instead)",
        ));
    }
    let links = app::sync_links(&cfg.cwd).unwrap_or(0);
    let mut app = App::new(cfg, links);

    ratatui::crossterm::terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        ratatui::crossterm::event::EnableMouseCapture,
        ratatui::crossterm::event::EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut term = Terminal::new(backend)?;

    let result = (|| -> io::Result<()> {
        loop {
            term.draw(|f| app.draw(f))?;
            app.drain_events();
            if app.quit {
                break;
            }
            if event::poll(Duration::from_millis(50))? {
                match event::read()? {
                    Event::Key(k)
                        if matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                    {
                        if let Some(req) = app.on_key(k) {
                            handle_editor(&mut term, &mut app, req);
                        }
                    }
                    Event::Mouse(m) => {
                        if let Some(req) = app.on_mouse(m) {
                            handle_editor(&mut term, &mut app, req);
                        }
                    }
                    Event::Paste(text) => app.on_paste(text),
                    _ => {}
                }
            }
        }
        Ok(())
    })();

    app.shutdown();
    let _ = ratatui::crossterm::terminal::disable_raw_mode();
    let _ = execute!(
        term.backend_mut(),
        LeaveAlternateScreen,
        ratatui::crossterm::event::DisableMouseCapture,
        ratatui::crossterm::event::DisableBracketedPaste
    );
    let _ = term.show_cursor();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn banner_word() {
        assert_eq!(banner(), "everycode");
    }

    #[test]
    fn home_render_smoke() {
        let cfg = TuiConfig {
            cwd: std::env::current_dir().unwrap(),
            harness: HarnessId::Claude,
            binary: None,
            model: None,
            effort: None,
            mode: None,
            seed_prompt: None,
        };
        let mut app = App::new(cfg, 3);
        let backend = TestBackend::new(100, 30);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("everyai-mono"), "repo line missing:\n{text}");
        assert!(text.contains("links synced"), "badge missing:\n{text}");
    }
}
