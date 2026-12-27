//! Top menu bar. Pattern ported from skink-ui (MIT/Apache-2.0): `Entry`
//! data table, `Dropdown` that never lands on a separator, narrow `≡` fold.

use crate::action::{Action, keys_for};
use crate::context_menu::When;
use crate::theme::Theme;
use ec_context::HarnessId;
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// One menu entry: a label and what it does, a separator (no label), or a
/// submenu.
#[derive(Debug)]
pub struct Entry {
    pub label: &'static str,
    pub run: Action,
    pub when: When,
    pub sub: &'static [Entry],
}

pub const fn e(label: &'static str, run: Action) -> Entry {
    w(When::Always, label, run)
}
pub const fn w(when: When, label: &'static str, run: Action) -> Entry {
    Entry {
        label,
        run,
        when,
        sub: &[],
    }
}
pub const fn s(label: &'static str, sub: &'static [Entry]) -> Entry {
    Entry {
        label,
        run: Action::None,
        when: When::Always,
        sub,
    }
}
pub const SEP: Entry = e("", Action::None);

pub const HANDOFF: &[Entry] = &[
    e("Claude Code", Action::HandoffTo(HarnessId::Claude)),
    e("Codex", Action::HandoffTo(HarnessId::Codex)),
    e("OpenCode", Action::HandoffTo(HarnessId::OpenCode)),
    e("Antigravity", Action::HandoffTo(HarnessId::Antigravity)),
];

const FILE: &[Entry] = &[
    e("New session", Action::NewTab),
    e("Open session…", Action::Sessions),
    e("Reopen closed tab", Action::ReopenTab),
    SEP,
    e("Close tab", Action::CloseTab),
    e("Close other tabs", Action::CloseOthers),
    SEP,
    e("Quit", Action::Quit),
];
const EDIT: &[Entry] = &[
    e("Copy", Action::Copy),
    e("Paste", Action::Paste),
    e("Find…", Action::Find),
    SEP,
    e("Clear input", Action::ClearInput),
    e("Write in editor", Action::Editor),
    SEP,
    e("Attach file…", Action::AttachFile),
    e("Insert skill…", Action::AttachSkill),
];
const VIEW: &[Entry] = &[
    e("Command palette", Action::Palette),
    e("Board", Action::Board),
    SEP,
    e("Changes", Action::Changes),
    e("Open file…", Action::ViewFile),
    e("Close side panel", Action::ClosePanel),
    SEP,
    e("Show or fold all details", Action::UnfoldAll),
    e("Start of conversation", Action::ToTop),
    e("Latest", Action::ToEnd),
    SEP,
    e("Next tab", Action::NextTab),
    e("Previous tab", Action::PrevTab),
    e("Next session that needs you", Action::NextWaiting),
];
const SESSION: &[Entry] = &[
    e("Stop", Action::Stop),
    e("Start over", Action::Clear),
    SEP,
    s("Hand off to", HANDOFF),
    e("Fork", Action::Fork),
    e("Rewind one turn", Action::Rewind),
    e("Compact context", Action::Compact),
    SEP,
    e("Own git worktree", Action::Worktree),
    e("Rename tab…", Action::RenameTab),
    e("Usage", Action::Usage),
];
const HARNESS: &[Entry] = &[
    e("Harness…", Action::PickHarness),
    e("Model…", Action::PickModel),
    e("Effort…", Action::PickEffort),
    e("Mode…", Action::PickMode),
    e("Next mode", Action::NextMode),
    SEP,
    e("How to sign in", Action::SignIn),
];
const CONTEXT: &[Entry] = &[
    e("Sync links", Action::Sync),
    e("Search past sessions…", Action::SearchSessions),
    SEP,
    e("Save last reply to memory", Action::SaveMemory),
    e("Save last reply to scratchpad", Action::SaveScratch),
];
const HELP: &[Entry] = &[
    e("Keys and commands", Action::Help),
    e("Doctor", Action::Doctor),
];

pub static MENUS: &[(&str, &[Entry])] = &[
    ("File", FILE),
    ("Edit", EDIT),
    ("View", VIEW),
    ("Session", SESSION),
    ("Harness", HARNESS),
    ("Context", CONTEXT),
    ("Help", HELP),
];

static FOLDED: &[Entry] = &[
    s("File", FILE),
    s("Edit", EDIT),
    s("View", VIEW),
    s("Session", SESSION),
    s("Harness", HARNESS),
    s("Context", CONTEXT),
    s("Help", HELP),
];
static FOLDED_BAR: &[(&str, &[Entry])] = &[("≡", FOLDED)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    Full,
    Folded,
}

impl Bar {
    const PAD: u16 = 2;
    pub fn for_width(width: u16) -> Bar {
        if width >= Bar::Full.width() {
            Bar::Full
        } else {
            Bar::Folded
        }
    }
    pub fn menus(self) -> &'static [(&'static str, &'static [Entry])] {
        match self {
            Bar::Full => MENUS,
            Bar::Folded => FOLDED_BAR,
        }
    }
    pub fn width(self) -> u16 {
        self.menus()
            .iter()
            .map(|(n, _)| n.width() as u16 + 2 * Self::PAD)
            .sum::<u16>()
            + 1
    }
    /// (x0, x1, menu index) per title, starting at `x`.
    pub fn titles(self, x: u16) -> Vec<(u16, u16, usize)> {
        let mut at = x + 1;
        self.menus()
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                let w = name.width() as u16 + 2 * Self::PAD;
                let r = (at, at + w, i);
                at += w;
                r
            })
            .collect()
    }
}

/// What a dropdown key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropKey {
    Run(Action),
    Open(usize),
    Close,
    /// Esc at submenu depth: `Menu` already popped one level; keep it open.
    Pop,
    Used,
    Other,
}

/// An open entry list with one highlight (never a separator minefield:
/// leading/trailing/double separators are trimmed at construction).
pub struct Dropdown {
    pub entries: Vec<&'static Entry>,
    pub item: usize,
    top: usize,
    hits: Vec<(u16, usize)>,
    rect: Rect,
}

impl Dropdown {
    pub fn new(all: impl Iterator<Item = &'static Entry>) -> Self {
        let mut entries: Vec<&'static Entry> = Vec::new();
        for entry in all {
            if entry.label.is_empty()
                && (entries.is_empty() || entries.last().is_some_and(|l| l.label.is_empty()))
            {
                continue;
            }
            entries.push(entry);
        }
        if entries.last().is_some_and(|l| l.label.is_empty()) {
            entries.pop();
        }
        let item = entries
            .iter()
            .position(|en| !en.label.is_empty())
            .unwrap_or(0);
        Self {
            entries,
            item,
            top: 0,
            hits: Vec::new(),
            rect: Rect::default(),
        }
    }

    fn move_item(&mut self, by: isize) {
        let n = self.entries.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = self.item as isize;
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            if !self.entries[i as usize].label.is_empty() {
                break;
            }
        }
        self.item = i as usize;
        self.ensure_visible();
    }

    /// One clamped step in `dir`, skipping separators; false at the end.
    fn step(&mut self, dir: isize) -> bool {
        let n = self.entries.len() as isize;
        let mut i = self.item as isize + dir;
        while (0..n).contains(&i) {
            if !self.entries[i as usize].label.is_empty() {
                self.item = i as usize;
                return true;
            }
            i += dir;
        }
        false
    }

    fn move_clamped(&mut self, dir: isize, steps: usize) {
        for _ in 0..steps {
            if !self.step(dir) {
                break;
            }
        }
        self.ensure_visible();
    }

    /// Rows from the last render rect (all entries before the first render).
    fn visible_rows(&self) -> usize {
        if self.rect.height > 2 {
            usize::from(self.rect.height - 2)
        } else if self.rect.height == 0 {
            self.entries.len().max(1)
        } else {
            1
        }
    }

    fn ensure_visible(&mut self) {
        let rows = self.visible_rows();
        if self.item < self.top {
            self.top = self.item;
        } else if self.item >= self.top + rows {
            self.top = self.item + 1 - rows;
        }
        self.top = self.top.min(self.entries.len().saturating_sub(rows));
    }

    pub fn key(&mut self, ev: KeyEvent) -> DropKey {
        if self.entries.is_empty() {
            return DropKey::Close;
        }
        let cur = self.entries[self.item];
        match ev.code {
            KeyCode::Esc | KeyCode::F(10) => DropKey::Close,
            KeyCode::Up => {
                self.move_item(-1);
                DropKey::Used
            }
            KeyCode::Down => {
                self.move_item(1);
                DropKey::Used
            }
            KeyCode::PageDown => {
                let page = self.visible_rows();
                self.move_clamped(1, page);
                DropKey::Used
            }
            KeyCode::PageUp => {
                let page = self.visible_rows();
                self.move_clamped(-1, page);
                DropKey::Used
            }
            KeyCode::Home => {
                self.item = 0;
                self.ensure_visible();
                DropKey::Used
            }
            KeyCode::End => {
                self.item = self.entries.len() - 1;
                self.move_item(0);
                DropKey::Used
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right if !cur.sub.is_empty() => {
                DropKey::Open(self.item)
            }
            KeyCode::Enter | KeyCode::Char(' ') => DropKey::Run(cur.run),
            KeyCode::Left => DropKey::Close,
            KeyCode::Char(c) if !ev.modifiers.contains(KeyModifiers::CONTROL) => {
                let c = c.to_ascii_lowercase();
                let n = self.entries.len();
                if let Some(i) = (1..=n).map(|d| (self.item + d) % n).find(|&i| {
                    self.entries[i]
                        .label
                        .chars()
                        .next()
                        .is_some_and(|f| f.to_ascii_lowercase() == c)
                }) {
                    self.item = i;
                }
                self.ensure_visible();
                DropKey::Used
            }
            _ => DropKey::Other,
        }
    }

    /// Scroll by `delta * 3` rows (sign = direction), clamped at the
    /// ends, skipping separators; `top` follows the selection.
    pub fn wheel(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        self.move_clamped(delta.signum(), delta.unsigned_abs() * 3);
    }

    pub fn entry_at(&self, pos: Position) -> Option<usize> {
        self.hits
            .iter()
            .find(|(y, _)| *y == pos.y)
            .filter(|_| self.rect.contains(pos))
            .map(|(_, i)| *i)
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Pointer over a non-separator entry highlights it; true when the
    /// highlight moved. Separators have no hit row and never take it.
    pub fn hover(&mut self, pos: Position) -> bool {
        let Some(i) = self.entry_at(pos) else {
            return false;
        };
        if i == self.item {
            return false;
        }
        self.item = i;
        true
    }

    pub fn render(&mut self, frame: &mut Frame, t: &Theme, at: Position, min_y: u16) {
        let full = frame.area();
        if full.is_empty() {
            self.rect = Rect::default();
            self.hits.clear();
            return;
        }
        // Label, then the key it is bound to (or ▸ for a submenu).
        let hint = |e: &Entry| {
            if e.sub.is_empty() {
                keys_for(e.run)
            } else {
                "▸"
            }
        };
        let lw = self
            .entries
            .iter()
            .map(|e| match (e.label.width(), hint(e).width()) {
                (l, 0) => l,
                (l, h) => l + 3 + h,
            })
            .max()
            .unwrap_or(4);
        // Never full-bleed: at least 1 col from the right (and bottom) edge.
        let width = ((lw + 4) as u16)
            .min(full.width.saturating_sub(1).max(1))
            .min(full.width.max(1));
        let height = ((self.entries.len() as u16 + 2)
            .min(full.bottom().saturating_sub(min_y).saturating_sub(1)))
        .max(3)
        .min(full.height);
        // Keep a column and a row of margin, but never leave the frame: a
        // tiny one gives up the margin first.
        let hi_x = full.right().saturating_sub(width + 1);
        let hi_y = full.bottom().saturating_sub(height + 1);
        let x = at.x.min(hi_x).max(full.x + 1).min(full.right() - width);
        let y =
            at.y.min(hi_y)
                .max((full.y + 1).max(min_y))
                .min(full.bottom() - height);
        let rect = Rect {
            x,
            y,
            width,
            height,
        };
        self.rect = rect;
        frame.render_widget(Clear, rect);
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(t.border())
            .style(Style::new().bg(t.c(t.bg_popup)).fg(t.c(t.fg)));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        // None at all on a terminal under three rows high.
        let rows = usize::from(inner.height);
        self.ensure_visible();
        let top = self.top;
        self.hits.clear();
        let entries = &self.entries;
        for (i, entry) in entries.iter().enumerate().skip(top).take(rows) {
            let y = inner.y + (i - top) as u16;
            let row = Rect {
                y,
                height: 1,
                ..inner
            };
            if entry.label.is_empty() {
                frame.render_widget(
                    Paragraph::new("─".repeat(inner.width as usize)).style(t.dim()),
                    row,
                );
                continue;
            }
            self.hits.push((y, i));
            let selected = i == self.item;
            let bg = t.c(if selected { t.bg_sel } else { t.bg_popup });
            let mut style = Style::new()
                .fg(t.c(if selected { t.fg } else { t.fg_muted }))
                .bg(bg);
            if selected {
                style = style.add_modifier(Modifier::BOLD);
            }
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!(" {}", entry.label), style),
                    Span::styled(
                        format!(
                            "{:>1$} ",
                            hint(entry),
                            usize::from(inner.width).saturating_sub(entry.label.width() + 2)
                        ),
                        t.dim().bg(bg),
                    ),
                ]))
                .style(Style::new().bg(bg)),
                row,
            );
        }
    }
}

/// An open menu: a stack of dropdowns (the menu, then its submenus). It hangs
/// from the bar, or was opened at a point as a context menu.
pub struct Menu {
    pub bar: Bar,
    pub menu: usize,
    levels: Vec<Dropdown>,
    /// Bar-title x-ranges, captured in `render` (shifted from `Bar::titles`).
    titles: Vec<(u16, u16, usize)>,
    /// Where a context menu was asked for; `None` for a bar menu.
    anchor: Option<Position>,
}

impl Menu {
    pub fn new(bar: Bar, menu: usize) -> Self {
        let menus = bar.menus();
        let menu = menu.min(menus.len().saturating_sub(1));
        Self {
            bar,
            menu,
            levels: vec![Dropdown::new(menus[menu].1.iter())],
            titles: Vec::new(),
            anchor: None,
        }
    }

    /// A context menu at `pos`: submenus, but no bar to move along.
    pub fn at(entries: Vec<&'static Entry>, pos: Position) -> Menu {
        Self {
            levels: vec![Dropdown::new(entries.into_iter())],
            anchor: Some(pos),
            ..Self::new(Bar::Full, 0)
        }
    }

    /// Whether `pos` is on any open level, its border included.
    pub fn contains(&self, pos: Position) -> bool {
        self.levels.iter().any(|l| l.rect.contains(pos))
    }

    pub fn last(&mut self) -> &mut Dropdown {
        self.levels.last_mut().expect("menu has a level")
    }
    pub fn levels(&self) -> &[Dropdown] {
        &self.levels
    }

    /// Open another of the bar's menus; a context menu stays as it is.
    pub fn switch(&mut self, idx: usize) {
        if self.anchor.is_none() {
            *self = Menu::new(self.bar, idx);
        }
    }

    /// Hover applies to the top (deepest) level. While open, hovering
    /// another bar title (row 0, ranges captured at render) switches to
    /// that menu. Before the first render there are no ranges to hit.
    pub fn hover(&mut self, pos: Position) {
        if let Some(top) = self.levels.last_mut() {
            let hit = top.entry_at(pos).is_some();
            if hit {
                top.hover(pos);
                return;
            }
        }
        if pos.y != 0 {
            return;
        }
        let hit = self
            .titles
            .iter()
            .find(|(x0, x1, _)| (*x0..*x1).contains(&pos.x))
            .map(|(_, _, i)| *i)
            .filter(|idx| *idx != self.menu);
        if let Some(idx) = hit {
            let titles = std::mem::take(&mut self.titles);
            self.switch(idx);
            self.titles = titles;
        }
    }

    /// (level, entry) at `pos`, deepest level first (submenus overlap
    /// their parent by one column, so shallowest-first hits the parent).
    /// Per-level access stays via `levels()[li].entry_at(pos)`.
    pub fn entry_at(&self, pos: Position) -> Option<(usize, usize)> {
        for (level, dd) in self.levels.iter().enumerate().rev() {
            if let Some(i) = dd.entry_at(pos) {
                return Some((level, i));
            }
        }
        None
    }

    /// Pop one submenu level; false when already at the bar menu.
    pub fn pop(&mut self) -> bool {
        if self.levels.len() > 1 {
            self.levels.pop();
            true
        } else {
            false
        }
    }

    /// Mouse activation of entry `item` in level `level`: returns the
    /// action of a leaf, or pushes its submenu and returns None.
    pub fn activate(&mut self, level: usize, item: usize) -> Option<Action> {
        let (run, sub) = self
            .levels
            .get(level)
            .and_then(|l| l.entries.get(item))
            .map(|e| (e.run, e.sub))?;
        if sub.is_empty() {
            Some(run)
        } else {
            self.levels.truncate(level + 1);
            self.levels.push(Dropdown::new(sub.iter()));
            None
        }
    }

    pub fn key(&mut self, ev: KeyEvent) -> DropKey {
        match ev.code {
            KeyCode::Esc | KeyCode::F(10) if self.levels.len() > 1 => {
                self.levels.pop();
                return DropKey::Pop;
            }
            KeyCode::Left if self.levels.len() > 1 => {
                self.levels.pop();
                return DropKey::Used;
            }
            KeyCode::Left if self.anchor.is_some() => return DropKey::Close,
            KeyCode::Left => {
                let n = self.bar.menus().len();
                if n > 0 {
                    self.switch((self.menu + n - 1) % n);
                }
                return DropKey::Used;
            }
            // At bar level Right opens a submenu when the current entry
            // has one (delegated below); only a leaf switches menu.
            KeyCode::Right if self.levels.len() == 1 => {
                let has_sub = self.levels[0]
                    .entries
                    .get(self.levels[0].item)
                    .is_some_and(|en| !en.sub.is_empty());
                if !has_sub {
                    // With no bar there is nowhere to go; keep the key.
                    let n = self.bar.menus().len();
                    self.switch((self.menu + 1) % n);
                    return DropKey::Used;
                }
            }
            _ => {}
        }
        let top = self.levels.len() - 1;
        match self.levels[top].key(ev) {
            DropKey::Open(i) => {
                let sub = self.levels[top].entries[i].sub;
                self.levels.push(Dropdown::new(sub.iter()));
                DropKey::Used
            }
            other => other,
        }
    }

    /// `x` places a bar menu under its title; a context menu ignores it.
    pub fn render(&mut self, frame: &mut Frame, t: &Theme, x: u16) {
        // `x` is this menu's title x0; shift `Bar::titles` so hover can
        // hit every title, not only the open one.
        let base = self.bar.titles(0);
        if self.anchor.is_none()
            && let Some(cur) = base.get(self.menu)
        {
            let shift = x as i32 - cur.0 as i32;
            self.titles = base
                .iter()
                .map(|(a, b, i)| {
                    (
                        (*a as i32 + shift).max(0) as u16,
                        (*b as i32 + shift).max(0) as u16,
                        *i,
                    )
                })
                .collect();
        }
        // Cascade: each deeper level hangs off its parent's right edge
        // (minus the shared border column), aligned with the parent's
        // selected entry row. Per-level rects are stored by `render`.
        let (mut at, min_y) = match self.anchor {
            Some(pos) => (pos, 0),
            None => (Position { x, y: 1 }, 1),
        };
        for level in self.levels.iter_mut() {
            level.render(frame, t, at, min_y);
            let r = level.rect();
            let entry_y = level
                .hits
                .iter()
                .find(|(_, i)| *i == level.item)
                .map(|(y, _)| *y);
            at = Position {
                x: r.x.saturating_add(r.width).saturating_sub(1),
                y: entry_y.map_or(r.y, |y| y.saturating_sub(1)),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyEventKind, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        }
    }

    static TRIMMED: &[Entry] = &[
        SEP,
        e("Copy", Action::Copy),
        SEP,
        SEP,
        e("Paste", Action::Paste),
        SEP,
    ];

    #[test]
    fn dropdown_trims_seps_and_never_lands_on_one() {
        let mut d = Dropdown::new(TRIMMED.iter());
        assert_eq!(d.entries.len(), 3);
        assert_eq!(d.entries[d.item].label, "Copy"); // first non-sep
        assert_eq!(d.item, 0);
        assert_eq!(d.key(key(KeyCode::Down)), DropKey::Used);
        assert!(!d.entries[d.item].label.is_empty());
        assert_eq!(d.key(key(KeyCode::Enter)), DropKey::Run(Action::Paste));
    }

    #[test]
    fn dropdown_opens_submenu() {
        let mut d = Dropdown::new(MENUS[3].1.iter());
        // Session menu: New, Close, sep, Hand off..., Show usage, Compact.
        for _ in 0..2 {
            d.key(key(KeyCode::Down));
        }
        assert_eq!(d.key(key(KeyCode::Enter)), DropKey::Open(d.item));
    }

    #[test]
    fn bar_folds_when_narrow() {
        assert_eq!(Bar::for_width(200), Bar::Full);
        assert_eq!(Bar::for_width(20), Bar::Folded);
        assert_eq!(Bar::Folded.menus()[0].0, "≡");
        // Folded menu's entries are submenus named after the full menus.
        assert_eq!(Bar::Folded.menus()[0].1[0].label, "File");
    }

    fn render_dropdown(d: &mut Dropdown) -> ratatui::buffer::Buffer {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let backend = TestBackend::new(60, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| d.render(f, &theme, Position { x: 2, y: 1 }, 1))
            .unwrap();
        term.backend().buffer().clone()
    }

    #[test]
    fn dropdown_hover_sets_item_and_ignores_seps_and_outside() {
        let mut d = Dropdown::new(MENUS[0].1.iter()); // File
        let buf = render_dropdown(&mut d);
        // Inner starts at y=2; rows: New, Open, Reopen, sep, Close, CloseOthers, sep, Quit.
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains('─'), "separator row must draw ─:\n{text}");
        let sep_pos = Position { x: 3, y: 5 };
        assert!(!d.hover(sep_pos), "separator must not take the highlight");
        assert_eq!(d.item, 0);
        assert!(
            !d.hover(Position { x: 59, y: 19 }),
            "outside must not hover"
        );
        assert!(d.hover(Position { x: 3, y: 4 }));
        assert_eq!(d.entries[d.item].label, "Reopen closed tab");
        assert!(!d.hover(Position { x: 3, y: 4 }), "same row: no change");
        assert!(d.hover(Position { x: 3, y: 6 }));
        assert_eq!(d.entries[d.item].label, "Close tab");
    }

    #[test]
    fn submenu_entries_get_trailing_marker() {
        let mut d = Dropdown::new(MENUS[3].1.iter()); // Session has a submenu
        let buf = render_dropdown(&mut d);
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains('▸'), "submenu entry must show ▸:\n{text}");
    }

    #[test]
    fn menu_hover_switches_item_then_bar_title() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let session_x = Bar::Full.titles(0)[3].0;
        let mut m = Menu::new(Bar::Full, 3); // Session
        let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
        term.draw(|f| m.render(f, &theme, session_x)).unwrap();
        // Menu::hover on an entry in the open (top) level.
        m.hover(Position {
            x: session_x + 1,
            y: 3,
        });
        assert_eq!(
            m.levels()[0].entries[m.levels()[0].item].label,
            "Start over"
        );
        // Hover the File bar title (row 0) switches menus.
        let file_x = Bar::Full.titles(0)[0].0 + 1;
        m.hover(Position { x: file_x, y: 0 });
        assert_eq!(m.menu, 0);
    }

    #[test]
    fn menu_hover_prefers_deepest_level() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let session_x = Bar::Full.titles(0)[3].0;
        let mut m = Menu::new(Bar::Full, 3);
        for _ in 0..2 {
            m.key(key(KeyCode::Down));
        }
        m.key(key(KeyCode::Enter)); // opens Hand off submenu
        assert_eq!(m.levels().len(), 2);
        let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
        term.draw(|f| m.render(f, &theme, session_x)).unwrap();
        // Move submenu highlight down, then hover its first row back.
        m.last().move_item(1);
        assert_eq!(m.last().item, 1);
        let sub_rect = m.levels()[1].rect();
        m.hover(Position {
            x: sub_rect.x + 2,
            y: sub_rect.y + 1,
        });
        assert_eq!(m.last().item, 0, "hover must apply to the deepest level");
    }

    fn render_menu(m: &mut Menu, x: u16, w: u16) {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut term = Terminal::new(TestBackend::new(w, 20)).unwrap();
        term.draw(|f| m.render(f, &theme, x)).unwrap();
    }

    #[test]
    fn submenu_cascades_and_entry_at_is_deepest_first() {
        let session_x = Bar::Full.titles(0)[3].0;
        let mut m = Menu::new(Bar::Full, 3); // Session
        for _ in 0..2 {
            m.key(key(KeyCode::Down));
        }
        m.key(key(KeyCode::Enter)); // opens Hand off submenu
        render_menu(&mut m, session_x, 100);
        let (r0, r1) = (m.levels()[0].rect(), m.levels()[1].rect());
        assert_eq!(r1.x, r0.x + r0.width - 1, "{r0:?} -> {r1:?}");
        // The shared border column is inside both rects on the parent's
        // selected row: deepest level must win the hit.
        let pos = Position {
            x: r1.x,
            y: r1.y + 1,
        };
        assert!(r0.contains(pos) && r1.contains(pos));
        assert_eq!(m.levels()[0].entry_at(pos), Some(3)); // Hand off…
        assert_eq!(m.entry_at(pos), Some((1, 0)));
        assert_eq!(m.entry_at(Position { x: 99, y: 19 }), None);
    }

    #[test]
    fn right_opens_submenu_at_top_but_leaf_switches_left_prev_esc_pops() {
        // Right on a top-level submenu entry opens it (no menu switch).
        let mut m = Menu::new(Bar::Full, 3); // Session
        for _ in 0..2 {
            m.key(key(KeyCode::Down));
        }
        assert_eq!(m.key(key(KeyCode::Right)), DropKey::Used);
        assert_eq!(m.levels().len(), 2);
        assert_eq!(m.menu, 3);
        // Esc pops one level; again at bar level it closes.
        assert_eq!(m.key(key(KeyCode::Esc)), DropKey::Pop);
        assert_eq!(m.levels().len(), 1);
        assert_eq!(m.key(key(KeyCode::Esc)), DropKey::Close);
        // Right on a leaf at bar level switches to the next menu.
        let mut m = Menu::new(Bar::Full, 0); // File: New tab (leaf)
        assert_eq!(m.key(key(KeyCode::Right)), DropKey::Used);
        assert_eq!(m.menu, 1);
        // Left at bar level switches to the previous menu, wrapping.
        let mut m = Menu::new(Bar::Full, 0);
        assert_eq!(m.key(key(KeyCode::Left)), DropKey::Used);
        assert_eq!(m.menu, MENUS.len() - 1);
        // Left with a submenu open pops one level (unchanged).
        let mut m = Menu::new(Bar::Full, 3);
        for _ in 0..2 {
            m.key(key(KeyCode::Down));
        }
        m.key(key(KeyCode::Enter));
        assert_eq!(m.key(key(KeyCode::Left)), DropKey::Used);
        assert_eq!(m.levels().len(), 1);
    }

    #[test]
    fn a_context_menu_has_submenus_but_no_bar() {
        use crate::context_menu::{Facts, Spot, menu_for};
        let entries = menu_for(Spot::Message, &Facts::default());
        let mut m = Menu::at(entries, Position { x: 30, y: 4 });
        // (key, what it did, open levels)
        for (code, did, levels) in [
            (KeyCode::Right, DropKey::Used, 1),
            (KeyCode::Down, DropKey::Used, 1),
            (KeyCode::Down, DropKey::Used, 1),
            (KeyCode::Right, DropKey::Used, 2), // Hand off to
            (KeyCode::Left, DropKey::Used, 1),
            (KeyCode::Right, DropKey::Used, 2),
            (KeyCode::Esc, DropKey::Pop, 1),
            (KeyCode::Left, DropKey::Close, 1),
            (KeyCode::Esc, DropKey::Close, 1),
        ] {
            assert_eq!(
                (m.key(key(code)), m.levels().len()),
                (did, levels),
                "{code:?}"
            );
        }
        render_menu(&mut m, 0, 100);
        let r = m.levels()[0].rect();
        assert_eq!((r.x, r.y), (30, 4), "x is ignored");
        assert!(m.contains(Position { x: 30, y: 4 }) && !m.contains(Position { x: 0, y: 0 }));
        m.hover(Position { x: 2, y: 0 });
        assert_eq!(m.levels().len(), 1);
    }

    #[test]
    fn every_menu_fits_and_scrolls_on_a_small_terminal() {
        use crate::context_menu::{Facts, Spot, menu_for};
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let facts = Facts {
            selection: true,
            file: true,
            session: true,
        };
        let corner = Position { x: 39, y: 9 };
        let spots = [
            Spot::Tab,
            Spot::Message,
            Spot::Tool,
            Spot::Panel,
            Spot::Composer,
            Spot::Status,
        ];
        let menus = (0..MENUS.len())
            .map(|i| Menu::new(Bar::Full, i))
            .chain([Menu::new(Bar::Folded, 0)])
            .chain(spots.map(|s| Menu::at(menu_for(s, &facts), corner)));
        for mut m in menus {
            for (w, h) in [(40, 10), (10, 3), (0, 0)] {
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                // Down the list, opening every submenu on the way to the end.
                m.key(key(KeyCode::End));
                term.draw(|f| m.render(f, &theme, 35)).unwrap();
                let top = m.last();
                let r = top.rect();
                assert!(r.right() <= w && r.bottom() <= h, "{r:?} in {w}x{h}");
                if h >= 10 {
                    let last = top.entries.len() - 1;
                    assert!(top.hits.iter().any(|(_, i)| *i == last), "{r:?}");
                }
            }
        }
    }

    static MANY: &[Entry] = &[
        e("Item00", Action::Copy),
        e("Item01", Action::Copy),
        e("Item02", Action::Copy),
        e("Item03", Action::Copy),
        e("Item04", Action::Copy),
        SEP,
        e("Item05", Action::Copy),
        e("Item06", Action::Copy),
        e("Item07", Action::Copy),
        e("Item08", Action::Copy),
        e("Item09", Action::Copy),
        SEP,
        e("Item10", Action::Copy),
        e("Item11", Action::Copy),
        e("Item12", Action::Copy),
        e("Item13", Action::Copy),
        e("Item14", Action::Copy),
        e("Item15", Action::Copy),
        e("Item16", Action::Copy),
        e("Item17", Action::Copy),
        e("Item18", Action::Copy),
        e("Item19", Action::Copy),
    ];

    #[test]
    fn dropdown_page_and_wheel_clamp_skip_seps_and_follow_top() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut d = Dropdown::new(MANY.iter());
        // Height 10 -> rect height 8 -> 6 visible rows per page.
        let mut term = Terminal::new(TestBackend::new(40, 10)).unwrap();
        term.draw(|f| d.render(f, &theme, Position { x: 2, y: 1 }, 1))
            .unwrap();
        assert_eq!(usize::from(d.rect().height - 2), 6);
        let label = |d: &Dropdown| d.entries[d.item].label;
        // PageDown steps 6 entries, skipping the separator at index 5.
        for want in ["Item06", "Item12", "Item18", "Item19", "Item19"] {
            assert_eq!(d.key(key(KeyCode::PageDown)), DropKey::Used);
            assert_eq!(label(&d), want, "PageDown must clamp, never wrap");
            let rows = usize::from(d.rect().height - 2);
            assert!(
                d.top <= d.item && d.item < d.top + rows,
                "top {} must follow item {}",
                d.top,
                d.item
            );
        }
        for _ in 0..10 {
            d.key(key(KeyCode::PageUp));
            assert!(!label(&d).is_empty(), "PageUp landed on a separator");
        }
        assert_eq!(label(&d), "Item00");
        // Wheel: delta*3 rows, clamped, separators skipped.
        d.wheel(1);
        assert_eq!(label(&d), "Item03");
        d.wheel(1);
        assert_eq!(label(&d), "Item06"); // sep at 5 skipped within the 3 steps
        d.wheel(-1);
        assert_eq!(label(&d), "Item03");
        d.wheel(100);
        assert_eq!(label(&d), "Item19");
        d.wheel(-100);
        assert_eq!(label(&d), "Item00");
        d.wheel(0);
        assert_eq!(label(&d), "Item00");
    }

    #[test]
    fn menu_stack_push_pop() {
        let mut m = Menu::new(Bar::Full, 3); // Session
        for _ in 0..2 {
            m.key(key(KeyCode::Down));
        }
        m.key(key(KeyCode::Enter));
        assert_eq!(m.levels().len(), 2);
        assert!(m.pop());
        assert_eq!(m.levels().len(), 1);
        assert!(!m.pop());
        m.switch(0);
        assert_eq!(m.menu, 0);
    }
}
