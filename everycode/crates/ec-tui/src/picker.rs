//! Fuzzy modal picker. Pattern ported from skink-ui (MIT/Apache-2.0),
//! simplified: filename match beats whole-label match; rerank on input change.
//! The ranking and the list row are shared with the completion popup.

use crate::composer::{next_boundary, prev_boundary};
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear},
};
use std::cmp::Reverse;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub struct PickerItem {
    pub label: String,
    pub detail: String,
    pub value: String,
}

impl PickerItem {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            value: value.into(),
        }
    }
    pub fn with_detail(
        label: impl Into<String>,
        detail: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            value: value.into(),
        }
    }
}

pub struct Picker {
    pub title: String,
    pub input: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub ranked: Vec<usize>,
    /// Shown when nothing is listed.
    pub empty: String,
    /// Byte offset into `input`, on a grapheme boundary.
    cursor: usize,
    /// First listed row, kept between renders.
    scroll: usize,
    /// List rows visible at the last render (page size); 0 = never rendered.
    visible_rows: usize,
    /// Where the popup was last drawn.
    area: Rect,
    /// (row rect, ranked index) per visible row, filled by `render`.
    hits: Vec<(Rect, usize)>,
}

/// Matching ignores case one char at a time, so positions line up with the
/// original text even where lower-casing would change the char count.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    match c.to_lowercase().next() {
        Some('ς') => 'σ',
        other => other.unwrap_or(c),
    }
}

/// Alignment of `q` in `t` from `start`: +1/char, +6 at position 0, +3 at a
/// word start, +4 for a contiguous run.
fn align(q: &[char], t: &[char], start: usize, mut hit: impl FnMut(usize)) -> Option<i64> {
    let (mut qi, mut score, mut prev) = (0usize, 0i64, None::<usize>);
    for (i, &c) in t.iter().enumerate().skip(start) {
        if qi == q.len() {
            break;
        }
        if c != q[qi] {
            continue;
        }
        score += 1;
        if i == 0 {
            score += 6;
        } else if !t[i - 1].is_alphanumeric() {
            score += 3;
        }
        if prev.is_some_and(|p| p + 1 == i) {
            score += 4;
        }
        prev = Some(i);
        hit(i);
        qi += 1;
    }
    (qi == q.len()).then_some(score)
}

/// (score, start) of the best alignment; the later one wins a tie.
fn best(q: &[char], t: &[char]) -> Option<(i64, usize)> {
    let mut best = None;
    let starts = t.iter().enumerate().filter(|&(_, &c)| c == q[0]);
    // Bounded so one very long text can't go quadratic.
    for (start, _) in starts.take(64) {
        let Some(score) = align(q, t, start, |_| {}) else {
            break;
        };
        if best.is_none_or(|(b, _)| score >= b) {
            best = Some((score, start));
        }
    }
    best
}

/// One query matched against many texts without allocating for each.
struct Matcher {
    q: Vec<char>,
    t: Vec<char>,
}

impl Matcher {
    fn new(query: &str) -> Self {
        Self {
            q: query
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(fold)
                .collect(),
            t: Vec::new(),
        }
    }

    /// (score, where the name part begins, alignment start inside it).
    fn find(&mut self, text: &str) -> Option<(i64, usize, usize)> {
        if self.q.is_empty() {
            return Some((0, 0, 0));
        }
        self.t.clear();
        self.t.extend(text.chars().map(fold));
        let name = self
            .t
            .iter()
            .rposition(|c| *c == '/' || *c == '\\')
            .map_or(0, |i| i + 1);
        match best(&self.q, &self.t[name..]) {
            Some((score, start)) => Some((10_000 + score, name, start)),
            None => best(&self.q, &self.t).map(|(score, start)| (score, 0, start)),
        }
    }
}

/// Score + matched char positions of `query` in `text`, ignoring case. A hit
/// in the file name scores 10000+.
pub fn rank_positions(query: &str, text: &str) -> Option<(i64, Vec<usize>)> {
    let mut m = Matcher::new(query);
    let (score, base, start) = m.find(text)?;
    let mut pos = Vec::with_capacity(m.q.len());
    if !m.q.is_empty() {
        align(&m.q, &m.t[base..], start, |i| pos.push(base + i));
    }
    Some((score, pos))
}

pub fn rank(query: &str, text: &str) -> Option<i64> {
    Matcher::new(query).find(text).map(|f| f.0)
}

/// Indices of the (label, detail) pairs that match, best first: label hits
/// before detail hits, then by score, then in the given order.
pub(crate) fn rank_all<'a>(
    query: &str,
    items: impl Iterator<Item = (&'a str, &'a str)>,
) -> Vec<usize> {
    let mut m = Matcher::new(query);
    let mut scored: Vec<(Reverse<(bool, i64)>, usize)> = items
        .enumerate()
        .filter_map(|(i, (label, detail))| {
            let key = match m.find(label) {
                Some(f) => (true, f.0),
                None => (false, m.find(detail)?.0),
            };
            Some((Reverse(key), i))
        })
        .collect();
    scored.sort_unstable();
    scored.into_iter().map(|s| s.1).collect()
}

/// The first of `rows` visible lines: `scroll`, moved as little as needed to
/// show `selected` and not to leave blank rows at the end.
pub(crate) fn follow(scroll: usize, selected: usize, rows: usize, len: usize) -> usize {
    scroll
        .min(selected)
        .max((selected + 1).saturating_sub(rows.max(1)))
        .min(len.saturating_sub(rows))
}

/// Longer lists scroll; they are searched rather than read through.
const MAX_HEIGHT: u16 = 22;

/// `text` in at most `max` columns as (grapheme, matched). A cut path keeps
/// its end, anything else its start.
fn clipped(text: &str, matched: &[usize], max: usize) -> Vec<(String, bool)> {
    let mut at = 0;
    let mut all: Vec<(String, bool)> = text
        .graphemes(true)
        .map(|g| {
            let n = g.chars().count();
            let hit = matched.iter().any(|&p| p >= at && p < at + n);
            at += n;
            let g = if g.contains(char::is_control) { " " } else { g };
            (g.to_string(), hit)
        })
        .collect();
    if all.iter().map(|c| c.0.width()).sum::<usize>() <= max {
        return all;
    }
    if max == 0 {
        return Vec::new();
    }
    let tail = text.contains('/') && !text.contains(' ');
    if tail {
        all.reverse();
    }
    let mut used = 1;
    let keep = all
        .iter()
        .take_while(|c| {
            used += c.0.width();
            used <= max
        })
        .count();
    all.truncate(keep);
    all.push(("…".to_string(), false));
    if tail {
        all.reverse();
    }
    all
}

/// One list row, `width` columns: marker, label with the matched chars marked,
/// and the detail dim at the right.
pub(crate) fn row_line(
    query: &str,
    label: &str,
    detail: &str,
    selected: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let row = if selected {
        theme.selected()
    } else {
        Style::new().bg(theme.c(theme.bg_popup))
    };
    let bg = row.bg.unwrap_or_default();
    let base = if selected {
        theme.fg().add_modifier(Modifier::BOLD)
    } else {
        theme.muted()
    }
    .bg(bg);
    let hit = theme.cyan().bg(bg).add_modifier(Modifier::BOLD);
    let dim = theme.dim().bg(bg);
    let matched = |text| rank_positions(query, text).map_or_else(Vec::new, |m| m.1);
    let marker = if selected { "▸ " } else { "  " };
    let in_label = matched(label);
    // A long label leaves the detail up to a third of a wide row.
    let kept = match detail.width() {
        n if n > 0 && width >= 30 => (n + 3).min(width / 3),
        _ => 0,
    };
    let label_cells = clipped(label, &in_label, width.saturating_sub(2 + kept));
    let used = 2 + label_cells.iter().map(|c| c.0.width()).sum::<usize>();
    let mut spans = vec![Span::styled(marker, theme.purple().bg(bg))];
    spans.extend(
        label_cells
            .into_iter()
            .map(|(g, m)| Span::styled(g, if m { hit } else { base })),
    );
    // Two columns apart from the label and one from the edge.
    let room = width.saturating_sub(used + 3);
    let detail_cells = if room < 4 || detail.is_empty() {
        Vec::new()
    } else {
        let in_detail = if rank(query, label).is_none() {
            matched(detail)
        } else {
            Vec::new()
        };
        clipped(detail, &in_detail, room)
    };
    let detail_width: usize = detail_cells.iter().map(|c| c.0.width()).sum();
    if detail_width > 0 {
        let pad = width - used - detail_width - 1;
        spans.push(Span::styled(" ".repeat(pad), base));
        spans.extend(
            detail_cells
                .into_iter()
                .map(|(g, m)| Span::styled(g, if m { hit } else { dim })),
        );
    }
    Line::from(spans).style(row)
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<PickerItem>) -> Self {
        let ranked = (0..items.len()).collect();
        Self {
            title: title.into(),
            input: String::new(),
            items,
            selected: 0,
            ranked,
            empty: "no matches".to_string(),
            cursor: 0,
            scroll: 0,
            visible_rows: 0,
            area: Rect::default(),
            hits: Vec::new(),
        }
    }

    pub fn rerank(&mut self) {
        let pairs = self
            .items
            .iter()
            .map(|it| (it.label.as_str(), it.detail.as_str()));
        self.ranked = rank_all(&self.input, pairs);
        self.selected = 0;
    }

    /// Swap the list, keeping the typed text and the selected value.
    pub fn set_items(&mut self, items: Vec<PickerItem>) {
        let value = self.selected_item().map(|it| it.value.clone());
        self.items = items;
        self.rerank();
        self.selected = self
            .ranked
            .iter()
            .position(|&i| Some(&self.items[i].value) == value.as_ref())
            .unwrap_or(0);
    }

    /// `input` is public, so the cursor is checked against it before use.
    fn byte_cursor(&mut self) -> usize {
        self.cursor = self.cursor.min(self.input.len());
        while !self.input.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
        self.cursor
    }

    /// Cursor position as a char index into `input`.
    pub fn cursor(&self) -> usize {
        self.input
            .char_indices()
            .take_while(|c| c.0 < self.cursor)
            .count()
    }

    /// Move the cursor by `delta` graphemes, clamped to the input.
    pub fn move_cursor(&mut self, delta: isize) {
        let mut at = self.byte_cursor();
        let step = if delta < 0 {
            prev_boundary
        } else {
            next_boundary
        };
        for _ in 0..delta.unsigned_abs().min(self.input.len()) {
            at = step(&self.input, at);
        }
        self.cursor = at;
    }

    pub fn cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn cursor_end(&mut self) {
        self.cursor = self.input.len();
    }

    /// Insert printable text (control chars filtered) at the cursor
    /// (paste included), advancing it, then one rerank.
    pub fn type_str(&mut self, s: &str) {
        let ins: String = s.chars().filter(|c| !c.is_control()).collect();
        if ins.is_empty() {
            return;
        }
        let at = self.byte_cursor();
        self.input.insert_str(at, &ins);
        self.cursor += ins.len();
        self.rerank();
    }

    /// Delete the grapheme before the cursor, then rerank.
    pub fn backspace(&mut self) {
        let end = self.byte_cursor();
        if end == 0 {
            return;
        }
        self.cursor = prev_boundary(&self.input, end);
        self.input.replace_range(self.cursor..end, "");
        self.rerank();
    }

    /// Delete the grapheme at the cursor, then rerank.
    pub fn delete(&mut self) {
        let at = self.byte_cursor();
        if at == self.input.len() {
            return;
        }
        let end = next_boundary(&self.input, at);
        self.input.replace_range(at..end, "");
        self.rerank();
    }

    pub fn move_sel(&mut self, delta: isize) {
        if self.ranked.is_empty() {
            return;
        }
        let n = self.ranked.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
    }

    /// Move by `delta` pages (one page = rows visible at the last
    /// render, 5 before the first), clamped at both ends — no wrap,
    /// unlike `move_sel`. PgUp/PgDn should call `page(-1)`/`page(1)`.
    pub fn page(&mut self, delta: isize) {
        if self.ranked.is_empty() {
            return;
        }
        let page = if self.visible_rows > 0 {
            self.visible_rows
        } else {
            5
        } as isize;
        let last = self.ranked.len() as isize - 1;
        self.selected = (self.selected as isize + delta * page).clamp(0, last) as usize;
    }

    /// Select ranked index `ranked_idx`, clamped to the ranked list.
    pub fn select(&mut self, ranked_idx: usize) {
        self.selected = ranked_idx.min(self.ranked.len().saturating_sub(1));
    }

    /// Whether `pos` is anywhere on the popup.
    pub fn contains(&self, pos: Position) -> bool {
        self.area.contains(pos)
    }

    /// Ranked index whose rendered row contains `pos`, if any.
    pub fn item_at(&self, pos: Position) -> Option<usize> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, i)| *i)
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        self.ranked.get(self.selected).map(|&i| &self.items[i])
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.hits.clear();
        // Centered modal: at most 72 wide, at least 2 cols of margin. Sized by
        // all items, so it doesn't jump while the list is filtered.
        let width = area.width.saturating_sub(4).max(area.width.min(4)).min(72);
        let height = u16::try_from(self.items.len().max(1))
            .unwrap_or(u16::MAX)
            .saturating_add(5)
            .min(area.height.saturating_sub(2).clamp(5, MAX_HEIGHT))
            .min(area.height);
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        self.area = rect;
        if rect.is_empty() {
            return;
        }
        frame.render_widget(Clear, rect);
        let inner = Block::bordered().inner(rect);
        // A separator and a footer only when there are rows to spare.
        let chrome = u16::from(inner.height >= 4);
        let list_rows = usize::from(inner.height.saturating_sub(1 + 2 * chrome));
        self.visible_rows = list_rows;
        let len = self.ranked.len();
        self.scroll = follow(self.scroll, self.selected, list_rows, len);
        let mut block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .style(Style::new().bg(theme.c(theme.bg_popup)))
            .title(Line::from(Span::styled(
                format!(" {} ", self.title),
                theme.purple().add_modifier(Modifier::BOLD),
            )));
        if len > list_rows && len > 0 {
            let count = format!(" {}/{len} ", self.selected + 1);
            block = block.title_bottom(Line::styled(count, theme.dim()).right_aligned());
        }
        frame.render_widget(block, rect);
        if inner.is_empty() {
            return;
        }
        let width = usize::from(inner.width);
        let cur = self.byte_cursor();
        // Scroll the input so the cursor cell stays inside.
        let room = width.saturating_sub(2);
        let mut start = 0;
        while start < cur && self.input[start..cur].width() > room.saturating_sub(1) {
            start = next_boundary(&self.input, start);
        }
        let buf = frame.buffer_mut();
        buf.set_stringn(inner.x, inner.y, "> ", width, theme.purple());
        if room > 0 {
            let x = inner.x + 2;
            buf.set_stringn(x, inner.y, &self.input[start..], room, theme.fg());
        }
        if chrome == 1 {
            let rule = "─".repeat(width);
            buf.set_stringn(inner.x, inner.y + 1, rule, width, theme.border());
            let hint = clipped("↑↓ move · enter pick · esc close", &[], width);
            let hint: String = hint.into_iter().map(|c| c.0).collect();
            buf.set_stringn(inner.x, inner.bottom() - 1, hint, width, theme.dim());
        }
        let top = inner.y + 1 + chrome;
        if len == 0 && list_rows > 0 {
            buf.set_stringn(inner.x + 2, top, &self.empty, room, theme.dim());
        }
        let visible = self.ranked.iter().enumerate().skip(self.scroll);
        for (y, (i, &item)) in (top..top + list_rows as u16).zip(visible) {
            let row = Rect {
                y,
                height: 1,
                ..inner
            };
            self.hits.push((row, i));
            let item = &self.items[item];
            let line = row_line(
                &self.input,
                &item.label,
                &item.detail,
                i == self.selected,
                width,
                theme,
            );
            buf.set_style(row, line.style);
            buf.set_line(row.x, row.y, &line, row.width);
        }
        let before = self.input[start..cur].width();
        let cx = (inner.x + 2 + before as u16).min(inner.right() - 1);
        frame.set_cursor_position(Position { x: cx, y: inner.y });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn render_picker(p: &mut Picker, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let theme = Theme::new(true);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let area = f.area();
            p.render(f, area, &theme);
        })
        .unwrap();
        term.backend().buffer().clone()
    }

    #[test]
    fn filename_hit_beats_path_hit() {
        let by_name = rank("ed", "crates/skink-ui/src/editor.rs").unwrap();
        let by_path = rank("ed", "src/doc.rs").unwrap_or(0);
        assert!(by_name >= 10_000 + by_path, "{by_name} vs {by_path}");
        // "ed" is no subsequence of doc.rs path segments... it is in "src/doc.rs"? e? no 'e' at all.
        assert_eq!(rank("ed", "src/doc.rs"), None);
    }

    #[test]
    fn subsequence_miss_and_prefix_bonus() {
        assert_eq!(rank("xyz", "editor.rs"), None);
        let a = rank("ed", "editor.rs").unwrap();
        let b = rank("ed", "xeditor.rs").unwrap();
        assert!(a > b, "{a} > {b}");
        let (_, pos) = rank_positions("ed", "editor.rs").unwrap();
        assert_eq!(pos, vec![0, 1]);
    }

    #[test]
    fn picker_render_hits_and_item_at_ranked() {
        let mut p = Picker::new(
            "files",
            vec![
                PickerItem::with_detail("alpha.rs", "src", "alpha.rs"),
                PickerItem::with_detail("beta.rs", "src", "beta.rs"),
                PickerItem::new("gamma.rs", "gamma.rs"),
            ],
        );
        p.type_str("a"); // all contain a; order by score
        let buf = render_picker(&mut p, 80, 24);
        assert!(!p.hits.is_empty(), "render must populate hits");
        // item_at uses the stored rects, and returns ranked indices.
        for (rect, ranked_idx) in p.hits.clone() {
            let pos = Position {
                x: rect.x + 1,
                y: rect.y,
            };
            assert_eq!(p.item_at(pos), Some(ranked_idx));
        }
        assert_eq!(p.item_at(Position { x: 0, y: 0 }), None);
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("move"), "footer hint missing:\n{text}");
        // select clamps to the ranked list.
        assert!(p.contains(Position { x: 4, y: 8 }));
        assert!(!p.contains(Position { x: 0, y: 0 }));
        p.select(999);
        assert_eq!(p.selected, p.ranked.len() - 1);
        p.select(0);
        assert_eq!(p.selected, 0);
    }

    #[test]
    fn picker_select_clamps_empty() {
        let mut p = Picker::new("none", vec![]);
        p.select(3);
        assert_eq!(p.selected, 0);
        assert_eq!(p.item_at(Position { x: 1, y: 1 }), None);
    }

    fn many(n: usize) -> Vec<PickerItem> {
        (0..n)
            .map(|i| PickerItem::new(format!("item{i:02}"), format!("v{i}")))
            .collect()
    }

    #[test]
    fn picker_page_clamps_instead_of_wrapping() {
        // Before any render one page is the old ±5 fallback.
        let mut p = Picker::new("t", many(20));
        p.page(1);
        assert_eq!(p.selected, 5);
        p.page(100);
        assert_eq!(p.selected, 19);
        p.page(1); // at the end: stays, never wraps
        assert_eq!(p.selected, 19);
        p.page(-100);
        assert_eq!(p.selected, 0);
        p.page(-1);
        assert_eq!(p.selected, 0);
        // After a render the page is the visible row count (5 at h=12:
        // picker height 10, inner 8, minus input, rule and footer rows).
        let mut p = Picker::new("t", many(20));
        render_picker(&mut p, 80, 12);
        p.page(1);
        assert_eq!(p.selected, 5);
        p.page(1);
        assert_eq!(p.selected, 10);
        p.page(2);
        assert_eq!(p.selected, 19); // clamped
        // move_sel still wraps for Up/Down.
        p.move_sel(1);
        assert_eq!(p.selected, 0);
    }

    #[test]
    fn picker_cursor_insert_delete_home_end() {
        let mut p = Picker::new("t", many(3));
        p.type_str("abcd");
        assert_eq!((p.input.as_str(), p.cursor()), ("abcd", 4));
        p.move_cursor(-2);
        assert_eq!(p.cursor(), 2);
        p.backspace(); // deletes 'b' before the cursor
        assert_eq!((p.input.as_str(), p.cursor()), ("acd", 1));
        p.type_str("XY"); // paste inserts at the cursor
        assert_eq!((p.input.as_str(), p.cursor()), ("aXYcd", 3));
        p.delete(); // deletes 'c' at the cursor
        assert_eq!((p.input.as_str(), p.cursor()), ("aXYd", 3));
        p.cursor_home();
        assert_eq!(p.cursor(), 0);
        p.backspace(); // no-op at 0
        assert_eq!(p.input, "aXYd");
        p.delete();
        assert_eq!(p.input, "XYd");
        p.cursor_end();
        p.move_cursor(99);
        assert_eq!(p.cursor(), 3);
        p.move_cursor(-99);
        assert_eq!(p.cursor(), 0);
        p.delete();
        p.delete();
        p.delete();
        assert_eq!((p.input.as_str(), p.cursor()), ("", 0));
        p.delete(); // no-op when empty
        p.backspace();
        assert_eq!(p.input, "");
        // Typing resets the selection via rerank, cursor moves do not.
        p.type_str("item");
        p.move_sel(1);
        let sel = p.selected;
        p.move_cursor(-1);
        assert_eq!(p.selected, sel);
        p.type_str("0");
        assert_eq!(p.selected, 0);
    }

    fn render_with_cursor(p: &mut Picker, w: u16, h: u16) -> (ratatui::buffer::Buffer, Position) {
        use ratatui::backend::Backend as _;
        let theme = Theme::new(true);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let area = f.area();
            p.render(f, area, &theme);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        (buf, term.backend_mut().get_cursor_position().unwrap())
    }

    #[test]
    fn picker_render_sets_frame_cursor_at_cursor() {
        let mut p = Picker::new("t", vec![PickerItem::new("hello.rs", "hello.rs")]);
        p.type_str("hello");
        p.move_cursor(-2); // cursor after "hel"
        let (_buf, cur) = render_with_cursor(&mut p, 80, 24);
        // Picker is 72 wide centered in 80 (x=4, inner x=5, "> " then
        // text at x=7), 6 tall centered in 24 (y=9, inner y=10).
        assert_eq!(cur, Position { x: 10, y: 10 });
    }

    #[test]
    fn picker_input_window_shows_slice_around_cursor() {
        let mut p = Picker::new("t", vec![PickerItem::new("x", "x")]);
        p.type_str("0123456789abcdefghij0123456789"); // 30 chars, cursor at end
        let (buf, cur) = render_with_cursor(&mut p, 30, 24);
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(
            text.contains("v0123456789") || text.contains("0123456789"),
            "{text}"
        );
        assert!(
            !text.contains("> 0123"),
            "head must be scrolled off:\n{text}"
        );
        // Inner width 24 (picker 26 wide at x=2, inner x=3); tail window
        // leaves the cursor in the last inner column, on the border-free
        // cell: x = 3 + 2 + 21 = 26, y = inner y = 10.
        assert_eq!(cur, Position { x: 26, y: 10 });
        // Home scrolls back to the head and the cursor to the prompt.
        p.cursor_home();
        let (buf, cur) = render_with_cursor(&mut p, 30, 24);
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("> 0123456789"), "{text}");
        assert_eq!(cur, Position { x: 5, y: 10 });
    }

    #[test]
    fn picker_empty_state_shows_no_matches() {
        let mut p = Picker::new("t", vec![PickerItem::new("alpha.rs", "alpha.rs")]);
        p.type_str("zzz");
        assert!(p.ranked.is_empty());
        let buf = render_picker(&mut p, 80, 24);
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("no matches"), "{text}");
    }

    #[test]
    fn picker_bolds_matched_chars_on_unselected_row() {
        let mut p = Picker::new(
            "t",
            vec![
                PickerItem::new("editor.rs", "editor.rs"),
                PickerItem::new("medal.rs", "medal.rs"),
            ],
        );
        p.type_str("ed");
        let buf = render_picker(&mut p, 80, 24);
        // Find "medal.rs" (the unselected second row: selected rows are
        // bold wholesale, so matched-bold is only visible here).
        let w = usize::from(buf.area().width);
        let mut at = None;
        'outer: for y in 0..buf.area().height {
            for x in 0..buf.area().width {
                let cell = &buf.content()[usize::from(y) * w + usize::from(x)];
                if cell.symbol() == "m"
                    && (x..x + 8).all(|cx| {
                        buf.content()[usize::from(y) * w + usize::from(cx)].symbol()
                            == "medal.rs"
                                .chars()
                                .nth(usize::from(cx - x))
                                .unwrap()
                                .to_string()
                    })
                {
                    at = Some((x, y));
                    break 'outer;
                }
            }
        }
        let (x, y) = at.expect("medal.rs rendered");
        let bold = |dx: u16| {
            buf.content()[usize::from(y) * w + usize::from(x + dx)]
                .modifier
                .contains(Modifier::BOLD)
        };
        assert!(!bold(0), "'m' unmatched must not be bold");
        assert!(bold(1), "'e' matched must be bold");
        assert!(bold(2), "'d' matched must be bold");
        assert!(!bold(3), "'a' unmatched must not be bold");
    }

    #[test]
    fn picker_rerank_and_wrap() {
        let mut p = Picker::new(
            "files",
            vec![
                PickerItem::new("src/doc.rs", "src/doc.rs"),
                PickerItem::new("editor.rs", "editor.rs"),
                PickerItem::new("main.rs", "main.rs"),
            ],
        );
        p.type_str("ed\n"); // control char filtered
        assert_eq!(p.input, "ed");
        assert_eq!(p.selected_item().unwrap().label, "editor.rs");
        p.move_sel(-1); // wraps to last ranked
        assert_eq!(p.selected, p.ranked.len() - 1);
        p.backspace();
        p.backspace();
        assert_eq!(p.ranked.len(), 3);
    }

    fn screen(buf: &ratatui::buffer::Buffer) -> Vec<String> {
        buf.content()
            .chunks(usize::from(buf.area().width))
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    #[test]
    fn positions_are_char_positions_of_the_original_text() {
        for (query, text, want) in [
            ("b", "\u{130}b", vec![1]), // lower-casing U+130 gives two chars
            ("\u{c9}t", "\u{e9}T", vec![0, 1]),
            ("σ", "οδος Σ", vec![5]),
            ("ς", "Σ", vec![0]),
        ] {
            assert_eq!(
                rank_positions(query, text).unwrap().1,
                want,
                "{query} {text}"
            );
        }
    }

    #[test]
    fn label_hits_come_before_detail_hits() {
        let mut p = Picker::new(
            "t",
            vec![
                PickerItem::with_detail("zzz", "src/model.rs", "1"),
                PickerItem::new("a model", "2"),
            ],
        );
        p.type_str("model");
        assert_eq!(p.ranked, [1, 0]);
    }

    #[test]
    fn scrolling_keeps_its_place() {
        let mut p = Picker::new("t", many(20));
        let first = |p: &mut Picker| {
            let rows = screen(&render_picker(p, 40, 12));
            let row = rows.iter().find(|r| r.contains("item")).unwrap().clone();
            row[row.find("item").unwrap()..][..6].to_string()
        };
        p.select(12);
        assert_eq!(first(&mut p), "item08");
        p.move_sel(-1); // moves inside the window
        assert_eq!(first(&mut p), "item08");
        p.select(2);
        assert_eq!(first(&mut p), "item02");
        let rows = screen(&render_picker(&mut p, 40, 12)).join("\n");
        assert!(rows.contains("3/20"), "{rows}");
    }

    #[test]
    fn set_items_keeps_text_and_selected_value() {
        let mut p = Picker::new("t", many(5));
        p.type_str("item");
        p.select(3);
        p.set_items(many(9).into_iter().rev().collect());
        assert_eq!(p.input, "item");
        assert_eq!(p.selected_item().unwrap().value, "v3");
        p.set_items(many(2));
        assert_eq!(p.selected, 0);
        p.empty = "nothing yet".to_string();
        p.set_items(Vec::new());
        let text = screen(&render_picker(&mut p, 60, 20)).join("\n");
        assert!(text.contains("nothing yet"), "{text}");
    }

    #[test]
    fn rows_fit_their_width() {
        let theme = Theme::new(true);
        for (label, detail, width, want) in [
            (
                "a title that goes on and on",
                "Codex · 2m",
                32,
                "  a title that goes o…  Codex …",
            ),
            ("open", "a file", 20, "  open       a file"),
            ("crates/ui/src/editor.rs", "", 14, "  …c/editor.rs"),
            ("a long session title", "x", 10, "  a long …"),
            (
                "\u{4e16}\u{754c}\u{4e16}\u{754c}",
                "",
                7,
                "  \u{4e16}\u{754c}…",
            ),
            ("two\nlines", "", 20, "  two lines"),
            ("x", "y", 0, "  "),
        ] {
            let line = row_line("", label, detail, false, width, &theme);
            assert_eq!(line.to_string(), want, "{label}");
        }
    }

    #[test]
    fn wide_input_and_tiny_areas() {
        let mut p = Picker::new("t", many(70_000));
        p.type_str("\u{4e16}\u{754c}e\u{301}");
        p.backspace();
        assert_eq!(p.input, "\u{4e16}\u{754c}");
        let (_, cur) = render_with_cursor(&mut p, 80, 24);
        assert_eq!(cur.x, 11);
        p.backspace();
        p.backspace();
        for w in 0..8 {
            for h in 0..8 {
                render_picker(&mut p, w, h);
            }
        }
    }
}
