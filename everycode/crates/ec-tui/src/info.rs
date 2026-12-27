//! A centred read-only popup, and the scrolling every read-only list here uses.

use crate::text::{Row, width, wrap};
use crate::theme::Theme;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Block, BorderType, Borders, Clear},
};

/// Which part of a list of rows is on screen.
#[derive(Debug, Default)]
pub(crate) struct Window {
    pub top: usize,
    view: usize,
    total: usize,
}

impl Window {
    /// Take the sizes of this draw; the position stays inside them.
    pub fn fit(&mut self, view: usize, total: usize) {
        (self.view, self.total) = (view, total);
        self.top = self.top.min(self.max());
    }

    fn max(&self) -> usize {
        self.total.saturating_sub(self.view)
    }

    pub fn by(&mut self, rows: isize) {
        self.top = self.top.saturating_add_signed(rows).min(self.max());
    }

    pub fn page(&mut self, pages: isize) {
        self.by(pages.saturating_mul(self.view.saturating_sub(1).max(1) as isize));
    }

    pub fn end(&mut self) {
        self.top = self.max();
    }

    /// Scroll as little as shows `len` rows from `start`.
    pub fn reveal(&mut self, start: usize, len: usize) {
        let lowest = (start + len).saturating_sub(self.view).min(start);
        self.top = self.top.clamp(lowest, start).min(self.max());
    }

    /// A thin scrollbar in `area`, when there is more than fits.
    pub fn bar(&self, buf: &mut Buffer, area: Rect, theme: &Theme) {
        let h = usize::from(area.height);
        if area.width == 0 || h == 0 || self.total <= self.view {
            return;
        }
        let len = (self.view * h / self.total).clamp(1, h);
        let at = self.top * (h - len) / self.max().max(1);
        let area = area.intersection(buf.area);
        for y in at..at + len {
            buf.set_string(area.x, area.y + y as u16, "▐", theme.dim());
        }
    }
}

/// Draw rows from the top of `area`, as many as fit.
pub(crate) fn draw<'a>(buf: &mut Buffer, area: Rect, rows: impl IntoIterator<Item = &'a Row>) {
    let area = area.intersection(buf.area);
    for (line, row) in area.rows().zip(rows) {
        buf.set_line(line.x, line.y, &row.line, line.width);
    }
}

pub struct Info {
    pub title: String,
    /// One logical line each; [`Row::skip`] columns indent what wraps.
    pub rows: Vec<Row>,
    window: Window,
    area: Rect,
}

/// The widest key column of a table.
const KEY_MAX: usize = 40;

impl Info {
    pub fn new(title: impl Into<String>, rows: Vec<Row>) -> Self {
        Self {
            title: title.into(),
            rows,
            window: Window::default(),
            area: Rect::default(),
        }
    }

    pub fn from_table(
        title: &str,
        sections: &[(String, Vec<(String, String)>)],
        theme: &Theme,
    ) -> Self {
        let key = sections
            .iter()
            .flat_map(|(_, rows)| rows)
            .map(|(k, _)| width(k))
            .max()
            .unwrap_or(0)
            .min(KEY_MAX);
        let mut out = Vec::new();
        for (heading, rows) in sections {
            if !out.is_empty() {
                out.push(Row::blank());
            }
            if !heading.is_empty() {
                let style = theme.purple().add_modifier(Modifier::BOLD);
                out.push(Row::new(vec![Span::styled(heading.clone(), style)]));
            }
            for (k, v) in rows {
                for (i, v) in v.split('\n').enumerate() {
                    let k = if i == 0 { k.as_str() } else { "" };
                    let pad = " ".repeat(key.saturating_sub(width(k)) + 2);
                    let prefix = format!("{k}{pad}");
                    let skip = width(&prefix);
                    let spans = vec![
                        Span::styled(prefix, theme.muted()),
                        Span::styled(v.to_owned(), theme.fg()),
                    ];
                    out.push(Row::new(spans).skip(skip));
                }
            }
        }
        Self::new(title, out)
    }

    fn lay_out(&self, to: usize) -> Vec<Row> {
        let mut out = Vec::new();
        for row in &self.rows {
            // The leading spans covering `skip` columns stay in front.
            let mut covered = 0;
            let split = row
                .line
                .spans
                .iter()
                .take_while(|s| {
                    let before = covered < row.skip;
                    covered += s.width();
                    before
                })
                .count();
            let (prefix, body) = row.line.spans.split_at(split);
            let indent = [Span::raw(" ".repeat(row.skip))];
            if row.skip + 12 <= to {
                out.extend(wrap(body, to, prefix, &indent));
            } else {
                // Too narrow for two columns: the value goes below its key.
                let indent: &[Span] = if split > 0 {
                    out.extend(wrap(prefix, to, &[], &[]));
                    &[Span::raw("  ")]
                } else {
                    &[]
                };
                out.extend(wrap(body, to, indent, indent));
            }
        }
        out
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let natural = self
            .rows
            .iter()
            .map(|r| r.line.width())
            .chain([width(&self.title) + 2])
            .max()
            .unwrap_or(0);
        // Borders, a margin on each side.
        let w = (natural + 4).clamp(40, 100).min(usize::from(area.width)) as u16;
        let rows = self.lay_out(usize::from(w.saturating_sub(4)));
        let h = (rows.len() + 2).min(usize::from(area.height)) as u16;
        self.area = Rect {
            x: area.x + (area.width - w) / 2,
            y: area.y + (area.height - h) / 2,
            width: w,
            height: h,
        };
        frame.render_widget(Clear, self.area);
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(theme.c(theme.border_focus)))
            .style(
                Style::new()
                    .bg(theme.c(theme.bg_popup))
                    .fg(theme.c(theme.fg)),
            )
            .title(format!(" {} ", self.title));
        let inner = block.inner(self.area);
        frame.render_widget(block, self.area);
        let body = Rect {
            x: inner.x + inner.width.min(1),
            width: inner.width.saturating_sub(2),
            ..inner
        };
        self.window.fit(usize::from(body.height), rows.len());
        let buf = frame.buffer_mut();
        draw(buf, body, rows.iter().skip(self.window.top));
        let bar = Rect {
            x: inner.right().saturating_sub(1),
            width: inner.width.min(1),
            ..inner
        };
        self.window.bar(buf, bar, theme);
    }

    pub fn scroll_by(&mut self, rows: isize) {
        self.window.by(rows);
    }

    pub fn page(&mut self, pages: isize) {
        self.window.page(pages);
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.area.contains(pos)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    /// Sizes every view has to survive.
    pub const SIZES: [(u16, u16); 8] = [
        (0, 0),
        (1, 1),
        (2, 3),
        (5, 2),
        (12, 5),
        (30, 10),
        (80, 24),
        (200, 60),
    ];

    /// The screen as text after one draw.
    pub fn screen(w: u16, h: u16, draw: impl FnOnce(&mut Frame, Rect)) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let area = f.area();
            draw(f, area);
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn window_table() {
        // view, total, start at, then what to do, where it ends.
        type Op = fn(&mut Window);
        let cases: [(&str, usize, usize, usize, Op, usize); 8] = [
            ("down", 10, 100, 0, |w| w.by(3), 3),
            ("past the end", 10, 100, 0, |w| w.by(isize::MAX), 90),
            ("past the start", 10, 100, 5, |w| w.by(-50), 0),
            ("page", 10, 100, 0, |w| w.page(1), 9),
            ("all fits", 10, 4, 0, |w| w.by(3), 0),
            ("reveal below", 10, 100, 0, |w| w.reveal(30, 2), 22),
            ("reveal above", 10, 100, 50, |w| w.reveal(30, 2), 30),
            ("taller than view", 3, 100, 0, |w| w.reveal(30, 7), 30),
        ];
        for (name, view, total, top, op, want) in cases {
            let mut w = Window {
                top,
                ..Window::default()
            };
            w.fit(view, total);
            op(&mut w);
            assert_eq!(w.top, want, "{name}");
        }
    }

    #[test]
    fn a_table_aligns_wraps_and_scrolls() {
        let theme = Theme::new(true);
        let pairs = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        let mut info = Info::from_table(
            "Keys",
            &[
                (
                    "Chat".into(),
                    pairs(&[
                        ("Enter", "send"),
                        (
                            "Ctrl+C",
                            "stop the turn that is running now and keep the queue",
                        ),
                    ]),
                ),
                ("Other".into(), pairs(&[("?", "help")])),
            ],
            &theme,
        );
        let out = screen(44, 20, |f, a| info.render(f, a, &theme));
        let at = |s: &str| {
            out.iter()
                .find_map(|l| l.find(s).map(|i| l[..i].chars().count()))
                .unwrap_or_else(|| panic!("{s} in {out:#?}"))
        };
        assert_eq!(at("send"), at("stop the"));
        assert_eq!(at("send"), at("help"));
        // What wraps stays in the second column.
        let next = 1 + out.iter().position(|l| l.contains("stop the")).unwrap();
        let wrapped = out[next].chars().position(char::is_alphabetic);
        assert_eq!(wrapped, Some(at("send")), "{out:#?}");
        assert!(info.contains(Position::new(10, 9)));
        assert!(!info.contains(Position::new(0, 0)));
        screen(44, 5, |f, a| info.render(f, a, &theme));
        info.scroll_by(99);
        let end = screen(44, 5, |f, a| info.render(f, a, &theme));
        assert!(end.iter().any(|l| l.contains("help")), "{end:#?}");
        for (w, h) in SIZES {
            screen(w, h, |f, a| info.render(f, a, &theme));
            info.page(1);
        }
    }
}
