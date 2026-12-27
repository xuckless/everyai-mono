//! Terminal text: cleaning, measuring, clipping, and the one word wrapper the
//! transcript is laid out with. Every visible row is a [`Row`], so what is
//! drawn, scrolled, clicked and copied always agree.

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::ops::Range;
use std::path::PathBuf;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Columns `s` takes on screen, counted cluster by cluster as it is drawn.
pub fn width(s: &str) -> usize {
    s.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Terminal output as the plain text a terminal would end up showing: escape
/// sequences, controls and invisible characters go, tabs align to every eighth
/// column, and carriage returns, backspaces and line erases overwrite.
pub fn sanitize(text: &str) -> String {
    scrub(text, Some(8), true)
}

/// Source text (code, commands, Markdown) made safe to show. Nothing
/// overwrites anything, so no part of it can be hidden; tabs are kept.
pub fn sanitize_source(text: &str) -> String {
    scrub(text, None, false)
}

/// Characters that are invisible or reorder their neighbours, and so could
/// make a command read as something else.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}' | '\u{200e}'
        | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// The line being written: one cell per column, `""` under the second half of
/// a wide character.
#[derive(Default)]
struct Screen<'a> {
    cells: Vec<&'a str>,
    at: usize,
}

impl<'a> Screen<'a> {
    fn put(&mut self, s: &'a str, w: usize) {
        let end = self.at + w;
        if self.cells.len() < end {
            self.cells.resize(end, " ");
        }
        // Writing over half of a wide character blanks the other half.
        if self.cells[self.at].is_empty() && self.at > 0 {
            self.cells[self.at - 1] = " ";
        }
        if self.cells.get(end) == Some(&"") {
            self.cells[end] = " ";
        }
        self.cells[self.at..end].fill("");
        self.cells[self.at] = s;
        self.at = end;
    }

    /// A cursor move or line erase; other control sequences do nothing.
    fn control(&mut self, params: &str, last: char) {
        let n: usize = params.parse().unwrap_or(0).min(1000);
        match last {
            'K' if n == 0 => self.cells.truncate(self.at),
            'K' if n == 2 => self.cells.clear(),
            'G' => self.at = n.max(1) - 1,
            'C' => self.at += n.max(1),
            'D' => self.at = self.at.saturating_sub(n.max(1)),
            _ => {}
        }
        self.at = self.at.min(self.cells.len().max(1000));
    }

    fn end(&mut self, out: &mut String) {
        out.extend(self.cells.drain(..));
        self.at = 0;
    }
}

/// `tab` expands tabs to stops that far apart; `terminal` lets the text move
/// the cursor, else a lone carriage return starts a new line.
pub(crate) fn scrub(text: &str, tab: Option<usize>, terminal: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut screen = Screen::default();
    let mut chars = text.char_indices().peekable();
    let mut before = ' ';
    while let Some((i, c)) = chars.next() {
        // The 7-bit `ESC x` and the 8-bit C1 forms mean the same.
        let kind = match c {
            '\x1b' => {
                match chars.next_if(|(_, n)| matches!(n, '[' | ']' | 'P' | 'X' | '^' | '_')) {
                    Some((_, n)) => n,
                    None => {
                        while chars.next_if(|(_, n)| matches!(n, ' '..='/')).is_some() {}
                        chars.next_if(|(_, n)| matches!(n, '0'..='~'));
                        continue;
                    }
                }
            }
            '\u{9b}' => '[',
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => ']',
            _ => '\0',
        };
        match kind {
            '\0' => {}
            '[' => {
                let from = chars.peek().map_or(text.len(), |(j, _)| *j);
                let mut to = from;
                while let Some((j, _)) = chars.next_if(|(_, n)| matches!(n, '0'..='?')) {
                    to = j + 1;
                }
                let mut plain = true;
                while chars.next_if(|(_, n)| matches!(n, ' '..='/')).is_some() {
                    plain = false;
                }
                if let Some((_, last)) = chars.next_if(|(_, n)| matches!(n, '@'..='~'))
                    && plain
                    && terminal
                {
                    screen.control(&text[from..to], last);
                }
                continue;
            }
            // A string (title, link, image data) up to BEL or ST. One left
            // open ends with its line rather than hiding all that follows.
            _ => {
                while let Some((_, n)) = chars.next_if(|(_, n)| *n != '\n') {
                    match n {
                        '\x07' | '\u{9c}' | '\x18' | '\x1a' => break,
                        '\x1b' => {
                            chars.next_if(|(_, n)| *n == '\\');
                            break;
                        }
                        _ => {}
                    }
                }
                continue;
            }
        }
        match c {
            '\n' | '\x0b' | '\x0c' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                screen.end(&mut out);
                out.push('\n');
            }
            '\r' if terminal => screen.at = 0,
            '\r' if chars.peek().is_some_and(|(_, n)| *n != '\n') => {
                screen.end(&mut out);
                out.push('\n');
            }
            '\x08' if terminal => screen.at = screen.at.saturating_sub(1),
            '\t' => match tab {
                Some(stop) => {
                    screen.at += stop - screen.at % stop;
                    if screen.cells.len() < screen.at {
                        screen.cells.resize(screen.at, " ");
                    }
                }
                None => screen.put("\t", 1),
            },
            c if c.is_control() || hidden(c) => {}
            // Joiners matter to emoji and to some scripts, never to ASCII.
            '\u{200c}' | '\u{200d}' if before.is_ascii() => {}
            c => {
                let end = i + c.len_utf8();
                let w = c.width().unwrap_or(0);
                if w == 0 || before == '\u{200d}' {
                    // Part of the cluster before it.
                    let to = screen.at.min(screen.cells.len());
                    let lead = screen.cells[..to].iter_mut().rev().find(|s| !s.is_empty());
                    if let Some(cell) = lead {
                        let start = (cell.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize);
                        if start < i && start + cell.len() == i {
                            *cell = &text[start..end];
                        }
                    }
                } else {
                    screen.put(&text[i..end], w);
                }
                before = c;
            }
        }
    }
    screen.end(&mut out);
    out
}

/// One line, at most `max` columns, ending in `…` when cut.
pub fn clip(s: &str, max: usize) -> String {
    let mut one = String::new();
    let mut used = 0;
    for word in s.split_whitespace() {
        if !one.is_empty() {
            one.push(' ');
        }
        one.push_str(word);
        used += width(word) + 1;
        // Enough to know it gets cut.
        if used > max.saturating_add(1) {
            break;
        }
    }
    clip_raw(&one, max)
}

/// Like [`clip`], keeping the spacing as it is.
pub fn clip_raw(s: &str, max: usize) -> String {
    let mut used = 0;
    let mut fits = 0;
    let over = s.grapheme_indices(true).any(|(i, g)| {
        used += g.width();
        if used < max {
            fits = i + g.len();
        }
        used > max
    });
    if !over {
        return s.to_owned();
    }
    let mut out = s[..fits].to_owned();
    if max > 0 {
        out.push('…');
    }
    out
}

/// A path as short as it can be read: relative to `cwd`, else with `~`.
pub fn short_path(path: &str, cwd: &std::path::Path, home: &std::path::Path) -> String {
    let p = std::path::Path::new(path);
    if let Ok(rel) = p.strip_prefix(cwd) {
        let rel = rel.display().to_string();
        return if rel.is_empty() { ".".into() } else { rel };
    }
    match p.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".into(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.to_owned(),
    }
}

/// "1.2k", "34k", "1.5M".
pub fn count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{:.1}k", n as f64 / 1e3),
        10_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// "0.8s", "42s", "3m 05s", "1h 12m".
pub fn duration(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=9 => format!("{:.1}s", d.as_secs_f32()),
        10..=59 => format!("{s}s"),
        60..=3_599 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3_600, s % 3_600 / 60),
    }
}

/// How long ago `then` was (both unix seconds): "now", "5m", "3h", "2d", "6w".
pub fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..=59 => "now".into(),
        60..=3_599 => format!("{}m", s / 60),
        3_600..=86_399 => format!("{}h", s / 3_600),
        86_400..=1_209_599 => format!("{}d", s / 86_400),
        _ => format!("{}w", s / 604_800),
    }
}

/// How a row continues the one above it when copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Join {
    #[default]
    Newline,
    /// Wrapped at a space.
    Space,
    /// Wrapped inside a word.
    Nothing,
}

/// What a click on a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// Open or close the entry.
    Fold,
    /// Spread out or fold a run of exploring steps.
    Group,
    Copy(String),
    File(PathBuf, Option<u32>),
}

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub line: Line<'static>,
    /// Leading columns that are decoration, left out of copies.
    pub skip: usize,
    pub join: Join,
    pub hit: Option<Hit>,
}

impl Row {
    pub fn new(spans: Vec<Span<'static>>) -> Self {
        Self {
            line: Line::from(spans),
            ..Self::default()
        }
    }
    pub fn blank() -> Self {
        Self::default()
    }
    pub fn skip(mut self, cols: usize) -> Self {
        self.skip = cols;
        self
    }
    pub fn hit(mut self, hit: Hit) -> Self {
        self.hit = Some(hit);
        self
    }
    /// Fill the rest of the row with `style`'s background.
    pub fn pad(mut self, to: usize, style: Style) -> Self {
        let w: usize = self.line.spans.iter().map(|s| width(&s.content)).sum();
        if w < to {
            self.line
                .spans
                .push(Span::styled(" ".repeat(to - w), style));
        }
        self
    }
    /// Drop whatever lies past column `to`.
    pub fn cut(&mut self, to: usize) {
        cut(&mut self.line.spans, to);
    }
    /// The text between two columns, decoration left out.
    pub fn text(&self, from: usize, to: usize) -> String {
        let from = from.max(self.skip);
        let mut out = String::new();
        let mut col = 0;
        for g in self
            .line
            .spans
            .iter()
            .flat_map(|s| s.content.graphemes(true))
        {
            let w = g.width();
            if col >= from && col < to && !g.contains(char::is_control) {
                out.push_str(g);
            }
            col += w;
        }
        out.truncate(out.trim_end().len());
        out
    }
}

/// Shorten spans to at most `max` columns.
fn cut(spans: &mut Vec<Span<'static>>, max: usize) {
    let mut used = 0;
    for i in 0..spans.len() {
        let over = spans[i].content.grapheme_indices(true).find(|(_, g)| {
            used += g.width();
            used > max
        });
        if let Some((at, _)) = over {
            spans[i].content.to_mut().truncate(at);
            spans.truncate(i + usize::from(at > 0));
            return;
        }
    }
}

/// Wrap styled text to `width` columns at word boundaries. `first` and `rest`
/// are the decorations before the first and the following rows. A character
/// too wide for the whole row shows as `…`.
pub fn wrap(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
) -> Vec<Row> {
    wrap_ranges(spans, width, first, rest)
        .into_iter()
        .map(|(row, _)| row)
        .collect()
}

/// [`wrap`], with the grapheme clusters of `spans` each row holds.
pub(crate) fn wrap_ranges(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
) -> Vec<(Row, Range<usize>)> {
    if width == 0 {
        return vec![(Row::default(), 0..0)];
    }
    let cells: Vec<(&str, usize, Style)> = spans
        .iter()
        .flat_map(|s| s.content.graphemes(true).map(|g| (g, s.style)))
        .filter_map(|(g, style)| match g {
            "\t" => Some((" ", 1, style)),
            g if g.contains(char::is_control) => None,
            g => Some((g, g.width(), style)),
        })
        .collect();
    // Past the last visible character there is nothing to make rows for.
    let inked = cells.iter().rposition(|c| c.0 != " ").map_or(0, |i| i + 1);
    let mut rows = Vec::new();
    let mut start = 0;
    let mut join = Join::Newline;
    loop {
        let mut line = if rows.is_empty() { first } else { rest }.to_vec();
        cut(&mut line, width.saturating_sub(2));
        let skip = line.iter().map(|s| self::width(&s.content)).sum::<usize>();
        let room = width - skip;
        // A row may break at a space only after a word, so indentation stays.
        let (mut end, mut used, mut word, mut space) = (start, 0, false, None);
        while end < cells.len() && used + cells[end].1 <= room {
            if cells[end].0 != " " {
                word = true;
            } else if word {
                space = Some(end);
            }
            used += cells[end].1;
            end += 1;
        }
        let mut next = end;
        let mut next_join = Join::Nothing;
        let mut body: Vec<Span<'static>> = Vec::new();
        if end < cells.len() {
            if cells[end].0 == " " {
                next = end + 1;
                next_join = Join::Space;
            } else if let Some(at) = space {
                end = at;
                next = at + 1;
                next_join = Join::Space;
            } else if end == start {
                body.push(Span::styled("…", cells[end].2));
                next = end + 1;
            }
        }
        for (g, _, style) in &cells[start..end] {
            match body.last_mut() {
                Some(last) if last.style == *style => last.content.to_mut().push_str(g),
                _ => body.push(Span::styled((*g).to_owned(), *style)),
            }
        }
        line.append(&mut body);
        let row = Row {
            line: Line::from(line),
            skip,
            join,
            hit: None,
        };
        rows.push((row, start..next.max(end)));
        if next >= inked {
            return rows;
        }
        start = next;
        join = next_join;
    }
}

/// Wrap plain text of any number of lines in one style.
pub fn wrap_plain(
    text: &str,
    style: Style,
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
) -> Vec<Row> {
    text.split('\n')
        .enumerate()
        .flat_map(|(i, l)| {
            let first = if i == 0 { first } else { rest };
            wrap(&[Span::styled(l.to_owned(), style)], width, first, rest)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn plain(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| r.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn sanitize_table() {
        for (raw, want) in [
            ("plain", "plain"),
            ("\x1b[31mred\x1b[0m", "red"),
            ("\x1b]0;title\x07after", "after"),
            ("\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\", "link"),
            ("\x1b(Bok", "ok"),
            ("a\tb", "a       b"),
            ("1234567\tx\t日\ty", "1234567 x       日      y"),
            ("10%\r50%\r100%\ndone", "100%\ndone"),
            ("crlf\r\nnext", "crlf\nnext"),
            ("cut \x1b[", "cut "),
            // A shorter line over a longer one leaves its end, unless erased.
            ("downloading\rdone", "doneloading"),
            ("downloading\rdone\x1b[K", "done"),
            ("downloading\r\x1b[2Kdone", "done"),
            ("50%\x1b[1G100%", "100%"),
            ("ab\x08c", "ac"),
            ("_\x08a b\x08b", "a b"),
            ("日本\rx", "x 本"),
            ("\x1b[1;31 qa\x1b[?25lb", "ab"),
            ("\x1b[12\nhello", "\nhello"),
            ("\x1b]0;never closed\nstill here", "\nstill here"),
            ("\x1b\nx", "\nx"),
            ("\u{9b}31mred\u{9d}0;t\u{9c}!", "red!"),
            ("page\x0ctwo\x0bthree\u{2028}four", "page\ntwo\nthree\nfour"),
            (
                "rm \u{202e}fdp.exe\u{2066} a\u{200b}b\u{feff}\u{e0041}",
                "rm fdp.exe ab",
            ),
            (
                "l\u{200d}s 👩\u{200d}💻 é e\u{301}",
                "ls 👩\u{200d}💻 é e\u{301}",
            ),
            ("\x1b[999999999Cx\x07", &format!("{}x", " ".repeat(1000))),
        ] {
            assert_eq!(sanitize(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn wrap_table() {
        for (text, width, want) in [
            ("", 10, vec![""]),
            ("fits", 10, vec!["fits"]),
            ("two words", 5, vec!["two", "words"]),
            ("exact fit", 9, vec!["exact fit"]),
            ("exact fits", 5, vec!["exact", "fits"]),
            ("unbreakable", 4, vec!["unbr", "eaka", "ble"]),
            ("a unbreakable", 6, vec!["a", "unbrea", "kable"]),
            ("日本語", 4, vec!["日本", "語"]),
            ("日", 1, vec!["…"]),
            ("ab", 0, vec![""]),
            ("a b", 1, vec!["a", "b"]),
            ("    indented", 8, vec!["    inde", "nted"]),
            ("    a b", 6, vec!["    a", "b"]),
            ("hello     ", 5, vec!["hello"]),
            ("👩‍💻 dev", 3, vec!["👩‍💻", "dev"]),
        ] {
            let rows = wrap(&[Span::raw(text)], width, &[], &[]);
            assert_eq!(plain(&rows), want, "{text:?} at {width}");
        }
    }

    #[test]
    fn source_text_hides_nothing() {
        for (raw, want) in [
            ("rm -rf /\recho hi", "rm -rf /\necho hi"),
            ("a\x08b\x1b[2Kc\tz\r\n", "abc\tz\n"),
        ] {
            assert_eq!(sanitize_source(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn prefixes_never_overflow_and_long_lines_stay_quick() {
        let prefix = [Span::raw("▎ ▎ ▎ ")];
        for width in 1..10 {
            for row in wrap(&[Span::raw("日本 text")], width, &prefix, &prefix) {
                assert!(row.line.width() <= width, "{width}: {:?}", row.line);
            }
        }
        let long = "word ".repeat(100_000) + &"x".repeat(500_000);
        let at = std::time::Instant::now();
        let rows = wrap(&[Span::raw(sanitize(&long))], 80, &[], &[]);
        assert!(rows.len() > 6_000 && at.elapsed().as_secs() < 10);
        assert_eq!(width(&clip(&long, 20)), 20);
    }

    /// Random Markdown, ANSI and diff pieces, from a fixed seed, through every
    /// function that makes rows.
    #[test]
    fn any_input_makes_rows_that_fit_and_copy_clean() {
        use crate::{diff, markdown, theme::Theme};
        const PIECES: &[&str] = &[
            "a",
            "word ",
            " ",
            "    ",
            "\n",
            "\n\n",
            "\r",
            "\t",
            "\x08",
            "\x0c",
            "\x1b",
            "\x1b[",
            "31m",
            "2K",
            "999C",
            "\x1b]0;",
            "\x07",
            "\u{9b}",
            "\u{202e}",
            "\u{200d}",
            "👩",
            "日本",
            "\u{301}",
            "❤\u{fe0f}",
            "🇬",
            "لا",
            "\0",
            "# ",
            "> ",
            "- ",
            "1. ",
            "- [x] ",
            "`",
            "```",
            "```rs\n",
            "|",
            "|-|",
            "*",
            "**",
            "~~",
            "[",
            "](",
            ")",
            "!",
            "<",
            ">",
            "<br>",
            "[^1]",
            "$",
            "$$",
            "---",
            "\\",
            "\"",
            "'",
            "/*",
            "src/text.rs:3",
            "@@ -1,3 +1,3 @@\n",
            "@@@ ",
            "+",
            "diff --git a/x b/x\n",
            "--- a\n",
            "+++ b\n",
            "http://a.b",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let theme = Theme::new(true);
        let cwd = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for round in 0..1_500 {
            let mut make = || {
                let len = next(60);
                (0..len)
                    .map(|_| PIECES[next(PIECES.len())])
                    .collect::<String>()
            };
            let (a, b) = (make(), make());
            let width = next(if round % 2 == 0 { 8 } else { 100 });
            let clean = sanitize(&a);
            let prefix = [Span::raw("▎ 1. ")];
            let mut rows = wrap_plain(&clean, Style::new(), width, &prefix, &prefix);
            rows.extend(wrap(&[Span::raw(a.clone())], width, &[], &prefix));
            rows.extend(markdown::render(&a, width, Some(cwd), &theme));
            rows.extend(diff::rows(&diff::between(&a, &b), "x.rs", width, &theme));
            for file in diff::parse(&a, "x.md") {
                rows.extend(diff::rows(&file.lines, &file.path, width, &theme));
            }
            for row in &rows {
                assert!(row.line.width() <= width, "{width}: {a:?} / {b:?}");
                let text = row.text(0, usize::MAX);
                assert!(!text.contains(char::is_control), "{a:?} / {b:?}: {text:?}");
            }
            assert!(super::width(&clip(&clean, width)) <= width);
        }
    }

    #[test]
    fn wrapped_rows_copy_back_to_the_original_text() {
        let text = "the quick brown fox jumpsoverthelazydog again";
        for width in 4..50 {
            let rows = wrap(
                &[Span::raw(text)],
                width,
                &[Span::raw("• ")],
                &[Span::raw("  ")],
            );
            let mut back = String::new();
            for r in &rows {
                if !back.is_empty() && r.join == Join::Space {
                    back.push(' ');
                }
                back.push_str(&r.text(0, usize::MAX));
                assert!(r.line.width() <= width.max(3), "row too wide at {width}");
            }
            assert_eq!(back, text, "width {width}");
        }
    }

    #[test]
    fn labels() {
        for (n, want) in [
            (0, "0"),
            (999, "999"),
            (1_234, "1.2k"),
            (45_600, "45k"),
            (2_500_000, "2.5M"),
        ] {
            assert_eq!(count(n), want);
        }
        for (secs, want) in [
            (0.84, "0.8s"),
            (42.0, "42s"),
            (185.0, "3m 05s"),
            (4_320.0, "1h 12m"),
        ] {
            assert_eq!(duration(Duration::from_secs_f64(secs)), want);
        }
        for (s, want) in [
            (5, "now"),
            (300, "5m"),
            (7_200, "2h"),
            (172_800, "2d"),
            (3_628_800, "6w"),
        ] {
            assert_eq!(ago(1_000, 1_000 + s), want);
        }
        assert_eq!(clip("a  b\nc", 10), "a b c");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 0), "");
        let (cwd, home) = (
            std::path::Path::new("/h/me/p"),
            std::path::Path::new("/h/me"),
        );
        assert_eq!(short_path("/h/me/p/src/a.rs", cwd, home), "src/a.rs");
        assert_eq!(short_path("/h/me/x", cwd, home), "~/x");
        assert_eq!(short_path("/etc/x", cwd, home), "/etc/x");
    }
}
