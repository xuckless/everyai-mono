//! Read-only `git diff` pane. Rows are classified by a table on the prefix.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::path::Path;
use std::process::Command;

pub const MAX_ROWS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Add,
    Del,
    Hunk,
    Header,
    Ctx,
}

/// Classify one diff line by prefix (header lines first: `+++`/`---` are not add/del).
pub fn classify(line: &str) -> DiffKind {
    const TABLE: &[(&str, DiffKind)] = &[
        ("diff --git ", DiffKind::Header),
        ("index ", DiffKind::Header),
        ("---", DiffKind::Header),
        ("+++", DiffKind::Header),
        ("@@ ", DiffKind::Hunk),
        ("+", DiffKind::Add),
        ("-", DiffKind::Del),
    ];
    for (prefix, kind) in TABLE {
        if line.starts_with(prefix) {
            return *kind;
        }
    }
    DiffKind::Ctx
}

/// `git diff HEAD`, falling back to plain `git diff`; "" when neither runs.
pub fn git_diff(cwd: &Path) -> String {
    for args in [&["diff", "HEAD"][..], &["diff"][..]] {
        if let Ok(out) = Command::new("git").args(args).current_dir(cwd).output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout).into_owned();
        }
    }
    String::new()
}

/// (kind, text) rows, capped at [`MAX_ROWS`].
pub fn diff_rows(text: &str) -> Vec<(DiffKind, String)> {
    text.lines()
        .take(MAX_ROWS)
        .map(|l| (classify(l), l.to_string()))
        .collect()
}

pub fn render(frame: &mut Frame, area: Rect, cwd: &Path, theme: &Theme) {
    let text = git_diff(cwd);
    let rows = diff_rows(&text);
    if rows.is_empty() {
        frame.render_widget(Paragraph::new(Span::styled("(no diff)", theme.dim())), area);
        return;
    }
    let shown: Vec<Line<'static>> = rows
        .into_iter()
        .take(area.height as usize)
        .map(|(kind, l)| {
            let style = match kind {
                DiffKind::Add => theme.green(),
                DiffKind::Del => theme.red(),
                DiffKind::Hunk => theme.purple(),
                DiffKind::Header => theme.blue(),
                DiffKind::Ctx => theme.fg(),
            };
            Line::from(Span::styled(l, style))
        })
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_table() {
        for (line, want) in [
            ("diff --git a/x b/x", DiffKind::Header),
            ("index abc1234..def5678", DiffKind::Header),
            ("--- a/x.rs", DiffKind::Header),
            ("+++ b/x.rs", DiffKind::Header),
            ("@@ -1,2 +1,3 @@ fn main", DiffKind::Hunk),
            ("+let x = 1;", DiffKind::Add),
            ("-let y = 2;", DiffKind::Del),
            (" let z = 3;", DiffKind::Ctx),
            ("", DiffKind::Ctx),
            ("\\ No newline at end of file", DiffKind::Ctx),
        ] {
            assert_eq!(classify(line), want, "{line:?}");
        }
    }

    #[test]
    fn rows_cap_and_order() {
        let big = "+x\n".repeat(MAX_ROWS + 500);
        let rows = diff_rows(&big);
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(rows.iter().all(|(k, _)| *k == DiffKind::Add));
    }
}
