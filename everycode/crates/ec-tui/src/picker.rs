//! Fuzzy modal picker. Pattern ported from skink-ui (MIT/Apache-2.0),
//! simplified: filename match beats whole-label match; rerank on input change.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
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
    /// Matched-char positions per ranked item (aligned with `ranked`);
    /// label positions, empty when the match came from the detail.
    ranked_pos: Vec<Vec<usize>>,
    /// Cursor as a char index into `input`; see `cursor()`.
    cursor: usize,
    /// List rows visible at the last render (page size); 0 = never rendered.
    visible_rows: usize,
    /// (row rect, ranked index) per visible row, filled by `render`.
    hits: Vec<(Rect, usize)>,
}

fn prepare(query: &str) -> Vec<char> {
    query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Score + matched char positions of `query` in `text` (lower-cased).
/// A hit in the file name scores 10000+; a whole-label hit scores that
/// alignment alone. Alignment: +1/char, +6 at position 0, +3 at a word
/// start, +4 for a contiguous run.
pub fn rank_positions(query: &str, text: &str) -> Option<(i64, Vec<usize>)> {
    let q = prepare(query);
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let name_start = t
        .iter()
        .rposition(|c| *c == '/' || *c == '\\')
        .map_or(0, |i| i + 1);
    if let Some((s, pos)) = best_alignment(&q, &t[name_start..]) {
        let pos = pos.into_iter().map(|i| i + name_start).collect();
        return Some((10_000 + s, pos));
    }
    best_alignment(&q, &t)
}

pub fn rank(query: &str, text: &str) -> Option<i64> {
    rank_positions(query, text).map(|(s, _)| s)
}

fn best_alignment(q: &[char], t: &[char]) -> Option<(i64, Vec<usize>)> {
    (0..t.len())
        .filter(|&s| t[s] == q[0])
        .filter_map(|s| align_from(q, t, s))
        .max_by_key(|(s, _)| *s)
}

fn align_from(q: &[char], t: &[char], start: usize) -> Option<(i64, Vec<usize>)> {
    let (mut qi, mut score, mut prev) = (0usize, 0i64, None::<usize>);
    let mut pos = Vec::with_capacity(q.len());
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
        pos.push(i);
        qi += 1;
    }
    (qi == q.len()).then_some((score, pos))
}

/// Truncate `s` to at most `max` columns, ending in `…` when cut.
/// Returns the display string and how many of its leading chars are
/// real (not the trailing `…`), so match positions map onto the prefix.
fn ellipsize_cut(s: &str, max: usize) -> (String, usize) {
    if max == 0 {
        return (String::new(), 0);
    }
    if s.width() <= max {
        return (s.to_string(), s.chars().count());
    }
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    let kept = out.chars().count();
    out.push('…');
    (out, kept)
}

fn ellipsize(s: &str, max: usize) -> String {
    ellipsize_cut(s, max).0
}

/// Byte index of char `char_idx` in `s` (`s.len()` past the end).
fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<PickerItem>) -> Self {
        let ranked: Vec<usize> = (0..items.len()).collect();
        let ranked_pos = vec![Vec::new(); items.len()];
        Self {
            title: title.into(),
            input: String::new(),
            items,
            selected: 0,
            ranked,
            ranked_pos,
            cursor: 0,
            visible_rows: 0,
            hits: Vec::new(),
        }
    }

    pub fn rerank(&mut self) {
        let mut scored: Vec<(i64, usize, Vec<usize>)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                if let Some((s, pos)) = rank_positions(&self.input, &it.label) {
                    Some((s, i, pos))
                } else {
                    rank(&self.input, &it.detail).map(|s| (s, i, Vec::new()))
                }
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let (ranked, ranked_pos): (Vec<_>, Vec<_>) =
            scored.into_iter().map(|(_, i, p)| (i, p)).unzip();
        self.ranked = ranked;
        self.ranked_pos = ranked_pos;
        self.selected = 0;
    }

    /// Cursor position as a char index into `input`.
    pub fn cursor(&self) -> usize {
        self.cursor.min(self.input.chars().count())
    }

    fn clamp_cursor(&mut self) -> usize {
        self.cursor = self.cursor();
        self.cursor
    }

    /// Move the cursor by `delta` chars, clamped to the input.
    pub fn move_cursor(&mut self, delta: isize) {
        let n = self.input.chars().count() as isize;
        self.cursor = (self.clamp_cursor() as isize + delta).clamp(0, n) as usize;
    }

    pub fn cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn cursor_end(&mut self) {
        self.cursor = self.input.chars().count();
    }

    /// Insert printable text (control chars filtered) at the cursor
    /// (paste included), advancing it, then one rerank.
    pub fn type_str(&mut self, s: &str) {
        let ins: String = s.chars().filter(|c| !c.is_control()).collect();
        if ins.is_empty() {
            return;
        }
        let cur = self.clamp_cursor();
        let at = char_to_byte(&self.input, cur);
        self.input.insert_str(at, &ins);
        self.cursor += ins.chars().count();
        self.rerank();
    }

    /// Delete the char before the cursor, then rerank.
    pub fn backspace(&mut self) {
        let cur = self.clamp_cursor();
        if cur == 0 {
            return;
        }
        let at = char_to_byte(&self.input, cur - 1);
        self.input.remove(at);
        self.cursor = cur - 1;
        self.rerank();
    }

    /// Delete the char at the cursor, then rerank.
    pub fn delete(&mut self) {
        let cur = self.clamp_cursor();
        if cur >= self.input.chars().count() {
            return;
        }
        let at = char_to_byte(&self.input, cur);
        self.input.remove(at);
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
        // Centered modal: at most 72 wide, at least 2 cols of margin.
        let width = 72u16
            .min(area.width.saturating_sub(4).max(area.width.min(4)))
            .min(area.width.max(1));
        let height = (self.ranked.len() as u16 + 5).min(area.height.saturating_sub(2).max(5));
        let height = height.min(area.height.max(1));
        let rect = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, rect);
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.purple())
            .style(Style::new().bg(theme.c(theme.bg_popup)))
            .title(Line::from(Span::styled(
                format!(" {} ", self.title),
                theme.purple(),
            )));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        self.hits.clear();
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let input_row = Rect { height: 1, ..inner };
        // Horizontal window around the cursor: the slice of input that
        // fits after "> ", never clipping the cursor cell itself.
        let cur = self.clamp_cursor();
        let chars: Vec<char> = self.input.chars().collect();
        let cw = |c: char| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        let budget = (inner.width as usize).saturating_sub(2);
        let mut start = 0usize;
        while start < cur
            && chars[start..cur].iter().map(|&c| cw(c)).sum::<usize>() > budget.saturating_sub(1)
        {
            start += 1;
        }
        let mut end = cur;
        let mut w: usize = chars[start..cur].iter().map(|&c| cw(c)).sum();
        while end < chars.len() {
            let cwc = cw(chars[end]);
            if w + cwc > budget {
                break;
            }
            w += cwc;
            end += 1;
        }
        let shown: String = chars[start..end].iter().collect();
        let before: usize = chars[start..cur].iter().map(|&c| cw(c)).sum();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("> ", theme.purple()),
                Span::styled(shown, theme.fg()),
            ])),
            input_row,
        );
        let cx = (inner.x + 2 + before as u16).min(inner.right().saturating_sub(1));
        frame.set_cursor_position(Position { x: cx, y: inner.y });
        // Footer only when there is a row to spare for it.
        let footer = inner.height >= 3;
        let list_rows = inner.height - 1 - if footer { 1 } else { 0 };
        self.visible_rows = list_rows as usize;
        // Keep the selection visible without extra scroll state.
        let show = (list_rows as usize).min(self.ranked.len());
        let start = if self.selected >= show && show > 0 {
            self.selected + 1 - show
        } else {
            0
        };
        let start = start.min(self.ranked.len().saturating_sub(show));
        let avail = inner.width as usize;
        if self.ranked.is_empty() && list_rows >= 1 {
            let row = Rect {
                y: inner.y + 1,
                height: 1,
                ..inner
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "no matches",
                    Style::new()
                        .fg(theme.c(theme.dim))
                        .bg(theme.c(theme.bg_popup)),
                ))),
                row,
            );
        }
        for a in 0..show {
            let i = start + a;
            let row = Rect {
                y: inner.y + 1 + a as u16,
                height: 1,
                ..inner
            };
            self.hits.push((row, i));
            let item = &self.items[self.ranked[i]];
            let selected = i == self.selected;
            let marker = if selected { "▸ " } else { "  " };
            let marker_chars = marker.chars().count();
            let (label, kept) = ellipsize_cut(&format!("{marker}{}", item.label), avail);
            let used = label.width();
            let detail = if item.detail.is_empty() || used >= avail {
                String::new()
            } else {
                ellipsize(&format!("  {}", item.detail), avail - used)
            };
            let bg = theme.c(if selected {
                theme.bg_sel
            } else {
                theme.bg_popup
            });
            let mut label_style = Style::new()
                .fg(theme.c(if selected { theme.fg } else { theme.dim }))
                .bg(bg);
            if selected {
                label_style = label_style.add_modifier(Modifier::BOLD);
            }
            let hit_style = label_style.add_modifier(Modifier::BOLD);
            // Matched chars (from rerank) in bold; positions are label
            // char indices, shifted by the marker, valid up to the
            // ellipsization cut (the prefix is never reordered).
            let positions: &[usize] = self.ranked_pos.get(i).map_or(&[], Vec::as_slice);
            let mut spans: Vec<Span> = Vec::new();
            let mut run = String::new();
            let mut run_hit: Option<bool> = None;
            for (ci, c) in label.chars().enumerate() {
                let hit = ci >= marker_chars
                    && ci - marker_chars < kept.saturating_sub(marker_chars)
                    && positions.contains(&(ci - marker_chars));
                match run_hit {
                    Some(h) if h == hit => run.push(c),
                    _ => {
                        if let Some(h) = run_hit.take() {
                            spans.push(Span::styled(
                                std::mem::take(&mut run),
                                if h { hit_style } else { label_style },
                            ));
                        }
                        run.push(c);
                        run_hit = Some(hit);
                    }
                }
            }
            if let Some(h) = run_hit {
                spans.push(Span::styled(run, if h { hit_style } else { label_style }));
            }
            let detail_style = Style::new().fg(theme.c(theme.dim)).bg(bg);
            spans.push(Span::styled(detail, detail_style));
            frame.render_widget(
                Paragraph::new(Line::from(spans)).style(Style::new().bg(bg)),
                row,
            );
        }
        if footer {
            let foot = Rect {
                y: inner.y + inner.height - 1,
                height: 1,
                ..inner
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    ellipsize("↑↓ move · enter pick · esc close", avail),
                    Style::new()
                        .fg(theme.c(theme.dim))
                        .bg(theme.c(theme.bg_popup)),
                )))
                .style(Style::new().bg(theme.c(theme.bg_popup))),
                foot,
            );
        }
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
        // After a render the page is the visible row count (6 at h=12:
        // picker height 10, inner 8, minus input and footer rows).
        let mut p = Picker::new("t", many(20));
        render_picker(&mut p, 80, 12);
        p.page(1);
        assert_eq!(p.selected, 6);
        p.page(1);
        assert_eq!(p.selected, 12);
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
}
