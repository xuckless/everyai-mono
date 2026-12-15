//! OpenCode home screen (new-tab flow): banner, context badge, composer,
//! quick-selector chips, recent sessions.
//!
//! Everything lives in one centered column (max [`COLUMN_MAX_WIDTH`]):
//! banner, blank, badge, blank, composer (`composer_h` rows, variable),
//! blank, chips, blank, `Recent` header, then one row per recent session.
//! [`layout`] is the single source of those rects — mouse hit-testing in
//! `app.rs` must use it so clicks land on the pixels drawn here.

use crate::banner::banner_lines;
use crate::composer::Composer;
use crate::theme::Theme;
use ec_context::SessionSummary;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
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
    pub composer: &'a Composer,
}

/// Pure rect math for the home column. `recent_shown` rows are requested;
/// only rows whose y falls inside `area` are returned (shrink from the
/// bottom). The composer rect is the full column width at its slot:
/// banner, 1 blank, badge, 1 blank, composer. `composer_h` is the
/// composer's wanted height (see `Composer::height_for`); it is clamped
/// so banner + composer fit inside `area` when there is room at all (0
/// when the banner alone fills the area), so hit-testing with the same
/// arguments always matches the pixels drawn.
pub fn layout(area: Rect, banner_h: u16, composer_h: u16, recent_shown: usize) -> HomeLayout {
    let col_w = area.width.min(COLUMN_MAX_WIDTH);
    let x = area.x.saturating_add((area.width - col_w) / 2);
    let composer_y = area.y.saturating_add(banner_h).saturating_add(3);
    let room = area.height.saturating_sub(banner_h.saturating_add(3));
    let composer = Rect {
        x,
        y: composer_y,
        width: col_w,
        height: composer_h.min(room),
    };
    // composer + blank + chips + blank + header = first row at +4 below it.
    let first_row = composer_y.saturating_add(composer.height).saturating_add(4);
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

    // The composer height depends on the column width, which layout also
    // derives from area alone — compute it the same way here, then hand
    // both to layout (the single source of rects) which clamps to fit.
    let col_w = area.width.min(COLUMN_MAX_WIDTH);
    let composer_h = view.composer.height_for(col_w);
    let lay = layout(area, banner_h, composer_h, shown.len());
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
        view.composer
            .render(frame, r, theme, " message · /commands · @file ");
    }
    // Below the composer: blank, chips, blank, Recent header, first row.
    let below = lay.composer.y.saturating_add(lay.composer.height);
    if let Some(r) = visible(slot(below.saturating_add(1), 1)) {
        frame.render_widget(
            Paragraph::new(Span::styled(view.chips.to_string(), theme.dim())),
            r,
        );
    }
    if let Some(r) = visible(slot(below.saturating_add(3), 1)) {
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
        let row = slot(below.saturating_add(4), 1);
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
    use ratatui::{Terminal, backend::TestBackend};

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
        let lay = layout(area, 7, 3, 3);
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
            3,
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
            3,
            8,
        );
        assert_eq!(short.recent_rows.len(), 2);
        assert_eq!(short.recent_rows[1].y, 18);

        // Zero height: nothing fits.
        assert!(layout(Rect::default(), 7, 3, 8).recent_rows.is_empty());
    }

    #[test]
    fn render_dedupes_title_shortens_date_and_highlights_selected() {
        let recent = vec![
            summary("Fix the parser", Some("2026-12-15T10:30:00Z")),
            summary("Fix the parser", Some("2026-12-14T09:00:00Z")),
            summary("Add tests", Some("2026-01-05T08:00:00Z")),
            summary("Undated", None),
        ];
        let composer = Composer::new();
        let view = HomeView {
            repo: "everyai-mono",
            branch: "main",
            links_synced: 3,
            chips: "claude · default · medium · ask",
            recent: &recent,
            selected: 1,
            composer: &composer,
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
        let t = Theme::new(true);
        let sel_bg = t.c(t.bg_sel);
        assert!(
            cells.iter().any(|c| c.bg == sel_bg && c.symbol() == "A"),
            "selected row bg missing"
        );
    }

    #[test]
    fn render_empty_recent_shows_placeholder() {
        let composer = Composer::new();
        let view = HomeView {
            repo: "everyai-mono",
            branch: "main",
            links_synced: 0,
            chips: "",
            recent: &[],
            selected: 0,
            composer: &composer,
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
        let composer = Composer::new();
        let view = HomeView {
            repo: "r",
            branch: "b",
            links_synced: 0,
            chips: "",
            recent: &recent,
            selected: 0,
            composer: &composer,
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

    #[test]
    fn layout_tall_composer_shifts_rows_down() {
        let area = Rect {
            x: 10,
            y: 5,
            width: 100,
            height: 40,
        };
        // composer_h 6 (vs 3): same top, rows start 3 lower (15 + 6 + 4).
        let lay = layout(area, 7, 6, 2);
        assert_eq!(lay.composer.height, 6);
        assert_eq!(lay.composer.y, 15);
        assert_eq!(lay.recent_rows[0].y, 25);
        assert_eq!(lay.recent_rows[1].y, 26);
    }

    #[test]
    fn layout_clamps_composer_so_banner_and_composer_fit() {
        // Area height 12, banner 7 + 3 blanks = 10, so only 2 rows of
        // composer fit; no recent row can follow.
        let lay = layout(
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 12,
            },
            7,
            10,
            4,
        );
        assert_eq!(lay.composer.height, 2);
        assert!(lay.recent_rows.is_empty());
        // Banner alone fills the area: composer collapses to 0.
        let lay = layout(
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 9,
            },
            7,
            3,
            4,
        );
        assert_eq!(lay.composer.height, 0);
        assert!(lay.recent_rows.is_empty());
    }

    #[test]
    fn render_tall_multiline_composer_shifts_recent_header() {
        // 200 chars in a 74-wide inner column wraps to 3 rows -> box 5.
        let mut composer = Composer::new();
        composer.set_text(&"x".repeat(200));
        let recent = vec![summary("A session", None)];
        let view = HomeView {
            repo: "r",
            branch: "b",
            links_synced: 0,
            chips: "chips",
            recent: &recent,
            selected: 0,
            composer: &composer,
        };
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 40,
        };
        let theme = Theme::new(true);
        let banner_h = banner_lines(area.width, view.repo, view.branch, &theme).len() as u16;
        let want_h = composer.height_for(COLUMN_MAX_WIDTH);
        assert_eq!(want_h, 5);
        let lay = layout(area, banner_h, want_h, 1);
        assert_eq!(lay.composer.height, 5);

        let backend = TestBackend::new(area.width, area.height);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render(f, area, &theme, &view)).unwrap();
        let buf = term.backend().buffer().clone();
        let at = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
        // Recent row sits below the tall box; the wrapped text is inside it.
        let row_y = lay.recent_rows[0].y;
        assert_eq!(at(lay.composer.x + 2, row_y), "A", "recent row at {row_y}");
        assert_eq!(at(lay.composer.x + 1, lay.composer.y + 2), "x");
        // And with a 3-high box the same row would be 2 higher.
        let lay3 = layout(area, banner_h, 3, 1);
        assert_eq!(row_y, lay3.recent_rows[0].y + 2);
        // The terminal cursor sits at the end of the composer's last row:
        // 200 = 74 + 74 + 52, so col 52 on the third text row.
        term.backend_mut()
            .assert_cursor_position((lay.composer.x + 1 + 52, lay.composer.y + 3));
    }
}
