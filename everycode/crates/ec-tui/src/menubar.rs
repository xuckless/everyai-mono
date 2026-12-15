//! Top menu bar. Pattern ported from skink-ui (MIT/Apache-2.0): `Entry`
//! data table, `Dropdown` that never lands on a separator, narrow `≡` fold.

use crate::context_menu::When;
use crate::theme::Theme;
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// One menu entry: label + run (empty label = separator), or a submenu.
#[derive(Debug)]
pub struct Entry {
    pub label: &'static str,
    pub run: &'static str,
    pub when: When,
    pub sub: &'static [Entry],
}

pub const fn e(label: &'static str, run: &'static str) -> Entry {
    w(When::Always, label, run)
}
pub const fn w(when: When, label: &'static str, run: &'static str) -> Entry {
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
        run: "",
        when: When::Always,
        sub,
    }
}
pub const SEP: Entry = e("", "");

const HANDOFF: &[Entry] = &[
    e("Claude Code", "Handoff:CLAUDE"),
    e("Codex", "Handoff:CODEX"),
    e("OpenCode", "Handoff:OPENCODE"),
    e("Antigravity", "Handoff:ANTIGRAVITY"),
];

const FILE: &[Entry] = &[
    e("New tab", "NewTab"),
    e("Close tab", "CloseTab"),
    e("Close other tabs", "CloseOthers"),
    SEP,
    e("Reopen closed tab", "ReopenClosedTab"),
    SEP,
    e("Quit", "Quit"),
];
const EDIT: &[Entry] = &[
    e("Copy", "Copy"),
    e("Paste", "Paste"),
    SEP,
    e("Clear composer", "ClearComposer"),
    e("Draft in editor", "DraftInEditor"),
];
const VIEW: &[Entry] = &[
    e("Command palette", "CommandPalette"),
    SEP,
    e("Toggle diff split", "ToggleSplit"),
    e("Open code split", "OpenCodeSplit"),
    SEP,
    e("Next tab", "NextTab"),
    e("Previous tab", "PrevTab"),
];
const SESSION: &[Entry] = &[
    e("New tab", "NewTab"),
    e("Close tab", "CloseTab"),
    SEP,
    s("Hand off to another harness…", HANDOFF),
    e("Show usage", "ShowUsage"),
    e("Compact", "Compact"),
];
const HARNESS: &[Entry] = &[
    e("Switch harness…", "SwitchHarnessMenu"),
    e("Switch model…", "SwitchModel"),
    e("Switch effort…", "SwitchEffort"),
    e("Switch mode…", "SwitchMode"),
    SEP,
    e("Interrupt", "Interrupt"),
];
const CONTEXT: &[Entry] = &[
    e("Sync now", "SyncNow"),
    e("Recall sessions…", "Recall"),
    SEP,
    e("Save to memory", "SaveMemory"),
    e("Save to scratchpad", "SaveScratch"),
];
const HELP: &[Entry] = &[
    e("Key bindings", "HelpKeys"),
    e("About everycode", "HelpAbout"),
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
    Run(&'static str),
    Open(usize),
    Close,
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
            KeyCode::Home => {
                self.item = 0;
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
                DropKey::Used
            }
            _ => DropKey::Other,
        }
    }

    pub fn wheel(&mut self, down: bool) {
        self.move_item(if down { 1 } else { -1 });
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

    pub fn click(&mut self, ev: MouseEvent) -> Option<DropKey> {
        let MouseEventKind::Down(MouseButton::Left) = ev.kind else {
            return None;
        };
        let i = self.entry_at(Position::new(ev.column, ev.row))?;
        self.item = i;
        if self.entries[i].sub.is_empty() && !self.entries[i].label.is_empty() {
            Some(DropKey::Run(self.entries[i].run))
        } else if !self.entries[i].sub.is_empty() {
            Some(DropKey::Open(i))
        } else {
            None
        }
    }

    pub fn render(&mut self, frame: &mut Frame, t: &Theme, at: Position, min_y: u16) {
        let full = frame.area();
        let lw = self
            .entries
            .iter()
            .map(|e| e.label.width())
            .max()
            .unwrap_or(4);
        let width = ((lw + 6) as u16).min(full.width);
        let height = ((self.entries.len() as u16 + 2).min(full.bottom().saturating_sub(min_y)))
            .max(3)
            .min(full.height);
        let rect = Rect {
            x: at.x.min(full.right().saturating_sub(width)),
            y: at
                .y
                .clamp(min_y, full.bottom().saturating_sub(height).max(min_y)),
            width,
            height,
        };
        self.rect = rect;
        frame.render_widget(Clear, rect);
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(t.blue())
            .style(Style::new().bg(t.c(t.bg_popup)).fg(t.c(t.fg)));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        let rows = usize::from(inner.height).max(1);
        if self.item < self.top {
            self.top = self.item;
        } else if self.item >= self.top + rows {
            self.top = self.item + 1 - rows;
        }
        self.top = self.top.min(self.entries.len().saturating_sub(rows));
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
            let suffix = if entry.sub.is_empty() { "" } else { " ›" };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    format!(" {}{}", entry.label, suffix),
                    Style::new()
                        .fg(t.c(if selected { t.fg } else { t.dim }))
                        .bg(bg),
                )))
                .style(Style::new().bg(bg)),
                row,
            );
        }
    }
}

/// The open menu-bar menu: a stack of dropdowns (bar menu, then submenus).
pub struct Menu {
    pub bar: Bar,
    pub menu: usize,
    levels: Vec<Dropdown>,
}

impl Menu {
    pub fn new(bar: Bar, menu: usize) -> Self {
        let menus = bar.menus();
        let menu = menu.min(menus.len().saturating_sub(1));
        Self {
            bar,
            menu,
            levels: vec![Dropdown::new(menus[menu].1.iter())],
        }
    }

    pub fn last(&mut self) -> &mut Dropdown {
        self.levels.last_mut().expect("menu has a level")
    }
    pub fn levels(&self) -> &[Dropdown] {
        &self.levels
    }

    pub fn switch(&mut self, idx: usize) {
        *self = Menu::new(self.bar, idx);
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

    /// Mouse activation of entry `item` in level `level`: returns the run
    /// string for a leaf, or pushes its submenu and returns None.
    pub fn activate(&mut self, level: usize, item: usize) -> Option<&'static str> {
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
            KeyCode::Left if self.levels.len() > 1 => {
                self.levels.pop();
                return DropKey::Used;
            }
            KeyCode::Right if self.levels.len() == 1 => {
                let n = self.bar.menus().len();
                self.switch((self.menu + 1) % n);
                return DropKey::Used;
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

    pub fn render(&mut self, frame: &mut Frame, t: &Theme, x: u16) {
        // Each level drawn right of the previous one's anchor; simple stack.
        let mut at = Position { x, y: 1 };
        for (idx, level) in self.levels.iter_mut().enumerate() {
            level.render(frame, t, at, 1);
            at.x = at.x.saturating_add(10 + idx as u16 * 6);
            at.y = 1 + (idx + 1) as u16;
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

    static TRIMMED: &[Entry] = &[SEP, e("Copy", "Copy"), SEP, SEP, e("Paste", "Paste"), SEP];

    #[test]
    fn dropdown_trims_seps_and_never_lands_on_one() {
        let mut d = Dropdown::new(TRIMMED.iter());
        assert_eq!(d.entries.len(), 3);
        assert_eq!(d.entries[d.item].label, "Copy"); // first non-sep
        assert_eq!(d.item, 0);
        assert_eq!(d.key(key(KeyCode::Down)), DropKey::Used);
        assert!(!d.entries[d.item].label.is_empty());
        assert_eq!(d.key(key(KeyCode::Enter)), DropKey::Run("Paste"));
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
