//! Read-only code viewer (secondary split pane; editing shells out).

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::io;
use std::path::Path;

pub const MAX_LINES: usize = 4000;

/// Read up to `cap` lines; a file with NUL bytes yields one "(binary …)" line.
pub fn read_lines(path: &Path, cap: usize) -> io::Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    if bytes.contains(&0) {
        return Ok(vec!["(binary file)".to_string()]);
    }
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .take(cap)
        .map(str::to_string)
        .collect())
}

pub fn render(frame: &mut Frame, area: Rect, path: &Path, theme: &Theme) {
    match read_lines(path, MAX_LINES) {
        Ok(lines) => {
            let width = lines.len().to_string().len();
            let shown: Vec<Line<'static>> = lines
                .into_iter()
                .take(area.height as usize)
                .enumerate()
                .map(|(i, l)| {
                    Line::from(vec![
                        Span::styled(format!("{:>width$} ", i + 1), theme.dim()),
                        Span::styled(l, theme.fg()),
                    ])
                })
                .collect();
            frame.render_widget(Paragraph::new(shown), area);
        }
        Err(e) => {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!("{}: {e}", path.display()),
                    theme.red(),
                )),
                area,
            );
        }
    }
}
