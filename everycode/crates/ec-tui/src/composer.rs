//! Multiline composer: text + cursor + selection + undo, grapheme-cluster
//! editing, word wrapping and a real terminal cursor.
//!
//! Word motion (`class()`), collapse-to-edge on plain left/right and
//! insert-replaces-selection are ported from Skink's editor
//! (`crates/skink-core/src/editor.rs`, MIT/Apache-2.0).
//!
//! Cursor and selection are byte offsets on grapheme boundaries inside; every
//! public position is a char index. Render, `char_at`, `height_for` and
//! Up/Down all read the one [`layout`] walk.

use crate::action;
use crate::picker::follow;
use crate::theme::Theme;
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Margin, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders},
};
use std::{cell::Cell, ops::Range};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

const MAX_UNDO: usize = 100;
const TAB_WIDTH: usize = 4;
const MIN_HEIGHT: u16 = 3;
const MAX_HEIGHT: u16 = 10;

/// How the composer box is drawn.
pub struct ComposerLook<'a> {
    pub title: &'a str,
    pub placeholder: &'a str,
    pub focused: bool,
    pub accent: Style,
}

/// The `/` or `@` word being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// `/` or `@`.
    pub kind: char,
    /// Char index of `kind`.
    pub start: usize,
    /// The word without `kind` and quotes.
    pub text: String,
}

/// One display row: the bytes drawn on it (a newline is not part of it).
struct Row {
    start: usize,
    end: usize,
}

/// What the last action was: typing joins one undo step, Up/Down keep the
/// column they started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    Other,
    Typing,
    Vertical(usize),
}

type Snapshot = (String, usize, Option<usize>);

#[derive(Debug)]
pub struct Composer {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    run: Run,
    /// Inner width and first visible row of the last render.
    width: Cell<usize>,
    scroll: Cell<usize>,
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

pub(crate) fn prev_boundary(s: &str, at: usize) -> usize {
    GraphemeCursor::new(at, s.len(), true)
        .prev_boundary(s, 0)
        .ok()
        .flatten()
        .unwrap_or(0)
}

pub(crate) fn next_boundary(s: &str, at: usize) -> usize {
    GraphemeCursor::new(at, s.len(), true)
        .next_boundary(s, 0)
        .ok()
        .flatten()
        .unwrap_or(s.len())
}

fn is_boundary(s: &str, at: usize) -> bool {
    GraphemeCursor::new(at, s.len(), true)
        .is_boundary(s, 0)
        .unwrap_or(true)
}

/// Cells a grapheme takes when it starts at column `col`.
fn width_at(g: &str, col: usize) -> usize {
    if g == "\t" {
        TAB_WIDTH - col % TAB_WIDTH
    } else if g.starts_with(char::is_control) {
        0
    } else {
        g.width()
    }
}

/// Wrap at word boundaries, else between graphemes. The last column is kept
/// free for the cursor; one space may hang into it.
fn layout(text: &str, inner_w: usize) -> Vec<Row> {
    let max = inner_w.saturating_sub(1).max(1);
    let mut rows = Vec::new();
    let (mut start, mut col) = (0, 0);
    // The last word start on this row, and the column it begins at.
    let mut word: Option<(usize, usize)> = None;
    let mut after_space = false;
    for (i, g) in text.grapheme_indices(true) {
        if g.ends_with('\n') {
            rows.push(Row { start, end: i });
            (start, col, word, after_space) = (i + g.len(), 0, None, false);
            continue;
        }
        let space = g.starts_with(char::is_whitespace);
        if !space && after_space {
            word = Some((i, col));
        }
        after_space = space;
        let mut w = width_at(g, col);
        if col + w > max && col > 0 && !(space && col <= max) {
            if let Some((at, from)) = word.take().filter(|&(at, _)| !space && at > start) {
                rows.push(Row { start, end: at });
                (start, col) = (at, col - from);
            }
            if col + w > max && col > 0 {
                rows.push(Row { start, end: i });
                (start, col) = (i, 0);
                w = width_at(g, 0);
            }
        }
        col += w;
    }
    rows.push(Row {
        start,
        end: text.len(),
    });
    rows
}

/// (byte, grapheme, width, column) of everything drawn on `row`.
fn cells<'a>(text: &'a str, row: &Row) -> impl Iterator<Item = (usize, &'a str, usize, usize)> {
    let (start, mut col) = (row.start, 0);
    text[row.start..row.end]
        .grapheme_indices(true)
        .map(move |(i, g)| {
            let (w, at) = (width_at(g, col), col);
            col += w;
            (start + i, g, w, at)
        })
}

fn row_of(rows: &[Row], byte: usize) -> usize {
    rows.partition_point(|r| r.start <= byte).saturating_sub(1)
}

fn col_of(text: &str, row: &Row, byte: usize) -> usize {
    cells(text, row)
        .take_while(|c| c.0 < byte)
        .map(|c| c.2)
        .sum()
}

/// The byte under column `col` of row `i`, never leaving that row.
fn byte_in_row(text: &str, rows: &[Row], i: usize, col: usize) -> usize {
    let row = &rows[i];
    if let Some(cell) = cells(text, row).find(|c| col < c.3 + c.2) {
        return cell.0;
    }
    // The end of a wrapped row is the start of the next one.
    match rows.get(i + 1) {
        Some(next) if next.start == row.end => prev_boundary(text, row.end),
        _ => row.end,
    }
}

/// Skink's word classes: 0 = alphanumeric/`_`, 1 = whitespace, 2 = other.
fn class(g: &str) -> u8 {
    match g.chars().next() {
        Some(c) if c.is_alphanumeric() || c == '_' => 0,
        Some(c) if c.is_whitespace() => 1,
        _ => 2,
    }
}

/// Bytes covered by skipping whitespace, then one run of one class.
fn word_len<'a>(graphemes: impl Iterator<Item = &'a str>) -> usize {
    let mut kind = 1;
    graphemes
        .take_while(|g| {
            let k = class(g);
            let more = kind == 1 || k == kind;
            kind = k;
            more
        })
        .map(str::len)
        .sum()
}

/// The word whose `/` or `@` is at byte `at`: all of it, its query, and the
/// last cursor position that is still inside it.
fn word_at(text: &str, at: usize) -> (Range<usize>, Range<usize>, usize) {
    let rest = &text[at..];
    if rest.starts_with("@\"") {
        let line = at + rest.find('\n').unwrap_or(rest.len());
        return match text[at + 2..line].find('"') {
            Some(i) => (at..at + 3 + i, at + 2..at + 2 + i, at + 2 + i),
            None => (at..line, at + 2..line, line),
        };
    }
    let end = at + rest.find(char::is_whitespace).unwrap_or(rest.len());
    (at..end, at + 1..end, end)
}

/// Expand tabs to the next multiple-of-`TAB_WIDTH` display column, drop other
/// control chars, keep `\n` (`\r\n` and lone `\r` normalize to `\n`).
/// `col` is the display column the string is inserted at.
fn expand(s: &str, mut col: usize) -> String {
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    for g in normalized.graphemes(true) {
        match g {
            "\n" => {
                out.push('\n');
                col = 0;
                continue;
            }
            "\t" => out.extend(std::iter::repeat_n(' ', width_at(g, col))),
            _ if g.starts_with(char::is_control) => continue,
            _ => out.push_str(g),
        }
        col += width_at(g, col);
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
            run: Run::Other,
            width: Cell::new(usize::MAX),
            scroll: Cell::new(0),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.chars_to(self.cursor)
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Empty the composer as one undoable edit (no-op when already empty).
    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.edit(0..self.text.len(), "", Run::Other);
        }
    }

    /// Replace the whole text (draft reload): cursor to end, undo/redo and
    /// selection cleared. The text is taken verbatim.
    pub fn set_text(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = s.len();
        self.anchor = None;
        self.undo.clear();
        self.redo.clear();
        self.run = Run::Other;
    }

    /// Insert one char, replacing any selection. `'\n'` inserts a newline;
    /// `'\t'` inserts spaces to the next multiple-of-4 display column; other
    /// control chars are dropped. Consecutive calls are one undo step.
    pub fn insert_char(&mut self, c: char) {
        if c != '\n' && c != '\t' && c.is_control() {
            return;
        }
        let range = self.replaced();
        let repl = expand(c.encode_utf8(&mut [0; 4]), self.display_col_at(range.start));
        self.edit(range, &repl, Run::Typing);
    }

    /// Insert a string (paste): one undo step, `\n` kept, tabs expanded to
    /// the next multiple-of-4 display column, other control chars dropped.
    /// An empty result is a no-op (the selection survives).
    pub fn insert_str(&mut self, s: &str) {
        let range = self.replaced();
        let repl = expand(s, self.display_col_at(range.start));
        if !repl.is_empty() {
            self.edit(range, &repl, Run::Other);
        }
    }

    /// Delete the selection, else from the cursor to `to`.
    fn delete_to(&mut self, to: usize) {
        let range = self
            .byte_selection()
            .unwrap_or(self.cursor.min(to)..self.cursor.max(to));
        if !range.is_empty() {
            self.edit(range, "", Run::Other);
        }
    }

    pub fn backspace(&mut self) {
        self.delete_to(prev_boundary(&self.text, self.cursor));
    }

    pub fn delete(&mut self) {
        self.delete_to(next_boundary(&self.text, self.cursor));
    }

    pub fn move_left(&mut self, select: bool) {
        match self.byte_selection() {
            Some(r) if !select => self.move_to(r.start, false),
            _ => self.move_to(prev_boundary(&self.text, self.cursor), select),
        }
    }

    pub fn move_right(&mut self, select: bool) {
        match self.byte_selection() {
            Some(r) if !select => self.move_to(r.end, false),
            _ => self.move_to(next_boundary(&self.text, self.cursor), select),
        }
    }

    fn word_left(&self) -> usize {
        self.cursor - word_len(self.text[..self.cursor].graphemes(true).rev())
    }

    fn word_right(&self) -> usize {
        self.cursor + word_len(self.text[self.cursor..].graphemes(true))
    }

    pub fn move_word_left(&mut self, select: bool) {
        self.move_to(self.word_left(), select);
    }

    pub fn move_word_right(&mut self, select: bool) {
        self.move_to(self.word_right(), select);
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    /// Logical-line start (not first-nonblank).
    pub fn move_home(&mut self, select: bool) {
        self.move_to(self.line_start(self.cursor), select);
    }

    /// Logical-line end (the newline, or text end).
    pub fn move_end(&mut self, select: bool) {
        let rest = &self.text[self.cursor..];
        let end = self.cursor + rest.find(['\r', '\n']).unwrap_or(rest.len());
        self.move_to(end, select);
    }

    /// Move one display row, keeping the column the run of moves began at.
    /// Past the first or last row: with `select` go to the text edge, without
    /// it do nothing and return false.
    fn move_rows(&mut self, delta: isize, select: bool) -> bool {
        let rows = layout(&self.text, self.width.get());
        let here = row_of(&rows, self.cursor);
        let col = match self.run {
            Run::Vertical(col) => col,
            _ => col_of(&self.text, &rows[here], self.cursor),
        };
        let target = match here.checked_add_signed(delta).filter(|&i| i < rows.len()) {
            Some(i) => byte_in_row(&self.text, &rows, i, col),
            None if !select => return false,
            None if delta < 0 => 0,
            None => self.text.len(),
        };
        self.move_to(target, select);
        self.run = Run::Vertical(col);
        true
    }

    pub fn move_up(&mut self, select: bool) -> bool {
        self.move_rows(-1, select)
    }

    pub fn move_down(&mut self, select: bool) -> bool {
        self.move_rows(1, select)
    }

    /// Move the cursor to char index `pos` (clamped). With `select`, the
    /// anchor is kept/established at the old cursor (mouse drag).
    pub fn set_cursor(&mut self, pos: usize, select: bool) {
        let mut at = self.byte_at(pos);
        if !is_boundary(&self.text, at) {
            at = prev_boundary(&self.text, at);
        }
        self.move_to(at, select);
    }

    pub fn select_all(&mut self) {
        self.run = Run::Other;
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let r = self.byte_selection()?;
        Some(self.chars_to(r.start)..self.chars_to(r.end))
    }

    pub fn selected_text(&self) -> Option<String> {
        Some(self.text[self.byte_selection()?].to_string())
    }

    /// Delete the selection as one undo step; false when there is none.
    pub fn delete_selection(&mut self) -> bool {
        let range = self.byte_selection();
        if let Some(r) = range.clone() {
            self.edit(r, "", Run::Other);
        }
        range.is_some()
    }

    /// Apply one editing key; false when the key is the caller's (Enter, Esc,
    /// Tab, app bindings, Ctrl+C/X, Up and Down past the text).
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release || action::bound(&key).is_some() {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let word = ctrl || alt;
        match key.code {
            // Ctrl+Alt together is AltGr.
            KeyCode::Char(c) if ctrl == alt => self.insert_char(c),
            KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
                'j' => self.insert_char('\n'),
                'a' => self.select_all(),
                'e' => self.move_end(shift),
                'u' => self.delete_to(self.line_start(self.cursor)),
                'h' => self.delete_to(self.word_left()),
                'z' if shift => {
                    self.redo();
                }
                'z' => {
                    self.undo();
                }
                'y' => {
                    self.redo();
                }
                _ => return false,
            },
            KeyCode::Enter if shift || alt => self.insert_char('\n'),
            KeyCode::Backspace if word => self.delete_to(self.word_left()),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete if word => self.delete_to(self.word_right()),
            KeyCode::Delete => self.delete(),
            KeyCode::Left if word => self.move_word_left(shift),
            KeyCode::Left => self.move_left(shift),
            KeyCode::Right if word => self.move_word_right(shift),
            KeyCode::Right => self.move_right(shift),
            KeyCode::Up if !word => return self.move_up(shift),
            KeyCode::Down if !word => return self.move_down(shift),
            KeyCode::Home if !ctrl => self.move_home(shift),
            KeyCode::End if !ctrl => self.move_end(shift),
            _ => return false,
        }
        true
    }

    /// The `/` command or `@` mention the cursor is in.
    pub fn token(&self) -> Option<Token> {
        let found = |at: usize| {
            let (_, query, last) = word_at(&self.text, at);
            (at < self.cursor && self.cursor <= last).then(|| Token {
                kind: if self.text[at..].starts_with('/') {
                    '/'
                } else {
                    '@'
                },
                start: self.chars_to(at),
                text: self.text[query].to_string(),
            })
        };
        if self.text.starts_with('/')
            && let Some(token) = found(0)
        {
            return Some(token);
        }
        let line = self.line_start(self.cursor);
        let mut done = line;
        for (i, _) in self.text[line..self.cursor].match_indices('@') {
            let at = line + i;
            if at < done || self.text[..at].ends_with(|c: char| !c.is_whitespace()) {
                continue;
            }
            if let Some(token) = found(at) {
                return Some(token);
            }
            done = word_at(&self.text, at).0.end;
        }
        None
    }

    /// Replace the whole word of `token` with `with`, as one undo step.
    pub fn replace_token(&mut self, token: &Token, with: &str) {
        let at = self.byte_at(token.start);
        if !self.text[at..].starts_with(token.kind) {
            return;
        }
        let mut range = word_at(&self.text, at).0;
        // Don't leave two spaces behind.
        if with.ends_with(' ') && self.text[range.end..].starts_with(' ') {
            range.end += 1;
        }
        self.edit(range, with, Run::Other);
    }

    /// Mouse cell → char index, on the rows and scroll of
    /// [`render`](Self::render). Border cells and cells outside `area` return
    /// `None`; a cell past a row's text maps to that row's end.
    pub fn char_at(&self, area: Rect, pos: Position) -> Option<usize> {
        let inner = area.inner(Margin::new(1, 1));
        if !inner.contains(pos) {
            return None;
        }
        let rows = layout(&self.text, inner.width.into());
        let i = self.first_row(&rows, inner.height.into()) + usize::from(pos.y - inner.y);
        Some(self.chars_to(if i < rows.len() {
            byte_in_row(&self.text, &rows, i, (pos.x - inner.x).into())
        } else {
            self.text.len()
        }))
    }

    /// Box height for the given total width: wrapped rows + 2 border rows,
    /// clamped to 3..=10.
    pub fn height_for(&self, width: u16) -> u16 {
        let inner = width.saturating_sub(2);
        if inner == 0 {
            return MIN_HEIGHT;
        }
        let rows = layout(&self.text, inner.into()).len();
        u16::try_from(rows + 2)
            .unwrap_or(MAX_HEIGHT)
            .clamp(MIN_HEIGHT, MAX_HEIGHT)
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

    /// Rounded box with the wrapped text, scrolled to keep the cursor in view.
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme, look: &ComposerLook) {
        if area.is_empty() {
            return;
        }
        let (border, title) = if look.focused {
            (look.accent, look.accent)
        } else {
            (theme.border(), theme.muted())
        };
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(Line::from(Span::styled(look.title, title)));
        frame.render_widget(block, area);
        let inner = area.inner(Margin::new(1, 1));
        if inner.is_empty() {
            return;
        }
        let width = usize::from(inner.width);
        self.width.set(width);
        let rows = layout(&self.text, width);
        let offset = self.first_row(&rows, inner.height.into());
        self.scroll.set(offset);
        let sel = self.byte_selection();
        let sel_style = theme.fg().bg(theme.c(theme.bg_sel));
        let buf = frame.buffer_mut();
        for (y, row) in (inner.top()..inner.bottom()).zip(&rows[offset..]) {
            for (at, g, w, col) in cells(&self.text, row) {
                if col >= width || w == 0 {
                    continue;
                }
                let style = match &sel {
                    Some(r) if r.contains(&at) => sel_style,
                    _ => theme.fg(),
                };
                let x = inner.x + col as u16;
                if g == "\t" {
                    buf.set_stringn(x, y, "    ", w.min(width - col), style);
                } else {
                    buf.set_stringn(x, y, g, width - col, style);
                }
            }
        }
        if self.text.is_empty() {
            buf.set_stringn(inner.x, inner.y, look.placeholder, width, theme.dim());
        }
        if look.focused {
            let row = row_of(&rows, self.cursor);
            let col = col_of(&self.text, &rows[row], self.cursor).min(width - 1);
            frame.set_cursor_position((inner.x + col as u16, inner.y + (row - offset) as u16));
        }
    }

    // ---- internals -------------------------------------------------------

    fn first_row(&self, rows: &[Row], height: usize) -> usize {
        follow(
            self.scroll.get(),
            row_of(rows, self.cursor),
            height,
            rows.len(),
        )
    }

    fn chars_to(&self, byte: usize) -> usize {
        self.text[..byte].chars().count()
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn byte_selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|&a| a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    /// What an insert replaces.
    fn replaced(&self) -> Range<usize> {
        self.byte_selection().unwrap_or(self.cursor..self.cursor)
    }

    fn snapshot(&self) -> Snapshot {
        (self.text.clone(), self.cursor, self.anchor)
    }

    fn restore(&mut self, (text, cursor, anchor): Snapshot) {
        self.text = text;
        self.cursor = cursor;
        self.anchor = anchor;
        self.run = Run::Other;
    }

    /// Replace the byte `range` with `repl`. A `Typing` edit that follows
    /// another takes no new undo snapshot.
    fn edit(&mut self, range: Range<usize>, repl: &str, run: Run) {
        if !(run == Run::Typing && self.run == Run::Typing) {
            let snap = self.snapshot();
            push_capped(&mut self.undo, snap);
            self.redo.clear();
        }
        self.cursor = range.start + repl.len();
        self.text.replace_range(range, repl);
        // The edit may have joined the text around it into one cluster.
        if !is_boundary(&self.text, self.cursor) {
            self.cursor = next_boundary(&self.text, self.cursor);
        }
        self.anchor = None;
        self.run = run;
    }

    fn display_col_at(&self, at: usize) -> usize {
        self.text[self.line_start(at)..at]
            .graphemes(true)
            .fold(0, |col, g| col + width_at(g, col))
    }

    fn move_to(&mut self, target: usize, select: bool) {
        self.run = Run::Other;
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = target;
    }
}

fn push_capped(stack: &mut Vec<Snapshot>, snap: Snapshot) {
    if stack.len() >= MAX_UNDO {
        stack.remove(0);
    }
    stack.push(snap);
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
        let look = ComposerLook {
            title: " message ",
            placeholder: "ask anything",
            focused: true,
            accent: theme.purple(),
        };
        term.draw(|f| c.render(f, area, &theme, &look)).unwrap();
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
        assert_eq!(c.cursor(), 5); // the wanted column is remembered
        c.move_down(false);
        assert_eq!(c.cursor(), 7);
        c.move_down(false);
        assert_eq!(c.cursor(), 13);
        // Down on the last row is the caller's.
        assert!(!c.move_down(false));
        assert_eq!(c.cursor(), 13);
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
            ("abcd", 7, 3), // inner 5: 4 + the cursor column
            ("abcde", 7, 4),
            ("hello world", 8, 4), // "hello " "world"
            ("abc\u{4e16}", 7, 4), // wide char breaks before, not split
            ("ab\u{4e16}\u{754c}", 7, 4),
            ("a\n\nb", 10, 5), // 3 logical rows
            ("x\n", 10, 4),    // trailing newline: empty last row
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
        // inner width 6, 5 for text: row0 "abcd" (wide breaks), row1 "世界x".
        let c = comp("abcd\u{4e16}\u{754c}x");
        let area = Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 6,
        };
        let at = |x: u16, y: u16| c.char_at(area, Position::new(x, y));
        assert_eq!(at(1, 1), Some(0));
        assert_eq!(at(4, 1), Some(3)); // 'd'
        assert_eq!(at(5, 1), Some(3)); // past a wrapped row stays on it
        assert_eq!(at(1, 2), Some(4)); // first cell of 世
        assert_eq!(at(2, 2), Some(4)); // second cell of 世
        assert_eq!(at(3, 2), Some(5)); // 界
        assert_eq!(at(5, 2), Some(6)); // 'x'
        assert_eq!(at(7, 2), None); // right border (width 8: x=7)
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
        // Words wrap whole: "hello " then "world", cursor after it.
        let c = comp("hello world");
        let (cells, pos) = drawn(&c, 10, 8);
        assert_eq!(pos, Position::new(6, 2));
        let row: String = cells[21..26].iter().map(|c| c.symbol()).collect();
        assert_eq!(row, "world");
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

    fn press(c: &mut Composer, code: KeyCode, mods: KeyModifiers) -> bool {
        c.key(KeyEvent::new(code, mods))
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    #[test]
    fn whole_clusters_move_and_delete() {
        // Skin tone, ZWJ family, flag, combining accent.
        for g in [
            "\u{1f44d}\u{1f3fd}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f1fa}\u{1f1f8}",
            "e\u{301}",
        ] {
            let n = g.chars().count();
            let mut c = comp(&format!("a{g}b"));
            c.move_left(false);
            c.move_left(false);
            assert_eq!(c.cursor(), 1, "{g}");
            c.move_right(true);
            assert_eq!(c.selected_text().as_deref(), Some(g));
            c.set_cursor(2, false); // inside the cluster snaps to its start
            assert_eq!(c.cursor(), 1, "{g}");
            c.delete();
            assert_eq!(c.text(), "ab", "{g}");
            assert!(c.undo());
            c.set_cursor(1 + n, false);
            c.backspace();
            assert_eq!(c.text(), "ab", "{g}");
        }
    }

    #[test]
    fn keys_table() {
        // (start text, key, mods, used, text, cursor)
        let t = "one two\nthree";
        for (start, code, mods, used, text, cursor) in [
            (t, KeyCode::Char('x'), NONE, true, "one two\nthreex", 14),
            (
                t,
                KeyCode::Char('@'),
                CTRL | ALT,
                true,
                "one two\nthree@",
                14,
            ),
            (t, KeyCode::Enter, NONE, false, t, 13),
            (t, KeyCode::Enter, SHIFT, true, "one two\nthree\n", 14),
            (t, KeyCode::Enter, ALT, true, "one two\nthree\n", 14),
            (t, KeyCode::Char('j'), CTRL, true, "one two\nthree\n", 14),
            (t, KeyCode::Char('u'), CTRL, true, "one two\n", 8),
            (t, KeyCode::Char('h'), CTRL, true, "one two\n", 8),
            (t, KeyCode::Backspace, CTRL, true, "one two\n", 8),
            (t, KeyCode::Backspace, ALT, true, "one two\n", 8),
            (t, KeyCode::Left, CTRL, true, t, 8),
            (t, KeyCode::Left, ALT, false, t, 13),
            (t, KeyCode::Right, ALT, false, t, 13),
            (t, KeyCode::Home, NONE, true, t, 8),
            (t, KeyCode::Home, CTRL, false, t, 13),
            (t, KeyCode::Up, NONE, true, t, 5),
            (t, KeyCode::Up, CTRL, false, t, 13),
            (t, KeyCode::Down, NONE, false, t, 13),
            ("ab", KeyCode::Up, NONE, false, "ab", 2),
            ("ab", KeyCode::Up, SHIFT, true, "ab", 0),
            (t, KeyCode::Char('x'), CTRL, false, t, 13),
            (t, KeyCode::Char('c'), CTRL, false, t, 13),
            (t, KeyCode::Char('w'), CTRL, false, t, 13),
            (t, KeyCode::Char('m'), ALT, false, t, 13),
            (t, KeyCode::Tab, NONE, false, t, 13),
            (t, KeyCode::Esc, NONE, false, t, 13),
        ] {
            let mut c = comp(start);
            assert_eq!(press(&mut c, code, mods), used, "{code:?} {mods:?}");
            assert_eq!((c.text(), c.cursor()), (text, cursor), "{code:?} {mods:?}");
        }
        let mut c = comp(t);
        c.set_cursor(0, false);
        press(&mut c, KeyCode::Delete, CTRL);
        assert_eq!(c, " two\nthree");
        press(&mut c, KeyCode::Char('z'), CTRL);
        assert_eq!(c, t);
        press(&mut c, KeyCode::Char('Z'), CTRL | SHIFT);
        assert_eq!(c, " two\nthree");
        press(&mut c, KeyCode::Char('z'), CTRL);
        press(&mut c, KeyCode::Char('y'), CTRL);
        assert_eq!(c, " two\nthree");
        press(&mut c, KeyCode::Char('a'), CTRL);
        assert_eq!(c.selection(), Some(0..10));
    }

    #[test]
    fn up_down_walk_wrapped_rows() {
        let mut c = comp("alpha beta gamma");
        drawn(&c, 9, 8); // inner 7: "alpha " "beta " "gamma"
        assert!(c.move_up(false));
        assert_eq!(c.cursor(), 10); // past "beta " stays on that row
        assert!(c.move_up(false));
        assert_eq!(c.cursor(), 5);
        assert!(!c.move_up(false));
        assert!(c.move_down(false));
        assert!(c.move_down(false));
        assert_eq!(c.cursor(), 16);
    }

    #[test]
    fn tabs_in_a_reloaded_draft_take_room() {
        let c = comp("\tx");
        let (cells, pos) = drawn(&c, 20, 5);
        assert_eq!(cells[20 + 5].symbol(), "x");
        assert_eq!(pos, Position::new(6, 1));
    }

    #[test]
    fn clicking_does_not_scroll_the_view() {
        let mut c = comp("l1\nl2\nl3\nl4\nl5");
        let area = Rect::new(0, 0, 10, 5);
        drawn(&c, 10, 5);
        let at = c.char_at(area, Position::new(1, 1)).unwrap();
        c.set_cursor(at, false);
        let (_, pos) = drawn(&c, 10, 5);
        assert_eq!(pos, Position::new(1, 1));
    }

    #[test]
    fn placeholder_border_and_focus() {
        let theme = Theme::new(true);
        for (focused, border) in [
            (true, theme.c(theme.purple)),
            (false, theme.c(theme.border)),
        ] {
            let c = Composer::new();
            let mut term = Terminal::new(TestBackend::new(20, 3)).unwrap();
            let look = ComposerLook {
                title: "",
                placeholder: "ask",
                focused,
                accent: theme.purple(),
            };
            term.draw(|f| c.render(f, f.area(), &theme, &look)).unwrap();
            let buf = term.backend().buffer();
            assert_eq!(buf[(1, 1)].symbol(), "a");
            assert_eq!(buf[(1, 1)].fg, theme.c(theme.dim));
            assert_eq!(buf[(0, 0)].fg, border);
            let cursor = term.backend_mut().get_cursor_position().unwrap();
            assert_eq!(cursor == Position::new(1, 1), focused);
        }
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        let c = comp("a\tb \u{4e16}\ncd");
        for w in 0..6 {
            for h in 0..5 {
                drawn(&c, w, h);
                c.char_at(Rect::new(0, 0, w, h), Position::new(1, 1));
                c.height_for(w);
            }
        }
    }

    #[test]
    fn tokens() {
        // Text with `|` at the cursor; want (kind, start, query).
        for (marked, want) in [
            ("/mo|", Some(('/', 0, "mo"))),
            ("/mo|del x", Some(('/', 0, "model"))),
            ("/|", Some(('/', 0, ""))),
            ("|/model", None),
            ("/model |", None),
            ("say /mo|", None),
            ("@src|", Some(('@', 0, "src"))),
            ("see @a.rs| now", Some(('@', 4, "a.rs"))),
            ("\u{e9}\n@|", Some(('@', 2, ""))),
            ("me@host|", None),
            ("@a |", None),
            ("@\"my fi|", Some(('@', 0, "my fi"))),
            ("@\"my @fi|", Some(('@', 0, "my @fi"))),
            ("@\"my file\"|", None),
            ("@\"my| file\"", Some(('@', 0, "my file"))),
            ("/review @sr|", Some(('@', 8, "sr"))),
        ] {
            let (before, after) = marked.split_once('|').unwrap();
            let mut c = comp(&format!("{before}{after}"));
            c.set_cursor(before.chars().count(), false);
            let got = c.token().map(|t| (t.kind, t.start, t.text));
            assert_eq!(got, want.map(|(k, s, t)| (k, s, t.to_string())), "{marked}");
        }
    }

    #[test]
    fn replace_token_is_one_step() {
        for (start, cursor, with, want) in [
            ("see @fo now", 7, "@foo.rs ", "see @foo.rs now"),
            ("@\"my f", 6, "@\"my file\" ", "@\"my file\" "),
            ("/mo", 3, "/model ", "/model "),
        ] {
            let mut c = comp(start);
            c.set_cursor(cursor, false);
            let token = c.token().unwrap();
            c.replace_token(&token, with);
            assert_eq!(c, want);
            assert!(c.undo());
            assert_eq!(c, start);
            assert!(!c.undo());
        }
    }

    #[test]
    fn a_large_text_stays_quick() {
        // Quadratic work per key would take minutes here.
        let mut c = comp(&"word \u{4e16} ".repeat(20_000));
        let began = std::time::Instant::now();
        for _ in 0..5 {
            press(&mut c, KeyCode::Char('x'), NONE);
            press(&mut c, KeyCode::Backspace, CTRL);
            press(&mut c, KeyCode::Left, NONE);
            press(&mut c, KeyCode::Up, NONE);
            c.token();
            c.height_for(80);
            drawn(&c, 80, 10);
        }
        assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
    }
}
