//! Diffs as data: from two texts, or parsed from git's unified format. Drawn
//! the same way in tool cards, approvals and the changes panel.

use crate::highlight::Highlighter;
use crate::text::{Row, scrub, wrap};
use crate::theme::{Depth, Theme};
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Context,
    Added,
    Removed,
    /// Lines left out here.
    Gap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub mark: Mark,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

impl DiffLine {
    fn plain(mark: Mark, text: &str) -> Self {
        Self {
            mark,
            old: None,
            new: None,
            text: text.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDiff {
    pub path: String,
    /// "new", "deleted", "renamed from x", "binary"; empty for an edit.
    pub note: String,
    pub lines: Vec<DiffLine>,
}

pub fn tally(lines: &[DiffLine]) -> (usize, usize) {
    let of = |m| lines.iter().filter(|l| l.mark == m).count();
    (of(Mark::Added), of(Mark::Removed))
}

/// Unchanged lines kept around a change.
const CONTEXT: usize = 3;
/// Past this many added and removed lines, the middle is one replacement.
const MAX_EDITS: usize = 2_000;
/// Lines of one file laid out; the rest are only counted.
const MAX_SHOWN: usize = 5_000;
/// Longer lines get no word emphasis.
const MAX_EMPHASIS: usize = 2_000;

/// The shortest edit from `a` to `b` (Myers), or `None` past `max` edits.
/// Each step is a kept, removed or added item, in order.
fn edits<T: PartialEq>(a: &[T], b: &[T], max: usize) -> Option<Vec<Mark>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = max.min(a.len() + b.len()) as isize;
    if (n - m).abs() > max {
        return None;
    }
    let zero = max + 1;
    // `far[zero + k]`: how far into `a` diagonal `k` has got.
    let mut far = vec![0isize; 2 * zero as usize + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    // Whether diagonal `k` is reached by adding (from above) at step `d`.
    let down = |k: isize, d: isize, at: &dyn Fn(isize) -> isize| {
        k == -d || (k != d && at(k - 1) < at(k + 1))
    };
    'found: {
        for d in 0..=max {
            trace.push(far[(zero - d) as usize..=(zero + d) as usize].to_vec());
            for k in (-d..=d).step_by(2) {
                let at = |k: isize| far[(zero + k) as usize];
                let mut x = if down(k, d, &at) {
                    at(k + 1)
                } else {
                    at(k - 1) + 1
                };
                while x < n && x - k < m && a[x as usize] == b[(x - k) as usize] {
                    x += 1;
                }
                far[(zero + k) as usize] = x;
                if x >= n && x - k >= m {
                    break 'found;
                }
            }
        }
        return None;
    }
    let mut steps = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, seen) in trace.iter().enumerate().skip(1).rev() {
        let d = d as isize;
        let at = |k: isize| seen[(d + k) as usize];
        let k = x - y;
        let added = down(k, d, &at);
        let from = if added { k + 1 } else { k - 1 };
        let (px, py) = (at(from), at(from) - from);
        let start = if added { px } else { px + 1 };
        steps.extend((start..x).map(|_| Mark::Context));
        steps.push(if added { Mark::Added } else { Mark::Removed });
        (x, y) = (px, py);
    }
    steps.extend((0..x).map(|_| Mark::Context));
    steps.reverse();
    Some(steps)
}

/// The line diff from `old` to `new`, long unchanged runs folded.
pub fn between(old: &str, new: &str) -> Vec<DiffLine> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let middle = edits(ma, mb, MAX_EDITS).unwrap_or_else(|| {
        let mut all = vec![Mark::Removed; ma.len()];
        all.resize(ma.len() + mb.len(), Mark::Added);
        all
    });

    let (mut olds, mut news) = (a.iter(), b.iter());
    let mut all: Vec<DiffLine> = std::iter::repeat_n(Mark::Context, head)
        .chain(middle)
        .chain(std::iter::repeat_n(Mark::Context, tail))
        .map(|mark| {
            let text = match mark {
                Mark::Removed => olds.next(),
                Mark::Added => news.next(),
                _ => {
                    olds.next();
                    news.next()
                }
            };
            DiffLine::plain(mark, text.copied().unwrap_or_default())
        })
        .collect();
    // Within a change, what went comes before what came.
    let changed = |l: &DiffLine| l.mark != Mark::Context;
    for run in all.chunk_by_mut(|x, y| changed(x) && changed(y)) {
        run.sort_by_key(|l| l.mark == Mark::Added);
    }
    fold(all)
}

/// Keep [`CONTEXT`] unchanged lines around changes; a gap stands for the rest.
fn fold(lines: Vec<DiffLine>) -> Vec<DiffLine> {
    let changed: Vec<usize> = (0..lines.len())
        .filter(|i| lines[*i].mark != Mark::Context)
        .collect();
    let mut out: Vec<DiffLine> = Vec::new();
    let mut at = 0;
    for (i, line) in lines.into_iter().enumerate() {
        while at < changed.len() && changed[at] + CONTEXT < i {
            at += 1;
        }
        if changed.get(at).is_some_and(|c| c.abs_diff(i) <= CONTEXT) {
            out.push(line);
        } else if out.last().is_none_or(|l| l.mark != Mark::Gap) {
            out.push(DiffLine::plain(Mark::Gap, ""));
        }
    }
    // Gaps at the ends say nothing.
    if out.first().is_some_and(|l| l.mark == Mark::Gap) {
        out.remove(0);
    }
    if out.last().is_some_and(|l| l.mark == Mark::Gap) {
        out.pop();
    }
    out
}

/// A path as git writes it: perhaps quoted with C escapes.
fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = inner.bytes().peekable();
    while let Some(b) = bytes.next() {
        let b = match b {
            b'\\' => match bytes.next().unwrap_or(b'\\') {
                b'n' => b'\n',
                b't' => b'\t',
                first @ b'0'..=b'7' => {
                    let mut value = first - b'0';
                    for _ in 0..2 {
                        if let Some(d) = bytes.next_if(|d| (b'0'..=b'7').contains(d)) {
                            value = value.wrapping_mul(8).wrapping_add(d - b'0');
                        }
                    }
                    value
                }
                other => other,
            },
            b => b,
        };
        out.push(b);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path of a `---` or `+++` line; `None` for `/dev/null`.
fn side(rest: &str) -> Option<String> {
    // Plain diffs put a timestamp after a tab.
    let path = unquote(rest.split('\t').next().unwrap_or(rest).trim_end());
    let short = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/"));
    (path != "/dev/null").then(|| short.unwrap_or(&path).to_owned())
}

/// The new path of a `diff --git a/x b/x` line.
fn git_path(rest: &str) -> String {
    let half = rest.len() / 2;
    // Both names alike, so the space in the middle is the one between them.
    let same = rest
        .get(half + 1..)
        .is_some_and(|b| rest.get(..half) == Some(b.replacen("b/", "a/", 1).as_str()));
    let split = rest
        .find(" \"b/")
        .or(same.then_some(half))
        .or_else(|| rest.rfind(" b/"));
    split
        .and_then(|at| side(&rest[at + 1..]))
        .unwrap_or_else(|| rest.to_owned())
}

/// What a hunk still owes: per parent (one, or more in a combined diff) and
/// for the new file, the next line number and the lines left.
#[derive(Default)]
struct Hunk {
    old: Vec<(u32, u32)>,
    new: (u32, u32),
}

impl Hunk {
    /// From an `@@ -a,b +c,d @@` header. One without ranges runs to the next
    /// header and numbers nothing.
    fn new(header: &str) -> Self {
        let columns = header.bytes().take_while(|b| *b == b'@').count() - 1;
        let range = |r: &str| {
            let (start, count) = r[1..].split_once(',').unwrap_or((&r[1..], "1"));
            Some((start.parse().ok()?, count.parse().ok()?))
        };
        let ranges = |sign| {
            header
                .split(' ')
                .filter(move |r| r.starts_with(sign))
                .filter_map(range)
        };
        let mut old: Vec<(u32, u32)> = ranges('-').collect();
        let new = ranges('+').next();
        if old.is_empty() || new.is_none() {
            old = vec![(0, u32::MAX); columns.max(1)];
        }
        Self {
            old,
            new: new.unwrap_or((0, u32::MAX)),
        }
    }

    /// The next line of the body, or `None` if `line` isn't part of it.
    fn take(&mut self, line: &str) -> Option<Option<DiffLine>> {
        let done = self.new.1 == 0 && self.old.iter().all(|o| o.1 == 0);
        if done || line.starts_with('\\') {
            // "No newline at end of file" says nothing to show.
            return line.starts_with('\\').then_some(None);
        }
        let columns = self.old.len();
        let signs = &line.as_bytes()[..columns.min(line.len())];
        if !signs.iter().all(|b| b" +-".contains(b)) {
            return None;
        }
        let removed = signs.contains(&b'-');
        let mark = if removed {
            Mark::Removed
        } else if signs.contains(&b'+') {
            Mark::Added
        } else {
            Mark::Context
        };
        let step = |(next, left): &mut (u32, u32)| {
            let number = (*next > 0).then_some(*next);
            *next = next.saturating_add(u32::from(*next > 0));
            *left = left.saturating_sub(1);
            number
        };
        let mut old = None;
        for (i, parent) in self.old.iter_mut().enumerate() {
            let sign = signs.get(i).copied().unwrap_or(b' ');
            if sign == if removed { b'-' } else { b' ' } {
                let number = step(parent);
                old = old.or(number.filter(|_| i == 0));
            }
        }
        let new = (!removed).then(|| step(&mut self.new)).flatten();
        Some(Some(DiffLine {
            mark,
            old,
            new,
            text: line.get(columns..).unwrap_or("").to_owned(),
        }))
    }
}

/// Parse unified diff text. `path` names the file when the text has no header.
pub fn parse(text: &str, path: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut hunk = Hunk::default();
    // The `---` path, which names a deleted file.
    let mut from = None;
    let named = |path: String| FileDiff {
        path,
        ..FileDiff::default()
    };
    for line in text.lines() {
        if let Some(taken) = hunk.take(line) {
            if let (Some(file), Some(line)) = (files.last_mut(), taken) {
                file.lines.push(line);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // The `+++` line, when there is one, is exact.
            files.push(named(git_path(rest)));
            hunk = Hunk::default();
        } else if let Some(rest) = line
            .strip_prefix("diff --cc ")
            .or_else(|| line.strip_prefix("diff --combined "))
        {
            files.push(named(unquote(rest)));
            hunk = Hunk::default();
        } else if line.starts_with("@@") {
            if files.is_empty() {
                files.push(named(path.to_owned()));
            }
            hunk = Hunk::new(line);
            if let Some(file) = files.last_mut().filter(|f| !f.lines.is_empty()) {
                file.lines.push(DiffLine::plain(Mark::Gap, ""));
            }
        } else if let Some(p) = line.strip_prefix("--- ") {
            from = side(p);
        } else if let Some(p) = line.strip_prefix("+++ ") {
            if files.last().is_none_or(|f| !f.lines.is_empty()) {
                files.push(FileDiff::default());
            }
            let file = files.last_mut().expect("just ensured");
            if let Some(p) = side(p).or(from.take()) {
                file.path = p;
            }
            hunk = Hunk::default();
        } else if let Some(file) = files.last_mut() {
            const NOTES: &[(&str, &str, &str)] = &[
                ("new file", "new", ""),
                ("deleted file", "deleted", ""),
                ("Binary files", "binary", ""),
                ("GIT binary patch", "binary", ""),
                ("rename from ", "renamed from ", "name"),
                ("copy from ", "copied from ", "name"),
                ("old mode ", "mode ", "rest"),
                ("new mode ", "→ ", "rest"),
            ];
            if let Some((start, note, then)) = NOTES.iter().find(|(p, ..)| line.starts_with(p)) {
                let rest = match *then {
                    "name" => unquote(&line[start.len()..]),
                    "rest" => line[start.len()..].to_owned(),
                    _ => String::new(),
                };
                if !file.note.is_empty() {
                    file.note.push(' ');
                }
                file.note += &format!("{note}{rest}");
            } else if let Some(to) = line
                .strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("copy to "))
            {
                file.path = unquote(to);
            }
        }
    }
    files
}

/// Words, runs of blanks, and single other characters.
fn tokens(text: &str) -> Vec<&str> {
    let class = |c: char| (c.is_alphanumeric() || c == '_', c == ' ');
    let mut out = Vec::new();
    let mut from = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let joins = chars
            .peek()
            .is_some_and(|(_, n)| class(*n) == class(c) && class(c) != (false, false));
        if !joins {
            let end = i + c.len_utf8();
            out.push(&text[from..end]);
            from = end;
        }
    }
    out
}

/// The byte ranges that changed in each of a removed and an added line, when
/// they are alike enough for that to mean something.
fn changed_words(old: &str, new: &str) -> Option<[Vec<Range<usize>>; 2]> {
    if old.len().max(new.len()) > MAX_EMPHASIS {
        return None;
    }
    let (a, b) = (tokens(old), tokens(new));
    let steps = edits(&a, &b, a.len() + b.len())?;
    let mut ranges = [Vec::<Range<usize>>::new(), Vec::new()];
    let (mut at, mut next, mut common) = ([0, 0], [0, 0], 0);
    let inked = |s: &str| s.bytes().filter(|b| *b != b' ').count();
    for mark in steps {
        let sides: &[usize] = match mark {
            Mark::Removed => &[0],
            Mark::Added => &[1],
            _ => &[0, 1],
        };
        for &s in sides {
            let token = [&a, &b][s][next[s]];
            let range = at[s]..at[s] + token.len();
            next[s] += 1;
            at[s] = range.end;
            if mark == Mark::Context {
                common += inked(token) * s;
            } else {
                match ranges[s].last_mut() {
                    Some(last) if last.end == range.start => last.end = range.end,
                    _ => ranges[s].push(range),
                }
            }
        }
    }
    (common * 2 >= inked(old).max(inked(new))).then_some(ranges)
}

/// Patch `style` over the given byte ranges of the spans.
fn emphasize(
    spans: Vec<Span<'static>>,
    ranges: &[Range<usize>],
    style: Style,
) -> Vec<Span<'static>> {
    if ranges.is_empty() {
        return spans;
    }
    let mut out = Vec::new();
    let mut at = 0;
    let mut ranges = ranges.iter().peekable();
    for span in spans {
        let end = at + span.content.len();
        let mut from = at;
        while from < end {
            while ranges.next_if(|r| r.end <= from).is_some() {}
            let (to, inside) = match ranges.peek() {
                Some(r) if r.start <= from => (r.end.min(end), true),
                Some(r) => (r.start.min(end), false),
                None => (end, false),
            };
            let style = if inside {
                span.style.patch(style)
            } else {
                span.style
            };
            out.push(Span::styled(
                span.content[from - at..to - at].to_owned(),
                style,
            ));
            from = to;
        }
        at = end;
    }
    out
}

/// Draw diff lines: numbers when known, a sign, tinted changes with the
/// changed words brighter, wrapped.
pub fn rows(lines: &[DiffLine], path: &str, width: usize, theme: &Theme) -> Vec<Row> {
    let shown = &lines[..lines.len().min(MAX_SHOWN)];
    let digits = shown
        .iter()
        .filter_map(|l| l.new.or(l.old))
        .max()
        .map_or(0, |n| n.to_string().len());
    let texts: Vec<String> = shown
        .iter()
        // A stray return must not hide anything.
        .map(|l| scrub(&l.text, Some(4), false).replace('\n', " "))
        .collect();

    // Pair the removed and added lines of each change, in order.
    let mut emphasis: Vec<Vec<Range<usize>>> = vec![Vec::new(); shown.len()];
    let changed = |i: usize| matches!(shown[i].mark, Mark::Added | Mark::Removed);
    let mut i = 0;
    while i < shown.len() {
        let run = (i..shown.len()).take_while(|j| changed(*j)).count();
        let of = |m| (i..i + run).filter(move |j| shown[*j].mark == m);
        for (old, new) in of(Mark::Removed).zip(of(Mark::Added)) {
            if let Some([a, b]) = changed_words(&texts[old], &texts[new]) {
                (emphasis[old], emphasis[new]) = (a, b);
            }
        }
        i += run.max(1);
    }

    // Each side keeps its own open comments and strings.
    let fresh = || Highlighter::for_path(Path::new(path));
    let (mut before, mut after) = (fresh(), fresh());
    let mut out = Vec::new();
    for ((line, text), words) in shown.iter().zip(&texts).zip(&emphasis) {
        let (sign, tint, word, sign_style) = match line.mark {
            Mark::Added => ("+", theme.bg_added, theme.bg_added_word, theme.green()),
            Mark::Removed => ("-", theme.bg_removed, theme.bg_removed_word, theme.red()),
            Mark::Context => (" ", theme.bg, theme.bg, theme.dim()),
            Mark::Gap => {
                (before, after) = (fresh(), fresh());
                let gap = Span::styled(format!("{:>digits$} ⋯", ""), theme.dim());
                out.extend(wrap(&[gap], width, &[], &[]));
                continue;
            }
        };
        let tinted = line.mark != Mark::Context;
        let bg = Style::new().bg(theme.c(tint));
        let number = line
            .new
            .or(line.old)
            .map_or(String::new(), |n| n.to_string());
        let gutter = if digits > 0 { digits + 1 } else { 0 };
        let quiet = if tinted { theme.on_tint() } else { theme.dim() };
        let first = [
            Span::styled(
                format!("{number:>digits$}{}", if digits > 0 { " " } else { "" }),
                quiet.patch(bg),
            ),
            Span::styled(format!("{sign} "), sign_style.patch(bg)),
        ];
        let rest = [Span::styled(" ".repeat(gutter + 2), bg)];
        let base = if tinted { theme.fg() } else { theme.muted() }.patch(bg);
        let mut spans = match line.mark {
            Mark::Removed => before.line(text, theme, base),
            Mark::Added => after.line(text, theme, base),
            _ => {
                before.line(text, theme, base);
                after.line(text, theme, base)
            }
        };
        if tinted {
            for span in &mut spans {
                if span.style.fg == theme.dim().fg {
                    span.style = span.style.patch(quiet);
                }
            }
            let mut mark = Style::new().bg(theme.c(word));
            if theme.depth == Depth::Mono {
                mark = mark.add_modifier(Modifier::UNDERLINED);
            }
            spans = emphasize(spans, words, mark);
        }
        for row in wrap(&spans, width, &first, &rest) {
            out.push(row.pad(width, bg));
        }
    }
    if let left @ 1.. = lines.len() - shown.len() {
        let note = Span::styled(format!("⋯ {left} more lines"), theme.dim());
        out.extend(wrap(&[note], width, &[], &[]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "+a", "-b", " c", "~" per line.
    fn short(lines: &[DiffLine]) -> Vec<String> {
        lines
            .iter()
            .map(|l| match l.mark {
                Mark::Added => format!("+{}", l.text),
                Mark::Removed => format!("-{}", l.text),
                Mark::Context => format!(" {}", l.text),
                Mark::Gap => "~".into(),
            })
            .collect()
    }

    #[test]
    fn between_table() {
        for (old, new, want) in [
            ("", "", vec![]),
            ("a", "a", vec![]),
            ("", "x\ny", vec!["+x", "+y"]),
            ("x", "", vec!["-x"]),
            ("a\nb\nc", "a\nB\nc", vec![" a", "-b", "+B", " c"]),
            (
                "1\n2\n3\n4\n5\n6",
                "1\n2\n3\n4\n5\nX",
                vec![" 3", " 4", " 5", "-6", "+X"],
            ),
            (
                "a\n1\n2\n3\n4\n5\n6\n7\n8\nb",
                "A\n1\n2\n3\n4\n5\n6\n7\n8\nB",
                vec![
                    "-a", "+A", " 1", " 2", " 3", "~", " 6", " 7", " 8", "-b", "+B",
                ],
            ),
            (
                "a\nb\nc\nd",
                "x\nb\ny\nz\nd",
                vec!["-a", "+x", " b", "-c", "+y", "+z", " d"],
            ),
            ("p\nq\n", "p\r\nr\r\n", vec![" p", "-q", "+r"]),
        ] {
            assert_eq!(short(&between(old, new)), want, "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn parses_git_output() {
        let text = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,3 +3,3 @@ fn x\n keep\n--- not a header\n+++ nor this\n keep2\n@@ -20 +20,2 @@\n z\n+w\ndiff --git a/new b/new\nnew file mode 100644\n--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+hi\n\\ No newline at end of file\ndiff --git a/old b/moved\nsimilarity index 100%\nrename from old\nrename to moved\ndiff --git a/i.png b/i.png\nBinary files a/i.png and b/i.png differ\n";
        let files = parse(text, "");
        let got: Vec<(&str, &str, Vec<String>)> = files
            .iter()
            .map(|f| (f.path.as_str(), f.note.as_str(), short(&f.lines)))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "src/a.rs",
                    "",
                    vec![
                        " keep",
                        "--- not a header",
                        "+++ nor this",
                        " keep2",
                        "~",
                        " z",
                        "+w"
                    ]
                    .into_iter()
                    .map(String::from)
                    .collect::<Vec<_>>()
                ),
                ("new", "new", vec!["+hi".into()]),
                ("moved", "renamed from old", vec![]),
                ("i.png", "binary", vec![]),
            ]
        );
        assert_eq!(files[0].lines[1].old, Some(4));
        assert_eq!(files[0].lines[6].new, Some(21));
        assert_eq!(tally(&files[0].lines), (2, 1));
    }

    #[test]
    fn parse_table() {
        for (name, text, want) in [
            (
                "quoted path",
                "diff --git \"a/caf\\303\\251 \\\"x\\\"\" \"b/caf\\303\\251 \\\"x\\\"\"\nnew file mode 100644\n",
                vec![("café \"x\"", "new", vec![])],
            ),
            (
                "spaces",
                "diff --git a/a b/c d b/a b/c d\nold mode 100644\nnew mode 100755\n",
                vec![("a b/c d", "mode 100644 → 100755", vec![])],
            ),
            (
                "plain diff with timestamps, deletion",
                "--- a.txt\t2024-01-01\n+++ /dev/null\t2024-01-02\n@@ -1 +0,0 @@\n-gone\n",
                vec![("a.txt", "", vec!["-gone"])],
            ),
            (
                "combined",
                "diff --cc m.rs\nindex 1,2..3\n--- a/m.rs\n+++ b/m.rs\n@@@ -1,2 -1,2 +1,3 @@@\n  same\n- ours\n -theirs\n++both\n +one\n",
                vec![(
                    "m.rs",
                    "",
                    vec![" same", "-ours", "-theirs", "+both", "+one"],
                )],
            ),
            (
                "short hunk before the next file",
                "diff --git a/a b/a\n@@ -1,9 +1,9 @@\n-x\ndiff --git a/b b/b\n@@ -1 +1 @@\n\n",
                vec![("a", "", vec!["-x"]), ("b", "", vec![" "])],
            ),
            (
                "no ranges",
                "@@ fn main\n a\n+b\n@@\n-c\n",
                vec![("p", "", vec![" a", "+b", "~", "-c"])],
            ),
            (
                "no newline at end",
                "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n",
                vec![("p", "", vec!["-a", "+b"])],
            ),
        ] {
            let files = parse(text, "p");
            let got: Vec<_> = files
                .iter()
                .map(|f| (f.path.as_str(), f.note.as_str(), short(&f.lines)))
                .collect();
            let want: Vec<_> = want
                .into_iter()
                .map(|(p, n, l)| (p, n, l.into_iter().map(String::from).collect()))
                .collect();
            assert_eq!(got, want, "{name}");
        }
    }

    #[test]
    fn large_texts_stay_quick_and_exact() {
        let old: Vec<String> = (0..5_000).map(|i| format!("line {i}")).collect();
        let mut new = old.clone();
        for i in (0..5_000).step_by(100) {
            new[i] = format!("changed {i}");
        }
        let at = std::time::Instant::now();
        let lines = between(&old.join("\n"), &new.join("\n"));
        assert_eq!(tally(&lines), (50, 50));
        let other: Vec<String> = (0..5_000).map(|i| format!("other {i}")).collect();
        let all = between(&old.join("\n"), &other.join("\n"));
        assert_eq!(tally(&all), (5_000, 5_000));
        let drawn = rows(&all, "a.rs", 60, &Theme::new(true));
        assert_eq!(drawn.last().unwrap().text(0, 60), "⋯ 5000 more lines");
        assert!(at.elapsed().as_secs() < 10);
    }

    #[test]
    fn rows_are_full_width_numbered_and_emphasize_changed_words() {
        let theme = Theme::new(true);
        let lines = parse(
            "@@ -9,2 +9,2 @@\n keep\n-let total = count + 1; // a long trailing comment\n+let total = count + 2; // a long trailing comment\n",
            "a.rs",
        )
        .remove(0)
        .lines;
        for width in 0..30 {
            for row in rows(&lines, "a.rs", width, &theme) {
                assert!(row.line.width() <= width, "{width}");
            }
        }
        let drawn = rows(&lines, "a.rs", 30, &theme);
        assert!(drawn.iter().all(|r| r.line.width() == 30));
        assert_eq!(drawn[0].text(0, 30), "keep");
        assert!(drawn[1].line.spans[0].content.starts_with("10 "));
        assert_eq!(drawn[2].line.spans[0].content.trim(), "");
        let bright: String = drawn
            .iter()
            .flat_map(|r| &r.line.spans)
            .filter(|s| s.style.bg == Some(theme.c(theme.bg_added_word)))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(bright, "2");
        // Lines with nothing in common get no emphasis, and controls none of the screen.
        let lines = between("alpha beta", "\x1b[2J\rgamma\tdelta");
        let drawn = rows(&lines, "a", 40, &theme);
        assert_eq!(drawn[1].text(0, 40), " gamma   delta");
        assert!(
            drawn
                .iter()
                .flat_map(|r| &r.line.spans)
                .all(|s| { s.style.bg != Some(theme.c(theme.bg_added_word)) })
        );
    }

    #[test]
    fn a_bare_hunk_takes_the_given_path() {
        let files = parse("@@ -1 +1 @@\n-a\n+b\n", "x.txt");
        assert_eq!((files.len(), files[0].path.as_str()), (1, "x.txt"));
        assert_eq!(short(&files[0].lines), ["-a", "+b"]);
    }
}
