//! The conversation on screen: lays entries out as rows (cached per entry),
//! scrolls, hit-tests and selects. Only visible rows are drawn, and only
//! changed entries are laid out again, so long sessions stay quick.

use crate::diff;
use crate::markdown;
use crate::session::{Entry, Fold, Item, Session, Tool, input_text, tool_summary};
use crate::text::{
    self, Hit, Join, Row, clip, plural, sanitize, sanitize_source, wrap, wrap_plain,
};
use crate::theme::Theme;
use ec_harness::{FileChange, ToolInput, ToolKind, ToolStatus};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::Span,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Rows of a body shown before it is opened.
const DIFF_PREVIEW: usize = 16;
const OUTPUT_PREVIEW: usize = 4;
const FAILED_PREVIEW: usize = 10;
const PROMPT_PREVIEW: usize = 12;
/// Rows of an opened output; the rest is in the copy.
const OPEN_MAX: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Scroll {
    /// Stay with the newest row.
    #[default]
    Follow,
    /// Keep this row of this entry at the top, whatever changes above it. A
    /// negative row is the gap before the entry.
    At { entry: usize, row: isize },
}

impl Scroll {
    fn entry(entry: usize) -> Self {
        Self::At { entry, row: 0 }
    }
}

/// The text being looked for and where it was last found.
struct Found {
    query: String,
    entry: usize,
    /// The row standing for it: itself, or what hides it.
    shown: usize,
    /// Not scrolled to yet.
    reveal: bool,
}

/// How an entry takes part in its surroundings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Role {
    #[default]
    Shown,
    Hidden,
    /// Heads a run of reads and searches, standing for them unless opened.
    Group {
        what: String,
        run: usize,
        open: bool,
    },
    /// A subagent's step under its opened parent, this many calls deep.
    Child(usize),
}

#[derive(PartialEq, Default)]
struct Key {
    rev: u32,
    width: usize,
    fold: Fold,
    role: Role,
    /// Animation frame, for entries that move; else 0.
    frame: usize,
    /// Newest entry of a running turn.
    live: bool,
    steps: usize,
}

#[derive(Default)]
struct Laid {
    key: Key,
    rows: Vec<Row>,
}

/// A place in the transcript that survives new output: entry, row, column.
type Spot = (usize, usize, usize);

#[derive(Default)]
pub struct Transcript {
    laid: Vec<Laid>,
    /// First row of each entry, and the row after the last.
    tops: Vec<usize>,
    total: usize,
    scroll: Scroll,
    /// Rows of the last draw, for clicks: the area and its first row.
    area: Rect,
    first: usize,
    sticky: Option<usize>,
    open_groups: HashSet<usize>,
    selection: Option<(Spot, Spot)>,
    found: Option<Found>,
    /// Of the session last laid out; see [`Session::epoch`].
    epoch: Option<u64>,
}

pub struct Look<'a> {
    pub theme: &'a Theme,
    pub cwd: &'a Path,
    pub home: &'a Path,
    pub frame: usize,
}

impl Transcript {
    /// Called when entries were dropped or replaced (rewind, clear).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    fn view(&self) -> usize {
        usize::from(self.area.height)
    }

    fn max_top(&self) -> usize {
        self.total.saturating_sub(self.view())
    }

    fn top(&self) -> usize {
        self.wanted_top().min(self.max_top())
    }

    fn wanted_top(&self) -> usize {
        let Scroll::At { entry, row } = self.scroll else {
            return self.max_top();
        };
        let Some(i) = self.shown_at(entry.min(self.tops.len().saturating_sub(1))) else {
            return 0;
        };
        // Folded into an earlier entry: show that one from its start.
        let row = if i == entry { row } else { 0 };
        let last = self.laid[i].rows.len() as isize - 1;
        self.tops[i].saturating_add_signed(row.min(last))
    }

    /// The nearest entry at or before `i` that has rows.
    fn shown_at(&self, i: usize) -> Option<usize> {
        self.laid
            .get(..=i)?
            .iter()
            .rposition(|l| !l.rows.is_empty())
    }

    /// Hold screen row `top` by the entry it belongs to.
    fn hold(&self, top: usize) -> Scroll {
        let at = self.tops.partition_point(|t| *t <= top);
        let Some(mut i) = at.checked_sub(1).and_then(|i| self.shown_at(i)) else {
            return Scroll::entry(0);
        };
        // The gap between entries belongs to the one after it.
        if top >= self.tops[i] + self.laid[i].rows.len()
            && let Some(next) = (i + 1..self.laid.len()).find(|n| !self.laid[*n].rows.is_empty())
        {
            i = next;
        }
        Scroll::At {
            entry: i,
            row: top as isize - self.tops[i] as isize,
        }
    }

    pub fn following(&self) -> bool {
        self.scroll == Scroll::Follow
    }

    pub fn scroll_by(&mut self, rows: isize) {
        let top = self.top().saturating_add_signed(rows);
        self.scroll = if top >= self.max_top() {
            Scroll::Follow
        } else {
            self.hold(top)
        };
    }

    pub fn page(&mut self, pages: isize) {
        self.scroll_by(pages * self.view().saturating_sub(2).max(1) as isize);
    }

    pub fn to_end(&mut self) {
        self.scroll = Scroll::Follow;
    }

    pub fn to_start(&mut self) {
        self.scroll = Scroll::entry(0);
    }

    /// Scroll to the user's previous (-1) or next (1) message.
    pub fn jump_prompt(&mut self, session: &Session, dir: isize) {
        let top = self.top();
        let mut prompts = session
            .entries
            .iter()
            .zip(&self.tops)
            .enumerate()
            .filter(|(_, (e, _))| matches!(e.item, Item::User(_)))
            .map(|(i, (_, top))| (i, *top));
        let target = if dir < 0 {
            prompts.rfind(|(_, t)| *t < top)
        } else {
            prompts.find(|(_, t)| *t > top)
        };
        match target {
            Some((i, t)) if t < self.max_top() => self.scroll = Scroll::entry(i),
            _ if dir > 0 => self.to_end(),
            _ => self.to_start(),
        }
    }

    // ---- find and fold -----------------------------------------------------

    /// Scroll to the next (1) or previous (-1) entry containing `query`,
    /// ignoring case, and mark the row. An empty query drops the mark.
    pub fn find(&mut self, session: &Session, query: &str, dir: isize) -> bool {
        let query = query.to_lowercase();
        let n = session.entries.len();
        let again = self.found.take().filter(|f| f.query == query);
        if query.is_empty() || n == 0 {
            return false;
        }
        let from = match again {
            Some(f) => f.entry.min(n - 1),
            // A new search starts at the newest going back, else at the top
            // of the view.
            None if dir < 0 => n,
            None => match self.hold(self.top()) {
                Scroll::At { entry, .. } => entry + n - 1,
                Scroll::Follow => n - 1,
            },
        };
        let step = if dir < 0 { n - 1 } else { 1 };
        let Some(entry) = (1..=n)
            .map(|k| (from + k * step) % n)
            .find(|i| searchable(&session.entries[*i].item).contains(&query))
        else {
            return false;
        };
        let shown = self.reveal(session, entry);
        self.scroll = Scroll::entry(shown);
        self.found = Some(Found {
            query,
            entry,
            shown,
            reveal: true,
        });
        true
    }

    /// The entry to show for `i`: its group is opened; a step of a folded
    /// subagent is stood for by the call that hides it.
    fn reveal(&mut self, session: &Session, mut i: usize) -> usize {
        while self.laid.get(i).is_some_and(|l| l.key.role == Role::Hidden) {
            let parent = match &session.entries[i].item {
                Item::Tool(Tool {
                    parent: Some(p), ..
                }) => session.entries[..i]
                    .iter()
                    .rposition(|e| matches!(&e.item, Item::Tool(t) if t.id == *p)),
                _ => None,
            };
            if let Some(p) = parent {
                i = p;
                continue;
            }
            let head = self.laid[..i]
                .iter()
                .rposition(|l| matches!(l.key.role, Role::Group { run, .. } if run > 0));
            if let Some(head) = head {
                self.open_groups.insert(head);
            }
            break;
        }
        i
    }

    /// Open every tool call, or put them all back once they are all open.
    pub fn unfold_all(&mut self, session: &mut Session) {
        let tools = |e: &&mut Entry| matches!(e.item, Item::Tool(_));
        let open = session
            .entries
            .iter_mut()
            .filter(tools)
            .any(|e| e.fold != Fold::Open);
        self.open_groups.clear();
        for (i, e) in session.entries.iter_mut().enumerate() {
            if tools(&e) {
                e.fold = if open { Fold::Open } else { Fold::Auto };
                if open {
                    self.open_groups.insert(i);
                }
            }
        }
    }

    // ---- layout ------------------------------------------------------------

    fn roles(&self, entries: &[Entry], index: &HashMap<&str, usize>) -> Vec<Role> {
        let mut roles = vec![Role::Shown; entries.len()];
        let explores = |e: &Entry| {
            matches!(&e.item, Item::Tool(t) if t.parent.is_none()
                && t.status == ToolStatus::Done
                && matches!(t.kind, ToolKind::Read | ToolKind::Search))
        };
        let mut i = 0;
        while i < entries.len() {
            if let Item::Tool(Tool {
                parent: Some(p), ..
            }) = &entries[i].item
                && let Some(at) = index.get(p.as_str())
                && *at != i
            {
                let open = entries[*at].fold == Fold::Open && roles[*at] != Role::Hidden;
                roles[i] = match roles[*at] {
                    _ if !open => Role::Hidden,
                    Role::Child(depth) => Role::Child(depth + 1),
                    _ => Role::Child(1),
                };
            }
            let run = entries[i..].iter().take_while(|e| explores(e)).count();
            if run >= 2 {
                let of = |k| {
                    entries[i..i + run]
                        .iter()
                        .filter(|e| matches!(&e.item, Item::Tool(t) if t.kind == k))
                        .count()
                };
                let (reads, searches) = (of(ToolKind::Read), of(ToolKind::Search));
                let mut parts = Vec::new();
                if reads > 0 {
                    parts.push(format!("read {}", plural(reads, "file")));
                }
                if searches > 0 {
                    parts.push(format!(
                        "ran {}",
                        if searches == 1 {
                            "1 search".into()
                        } else {
                            format!("{searches} searches")
                        }
                    ));
                }
                // Calls finishing out of order can move where a run begins.
                let open = self.open_groups.iter().any(|g| (i..i + run).contains(g));
                roles[i] = Role::Group {
                    what: parts.join(", "),
                    run,
                    open,
                };
                if !open {
                    roles[i + 1..i + run].fill(Role::Hidden);
                }
            }
            i += run.max(1);
        }
        roles
    }

    fn lay_out(&mut self, session: &Session, look: &Look, width: usize) {
        let entries = &session.entries;
        if self
            .epoch
            .replace(session.epoch())
            .is_some_and(|e| e != session.epoch())
        {
            // Indices mean other entries now.
            self.laid.clear();
            self.open_groups.clear();
            self.selection = None;
            self.found = None;
            self.scroll = Scroll::Follow;
        }
        if self.laid.first().is_some_and(|l| l.key.width != width) {
            // Rows moved: a selection made in the old layout means nothing.
            self.selection = None;
        }
        // Calls by id, and each parent's steps: how many, and the newest.
        let mut index: HashMap<&str, usize> = HashMap::new();
        let mut children: HashMap<&str, (usize, usize)> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            let Item::Tool(t) = &e.item else {
                continue;
            };
            if !t.id.is_empty() {
                index.insert(&t.id, i);
            }
            if let Some(p) = &t.parent {
                let of = children.entry(p).or_default();
                *of = (of.0 + 1, i);
            }
        }
        let roles = self.roles(entries, &index);
        self.laid.resize_with(entries.len(), Laid::default);
        for (i, (entry, role)) in entries.iter().zip(roles).enumerate() {
            let (running, steps) = match &entry.item {
                Item::Tool(t) => (
                    t.status == ToolStatus::Running,
                    children.get(t.id.as_str()).map_or(0, |c| c.0),
                ),
                _ => (false, 0),
            };
            let key = Key {
                rev: entry.rev,
                width,
                fold: entry.fold,
                role,
                frame: if running { look.frame } else { 0 },
                live: session.working() && i + 1 == entries.len(),
                steps,
            };
            let slot = &mut self.laid[i];
            if slot.key != key {
                let latest = match &entry.item {
                    Item::Tool(t) if running => children.get(t.id.as_str()).map(|c| &entries[c.1]),
                    _ => None,
                };
                slot.rows = rows_for(entry, &key, latest, look);
                slot.key = key;
            }
        }
        // One blank row between entries; one-line steps sit together.
        self.tops.clear();
        let mut at = 0;
        let mut before: Option<usize> = None;
        for (i, l) in self.laid.iter().enumerate() {
            let step =
                |i: usize| self.laid[i].rows.len() == 1 && matches!(entries[i].item, Item::Tool(_));
            if !l.rows.is_empty() {
                if before.is_some_and(|b| !(step(b) && step(i))) {
                    at += 1;
                }
                before = Some(i);
            }
            self.tops.push(at);
            at += l.rows.len();
        }
        self.total = at;
    }

    pub fn render(&mut self, buf: &mut Buffer, area: Rect, session: &Session, look: &Look) {
        self.sticky = None;
        if area.width < 4 || area.height == 0 {
            // Nothing is on screen for the pointer to hit.
            self.area = Rect::default();
            return;
        }
        self.area = area;
        self.lay_out(session, look, usize::from(area.width));
        let mark = self.mark();
        if self.scroll != Scroll::Follow && self.wanted_top() >= self.max_top() {
            self.scroll = Scroll::Follow;
        }
        self.first = self.top();
        // A short conversation sits just above the composer.
        let pad = self.view().saturating_sub(self.total);
        let select = look.theme.selected();
        for (i, laid) in self.laid.iter().enumerate() {
            let top = self.tops[i];
            if top + laid.rows.len() <= self.first {
                continue;
            }
            if top >= self.first + self.view() {
                break;
            }
            for (r, row) in laid.rows.iter().enumerate() {
                let at = top + r;
                if at < self.first || at >= self.first + self.view() {
                    continue;
                }
                let y = area.y + (at - self.first + pad) as u16;
                buf.set_line(area.x, y, &row.line, area.width);
                if let Some((from, to)) = self.selected_cols(i, r, row) {
                    let line = Rect {
                        x: area.x + from as u16,
                        y,
                        width: (to - from) as u16,
                        height: 1,
                    };
                    buf.set_style(line.intersection(area), select);
                }
                if mark == Some((i, r)) {
                    let line = Rect {
                        y,
                        height: 1,
                        ..area
                    };
                    buf.set_style(line, select.add_modifier(Modifier::UNDERLINED));
                }
            }
        }
        self.draw_sticky(buf, session, look);
    }

    /// The row holding what was found, scrolled to the first time.
    fn mark(&mut self) -> Option<(usize, usize)> {
        let found = self.found.as_mut()?;
        let rows = &self.laid.get(found.shown)?.rows;
        let r = rows
            .iter()
            .position(|r| r.text(0, usize::MAX).to_lowercase().contains(&found.query))
            .unwrap_or(0);
        let at = (found.shown, r);
        if std::mem::take(&mut found.reveal) {
            // One row of context, which the pinned prompt may cover.
            self.scroll = Scroll::At {
                entry: at.0,
                row: r as isize - 1,
            };
        }
        Some(at)
    }

    /// Pin the prompt being answered while its own card is scrolled away.
    fn draw_sticky(&mut self, buf: &mut Buffer, session: &Session, look: &Look) {
        if self.view() < 6 {
            return;
        }
        let Some((i, prompt)) =
            session
                .entries
                .iter()
                .enumerate()
                .rev()
                .find_map(|(i, e)| match &e.item {
                    Item::User(t) if self.tops[i] < self.first => Some((i, t)),
                    _ => None,
                })
        else {
            return;
        };
        self.sticky = Some(i);
        let theme = look.theme;
        let bg = Style::new().bg(theme.c(theme.bg_card));
        let w = usize::from(self.area.width);
        let row = Row::new(vec![
            Span::styled("▎ ", theme.purple().patch(bg)),
            Span::styled(
                clip(
                    // One row of a prompt that may be huge.
                    &sanitize(&prompt.chars().take(w * 4).collect::<String>()),
                    w.saturating_sub(5),
                ),
                theme.fg().patch(bg),
            ),
        ])
        .pad(w.saturating_sub(2), bg);
        buf.set_line(self.area.x, self.area.y, &row.line, self.area.width);
        buf.set_string(
            self.area.right().saturating_sub(2),
            self.area.y,
            "↑ ",
            theme.dim().patch(bg),
        );
    }

    // ---- pointer -----------------------------------------------------------

    /// The entry and row under `pos`; past the ends the nearest one.
    fn spot(&self, pos: Position) -> Option<Spot> {
        if self.total == 0 {
            return None;
        }
        let pad = self.view().saturating_sub(self.total);
        let y = usize::from(pos.y.saturating_sub(self.area.y));
        // Above a short conversation is its start.
        let (y, col) = match y.checked_sub(pad) {
            Some(y) => (y, usize::from(pos.x.saturating_sub(self.area.x))),
            None => (0, 0),
        };
        let row = (self.first + y).min(self.total - 1);
        let i = self.tops.partition_point(|t| *t <= row).checked_sub(1)?;
        // Hidden entries share a top with the next; step back to a shown one.
        let i = self.shown_at(i)?;
        let r = row - self.tops[i];
        let len = self.laid[i].rows.len();
        Some(if r < len {
            (i, r, col)
        } else {
            (i, len - 1, usize::MAX)
        })
    }

    /// What is under the pointer: the entry, and what a click on it does.
    pub fn at(&self, pos: Position) -> Option<(usize, Option<&Hit>)> {
        let blank = self.view().saturating_sub(self.total);
        if !self.area.contains(pos) || usize::from(pos.y - self.area.y) < blank {
            return None;
        }
        if pos.y == self.area.y
            && let Some(i) = self.sticky
        {
            return Some((i, None));
        }
        let (i, r, col) = self.spot(pos)?;
        if col == usize::MAX {
            return None;
        }
        Some((i, self.laid[i].rows[r].hit.as_ref()))
    }

    /// A click on the pinned prompt goes to it.
    pub fn click_sticky(&mut self, pos: Position) -> bool {
        let Some(i) = self
            .sticky
            .filter(|_| pos.y == self.area.y && self.area.contains(pos))
        else {
            return false;
        };
        self.scroll = Scroll::entry(i);
        true
    }

    /// Stop following, so that what is on screen stays where it is through the
    /// next change of height. Call before folding or unfolding what was
    /// clicked.
    pub fn hold_place(&mut self) {
        self.scroll = self.hold(self.top());
    }

    /// Spread out or fold the run of exploring steps headed by entry `i`.
    pub fn toggle_group(&mut self, i: usize) {
        self.hold_place();
        match self.laid.get(i).map(|l| &l.key.role) {
            Some(&Role::Group {
                run, open: true, ..
            }) => self.open_groups.retain(|g| !(i..i + run).contains(g)),
            _ => {
                self.open_groups.insert(i);
            }
        }
    }

    pub fn select_from(&mut self, pos: Position) {
        self.selection = self.spot(pos).map(|s| (s, s));
    }

    /// Extend the selection to `pos`, scrolling when it is past an edge.
    pub fn select_to(&mut self, pos: Position) {
        // At the top of the screen there is no row above to drag to.
        if pos.y < self.area.y || pos.y == 0 {
            self.scroll_by(-1);
        } else if pos.y >= self.area.bottom() {
            self.scroll_by(1);
        }
        self.first = self.top();
        if let Some(spot) = self.spot(pos)
            && let Some((_, end)) = &mut self.selection
        {
            *end = spot;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    fn ordered(&self) -> Option<(Spot, Spot)> {
        let (a, b) = self.selection.filter(|(a, b)| a != b)?;
        Some((a.min(b), a.max(b)))
    }

    /// The selected columns of one row, decoration left out.
    fn selected_cols(&self, entry: usize, r: usize, row: &Row) -> Option<(usize, usize)> {
        let (a, b) = self.ordered()?;
        let here = (entry, r);
        if here < (a.0, a.1) || here > (b.0, b.1) {
            return None;
        }
        let from = if here == (a.0, a.1) { a.2 } else { 0 }.max(row.skip);
        let to = if here == (b.0, b.1) {
            b.2.saturating_add(1)
        } else {
            usize::MAX
        }
        .min(row.line.width());
        (from < to).then_some((from, to))
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.ordered()?;
        let mut out = String::new();
        let mut last_entry = a.0;
        for (i, laid) in self.laid.iter().enumerate().take(b.0 + 1).skip(a.0) {
            for (r, row) in laid.rows.iter().enumerate() {
                if (i, r) < (a.0, a.1) || (i, r) > (b.0, b.1) {
                    continue;
                }
                if (i, r) != (a.0, a.1) {
                    out.push_str(match row.join {
                        _ if i != last_entry => "\n\n",
                        Join::Newline => "\n",
                        Join::Space => " ",
                        Join::Nothing => "",
                    });
                }
                last_entry = i;
                if let Some((from, to)) = self.selected_cols(i, r, row) {
                    out.push_str(&row.text(from, to));
                }
            }
        }
        let out = out.trim_matches('\n').to_owned();
        (!out.is_empty()).then_some(out)
    }
}

/// Everything in an entry that [`Transcript::find`] looks through, lowercased.
fn searchable(item: &Item) -> String {
    match item {
        Item::User(t)
        | Item::Agent { text: t, .. }
        | Item::Reasoning { text: t, .. }
        | Item::Notice(t)
        | Item::Error(t)
        | Item::Answered(t) => t.to_lowercase(),
        Item::Tool(t) => {
            let changes = match &t.input {
                Some(ToolInput::Changes(c)) => c
                    .iter()
                    .map(|c| match c {
                        FileChange::Replace { path, old, new } => format!("{path}\n{old}\n{new}"),
                        FileChange::Patch { path, diff } => format!("{path}\n{diff}"),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            format!(
                "{} {}\n{changes}\n{}",
                t.name,
                input_text(t.input.as_ref()),
                t.output
            )
            .to_lowercase()
        }
        Item::Compacted | Item::TurnEnd { .. } => String::new(),
    }
}

// ---- entries as rows ---------------------------------------------------------

fn rows_for(entry: &Entry, key: &Key, latest: Option<&Entry>, look: &Look) -> Vec<Row> {
    let theme = look.theme;
    let w = key.width;
    match &key.role {
        Role::Hidden => return Vec::new(),
        Role::Group { what, open, .. } => {
            let mut rows = vec![
                Row::new(vec![
                    Span::styled(if *open { "▾ " } else { "● " }, theme.dim()),
                    Span::styled("Explored", theme.muted().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("  {what}"), theme.dim()),
                ])
                .skip(2)
                .hit(Hit::Group),
            ];
            if let Item::Tool(t) = &entry.item
                && *open
            {
                rows.append(&mut tool_rows(t, key, latest, look));
            }
            return rows;
        }
        Role::Shown | Role::Child(_) => {}
    }
    match &entry.item {
        Item::User(t) => {
            let bg = Style::new().bg(theme.c(theme.bg_card));
            let rail = [Span::styled("▎ ", theme.purple().patch(bg))];
            let mut rows = wrap_plain(
                sanitize(t).trim_end(),
                theme.fg().patch(bg),
                w - 1,
                &rail,
                &rail,
            );
            preview(&mut rows, PROMPT_PREVIEW, entry.fold, theme, &rail);
            rows.into_iter().map(|r| r.pad(w, bg)).collect()
        }
        Item::Agent { text, .. } => markdown::render(text, w, Some(look.cwd), theme),
        Item::Reasoning { text, .. } => reasoning(text, key, theme),
        Item::Tool(t) => tool_rows(t, key, latest, look),
        Item::Notice(t) => {
            let (dot, blank) = ([Span::styled("• ", theme.dim())], [Span::raw("  ")]);
            wrap_plain(&sanitize(t), theme.dim(), w, &dot, &blank)
        }
        Item::Error(t) => {
            let (cross, blank) = ([Span::styled("✗ ", theme.red())], [Span::raw("  ")]);
            wrap_plain(&sanitize(t), theme.red(), w, &cross, &blank)
        }
        Item::Answered(t) => {
            let (mark, blank) = ([Span::styled("↳ ", theme.purple())], [Span::raw("  ")]);
            wrap_plain(&sanitize(t), theme.muted(), w, &mark, &blank)
        }
        Item::Compacted => {
            let label = " context compacted ";
            let side = w.saturating_sub(text::width(label)) / 2;
            vec![Row::new(vec![
                Span::styled("─".repeat(side), theme.border()),
                Span::styled(label, theme.dim()),
                Span::styled("─".repeat(side), theme.border()),
            ])]
        }
        Item::TurnEnd { took, note } => {
            if note.is_none() && *took < Duration::from_secs(5) {
                return Vec::new();
            }
            let what = note
                .as_ref()
                .map_or("Took ".to_owned(), |n| format!("{} · ", sanitize(n)));
            vec![Row::new(vec![Span::styled(
                format!("{what}{}", text::duration(*took)),
                theme.dim(),
            )])]
        }
    }
}

/// Cut to `max` rows unless opened, with a row that says how many are left.
fn preview(rows: &mut Vec<Row>, max: usize, fold: Fold, theme: &Theme, prefix: &[Span<'static>]) {
    // One row over isn't worth hiding.
    if fold == Fold::Open || rows.len() <= max + 1 {
        return;
    }
    let left = rows.len() - max;
    rows.truncate(max);
    rows.push(more(left, theme, prefix));
}

fn more(left: usize, theme: &Theme, prefix: &[Span<'static>]) -> Row {
    let mut spans = prefix.to_vec();
    let bg = prefix.first().map_or(Style::new(), |p| Style {
        bg: p.style.bg,
        ..Style::new()
    });
    spans.push(Span::styled(
        format!("… {left} more {}", if left == 1 { "line" } else { "lines" }),
        theme.dim().patch(bg),
    ));
    let row = Row::new(spans);
    let skip = row.line.width();
    row.skip(skip).hit(Hit::Fold)
}

fn reasoning(text: &str, key: &Key, theme: &Theme) -> Vec<Row> {
    let style = theme.dim().add_modifier(Modifier::ITALIC);
    let bar = [Span::styled("│ ", theme.border())];
    let clean = sanitize(text);
    let clean = clean.trim();
    let head = |label: &str, rest: String| {
        Row::new(vec![
            Span::styled(format!("∴ {label}"), theme.dim()),
            Span::styled(rest, style),
        ])
        .skip(2)
        .hit(Hit::Fold)
    };
    let body = || wrap_plain(clean, style, key.width, &bar, &bar);
    match key.fold {
        Fold::Open => {
            let mut rows = vec![head("Thinking", String::new())];
            rows.extend(body());
            rows
        }
        Fold::Auto if key.live => {
            let body = body();
            let from = body.len().saturating_sub(3);
            let mut rows = vec![head("Thinking…", String::new())];
            rows.extend_from_slice(&body[from..]);
            rows
        }
        _ => {
            let first = clean
                .lines()
                .next()
                .unwrap_or("")
                .trim_matches(['*', '#', ' ']);
            vec![head(
                "Thought",
                format!("  {}", clip(first, key.width.saturating_sub(12))),
            )]
        }
    }
}

/// Labels for built-in tools; anything else keeps the harness's name.
fn tool_label(t: &Tool) -> String {
    let name = t.name.strip_prefix("mcp__").map(|n| n.replace("__", " · "));
    match (name, t.kind) {
        (Some(mcp), _) => mcp,
        // Some harnesses title a call with its subject, which is shown anyway.
        (None, _) if !t.name.is_empty() && t.name != tool_summary(t) => {
            let mut chars = t.name.chars();
            chars
                .next()
                .map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
        }
        (None, ToolKind::Shell) => "Run".into(),
        (None, ToolKind::Edit) => "Edit".into(),
        (None, ToolKind::Read) => "Read".into(),
        (None, ToolKind::Search) => "Search".into(),
        (None, ToolKind::Web) => "Web".into(),
        (None, ToolKind::Agent) => "Agent".into(),
        (None, ToolKind::Other) => "Tool".into(),
    }
}

fn tool_rows(t: &Tool, key: &Key, latest: Option<&Entry>, look: &Look) -> Vec<Row> {
    let theme = look.theme;
    let width = key.width;
    let depth = match key.role {
        Role::Child(depth) => depth,
        _ => 0,
    };
    // Deep nesting stops moving right before it runs out of room.
    let indent = "  ".repeat(depth.min(width / 8));
    let indent = indent.as_str();
    let (glyph, glyph_style) = match t.status {
        ToolStatus::Running => (SPINNER[look.frame % SPINNER.len()], theme.purple()),
        ToolStatus::Done => ("●", theme.green()),
        ToolStatus::Failed => ("●", theme.red()),
        ToolStatus::Cancelled => ("○", theme.dim()),
    };
    let mut meta = Vec::new();
    let mut body: Vec<Row> = Vec::new();
    let bar = [Span::styled(format!("{indent}  │ "), theme.border())];
    let inner = [Span::raw(format!("{indent}    "))];

    if let Some(ToolInput::Changes(changes)) = &t.input {
        let files = change_rows(changes, width.saturating_sub(indent.len() + 2), look);
        meta.push(format!("+{} −{}", files.added, files.removed));
        body = files.rows;
        for row in &mut body {
            row.line.spans.insert(0, Span::raw(format!("{indent}  ")));
            row.skip += indent.len() + 2;
        }
        preview(&mut body, DIFF_PREVIEW, key.fold, theme, &inner);
    } else if t.kind == ToolKind::Shell
        && key.fold == Fold::Open
        && let command = input_text(t.input.as_ref())
        && command.contains('\n')
    {
        body.extend(wrap_plain(
            &sanitize_source(command),
            theme.muted(),
            width,
            &inner,
            &inner,
        ));
    }
    if key.steps > 0 {
        meta.push(plural(key.steps, "step"));
    }
    if let Some(took) = t.took.filter(|d| *d >= Duration::from_secs(1)) {
        meta.push(text::duration(took));
    }
    if t.status == ToolStatus::Cancelled {
        meta.push("cancelled".into());
    }

    let output = sanitize(&t.output);
    let output = output.trim_matches('\n');
    let shown = match (key.fold, t.status, t.kind) {
        (Fold::Closed, ..) => 0,
        (Fold::Open, ..) => OPEN_MAX,
        (_, ToolStatus::Failed, _) => FAILED_PREVIEW,
        (_, _, ToolKind::Shell) => OUTPUT_PREVIEW,
        (_, _, ToolKind::Other) => 2,
        _ => 0,
    };
    if shown > 0 && !output.is_empty() {
        let style = if t.status == ToolStatus::Failed {
            theme.red()
        } else {
            theme.dim()
        };
        // Only lay out what can be seen: the end, where results are.
        let lines: Vec<&str> = output.lines().collect();
        let left = lines.len().saturating_sub(shown);
        let tail = lines[left..].join("\n");
        let mut rows = wrap_plain(&tail, style, width, &bar, &bar);
        let over = rows.len().saturating_sub(shown.max(OUTPUT_PREVIEW));
        rows.drain(..over);
        if key.fold == Fold::Open && left + over > 0 {
            // Opening shows no more; say where the rest is.
            let what = if left > 0 {
                format!("… {} left out", plural(left, "earlier line"))
            } else {
                "… earlier text left out".into()
            };
            body.push(Row::new(vec![
                bar[0].clone(),
                Span::styled(format!("{what} · right-click → Copy output"), theme.dim()),
            ]));
        } else if left > 0 {
            body.push(more(left, theme, &bar));
        }
        body.append(&mut rows);
    }
    if let Some(Entry {
        item: Item::Tool(step),
        ..
    }) = latest
    {
        let line = format!("{} {}", tool_label(step), step_path(step, look));
        body.push(Row::new(vec![
            bar[0].clone(),
            Span::styled(clip(&line, width.saturating_sub(6)), theme.dim()),
        ]));
    }
    if key.fold == Fold::Closed {
        body.clear();
    }

    let label = tool_label(t);
    let meta = if meta.is_empty() {
        String::new()
    } else {
        format!("  {}", meta.join(" · "))
    };
    let used = indent.len() + 2 + text::width(&label) + 2 + text::width(&meta);
    let path = sanitize_source(&step_path(t, look));
    let named = !path.is_empty() && label.contains(&path);
    let mut summary = clip(if named { "" } else { &path }, width.saturating_sub(used));
    if !summary.is_empty() {
        summary.insert_str(0, "  ");
    }
    let mut head = Row::new(vec![
        Span::raw(indent.to_owned()),
        Span::styled(format!("{glyph} "), glyph_style),
        Span::styled(label, theme.fg().add_modifier(Modifier::BOLD)),
        Span::styled(summary, theme.muted()),
        Span::styled(meta, theme.dim()),
    ])
    .skip(indent.len() + 2)
    .hit(Hit::Fold);
    if head.line.width() > width {
        head = wrap(&head.line.spans, width, &[], &[])
            .swap_remove(0)
            .skip(indent.len() + 2)
            .hit(Hit::Fold);
    }
    let mut rows = vec![head];
    rows.append(&mut body);
    rows
}

/// The call's subject, with file paths made short.
fn step_path(t: &Tool, look: &Look) -> String {
    let summary = tool_summary(t);
    match t.input {
        Some(ToolInput::Path(_) | ToolInput::Changes(_)) => {
            text::short_path(&summary, look.cwd, look.home)
        }
        _ => summary,
    }
}

pub struct ChangeRows {
    pub rows: Vec<Row>,
    pub added: usize,
    pub removed: usize,
}

/// File changes as diff rows; each file is named when there are several.
pub fn change_rows(changes: &[FileChange], width: usize, look: &Look) -> ChangeRows {
    let mut out = ChangeRows {
        rows: Vec::new(),
        added: 0,
        removed: 0,
    };
    let mut last = "";
    for change in changes {
        let files = match change {
            FileChange::Replace { path, old, new } => vec![diff::FileDiff {
                path: path.clone(),
                lines: diff::between(old, new),
                ..Default::default()
            }],
            FileChange::Patch { path, diff } => diff::parse(diff, path),
        };
        for file in files {
            if changes.len() > 1 && last != change.path() {
                let path = text::short_path(change.path(), look.cwd, look.home);
                out.rows.push(
                    Row::new(vec![Span::styled(clip(&path, width), look.theme.blue())])
                        .hit(Hit::File(change.path().into(), None)),
                );
            }
            last = change.path();
            let (added, removed) = diff::tally(&file.lines);
            out.added += added;
            out.removed += removed;
            out.rows
                .extend(diff::rows(&file.lines, &file.path, width, look.theme));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::session;
    use ec_harness::{HarnessEvent, ToolOutput, ToolUpdate};

    const AREA: Rect = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 12,
    };

    fn look(theme: &Theme) -> Look<'_> {
        Look {
            theme,
            cwd: Path::new("/work"),
            home: Path::new("/home/me"),
            frame: 0,
        }
    }

    fn screen(t: &mut Transcript, s: &Session) -> Vec<String> {
        let theme = Theme::new(true);
        let mut buf = Buffer::empty(AREA);
        t.render(&mut buf, AREA, s, &look(&theme));
        (0..AREA.height)
            .map(|y| {
                (0..AREA.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn text_of(shown: &[String]) -> String {
        shown.join("\n")
    }

    fn say(s: &mut Session, block: &str, text: &str) {
        s.fold(HarnessEvent::Text {
            block: block.into(),
            text: text.into(),
        });
    }

    fn tool(
        s: &mut Session,
        id: &str,
        kind: ToolKind,
        input: ToolInput,
        status: ToolStatus,
        output: &str,
    ) {
        s.fold(HarnessEvent::Tool(ToolUpdate {
            id: id.into(),
            name: Some(format!("{kind:?}")),
            kind: Some(kind),
            input: Some(input),
            status: Some(status),
            output: Some(ToolOutput::Replace(output.into())),
            parent: None,
        }));
    }

    #[test]
    fn the_last_line_is_always_visible_however_text_wraps() {
        // Word wrapping leaves ragged rows; counting columns would cut the end.
        for words in 1..120 {
            let (mut s, _) = session();
            say(
                &mut s,
                "1",
                &format!(
                    "{} END",
                    "wrapping_word".to_owned() + &" longer_words".repeat(words)
                ),
            );
            let mut t = Transcript::default();
            let shown = screen(&mut t, &s);
            assert!(shown[11].ends_with("END"), "{words}: {shown:?}");
        }
    }

    #[test]
    fn short_chats_sit_at_the_bottom_and_scrolling_holds_still() {
        let (mut s, _) = session();
        s.push(Item::User("hi".into()));
        let mut t = Transcript::default();
        assert_eq!(screen(&mut t, &s)[11], "▎ hi");
        for i in 0..30 {
            s.push(Item::Notice(format!("n{i}")));
        }
        screen(&mut t, &s);
        t.scroll_by(-10);
        let before = screen(&mut t, &s);
        s.push(Item::Notice("new".into()));
        assert_eq!(
            screen(&mut t, &s),
            before,
            "new output must not move what is being read"
        );
        assert!(
            before[0].starts_with("▎ hi"),
            "the prompt stays pinned: {before:?}"
        );
        t.scroll_by(1000);
        assert!(t.following());
        assert_eq!(screen(&mut t, &s)[11], "• new");
        t.jump_prompt(&s, -1);
        assert_eq!(screen(&mut t, &s)[0], "▎ hi");
    }

    #[test]
    fn selection_copies_text_without_decoration() {
        let (mut s, _) = session();
        s.push(Item::User("ask me".into()));
        say(
            &mut s,
            "1",
            "- one two three four five six seven eight nine\n- ten",
        );
        let mut t = Transcript::default();
        let shown = screen(&mut t, &s);
        let row = |needle: &str| shown.iter().position(|l| l.contains(needle)).unwrap() as u16;
        t.select_from(Position::new(0, row("ask")));
        t.select_to(Position::new(39, row("ten")));
        assert_eq!(
            t.selected_text().unwrap(),
            "ask me\n\none two three four five six seven eight nine\nten"
        );
        // Backwards, inside one row.
        t.select_from(Position::new(5, row("ask")));
        t.select_to(Position::new(2, row("ask")));
        assert_eq!(t.selected_text().unwrap(), "ask");
        t.select_from(Position::new(5, 5));
        assert_eq!(t.selected_text(), None, "a click selects nothing");
    }

    #[test]
    fn steps_fold_and_open() {
        let (mut s, _) = session();
        s.submit("go").unwrap();
        for (i, k) in [ToolKind::Read, ToolKind::Read, ToolKind::Search]
            .into_iter()
            .enumerate()
        {
            tool(
                &mut s,
                &i.to_string(),
                k,
                ToolInput::Path("/work/a.rs".into()),
                ToolStatus::Done,
                "x",
            );
        }
        let out: String = (0..9).map(|i| format!("line{i}\n")).collect();
        tool(
            &mut s,
            "sh",
            ToolKind::Shell,
            ToolInput::Command("make".into()),
            ToolStatus::Done,
            &out,
        );
        let mut t = Transcript::default();
        let shown = screen(&mut t, &s).join("\n");
        assert!(
            shown.contains("Explored  read 2 files, ran 1 search"),
            "{shown}"
        );
        assert!(
            shown.contains("… 5 more lines") && shown.contains("line8") && !shown.contains("line4"),
            "{shown}"
        );
        t.toggle_group(1);
        let shown = text_of(&screen(&mut t, &s));
        assert!(
            shown.contains("▾ Explored"),
            "the clicked row stays: {shown}"
        );
        // The same row folds the run again.
        t.toggle_group(1);
        let shown = text_of(&screen(&mut t, &s));
        assert!(
            shown.contains("● Explored") && !shown.contains("● Read"),
            "{shown}"
        );
        t.toggle_group(1);
        t.to_end();
        s.entries[4].fold = Fold::Closed;
        let shown = screen(&mut t, &s).join("\n");
        assert!(
            shown.contains("● Read  a.rs") && !shown.contains("line8"),
            "{shown}"
        );
        s.entries[4].fold = Fold::Open;
        assert!(screen(&mut t, &s).join("\n").contains("line4"));
        t.unfold_all(&mut s);
        assert!(s.entries[1..].iter().all(|e| e.fold == Fold::Open));
        t.unfold_all(&mut s);
        assert!(s.entries[1..].iter().all(|e| e.fold == Fold::Auto));
        assert!(text_of(&screen(&mut t, &s)).contains("● Explored"));
    }

    #[test]
    fn a_capped_output_says_where_the_rest_is() {
        let (mut s, _) = session();
        let out: String = (0..700).map(|i| format!("line{i}\n")).collect();
        for (i, output) in [out.as_str(), &"y".repeat(40_000)].into_iter().enumerate() {
            tool(
                &mut s,
                &i.to_string(),
                ToolKind::Shell,
                ToolInput::Command("make".into()),
                ToolStatus::Done,
                output,
            );
        }
        for e in &mut s.entries {
            e.fold = Fold::Open;
        }
        let mut t = Transcript::default();
        screen(&mut t, &s);
        let all: Vec<String> = t
            .laid
            .iter()
            .flat_map(|l| &l.rows)
            .map(|r| r.text(0, usize::MAX))
            .collect();
        for want in ["100 earlier lines left out", "earlier text left out"] {
            assert!(all.iter().any(|r| r.contains(want)), "{want}");
        }
    }

    #[test]
    fn edits_show_their_diff() {
        let (mut s, _) = session();
        let change = FileChange::Replace {
            path: "/work/a.rs".into(),
            old: "let a = 1;".into(),
            new: "let a = 2;\nx".into(),
        };
        tool(
            &mut s,
            "e",
            ToolKind::Edit,
            ToolInput::Changes(vec![change]),
            ToolStatus::Done,
            "ok",
        );
        let shown = screen(&mut Transcript::default(), &s);
        assert!(shown[8].starts_with("● Edit  a.rs  +2 −1"), "{shown:?}");
        assert_eq!(shown[9..], ["  - let a = 1;", "  + let a = 2;", "  + x"]);
    }

    #[test]
    fn subagent_steps_live_under_their_call() {
        let (mut s, _) = session();
        s.submit("go").unwrap();
        tool(
            &mut s,
            "p",
            ToolKind::Agent,
            ToolInput::Text("look around".into()),
            ToolStatus::Running,
            "",
        );
        s.fold(HarnessEvent::Tool(ToolUpdate {
            id: "c".into(),
            name: Some("Read".into()),
            kind: Some(ToolKind::Read),
            input: Some(ToolInput::Path("/work/b.rs".into())),
            parent: Some("p".into()),
            ..Default::default()
        }));
        let mut t = Transcript::default();
        let shown = screen(&mut t, &s).join("\n");
        assert!(
            shown.contains("look around  1 step") && shown.contains("│ Read b.rs"),
            "{shown}"
        );
        s.entries[1].fold = Fold::Open;
        assert!(screen(&mut t, &s).join("\n").contains("  ⠋ Read  b.rs"));
    }

    fn step(s: &mut Session, id: &str, parent: Option<&str>) {
        s.fold(HarnessEvent::Tool(ToolUpdate {
            id: id.into(),
            name: Some(format!("Step{id}")),
            parent: parent.map(str::to_owned),
            ..Default::default()
        }));
    }

    #[test]
    fn deep_nesting_is_indented_and_counted() {
        let (mut s, _) = session();
        s.submit("go").unwrap();
        step(&mut s, "a", None);
        step(&mut s, "b", Some("a"));
        step(&mut s, "c", Some("b"));
        step(&mut s, "self", Some("self"));
        let mut t = Transcript::default();
        let shown = text_of(&screen(&mut t, &s));
        assert!(
            shown.contains("Stepa  1 step") && shown.contains("Stepself"),
            "{shown}"
        );
        s.entries[1].fold = Fold::Open;
        s.entries[2].fold = Fold::Open;
        let shown = text_of(&screen(&mut t, &s));
        assert!(
            shown.contains("\n  ⠋ Stepb  1 step") && shown.contains("\n    ⠋ Stepc"),
            "{shown}"
        );
    }

    fn talk(entries: usize) -> Session {
        let (mut s, _) = session();
        for i in 0..entries {
            s.push(Item::Notice(format!("n{i}")));
        }
        s
    }

    #[test]
    fn the_reader_stays_put_when_entries_above_change_height() {
        let (mut s, _) = session();
        tool(
            &mut s,
            "sh",
            ToolKind::Shell,
            ToolInput::Command("make".into()),
            ToolStatus::Done,
            &"out\n".repeat(40),
        );
        for i in 0..30 {
            s.push(Item::Notice(format!("n{i}")));
        }
        let mut t = Transcript::default();
        screen(&mut t, &s);
        t.scroll_by(-20);
        let before = screen(&mut t, &s);
        for fold in [Fold::Open, Fold::Closed, Fold::Auto] {
            s.entries[0].fold = fold;
            assert_eq!(screen(&mut t, &s), before, "{fold:?}");
        }
    }

    #[test]
    fn the_blank_above_a_short_chat_is_not_clickable() {
        let mut s = talk(0);
        s.push(Item::User("hi".into()));
        let mut t = Transcript::default();
        screen(&mut t, &s);
        assert_eq!(t.at(Position::new(1, 0)), None);
        assert_eq!(t.at(Position::new(1, 11)).map(|h| h.0), Some(0));
        t.select_from(Position::new(3, 0));
        t.select_to(Position::new(39, 11));
        assert_eq!(t.selected_text().unwrap(), "hi");
    }

    #[test]
    fn find_walks_the_matches_and_opens_what_hides_them() {
        let mut s = talk(30);
        s.push(Item::Notice("Needle one".into()));
        for i in 0..2 {
            tool(
                &mut s,
                &i.to_string(),
                ToolKind::Read,
                ToolInput::Path(format!("/work/{i}.needle")),
                ToolStatus::Done,
                "",
            );
        }
        for i in 0..30 {
            s.push(Item::Notice(format!("after{i}")));
        }
        let mut t = Transcript::default();
        screen(&mut t, &s);
        for (dir, want) in [(-1, 32), (-1, 31), (-1, 30), (-1, 32), (1, 30)] {
            assert!(t.find(&s, "NEEDLE", dir));
            assert_eq!(t.found.as_ref().unwrap().entry, want);
            let shown = text_of(&screen(&mut t, &s));
            let needle = if want == 30 { "Needle one" } else { "needle" };
            assert!(shown.contains(needle), "{want}: {shown}");
        }
        assert!(!t.find(&s, "nowhere", 1) && !t.find(&s, "", 1));
    }

    #[test]
    fn a_rewind_leaves_no_stale_rows() {
        let (mut s, _) = session();
        s.push(Item::User("first".into()));
        s.push(Item::User("gone".into()));
        let mut t = Transcript::default();
        screen(&mut t, &s);
        t.to_start();
        s.fold(HarnessEvent::Rewound { turns: 1 });
        s.push(Item::User("new".into()));
        let shown = text_of(&screen(&mut t, &s));
        assert!(shown.contains("new") && !shown.contains("gone"), "{shown}");
    }

    #[test]
    fn any_size_draws() {
        let (mut s, _) = session();
        s.submit(&"wide 日本語 ".repeat(30)).unwrap();
        say(&mut s, "1", "| a | b |\n|---|---|\n| 1 | 2 |");
        step(&mut s, "a", None);
        let theme = Theme::new(true);
        let mut t = Transcript::default();
        for (w, h) in [(0, 0), (0, 5), (3, 5), (4, 1), (5, 0), (6, 30), (200, 2)] {
            let area = Rect::new(0, 0, w, h);
            t.render(&mut Buffer::empty(area), area, &s, &look(&theme));
            t.at(Position::new(0, 0));
            t.select_from(Position::new(0, 0));
            t.select_to(Position::new(w, h));
            t.scroll_by(-3);
            t.jump_prompt(&s, 1);
        }
    }

    #[test]
    fn a_long_session_draws_fast() {
        let (mut talk, _) = session();
        for i in 0..3_000 {
            talk.push(Item::User(format!("prompt {i}")));
            say(
                &mut talk,
                &i.to_string(),
                "Some **markdown** with `code` and\n\n- a list\n- of things",
            );
        }
        let (mut agents, _) = session();
        for i in 0..5_000 {
            if i % 5 == 0 {
                let task = ToolInput::Text("look".into());
                tool(
                    &mut agents,
                    &i.to_string(),
                    ToolKind::Agent,
                    task,
                    ToolStatus::Done,
                    "",
                );
            } else {
                step(&mut agents, &i.to_string(), Some(&(i - i % 5).to_string()));
            }
        }
        let (mut dump, _) = session();
        for (i, output) in ["a line of output\n".repeat(130_000), "x".repeat(2_000_000)]
            .iter()
            .enumerate()
        {
            tool(
                &mut dump,
                &i.to_string(),
                ToolKind::Shell,
                ToolInput::Command("make".into()),
                ToolStatus::Running,
                output,
            );
        }
        for (name, mut s) in [("talk", talk), ("subagents", agents), ("2 MB", dump)] {
            let mut t = Transcript::default();
            screen(&mut t, &s);
            let start = std::time::Instant::now();
            for i in 0..20 {
                say(&mut s, "last", &format!("more {i} "));
                screen(&mut t, &s);
            }
            let each = start.elapsed() / 20;
            eprintln!("{name}: {each:?} per frame");
            assert!(
                each < Duration::from_millis(60),
                "{name}: {each:?} per frame"
            );
        }
    }
}
