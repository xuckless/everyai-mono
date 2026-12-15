//! Multiline composer: text + char-index cursor + selection + undo, with
//! display-width wrapping and a real terminal cursor.
//!
//! Text math ported from Skink's editor (`crates/skink-core/src/editor.rs`,
//! MIT/Apache-2.0): the 3-class word motion (`class()` below), collapse-to-edge
//! on plain left/right, and insert-replaces-selection. Differences from
//! Skink, per the composer spec: positions are plain char indices (no
//! grapheme snapping, no multi-cursor), Home/End are logical-line
//! start/end (no first-nonblank toggle), and Up/Down recompute the char
//! column from the cursor each move (no remembered want-column).
//!
//! All wrapping decisions (render, `char_at`, `height_for`) share the one
//! [`Composer::wrapped_rows`] walk: explicit `\n` breaks a row, a char wider
//! than the remaining cells breaks before it (never split), zero-width and
//! control chars occupy no cell.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

const MAX_UNDO: usize = 100;
const TAB_WIDTH: usize = 4;
const MIN_HEIGHT: u16 = 3;
const MAX_HEIGHT: u16 = 10;

/// One display row of wrapped text. `end` is the char index one past the
/// last char drawn in the row (`\n` index for newline-terminated rows, the
/// next row's first char for wrapped rows, text length for the final row)
/// — so a click past the row's text maps to `end`. `newline` distinguishes
/// the two cursor-at-`end` cases (see `cursor_row_col`).
struct Row {
    end: usize,
    newline: bool,
    /// (char idx, char, display width, display col) per drawn char.
    cells: Vec<(usize, char, usize, usize)>,
}

type Snapshot = (String, usize, Option<usize>);

#[derive(Debug)]
pub struct Composer {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// True while consecutive `insert_char` calls form one undo step.
    typing_run: bool,
}

impl PartialEq<&str> for Composer {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<str> for Composer {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<String> for Composer {
    fn eq(&self, other: &String) -> bool {
        &self.text == other
    }
}

impl Default for Composer {
    fn default() -> Self {
        Self::new()
    }
}

/// Display width of one char: control and zero-width chars draw nothing.
fn char_width(c: char) -> usize {
    if c == '\n' || c.is_control() {
        0
    } else {
        UnicodeWidthChar::width(c).unwrap_or(0)
    }
}

/// Skink's word classes: 0 = alphanumeric/`_`, 1 = whitespace, 2 = other.
fn class(c: char) -> u8 {
    if c.is_alphanumeric() || c == '_' {
        0
    } else if c.is_whitespace() {
        1
    } else {
        2
    }
}

fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && class(chars[i - 1]) == 1 {
        i -= 1;
    }
    if let Some(&c) = i.checked_sub(1).and_then(|j| chars.get(j)) {
        let k = class(c);
        while i > 0 && class(chars[i - 1]) == k {
            i -= 1;
        }
    }
    i
}

fn word_right(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && class(chars[i]) == 1 {
        i += 1;
    }
    if let Some(&c) = chars.get(i) {
        let k = class(c);
        while i < chars.len() && class(chars[i]) == k {
            i += 1;
        }
    }
    i
}

fn line_start(chars: &[char], idx: usize) -> usize {
    let mut i = idx.min(chars.len());
    while i > 0 && chars[i - 1] != '\n' {
        i -= 1;
    }
    i
}

fn line_end(chars: &[char], idx: usize) -> usize {
    let mut i = idx.min(chars.len());
    while i < chars.len() && chars[i] != '\n' {
        i += 1;
    }
    i
}

/// Expand tabs to the next multiple-of-`TAB_WIDTH` display column, drop other
/// control chars, keep `\n` (`\r\n` and lone `\r` normalize to `\n`).
/// `start_col` is the display column the string is inserted at.
fn expand(s: &str, start_col: usize) -> String {
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut col = start_col;
    for c in normalized.chars() {
        match c {
            '\n' => {
                out.push(c);
                col = 0;
            }
            '\t' => {
                let n = TAB_WIDTH - col % TAB_WIDTH;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            _ if c.is_control() => {}
            _ => {
                out.push(c);
                col += char_width(c);
            }
        }
    }
    out
}

impl Composer {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing_run: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Empty the composer as one undoable edit (no-op when already empty).
    pub fn clear(&mut self) {
        if self.text.is_empty() {
            self.cursor = 0;
            self.anchor = None;
            return;
        }
        self.push_undo();
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
        self.typing_run = false;
    }

    /// Replace the whole text (draft reload): cursor to end, undo/redo and
    /// selection cleared. The text is taken verbatim.
    pub fn set_text(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = s.chars().count();
        self.anchor = None;
        self.undo.clear();
        self.redo.clear();
        self.typing_run = false;
    }

    /// Insert one char, replacing any selection. `'\n'` inserts a newline;
    /// `'\t'` inserts spaces to the next multiple-of-4 display column; other
    /// control chars are dropped. Consecutive calls coalesce into one undo
    /// step while the typing run lasts.
    pub fn insert_char(&mut self, c: char) {
        if c != '\n' && c != '\t' && c.is_control() {
            return;
        }
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let repl = if c == '\t' {
            " ".repeat(TAB_WIDTH - self.display_col_at(range.start) % TAB_WIDTH)
        } else {
            c.to_string()
        };
        self.edit(range, &repl, true);
    }

    /// Insert a string (paste): one undo step, `\n` kept, tabs expanded to
    /// the next multiple-of-4 display column, other control chars dropped.
    /// An empty result is a no-op (the selection survives).
    pub fn insert_str(&mut self, s: &str) {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let repl = expand(s, self.display_col_at(range.start));
        if repl.is_empty() {
            return;
        }
        self.edit(range, &repl, false);
    }

    pub fn backspace(&mut self) {
        match self.selection() {
            Some(r) => self.edit(r, "", false),
            None if self.cursor > 0 => {
                let at = self.cursor;
                self.edit(at - 1..at, "", false);
            }
            None => {}
        }
    }

    pub fn delete(&mut self) {
        match self.selection() {
            Some(r) => self.edit(r, "", false),
            None if self.cursor < self.text.chars().count() => {
                let at = self.cursor;
                self.edit(at..at + 1, "", false);
            }
            None => {}
        }
    }

    pub fn move_left(&mut self, select: bool) {
        if !select && let Some(r) = self.selection() {
            return self.move_to(r.start, false);
        }
        self.move_to(self.cursor.saturating_sub(1), select);
    }

    pub fn move_right(&mut self, select: bool) {
        if !select && let Some(r) = self.selection() {
            return self.move_to(r.end, false);
        }
        let target = (self.cursor + 1).min(self.text.chars().count());
        self.move_to(target, select);
    }

    pub fn move_word_left(&mut self, select: bool) {
        let chars = self.chars();
        let target = word_left(&chars, self.cursor);
        self.move_to(target, select);
    }

    pub fn move_word_right(&mut self, select: bool) {
        let chars = self.chars();
        let target = word_right(&chars, self.cursor);
        self.move_to(target, select);
    }

    /// Logical-line start (not first-nonblank).
    pub fn move_home(&mut self, select: bool) {
        let target = line_start(&self.chars(), self.cursor);
        self.move_to(target, select);
    }

    /// Logical-line end (the `\n`, or text end).
    pub fn move_end(&mut self, select: bool) {
        let target = line_end(&self.chars(), self.cursor);
        self.move_to(target, select);
    }

    /// Same char-column in the previous logical line, clamped to its length.
    /// On the first line this is a no-op.
    pub fn move_up(&mut self, select: bool) {
        let chars = self.chars();
        let start = line_start(&chars, self.cursor);
        if start == 0 {
            return self.move_to(self.cursor, select);
        }
        let col = self.cursor - start;
        let prev_end = start - 1; // the '\n'
        let prev_start = line_start(&chars, prev_end);
        let target = prev_start + col.min(prev_end - prev_start);
        self.move_to(target, select);
    }

    /// Same char-column in the next logical line, clamped to its length.
    /// On the last line this is a no-op.
    pub fn move_down(&mut self, select: bool) {
        let chars = self.chars();
        let end = line_end(&chars, self.cursor);
        if end >= chars.len() {
            return self.move_to(self.cursor, select);
        }
        let col = self.cursor - line_start(&chars, self.cursor);
        let next_start = end + 1;
        let next_end = line_end(&chars, next_start);
        let target = next_start + col.min(next_end - next_start);
        self.move_to(target, select);
    }

    /// Move the cursor to `pos` (clamped). With `select`, the anchor is
    /// kept/established at the old cursor (mouse drag); otherwise cleared.
    pub fn set_cursor(&mut self, pos: usize, select: bool) {
        let target = pos.min(self.text.chars().count());
        self.move_to(target, select);
    }

    pub fn select_all(&mut self) {
        self.typing_run = false;
        self.anchor = Some(0);
        self.cursor = self.text.chars().count();
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|&a| a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<String> {
        let r = self.selection()?;
        Some(
            self.text
                .chars()
                .skip(r.start)
                .take(r.end - r.start)
                .collect(),
        )
    }

    /// Delete the selection as one undo step; false when there is none.
    pub fn delete_selection(&mut self) -> bool {
        match self.selection() {
            Some(r) => {
                self.edit(r, "", false);
                true
            }
            None => false,
        }
    }

    /// Mouse cell → char index, using the same wrap walk (and cursor scroll)
    /// as [`render`](Self::render). Border cells and cells outside `area`
    /// return `None`; a cell past a row's text maps to that row's end.
    pub fn char_at(&self, area: Rect, pos: Position) -> Option<usize> {
        if area.width < 2 || area.height < 2 {
            return None;
        }
        let right = area.x + area.width - 1;
        let bottom = area.y + area.height - 1;
        if pos.x <= area.x || pos.x >= right || pos.y <= area.y || pos.y >= bottom {
            return None;
        }
        let inner_w = (area.width - 2) as usize;
        let inner_h = (area.height - 2) as usize;
        let rows = wrapped_rows(&self.text, inner_w);
        let (cursor_row, _) = cursor_row_col(&rows, self.cursor);
        let offset = scroll_offset(cursor_row, inner_h);
        let row_idx = offset + (pos.y - area.y - 1) as usize;
        let Some(row) = rows.get(row_idx) else {
            return Some(self.text.chars().count());
        };
        let click_col = (pos.x - area.x - 1) as usize;
        for &(idx, _c, w, col) in &row.cells {
            if click_col >= col && click_col < col + w {
                return Some(idx);
            }
        }
        Some(row.end)
    }

    /// Box height for the given total width: wrapped rows + 2 border rows,
    /// clamped to 3..=10.
    pub fn height_for(&self, width: u16) -> u16 {
        let inner = width.saturating_sub(2) as usize;
        if inner == 0 {
            return MIN_HEIGHT;
        }
        let rows = wrapped_rows(&self.text, inner).len() as u16;
        rows.saturating_add(2).clamp(MIN_HEIGHT, MAX_HEIGHT)
    }

    pub fn undo(&mut self) -> bool {
        let Some(snap) = self.undo.pop() else {
            return false;
        };
        let cur = self.snapshot();
        push_capped(&mut self.redo, cur);
        self.restore(snap);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(snap) = self.redo.pop() else {
            return false;
        };
        let cur = self.snapshot();
        push_capped(&mut self.undo, cur);
        self.restore(snap);
        true
    }

    /// Rounded purple border with `title` (used verbatim — pad it with
    /// spaces if wanted), wrapped text, `bg_sel` selection cells, and the
    /// real terminal cursor on the cursor's display cell. When wrapped rows
    /// exceed the box, the window scrolls so the cursor row is visible.
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme, title: &str) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.purple())
            .title(Line::from(Span::styled(
                title.to_string(),
                theme.purple().add_modifier(Modifier::DIM),
            )));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let rows = wrapped_rows(&self.text, inner.width as usize);
        let (cursor_row, cursor_col) = cursor_row_col(&rows, self.cursor);
        let offset = scroll_offset(cursor_row, inner.height as usize);
        let sel = self.selection();
        let sel_style = theme.fg().bg(theme.c(theme.bg_sel));
        for (vi, row) in rows
            .iter()
            .skip(offset)
            .take(inner.height as usize)
            .enumerate()
        {
            let spans: Vec<Span> = row
                .cells
                .iter()
                .map(|&(idx, c, _w, _col)| {
                    let style = match &sel {
                        Some(r) if idx >= r.start && idx < r.end => sel_style,
                        _ => theme.fg(),
                    };
                    Span::styled(c.to_string(), style)
                })
                .collect();
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect {
                    x: inner.x,
                    y: inner.y + vi as u16,
                    width: inner.width,
                    height: 1,
                },
            );
        }
        let cx = inner
            .x
            .saturating_add(cursor_col.min(u16::MAX as usize) as u16)
            .min(area.x + area.width - 1);
        let cy = inner.y + (cursor_row - offset) as u16;
        frame.set_cursor_position((cx, cy));
    }

    // ---- internals -------------------------------------------------------

    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    fn snapshot(&self) -> Snapshot {
        (self.text.clone(), self.cursor, self.anchor)
    }

    fn restore(&mut self, (text, cursor, anchor): Snapshot) {
        self.text = text;
        self.cursor = cursor;
        self.anchor = anchor;
        self.typing_run = false;
    }

    fn push_undo(&mut self) {
        let snap = self.snapshot();
        push_capped(&mut self.undo, snap);
        self.redo.clear();
    }

    /// Replace `range` (char indices) with `repl` as one edit. When
    /// `typing` and a typing run is open, no new undo snapshot is taken.
    fn edit(&mut self, range: Range<usize>, repl: &str, typing: bool) {
        if !(typing && self.typing_run) {
            self.push_undo();
        }
        let bs = self.byte_at(range.start);
        let be = self.byte_at(range.end);
        self.text.replace_range(bs..be, repl);
        self.cursor = range.start + repl.chars().count();
        self.anchor = None;
        self.typing_run = typing;
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn display_col_at(&self, char_idx: usize) -> usize {
        let chars = self.chars();
        let idx = char_idx.min(chars.len());
        let start = line_start(&chars, idx);
        chars[start..idx].iter().map(|&c| char_width(c)).sum()
    }

    fn move_to(&mut self, target: usize, select: bool) {
        self.typing_run = false;
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = target.min(self.text.chars().count());
    }
}

fn push_capped(stack: &mut Vec<Snapshot>, snap: Snapshot) {
    if stack.len() >= MAX_UNDO {
        stack.remove(0);
    }
    stack.push(snap);
}

/// The one wrap walk: `\n` ends a row; a char that does not fit the
/// remaining cells breaks before it (a char wider than the whole row is
/// placed anyway and clipped by the buffer); zero-width chars get no cell.
fn wrapped_rows(text: &str, inner_w: usize) -> Vec<Row> {
    let total = text.chars().count();
    if inner_w == 0 {
        return vec![Row {
            end: total,
            newline: false,
            cells: Vec::new(),
        }];
    }
    let mut rows = Vec::new();
    let mut col = 0usize;
    let mut cells: Vec<(usize, char, usize, usize)> = Vec::new();
    for (idx, c) in text.chars().enumerate() {
        if c == '\n' {
            rows.push(Row {
                end: idx,
                newline: true,
                cells: std::mem::take(&mut cells),
            });
            col = 0;
            continue;
        }
        let w = char_width(c);
        if w == 0 {
            continue;
        }
        if col + w > inner_w && col > 0 {
            rows.push(Row {
                end: idx,
                newline: false,
                cells: std::mem::take(&mut cells),
            });
            col = 0;
        }
        cells.push((idx, c, w, col));
        col += w;
    }
    rows.push(Row {
        end: total,
        newline: false,
        cells,
    });
    rows
}

/// (row, display col) of a char-index cursor. A cursor at a wrap boundary
/// belongs to the next row's col 0; at a `\n` it sits at the end of its row.
fn cursor_row_col(rows: &[Row], cursor: usize) -> (usize, usize) {
    for (i, row) in rows.iter().enumerate() {
        let last = i + 1 == rows.len();
        if cursor < row.end || (cursor == row.end && (row.newline || last)) {
            let col = row
                .cells
                .iter()
                .filter(|&&(idx, _c, _w, _col)| idx < cursor)
                .map(|&(_idx, _c, w, _col)| w)
                .sum();
            return (i, col);
        }
    }
    let last = rows.len().saturating_sub(1);
    let col = rows[last].cells.iter().map(|c| c.2).sum();
    (last, col)
}

/// First visible row: the smallest offset that keeps `cursor_row` on screen.
fn scroll_offset(cursor_row: usize, viewport: usize) -> usize {
    if viewport == 0 {
        cursor_row
    } else {
        cursor_row.saturating_sub(viewport - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{
        Terminal,
        backend::{Backend as _, TestBackend},
    };

    fn comp(text: &str) -> Composer {
        let mut c = Composer::new();
        c.set_text(text);
        c
    }

    /// Render into a TestBackend; returns (buffer cells, cursor position).
    fn drawn(c: &Composer, width: u16, height: u16) -> (Vec<ratatui::buffer::Cell>, Position) {
        let theme = Theme::new(true);
        let area = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let backend = TestBackend::new(width, height);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| c.render(f, area, &theme, " message "))
            .unwrap();
        let cells = term.backend().buffer().content().to_vec();
        let pos = term.backend_mut().get_cursor_position().unwrap();
        (cells, pos)
    }

    #[test]
    fn new_is_empty_at_zero() {
        let mut c = Composer::new();
        assert!(c.is_empty());
        assert_eq!(c.text(), "");
        assert_eq!(c.cursor(), 0);
        assert_eq!(c.selection(), None);
        assert!(!c.delete_selection());
        let mut c = Composer::new();
        c.undo();
        c.backspace();
        c.delete();
        assert!(c.is_empty());
    }

    #[test]
    fn editing_table() {
        // (name, steps, want text, want cursor, want selection)
        type Case = (
            &'static str,
            Box<dyn Fn(&mut Composer)>,
            &'static str,
            usize,
            Option<Range<usize>>,
        );
        let cases: Vec<Case> = vec![
            (
                "insert in middle",
                Box::new(|c| {
                    c.move_left(false);
                    c.insert_char('b');
                }),
                "hello worlbd",
                11,
                None,
            ),
            (
                "backspace in middle",
                Box::new(|c| {
                    c.move_left(false);
                    c.backspace();
                }),
                "hello word",
                9,
                None,
            ),
            (
                "delete in middle",
                Box::new(|c| {
                    c.move_left(false);
                    c.move_left(false);
                    c.delete();
                }),
                "hello word",
                9,
                None,
            ),
            (
                "backspace at start is a no-op",
                Box::new(|c| {
                    c.move_home(false);
                    c.backspace();
                }),
                "hello world",
                0,
                None,
            ),
            (
                "delete at end is a no-op",
                Box::new(|c| {
                    c.delete();
                }),
                "hello world",
                11,
                None,
            ),
            (
                "insert replaces a word selection",
                Box::new(|c| {
                    c.move_word_left(true);
                    c.insert_char('x');
                }),
                "hello x",
                7,
                None,
            ),
            (
                "plain left collapses selection to its start",
                Box::new(|c| {
                    c.select_all();
                    c.move_left(false);
                }),
                "hello world",
                0,
                None,
            ),
            (
                "plain right collapses selection to its end",
                Box::new(|c| {
                    c.select_all();
                    c.move_right(false);
                }),
                "hello world",
                11,
                None,
            ),
            (
                "left then select extends back",
                Box::new(|c| {
                    c.move_left(true);
                    c.move_left(true);
                }),
                "hello world",
                9,
                Some(9..11),
            ),
            (
                "home then end within the line",
                Box::new(|c| {
                    c.move_home(false);
                    c.move_end(false);
                }),
                "hello world",
                11,
                None,
            ),
            (
                "select all and delete selection",
                Box::new(|c| {
                    c.select_all();
                    assert!(c.delete_selection());
                }),
                "",
                0,
                None,
            ),
            (
                "backspace deletes the selection, not a char",
                Box::new(|c| {
                    c.select_all();
                    c.backspace();
                }),
                "",
                0,
                None,
            ),
            (
                "newline inserts a line break",
                Box::new(|c| {
                    c.move_left(false);
                    c.insert_char('\n');
                }),
                "hello worl\nd",
                11,
                None,
            ),
            (
                "tab pads to the next multiple of 4",
                Box::new(|c| {
                    c.insert_char('\t');
                }),
                "hello world ",
                12,
                None,
            ),
            (
                "other control chars are dropped",
                Box::new(|c| {
                    c.insert_char('\u{7}');
                    c.insert_char('\u{1b}');
                }),
                "hello world",
                11,
                None,
            ),
        ];
        for (name, steps, want, want_cursor, want_sel) in cases {
            // Every case starts from set_text: cursor at the end.
            let mut c = comp("hello world");
            steps(&mut c);
            assert_eq!(c.text(), want, "case {name}");
            assert_eq!(c.cursor(), want_cursor, "case {name}");
            assert_eq!(c.selection(), want_sel, "case {name}");
        }
    }

    #[test]
    fn word_motion_walks_the_three_classes() {
        // foo(SP2)++bar_baz(SP2)qux! — alnum, punctuation, alnum runs.
        let mut c = comp("foo  ++bar_baz  qux!");
        let lefts = [19usize, 16, 7, 5, 0];
        // from end: "!" run, "qux", "bar_baz", "++", "foo"
        for want in lefts {
            c.move_word_left(false);
            assert_eq!(c.cursor(), want);
        }
        let rights = [3usize, 7, 14, 19, 20];
        // "foo", "++", "bar_baz", "qux", "!"
        for want in rights {
            c.move_word_right(false);
            assert_eq!(c.cursor(), want);
        }
        // At the boundaries word motion stays put.
        c.move_word_right(false);
        assert_eq!(c.cursor(), 20);
        c.move_word_left(false);
        c.move_word_left(false);
        c.move_word_left(false);
        c.move_word_left(false);
        c.move_word_left(false);
        assert_eq!(c.cursor(), 0);
        c.move_word_left(false);
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn word_motion_selects() {
        let mut c = comp("one two");
        c.move_word_left(true);
        assert_eq!(c.selection(), Some(4..7));
        assert_eq!(c.selected_text().as_deref(), Some("two"));
    }

    #[test]
    fn home_end_are_per_logical_line() {
        let mut c = comp("ab\ncde\nf");
        // cursor at end of "f" line
        c.move_home(false);
        assert_eq!(c.cursor(), 7);
        c.move_end(false);
        assert_eq!(c.cursor(), 8);
        c.move_up(false);
        assert_eq!(c.cursor(), 4); // col was 1 in "f", lands col 1 of "cde"
        c.move_home(false);
        assert_eq!(c.cursor(), 3);
        c.move_end(false);
        assert_eq!(c.cursor(), 6);
        c.move_up(false);
        c.move_up(false);
        assert_eq!(c.cursor(), 2); // end of "ab" (col 3 clamped to 2)
        c.move_home(false);
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn up_down_keep_char_column_clamped() {
        let mut c = comp("abcde\nx\nabcde");
        assert_eq!(c.cursor(), 13);
        c.move_up(false);
        assert_eq!(c.cursor(), 7); // end of "x" (col 5 clamped to 1)
        c.move_up(false);
        assert_eq!(c.cursor(), 1); // column recomputed from "x": col 1
        c.move_down(false);
        assert_eq!(c.cursor(), 7);
        c.move_down(false);
        assert_eq!(c.cursor(), 9); // col 1 of the last line (recomputed)
        // Down on the last line is a no-op (same line, same column).
        c.move_down(false);
        assert_eq!(c.cursor(), 9);
        // Up twice at column 0 reaches the first line; up there is a no-op.
        c.move_home(false);
        c.move_up(false);
        c.move_up(false);
        assert_eq!(c.cursor(), 0);
        c.move_up(false);
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn up_down_extend_selection() {
        let mut c = comp("ab\ncd");
        c.move_up(true);
        assert_eq!(c.selection(), Some(2..5));
        assert_eq!(c.selected_text().as_deref(), Some("\ncd"));
    }

    #[test]
    fn insert_str_expands_tabs_keeps_newlines_drops_controls() {
        let mut c = comp("ab");
        c.insert_str("\tx\n\ty\u{7}z\r\nw");
        // tab at col 2 -> 2 spaces; \n resets col; tab at col 0 -> 4 spaces;
        // bell dropped; \r\n -> \n.
        assert_eq!(c.text(), "ab  x\n    yz\nw");
        assert_eq!(c.cursor(), c.text().chars().count());
    }

    #[test]
    fn insert_str_replaces_selection_as_one_step() {
        let mut c = comp("hello world");
        c.move_word_left(true);
        c.insert_str("there\nteam");
        assert_eq!(c.text(), "hello there\nteam");
        assert!(c.undo());
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.selection(), Some(6..11));
    }

    #[test]
    fn insert_str_empty_is_a_noop() {
        let mut c = comp("abc");
        c.select_all();
        c.insert_str("");
        assert_eq!(c.text(), "abc");
        assert_eq!(c.selection(), Some(0..3));
        // No undo step was recorded: the only snapshot would be a no-op
        // edit, so undo must fail... set_text cleared it, so undo == false.
        assert!(!c.undo());
    }

    #[test]
    fn typing_run_is_one_undo_step() {
        let mut c = Composer::new();
        for ch in "abc".chars() {
            c.insert_char(ch);
        }
        assert_eq!(c.text(), "abc");
        assert!(c.undo());
        assert_eq!(c.text(), "");
        assert_eq!(c.cursor(), 0);
        assert!(!c.undo());
        assert!(c.redo());
        assert_eq!(c.text(), "abc");
        assert_eq!(c.cursor(), 3);
        assert!(!c.redo());
    }

    #[test]
    fn paste_is_one_undo_step_and_breaks_the_run() {
        let mut c = Composer::new();
        c.insert_char('a');
        c.insert_char('b');
        c.insert_str("cd");
        c.insert_char('e');
        assert_eq!(c.text(), "abcde");
        assert!(c.undo()); // the "e" run
        assert_eq!(c.text(), "abcd");
        assert!(c.undo()); // the paste
        assert_eq!(c.text(), "ab");
        assert!(c.undo()); // the "ab" typing run
        assert_eq!(c.text(), "");
        assert!(!c.undo());
    }

    #[test]
    fn move_breaks_the_typing_run() {
        let mut c = comp("ab");
        c.move_left(false);
        c.insert_char('x');
        c.insert_char('y');
        assert_eq!(c.text(), "axyb");
        assert!(c.undo());
        assert_eq!(c.text(), "ab");
        assert_eq!(c.cursor(), 1);
        assert!(!c.undo()); // set_text cleared the stack
    }

    #[test]
    fn delete_breaks_the_typing_run() {
        let mut c = Composer::new();
        for ch in "abc".chars() {
            c.insert_char(ch);
        }
        c.backspace();
        assert_eq!(c.text(), "ab");
        assert!(c.undo());
        assert_eq!(c.text(), "abc");
        assert!(c.undo());
        assert_eq!(c.text(), "");
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut c = Composer::new();
        c.insert_str("one");
        assert!(c.undo());
        c.insert_str("two");
        assert!(!c.redo());
        assert_eq!(c.text(), "two");
    }

    #[test]
    fn undo_stack_is_capped_at_100() {
        let mut c = Composer::new();
        for _ in 0..150 {
            c.insert_str("x"); // insert_str never coalesces: 150 steps
        }
        let mut undos = 0;
        while c.undo() {
            undos += 1;
        }
        assert_eq!(undos, 100);
        assert_eq!(c.text().chars().count(), 50);
    }

    #[test]
    fn clear_is_one_undo_step_and_set_text_resets() {
        let mut c = comp("hello");
        c.clear();
        assert!(c.is_empty());
        assert_eq!(c.cursor(), 0);
        assert!(c.undo());
        assert_eq!(c.text(), "hello");
        // set_text: verbatim, cursor to end, history gone.
        c.set_text("a\tb");
        assert_eq!(c.text(), "a\tb");
        assert_eq!(c.cursor(), 3);
        assert!(!c.undo());
        assert!(!c.redo());
    }

    #[test]
    fn height_for_wrap_cases() {
        // (text, total width, want height)
        let cases: Vec<(&str, u16, u16)> = vec![
            ("", 10, 3),
            ("abcde", 7, 3),               // inner 5: one exact row
            ("hello world", 7, 5),         // inner 5: "hello" " worl" "d"
            ("abcd\u{4e16}", 7, 4),        // wide char breaks before, not split
            ("abc\u{4e16}\u{754c}", 7, 4), // wide fits row 1 exactly, next row
            ("a\n\nb", 10, 5),             // 3 logical rows
            ("x\n", 10, 4),                // trailing newline: empty last row
        ];
        for (text, w, want) in cases {
            assert_eq!(comp(text).height_for(w), want, "text {text:?} width {w}");
        }
        // Max clamp.
        assert_eq!(comp(&"x".repeat(100)).height_for(5), 10);
        // Degenerate widths still get the minimum.
        assert_eq!(comp("hello").height_for(0), 3);
        assert_eq!(comp("hello").height_for(2), 3);
    }

    #[test]
    fn char_at_simple_and_border() {
        let c = comp("hello\nworld");
        let area = Rect {
            x: 0,
            y: 0,
            width: 12,
            height: 5,
        };
        assert_eq!(c.char_at(area, Position::new(1, 1)), Some(0));
        assert_eq!(c.char_at(area, Position::new(3, 1)), Some(2));
        assert_eq!(c.char_at(area, Position::new(3, 2)), Some(8));
        // Past the end of a row -> the row's end (the '\n' index).
        assert_eq!(c.char_at(area, Position::new(10, 1)), Some(5));
        // Below the text -> text end.
        assert_eq!(c.char_at(area, Position::new(2, 3)), Some(11));
        // Border and outside.
        assert_eq!(c.char_at(area, Position::new(0, 1)), None);
        assert_eq!(c.char_at(area, Position::new(3, 0)), None);
        assert_eq!(c.char_at(area, Position::new(11, 1)), None);
        assert_eq!(c.char_at(area, Position::new(3, 4)), None);
        assert_eq!(c.char_at(area, Position::new(20, 1)), None);
    }

    #[test]
    fn char_at_on_wrapped_wide_chars() {
        // inner width 5: row0 "abcd" (wide breaks), row1 "世界x".
        let c = comp("abcd\u{4e16}\u{754c}x");
        let area = Rect {
            x: 0,
            y: 0,
            width: 7,
            height: 6,
        };
        let at = |x: u16, y: u16| c.char_at(area, Position::new(x, y));
        assert_eq!(at(1, 1), Some(0));
        assert_eq!(at(4, 1), Some(3)); // 'd'
        assert_eq!(at(5, 1), Some(4)); // the 1-col gap -> before the wide char
        assert_eq!(at(1, 2), Some(4)); // first cell of 世
        assert_eq!(at(2, 2), Some(4)); // second cell of 世
        assert_eq!(at(3, 2), Some(5)); // 界
        assert_eq!(at(5, 2), Some(6)); // 'x'
        assert_eq!(at(6, 2), None); // right border (width 7: x=6)
    }

    #[test]
    fn char_at_uses_the_cursor_scroll_window() {
        // 5 lines, box inner height 3, cursor at end -> rows l3..l5 visible.
        let c = comp("l1\nl2\nl3\nl4\nl5");
        let area = Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 5,
        };
        assert_eq!(c.char_at(area, Position::new(1, 1)), Some(6)); // 'l' of l3
        assert_eq!(c.char_at(area, Position::new(2, 3)), Some(13)); // '5' of l5
    }

    #[test]
    fn render_sets_real_cursor_at_display_position() {
        // "ab\ncde", cursor before 'd': row 1, col 1 -> inner (1,1) + (1,1).
        let mut c = comp("ab\ncde");
        c.move_left(false);
        c.move_left(false);
        let (_cells, pos) = drawn(&c, 20, 5);
        assert_eq!(pos, Position::new(2, 2));
    }

    #[test]
    fn render_cursor_uses_display_width_for_wide_chars() {
        // 世界a: cursor after 界 -> col 4 (not char 2); at end -> col 5.
        let mut c = comp("\u{4e16}\u{754c}a");
        c.move_left(false);
        let (_cells, pos) = drawn(&c, 20, 5);
        assert_eq!(pos, Position::new(5, 1));
        c.move_right(false);
        let (_cells, pos) = drawn(&c, 20, 5);
        assert_eq!(pos, Position::new(6, 1));
    }

    #[test]
    fn render_cursor_wraps_to_next_row() {
        // inner width 5, "hello world" cursor at end: row 2 col 1.
        let c = comp("hello world");
        let (_cells, pos) = drawn(&c, 7, 8);
        assert_eq!(pos, Position::new(2, 3));
    }

    #[test]
    fn render_selection_cells_carry_bg_sel() {
        let mut c = comp("hello");
        c.select_all();
        let (cells, _pos) = drawn(&c, 20, 5);
        let t = Theme::new(true);
        let sel_bg = t.c(t.bg_sel);
        assert!(
            cells
                .iter()
                .any(|cell| cell.bg == sel_bg && cell.symbol() == "h"),
            "selected cell bg missing"
        );
        let plain = comp("hello");
        let (cells, _pos) = drawn(&plain, 20, 5);
        assert!(
            !cells.iter().any(|cell| cell.bg == sel_bg),
            "unselected render must not paint bg_sel"
        );
    }

    #[test]
    fn render_scrolls_so_cursor_line_is_visible() {
        // 5 lines in an inner-height-3 box; cursor at end (last line).
        let c = comp("l1\nl2\nl3\nl4\nl5");
        let (cells, pos) = drawn(&c, 10, 5);
        let text: String = cells.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("l5"), "last line not drawn:\n{text}");
        assert_eq!(pos, Position::new(3, 3)); // inner (1,1) + col 2, last visible row
    }

    #[test]
    fn multiline_paste_preserves_newlines_and_expands_tabs() {
        let mut c = Composer::new();
        c.insert_str("one\n\ttwo\nthree");
        assert_eq!(c.text(), "one\n    two\nthree");
        // One paste = one undo step back to empty.
        assert!(c.undo());
        assert!(c.is_empty());
    }
}
