//! Start-screen banner: hand-drawn block-letter EVERYCODE, gradient purple
//! by column, with a blue `in <repo> · <branch>` line under it.

use crate::theme::{Rgb, Theme};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

/// One letter per row-slice; each inner row is padded to the letter width.
/// Heavy 5x6 strokes (two cells thick, one-cell counters) so glyphs read as
/// solid blocks rather than thin outlines with black stripes inside.
const WIDE: &[&[&str]] = &[
    &["█████", "██   ", "███  ", "██   ", "██   ", "█████"], // E
    &["██ ██", "██ ██", "██ ██", " ███ ", "  ██ ", "  ██ "], // V
    &["█████", "██   ", "███  ", "██   ", "██   ", "█████"], // E
    &["████ ", "██ ██", "██ ██", "████ ", "██ █ ", "██  █"], // R
    &["██ ██", "██ ██", " ███ ", "  ██ ", "  ██ ", "  ██ "], // Y
    &[" ████", "██   ", "██   ", "██   ", "██   ", " ████"], // C
    &[" ███ ", "██ ██", "██ ██", "██ ██", "██ ██", " ███ "], // O
    &["███  ", "██ ██", "██ ██", "██ ██", "██ ██", "███  "], // D
    &["█████", "██   ", "███  ", "██   ", "██   ", "█████"], // E
];

const COMPACT: &[&[&str]] = &[
    &["███", "██ ", "███"],
    &["█ █", "█ █", " █ "],
    &["███", "██ ", "███"],
    &["██ ", "███", "█ █"],
    &["█ █", " █ ", " █ "],
    &["███", "█  ", "███"],
    &["███", "█ █", "███"],
    &["██ ", "█ █", "██ "],
    &["███", "██ ", "███"],
];

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * t).round() as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * t).round() as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * t).round() as u8,
    )
}

fn art_lines(letters: &[&[&str]], theme: &Theme) -> Vec<Line<'static>> {
    let rows = letters.first().map_or(0, |l| l.len());
    let total: usize =
        letters.iter().map(|l| l[0].chars().count()).sum::<usize>() + letters.len() - 1;
    (0..rows)
        .map(|r| {
            let mut spans = Vec::new();
            for (li, letter) in letters.iter().enumerate() {
                if li > 0 {
                    spans.push(Span::styled(" ", theme.purple()));
                }
                for (ci, ch) in letter[r].chars().enumerate() {
                    let col = letters[..li]
                        .iter()
                        .map(|l| l[0].chars().count() + 1)
                        .sum::<usize>()
                        + ci;
                    let t = if total > 1 {
                        col as f32 / (total - 1) as f32
                    } else {
                        0.0
                    };
                    let style = Style::new()
                        .fg(theme.c(mix((167, 139, 250), (124, 58, 237), t)))
                        .bg(theme.c(theme.bg));
                    spans.push(Span::styled(ch.to_string(), style));
                }
            }
            Line::from(spans)
        })
        .collect()
}

/// Banner lines for a terminal `width` wide: wide art at >=72, compact art
/// at >=32, else a plain purple wordmark. Always ends with the blue repo line
/// (omitted when repo is empty and width < 32 plain fallback keeps just the wordmark + repo line too).
pub fn banner_lines(width: u16, repo: &str, branch: &str, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = if width >= 72 {
        art_lines(WIDE, theme)
    } else if width >= 32 {
        art_lines(COMPACT, theme)
    } else {
        vec![Line::from(Span::styled("everycode", theme.purple()))]
    };
    if !repo.is_empty() {
        let text = if branch.is_empty() {
            format!("in {repo}")
        } else {
            format!("in {repo} · {branch}")
        };
        lines.push(Line::from(Span::styled(text, theme.blue())));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn wide_has_blocks_and_gradient_and_blue_repo() {
        let t = Theme::new(true);
        let lines = banner_lines(100, "everyai-mono", "main", &t);
        let text: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains('█'), "{text}");
        assert!(text.contains("in everyai-mono · main"), "{text}");
        // 6 art rows + repo line; every filled cell is a solid block (no
        // other glyphs/stripes inside the letters, spaces only separate).
        assert_eq!(lines.len(), 7, "{text}");
        for line in &lines[..6] {
            let row: String = line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_string();
            assert!(
                row.chars().all(|c| c == '█' || c == ' '),
                "non-block char in wide art row: {row:?}"
            );
        }
        let has_purple = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.style.fg == Some(Color::Rgb(167, 139, 250)));
        assert!(has_purple);
        let has_deep = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.style.fg == Some(Color::Rgb(124, 58, 237)));
        assert!(has_deep, "gradient does not reach deep purple");
        let blue_repo = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .any(|s| s.style.fg == Some(Color::Rgb(96, 165, 250)));
        assert!(blue_repo);
    }

    #[test]
    fn narrow_fallbacks_are_shorter() {
        let t = Theme::new(true);
        let wide = banner_lines(120, "r", "b", &t);
        let compact = banner_lines(40, "r", "b", &t);
        let plain = banner_lines(20, "r", "b", &t);
        assert!(compact.len() < wide.len());
        assert!(plain.len() <= compact.len());
        assert!(plain[0].spans[0].content.contains("everycode"));
    }
}
