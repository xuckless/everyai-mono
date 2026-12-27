//! Keys, mouse and paste: who gets each one, in one place.
//!
//! Keys go to the first that wants them: what is open on top, then the
//! bindings that work everywhere, then the open question, the completion
//! popup, and last the input.

use crate::action::{Action, COMMANDS, bound};
use crate::app::{App, Context, Drag, LineFor, Modal, Target, save_clipboard_image};
use crate::ask::Ask;
use crate::board::BoardHit;
use crate::complete::{Candidate, Complete};
use crate::context_menu::{Facts, Spot, menu_for};
use crate::menubar::{Bar, DropKey, Menu};
use crate::panel::View;
use crate::paste::{self, Pasted};
use crate::rail::RailHit;
use crate::session::{Item, Request};
use crate::tab::Focus;
use crate::text::Hit;
use ec_context::{HarnessId, StoreDir};
use ec_harness::Decision;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

const WHEEL: isize = 3;

/// Harnesses on the start screen, by function key.
pub const HOME_KEYS: &[(u8, HarnessId)] = &[
    (2, HarnessId::Claude),
    (3, HarnessId::Codex),
    (4, HarnessId::OpenCode),
    (5, HarnessId::Antigravity),
];

impl App {
    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.copy_clear_or_leave();
        }
        if self.modal.is_some() {
            return self.modal_key(key);
        }
        match key.code {
            KeyCode::F(10) => return self.open_menu(0),
            KeyCode::Char(c @ '1'..='9') if alt => {
                let order = crate::board::order(&self.cards());
                if let Some(i) = order.get(c as usize - '1' as usize) {
                    self.go(*i);
                }
                return;
            }
            KeyCode::F(n) if self.cur().is_blank() && HOME_KEYS.iter().any(|(k, _)| *k == n) => {
                if let Some((_, kind)) = HOME_KEYS.iter().find(|(k, _)| *k == n) {
                    self.toggle_harness(*kind);
                }
                return;
            }
            KeyCode::F(6) if self.cur().is_blank() => return self.act(Action::Worktree, ""),
            _ => {}
        }
        if let Some(action) = bound(&key) {
            return self.act(action, "");
        }
        if key.code == KeyCode::Esc {
            return self.escape();
        }
        if self.tab().focus == Focus::Ask && self.ask_key(key) {
            return;
        }
        if self.complete_key(key) || self.scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Tab if self.cur().ask.is_some() => self.tab().focus = Focus::Ask,
            KeyCode::Char('s') if ctrl => self.send_now(),
            KeyCode::Char('x') if ctrl => {
                if let Some(t) = self.cur().composer.selected_text() {
                    self.copy(&t);
                    self.tab().composer.delete_selection();
                }
            }
            KeyCode::Char('v') if ctrl => self.act(Action::Paste, ""),
            KeyCode::Enter if key.modifiers.is_empty() => self.send(),
            _ => {
                let used = self.tab().composer.key(key);
                match key.code {
                    KeyCode::Up if !used && key.modifiers.is_empty() => self.earlier(),
                    KeyCode::Down if !used && key.modifiers.is_empty() => self.later(),
                    _ => {}
                }
                self.complete(false);
            }
        }
    }

    /// Ctrl+C: the most useful thing it can mean right now.
    fn copy_clear_or_leave(&mut self) {
        let tab = self.cur();
        if let Some(t) = tab
            .transcript
            .selected_text()
            .or_else(|| tab.composer.selected_text())
        {
            self.copy(&t);
            self.tab().transcript.clear_selection();
        } else if self.modal.is_some() {
            self.modal = None;
        } else if !tab.composer.is_empty() {
            self.tab().composer.clear();
            self.complete(false);
        } else if self.confirmed(Action::Quit, "Press Ctrl+C again to leave.") {
            self.quit = true;
        }
    }

    /// Esc closes the nearest thing, and stops the agent when nothing is open.
    fn escape(&mut self) {
        let tab = self.tab();
        if let Some(c) = tab.complete.take() {
            tab.dismissed = Some(c.start());
        } else if tab.transcript.selected_text().is_some() {
            tab.transcript.clear_selection();
        } else if tab.focus == Focus::Ask {
            self.ask_key(KeyEvent::from(KeyCode::Esc));
        } else if tab.session.working() {
            self.act(Action::Stop, "");
        } else if tab.panel.is_some() {
            tab.panel = None;
        }
    }

    fn ask_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Tab {
            self.tab().focus = Focus::Composer;
            return true;
        }
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            || key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return false;
        }
        let i = self.active;
        let tab = &mut self.tabs[i];
        let (Some(ask), Some(req)) = (&mut tab.ask, tab.session.requests.front()) else {
            return false;
        };
        if let Some(reply) = ask.key(req, key) {
            self.reply(i, reply);
        }
        true
    }

    fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let tab = self.tab();
        let t = &mut tab.transcript;
        match key.code {
            KeyCode::PageUp => t.page(-1),
            KeyCode::PageDown => t.page(1),
            KeyCode::Home if ctrl => t.to_start(),
            KeyCode::End if ctrl => t.to_end(),
            KeyCode::Up if ctrl => t.jump_prompt(&tab.session, -1),
            KeyCode::Down if ctrl => t.jump_prompt(&tab.session, 1),
            _ => return false,
        }
        true
    }

    // ---- prompt history ----------------------------------------------------------

    fn earlier(&mut self) {
        // The last waiting message comes back to be changed first.
        let tab = self.tab();
        if tab.composer.is_empty()
            && let Some(t) = tab.session.queue.pop_back()
        {
            return tab.composer.set_text(&t);
        }
        let n = self.prompts.len();
        let at = match self.cur().past {
            Some(0) => return,
            Some(i) => i - 1,
            None if n == 0 => return,
            None => {
                self.tab().draft = self.cur().composer.text().to_owned();
                n - 1
            }
        };
        let text = self.prompts[at].clone();
        let tab = self.tab();
        tab.past = Some(at);
        tab.composer.set_text(&text);
    }

    fn later(&mut self) {
        let Some(at) = self.cur().past else {
            return;
        };
        let next = self.prompts.get(at + 1).cloned();
        let tab = self.tab();
        tab.past = next.is_some().then_some(at + 1);
        let text = next.unwrap_or_else(|| std::mem::take(&mut tab.draft));
        tab.composer.set_text(&text);
    }

    // ---- completion ----------------------------------------------------------------

    /// Bring the popup in line with what is being typed.
    ///
    /// `fresh`: the candidates themselves have changed.
    pub fn complete(&mut self, fresh: bool) {
        let Some(token) = self.cur().composer.token() else {
            let tab = self.tab();
            (tab.complete, tab.dismissed) = (None, None);
            return;
        };
        if self.cur().dismissed == Some(token.start) {
            return;
        }
        if let Some(popup) = &mut self.tab().complete
            && !fresh
            && (popup.start(), popup.token().kind) == (token.start, token.kind)
        {
            popup.set_token(&token);
            if !popup.is_empty() {
                return;
            }
        }
        let opening = self.cur().complete.is_none();
        let candidates = if token.kind == '/' {
            let own = self.catalog(self.active).commands;
            let label = self.cur().session.cfg.kind.label();
            COMMANDS
                .iter()
                .map(|c| Candidate {
                    label: format!("/{}", c.name),
                    detail: c.about.to_owned(),
                    insert: format!("/{} ", c.name),
                    runs: !c.arg.starts_with('<'),
                })
                .chain(
                    own.iter() // Ours win a clash; a leading underscore marks internal ones.
                        .filter(|c| {
                            !c.id.starts_with('_') && crate::action::command(&c.id).is_none()
                        })
                        .map(|c| Candidate {
                            label: format!("/{}", c.id),
                            detail: if c.description.is_empty() {
                                label.to_owned()
                            } else {
                                format!("{label}: {}", c.description)
                            },
                            insert: format!("/{} ", c.id),
                            runs: false,
                        }),
                )
                .collect()
        } else {
            if opening {
                self.want_files();
            }
            let files = self.files.get(&self.cur().session.cfg.cwd);
            files
                .into_iter()
                .flatten()
                .map(|f| Candidate {
                    label: f.clone(),
                    detail: String::new(),
                    insert: format!("{} ", paste::mention(f.as_ref(), "".as_ref())),
                    runs: false,
                })
                .collect()
        };
        let popup = Complete::new(&token, candidates);
        self.tab().complete = (!popup.is_empty()).then_some(popup);
    }

    fn complete_key(&mut self, key: KeyEvent) -> bool {
        let tab = self.tab();
        let Some(popup) = &mut tab.complete else {
            return false;
        };
        match key.code {
            KeyCode::Up if key.modifiers.is_empty() => popup.move_sel(-1),
            KeyCode::Down if key.modifiers.is_empty() => popup.move_sel(1),
            KeyCode::PageUp => popup.page(-1),
            KeyCode::PageDown => popup.page(1),
            KeyCode::Tab | KeyCode::Enter if key.modifiers.is_empty() => {
                self.accept(key.code == KeyCode::Enter)
            }
            _ => return false,
        }
        true
    }

    /// Take the selected candidate; `run` also starts a command that needs
    /// nothing more.
    fn accept(&mut self, run: bool) {
        let tab = self.tab();
        let (Some(popup), Some(token)) = (tab.complete.take(), tab.composer.token()) else {
            return;
        };
        let Some(c) = popup.selected().cloned() else {
            return;
        };
        tab.composer.replace_token(&token, &c.insert);
        if run && token.kind == '/' && (c.runs || token.text == c.label.trim_start_matches('/')) {
            self.send();
        }
    }

    // ---- on top --------------------------------------------------------------------

    pub fn open_menu(&mut self, i: usize) {
        self.modal = Some(Modal::Menu(Menu::new(Bar::for_width(self.width()), i)));
    }

    /// The width of the last frame.
    pub fn width(&self) -> u16 {
        self.hits.iter().map(|(r, _)| r.right()).max().unwrap_or(80)
    }

    fn modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let keep = match &mut modal {
            Modal::Menu(menu) => match menu.key(key) {
                DropKey::Run(action) => return self.act(action, ""),
                DropKey::Close => false,
                _ => true,
            },
            Modal::Info(info) => {
                match key.code {
                    KeyCode::Up => info.scroll_by(-1),
                    KeyCode::Down => info.scroll_by(1),
                    KeyCode::PageUp => info.page(-1),
                    KeyCode::PageDown | KeyCode::Char(' ') => info.page(1),
                    KeyCode::Home => info.scroll_by(isize::MIN / 2),
                    KeyCode::End => info.scroll_by(isize::MAX / 2),
                    _ => {}
                }
                matches!(
                    key.code,
                    KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                        | KeyCode::Char(' ')
                        | KeyCode::Home
                        | KeyCode::End
                )
            }
            Modal::Pick(picker, what) => {
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        if let Some(item) = picker.selected_item() {
                            let (value, what) = (item.value.clone(), what.clone());
                            return self.picked(what, value);
                        }
                    }
                    KeyCode::Up => picker.move_sel(-1),
                    KeyCode::Down | KeyCode::Tab => picker.move_sel(1),
                    KeyCode::PageUp => picker.page(-1),
                    KeyCode::PageDown => picker.page(1),
                    KeyCode::Left => picker.move_cursor(-1),
                    KeyCode::Right => picker.move_cursor(1),
                    KeyCode::Home => picker.cursor_home(),
                    KeyCode::End => picker.cursor_end(),
                    KeyCode::Backspace => picker.backspace(),
                    KeyCode::Delete => picker.delete(),
                    KeyCode::Char(c) if !ctrl => picker.type_str(&c.to_string()),
                    _ => {}
                }
                key.code != KeyCode::Esc
            }
            Modal::Board(board) => {
                let n = self.tabs.len();
                let at = board.selected.min(n - 1);
                match key.code {
                    KeyCode::Left => board.move_sel(-1, 0, n),
                    KeyCode::Right => board.move_sel(1, 0, n),
                    KeyCode::Up => board.move_sel(0, -1, n),
                    KeyCode::Down => board.move_sel(0, 1, n),
                    KeyCode::Enter => return self.go_anyway(at),
                    KeyCode::Char('y') => self.decide(at, Decision::Allow),
                    KeyCode::Char('n') => self.decide(at, Decision::Deny),
                    KeyCode::Char('s') => self.stop(at),
                    KeyCode::Char('t') if ctrl => return self.act(Action::NewTab, ""),
                    _ => {}
                }
                key.code != KeyCode::Esc && !(ctrl && key.code == KeyCode::Char('b'))
            }
            Modal::Line(line, what) => match (key.code, *what) {
                (KeyCode::Esc, LineFor::Rename(_)) => false,
                (KeyCode::Esc, LineFor::Find { .. }) => {
                    let tab = self.tab();
                    tab.transcript.find(&tab.session, "", 1);
                    false
                }
                (KeyCode::Enter, LineFor::Rename(id)) => {
                    if let Some(i) = self.index_of(id) {
                        let name = line.text().trim().replace('\n', " ");
                        self.tabs[i].name = (!name.is_empty()).then_some(name);
                    }
                    false
                }
                (code, LineFor::Find { .. })
                    if matches!(code, KeyCode::Enter | KeyCode::Up | KeyCode::Down)
                        || (ctrl && code == KeyCode::Char('f')) =>
                {
                    let on = code == KeyCode::Down || key.modifiers.contains(KeyModifiers::SHIFT);
                    self.modal = Some(modal);
                    return self.find(if on { 1 } else { -1 });
                }
                (_, what) => {
                    let before = line.text().to_owned();
                    line.key(key);
                    let changed = line.text() != before;
                    self.modal = Some(modal);
                    if changed && matches!(what, LineFor::Find { .. }) {
                        self.find(-1);
                    }
                    return;
                }
            },
        };
        if keep {
            self.modal = Some(modal);
        } else {
            self.context = Context::default();
        }
    }

    fn go_anyway(&mut self, i: usize) {
        self.modal = None;
        self.go(i);
    }

    fn stop(&mut self, i: usize) {
        self.context.tab = Some(self.tabs[i].id);
        self.act(Action::Stop, "");
    }

    /// Answer an agent's approval without going there.
    fn decide(&mut self, i: usize, decision: Decision) {
        match self.tabs[i]
            .session
            .requests
            .front()
            .map(|r| Ask::option_for(r, decision))
        {
            Some(Some(reply)) => self.reply(i, reply),
            // A question, or an approval with other choices: it needs reading.
            Some(None) => self.go_anyway(i),
            None => {}
        }
    }

    // ---- paste ---------------------------------------------------------------------

    pub fn on_paste(&mut self, text: &str) {
        if let Some(Modal::Pick(p, _)) = &mut self.modal {
            return p.type_str(text);
        }
        if let Some(Modal::Line(line, _)) = &mut self.modal {
            line.insert_str(&text.replace(['\r', '\n'], " "));
            return self.find(-1);
        }
        // Terminals send an empty paste when the clipboard holds a picture.
        if text.is_empty() {
            let (id, store) = (self.cur().id, self.store.clone());
            return self.jobs.spawn(move || save_clipboard_image(id, &store));
        }
        let (home, cwd) = (self.home.clone(), self.cur().session.cfg.cwd.clone());
        let tab = self.tab();
        if tab.focus == Focus::Ask
            && let (Some(ask), Some(req)) = (&mut tab.ask, tab.session.requests.front())
            && matches!(req, Request::Question { .. })
        {
            return ask.paste(req, text);
        }
        match paste::read(text, &cwd, &home) {
            Pasted::Text(t) => self.insert(&t),
            Pasted::Long => {
                let saved = self.store.ensure_dir(StoreDir::Scratch).and_then(|d| {
                    let path = d.join(format!("pasted-{}.txt", crate::app::now()));
                    std::fs::write(&path, text).map(|()| path)
                });
                match saved {
                    Ok(path) => {
                        self.insert(&format!("{} ", paste::mention(&path, &cwd)));
                        self.say(format!(
                            "{} pasted as a file.",
                            crate::text::plural(text.lines().count(), "line")
                        ));
                    }
                    Err(e) => self.fail(format!("Couldn't keep the pasted text: {e}")),
                }
            }
        }
        self.complete(false);
    }

    // ---- mouse ---------------------------------------------------------------------

    /// Returns whether anything on screen changed.
    pub fn on_mouse(&mut self, ev: MouseEvent) -> bool {
        let pos = Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::Moved => return self.moved(pos),
            MouseEventKind::ScrollUp => self.wheel(pos, -1),
            MouseEventKind::ScrollDown => self.wheel(pos, 1),
            MouseEventKind::Down(button) => {
                if self.modal.is_some() {
                    self.modal_click(pos, button);
                } else {
                    match button {
                        MouseButton::Left => self.click(pos),
                        MouseButton::Right => self.open_context(pos),
                        MouseButton::Middle => {
                            if let Some(i) = self.tab_at(pos) {
                                self.context.tab = Some(self.tabs[i].id);
                                self.act(Action::CloseTab, "");
                            }
                        }
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => self.dragged(pos),
            MouseEventKind::Up(MouseButton::Left) => self.released(pos),
            _ => return false,
        }
        true
    }

    fn moved(&mut self, pos: Position) -> bool {
        if let Some(Modal::Menu(menu)) = &mut self.modal {
            menu.hover(pos);
            return true;
        }
        if self.modal.is_some() {
            return false;
        }
        let over = self.hit(pos).cloned();
        std::mem::replace(&mut self.hover, over.clone()) != over
    }

    fn wheel(&mut self, pos: Position, dir: isize) {
        match &mut self.modal {
            Some(Modal::Menu(m)) => return m.last().wheel(dir),
            Some(Modal::Info(i)) => return i.scroll_by(dir * WHEEL),
            Some(Modal::Pick(p, _)) => return p.move_sel(dir),
            Some(Modal::Board(b)) => return b.move_sel(0, dir, self.tabs.len()),
            Some(Modal::Line(..)) | None => {}
        }
        match self.hit(pos).cloned() {
            Some(Target::Panel) => {
                if let Some(p) = &mut self.tab().panel {
                    p.scroll_by(dir * WHEEL);
                }
            }
            Some(Target::Rail) => self.rail.scroll_by(dir * WHEEL),
            _ => self.tab().transcript.scroll_by(dir * WHEEL),
        }
    }

    fn modal_click(&mut self, pos: Position, button: MouseButton) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        match &mut modal {
            Modal::Menu(menu) => match menu.entry_at(pos) {
                Some((level, item)) => match menu.activate(level, item) {
                    Some(action) => self.act(action, ""),
                    None => self.modal = Some(modal),
                },
                // Another title on the bar, or somewhere else: this one closes.
                None => {
                    self.context = Context::default();
                    match self.hit(pos).cloned() {
                        Some(Target::Menu(i)) if i != menu.menu => self.open_menu(i),
                        Some(Target::Menu(_)) => {}
                        _ if button == MouseButton::Right => self.open_context(pos),
                        _ => {}
                    }
                }
            },
            Modal::Pick(picker, what) => {
                if let Some(i) = picker.item_at(pos) {
                    picker.select(i);
                    if let Some(item) = picker.selected_item() {
                        let (value, what) = (item.value.clone(), what.clone());
                        self.picked(what, value);
                    }
                } else if picker.contains(pos) {
                    self.modal = Some(modal);
                }
            }
            Modal::Info(info) => {
                if info.contains(pos) {
                    self.modal = Some(modal);
                }
            }
            Modal::Board(board) => match board.hit(pos) {
                Some(BoardHit::Open(i)) => self.go_anyway(i),
                Some(BoardHit::Allow(i)) => {
                    self.modal = Some(modal);
                    self.decide(i, Decision::Allow);
                }
                Some(BoardHit::Deny(i)) => {
                    self.modal = Some(modal);
                    self.decide(i, Decision::Deny);
                }
                Some(BoardHit::Stop(i)) => {
                    self.modal = Some(modal);
                    self.stop(i);
                }
                None => self.modal = Some(modal),
            },
            // The click goes to what is behind it; the mark stays.
            Modal::Line(..) if button == MouseButton::Left => self.click(pos),
            Modal::Line(..) => {}
        }
    }

    /// The tab under the pointer, in the rail or the tab strip.
    fn tab_at(&self, pos: Position) -> Option<usize> {
        match self.hit(pos)? {
            Target::Tab(i) | Target::CloseTab(i) => Some(*i),
            Target::Rail => match self.rail.hit(pos)? {
                RailHit::Open(i) | RailHit::Close(i) | RailHit::Allow(i) | RailHit::Deny(i) => {
                    Some(i)
                }
                RailHit::New => None,
            },
            _ => None,
        }
    }

    fn click(&mut self, pos: Position) {
        let i = self.active;
        match self.hit(pos).cloned() {
            None => {}
            Some(Target::Act(action)) => self.act(action, ""),
            Some(Target::Menu(m)) => self.open_menu(m),
            Some(Target::Tab(t)) => self.go(t),
            Some(Target::CloseTab(t)) => {
                self.context.tab = Some(self.tabs[t].id);
                self.act(Action::CloseTab, "");
            }
            Some(Target::Rail) => match self.rail.hit(pos) {
                Some(RailHit::Open(t)) => self.go(t),
                Some(RailHit::Close(t)) => {
                    self.context.tab = Some(self.tabs[t].id);
                    self.act(Action::CloseTab, "");
                }
                Some(RailHit::Allow(t)) => self.decide(t, Decision::Allow),
                Some(RailHit::Deny(t)) => self.decide(t, Decision::Deny),
                Some(RailHit::New) => self.act(Action::NewTab, ""),
                None => {}
            },
            Some(Target::Transcript) => {
                let t = &mut self.tab().transcript;
                if !t.click_sticky(pos) {
                    t.select_from(pos);
                    self.drag = Drag::Transcript { moved: false };
                }
            }
            Some(Target::Panel) => {
                let hit = self.tab().panel.as_mut().and_then(|p| p.click(pos));
                if let Some(hit) = hit {
                    self.follow(hit, None);
                }
            }
            Some(Target::Divider) => self.drag = Drag::Divider,
            Some(Target::Composer) => {
                self.tab().focus = Focus::Composer;
                self.place_cursor(pos, false);
                self.drag = Drag::Composer;
            }
            Some(Target::Choice(choice)) => {
                let tab = &mut self.tabs[i];
                tab.focus = Focus::Ask;
                if let (Some(ask), Some(req)) = (&mut tab.ask, tab.session.requests.front())
                    && let Some(reply) = ask.choose(req, choice)
                {
                    self.reply(i, reply);
                }
            }
            Some(Target::Ask) => self.tab().focus = Focus::Ask,
            Some(Target::SendQueued(q)) => {
                if let Err(e) = self.tab().session.send_queued_now(q) {
                    self.fail(e.to_string());
                }
            }
            Some(Target::DropQueued(q)) => drop(self.tab().session.queue.remove(q)),
            Some(Target::Recent(r)) => {
                if let Some(s) = self.recent.get(r).cloned() {
                    self.resume(s);
                }
            }
            Some(Target::Toggle(kind)) => self.toggle_harness(kind),
            Some(Target::Isolate) => self.act(Action::Worktree, ""),
            Some(Target::Todos) => self.todos_open ^= true,
            Some(Target::ToEnd) => self.tab().transcript.to_end(),
        }
    }

    fn place_cursor(&mut self, pos: Position, select: bool) {
        let Some((area, _)) = self
            .hits
            .iter()
            .find(|(_, t)| *t == Target::Composer)
            .cloned()
        else {
            return;
        };
        let c = &mut self.tab().composer;
        if let Some(at) = c.char_at(area, pos) {
            c.set_cursor(at, select);
        }
    }

    fn dragged(&mut self, pos: Position) {
        match self.drag {
            Drag::None => {}
            Drag::Transcript { .. } => {
                self.tab().transcript.select_to(pos);
                self.drag = Drag::Transcript { moved: true };
            }
            Drag::Composer => self.place_cursor(pos, true),
            Drag::Divider => {
                let bounds = |t: Target| self.hits.iter().find(|(_, h)| *h == t).map(|(r, _)| *r);
                if let (Some(left), Some(right)) =
                    (bounds(Target::Transcript), bounds(Target::Panel))
                {
                    let (x0, x1) = (left.x, right.right());
                    let share =
                        u32::from(x1.saturating_sub(pos.x)) * 100 / u32::from((x1 - x0).max(1));
                    self.panel_share = (share as u16).clamp(20, 75);
                }
            }
        }
    }

    fn released(&mut self, pos: Position) {
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Transcript { moved: true } => {
                if let Some(t) = self.cur().transcript.selected_text() {
                    self.copy(&t);
                }
            }
            Drag::Transcript { moved: false } => {
                let tab = self.tab();
                tab.transcript.clear_selection();
                if let Some((entry, Some(hit))) =
                    tab.transcript.at(pos).map(|(e, h)| (e, h.cloned()))
                {
                    self.follow(hit, Some(entry));
                }
            }
            _ => {}
        }
    }

    fn follow(&mut self, hit: Hit, entry: Option<usize>) {
        match (hit, entry) {
            (Hit::Fold, Some(e)) => {
                self.tab().transcript.hold_place();
                self.toggle(e);
            }
            (Hit::Group, Some(e)) => self.tab().transcript.toggle_group(e),
            (Hit::Fold | Hit::Group, None) => {}
            (Hit::Copy(text), _) => self.copy(&text),
            (Hit::File(path, line), _) => self.view_file(path, line),
        }
    }

    fn open_context(&mut self, pos: Position) {
        let mut facts = Facts::default();
        let mut context = Context::default();
        let spot = match self.hit(pos).cloned() {
            Some(Target::Tab(_) | Target::CloseTab(_) | Target::Rail) => {
                let Some(i) = self.tab_at(pos) else {
                    return;
                };
                context.tab = Some(self.tabs[i].id);
                facts.session = !self.tabs[i].is_blank();
                Spot::Tab
            }
            Some(Target::Transcript) => {
                let tab = self.cur();
                facts.selection = tab.transcript.selected_text().is_some();
                let Some((entry, hit)) = tab.transcript.at(pos) else {
                    return;
                };
                context.entry = Some(entry);
                if let Some(Hit::File(path, line)) = hit {
                    context.file = Some((path.clone(), *line));
                }
                match &tab.session.entries[entry].item {
                    Item::Tool(t) => {
                        if context.file.is_none()
                            && let Some(
                                ec_harness::ToolInput::Path(_) | ec_harness::ToolInput::Changes(_),
                            ) = &t.input
                        {
                            context.file =
                                Some((crate::session::input_text(t.input.as_ref()).into(), None));
                        }
                        facts.file = context.file.is_some();
                        Spot::Tool
                    }
                    _ => Spot::Message,
                }
            }
            Some(Target::Panel | Target::Divider) => {
                if let Some(p) = &self.cur().panel {
                    context.file = match &p.view {
                        View::File { path, line } => Some((path.clone(), *line)),
                        _ => p.file_at(pos).map(|f| (f, None)),
                    };
                }
                facts.file = context.file.is_some();
                Spot::Panel
            }
            Some(Target::Composer) => Spot::Composer,
            Some(Target::Act(_) | Target::Toggle(_) | Target::Isolate) => {
                facts.session = !self.cur().is_blank();
                Spot::Status
            }
            _ => return,
        };
        self.context = context;
        self.modal = Some(Modal::Menu(Menu::at(menu_for(spot, &facts), pos)));
    }
}
