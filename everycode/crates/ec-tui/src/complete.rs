//! The popup under `/` and `@`: candidates ranked against the word being
//! typed, drawn above the composer.

use crate::composer::Token;
use crate::picker::{follow, rank_all, row_line};
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::Line,
    widgets::{Block, BorderType, Borders, Clear},
};

/// Rows shown at once; the rest scrolls.
const ROWS: usize = 8;
const WIDTH: u16 = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub label: String,
    pub detail: String,
    /// What replaces the token.
    pub insert: String,
    /// Enter may run it at once.
    pub runs: bool,
}

pub struct Complete {
    token: Token,
    all: Vec<Candidate>,
    ranked: Vec<usize>,
    selected: usize,
    scroll: usize,
    visible_rows: usize,
    hits: Vec<(Rect, usize)>,
}

impl Complete {
    pub fn new(token: &Token, candidates: Vec<Candidate>) -> Self {
        let mut this = Self {
            token: token.clone(),
            all: candidates,
            ranked: Vec::new(),
            selected: 0,
            scroll: 0,
            visible_rows: ROWS,
            hits: Vec::new(),
        };
        this.rank();
        this
    }

    fn rank(&mut self) {
        let labels = self.all.iter().map(|c| (c.label.as_str(), ""));
        self.ranked = rank_all(&self.token.text, labels);
        self.selected = 0;
    }

    pub fn token(&self) -> &Token {
        &self.token
    }

    /// Follow further typing without rebuilding the candidates. The selection
    /// stays unless the query changed.
    pub fn set_token(&mut self, token: &Token) {
        let changed = token.text != self.token.text;
        self.token = token.clone();
        if changed {
            self.rank();
        }
    }

    /// Where the token starts, as a char index.
    pub fn start(&self) -> usize {
        self.token.start
    }

    pub fn len(&self) -> usize {
        self.ranked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranked.is_empty()
    }

    pub fn selected(&self) -> Option<&Candidate> {
        self.ranked.get(self.selected).map(|&i| &self.all[i])
    }

    /// Up and down, wrapping.
    pub fn move_sel(&mut self, delta: isize) {
        if !self.ranked.is_empty() {
            let n = self.ranked.len() as isize;
            self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        }
    }

    /// By whole pages, stopping at the ends.
    pub fn page(&mut self, delta: isize) {
        let last = self.ranked.len().saturating_sub(1) as isize;
        let step = delta * self.visible_rows as isize;
        self.selected = (self.selected as isize + step).clamp(0, last) as usize;
    }

    /// Select a row by the index [`item_at`](Self::item_at) gave.
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.ranked.len().saturating_sub(1));
    }

    pub fn item_at(&self, pos: Position) -> Option<usize> {
        self.hits.iter().find(|(r, _)| r.contains(pos)).map(|h| h.1)
    }

    /// Draw above `anchor`, or below when there is more room there. Nothing is
    /// drawn when nothing matches.
    pub fn render(&mut self, frame: &mut Frame, anchor: Rect, theme: &Theme) {
        self.hits.clear();
        if self.ranked.is_empty() {
            return;
        }
        let screen = frame.area();
        let want = self.ranked.len().min(ROWS) as u16 + 2;
        let above = anchor.y.saturating_sub(screen.y);
        let below = screen.bottom().saturating_sub(anchor.bottom());
        let (y, height) = if want <= above || above >= below {
            let height = want.min(above);
            (anchor.y - height, height)
        } else {
            (anchor.bottom(), want.min(below))
        };
        let rect = Rect::new(anchor.x, y, anchor.width.min(WIDTH), height).intersection(screen);
        let inner = Block::bordered().inner(rect);
        if inner.is_empty() {
            return;
        }
        let rows = usize::from(inner.height);
        self.visible_rows = rows;
        let len = self.ranked.len();
        self.scroll = follow(self.scroll, self.selected, rows, len);
        let mut block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .style(Style::new().bg(theme.c(theme.bg_popup)));
        if len > rows {
            let count = format!(" {}/{len} ", self.selected + 1);
            block = block.title_bottom(Line::styled(count, theme.dim()).right_aligned());
        }
        frame.render_widget(Clear, rect);
        frame.render_widget(block, rect);
        let buf = frame.buffer_mut();
        let visible = self.ranked.iter().enumerate().skip(self.scroll);
        for (y, (i, &item)) in (inner.top()..inner.bottom()).zip(visible) {
            let row = Rect {
                y,
                height: 1,
                ..inner
            };
            self.hits.push((row, i));
            let item = &self.all[item];
            let line = row_line(
                &self.token.text,
                &item.label,
                &item.detail,
                i == self.selected,
                row.width.into(),
                theme,
            );
            buf.set_style(row, line.style);
            buf.set_line(row.x, row.y, &line, row.width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn token(text: &str) -> Token {
        Token {
            kind: '@',
            start: 0,
            text: text.to_string(),
        }
    }

    fn files(names: impl IntoIterator<Item = String>) -> Vec<Candidate> {
        names
            .into_iter()
            .map(|name| Candidate {
                insert: format!("@{name} "),
                label: name,
                detail: String::new(),
                runs: false,
            })
            .collect()
    }

    fn draw(c: &mut Complete, anchor: Rect, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| c.render(f, anchor, &Theme::new(true)))
            .unwrap();
        let cells = term.backend().buffer().content().to_vec();
        cells
            .chunks(w.max(1).into())
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    #[test]
    fn ranks_and_follows_the_token() {
        let names = ["src/main.rs", "src/menu.rs", "docs/a.md"].map(String::from);
        let mut c = Complete::new(&token(""), files(names));
        assert_eq!(c.len(), 3);
        c.move_sel(-1);
        assert_eq!(c.selected().unwrap().label, "docs/a.md");
        c.set_token(&token("")); // same query keeps the selection
        assert_eq!(c.selected().unwrap().label, "docs/a.md");
        c.set_token(&token("menu"));
        assert_eq!(
            (c.len(), c.selected().unwrap().label.as_str()),
            (1, "src/menu.rs")
        );
        c.set_token(&token("zzz"));
        assert!(c.is_empty() && c.selected().is_none());
        c.move_sel(1);
        c.page(1);
    }

    #[test]
    fn draws_eight_rows_above_and_scrolls() {
        let mut c = Complete::new(&token(""), files((0..20).map(|i| format!("f{i:02}"))));
        let anchor = Rect::new(0, 17, 30, 3);
        let rows = draw(&mut c, anchor, 30, 20);
        assert!(
            rows[8].contains("f00") && rows[15].contains("f07"),
            "{rows:#?}"
        );
        assert!(rows[16].contains("1/20"), "{rows:#?}");
        assert_eq!(c.item_at(Position::new(2, 9)), Some(1));
        c.page(1);
        c.move_sel(1);
        let rows = draw(&mut c, anchor, 30, 20);
        assert!(rows[15].contains("f09"), "{rows:#?}");
        assert_eq!(c.item_at(Position::new(2, 8)), Some(2));
    }

    #[test]
    fn goes_below_without_room_above_and_survives_tiny_screens() {
        let mut c = Complete::new(&token(""), files(["a".to_string()]));
        let rows = draw(&mut c, Rect::new(0, 0, 20, 3), 20, 10);
        assert!(rows[4].contains('a'), "{rows:#?}");
        for w in 0..5 {
            for h in 0..5 {
                draw(&mut c, Rect::new(0, 0, w, h), w, h);
            }
        }
    }

    /// Run with `cargo nextest run --release --run-ignored all large_tree --no-capture`.
    #[test]
    #[ignore = "timing, meaningful in release only"]
    fn ranking_a_large_tree_is_quick() {
        let names = (0..50_000).map(|i| format!("crates/pkg{}/src/module_{i}/handler.rs", i % 40));
        let mut c = Complete::new(&token(""), files(names));
        for query in ["h", "hand", "pkg7mod", "srchandler", "zzz"] {
            let began = std::time::Instant::now();
            c.set_token(&token(query));
            println!("{query}: {:?}, {} hits", began.elapsed(), c.len());
            assert!(began.elapsed().as_millis() < 40);
        }
    }
}
