//! The read-only pane beside the chat: what a session changed, what the
//! repository has uncommitted, or one file.

use crate::diff::{self, DiffLine, FileDiff, Mark};
use crate::highlight::Highlighter;
use crate::info::{Window, draw};
use crate::picture;
use crate::session::{Item, Session};
use crate::text::{
    Hit, Row, clip, clip_raw, plural, sanitize, short_path, width, wrap, wrap_plain,
};
use crate::theme::Theme;
use crate::transcript::{Look, SPINNER};
use ec_harness::{FileChange, ToolInput, ToolStatus};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::Span,
};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Session,
    Repo,
    File { path: PathBuf, line: Option<u32> },
}

/// How much of a file is read.
const FILE_BYTES: u64 = 2 << 20;
/// Longer diffs start folded when there are several.
const FOLD_LINES: usize = 400;
/// Columns of the header the app draws its close button on.
const CLOSE: u16 = 3;

enum Loaded {
    Text {
        lines: Vec<String>,
        cut: bool,
    },
    Picture,
    /// Why there is nothing to show.
    Note(String),
}

pub struct Panel {
    pub view: View,
    diffs: Option<Result<Vec<FileDiff>, String>>,
    file: Option<(PathBuf, Loaded)>,
    /// Files the user folded or opened, by path.
    folded: HashMap<String, bool>,
    rows: Vec<Row>,
    /// The first row of each file of a diff, and its path.
    heads: Vec<(usize, String)>,
    /// What `rows` were laid out for; `None` lays out again.
    laid: Option<(View, Rect)>,
    window: Window,
    /// A line to scroll to at the next draw.
    goto: Option<u32>,
    body: Rect,
}

impl Panel {
    pub fn new(view: View) -> Self {
        Self {
            view,
            diffs: None,
            file: None,
            folded: HashMap::new(),
            rows: Vec::new(),
            heads: Vec::new(),
            laid: None,
            window: Window::default(),
            goto: None,
            body: Rect::default(),
        }
    }

    pub fn set_diffs(&mut self, diffs: Result<Vec<FileDiff>, String>) {
        self.diffs = Some(diffs);
        self.laid = None;
    }

    pub fn load_file(&mut self) {
        let View::File { path, line } = &self.view else {
            return;
        };
        self.file = Some((path.clone(), read(path)));
        self.goto = *line;
        self.window.top = 0;
        self.laid = None;
    }

    pub fn scroll_by(&mut self, rows: isize) {
        self.window.by(rows);
    }

    pub fn page(&mut self, pages: isize) {
        self.window.page(pages);
    }

    pub fn to_start(&mut self) {
        self.window.top = 0;
    }

    pub fn to_end(&mut self) {
        self.window.end();
    }

    fn row_at(&self, pos: Position) -> Option<usize> {
        self.body
            .contains(pos)
            .then(|| self.window.top + usize::from(pos.y - self.body.y))
            .filter(|i| *i < self.rows.len())
    }

    /// A click: a file's header folds or unfolds it, anything else says what
    /// its row does.
    pub fn click(&mut self, pos: Position) -> Option<Hit> {
        let i = self.row_at(pos)?;
        let Some((at, path)) = self.heads.iter().find(|(at, _)| *at == i) else {
            return self.rows[i].hit.clone();
        };
        // An open header has its lines right below.
        let open = self.rows.get(at + 1).is_some_and(|r| r.line.width() > 0);
        self.folded.insert(path.clone(), open);
        self.laid = None;
        None
    }

    pub fn file_at(&self, pos: Position) -> Option<PathBuf> {
        let row = self.row_at(pos)?;
        match &self.view {
            View::File { path, .. } => Some(path.clone()),
            _ => self
                .heads
                .iter()
                .rev()
                .find(|(at, _)| *at <= row)
                .map(|(_, p)| PathBuf::from(p)),
        }
    }

    pub fn next_file(&mut self, dir: isize) {
        let top = self.window.top;
        let mut starts = self.heads.iter().map(|(at, _)| *at);
        let to = if dir > 0 {
            starts.find(|at| *at > top)
        } else {
            starts.rev().find(|at| *at < top)
        };
        if let Some(at) = to {
            self.window.by(at as isize - top as isize);
        }
    }

    /// The title, and the counts that go after it.
    fn header(&self, look: &Look) -> (String, Vec<Span<'static>>) {
        let theme = look.theme;
        let title = match &self.view {
            View::Session => "Session changes".to_owned(),
            View::Repo => "Repository changes".to_owned(),
            View::File { path, .. } => {
                let short = short_path(&path.display().to_string(), look.cwd, look.home);
                let lines = match &self.file {
                    Some((of, Loaded::Text { lines, .. })) if of == path => {
                        plural(lines.len(), "line")
                    }
                    _ => String::new(),
                };
                return (short, vec![Span::styled(lines, theme.dim())]);
            }
        };
        let counts = match &self.diffs {
            Some(Ok(files)) if !files.is_empty() => {
                let (a, r) = files
                    .iter()
                    .map(|f| diff::tally(&f.lines))
                    .fold((0, 0), |t, f| (t.0 + f.0, t.1 + f.1));
                vec![
                    Span::styled(plural(files.len(), "file"), theme.dim()),
                    Span::styled(format!("  +{a}"), theme.green()),
                    Span::styled(format!(" -{r}"), theme.red()),
                ]
            }
            _ => Vec::new(),
        };
        (title, counts)
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, look: &Look) {
        let theme = look.theme;
        let buf = frame.buffer_mut();
        let area = area.intersection(buf.area);
        if area.is_empty() {
            self.body = Rect::default();
            return;
        }
        let head = Rect {
            width: area.width.saturating_sub(CLOSE),
            height: 1,
            ..area
        };
        let (title, counts) = self.header(look);
        let taken: usize = counts.iter().map(Span::width).sum();
        let room = usize::from(head.width).saturating_sub(taken + 3);
        // A path that doesn't fit keeps its file name.
        let title = match Path::new(&title).file_name() {
            Some(name) if width(&title) > room => name.to_string_lossy().into_owned(),
            _ => title,
        };
        let bold = theme.fg().add_modifier(Modifier::BOLD);
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(clip_raw(&sanitize(&title), room), bold),
            Span::raw("  "),
        ];
        spans.extend(counts);
        draw(buf, head, [&Row::new(spans)]);

        self.body = Rect {
            y: area.y + 1,
            height: area.height - 1,
            width: area.width - 1,
            ..area
        };
        let size = Rect {
            x: 0,
            y: 0,
            ..self.body
        };
        if self.laid.as_ref() != Some(&(self.view.clone(), size)) {
            self.lay_out(look);
            self.laid = Some((self.view.clone(), size));
        }
        let view = usize::from(self.body.height);
        self.window.fit(view, self.rows.len());
        // A state, not a list: it sits at the top, spinner included.
        if let Some(note) = self.state(look) {
            let to = usize::from(self.body.width).saturating_sub(2);
            let pad = [Span::raw(" ")];
            let rows = wrap_plain(&note.0, note.1, to + 1, &pad, &pad);
            let below = Rect {
                y: self.body.y + self.body.height.min(1),
                height: self.body.height.saturating_sub(1),
                ..self.body
            };
            draw(buf, below, &rows);
            return;
        }
        if view > 0
            && let Some(line) = self.goto.take()
        {
            let marked = self
                .rows
                .iter()
                .position(|r| matches!(&r.hit, Some(Hit::File(_, Some(n))) if *n == line));
            if let Some(at) = marked {
                self.window.top = at.saturating_sub(view / 3);
                self.window.fit(view, self.rows.len());
            }
        }
        draw(buf, self.body, self.rows.iter().skip(self.window.top));
        let bar = Rect {
            x: self.body.right(),
            width: 1,
            ..self.body
        };
        self.window.bar(buf, bar, theme);
    }

    /// What to say instead of rows.
    fn state(&self, look: &Look) -> Option<(String, Style)> {
        let theme = look.theme;
        let loading = |what| {
            let spin = SPINNER[look.frame % SPINNER.len()];
            Some((format!("{spin} {what}"), theme.muted()))
        };
        if let View::File { path, .. } = &self.view {
            return match &self.file {
                Some((of, Loaded::Note(note))) if of == path => Some((note.clone(), theme.muted())),
                Some((of, _)) if of == path => None,
                _ => loading("Reading the file…"),
            };
        }
        match &self.diffs {
            None => loading("Reading changes…"),
            Some(Err(e)) if e.contains("not a git repository") => {
                Some(("Not a git repository".into(), theme.muted()))
            }
            Some(Err(e)) => Some((sanitize(e), theme.red())),
            Some(Ok(files)) if files.is_empty() => Some((
                match self.view {
                    View::Session => "No edits in this session yet",
                    _ => "Nothing changed",
                }
                .into(),
                theme.muted(),
            )),
            Some(Ok(_)) => None,
        }
    }

    fn lay_out(&mut self, look: &Look) {
        let theme = look.theme;
        let to = usize::from(self.body.width);
        self.rows.clear();
        self.heads.clear();
        if to == 0 {
            return;
        }
        match &self.view {
            View::File { path, line } => match &self.file {
                Some((of, Loaded::Text { lines, cut })) if of == path => {
                    self.rows = file_rows(path, lines, *line, to, theme);
                    if *cut {
                        self.rows.push(Row::new(vec![Span::styled(
                            "Only the first 2 MB are shown",
                            theme.yellow(),
                        )]));
                    }
                }
                Some((of, Loaded::Picture)) if of == path => {
                    let fit = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
                    let rows = usize::from(self.body.height).saturating_sub(2);
                    self.rows = match picture::load_lines(path, fit(to), fit(rows), theme) {
                        Ok((lines, (w, h))) => {
                            let size = Span::styled(format!("{w}×{h} pixels"), theme.dim());
                            lines
                                .into_iter()
                                .map(|line| Row {
                                    line,
                                    ..Row::default()
                                })
                                .chain([Row::new(vec![size])])
                                .collect()
                        }
                        Err(e) => wrap_plain(&e, theme.red(), to, &[], &[]),
                    };
                }
                _ => {}
            },
            _ => {
                let Some(Ok(files)) = &self.diffs else {
                    return;
                };
                for file in files {
                    if !self.rows.is_empty() {
                        self.rows.push(Row::blank());
                    }
                    let open = !self
                        .folded
                        .get(&file.path)
                        .copied()
                        .unwrap_or(files.len() > 1 && file.lines.len() > FOLD_LINES);
                    self.heads.push((self.rows.len(), file.path.clone()));
                    self.rows.push(file_head(file, open, to, look));
                    if open {
                        let lines: Vec<DiffLine> = file
                            .lines
                            .iter()
                            .map(|l| DiffLine {
                                text: match l.mark {
                                    Mark::Gap => String::new(),
                                    _ => sanitize(&l.text),
                                },
                                ..*l
                            })
                            .collect();
                        self.rows.extend(diff::rows(&lines, &file.path, to, theme));
                    }
                }
            }
        }
    }
}

fn file_head(file: &FileDiff, open: bool, to: usize, look: &Look) -> Row {
    let theme = look.theme;
    let (added, removed) = diff::tally(&file.lines);
    let mut counts = Vec::new();
    if added + removed > 0 {
        counts.push(Span::styled(format!("  +{added}"), theme.green()));
        counts.push(Span::styled(format!(" -{removed}"), theme.red()));
    }
    if !file.note.is_empty() {
        counts.push(Span::styled(
            format!("  {}", sanitize(&file.note)),
            theme.dim(),
        ));
    }
    let taken: usize = counts.iter().map(Span::width).sum();
    let path = sanitize(&short_path(&file.path, look.cwd, look.home));
    // The end of a long path says more than its start.
    let room = to.saturating_sub(taken + 2).max(8);
    let path = match Path::new(&path).file_name() {
        Some(name) if width(&path) > room => format!("…/{}", name.to_string_lossy()),
        _ => path,
    };
    let mut spans = vec![
        Span::styled(if open { "▾ " } else { "▸ " }, theme.dim()),
        Span::styled(clip(&path, room), theme.blue().add_modifier(Modifier::BOLD)),
    ];
    spans.extend(counts);
    Row::new(spans).hit(Hit::Fold)
}

/// Numbered, highlighted lines. Every row says which line it belongs to.
fn file_rows(
    path: &Path,
    lines: &[String],
    marked: Option<u32>,
    to: usize,
    theme: &Theme,
) -> Vec<Row> {
    let digits = lines.len().to_string().len();
    let mut code = Highlighter::for_path(path);
    let rest = [Span::raw(" ".repeat(digits + 1))];
    let mut out = Vec::new();
    for (text, n) in lines.iter().zip(1u32..) {
        let mark = marked == Some(n);
        let number = if mark { theme.yellow() } else { theme.dim() };
        let first = [Span::styled(format!("{n:>digits$} "), number)];
        let spans = code.line(text, theme, theme.fg());
        for mut row in wrap(&spans, to, &first, &rest) {
            if mark {
                let bg = Style::new().bg(theme.c(theme.bg_sel));
                for span in &mut row.line.spans {
                    span.style = span.style.patch(bg);
                }
                row = row.pad(to, bg);
            }
            out.push(row.hit(Hit::File(path.to_owned(), Some(n))));
        }
    }
    out
}

fn read(path: &Path) -> Loaded {
    let note = |s: &str| Loaded::Note(s.to_owned());
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return note("File not found"),
        Err(e) => return note(&format!("Cannot read the file: {e}")),
    };
    if meta.is_dir() {
        return note("This is a folder");
    }
    // A pipe or a device would never end.
    if !meta.is_file() {
        return note("Not a regular file");
    }
    if picture::is_raster_path(path) {
        return Loaded::Picture;
    }
    let mut bytes = Vec::new();
    let got =
        std::fs::File::open(path).and_then(|f| f.take(FILE_BYTES + 1).read_to_end(&mut bytes));
    if let Err(e) = got {
        return note(&format!("Cannot read the file: {e}"));
    }
    if bytes.is_empty() {
        return note("Empty file");
    }
    let cut = bytes.len() as u64 > FILE_BYTES;
    bytes.truncate(FILE_BYTES as usize);
    if picture::format_of(&bytes).is_some() {
        return Loaded::Picture;
    }
    if bytes.contains(&0) {
        return note("Binary file, not shown");
    }
    let lines = String::from_utf8_lossy(&bytes)
        .lines()
        .map(sanitize)
        .collect();
    Loaded::Text { lines, cut }
}

/// What this session's finished edits changed, by file in the order touched.
pub fn session_changes(session: &Session) -> Vec<FileDiff> {
    let mut out: Vec<FileDiff> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let changes = session
        .entries
        .iter()
        .filter_map(|e| match &e.item {
            Item::Tool(t) if t.status == ToolStatus::Done => match &t.input {
                Some(ToolInput::Changes(c)) => Some(c),
                _ => None,
            },
            _ => None,
        })
        .flatten();
    for change in changes {
        let files = match change {
            FileChange::Replace { path, old, new } => vec![FileDiff {
                path: path.clone(),
                lines: diff::between(old, new),
                note: String::new(),
            }],
            FileChange::Patch { path, diff } => {
                let mut files = diff::parse(diff, path);
                // A patch of one file may name it relative to somewhere else.
                if let [one] = files.as_mut_slice() {
                    one.path = path.clone();
                }
                files
            }
        };
        for file in files {
            let i = *at.entry(file.path.clone()).or_insert_with(|| {
                out.push(FileDiff {
                    path: file.path.clone(),
                    ..FileDiff::default()
                });
                out.len() - 1
            });
            let into = &mut out[i];
            if !into.lines.is_empty() && !file.lines.is_empty() {
                into.lines.push(DiffLine {
                    mark: Mark::Gap,
                    old: None,
                    new: None,
                    text: String::new(),
                });
            }
            into.lines.extend(file.lines);
            if !file.note.is_empty() {
                into.note = file.note;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info::tests::{SIZES, screen};
    use crate::test_dir::TempDir;

    fn look(theme: &Theme) -> Look<'_> {
        Look {
            theme,
            cwd: Path::new("/w"),
            home: Path::new("/h"),
            frame: 0,
        }
    }

    fn shot(p: &mut Panel, w: u16, h: u16) -> Vec<String> {
        let theme = Theme::new(true);
        screen(w, h, |f, a| p.render(f, a, &look(&theme)))
    }

    fn added(path: &str, n: usize) -> FileDiff {
        FileDiff {
            path: path.into(),
            note: String::new(),
            lines: diff::between("", &(0..n).map(|i| format!("l{i}\n")).collect::<String>()),
        }
    }

    fn find(screen: &[String], text: &str) -> Position {
        let y = screen
            .iter()
            .position(|l| l.contains(text))
            .unwrap_or_else(|| panic!("{text} in {screen:#?}"));
        Position::new(2, y as u16)
    }

    #[test]
    fn states() {
        for (view, diffs, want) in [
            (View::Repo, None, "Reading changes"),
            (View::Repo, Some(Ok(vec![])), "Nothing changed"),
            (View::Session, Some(Ok(vec![])), "No edits in this session"),
            (
                View::Repo,
                Some(Err("fatal: not a git repository (or any)".into())),
                "Not a git repository",
            ),
            (View::Repo, Some(Err("index broke".into())), "index broke"),
        ] {
            let mut p = Panel::new(view);
            if let Some(d) = diffs {
                p.set_diffs(d);
            }
            let out = shot(&mut p, 50, 8).join("\n");
            assert!(out.contains(want), "{want}: {out}");
        }
    }

    #[test]
    fn files_fold_jump_and_say_where_they_are() {
        let mut p = Panel::new(View::Repo);
        p.set_diffs(Ok(vec![
            added("/w/a.rs", 3),
            added("/w/big.rs", FOLD_LINES + 1),
            added("/w/z.rs", 30),
        ]));
        let out = shot(&mut p, 40, 12);
        assert!(out[0].contains("3 files  +434 -0"), "{out:#?}");
        assert!(out[0].ends_with("   "), "room for the close button");
        let (a, big) = (find(&out, "▾ a.rs"), find(&out, "▸ big.rs"));
        assert_eq!(p.file_at(Position::new(5, a.y + 2)), Some("/w/a.rs".into()));
        assert_eq!(p.click(Position::new(5, a.y + 2)), None);
        find(&shot(&mut p, 40, 12), "▾ a.rs");
        assert_eq!(p.click(big), None);
        assert!(find(&shot(&mut p, 40, 12), "▾ big.rs").y == big.y);
        assert_eq!(p.click(a), None);
        find(&shot(&mut p, 40, 12), "▸ a.rs");
        p.to_start();
        p.next_file(1);
        assert!(shot(&mut p, 40, 12)[1].contains("big.rs"));
        p.next_file(-1);
        assert!(shot(&mut p, 40, 12)[1].contains("a.rs"));
        p.to_end();
        assert!(shot(&mut p, 40, 12)[11].contains("l29"));
    }

    #[test]
    fn a_file_opens_at_its_line() {
        let tmp = TempDir::new();
        let path = tmp.path().join("m.rs");
        let text: String = (1..=100).map(|i| format!("line {i}\x1b[31m\n")).collect();
        std::fs::write(&path, text).unwrap();
        let mut p = Panel::new(View::File {
            path: path.clone(),
            line: Some(50),
        });
        find(&shot(&mut p, 40, 13), "Reading the file");
        p.load_file();
        let out = shot(&mut p, 40, 13);
        assert!(out[0].contains("100 lines"), "{out:#?}");
        // A third of the twelve rows down.
        assert!(out[5].contains(" 50 line 50"), "{out:#?}");
        assert_eq!(p.file_at(Position::new(3, 5)), Some(path.clone()));
        assert_eq!(
            p.click(Position::new(3, 5)),
            Some(Hit::File(path, Some(50)))
        );
    }

    #[test]
    fn what_cannot_be_shown_is_explained() {
        let tmp = TempDir::new();
        let put = |name: &str, bytes: &[u8]| std::fs::write(tmp.path().join(name), bytes).unwrap();
        put("bin", b"a\0b");
        put("empty", b"");
        put("bad.png", b"nonsense");
        put("big", &vec![b'x'; FILE_BYTES as usize + 9]);
        for (name, want) in [
            ("bin", "Binary file"),
            ("empty", "Empty file"),
            ("", "This is a folder"),
            ("gone", "File not found"),
            ("bad.png", "unsupported image"),
            ("big", "xxxx"),
        ] {
            let mut p = Panel::new(View::File {
                path: tmp.path().join(name),
                line: None,
            });
            p.load_file();
            let out = shot(&mut p, 60, 8).join("\n");
            assert!(out.contains(want), "{name}: {out}");
            if name == "big" {
                p.to_end();
                let out = shot(&mut p, 60, 8).join("\n");
                assert!(out.contains("first 2 MB"), "{out}");
            }
        }
    }

    #[test]
    fn every_size_draws() {
        let tmp = TempDir::new();
        let path = tmp.path().join("wide.txt");
        std::fs::write(&path, "日本語 👩‍💻 text\n\tmore\n").unwrap();
        let mut diffs = Panel::new(View::Repo);
        diffs.set_diffs(Ok(vec![added("/w/日本語/very/long/路径.rs", 5)]));
        let mut file = Panel::new(View::File {
            path,
            line: Some(2),
        });
        file.load_file();
        for p in [&mut diffs, &mut file, &mut Panel::new(View::Session)] {
            for (w, h) in SIZES {
                shot(p, w, h);
                p.page(1);
                p.next_file(1);
                p.click(Position::new(0, 1));
            }
        }
    }

    #[test]
    fn session_changes_group_finished_edits_by_file() {
        use ec_harness::{HarnessEvent, ToolKind, ToolUpdate};
        let mut s = crate::session::tests::session().0;
        let replace = |path: &str, old: &str, new: &str| FileChange::Replace {
            path: path.into(),
            old: old.into(),
            new: new.into(),
        };
        let patch = FileChange::Patch {
            path: "/w/b".into(),
            diff: "--- a/b\n+++ b/b\n@@ -1 +1 @@\n-x\n+y\n".into(),
        };
        for (id, status, changes) in [
            ("1", ToolStatus::Done, vec![replace("/w/b", "", "x")]),
            ("2", ToolStatus::Done, vec![replace("/w/a", "1", "2")]),
            ("3", ToolStatus::Failed, vec![replace("/w/no", "", "n")]),
            ("4", ToolStatus::Done, vec![patch]),
        ] {
            s.fold(HarnessEvent::Tool(ToolUpdate {
                id: id.into(),
                kind: Some(ToolKind::Edit),
                input: Some(ToolInput::Changes(changes)),
                status: Some(status),
                ..ToolUpdate::default()
            }));
        }
        let got: Vec<_> = session_changes(&s)
            .into_iter()
            .map(|f| (f.path, diff::tally(&f.lines)))
            .collect();
        assert_eq!(got, [("/w/b".into(), (2, 1)), ("/w/a".into(), (1, 1))]);
    }
}
