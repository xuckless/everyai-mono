//! The approval or question a session waits on, docked above the composer.

use crate::session::Request;
use crate::text::{Row, sanitize_source, wrap_plain};
use crate::theme::Theme;
use crate::transcript::{Look, change_rows};
use ec_harness::{Answer, Decision, Question, ToolInput};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::{Modifier, Style},
    text::Span,
};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

/// Keys typed as the panel appears were meant for something else.
const GUARD: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Index into the approval's options.
    Approve(usize),
    Answer(Vec<Answer>),
    /// The question goes unanswered.
    Decline,
}

pub struct Ask {
    pub id: String,
    /// What the answers so far are about.
    of: Request,
    shown: Instant,
    page: usize,
    pub cursor: usize,
    /// Per question: chosen options, and the user's own words.
    picked: Vec<BTreeSet<usize>>,
    other: Vec<String>,
    /// Where typing goes in this question's own words, in bytes.
    at: usize,
}

impl Ask {
    pub fn new(req: &Request) -> Self {
        let pages = match req {
            Request::Approval(_) => 0,
            Request::Question { questions, .. } => questions.len(),
        };
        Self {
            id: req.id().to_owned(),
            of: req.clone(),
            shown: Instant::now(),
            page: 0,
            cursor: 0,
            picked: vec![BTreeSet::new(); pages],
            other: vec![String::new(); pages],
            at: 0,
        }
    }

    /// Start over when handed a different request (or the same id asked
    /// again): old answers must not go to it, nor a key already on its way.
    fn renewed(&mut self, req: &Request) -> bool {
        let new = *req != self.of;
        if new {
            *self = Self::new(req);
        }
        new
    }

    fn question<'a>(&self, req: &'a Request) -> Option<&'a Question> {
        match req {
            Request::Approval(_) => None,
            Request::Question { questions, .. } => questions.get(self.page),
        }
    }

    /// Rows that can be chosen; a question ends with "Other".
    fn choices(&self, req: &Request) -> usize {
        match req {
            Request::Approval(a) => a.options.len(),
            Request::Question { .. } => self.question(req).map_or(0, |q| q.options.len() + 1),
        }
    }

    fn on_other(&self, req: &Request) -> bool {
        self.question(req)
            .is_some_and(|q| self.cursor == q.options.len())
    }

    pub fn key(&mut self, req: &Request, key: KeyEvent) -> Option<Reply> {
        // Alt+arrows and the like belong to the app.
        if self.renewed(req)
            || self.shown.elapsed() < GUARD
            || !(key.modifiers - KeyModifiers::SHIFT).is_empty()
        {
            return None;
        }
        let n = self.choices(req);
        let typing = self.on_other(req);
        // Inside typed text the arrows move the cursor, not the page.
        if typing && !self.other[self.page].is_empty() && self.edit(key.code) {
            return None;
        }
        match key.code {
            KeyCode::Up if n > 0 => self.cursor = (self.cursor + n - 1) % n,
            KeyCode::Down if n > 0 => self.cursor = (self.cursor + 1) % n,
            KeyCode::Left => self.turn_to(self.page.saturating_sub(1)),
            KeyCode::Right if self.page + 1 < self.picked.len() => self.turn_to(self.page + 1),
            KeyCode::Enter => return self.confirm(req),
            KeyCode::Esc => {
                return match req {
                    Request::Approval(_) => Self::option_for(req, Decision::Deny),
                    Request::Question { .. } => Some(Reply::Decline),
                };
            }
            KeyCode::Char(c) if typing => self.type_in(req, c.encode_utf8(&mut [0; 4])),
            KeyCode::Char(c @ '1'..='9') => return self.choose(req, c as usize - '1' as usize),
            KeyCode::Char(' ') => return self.choose(req, self.cursor),
            KeyCode::Char('y') => return Self::option_for(req, Decision::Allow),
            KeyCode::Char('a') => return Self::option_for(req, Decision::AllowAlways),
            KeyCode::Char('n') => return Self::option_for(req, Decision::Deny),
            _ => {}
        }
        None
    }

    /// Text pasted while the panel has the keys; it becomes the question's
    /// own answer wherever the cursor was.
    pub fn paste(&mut self, req: &Request, text: &str) {
        self.renewed(req);
        let Some(q) = self.question(req) else {
            return;
        };
        if !text.is_empty() {
            self.cursor = q.options.len();
            let line: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            self.type_in(req, &line);
        }
    }

    fn type_in(&mut self, req: &Request, text: &str) {
        self.other[self.page].insert_str(self.at, text);
        self.at += text.len();
        if self.question(req).is_some_and(|q| !q.multi_select) {
            self.picked[self.page].clear();
        }
    }

    /// Cursor movement and deletion in the typed text; false for other keys.
    fn edit(&mut self, code: KeyCode) -> bool {
        let text = &mut self.other[self.page];
        let before = text[..self.at]
            .graphemes(true)
            .next_back()
            .map_or(0, str::len);
        let after = text[self.at..].graphemes(true).next().map_or(0, str::len);
        match code {
            KeyCode::Left => self.at -= before,
            KeyCode::Right => self.at += after,
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = text.len(),
            KeyCode::Backspace => {
                text.replace_range(self.at - before..self.at, "");
                self.at -= before;
            }
            KeyCode::Delete => text.replace_range(self.at..self.at + after, ""),
            _ => return false,
        }
        true
    }

    pub fn option_for(req: &Request, decision: Decision) -> Option<Reply> {
        let Request::Approval(a) = req else {
            return None;
        };
        a.options
            .iter()
            .position(|o| o.decision == decision)
            .map(Reply::Approve)
    }

    fn turn_to(&mut self, page: usize) {
        if page != self.page {
            self.page = page;
            self.at = self.other[page].len();
            // On what was answered, so that Enter keeps it.
            let options = match &self.of {
                Request::Question { questions, .. } => questions[page].options.len(),
                Request::Approval(_) => 0,
            };
            self.cursor = match self.picked[page].first() {
                Some(i) => *i,
                None if self.at > 0 => options,
                None => 0,
            };
        }
    }

    /// A click or number key on row `i`.
    pub fn choose(&mut self, req: &Request, i: usize) -> Option<Reply> {
        if self.renewed(req) || i >= self.choices(req) {
            return None;
        }
        self.cursor = i;
        let Some(q) = self.question(req) else {
            return Some(Reply::Approve(i));
        };
        if i == q.options.len() {
            return None;
        }
        let picked = &mut self.picked[self.page];
        if q.multi_select {
            if !picked.remove(&i) {
                picked.insert(i);
            }
            return None;
        }
        *picked = BTreeSet::from([i]);
        self.other[self.page].clear();
        self.at = 0;
        self.next(req)
    }

    fn confirm(&mut self, req: &Request) -> Option<Reply> {
        let Some(q) = self.question(req) else {
            return self.choose(req, self.cursor);
        };
        if !self.on_other(req) && (!q.multi_select || !self.answered(self.page)) {
            self.choose(req, self.cursor);
        }
        if self.answered(self.page) {
            self.next(req)
        } else {
            None
        }
    }

    fn answered(&self, page: usize) -> bool {
        !self.picked[page].is_empty() || !self.other[page].trim().is_empty()
    }

    /// On to the first question still open, or done.
    fn next(&mut self, req: &Request) -> Option<Reply> {
        if let Some(open) = (0..self.picked.len()).find(|p| !self.answered(*p)) {
            self.turn_to(open);
            return None;
        }
        let Request::Question { questions, .. } = req else {
            return None;
        };
        Some(Reply::Answer(
            questions
                .iter()
                .enumerate()
                .map(|(p, q)| Answer {
                    selected: self.picked[p]
                        .iter()
                        .map(|i| q.options[*i].label.clone())
                        .collect(),
                    other: Some(self.other[p].trim().to_owned()).filter(|t| !t.is_empty()),
                })
                .collect(),
        ))
    }

    /// The panel's rows, at most `max`, each with the choice it stands for.
    pub fn rows(
        &self,
        req: &Request,
        waiting: usize,
        width: usize,
        max: usize,
        look: &Look,
    ) -> Vec<(Row, Option<usize>)> {
        if *req != self.of {
            return Self::new(req).rows(req, waiting, width, max, look);
        }
        let theme = look.theme;
        let bold = theme.fg().add_modifier(Modifier::BOLD);
        let mark = [Span::styled("◆ ", theme.yellow())];
        let blank = [Span::raw("  ")];
        let plain = |rows: Vec<Row>| rows.into_iter().map(|r| (r, None)).collect::<Vec<_>>();
        let mut head = Vec::new();
        let mut body = Vec::new();
        let mut choices: Vec<Vec<(Row, Option<usize>)>> = Vec::new();
        let hint = match req {
            Request::Approval(a) => {
                head.extend(wrap_plain(
                    &sanitize_source(&a.title),
                    bold,
                    width,
                    &mark,
                    &blank,
                ));
                if let Some(reason) = &a.reason {
                    head.extend(wrap_plain(
                        &sanitize_source(reason),
                        theme.muted(),
                        width,
                        &blank,
                        &blank,
                    ));
                }
                body = match &a.input {
                    Some(ToolInput::Command(c)) => {
                        let dollar = [Span::styled("  $ ", theme.dim())];
                        let rest = [Span::raw("    ")];
                        wrap_plain(&sanitize_source(c), theme.cyan(), width, &dollar, &rest)
                    }
                    Some(ToolInput::Changes(c)) => {
                        let mut rows = change_rows(c, width.saturating_sub(2), look).rows;
                        for r in &mut rows {
                            r.line.spans.insert(0, Span::raw("  "));
                        }
                        rows
                    }
                    Some(ToolInput::Path(t) | ToolInput::Text(t))
                        if !a.title.contains(t.as_str()) =>
                    {
                        wrap_plain(&sanitize_source(t), theme.muted(), width, &blank, &blank)
                    }
                    _ => Vec::new(),
                };
                for (i, o) in a.options.iter().enumerate() {
                    let key = match o.decision {
                        _ if a.options.iter().position(|p| p.decision == o.decision) != Some(i) => {
                            ""
                        }
                        Decision::Allow => "y",
                        Decision::AllowAlways => "a",
                        Decision::Deny => "n",
                    };
                    choices.push(self.choice(i, None, &o.label, key, width, theme));
                }
                "↑↓ Enter · Esc denies · Tab to the input".to_owned()
            }
            Request::Question { questions, .. } => {
                let Some(q) = self.question(req) else {
                    let none = "A question with nothing in it · Esc skips";
                    let mut rows = plain(wrap_plain(none, theme.dim(), width, &mark, &blank));
                    rows.truncate(max);
                    return rows;
                };
                head.extend(wrap_plain(
                    &sanitize_source(&q.question),
                    bold,
                    width,
                    &mark,
                    &blank,
                ));
                let picked = &self.picked[self.page];
                for (i, o) in q.options.iter().enumerate() {
                    let on = picked.contains(&i);
                    let glyph = match (q.multi_select, on) {
                        (true, true) => "☑",
                        (true, false) => "☐",
                        (false, true) => "◉",
                        (false, false) => "○",
                    };
                    choices.push(self.choice(
                        i,
                        Some(glyph),
                        &o.label,
                        &o.description,
                        width,
                        theme,
                    ));
                }
                let i = q.options.len();
                let text = &self.other[self.page];
                let shown = if self.cursor == i {
                    let (before, after) = text.split_at(self.at);
                    format!("{before}▏{after}")
                } else if text.is_empty() {
                    "Something else…".into()
                } else {
                    text.clone()
                };
                choices.push(self.choice(i, Some("✎"), &shown, "", width, theme));
                let n = questions.len();
                format!(
                    "{}{} · Esc skips",
                    if n > 1 {
                        format!("Question {} of {n} · ←→ · ", self.page + 1)
                    } else {
                        String::new()
                    },
                    if q.options.is_empty() {
                        "Type your answer, Enter sends"
                    } else if q.multi_select {
                        "Space picks, Enter goes on"
                    } else {
                        "Enter picks"
                    }
                )
            }
        };
        let hint = if waiting > 0 {
            format!("{hint} · {waiting} more waiting")
        } else {
            hint
        };
        let foot = Row::new(vec![Span::styled(format!("  {hint}"), theme.dim())]);

        // Choices stay in reach: the preview gives way first, then long
        // descriptions, then the heading, and at last the list scrolls to the
        // cursor.
        let count = |choices: &[Vec<_>]| choices.iter().map(Vec::len).sum::<usize>();
        let room = max.saturating_sub(head.len() + count(&choices) + 1);
        if body.len() > room {
            let left = body.len() - room.saturating_sub(1);
            body.truncate(room.saturating_sub(1));
            if room > 0 {
                body.push(Row::new(vec![Span::styled(
                    format!("  … {left} more lines"),
                    theme.dim(),
                )]));
            }
        }
        if head.len() + count(&choices) + 1 > max {
            for (i, choice) in choices.iter_mut().enumerate() {
                if i != self.cursor {
                    choice.truncate(1);
                }
            }
            let over = (head.len() + count(&choices) + 1).saturating_sub(max);
            head.truncate(head.len().saturating_sub(over).max(1));
        }
        let mut rows = plain(head);
        rows.extend(plain(body));
        rows.extend(choices.into_iter().flatten());
        rows.push((foot, None));
        if rows.len() > max {
            let here = |r: &(Row, Option<usize>)| r.1 == Some(self.cursor);
            let first = rows.iter().position(here).unwrap_or(0);
            let last = rows.iter().rposition(here).unwrap_or(0);
            let start = (last + 1).saturating_sub(max).min(first);
            rows.drain(..start);
            rows.truncate(max);
        }
        rows
    }

    fn choice(
        &self,
        i: usize,
        glyph: Option<&str>,
        label: &str,
        detail: &str,
        width: usize,
        theme: &Theme,
    ) -> Vec<(Row, Option<usize>)> {
        let here = i == self.cursor;
        let bg = if here { theme.selected() } else { Style::new() };
        let (style, dim) = if here {
            (theme.fg(), theme.muted())
        } else {
            (theme.muted(), theme.dim())
        };
        let lead = format!("{} {} ", if here { "›" } else { " " }, i + 1);
        let glyph = glyph.map(|g| format!("{g} ")).unwrap_or_default();
        let first = [
            Span::styled(lead, theme.purple().patch(bg)),
            Span::styled(glyph.clone(), theme.purple().patch(bg)),
        ];
        let rest = [Span::styled(" ".repeat(4 + glyph.chars().count()), bg)];
        let mut spans = vec![Span::styled(
            sanitize_source(label).replace('\n', " "),
            style.patch(bg),
        )];
        if !detail.is_empty() {
            spans.push(Span::styled(
                format!("  {}", sanitize_source(detail).replace('\n', " ")),
                dim.patch(bg),
            ));
        }
        crate::text::wrap(&spans, width, &first, &rest)
            .into_iter()
            .map(|r| (r.pad(width, bg), Some(i)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{approval, session};
    use ec_harness::Choice;
    use std::path::Path;

    fn ready(req: &Request) -> Ask {
        let mut ask = Ask::new(req);
        ask.shown -= GUARD;
        ask
    }

    const LOOK_DIR: &str = "/";

    fn shown(ask: &Ask, req: &Request, width: usize, max: usize) -> Vec<(Row, Option<usize>)> {
        let theme = Theme::new(true);
        let look = Look {
            theme: &theme,
            cwd: Path::new(LOOK_DIR),
            home: Path::new(LOOK_DIR),
            frame: 0,
        };
        ask.rows(req, 2, width, max, &look)
    }

    fn press(ask: &mut Ask, req: &Request, keys: &str) -> Option<Reply> {
        let mut last = None;
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '^' => KeyCode::Up,
                'v' => KeyCode::Down,
                '<' => KeyCode::Left,
                '~' => KeyCode::Esc,
                '#' => KeyCode::Backspace,
                '>' => KeyCode::Right,
                '[' => KeyCode::Home,
                ']' => KeyCode::End,
                '!' => KeyCode::Delete,
                c => KeyCode::Char(c),
            };
            last = ask.key(req, KeyEvent::new(code, KeyModifiers::NONE));
        }
        last
    }

    fn permission() -> Request {
        let (mut s, _) = session();
        s.fold(approval("1"));
        s.requests.pop_front().unwrap()
    }

    fn questions(multi: &[bool]) -> Request {
        Request::Question {
            id: "q".into(),
            questions: multi
                .iter()
                .map(|m| Question {
                    id: String::new(),
                    header: String::new(),
                    question: "Which?".into(),
                    options: ["A", "B"]
                        .map(|l| Choice {
                            id: l.into(),
                            label: l.into(),
                            description: String::new(),
                        })
                        .into(),
                    multi_select: *m,
                })
                .collect(),
        }
    }

    #[test]
    fn approvals_by_key() {
        let req = permission();
        for (keys, want) in [
            ("y", Some(0)),
            ("n", Some(1)),
            ("a", None), // this one offers no "always"
            ("1", Some(0)),
            ("2", Some(1)),
            ("3", None),
            ("\n", Some(0)),
            ("v\n", Some(1)),
            ("^\n", Some(1)),
            ("vv\n", Some(0)),
            ("~", Some(1)),
            ("x", None),
        ] {
            assert_eq!(
                press(&mut ready(&req), &req, keys),
                want.map(Reply::Approve),
                "{keys:?}"
            );
        }
        assert_eq!(
            press(&mut Ask::new(&req), &req, "y"),
            None,
            "too soon to be meant"
        );
    }

    #[test]
    fn answers_by_key() {
        let a = |s: &[&str], other: Option<&str>| Answer {
            selected: s.iter().map(|s| (*s).to_owned()).collect(),
            other: other.map(str::to_owned),
        };
        type Row<'a> = (&'a [bool], &'a str, Option<Vec<Answer>>);
        let rows: Vec<Row> = vec![
            (&[false], "2", Some(vec![a(&["B"], None)])),
            (&[false], "v\n", Some(vec![a(&["B"], None)])),
            (&[false], "3hi 1#\n", Some(vec![a(&[], Some("hi"))])),
            // Editing inside the text, by whole characters.
            (&[false], "3ac<b\n", Some(vec![a(&[], Some("abc"))])),
            (&[false], "3日本<#x\n", Some(vec![a(&[], Some("x本"))])),
            (&[false], "3abc[!>x]y\n", Some(vec![a(&[], Some("bxcy"))])),
            // Typing replaces the single pick made before.
            (
                &[false, false],
                "1<vvz\n1",
                Some(vec![a(&[], Some("z")), a(&["A"], None)]),
            ),
            // Looking back and pressing Enter keeps the answer.
            (
                &[false, false],
                "2<\n1",
                Some(vec![a(&["B"], None), a(&["A"], None)]),
            ),
            (&[false], "3\n", None),
            (&[true], "12\n", Some(vec![a(&["A", "B"], None)])),
            (&[true], "121\n", Some(vec![a(&["B"], None)])),
            (&[true], "\n", Some(vec![a(&["A"], None)])),
            (&[true], "13x\n", Some(vec![a(&["A"], Some("x"))])),
            (&[false, false], "1", None),
            (
                &[false, false],
                "12",
                Some(vec![a(&["A"], None), a(&["B"], None)]),
            ),
            // Back to change the first, then the second.
            (
                &[false, false],
                "1<22",
                Some(vec![a(&["B"], None), a(&["B"], None)]),
            ),
            (
                &[false, true],
                "11\n",
                Some(vec![a(&["A"], None), a(&["A"], None)]),
            ),
        ];
        for (multi, keys, want) in rows {
            let req = questions(multi);
            let got = press(&mut ready(&req), &req, keys);
            assert_eq!(got, want.map(Reply::Answer), "{multi:?} {keys:?}");
        }
        let req = questions(&[false]);
        assert_eq!(press(&mut ready(&req), &req, "~"), Some(Reply::Decline));
    }

    /// A terminal would let the text after the \r cover what comes before it.
    #[test]
    fn a_command_cannot_hide_behind_another() {
        let Request::Approval(mut a) = permission() else {
            unreachable!()
        };
        a.input = Some(ToolInput::Command("rm -rf /\recho hi\u{8}\u{8}".into()));
        let req = Request::Approval(a);
        let seen: String = shown(&ready(&req), &req, 80, 20)
            .iter()
            .map(|(r, _)| r.line.to_string())
            .collect();
        assert!(
            seen.contains("rm -rf /") && seen.contains("echo hi"),
            "{seen}"
        );
    }

    #[test]
    fn choices_stay_visible_when_there_is_little_room() {
        let Request::Approval(mut long) = permission() else {
            unreachable!()
        };
        long.input = Some(ToolInput::Command("line\n".repeat(50)));
        long.title = "a long title ".repeat(20);
        let long = Request::Approval(long);
        let Request::Question { id, mut questions } = questions(&[false]) else {
            unreachable!()
        };
        for o in &mut questions[0].options {
            o.description = "what it does\nin much detail ".repeat(20);
        }
        let wordy = Request::Question { id, questions };
        for (req, cursor) in [(&long, 1), (&wordy, 1), (&wordy, 2)] {
            for (width, max) in [(0, 0), (1, 3), (12, 1), (40, 4), (40, 8), (80, 20)] {
                let mut ask = ready(req);
                ask.cursor = cursor;
                let rows = shown(&ask, req, width, max);
                assert!(rows.len() <= max, "{} rows in {max}", rows.len());
                assert!(
                    max == 0 || rows.iter().any(|r| r.1 == Some(cursor)),
                    "cursor lost at {width}x{max}"
                );
            }
        }
        for max in [8, 20] {
            let rows = shown(&ready(&long), &long, 40, max);
            let mut ids: Vec<usize> = rows.iter().filter_map(|r| r.1).collect();
            ids.dedup();
            assert_eq!(ids, [0, 1], "every choice in {max}");
        }
    }

    #[test]
    fn modified_keys_paste_and_a_request_that_changed() {
        let req = questions(&[false, false]);
        let mut ask = ready(&req);
        for code in [KeyCode::Right, KeyCode::Char('1')] {
            assert_eq!(ask.key(&req, KeyEvent::new(code, KeyModifiers::ALT)), None);
        }
        assert_eq!(ask.page, 0);
        ask.paste(&req, "two\nlines");
        assert_eq!((ask.cursor, ask.other[0].as_str()), (2, "two lines"));

        // Asked again with fewer questions: nothing carries over, and the
        // keys already typed don't answer it.
        let again = questions(&[false]);
        assert_eq!(press(&mut ask, &again, "\n"), None);
        assert_eq!((ask.other.len(), ask.other[0].as_str()), (1, ""));

        let mut bare = questions(&[false]);
        if let Request::Question { questions, .. } = &mut bare {
            questions[0].options.clear();
        }
        let got = press(&mut ready(&bare), &bare, "1 y\n");
        assert!(matches!(got, Some(Reply::Answer(a)) if a[0].other.as_deref() == Some("1 y")));
        let none = Request::Question {
            id: "q".into(),
            questions: Vec::new(),
        };
        assert_eq!(press(&mut ready(&none), &none, "\n1"), None);
        assert_eq!(shown(&ready(&none), &none, 40, 10).len(), 2);
    }
}
