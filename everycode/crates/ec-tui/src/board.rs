//! All sessions at a glance, as cards. The order and marks here are the ones
//! the [`crate::rail`] uses too.

use crate::info::{Window, draw};
use crate::session::Attention;
use crate::text::{Row, clip, count, duration, width};
use crate::theme::Theme;
use crate::transcript::SPINNER;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Block, BorderType, Borders},
};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub title: String,
    pub harness: String,
    pub place: String,
    pub attention: Attention,
    pub activity: String,
    pub elapsed: Option<Duration>,
    pub usage: String,
    pub queued: usize,
    /// The title of the approval or question waiting on the user.
    pub asks: Option<String>,
    /// Sessions started from one prompt share it.
    pub group: Option<String>,
    /// Kept first in its section, and not closed by a click.
    pub pinned: bool,
    pub worktree: bool,
    /// Lines added and removed.
    pub changed: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardHit {
    Open(usize),
    Allow(usize),
    Deny(usize),
    Stop(usize),
}

/// The order of sections, what the board calls them in its summary.
pub(crate) const SECTIONS: &[(&str, &str, &[Attention])] = &[
    ("Needs you", "need you", &[Attention::NeedsYou]),
    ("Working", "working", &[Attention::Working]),
    ("Done", "done", &[Attention::Finished, Attention::Failed]),
    ("Idle", "idle", &[Attention::None]),
];

pub(crate) fn section(a: Attention) -> usize {
    SECTIONS
        .iter()
        .position(|(_, _, of)| of.contains(&a))
        .unwrap_or(SECTIONS.len() - 1)
}

/// The status glyph of an agent and its colour.
pub(crate) fn mark(a: Attention, frame_no: usize, theme: &Theme) -> (&'static str, Style) {
    match a {
        Attention::Working => (SPINNER[frame_no % SPINNER.len()], theme.purple()),
        Attention::NeedsYou => ("◆", theme.yellow()),
        Attention::Finished => ("✓", theme.green()),
        Attention::Failed => ("✗", theme.red()),
        Attention::None => ("·", theme.dim()),
    }
}

/// The order agents are shown in: by section, those of one group together,
/// pinned ones first.
pub fn order(cards: &[Card]) -> Vec<usize> {
    let mut out: Vec<usize> = (0..cards.len()).collect();
    // A group takes the place of its first member, or goes up if one is pinned.
    out.sort_by_cached_key(|&i| {
        let of = section(cards[i].attention);
        let unit = |j: &usize| {
            *j == i
                || cards[i].group.is_some()
                    && cards[*j].group == cards[i].group
                    && section(cards[*j].attention) == of
        };
        let members = (0..cards.len()).filter(unit);
        let loose = !members.clone().any(|j| cards[j].pinned);
        let first = members.clone().next().unwrap_or(i);
        (of, loose, first, !cards[i].pinned, i)
    });
    out
}

/// "+12 -3", in green and red.
pub(crate) fn changed(card: &Card, theme: &Theme) -> Vec<Span<'static>> {
    card.changed.map_or_else(Vec::new, |(a, r)| {
        vec![
            Span::styled(format!(" +{}", count(a as u64)), theme.green()),
            Span::styled(format!(" -{}", count(r as u64)), theme.red()),
        ]
    })
}

/// `left` clipped so that `right` ends at column `to`.
pub(crate) fn split_row(
    mut left: Vec<Span<'static>>,
    text: &str,
    style: Style,
    right: Vec<Span<'static>>,
    to: usize,
) -> Row {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    let text = clip(
        text,
        to.saturating_sub(used + usize::from(!right.is_empty())),
    );
    let gap = to.saturating_sub(used + width(&text));
    left.push(Span::styled(text, style));
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
    Row::new(left)
}

const CARD_MIN: u16 = 38;
const CARD_HEIGHT: u16 = 7;
const GAP: u16 = 1;

type Button = (&'static str, Style, fn(usize) -> BoardHit);

pub struct Board {
    /// An index into the cards.
    pub selected: usize,
    /// The order and columns of the last draw, for moving around.
    order: Vec<usize>,
    cols: usize,
    /// Over rows of cards.
    window: Window,
    hits: Vec<(Rect, BoardHit)>,
}

impl Board {
    pub fn new(selected: usize) -> Self {
        Self {
            selected,
            order: Vec::new(),
            cols: 1,
            window: Window::default(),
            hits: Vec::new(),
        }
    }

    pub fn move_sel(&mut self, dx: isize, dy: isize, n: usize) {
        if n == 0 {
            return;
        }
        // Before a draw, or after cards came and went, go by index.
        let drawn = self.order.len() == n;
        let cols = if drawn { self.cols } else { 1 };
        let at = self
            .order
            .iter()
            .position(|i| drawn && *i == self.selected)
            .unwrap_or(self.selected.min(n - 1));
        let step = dx.saturating_add(dy.saturating_mul(cols as isize));
        let mut to = at.saturating_add_signed(step).min(n - 1);
        if dy != 0 {
            let past = at as isize + step;
            // Down from above a short last row lands on its end.
            to = match () {
                _ if past < 0 => at,
                _ if past as usize >= n && at / cols == (n - 1) / cols => at,
                _ => to,
            };
        }
        self.selected = if drawn { self.order[to] } else { to };
    }

    pub fn hit(&self, pos: Position) -> Option<BoardHit> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(pos))
            .map(|(_, hit)| *hit)
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        cards: &[Card],
        frame_no: usize,
        theme: &Theme,
    ) {
        self.hits.clear();
        let buf = frame.buffer_mut();
        let area = area.intersection(buf.area);
        buf.set_style(area, Style::new().bg(theme.c(theme.bg)));
        self.order = order(cards);
        self.selected = self.selected.min(cards.len().saturating_sub(1));
        if area.is_empty() {
            return;
        }
        let mut summary: Vec<String> = Vec::new();
        for (of, (_, said, _)) in SECTIONS.iter().enumerate() {
            // Failures are counted apart from the other finished ones.
            let count = |failed: bool| {
                cards
                    .iter()
                    .filter(|c| {
                        section(c.attention) == of && (c.attention == Attention::Failed) == failed
                    })
                    .count()
            };
            for (n, said) in [(count(false), *said), (count(true), "failed")] {
                if n > 0 {
                    summary.push(format!("{n} {said}"));
                }
            }
        }
        let summary = if cards.is_empty() {
            "No agents yet".to_owned()
        } else {
            summary.join(", ")
        };
        let summary = Row::new(vec![Span::styled(format!(" {summary}"), theme.muted())]);
        draw(buf, area, [&summary]);

        let body = Rect {
            y: area.y + area.height.min(2),
            height: area.height.saturating_sub(2),
            ..area
        };
        let cols = ((body.width + GAP) / (CARD_MIN + GAP)).max(1);
        let card_width = (body.width + GAP) / cols - GAP;
        self.cols = usize::from(cols);
        let shown = usize::from(body.height / CARD_HEIGHT).max(1);
        self.window.fit(shown, cards.len().div_ceil(self.cols));
        let at = self.order.iter().position(|i| *i == self.selected);
        self.window.reveal(at.unwrap_or(0) / self.cols, 1);

        let first = self.window.top * self.cols;
        for (n, &i) in self
            .order
            .iter()
            .skip(first)
            .take(shown * self.cols)
            .enumerate()
        {
            let rect = Rect {
                x: body.x + (n % self.cols) as u16 * (card_width + GAP),
                y: body.y + (n / self.cols) as u16 * CARD_HEIGHT,
                width: card_width,
                height: CARD_HEIGHT,
            }
            .intersection(body);
            let card = &cards[i];
            let color = match card.attention {
                Attention::NeedsYou => theme.c(theme.yellow),
                Attention::Failed => theme.c(theme.red),
                Attention::Finished => theme.c(theme.green),
                Attention::Working => theme.c(theme.purple),
                Attention::None => theme.c(theme.border),
            };
            let selected = i == self.selected;
            let block = Block::new()
                .borders(Borders::ALL)
                .border_type(if selected {
                    BorderType::Thick
                } else {
                    BorderType::Rounded
                })
                .border_style(Style::new().fg(color));
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let buf = frame.buffer_mut();
            if selected {
                buf.set_style(inner, theme.selected());
            }
            let to = usize::from(inner.width);
            draw(buf, inner, &card_rows(card, to, frame_no, theme));

            // The last line holds the buttons.
            let mut x = inner.x;
            let y = inner.y + CARD_HEIGHT - 3;
            let buttons: &[Button] = match card.attention {
                Attention::NeedsYou if card.asks.is_some() => &[
                    ("[Allow]", theme.green(), BoardHit::Allow),
                    ("[Deny]", theme.red(), BoardHit::Deny),
                ],
                Attention::Working => &[("[Stop]", theme.red(), BoardHit::Stop)],
                _ => &[],
            };
            for (label, style, hit) in buttons {
                let w = label.len() as u16;
                let at = Rect::new(x, y, w, 1);
                if inner.intersection(at) != at {
                    break;
                }
                buf.set_string(x, y, label, style.add_modifier(Modifier::BOLD));
                self.hits.push((at, hit(i)));
                x += w + 1;
            }
            self.hits.push((rect, BoardHit::Open(i)));
        }
        let bar = Rect {
            x: body.right().saturating_sub(1),
            width: body.width.min(1),
            ..body
        };
        self.window.bar(frame.buffer_mut(), bar, theme);
    }
}

/// The lines of a card above its buttons.
fn card_rows(card: &Card, to: usize, frame_no: usize, theme: &Theme) -> [Row; 4] {
    let (glyph, style) = mark(card.attention, frame_no, theme);
    let elapsed = card.elapsed.map_or(String::new(), duration);
    let title = split_row(
        vec![Span::styled(format!("{glyph} "), style)],
        &card.title,
        theme.fg().add_modifier(Modifier::BOLD),
        vec![Span::styled(elapsed, theme.dim())],
        to,
    );
    let mut meta = vec![Span::styled(clip(&card.harness, to), theme.blue())];
    if card.worktree {
        meta.push(Span::styled(" ⑂", theme.cyan()));
    }
    meta.extend(changed(card, theme));
    if card.pinned {
        meta.push(Span::styled(" pinned", theme.dim()));
    }
    meta.push(Span::raw(" "));
    let meta = split_row(meta, &card.place, theme.dim(), Vec::new(), to);
    let doing = match &card.asks {
        Some(asks) => split_row(Vec::new(), asks, theme.yellow(), Vec::new(), to),
        None if card.attention == Attention::NeedsYou => split_row(
            Vec::new(),
            "Waiting for your answer",
            theme.yellow(),
            Vec::new(),
            to,
        ),
        None => split_row(Vec::new(), &card.activity, theme.muted(), Vec::new(), to),
    };
    let queued = match card.queued {
        0 => String::new(),
        n => format!("{n} queued"),
    };
    let usage = split_row(
        Vec::new(),
        &card.usage,
        theme.dim(),
        vec![Span::styled(queued, theme.cyan())],
        to,
    );
    [title, meta, doing, usage]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::info::tests::{SIZES, screen};

    pub fn card(title: &str, attention: Attention) -> Card {
        Card {
            title: title.into(),
            harness: "claude".into(),
            place: "~/repo".into(),
            attention,
            activity: "reading".into(),
            elapsed: Some(Duration::from_secs(75)),
            usage: "12k".into(),
            queued: 0,
            asks: None,
            group: None,
            pinned: false,
            worktree: false,
            changed: None,
        }
    }

    #[test]
    fn order_table() {
        use Attention::{Failed, Finished, NeedsYou, None as Idle, Working};
        // Attention, group, pinned.
        type Spec = (Attention, &'static str, bool);
        let cases: [(&str, &[Spec], &[usize]); 4] = [
            (
                "sections",
                &[
                    (Idle, "", false),
                    (Failed, "", false),
                    (Working, "", false),
                    (NeedsYou, "", false),
                    (Finished, "", false),
                ],
                &[3, 2, 1, 4, 0],
            ),
            (
                "a group stays together",
                &[
                    (Working, "g", false),
                    (Working, "", false),
                    (Working, "g", false),
                ],
                &[0, 2, 1],
            ),
            (
                "a group splits by section",
                &[
                    (Working, "g", false),
                    (NeedsYou, "g", false),
                    (Working, "", false),
                ],
                &[1, 0, 2],
            ),
            (
                "pinned first, with its group",
                &[(Idle, "", false), (Idle, "g", false), (Idle, "g", true)],
                &[2, 1, 0],
            ),
        ];
        for (name, specs, want) in cases {
            let cards: Vec<Card> = specs
                .iter()
                .map(|(a, group, pinned)| Card {
                    group: (!group.is_empty()).then(|| group.to_string()),
                    pinned: *pinned,
                    ..card("t", *a)
                })
                .collect();
            assert_eq!(order(&cards), want, "{name}");
        }
    }

    fn cards() -> Vec<Card> {
        use Attention::{Failed, Finished, NeedsYou, Working};
        let mut out = vec![
            card("done one", Finished),
            card("busy one", Working),
            card("asking", NeedsYou),
            card("broke", Failed),
            card("busy two", Working),
        ];
        out[2].asks = Some("Run a command".into());
        out
    }

    #[test]
    fn cards_sum_up_and_take_clicks() {
        let (theme, cards) = (Theme::new(true), cards());
        let mut board = Board::new(0);
        let out = screen(120, 30, |f, a| board.render(f, a, &cards, 0, &theme));
        assert!(
            out[0].contains("1 need you, 2 working, 1 done, 1 failed"),
            "{out:#?}"
        );
        let at = |text: &str| {
            let (y, line) = out
                .iter()
                .enumerate()
                .find(|(_, l)| l.contains(text))
                .unwrap_or_else(|| panic!("{text} in {out:#?}"));
            let x = line[..line.find(text).unwrap()].chars().count();
            Position::new(x as u16, y as u16)
        };
        assert_eq!(board.hit(at("[Allow]")), Some(BoardHit::Allow(2)));
        assert_eq!(board.hit(at("[Deny]")), Some(BoardHit::Deny(2)));
        assert_eq!(board.hit(at("[Stop]")), Some(BoardHit::Stop(1)));
        assert_eq!(board.hit(at("broke")), Some(BoardHit::Open(3)));
        assert_eq!(board.hit(Position::new(0, 0)), None);
    }

    #[test]
    fn moving_follows_the_screen_and_scrolls() {
        let (theme, cards) = (Theme::new(true), cards());
        // Shown as 2 1 4 0 3, two to a row.
        let mut board = Board::new(2);
        screen(80, 9, |f, a| board.render(f, a, &cards, 0, &theme));
        for (dx, dy, want) in [
            (-1, 0, 2),
            (0, -1, 2),
            (1, 0, 1),
            (0, 1, 0),
            (0, 1, 3),
            (0, 1, 3),
            (1, 0, 3),
            (0, -1, 4),
        ] {
            board.move_sel(dx, dy, cards.len());
            assert_eq!(board.selected, want, "{dx} {dy}");
        }
        board.selected = 3;
        let out = screen(80, 9, |f, a| board.render(f, a, &cards, 0, &theme)).join("\n");
        assert!(out.contains("broke") && !out.contains("asking"), "{out}");
        board.move_sel(1, 0, 0);
        let mut fresh = Board::new(9);
        fresh.move_sel(1, 1, 3);
        assert_eq!(fresh.selected, 2);
    }

    #[test]
    fn every_size_draws() {
        let theme = Theme::new(true);
        let mut many = cards();
        many[0].title = "日本語 👩‍💻 ".repeat(20);
        many[0].changed = Some((100_000, 100_000));
        for cards in [&[][..], &many] {
            let mut board = Board::new(4);
            for (w, h) in SIZES {
                screen(w, h, |f, a| board.render(f, a, cards, 3, &theme));
                board.move_sel(0, 1, cards.len());
            }
        }
    }
}
