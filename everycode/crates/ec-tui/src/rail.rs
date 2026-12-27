//! The column on the left that lists every agent.

use crate::board::{Card, SECTIONS, changed, mark, order, section, split_row};
use crate::info::{Window, draw};
use crate::session::Attention;
use crate::text::{Row, clip, duration, width};
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Modifier,
    text::Span,
};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailHit {
    Open(usize),
    Close(usize),
    Allow(usize),
    Deny(usize),
    New,
}

#[derive(Default)]
struct Line {
    row: Row,
    /// Columns that do something of their own, then the whole row.
    hits: Vec<(Range<usize>, RailHit)>,
}

#[derive(Default)]
pub struct Rail {
    lines: Vec<Line>,
    window: Window,
    area: Rect,
    /// The current agent, its line and the height at the last draw; the list
    /// scrolls to it only when one changes, so scrolling by hand holds.
    seen: Option<(usize, usize, u16)>,
}

const ALLOW: &str = "✓ allow";
const DENY: &str = "✗ deny";
/// Columns in front of everything under a title.
const INDENT: usize = 3;

impl Rail {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scroll_by(&mut self, rows: isize) {
        self.window.by(rows);
    }

    pub fn hit(&self, pos: Position) -> Option<RailHit> {
        if !self.area.contains(pos) {
            return None;
        }
        let line = self
            .lines
            .get(self.window.top + usize::from(pos.y - self.area.y))?;
        let x = usize::from(pos.x - self.area.x);
        line.hits
            .iter()
            .find(|(cols, _)| cols.contains(&x))
            .map(|(_, hit)| *hit)
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        cards: &[Card],
        current: usize,
        frame_no: usize,
        theme: &Theme,
    ) {
        let buf = frame.buffer_mut();
        self.area = area.intersection(buf.area);
        buf.set_style(self.area, theme.surface());
        // The last column is the scrollbar's.
        let to = usize::from(self.area.width.saturating_sub(1));
        self.lines.clear();
        let mut shown = None;
        let plain = |spans| Line {
            row: Row::new(spans),
            hits: Vec::new(),
        };
        let shown_order = order(cards);
        for (of, (name, _, _)) in SECTIONS.iter().enumerate() {
            let members: Vec<usize> = shown_order
                .iter()
                .copied()
                .filter(|&i| section(cards[i].attention) == of)
                .collect();
            if members.is_empty() {
                continue;
            }
            if !self.lines.is_empty() {
                self.lines.push(Line::default());
            }
            self.lines.push(plain(vec![
                Span::styled(
                    format!(" {name}"),
                    theme.muted().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  {}", members.len()), theme.dim()),
            ]));
            let mut group = None;
            for i in members {
                let card = &cards[i];
                if card.group != group {
                    group = card.group.clone();
                    if let Some(title) = &group {
                        let title = clip(title, to.saturating_sub(1));
                        self.lines
                            .push(plain(vec![Span::styled(format!(" {title}"), theme.dim())]));
                    }
                }
                let start = self.lines.len();
                self.agent(card, i, i == current, to, frame_no, theme);
                if i == current {
                    shown = Some((start, self.lines.len() - start));
                }
            }
        }
        if !self.lines.is_empty() {
            self.lines.push(Line::default());
        }
        self.lines.push(Line {
            row: Row::new(vec![Span::styled(" + New agent", theme.purple())]),
            hits: vec![(0..to, RailHit::New)],
        });

        self.window
            .fit(usize::from(self.area.height), self.lines.len());
        if let Some((start, len)) = shown
            && self.seen != Some((current, start, self.area.height))
            && !self.area.is_empty()
        {
            // With the section header when the agent is the first one.
            self.window.reveal(start.saturating_sub(1), len + 1);
            self.seen = Some((current, start, self.area.height));
        }
        draw(
            buf,
            self.area,
            self.lines.iter().skip(self.window.top).map(|l| &l.row),
        );
        let bar = Rect {
            x: self.area.right().saturating_sub(1),
            width: self.area.width.min(1),
            ..self.area
        };
        self.window.bar(buf, bar, theme);
    }

    /// The two or three lines of one agent.
    fn agent(
        &mut self,
        card: &Card,
        i: usize,
        current: bool,
        to: usize,
        frame_no: usize,
        theme: &Theme,
    ) {
        // The bar at the left: the agent on screen, or one of a group.
        let edge = || match () {
            _ if current => Span::styled("▎", theme.purple()),
            _ if card.group.is_some() => Span::styled("│", theme.dim()),
            _ => Span::raw(" "),
        };
        let under = || vec![edge(), Span::raw(" ".repeat(INDENT - 1))];
        let (glyph, style) = mark(card.attention, frame_no, theme);
        let title = split_row(
            vec![edge(), Span::styled(format!("{glyph} "), style)],
            &card.title,
            if current {
                theme.fg().add_modifier(Modifier::BOLD)
            } else {
                theme.fg()
            },
            vec![Span::styled(
                card.elapsed.map_or(String::new(), duration),
                theme.dim(),
            )],
            to,
        );
        let mut tail = Vec::new();
        if card.worktree {
            tail.push(Span::styled(" ⑂", theme.cyan()));
        }
        tail.extend(changed(card, theme));
        tail.push(Span::raw(" "));
        // The close mark has to stay on screen: the harness name gives way.
        let room = to.saturating_sub(INDENT + 1 + tail.iter().map(Span::width).sum::<usize>());
        let mut meta = under();
        meta.push(Span::styled(clip(&card.harness, room.min(12)), theme.dim()));
        meta.extend(tail);
        // A pinned agent isn't closed by a stray click.
        let end = if card.pinned { "⌖" } else { "×" };
        let meta = split_row(
            meta,
            &card.activity,
            theme.dim(),
            vec![Span::styled(end, theme.dim())],
            to,
        );
        let open = (0..to, RailHit::Open(i));
        let close = (!card.pinned).then(|| (to.saturating_sub(1)..to, RailHit::Close(i)));
        let mut rows = vec![
            (title, vec![open.clone()]),
            (meta, close.into_iter().chain([open.clone()]).collect()),
        ];
        if card.attention == Attention::NeedsYou && card.asks.is_some() {
            let mut spans = under();
            spans.push(Span::styled(ALLOW, theme.green()));
            spans.push(Span::raw("  "));
            spans.push(Span::styled(DENY, theme.red()));
            let allow = INDENT..INDENT + width(ALLOW);
            let deny = allow.end + 2..allow.end + 2 + width(DENY);
            rows.push((
                Row::new(spans),
                vec![(allow, RailHit::Allow(i)), (deny, RailHit::Deny(i)), open],
            ));
        }
        for (mut row, hits) in rows {
            if current {
                let bg = theme.selected();
                row = row.pad(to, bg);
                for span in &mut row.line.spans {
                    span.style = span.style.patch(bg);
                }
            }
            self.lines.push(Line { row, hits });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::tests::card;
    use crate::info::tests::{SIZES, screen};

    fn cards() -> Vec<Card> {
        let mut out = vec![
            card("idle one", Attention::None),
            card("fan a", Attention::Working),
            card("asking", Attention::NeedsYou),
            card("fan b", Attention::Working),
        ];
        out[1].group = Some("try both".into());
        out[3].group = Some("try both".into());
        out[2].asks = Some("Run".into());
        out[2].worktree = true;
        out[2].changed = Some((4, 1));
        out[0].pinned = true;
        out
    }

    fn shot(rail: &mut Rail, w: u16, h: u16, cards: &[Card], current: usize) -> Vec<String> {
        let theme = Theme::new(true);
        screen(w, h, |f, a| rail.render(f, a, cards, current, 0, &theme))
    }

    #[test]
    fn sections_groups_and_clicks() {
        let (cards, mut rail) = (cards(), Rail::new());
        let out = shot(&mut rail, 30, 24, &cards, 2);
        let heads: Vec<String> = out
            .iter()
            .map(|l| l.trim().to_owned())
            .filter(|l| {
                ["Needs you", "Working", "Done", "Idle", "try both", "+ New"]
                    .iter()
                    .any(|h| l.starts_with(h))
            })
            .collect();
        assert_eq!(
            heads,
            [
                "Needs you  1",
                "Working  2",
                "try both",
                "Idle  1",
                "+ New agent"
            ]
        );
        assert!(
            out[1].starts_with("▎◆ asking") && out[1].trim_end().ends_with("1m 15s"),
            "{out:#?}"
        );
        assert!(out[2].contains("claude ⑂ +4 -1"), "{out:#?}");
        let y = |text: &str| out.iter().position(|l| l.contains(text)).unwrap() as u16;
        for (name, x, row, want) in [
            ("title", 5, y("asking"), Some(RailHit::Open(2))),
            ("close", 28, y("asking") + 1, Some(RailHit::Close(2))),
            ("allow", 3, y("✓ allow"), Some(RailHit::Allow(2))),
            ("deny", 12, y("✓ allow"), Some(RailHit::Deny(2))),
            ("between", 10, y("✓ allow"), Some(RailHit::Open(2))),
            ("pinned", 28, y("idle one") + 1, Some(RailHit::Open(0))),
            ("header", 3, y("Working"), None),
            ("new", 3, y("+ New"), Some(RailHit::New)),
            ("outside", 30, 1, None),
        ] {
            assert_eq!(rail.hit(Position::new(x, row)), want, "{name}");
        }
    }

    #[test]
    fn keeps_the_current_agent_in_sight_until_scrolled_by_hand() {
        let (cards, mut rail) = (cards(), Rail::new());
        let has = |out: &[String], t: &str| out.iter().any(|l| l.contains(t));
        assert!(has(&shot(&mut rail, 30, 4, &cards, 0), "idle one"));
        rail.scroll_by(-100);
        assert!(has(&shot(&mut rail, 30, 4, &cards, 0), "Needs you"));
        assert!(has(&shot(&mut rail, 30, 4, &cards, 3), "fan b"));
        assert!(has(&shot(&mut rail, 30, 4, &cards, 2), "asking"));
        rail.scroll_by(100);
        assert!(has(&shot(&mut rail, 30, 4, &cards, 2), "+ New agent"));
    }

    #[test]
    fn the_close_mark_is_where_it_is_clicked_at_every_width() {
        let mut one = vec![card("t", Attention::Working)];
        one[0].harness = "antigravity".into();
        one[0].worktree = true;
        one[0].changed = Some((123_456, 98_765));
        for width in 24..=40 {
            let mut rail = Rail::new();
            let out = shot(&mut rail, width, 8, &one, 0);
            let x = width - 2;
            assert_eq!(out[2].chars().nth(usize::from(x)), Some('×'), "{out:#?}");
            assert_eq!(rail.hit(Position::new(x, 2)), Some(RailHit::Close(0)));
        }
    }

    #[test]
    fn every_width_and_size_draws() {
        let mut many = cards();
        many[1].title = "日本語 👩‍💻 ".repeat(20);
        many[1].activity = many[1].title.clone();
        for cards in [&[][..], &many] {
            let mut rail = Rail::new();
            for (w, h) in SIZES.into_iter().chain([(24, 12), (40, 12)]) {
                shot(&mut rail, w, h, cards, 1);
            }
        }
    }
}
