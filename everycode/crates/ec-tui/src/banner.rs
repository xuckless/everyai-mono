//! Start-screen banner: sleek half-block geometric EVERYCODE typography with
//! a cohesive violet -> indigo -> ice-blue brand gradient, plus a repo/branch
//! subtitle line underneath.

use crate::text::{Row, sanitize};
use crate::theme::{Rgb, Theme};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// 4-row half-block geometric wordmark (crisp proportions, beveled counters).
const WIDE: &[&[&str]] = &[
    &["█▀▀▀", "█▀▀ ", "█   ", "▀▀▀▀"], // E
    &["█  █", "█  █", "▀▄▀ ", " ▀  "], // V
    &["█▀▀▀", "█▀▀ ", "█   ", "▀▀▀▀"], // E
    &["█▀▀▄", "█▄▄▀", "█ ▀▄", "▀  ▀"], // R
    &["█  █", "▀▄▄▀", " ██ ", " ▀▀ "], // Y
    &["▄▀▀▀", "█   ", "█   ", " ▀▀▀"], // C
    &["▄▀▀▄", "█  █", "█  █", " ▀▀ "], // O
    &["█▀▀▄", "█  █", "█  █", "▀▀▀ "], // D
    &["█▀▀▀", "█▀▀ ", "█   ", "▀▀▀▀"], // E
];

const COMPACT: &[&[&str]] = &[
    &["█▀▀", "█▀ ", "▀▀▀"],
    &["█ █", "▀▄▀", " ▀ "],
    &["█▀▀", "█▀ ", "▀▀▀"],
    &["█▀▄", "█▀▄", "▀ ▀"],
    &["█ █", " █ ", " ▀ "],
    &["▄▀▀", "█  ", " ▀▀"],
    &["▄▀▄", "█ █", " ▀ "],
    &["█▀▄", "█ █", "▀▀ "],
    &["█▀▀", "█▀ ", "▀▀▀"],
];

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * t).round() as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * t).round() as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * t).round() as u8,
    )
}

/// Three-stop brand gradient: electric violet -> deep indigo -> ice blue.
fn brand_gradient(t: f32, theme: &Theme) -> Rgb {
    if t < 0.55 {
        mix(theme.purple, theme.brand_deep, t / 0.55)
    } else {
        mix(theme.brand_deep, theme.blue, (t - 0.55) / 0.45)
    }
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
                    spans.push(Span::styled(" ", Style::new().bg(theme.c(theme.bg))));
                }
                let prefix: usize = letters[..li].iter().map(|l| l[0].chars().count() + 1).sum();
                for (ci, ch) in letter[r].chars().enumerate() {
                    let col = prefix + ci;
                    let t = if total > 1 {
                        col as f32 / (total - 1) as f32
                    } else {
                        0.0
                    };
                    let style = Style::new()
                        .fg(theme.c(brand_gradient(t, theme)))
                        .bg(theme.c(theme.bg));
                    spans.push(Span::styled(ch.to_string(), style));
                }
            }
            Line::from(spans)
        })
        .collect()
}

/// Banner lines for a terminal `width` wide: wide art at >=54, compact art
/// at >=35, else a plain bold brand wordmark. Always ends with the blue
/// repo/branch line when `repo` is non-empty.
pub fn banner_lines(width: u16, repo: &str, branch: &str, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = if width >= 54 {
        art_lines(WIDE, theme)
    } else if width >= 35 {
        art_lines(COMPACT, theme)
    } else {
        vec![Line::from(Span::styled(
            "everycode",
            theme.purple().add_modifier(Modifier::BOLD),
        ))]
    };
    if !repo.is_empty() {
        let mut spans = vec![
            Span::styled("in ", theme.dim()),
            Span::styled(sanitize(repo), theme.blue().add_modifier(Modifier::BOLD)),
        ];
        if !branch.is_empty() {
            spans.push(Span::styled(" · ", theme.dim()));
            spans.push(Span::styled(sanitize(branch), theme.cyan()));
        }
        lines.push(Line::from(spans));
    }
    lines
        .into_iter()
        .map(|line| {
            let mut row = Row::new(line.spans);
            row.cut(width.into());
            row.line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn wide_has_geometric_blocks_gradient_and_repo() {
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
        assert_eq!(lines.len(), 5, "{text}");
        let has_purple = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.style.fg == Some(Color::Rgb(t.purple.0, t.purple.1, t.purple.2)));
        assert!(has_purple);
        let has_blue = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .any(|s| s.style.fg == Some(Color::Rgb(t.blue.0, t.blue.1, t.blue.2)));
        assert!(has_blue);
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
        for width in 0..60 {
            for line in banner_lines(width, "a-long-repository-name", "feature/日本", &t) {
                assert!(line.width() <= width.into(), "{width}: {line:?}");
            }
        }
    }
}
