//! Markdown to transcript rows: wrapped to the width, with hanging indents,
//! quote bars, highlighted code, fitted tables and local pictures. Every row
//! knows what part of it is decoration, so copies come out clean.
//!
//! Started from Skink's preview renderer (MIT/Apache-2.0).

use crate::highlight::Highlighter;
use crate::picture;
use crate::text::{Hit, Join, Row, clip, sanitize_source, scrub, width as cols, wrap, wrap_ranges};
use crate::theme::{Depth, Theme};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;

/// What a block sits inside, outermost first.
enum Container {
    Quote,
    /// The marker is drawn once, then the space it took.
    Item {
        marker: Option<Span<'static>>,
        indent: usize,
    },
}

/// What a click opens, for a range of spans.
type Refs = Vec<(Range<usize>, Hit)>;
type Cell = (Vec<Span<'static>>, Refs);

struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Cell>>,
}

struct Writer<'a> {
    width: usize,
    cwd: Option<&'a Path>,
    theme: &'a Theme,
    out: Vec<Row>,
    /// Inline text of the block being read.
    spans: Vec<Span<'static>>,
    refs: Refs,
    styles: Vec<Style>,
    inside: Vec<Container>,
    /// Next number per open list; `None` for bullets.
    lists: Vec<Option<u64>>,
    /// A blank row is due before the next block.
    gap: bool,
    table: Option<Table>,
    /// Target of the open link and where its text began.
    link: Option<(String, usize)>,
}

/// Lay out `md` in `width` columns. Local pictures and files resolve against
/// `cwd`.
pub fn render(md: &str, width: usize, cwd: Option<&Path>, theme: &Theme) -> Vec<Row> {
    let md = &sanitize_source(md);
    let mut w = Writer {
        width: width.max(1),
        cwd,
        theme,
        out: Vec::new(),
        spans: Vec::new(),
        refs: Vec::new(),
        styles: vec![theme.fg()],
        inside: Vec::new(),
        lists: Vec::new(),
        gap: false,
        table: None,
        link: None,
    };
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH;
    let mut events = Parser::new_ext(md, options);
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match &kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split([' ', ',', '{', ':']).next().unwrap_or("")
                    }
                    CodeBlockKind::Indented => "",
                };
                let mut code = String::new();
                for event in events.by_ref() {
                    match event {
                        Event::Text(t) => code.push_str(&t),
                        Event::End(TagEnd::CodeBlock) => break,
                        _ => {}
                    }
                }
                w.code_block(lang, code.trim_end_matches('\n'));
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                let mut alt = String::new();
                for event in events.by_ref() {
                    match event {
                        Event::Text(t) | Event::Code(t) => alt.push_str(&t),
                        Event::End(TagEnd::Image) => break,
                        _ => {}
                    }
                }
                w.image(&dest_url, &alt);
            }
            Event::Start(tag) => w.start(tag),
            Event::End(tag) => w.end(tag),
            Event::Text(t) => w.push(&t, w.style()),
            Event::Code(t) => {
                if let Some(hit) = w.file_ref(&t) {
                    w.refs.push((w.spans.len()..w.spans.len() + 1, hit));
                }
                w.push(&t, theme.code_inline());
            }
            Event::InlineMath(t) => w.push(&format!("${t}$"), theme.cyan()),
            Event::DisplayMath(t) => {
                w.break_line();
                for line in format!("$${t}$$").lines().filter(|l| !l.trim().is_empty()) {
                    w.push(line, theme.cyan());
                    w.break_line();
                }
            }
            // A block of HTML arrives a line at a time.
            Event::Html(t) => {
                w.push(t.trim_end_matches('\n'), theme.dim());
                w.break_line();
            }
            Event::InlineHtml(t) => match t.to_ascii_lowercase().as_str() {
                "<br>" | "<br/>" | "<br />" => w.break_line(),
                _ => w.push(&t, theme.dim()),
            },
            Event::FootnoteReference(label) => w.push(&format!("[{label}]"), theme.dim()),
            Event::SoftBreak => w.push(" ", w.style()),
            Event::HardBreak => w.break_line(),
            Event::Rule => {
                w.block_starts();
                let rule = Span::styled("─".repeat(w.room()), theme.border());
                w.emit(&[rule], &Vec::new());
                w.gap = true;
            }
            Event::TaskListMarker(done) => {
                let (mark, style) = if done {
                    ("☑", theme.green())
                } else {
                    ("☐", theme.dim())
                };
                // The box takes a bullet's place, and follows a number.
                match w.inside.last_mut() {
                    Some(Container::Item { marker, .. }) if w.lists.last() == Some(&None) => {
                        *marker = Some(Span::styled(format!("{mark} "), style));
                    }
                    _ => {
                        w.push(mark, style);
                        w.push(" ", w.style());
                    }
                }
            }
        }
    }
    w.flush();
    for row in &mut w.out {
        row.cut(width);
    }
    w.out
}

impl Writer<'_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push(&mut self, text: &str, style: Style) {
        self.spans
            .push(Span::styled(text.replace('\n', " "), style));
    }

    /// Columns left for text at the current nesting.
    fn room(&self) -> usize {
        let used: usize = self
            .inside
            .iter()
            .map(|c| match c {
                Container::Quote => 2,
                Container::Item { indent, .. } => *indent,
            })
            .sum();
        self.width.saturating_sub(used).max(1)
    }

    /// Decoration for the first and the following rows of the next block.
    fn prefixes(&mut self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let (mut first, mut rest) = (Vec::new(), Vec::new());
        // Nesting past the right edge would not show anyway.
        let width = self.width;
        for c in self.inside.iter_mut().take(width) {
            match c {
                Container::Quote => {
                    let bar = Span::styled("▎ ", self.theme.purple());
                    first.push(bar.clone());
                    rest.push(bar);
                }
                Container::Item { marker, indent } => {
                    let blank = Span::raw(" ".repeat(*indent));
                    first.push(match marker.take() {
                        Some(m) => m,
                        None => blank.clone(),
                    });
                    rest.push(blank);
                }
            }
        }
        (first, rest)
    }

    /// Before a block that stands apart from the text above it.
    fn block_starts(&mut self) {
        self.flush();
        let fresh_item = matches!(
            self.inside.last(),
            Some(Container::Item {
                marker: Some(_),
                ..
            })
        );
        if self.lists.is_empty() || !fresh_item {
            self.gap = true;
        }
    }

    fn separate(&mut self) {
        if std::mem::take(&mut self.gap)
            && self.out.last().is_some_and(|r| !r.line.spans.is_empty())
        {
            // Quote bars run through the gaps inside a quote.
            let quoted = self
                .out
                .last()
                .is_some_and(|r| r.line.spans.iter().any(|s| s.content.starts_with('▎')));
            let bars = self
                .inside
                .iter()
                .rposition(|c| matches!(c, Container::Quote))
                .filter(|_| quoted);
            let line: Vec<_> = self.inside[..bars.map_or(0, |i| i + 1)]
                .iter()
                .map(|c| match c {
                    Container::Quote => Span::styled("▎ ", self.theme.purple()),
                    Container::Item { indent, .. } => Span::raw(" ".repeat(*indent)),
                })
                .collect();
            let skip = line.iter().map(|s| cols(&s.content)).sum();
            self.out.push(Row::new(line).skip(skip));
        }
    }

    fn emit(&mut self, spans: &[Span<'static>], refs: &Refs) {
        self.separate();
        let (first, rest) = self.prefixes();
        let rows = wrap_ranges(spans, self.width, &first, &rest);
        // Where each span starts, in grapheme clusters.
        let mut at = vec![0];
        if !refs.is_empty() {
            for s in spans {
                at.push(at[at.len() - 1] + s.content.graphemes(true).count());
            }
        }
        for (mut row, held) in rows {
            row.hit = refs
                .iter()
                .find(|(r, _)| at[r.start] < held.end && at[r.end] > held.start)
                .map(|(_, hit)| hit.clone());
            self.out.push(row);
        }
    }

    fn flush(&mut self) {
        let spans = std::mem::take(&mut self.spans);
        let refs = std::mem::take(&mut self.refs);
        // An open link carries on in the next line.
        if let Some((_, from)) = &mut self.link {
            *from = 0;
        }
        if !spans.is_empty() {
            self.emit(&spans, &refs);
        }
    }

    /// End the line here; a table cell stays one piece.
    fn break_line(&mut self) {
        if self.table.is_some() {
            self.push(" ", self.style());
        } else {
            self.flush();
        }
    }

    /// A click target for `path`, `path:12` or `path#L12` naming a file under
    /// `cwd`.
    fn file_ref(&self, text: &str) -> Option<Hit> {
        let cwd = self.cwd?;
        let text = text.strip_prefix("file://").unwrap_or(text);
        let (path, at) = match text.split_once("#L").or_else(|| text.split_once(':')) {
            Some((path, at)) => {
                let digits = at.split(|c: char| !c.is_ascii_digit()).next()?;
                (path, Some(digits.parse().ok()?))
            }
            None => (text, None),
        };
        if path.len() > 512 || !path.contains(['.', '/']) {
            return None;
        }
        let full = cwd.join(path.replace("%20", " "));
        let inside = full.starts_with(cwd) && full.components().all(|c| c != Component::ParentDir);
        (inside && full.is_file()).then_some(Hit::File(full, at))
    }

    fn start(&mut self, tag: Tag) {
        let theme = self.theme;
        let add = |s: Style, m| s.add_modifier(m);
        match tag {
            Tag::HtmlBlock => self.block_starts(),
            Tag::FootnoteDefinition(label) => {
                self.block_starts();
                let marker = format!("[{label}] ");
                self.inside.push(Container::Item {
                    indent: cols(&marker),
                    marker: Some(Span::styled(marker, theme.dim())),
                });
            }
            Tag::Heading { level, .. } => {
                self.block_starts();
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    _ => 3,
                };
                self.styles.push(theme.heading(level));
            }
            Tag::BlockQuote(_) => {
                self.block_starts();
                self.inside.push(Container::Quote);
                self.styles.push(theme.muted());
            }
            Tag::List(first) => {
                self.flush();
                if self.lists.is_empty() {
                    self.gap = true;
                }
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => ["• ", "◦ ", "▪ "][(self.lists.len().max(1) - 1) % 3].to_owned(),
                };
                let indent = cols(&marker);
                self.inside.push(Container::Item {
                    marker: Some(Span::styled(marker, theme.purple())),
                    indent,
                });
            }
            Tag::Emphasis => self.styles.push(add(self.style(), Modifier::ITALIC)),
            Tag::Strong => self.styles.push(add(self.style(), Modifier::BOLD)),
            Tag::Strikethrough => self.styles.push(add(self.style(), Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.link = Some((dest_url.to_string(), self.spans.len()));
                self.styles.push(add(theme.blue(), Modifier::UNDERLINED));
            }
            Tag::Table(align) => {
                self.block_starts();
                self.table = Some(Table {
                    align,
                    rows: Vec::new(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.inside.pop();
                self.styles.pop();
                self.gap = true;
            }
            TagEnd::Item | TagEnd::FootnoteDefinition => {
                // An item without text still shows its marker.
                if matches!(
                    self.inside.last(),
                    Some(Container::Item {
                        marker: Some(_),
                        ..
                    })
                ) && self.spans.is_empty()
                {
                    self.push("", self.style());
                }
                self.flush();
                self.inside.pop();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.gap = self.lists.is_empty();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                let Some((url, from)) = self.link.take() else {
                    return;
                };
                let text: String = self.spans[from.min(self.spans.len())..]
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect();
                if let Some(hit) = self.file_ref(&url) {
                    self.refs.push((from..self.spans.len(), hit));
                }
                // The same address written differently needs no repeating.
                let bare = |s: &str| {
                    let s = ["mailto:", "http://", "https://", "file://"]
                        .iter()
                        .find_map(|p| s.strip_prefix(p))
                        .unwrap_or(s);
                    s.trim_end_matches('/').to_owned()
                };
                let shown = url.trim_start_matches("mailto:");
                if !shown.is_empty() && !shown.starts_with('#') && bare(&text) != bare(shown) {
                    self.push(&format!(" ({shown})"), self.theme.dim());
                }
            }
            TagEnd::TableCell => {
                let cell = (
                    std::mem::take(&mut self.spans),
                    std::mem::take(&mut self.refs),
                );
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.draw_table(t);
                }
                self.gap = true;
            }
            _ => {}
        }
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        self.block_starts();
        self.separate();
        let theme = self.theme;
        let bg = Style::new().bg(theme.c(theme.bg_surface));
        let (first, rest) = self.prefixes();
        let outer = |p: &[Span<'static>], inner: &str| {
            let mut p = p.to_vec();
            p.push(Span::styled(inner.to_owned(), theme.dim().patch(bg)));
            p
        };
        // The header names the language and copies the block.
        let label = if lang.is_empty() { "code" } else { lang };
        let mut head = outer(&first, " ");
        let used: usize = head.iter().map(|s| cols(&s.content)).sum();
        // The language and the button give way on a very narrow screen.
        let room = self.width.saturating_sub(used + 7);
        let label = clip(label, room);
        let fill = room - cols(&label);
        head.push(Span::styled(
            format!("{label}{}", " ".repeat(fill)),
            theme.dim().patch(bg),
        ));
        head.push(Span::styled("⧉ copy ", theme.dim().patch(bg)));
        let skip = head.iter().map(|s| cols(&s.content)).sum();
        self.out
            .push(Row::new(head).skip(skip).hit(Hit::Copy(code.to_owned())));

        let body = outer(&rest, " ");
        let mut highlight = Highlighter::new(lang);
        for line in code.lines() {
            let line = scrub(line, Some(4), false);
            let spans = highlight.line(&line, theme, theme.fg().patch(bg));
            for row in wrap(&spans, self.width, &body, &body) {
                self.out.push(row.pad(self.width, bg));
            }
        }
        self.gap = true;
    }

    fn image(&mut self, dest: &str, alt: &str) {
        let remote = dest.contains("://") && !dest.starts_with("file://");
        let name = match alt {
            "" if dest.starts_with("data:") => "inline data",
            "" => dest,
            alt => alt,
        };
        let size = (self.room().min(60) as u16, 16);
        // Half blocks need colour, room, and a place of their own.
        let drawn = local_file(dest, self.cwd)
            .filter(|p| picture::is_raster_path(p))
            .filter(|_| self.theme.depth != Depth::Mono && self.table.is_none() && size.0 >= 4)
            .and_then(|p| picture::load_lines(&p, size.0, size.1, self.theme).ok());
        if let Some((lines, (w, h))) = drawn {
            self.flush();
            self.separate();
            for line in lines {
                self.finished_row(line.spans);
                if let Some(row) = self.out.last_mut() {
                    row.skip = row.line.width();
                }
            }
            let caption = Span::styled(format!("{name} · {w}×{h}"), self.theme.dim());
            self.emit(&[caption], &Vec::new());
        } else {
            self.push(&format!("[image: {name}]"), self.theme.blue());
            if remote && name != dest {
                self.push(&format!(" ({dest})"), self.theme.dim());
            }
        }
    }

    fn draw_table(&mut self, table: Table) {
        let theme = self.theme;
        let n = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if n == 0 {
            return;
        }
        let cell_width = |c: &Cell| c.0.iter().map(|s| cols(&s.content)).sum::<usize>();
        let natural: Vec<usize> = (0..n)
            .map(|i| {
                let cells = table.rows.iter().filter_map(|r| r.get(i));
                cells.map(cell_width).max().unwrap_or(0).max(1)
            })
            .collect();
        // Share the room out, narrowest columns first, so only wide ones shrink.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| natural[i]);
        let mut left = self.room().saturating_sub(3 * (n - 1));
        let mut widths = vec![0; n];
        for (k, &i) in order.iter().enumerate() {
            widths[i] = natural[i].min(left / (n - k));
            left -= widths[i];
        }
        if widths
            .iter()
            .zip(&natural)
            .any(|(w, all)| *w < (*all).min(4))
        {
            self.records(&table.rows);
            return;
        }
        let rule = widths
            .iter()
            .map(|w| "─".repeat(*w))
            .collect::<Vec<_>>()
            .join("─┼─");
        for (i, row) in table.rows.iter().enumerate() {
            let wrapped: Vec<(Vec<Row>, Option<Hit>)> = (0..n)
                .map(|c| {
                    let (mut cell, refs) = row.get(c).cloned().unwrap_or_default();
                    if i == 0 {
                        for s in &mut cell {
                            s.style = s.style.add_modifier(Modifier::BOLD);
                        }
                    }
                    let hit = refs.into_iter().next().map(|(_, hit)| hit);
                    (wrap(&cell, widths[c], &[], &[]), hit)
                })
                .collect();
            let hit = wrapped.iter().find_map(|(_, hit)| hit.clone());
            let tall = wrapped.iter().map(|(rows, _)| rows.len()).max();
            for l in 0..tall.unwrap_or(1) {
                let mut spans = Vec::new();
                for (c, (cell, _)) in wrapped.iter().enumerate() {
                    if c > 0 {
                        spans.push(Span::styled(" │ ", theme.border()));
                    }
                    let line = cell.get(l).map(|r| r.line.clone()).unwrap_or_default();
                    let free = widths[c].saturating_sub(line.width());
                    let left = match table.align.get(c) {
                        Some(Alignment::Right) => free,
                        Some(Alignment::Center) => free / 2,
                        _ => 0,
                    };
                    spans.push(Span::raw(" ".repeat(left)));
                    spans.extend(line.spans);
                    spans.push(Span::raw(" ".repeat(free - left)));
                }
                self.finished_row(spans);
                if let Some(row) = self.out.last_mut() {
                    row.hit = hit.clone();
                }
            }
            if i == 0 {
                self.finished_row(vec![Span::styled(rule.clone(), theme.border())]);
            }
        }
    }

    /// A table with more columns than fit: each row as `header: value` lines.
    fn records(&mut self, rows: &[Vec<Cell>]) {
        let Some((head, body)) = rows.split_first() else {
            return;
        };
        for row in if body.is_empty() { rows } else { body } {
            self.gap = true;
            for (i, (cell, refs)) in row.iter().enumerate() {
                let mut spans = head.get(i).map(|c| c.0.clone()).unwrap_or_default();
                for s in &mut spans {
                    s.style = s.style.add_modifier(Modifier::BOLD);
                }
                spans.push(Span::styled(": ", self.theme.dim()));
                let shift = spans.len();
                spans.extend(cell.iter().cloned());
                let refs = refs
                    .iter()
                    .map(|(r, hit)| (r.start + shift..r.end + shift, hit.clone()))
                    .collect();
                self.emit(&spans, &refs);
            }
        }
    }

    /// One finished row: decorated, never wrapped.
    fn finished_row(&mut self, mut spans: Vec<Span<'static>>) {
        self.separate();
        let (mut line, _) = self.prefixes();
        let skip = line.iter().map(|s| cols(&s.content)).sum();
        line.append(&mut spans);
        self.out.push(Row {
            skip,
            join: Join::Newline,
            ..Row::new(line)
        });
    }
}

fn local_file(dest: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(dest.trim_start_matches("file://"));
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd?.join(path)
    };
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(md: &str, width: usize) -> Vec<String> {
        render(md, width, None, &Theme::new(true))
            .iter()
            .map(|r| {
                let s: String = r.line.spans.iter().map(|s| s.content.as_ref()).collect();
                s.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn blocks_table() {
        for (name, md, want) in [
            (
                "paragraphs",
                "one\ntwo\n\nthree",
                vec!["one two", "", "three"],
            ),
            (
                "wrapping",
                "aaaa bbbb cccc dddd",
                vec!["aaaa bbbb", "cccc dddd"],
            ),
            ("tight list", "- a\n- b", vec!["• a", "• b"]),
            ("text then list", "x\n- a", vec!["x", "", "• a"]),
            ("loose list", "- a\n\n- b", vec!["• a", "", "• b"]),
            (
                "hanging indent",
                "- aaaa bbbb cccc",
                vec!["• aaaa bbbb", "  cccc"],
            ),
            (
                "nested",
                "- a\n  - b\n    - c\n- d",
                vec!["• a", "  ◦ b", "    ▪ c", "• d"],
            ),
            ("ordered", "9. a\n10. b", vec!["9. a", "10. b"]),
            ("tasks", "- [x] a\n- [ ] b", vec!["☑ a", "☐ b"]),
            (
                "task wraps under its text",
                "- [x] aaaa bbbb cccc",
                vec!["☑ aaaa bbbb", "  cccc"],
            ),
            ("ordered task", "1. [ ] a", vec!["1. ☐ a"]),
            ("strike", "~~a~~ b", vec!["a b"]),
            ("hard break", "a  \nb\\\nc", vec!["a", "b", "c"]),
            ("br", "a<br>b", vec!["a", "b"]),
            (
                "html block",
                "<p>\nhi\n</p>\n\nx",
                vec!["<p>", "hi", "</p>", "", "x"],
            ),
            ("autolink", "<a@b.io>", vec!["a@b.io"]),
            ("same link", "[a.io](https://a.io/)", vec!["a.io"]),
            (
                "footnote",
                "x[^1]\n\n[^1]: note",
                vec!["x[1]", "", "[1] note"],
            ),
            ("math", "$a_1*b_2*c$", vec!["$a_1*b_2*c$"]),
            ("display math", "$$\nx^2\n$$", vec!["$$", "x^2", "$$"]),
            ("dollars", "$5 and $10", vec!["$5 and $10"]),
            ("image", "a ![b](c.png) d", vec!["a [image: b]", "d"]),
            (
                "quote in item",
                "- a\n\n  > b\n  >\n  > c",
                vec!["• a", "", "  ▎ b", "  ▎", "  ▎ c"],
            ),
            ("hidden controls", "a\u{202e}b\x1b[31mc", vec!["abc"]),
            (
                "image in table",
                "|a|\n|-|\n|![x](y.png)|",
                vec!["a", "──────────", "[image: x]"],
            ),
            (
                "quote",
                "> a\n>\n> b\n\nc",
                vec!["▎ a", "▎", "▎ b", "", "c"],
            ),
            ("heading", "# T\nx", vec!["T", "", "x"]),
            (
                "rule",
                "a\n\n---\n\nb",
                vec!["a", "", "────────────", "", "b"],
            ),
            ("inline", "a **b** `c` [d](u)", vec!["a b c d (u)"]),
            ("bare link", "<http://a.b>", vec!["http://a.b"]),
            ("html", "<b>x</b>", vec!["<b>x</b>"]),
            ("empty", "", vec![]),
        ] {
            assert_eq!(plain(md, 12), want, "{name}");
        }
    }

    #[test]
    fn files_that_exist_open_on_click() {
        let dir = std::env::temp_dir().join(format!("ec-md-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "").unwrap();
        let hit = |line| Some(Hit::File(dir.join("src/a.rs"), line));
        for (md, want) in [
            ("see `src/a.rs`", hit(None)),
            ("see `src/a.rs:12:4`", hit(Some(12))),
            ("[here](src/a.rs#L3)", hit(Some(3))),
            ("| f |\n|-|\n| `src/a.rs:2` |", hit(Some(2))),
            ("- **in** `src/a.rs`", hit(None)),
            ("see `src/b.rs`", None),
            ("see `src/../src/a.rs`", None),
            ("see `/etc/hostname`", None),
            ("see `std::fs`", None),
        ] {
            let rows = render(md, 60, Some(&dir), &Theme::new(true));
            assert_eq!(rows.iter().find_map(|r| r.hit.clone()), want, "{md}");
        }
        // Only the rows holding the reference are clickable.
        let rows = render(
            "some words then `src/a.rs`",
            10,
            Some(&dir),
            &Theme::new(true),
        );
        assert!(rows[0].hit.is_none() && rows.last().unwrap().hit == hit(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn crowded_tables_list_their_rows() {
        let md = "| one | two | three | four |\n|-|-|-|-|\n| alpha | beta | gamma | delta |";
        assert_eq!(
            plain(md, 14),
            ["one: alpha", "two: beta", "three: gamma", "four: delta"]
        );
    }

    #[test]
    fn code_keeps_its_lines_and_copies_whole() {
        let rows = render(
            "x\n\n```rs\nfn a() {\n\n\tb\n}\n```\ny",
            30,
            None,
            &Theme::new(true),
        );
        let shown = plain("x\n\n```rs\nfn a() {\n\n\tb\n}\n```\ny", 30);
        assert_eq!(shown.len(), 9, "{shown:?}");
        assert_eq!(shown[3], " fn a() {");
        assert_eq!(shown[5], "     b");
        assert_eq!(shown.last().unwrap(), "y");
        assert_eq!(rows[2].hit, Some(Hit::Copy("fn a() {\n\n\tb\n}".into())));
        assert_eq!(rows[3].text(0, usize::MAX), "fn a() {");
        // An unfinished fence (still streaming) is already code.
        assert_eq!(plain("```\nabc", 20)[1], " abc");
    }

    #[test]
    fn tables_fit_the_width() {
        let md = "| a | long header |\n|--:|:--|\n| 1 | some longer words here |\n| 22 | x |";
        let wide = plain(md, 60);
        assert_eq!(wide[0], " a │ long header");
        assert_eq!(wide[2], " 1 │ some longer words here");
        for width in [12, 20, 30] {
            let rows = render(md, width, None, &Theme::new(true));
            assert!(rows.iter().all(|r| r.line.width() <= width), "at {width}");
            let all = plain(md, width).join("\n");
            for word in ["some", "longer", "words", "here"] {
                assert!(all.contains(word), "{word} lost at {width}:\n{all}");
            }
        }
    }

    #[test]
    fn never_wider_than_asked() {
        let md = "# H\n> - 1. deep **bold words** and `code that is long`\n\n```\nlong code line here ok\n```\n\n---\n";
        for width in 0..40 {
            for r in render(md, width, None, &Theme::new(true)) {
                assert!(r.line.width() <= width, "{} > {width}", r.line.width());
            }
        }
    }

    #[test]
    fn a_stream_may_stop_anywhere() {
        let md = "# T *a* 日本\n> - [x] b `c\td`\n>   ```rs\n>   let s = \"é\";\n\n| a | **b** | 👩‍💻 |\n|:-:|--|--|\n| [l](u) | ![i](p.png) | $x$ |\n\n1. n[^f]<br>\n\n[^f]: <b>z</b>\n$$\ny\n$$\n---\n";
        for (end, _) in md.char_indices() {
            for width in [1, 3, 9, 30] {
                let rows = render(&md[..end], width, None, &Theme::new(true));
                assert!(
                    rows.iter().all(|r| r.line.width() <= width),
                    "{width}: {:?}",
                    &md[..end]
                );
            }
        }
    }
}
