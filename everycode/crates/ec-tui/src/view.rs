//! Drawing. Every clickable area is noted in `App::hits` as it is drawn, so
//! what is seen and what can be clicked never differ.

use crate::action::{Action, keys_for};
use crate::app::{App, LineFor, Modal, Target, Tone, now};
use crate::banner::banner_lines;
use crate::board::Card;
use crate::composer::ComposerLook;
use crate::input::HOME_KEYS;
use crate::menubar::Bar;
use crate::session::{Attention, Phase, Queue, Request, Session};
use crate::tab::{Focus, Stage};
use crate::text::{Row, ago, clip, count, duration, short_path, width};
use crate::theme::Theme;
use crate::transcript::{Look, SPINNER};
use ec_harness::TodoStatus;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use std::time::Instant;

/// Text is hard to read in longer lines.
const READING: u16 = 116;
const HOME: u16 = 84;
const RAIL: u16 = 30;
/// Room the conversation needs before anything may stand beside it.
const CHAT_MIN: u16 = 56;

/// Cut `h` rows off the bottom of `area`.
fn cut_bottom(area: &mut Rect, h: u16) -> Rect {
    let h = h.min(area.height);
    area.height -= h;
    Rect {
        y: area.bottom(),
        height: h,
        ..*area
    }
}

fn cut_top(area: &mut Rect, h: u16) -> Rect {
    let h = h.min(area.height);
    let top = Rect { height: h, ..*area };
    area.y += h;
    area.height -= h;
    top
}

fn centered(area: Rect, max: u16) -> Rect {
    let w = area.width.min(max);
    Rect {
        x: area.x + (area.width - w) / 2,
        width: w,
        ..area
    }
}

/// Things laid out left to right on one row, some of them clickable.
struct Strip<'a> {
    app: &'a mut App,
    area: Rect,
    x: u16,
}

impl<'a> Strip<'a> {
    fn new(app: &'a mut App, area: Rect) -> Self {
        Self {
            app,
            area,
            x: area.x,
        }
    }

    fn room(&self) -> u16 {
        self.area.right().saturating_sub(self.x)
    }

    fn put(&mut self, f: &mut Frame, text: &str, style: Style, target: Option<Target>) {
        let w = (width(text) as u16).min(self.room());
        if w == 0 || self.area.height == 0 {
            return;
        }
        let rect = Rect {
            x: self.x,
            y: self.area.y,
            width: w,
            height: 1,
        };
        let hot = target.is_some() && self.app.hover == target;
        let style = if hot {
            style.bg(self.app.theme.c(self.app.theme.bg_sel))
        } else {
            style
        };
        f.render_widget(Span::styled(text.to_owned(), style), rect);
        if let Some(t) = target {
            self.app.hits.push((rect, t));
        }
        self.x += w;
    }
}

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let theme = self.theme;
        let full = f.area();
        self.hits.clear();
        f.render_widget(
            Block::new().style(Style::new().bg(theme.c(theme.bg)).fg(theme.c(theme.fg))),
            full,
        );
        if full.width < 24 || full.height < 8 {
            f.render_widget(Paragraph::new("Too small. Make the window larger."), full);
            return;
        }
        let mut area = full;
        let bar = cut_top(&mut area, 1);
        self.menu_bar(f, bar);

        if matches!(self.modal, Some(Modal::Board(_))) {
            let (cards, frame) = (self.cards(), self.frame());
            if let Some(Modal::Board(board)) = &mut self.modal {
                board.render(f, area, &cards, frame, &theme);
            }
        } else {
            if self.tabs.len() > 1 {
                if self.show_rail && area.width >= RAIL + CHAT_MIN + 10 {
                    let rail = Rect {
                        width: RAIL,
                        ..area
                    };
                    area.x += RAIL;
                    area.width -= RAIL;
                    let cards = self.cards();
                    let (active, frame) = (self.active, self.frame());
                    self.rail.render(f, rail, &cards, active, frame, &theme);
                    self.hits.push((rail, Target::Rail));
                } else {
                    let strip = cut_top(&mut area, 1);
                    self.tab_strip(f, strip);
                }
            }
            self.body(f, area);
        }
        self.draw_toast(f, full);
        match &mut self.modal {
            Some(Modal::Menu(m)) => {
                let x = m.bar.titles(0).get(m.menu).map_or(0, |t| t.0);
                m.render(f, &theme, x);
            }
            Some(Modal::Pick(p, _)) => p.render(f, full, &theme),
            Some(Modal::Info(i)) => i.render(f, full, &theme),
            Some(Modal::Line(line, what)) => {
                let title = match what {
                    LineFor::Rename(_) => " Name · enter keep · esc close ",
                    LineFor::Find { missed: false } => " Find · enter older · ↓ newer · esc close ",
                    LineFor::Find { missed: true } => " Not in this conversation ",
                };
                let w = 48.min(full.width);
                let rect = Rect::new(full.right() - w, full.y + 1, w, 3).intersection(full);
                f.render_widget(Clear, rect);
                let look = ComposerLook {
                    title,
                    placeholder: "",
                    focused: true,
                    accent: theme.purple(),
                };
                line.render(f, rect, &theme, &look);
            }
            Some(Modal::Board(_)) | None => {}
        }
    }

    fn menu_bar(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        f.render_widget(Block::new().style(theme.surface()), area);
        let open = match &self.modal {
            Some(Modal::Menu(m)) => Some(m.menu),
            _ => None,
        };
        let bar = Bar::for_width(area.width);
        for (x0, x1, i) in bar.titles(0) {
            let rect = Rect {
                x: x0,
                y: area.y,
                width: x1 - x0,
                height: 1,
            }
            .intersection(area);
            let on = open == Some(i) || self.hover == Some(Target::Menu(i));
            let style = if on {
                theme.fg().bg(theme.c(theme.bg_sel))
            } else {
                theme.muted()
            };
            f.render_widget(
                Paragraph::new(format!("  {}", bar.menus()[i].0)).style(style),
                rect,
            );
            self.hits.push((rect, Target::Menu(i)));
        }
        let tab = self.cur();
        let cwd = &tab.session.cfg.cwd;
        let place = short_path(&cwd.display().to_string(), "/-".as_ref(), &self.home);
        let branch = self
            .branches
            .get(cwd)
            .cloned()
            .flatten()
            .map_or(String::new(), |b| format!("  {b}"));
        let room = usize::from(area.width.saturating_sub(bar.width() + 2));
        let (place, branch) = (clip(&place, room.saturating_sub(width(&branch))), branch);
        let w = (width(&place) + width(&branch) + 1) as u16;
        if usize::from(w) <= room + 1 {
            let rect = Rect {
                x: area.right() - w,
                width: w,
                ..area
            };
            f.render_widget(
                Line::from(vec![
                    Span::styled(place, theme.dim()),
                    Span::styled(branch, theme.muted()),
                ]),
                rect,
            );
        }
    }

    fn tab_strip(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let n = self.tabs.len();
        let each = ((area.width.saturating_sub(4)) / n as u16).clamp(8, 28);
        // Keep the open tab in sight.
        let fit = usize::from(area.width.saturating_sub(4) / each).max(1);
        let first = self.active.saturating_sub(fit - 1);
        let (active, frame) = (self.active, self.frame());
        let labels: Vec<(usize, &str, Style, String)> = (first..n.min(first + fit))
            .map(|i| {
                let (glyph, style) = glyph(self.tabs[i].session.attention(), frame, &theme);
                (
                    i,
                    glyph,
                    style,
                    clip(&self.tabs[i].title(), usize::from(each) - 6),
                )
            })
            .collect();
        let mut strip = Strip::new(self, area);
        for (i, glyph, mark, title) in labels {
            let bg = Style::new().bg(theme.c(if i == active {
                theme.bg_sel
            } else {
                theme.bg_surface
            }));
            let text = if i == active {
                theme.fg()
            } else {
                theme.muted()
            };
            let pad = usize::from(each).saturating_sub(6 + width(&title));
            strip.put(
                f,
                &format!(" {glyph} "),
                mark.patch(bg),
                Some(Target::Tab(i)),
            );
            strip.put(
                f,
                &format!("{title}{}", " ".repeat(pad)),
                text.patch(bg),
                Some(Target::Tab(i)),
            );
            strip.put(f, " × ", theme.dim().patch(bg), Some(Target::CloseTab(i)));
        }
        strip.put(f, " + ", theme.muted(), Some(Target::Act(Action::NewTab)));
    }

    fn body(&mut self, f: &mut Frame, mut area: Rect) {
        let theme = self.theme;
        if self.cur().panel.is_some() {
            let mut pane = area;
            if area.width >= CHAT_MIN + 32 {
                let w = (u32::from(area.width) * u32::from(self.panel_share) / 100) as u16;
                let w = w.clamp(30, area.width - CHAT_MIN + 8);
                area.width -= w;
                pane = Rect {
                    x: area.right(),
                    width: w,
                    ..area
                };
                let line = Rect { width: 1, ..pane };
                let hot = self.hover == Some(Target::Divider);
                let style = if hot { theme.purple() } else { theme.border() };
                f.render_widget(
                    Paragraph::new("│\n".repeat(line.height.into())).style(style),
                    line,
                );
                pane.x += 1;
                pane.width -= 1;
                self.hits.push((pane, Target::Panel));
                self.hits.push((line, Target::Divider));
            } else {
                self.hits.push((pane, Target::Panel));
            }
            let frame = self.frame();
            let (home, tab) = (&self.home, &mut self.tabs[self.active]);
            let look = Look {
                theme: &theme,
                cwd: &tab.session.cfg.cwd,
                home,
                frame,
            };
            if let Some(panel) = &mut tab.panel {
                panel.render(f, pane, &look);
            }
            let close = Rect {
                x: pane.right().saturating_sub(3),
                y: pane.y,
                width: 3,
                height: 1,
            };
            Strip::new(self, close).put(
                f,
                " × ",
                theme.muted(),
                Some(Target::Act(Action::ClosePanel)),
            );
            if pane.x == area.x {
                return;
            }
        }
        if self.cur().is_blank() {
            self.start_screen(f, area);
        } else {
            self.conversation(f, area);
        }
    }

    // ---- the start screen ------------------------------------------------------------

    fn start_screen(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let mut col = centered(area, HOME);
        col.x += 1;
        col.width = col.width.saturating_sub(2);
        let banner = banner_lines(col.width, "", "", &theme);
        let recent = self
            .recent
            .len()
            .min(usize::from(area.height.saturating_sub(18))) as u16;
        let input = self.cur().composer.height_for(col.width);
        let need = banner.len() as u16 + 2 + input + 4 + if recent > 0 { recent + 2 } else { 0 };
        let roomy = area.height > need;
        col.y += area.height.saturating_sub(need) / 3;
        col.height = area.bottom() - col.y;

        if roomy {
            let art = cut_top(&mut col, banner.len() as u16 + 1);
            f.render_widget(Paragraph::new(banner).centered(), art);
        }
        self.draw_composer(f, cut_top(&mut col, input));
        self.chips(f, cut_top(&mut col, 1));
        cut_top(&mut col, 1);
        self.launcher(f, cut_top(&mut col, 1));
        cut_top(&mut col, 1);
        if recent > 0 {
            let head = cut_top(&mut col, 1);
            let mut strip = Strip::new(self, head);
            strip.put(f, " Recent here", theme.muted(), None);
            strip.put(
                f,
                &format!("   all: {}", keys_for(Action::Sessions)),
                theme.dim(),
                Some(Target::Act(Action::Sessions)),
            );
            for i in 0..usize::from(recent) {
                let row = cut_top(&mut col, 1);
                let s = &self.recent[i];
                let age = s.updated.map_or(String::new(), |u| ago(u, now()));
                let meta = format!("{} {age:>4} ", s.harness.label());
                let title = clip(
                    &s.title,
                    usize::from(row.width).saturating_sub(width(&meta) + 4),
                );
                let gap = usize::from(row.width).saturating_sub(width(&title) + width(&meta) + 3);
                let hot = self.hover == Some(Target::Recent(i));
                let bg = if hot {
                    Style::new().bg(theme.c(theme.bg_sel))
                } else {
                    Style::new()
                };
                f.render_widget(
                    Line::from(vec![
                        Span::styled(
                            format!(" · {title}{}", " ".repeat(gap)),
                            theme.fg().patch(bg),
                        ),
                        Span::styled(meta, theme.dim().patch(bg)),
                    ]),
                    row,
                );
                self.hits.push((row, Target::Recent(i)));
            }
        }
        self.draw_popup(f);
    }

    /// Who gets the first prompt: one harness, or several side by side.
    fn launcher(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let tab = self.cur();
        let (lead, also) = (tab.session.cfg.kind, tab.also.clone());
        let isolate = tab.isolate || !also.is_empty();
        let installed = self.installed.clone();
        // The keys are the first to go when there is little room.
        let roomy = area.width >= 82;
        let mut strip = Strip::new(self, area);
        strip.put(f, if roomy { " Send to " } else { "" }, theme.dim(), None);
        for (key, kind) in HOME_KEYS {
            let on = *kind == lead || also.contains(kind);
            let here = installed.as_ref().is_none_or(|i| i.contains(kind));
            let style = match (on, here) {
                (true, _) => theme.fg().add_modifier(Modifier::BOLD),
                (false, true) => theme.muted(),
                (false, false) => theme.dim().add_modifier(Modifier::CROSSED_OUT),
            };
            let label = kind.label().split(' ').next().unwrap_or_default();
            let mark = if on { "◉" } else { "○" };
            let mark_style = if on { theme.purple() } else { theme.dim() };
            strip.put(
                f,
                &format!(" {mark} "),
                mark_style,
                Some(Target::Toggle(*kind)),
            );
            strip.put(f, label, style, Some(Target::Toggle(*kind)));
            strip.put(
                f,
                &if roomy {
                    format!(" F{key} ")
                } else {
                    String::new()
                },
                theme.dim(),
                Some(Target::Toggle(*kind)),
            );
        }
        let mark = if isolate { " ☑ " } else { " ☐ " };
        strip.put(
            f,
            mark,
            if isolate { theme.purple() } else { theme.dim() },
            Some(Target::Isolate),
        );
        strip.put(
            f,
            "worktree",
            if isolate { theme.fg() } else { theme.muted() },
            Some(Target::Isolate),
        );
        if roomy {
            strip.put(f, " F6", theme.dim(), Some(Target::Isolate));
        }
    }

    // ---- a conversation ----------------------------------------------------------------

    fn conversation(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let frame = self.frame();
        let mut col = centered(area, READING);
        col.x += 1;
        col.width = col.width.saturating_sub(2);

        let chips = cut_bottom(&mut col, 1);
        let input = self
            .cur()
            .composer
            .height_for(col.width)
            .min((area.height / 2).max(3));
        let input = cut_bottom(&mut col, input);
        let status = cut_bottom(&mut col, 1);
        let waiting = self.cur().session.queue.len().min(4) as u16;
        let queue = cut_bottom(&mut col, waiting);
        let ask = self.ask_rows(col.width, col.height.saturating_sub(4).max(4), frame);
        let ask_area = cut_bottom(&mut col, ask.len() as u16);
        let todos = self.todo_rows(col.height);
        let todo_area = cut_bottom(&mut col, todos.len() as u16);
        if ask.len() + todos.len() > 0 && col.height > 8 {
            cut_bottom(&mut col, 1);
        }

        {
            let (home, tab) = (&self.home, &mut self.tabs[self.active]);
            let look = Look {
                theme: &theme,
                cwd: &tab.session.cfg.cwd,
                home,
                frame,
            };
            tab.transcript
                .render(f.buffer_mut(), col, &tab.session, &look);
        }
        self.hits.push((col, Target::Transcript));
        if !self.cur().transcript.following() && col.height > 3 {
            let label = " ↓ latest ";
            let w = width(label) as u16;
            let pill = Rect {
                x: col.x + col.width.saturating_sub(w) / 2,
                y: col.bottom() - 1,
                width: w,
                height: 1,
            };
            let style = theme.fg().bg(theme.c(theme.bg_popup));
            Strip::new(self, pill).put(f, label, style, Some(Target::ToEnd));
        }
        for (i, line) in todos.into_iter().enumerate() {
            f.render_widget(
                line,
                Rect {
                    y: todo_area.y + i as u16,
                    height: 1,
                    ..todo_area
                },
            );
        }
        self.hits.push((todo_area, Target::Todos));
        self.draw_ask(f, ask_area, ask);
        self.draw_queue(f, queue);
        self.status_line(f, status);
        self.draw_composer(f, input);
        self.chips(f, chips);
        self.draw_popup(f);
    }

    fn ask_rows(&self, w: u16, max: u16, frame: usize) -> Vec<(Row, Option<usize>)> {
        let tab = self.cur();
        let (Some(ask), Some(req)) = (&tab.ask, tab.session.requests.front()) else {
            return Vec::new();
        };
        let look = Look {
            theme: &self.theme,
            cwd: &tab.session.cfg.cwd,
            home: &self.home,
            frame,
        };
        let more = tab.session.requests.len() - 1;
        ask.rows(
            req,
            more,
            usize::from(w.saturating_sub(2)),
            max.into(),
            &look,
        )
    }

    fn draw_ask(&mut self, f: &mut Frame, area: Rect, rows: Vec<(Row, Option<usize>)>) {
        if rows.is_empty() {
            return;
        }
        let theme = self.theme;
        let on = self.cur().focus == Focus::Ask;
        self.hits.push((area, Target::Ask));
        f.render_widget(Block::new().style(theme.card()), area);
        for (i, (row, choice)) in rows.into_iter().enumerate().take(area.height.into()) {
            let y = area.y + i as u16;
            let edge = if on { theme.yellow() } else { theme.border() };
            f.render_widget(
                Span::styled("▌", edge),
                Rect {
                    x: area.x,
                    y,
                    width: 1,
                    height: 1,
                },
            );
            let at = Rect {
                x: area.x + 2,
                y,
                width: area.width.saturating_sub(2),
                height: 1,
            };
            f.render_widget(row.line, at);
            if let Some(c) = choice {
                self.hits.push((at, Target::Choice(c)));
            }
        }
    }

    fn todo_rows(&self, room: u16) -> Vec<Line<'static>> {
        let theme = &self.theme;
        let todos = &self.cur().session.todos;
        let done = todos
            .iter()
            .filter(|t| t.status == TodoStatus::Done)
            .count();
        if todos.is_empty() || done == todos.len() || room < 8 {
            return Vec::new();
        }
        let now = todos
            .iter()
            .find(|t| t.status == TodoStatus::Active)
            .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending));
        let mark = if self.todos_open { "▾" } else { "▸" };
        let mut rows = vec![Line::from(vec![
            Span::styled(
                format!("{mark} {done} of {} done", todos.len()),
                theme.muted(),
            ),
            Span::styled(
                now.filter(|_| !self.todos_open)
                    .map_or(String::new(), |t| format!("  {}", clip(&t.text, 70))),
                theme.dim(),
            ),
        ])];
        if self.todos_open {
            rows.extend(todos.iter().take(usize::from(room / 2)).map(|t| {
                let (glyph, style) = match t.status {
                    TodoStatus::Done => ("✓", theme.dim()),
                    TodoStatus::Active => ("▸", theme.fg()),
                    TodoStatus::Pending => ("·", theme.muted()),
                };
                Line::from(Span::styled(
                    format!("  {glyph} {}", clip(&t.text, 90)),
                    style,
                ))
            }));
        }
        rows
    }

    fn draw_queue(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let texts: Vec<String> = self
            .cur()
            .session
            .queue
            .iter()
            .take(area.height.into())
            .cloned()
            .collect();
        let left = self.cur().session.queue.len() - texts.len();
        for (i, text) in texts.into_iter().enumerate() {
            let row = Rect {
                y: area.y + i as u16,
                height: 1,
                ..area
            };
            let more = if left > 0 && i + 1 == usize::from(area.height) {
                format!(" (and {left} more)")
            } else {
                String::new()
            };
            let room = usize::from(row.width).saturating_sub(20 + width(&more));
            let mut strip = Strip::new(self, row);
            strip.put(f, " ⏎ ", theme.purple(), None);
            strip.put(
                f,
                &format!("{}{more}  ", clip(&text, room)),
                theme.muted(),
                None,
            );
            strip.put(f, " send now ", theme.dim(), Some(Target::SendQueued(i)));
            strip.put(f, " × ", theme.dim(), Some(Target::DropQueued(i)));
        }
    }

    /// The one line about what is going on, above the input.
    fn status_line(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let spin = SPINNER[self.frame() % SPINNER.len()];
        let tab = self.cur();
        let s = &tab.session;
        let (glyph, text, hint) = match (&tab.stage, s.phase) {
            (Stage::Worktree(_), _) => (spin, "Making a worktree".to_owned(), String::new()),
            (Stage::Loading, _) => (spin, "Reading the conversation".to_owned(), String::new()),
            (_, Phase::Stopping(_)) => (
                spin,
                "Stopping".to_owned(),
                "Esc again ends the process".into(),
            ),
            (_, Phase::Working(since)) => {
                let what = match (&s.retrying, s.requests.front()) {
                    (Some(r), _) => clip(r, 60),
                    (_, Some(Request::Approval(_))) => "Waiting for your approval".into(),
                    (_, Some(Request::Question { .. })) => "Waiting for your answer".into(),
                    _ => "Working".into(),
                };
                let hint = if s.requests.is_empty() {
                    "Esc stops"
                } else if tab.focus == Focus::Ask {
                    ""
                } else {
                    "Tab to answer · Esc stops"
                };
                (
                    spin,
                    format!("{what} {}", duration(Instant::now() - since)),
                    hint.into(),
                )
            }
            (_, Phase::Idle) if s.queue_state == Queue::Held && !s.queue.is_empty() => (
                "⏸",
                "Waiting messages are on hold".to_owned(),
                "Enter sends the next one".into(),
            ),
            (_, Phase::Idle) if s.seed.is_some() => (
                "⇢",
                "The summary goes along with your first message".to_owned(),
                "Enter just goes on".into(),
            ),
            _ => return,
        };
        let style = if s.retrying.is_some() || !s.requests.is_empty() {
            theme.yellow()
        } else {
            theme.muted()
        };
        let mut strip = Strip::new(self, area);
        strip.put(f, &format!(" {glyph} "), theme.purple(), None);
        strip.put(f, &text, style, None);
        strip.put(f, &format!("  {hint}"), theme.dim(), None);
    }

    fn draw_composer(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let tab = self.cur();
        let working = tab.session.working();
        let label = tab.session.cfg.kind.label();
        let placeholder = match (working, tab.is_blank(), tab.also.len()) {
            (true, ..) => "Enter lines up behind the running turn, Ctrl+S sends now".to_owned(),
            (_, true, n) if n > 0 => {
                format!("One task for {} agents, each in its own worktree", n + 1)
            }
            (_, true, _) => format!("What should {label} do?   / commands   @ files"),
            _ => format!("Message {label}"),
        };
        let look = ComposerLook {
            title: "",
            placeholder: &placeholder,
            focused: self.modal.is_none() && tab.focus == Focus::Composer,
            accent: if working {
                theme.muted()
            } else {
                theme.purple()
            },
        };
        tab.composer.render(f, area, &theme, &look);
        self.hits.push((area, Target::Composer));
    }

    fn draw_popup(&mut self, f: &mut Frame) {
        let Some((anchor, _)) = self
            .hits
            .iter()
            .find(|(_, t)| *t == Target::Composer)
            .cloned()
        else {
            return;
        };
        let theme = self.theme;
        if let Some(c) = &mut self.tab().complete {
            c.render(f, anchor, &theme);
        }
    }

    /// The settings of this session, each one a click away.
    fn chips(&mut self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let tab = self.cur();
        let s = &tab.session;
        let cat = self.catalog(self.active);
        let model = s.model().map(|id| {
            let label = cat
                .models
                .iter()
                .find(|m| m.id == id)
                .map_or(id, |m| m.label.as_str());
            clip(label, 28)
        });
        let mode = s.mode().map(|id| {
            cat.modes
                .iter()
                .find(|m| m.id == id)
                .map_or(id, |m| m.label.as_str())
                .to_owned()
        });
        let caps = s.capabilities();
        let effort = s.effort().map(str::to_owned);
        let worktree = tab.origin.is_some();
        let harness = s.cfg.kind.label();
        let right = usage_line(s);
        let warn = s.context_percent().is_some_and(|p| p >= 80);

        let room = area.width.saturating_sub(width(&right) as u16 + 1);
        let mut strip = Strip::new(
            self,
            Rect {
                width: room,
                ..area
            },
        );
        let or = |v: Option<String>, name: &str| v.unwrap_or_else(|| format!("default {name}"));
        strip.put(
            f,
            &format!(" {harness} "),
            theme.muted(),
            Some(Target::Act(Action::PickHarness)),
        );
        for (able, text, action) in [
            (caps.model, or(model, "model"), Action::PickModel),
            (caps.effort, or(effort, "effort"), Action::PickEffort),
            (caps.mode, or(mode, "mode"), Action::PickMode),
        ] {
            if able {
                strip.put(f, "·", theme.dim(), None);
                strip.put(
                    f,
                    &format!(" {text} "),
                    theme.muted(),
                    Some(Target::Act(action)),
                );
            }
        }
        if worktree {
            strip.put(f, "·", theme.dim(), None);
            strip.put(f, " worktree ", theme.cyan(), None);
            strip.put(f, " land ", theme.muted(), Some(Target::Act(Action::Land)));
        }
        let at = Rect {
            x: area.x + room,
            width: area.width - room,
            ..area
        };
        let style = if warn { theme.yellow() } else { theme.dim() };
        Strip::new(self, at).put(f, &right, style, Some(Target::Act(Action::Usage)));
    }

    fn draw_toast(&mut self, f: &mut Frame, full: Rect) {
        let Some(toast) = &self.toast else {
            return;
        };
        let theme = self.theme;
        let style = match toast.tone {
            Tone::Plain => theme.fg(),
            Tone::Bad => theme.red(),
        };
        let bg = Style::new().bg(theme.c(theme.bg_popup));
        let max = usize::from(full.width.saturating_sub(6).min(90));
        let edge = [Span::styled("▌ ", style.patch(bg))];
        let rows = crate::text::wrap_plain(
            &crate::text::sanitize(&toast.text),
            style.patch(bg),
            max,
            &edge,
            &edge,
        );
        let w = rows.iter().map(|r| r.line.width()).max().unwrap_or(0) + 1;
        for (i, row) in rows.into_iter().take(5).enumerate() {
            let at = Rect {
                x: full.right() - w as u16 - 1,
                // Over the folder in the menu bar, not over the conversation.
                y: full.y + i as u16,
                width: w as u16,
                height: 1,
            };
            if at.y < full.bottom() {
                f.render_widget(ratatui::widgets::Clear, at);
                f.render_widget(row.pad(w, bg).line, at);
            }
        }
    }

    /// Every session as the rail and the board show it.
    pub fn cards(&self) -> Vec<Card> {
        self.tabs
            .iter()
            .map(|t| {
                let s = &t.session;
                Card {
                    title: t.title(),
                    harness: s.cfg.kind.label().to_owned(),
                    place: t.folder(),
                    attention: if t.stage == Stage::Ready {
                        s.attention()
                    } else {
                        Attention::Working
                    },
                    activity: match &t.stage {
                        Stage::Worktree(_) => "Making a worktree".into(),
                        Stage::Loading => "Reading the conversation".into(),
                        Stage::Ready => s.activity(),
                    },
                    elapsed: match s.phase {
                        Phase::Working(since) | Phase::Stopping(since) => Some(since.elapsed()),
                        Phase::Idle => None,
                    },
                    usage: usage_line(s).trim().to_owned(),
                    queued: s.queue.len(),
                    asks: s.requests.front().map(Request::brief),
                    group: t.group.clone(),
                    pinned: t.pinned,
                    worktree: t.origin.is_some(),
                    changed: t.changed,
                }
            })
            .collect()
    }

    /// For the terminal's title bar.
    pub fn window_title(&self) -> String {
        let asks = self
            .tabs
            .iter()
            .filter(|t| t.session.attention() == Attention::NeedsYou)
            .count();
        let mark = if asks > 0 {
            format!("({asks}) ")
        } else {
            String::new()
        };
        format!("{mark}{} · everycode", clip(&self.cur().title(), 50))
    }
}

fn usage_line(s: &Session) -> String {
    let mut parts = Vec::new();
    if let Some(p) = s.context_percent() {
        parts.push(format!("context {p}%"));
    }
    match s.usage.cost_usd {
        Some(c) if c >= 0.005 => parts.push(format!("{}{c:.2}", '$')),
        _ if s.usage.output_tokens > 0 => {
            parts.push(format!(
                "{} tokens",
                count(s.usage.input_tokens + s.usage.output_tokens)
            ));
        }
        _ => {}
    }
    if let Some(w) = s
        .limits
        .iter()
        .filter(|w| w.used_percent >= 75.0)
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
    {
        parts.push(format!("{} limit {:.0}%", w.label, w.used_percent));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {} ", parts.join(" · "))
    }
}

fn glyph(a: Attention, frame: usize, theme: &Theme) -> (&'static str, Style) {
    match a {
        Attention::NeedsYou => ("◆", theme.yellow()),
        Attention::Working => (SPINNER[frame % SPINNER.len()], theme.purple()),
        Attention::Finished => ("✓", theme.green()),
        Attention::Failed => ("✗", theme.red()),
        Attention::None => ("·", theme.dim()),
    }
}
