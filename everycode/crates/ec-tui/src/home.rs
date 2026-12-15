//! OpenCode home screen (new-tab flow): banner, context badge, composer,
//! quick-selector chips, recent sessions.
//!
//! Everything lives in one centered column (max [`COLUMN_MAX_WIDTH`]):
//! banner, blank, badge, blank, composer (3), blank, chips, blank,
//! `Recent` header, then one row per recent session. [`layout`] is the
//! single source of those rects — mouse hit-testing in `app.rs` must use
//! it so clicks land on the pixels drawn here.

use crate::banner::banner_lines;
use crate::theme::Theme;
use ec_context::SessionSummary;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use std::collections::HashSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Widest the home column ever gets; narrower terminals use the full width.
pub const COLUMN_MAX_WIDTH: u16 = 76;
/// Most recent rows drawn under the header.
pub const RECENT_MAX: usize = 8;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub struct HomeView<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub links_synced: usize,
    /// e.g. `claude · sonnet · high · ask`
    pub chips: &'a str,
    pub recent: &'a [SessionSummary],
    pub selected: usize,
    pub composer: &'a str,
}

/// Pure rect math for the home column. `recent_shown` rows are requested;
/// only rows whose y falls inside `area` are returned (shrink from the
/// bottom). The composer rect is the full column width at its slot:
/// banner, 1 blank, badge, 1 blank, composer.
pub fn layout(area: Rect, banner_h: u16, recent_shown: usize) -> HomeLayout {
    let col_w = area.width.min(COLUMN_MAX_WIDTH);
    let x = area.x.saturating_add((area.width - col_w) / 2);
    let composer_y = area.y.saturating_add(banner_h).saturating_add(3);
    let composer = Rect {
        x,
        y: composer_y,
        width: col_w,
        height: 3,
    };
    // composer (3) + blank + chips + blank + header = first row at +7.
    let first_row = composer_y.saturating_add(7);
    let bottom = area.y.saturating_add(area.height);
    let recent_rows = (0..recent_shown)
        .map(|i| Rect {
            x,
            y: first_row.saturating_add(i.min(u16::MAX as usize) as u16),
            width: col_w,
            height: 1,
        })
        .take_while(|r| r.y < bottom)
        .collect();
    HomeLayout {
        composer,
        recent_rows,
    }
}

pub struct HomeLayout {
    pub composer: Rect,
    pub recent_rows: Vec<Rect>,
}

pub fn render(frame: &mut Frame, area: Rect, theme: &Theme, view: &HomeView) {
    let banner = banner_lines(area.width, view.repo, view.branch, theme);
    let banner_h = banner.len() as u16;

    // Dedupe by title, first (newest) wins, then cap.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut shown: Vec<&SessionSummary> = Vec::new();
    for s in view.recent {
        if seen.insert(s.title.as_str()) {
            shown.push(s);
            if shown.len() == RECENT_MAX {
                break;
            }
        }
    }

    let lay = layout(area, banner_h, shown.len());
    let col = Rect {
        x: lay.composer.x,
        y: area.y,
        width: lay.composer.width,
        height: area.height,
    };
    let slot = |y: u16, h: u16| Rect {
        x: col.x,
        y,
        width: col.width,
        height: h,
    };
    let visible = |r: Rect| {
        let i = r.intersection(area);
        (i.width > 0 && i.height > 0).then_some(i)
    };

    if let Some(r) = visible(slot(area.y, banner_h)) {
        frame.render_widget(Paragraph::new(banner).alignment(Alignment::Center), r);
    }
    if let Some(r) = visible(slot(area.y.saturating_add(banner_h).saturating_add(1), 1)) {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("context · {} links synced", view.links_synced),
                theme.dim(),
            )))
            .alignment(Alignment::Center),
            r,
        );
    }
    if let Some(r) = visible(lay.composer) {
        frame.render_widget(
            Paragraph::new(format!("{}▏", view.composer)).block(
                Block::new()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.purple())
                    .title(Line::from(Span::styled(
                        " message · /commands · @file ",
                        theme.purple().add_modifier(Modifier::DIM),
                    ))),
            ),
            r,
        );
    }
    if let Some(r) = visible(slot(lay.composer.y.saturating_add(4), 1)) {
        frame.render_widget(
            Paragraph::new(Span::styled(view.chips.to_string(), theme.dim())),
            r,
        );
    }
    if let Some(r) = visible(slot(lay.composer.y.saturating_add(6), 1)) {
        frame.render_widget(Paragraph::new(Span::styled("Recent", theme.dim())), r);
    }

    let col_w = lay.composer.width as usize;
    let sel_style = theme.fg().bg(theme.c(theme.bg_sel));
    for ((i, s), row) in shown.iter().enumerate().zip(&lay.recent_rows) {
        let date = s.timestamp.as_deref().map_or_else(String::new, |ts| {
            let parsed = (|| {
                if ts.as_bytes().get(4) != Some(&b'-') || ts.as_bytes().get(7) != Some(&b'-') {
                    return None;
                }
                let month: u32 = ts.get(5..7)?.parse().ok()?;
                let day: u32 = ts.get(8..10)?.parse().ok()?;
                if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                    return None;
                }
                Some(format!("{} {}", MONTHS[(month - 1) as usize], day))
            })();
            parsed.unwrap_or_else(|| ts.chars().take(10).collect())
        });
        let meta = if date.is_empty() {
            s.harness.as_str().to_string()
        } else {
            format!("{} · {date}", s.harness.as_str())
        };
        let meta_w = meta.width();
        let selected = i == view.selected;
        let marker = if selected { "▸ " } else { "  " };
        // Title gets whatever the marker + one gap + meta leave behind.
        let avail = col_w.saturating_sub(2 + meta_w + 1);
        let title: String = if s.title.width() <= avail {
            s.title.clone()
        } else if avail == 0 {
            String::new()
        } else if avail == 1 {
            "…".to_string()
        } else {
            let mut out = String::new();
            let mut w = 0usize;
            for ch in s.title.chars() {
                let cw = if ch == '\n' || ch == '\r' {
                    1
                } else {
                    UnicodeWidthChar::width(ch).unwrap_or(0)
                };
                if w + cw > avail - 1 {
                    break;
                }
                out.push(if ch == '\n' || ch == '\r' { ' ' } else { ch });
                w += cw;
            }
            out.push('…');
            out
        };
        let pad = col_w.saturating_sub(2 + title.width() + meta_w);
        let title_style = if selected { sel_style } else { theme.fg() };
        let meta_style = if selected { sel_style } else { theme.dim() };
        let pad_style = if selected {
            sel_style
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{marker}{title}"), title_style),
                Span::styled(" ".repeat(pad), pad_style),
                Span::styled(meta, meta_style),
            ])),
            *row,
        );
    }
    if shown.is_empty() {
        let row = slot(lay.composer.y.saturating_add(7), 1);
        if let Some(r) = visible(row) {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "No recent sessions yet — ask something to begin.",
                    theme.dim(),
                )),
                r,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ec_context::HarnessId;
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    fn summary(title: &str, ts: Option<&str>) -> SessionSummary {
        SessionSummary {
            harness: HarnessId::Claude,
            session_id: title.to_string(),
            repo: None,
            timestamp: ts.map(str::to_string),
            title: title.to_string(),
            recent_turns: Vec::new(),
            path: std::path::PathBuf::new(),
        }
    }

    fn render_text(area: Rect, view: &HomeView) -> (String, Vec<ratatui::buffer::Cell>) {
        let theme = Theme::new(true);
        let backend = TestBackend::new(area.width, area.height);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render(f, area, &theme, view)).unwrap();
        let buf = term.backend().buffer().clone();
        (
            buf.content().iter().map(|c| c.symbol()).collect(),
            buf.content().to_vec(),
        )
    }

    #[test]
    fn layout_centers_column_and_shrinks_rows() {
        let area = Rect {
            x: 10,
            y: 5,
            width: 100,
            height: 30,
        };
        let lay = layout(area, 7, 3);
        // Column 76 wide centered: x = 10 + (100-76)/2 = 22; composer under
        // banner(7) + blank + badge + blank, rows start 7 below composer top.
        assert_eq!(
            lay.composer,
            Rect {
                x: 22,
                y: 15,
                width: 76,
                height: 3
            }
        );
        assert_eq!(lay.recent_rows.len(), 3);
        assert_eq!(lay.recent_rows[0].y, 22);
        assert_eq!(lay.recent_rows[0].x, 22);
        assert_eq!(lay.recent_rows[2].y, 24);

        // Narrow area: column is the full width.
        let narrow = layout(
            Rect {
                x: 3,
                y: 0,
                width: 30,
                height: 30,
            },
            4,
            1,
        );
        assert_eq!(narrow.composer.x, 3);
        assert_eq!(narrow.composer.width, 30);
        assert_eq!(narrow.composer.y, 7);

        // Short area: first row would be at y=17, bottom at 19 -> 2 rows fit.
        let short = layout(
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 19,
            },
            7,
            8,
        );
        assert_eq!(short.recent_rows.len(), 2);
        assert_eq!(short.recent_rows[1].y, 18);

        // Zero height: nothing fits.
        assert!(layout(Rect::default(), 7, 8).recent_rows.is_empty());
    }

    #[test]
    fn render_dedupes_title_shortens_date_and_highlights_selected() {
        let recent = vec![
            summary("Fix the parser", Some("2026-12-15T10:30:00Z")),
            summary("Fix the parser", Some("2026-12-14T09:00:00Z")),
            summary("Add tests", Some("2026-01-05T08:00:00Z")),
            summary("Undated", None),
        ];
        let view = HomeView {
            repo: "everyai-mono",
            branch: "main",
            links_synced: 3,
            chips: "claude · default · medium · ask",
            recent: &recent,
            selected: 1,
            composer: "",
        };
        let (text, cells) = render_text(
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 40,
            },
            &view,
        );
        // Duplicate title drawn once; ISO date shortened; meta present.
        assert_eq!(text.matches("Fix the parser").count(), 1, "{text}");
        assert!(text.contains("Dec 15"), "{text}");
        assert!(text.contains("Jan 5"), "{text}");
        assert!(!text.contains("2026-12-15"), "{text}");
        assert!(text.contains("claude · Dec 15"), "{text}");
        assert!(text.contains("▸ Add tests"), "{text}");
        assert!(text.contains("Recent"), "{text}");
        assert!(text.contains("links synced"), "{text}");
        // Selected row carries the bg_sel background.
        let sel_bg = Color::Rgb(55, 48, 90);
        assert!(
            cells.iter().any(|c| c.bg == sel_bg && c.symbol() == "A"),
            "selected row bg missing"
        );
    }

    #[test]
    fn render_empty_recent_shows_placeholder() {
        let view = HomeView {
            repo: "everyai-mono",
            branch: "main",
            links_synced: 0,
            chips: "",
            recent: &[],
            selected: 0,
            composer: "",
        };
        let (text, _) = render_text(
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 40,
            },
            &view,
        );
        assert!(
            text.contains("No recent sessions yet — ask something to begin."),
            "{text}"
        );
    }

    #[test]
    fn render_truncates_long_title_with_ellipsis() {
        let long = "x".repeat(200);
        let recent = vec![summary(&long, Some("2026-12-15T10:30:00Z"))];
        let view = HomeView {
            repo: "r",
            branch: "b",
            links_synced: 0,
            chips: "",
            recent: &recent,
            selected: 0,
            composer: "",
        };
        let (text, _) = render_text(
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 40,
            },
            &view,
        );
        assert!(text.contains('…'), "{text}");
        assert!(text.contains("claude · Dec 15"), "{text}");
        assert!(!text.contains(&"x".repeat(80)), "title overflowed column");
    }
}
