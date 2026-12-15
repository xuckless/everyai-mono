//! Live harness session: transcript items folded from `HarnessEvent`s, the
//! composer, and the status strip. Layout follows OpenCode's session route.

use crate::theme::Theme;
use ec_harness::{
    CommandInfo, ConfigOptionInfo, Effort, HarnessAdapter, HarnessError, HarnessEvent, ModelInfo,
    QuestionInfo, RateWindow, SessionConfig, SessionHandle, UsageSnapshot,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use std::cell::RefCell;
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    Agent(String),
    Reasoning(String),
    Tool {
        id: String,
        title: String,
        kind: String,
        status: String,
        output: String,
        expanded: bool,
    },
    Approval {
        id: String,
        title: String,
        options: Vec<String>,
        resolved: Option<String>,
    },
    Question {
        id: String,
        questions: Vec<QuestionInfo>,
        answer: Option<String>,
    },
    Notice(String),
    Error(String),
}

impl Item {
    pub fn text(&self) -> String {
        match self {
            Item::User(t)
            | Item::Agent(t)
            | Item::Reasoning(t)
            | Item::Notice(t)
            | Item::Error(t) => t.clone(),
            Item::Tool { title, output, .. } => {
                if output.is_empty() {
                    title.clone()
                } else {
                    format!("{title}\n{output}")
                }
            }
            Item::Approval { title, .. } => title.clone(),
            Item::Question {
                questions, answer, ..
            } => {
                let header = questions
                    .first()
                    .map(|q| {
                        if q.header.is_empty() {
                            q.question.clone()
                        } else {
                            q.header.clone()
                        }
                    })
                    .unwrap_or_default();
                let n_options: usize = questions.iter().map(|q| q.options.len()).sum();
                let mut line = if header.is_empty() {
                    "∴ question".to_string()
                } else {
                    format!("∴ question · {header} · {n_options} options")
                };
                if answer.is_some() {
                    line.push_str(" · answered");
                }
                line
            }
        }
    }
    pub fn markdown(&self) -> String {
        match self {
            Item::User(t) => t
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join("\n"),
            Item::Agent(t) => t.clone(),
            Item::Reasoning(t) => format!("_{t}_"),
            other => other.text(),
        }
    }
}

pub struct LiveSession {
    pub adapter: Box<dyn HarnessAdapter>,
    pub handle: Option<SessionHandle>,
    pub cfg: SessionConfig,
    pub items: Vec<Item>,
    pub usage: UsageSnapshot,
    pub catalog_models: Vec<ModelInfo>,
    pub catalog_modes: Vec<String>,
    pub catalog_commands: Vec<CommandInfo>,
    pub catalog_config_options: Vec<ConfigOptionInfo>,
    /// Native active mode reported by the harness (without us overriding it).
    pub reported_mode: Option<String>,
    /// Native active model reported by the harness.
    pub reported_model: Option<String>,
    pub rate_limits: Vec<RateWindow>,
    pub context_window: Option<u64>,
    pub context_used: Option<u64>,
    pub pending_seed: Option<String>,
    pub busy: bool,
    /// One prompt submitted while busy (or before start); sent when the
    /// current turn finishes (Done) or the session starts.
    pub queued: Option<String>,
    pub tick_count: u64,
    /// Wrapped lines scrolled up from the bottom; 0 = stick to bottom.
    pub scroll: usize,
    /// (item index, first-line rect) for Tool items, rebuilt each render.
    /// `RefCell` because `render` takes `&LiveSession`.
    pub(crate) tool_rows: RefCell<Vec<(usize, Rect)>>,
    /// (item index, first-line rect) for every item, rebuilt each render.
    pub(crate) item_rows: RefCell<Vec<(usize, Rect)>>,
    /// Visible visual rows of the transcript, rebuilt each render; the
    /// hit-test basis for drag selection.
    pub vis_lines: RefCell<Vec<VisRow>>,
    /// Plain transcript text (see `plain_lines`), rebuilt each render.
    pub plain_text: RefCell<String>,
    /// Drag-selection byte offsets into `plain_text`, ordered (start, end).
    pub sel: Option<(usize, usize)>,
    pub(crate) sel_anchor: Option<usize>,
}

/// One visible visual (wrapped) transcript row and where its plain text
/// lives in `LiveSession::plain_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct VisRow {
    pub rect: Rect,
    /// Sanitized plain text of this visual row (a slice of one logical
    /// plain line; empty for the blank separator row between items).
    pub text: String,
    /// Byte offset of `text` in the transcript plain text.
    pub start: usize,
    /// Display columns before `text` on this row (the decorative prefix
    /// on a logical line's first visual row, 0 on continuations).
    pub col0: u16,
}

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Strip ANSI escapes (`ESC [ … final`, `ESC ] … BEL|ST`), expand tabs to
/// 4 spaces, drop other control chars (keeping `\n`). Render-only.
pub(crate) fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() && c != '\n' => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn format_cost(cost: f64) -> String {
    if cost > 0.0 && cost < 0.01 {
        let s = format!("${cost:.4}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        s.to_string()
    } else {
        format!("${cost:.2}")
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

/// Content-column inset shared by tab bar / status bar / transcript.
pub(crate) fn content_margin(width: u16) -> u16 {
    if width >= 80 {
        2
    } else if width >= 40 {
        1
    } else {
        0
    }
}

impl LiveSession {
    /// `seed`, when given, is sent by us right after start; `cfg.seed_prompt`
    /// is left for the adapter to prepend. Pass one or the other, not both.
    pub fn new(
        adapter: Box<dyn HarnessAdapter>,
        mut cfg: SessionConfig,
        seed: Option<String>,
    ) -> Self {
        let pending_seed = seed;
        if pending_seed.is_some() {
            cfg.seed_prompt = None;
        }
        Self {
            adapter,
            handle: None,
            cfg,
            items: Vec::new(),
            usage: UsageSnapshot::default(),
            catalog_models: Vec::new(),
            catalog_modes: Vec::new(),
            catalog_commands: Vec::new(),
            catalog_config_options: Vec::new(),
            reported_mode: None,
            reported_model: None,
            rate_limits: Vec::new(),
            context_window: None,
            context_used: None,
            pending_seed,
            busy: false,
            queued: None,
            tick_count: 0,
            scroll: 0,
            tool_rows: RefCell::new(Vec::new()),
            item_rows: RefCell::new(Vec::new()),
            vis_lines: RefCell::new(Vec::new()),
            plain_text: RefCell::new(String::new()),
            sel: None,
            sel_anchor: None,
        }
    }

    /// Positive delta scrolls up (away from bottom), negative toward it.
    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = if delta >= 0 {
            self.scroll.saturating_add(delta as usize)
        } else {
            self.scroll.saturating_sub(delta.unsigned_abs())
        };
    }

    pub fn session_id(&self) -> Option<ec_harness::SessionId> {
        self.handle.as_ref().map(|h| h.id.clone())
    }

    pub fn ensure_started(&mut self) -> Result<(), String> {
        if self.handle.is_some() {
            return Ok(());
        }
        match self.adapter.start_session(self.cfg.clone()) {
            Ok(h) => {
                self.handle = Some(h);
                if let Some(seed) = self.pending_seed.take() {
                    self.send_raw(&seed);
                }
                if !self.busy {
                    self.flush_queued();
                }
                Ok(())
            }
            Err(e) => {
                let msg = e.to_string();
                self.items.push(Item::Error(msg.clone()));
                self.busy = false;
                Err(msg)
            }
        }
    }

    fn send_raw(&mut self, text: &str) {
        let Some(id) = self.session_id() else { return };
        match self.adapter.send_prompt(&id, text) {
            Ok(()) => self.busy = true,
            // busy is driven by events, not sends: a failed send while idle
            // leaves busy false; while a turn runs it must stay true.
            Err(e) => self.items.push(Item::Error(e.to_string())),
        }
    }

    fn flush_queued(&mut self) {
        if let Some(q) = self.queued.take() {
            self.send_raw(&q);
        }
    }

    fn expire_approvals(&mut self) {
        for item in &mut self.items {
            if let Item::Approval { resolved, .. } = item
                && resolved.is_none()
            {
                *resolved = Some("expired".into());
            }
        }
    }

    pub fn tick(&mut self) {
        self.tick_count = self.tick_count.saturating_add(1);
    }

    /// Push the user turn, start if needed, and send — or queue the prompt
    /// (one slot) when a turn is running / the session has not started.
    pub fn submit(&mut self, text: &str) {
        self.scroll = 0;
        self.items.push(Item::User(text.to_string()));
        if self.busy {
            self.queued = Some(text.to_string());
            return;
        }
        if self.handle.is_none() && self.ensure_started().is_err() {
            self.queued = Some(text.to_string());
            return;
        }
        if self.busy {
            // ensure_started sent the pending seed (or flushed an older
            // queued prompt): this one waits for Done.
            self.queued = Some(text.to_string());
            return;
        }
        self.send_raw(text);
    }

    pub fn fold(&mut self, ev: HarnessEvent) {
        match ev {
            HarnessEvent::SessionStarted { id } => {
                self.handle = Some(SessionHandle { id });
                if !self.busy {
                    self.flush_queued();
                }
            }
            HarnessEvent::Text { text } => {
                self.busy = true;
                match self.items.last_mut() {
                    Some(Item::Agent(s)) => s.push_str(&text),
                    _ => self.items.push(Item::Agent(text)),
                }
            }
            HarnessEvent::Reasoning { text } => {
                self.busy = true;
                match self.items.last_mut() {
                    Some(Item::Reasoning(s)) => s.push_str(&text),
                    _ => self.items.push(Item::Reasoning(text)),
                }
            }
            HarnessEvent::ToolCall {
                id,
                title,
                kind,
                status,
            } => {
                self.busy = true;
                if !id.is_empty()
                    && let Some(Item::Tool {
                        title: t,
                        kind: k,
                        status: s,
                        ..
                    }) = self
                        .items
                        .iter_mut()
                        .rev()
                        .find(|it| matches!(it, Item::Tool { id: tid, .. } if *tid == id))
                {
                    *t = title;
                    *k = kind;
                    *s = status;
                } else {
                    self.items.push(Item::Tool {
                        id,
                        title,
                        kind,
                        status,
                        output: String::new(),
                        expanded: false,
                    });
                }
            }
            HarnessEvent::ToolResult { id, output } => {
                let found = !id.is_empty()
                    && self
                        .items
                        .iter()
                        .rev()
                        .any(|it| matches!(it, Item::Tool { id: tid, .. } if *tid == id));
                if found {
                    if let Some(Item::Tool {
                        status,
                        output: out,
                        ..
                    }) = self
                        .items
                        .iter_mut()
                        .rev()
                        .find(|it| matches!(it, Item::Tool { id: tid, .. } if *tid == id))
                    {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(&output);
                        *status = "done".into();
                    }
                } else {
                    self.items.push(Item::Notice(format!(
                        "tool output: {}",
                        truncate(&output, 500)
                    )));
                }
            }
            HarnessEvent::Usage(u) => {
                self.usage.prompt_tokens = self.usage.prompt_tokens.saturating_add(u.prompt_tokens);
                self.usage.completion_tokens = self
                    .usage
                    .completion_tokens
                    .saturating_add(u.completion_tokens);
                self.usage.cached_tokens = self.usage.cached_tokens.saturating_add(u.cached_tokens);
                self.usage.cache_write_tokens = self
                    .usage
                    .cache_write_tokens
                    .saturating_add(u.cache_write_tokens);
                if let Some(w) = u.context_window {
                    self.context_window = Some(w);
                    self.usage.context_window = Some(w);
                }
                if let Some(used) = u.context_used {
                    self.context_used = Some(used);
                    self.usage.context_used = Some(used);
                }
                self.usage.cost_usd = match (self.usage.cost_usd, u.cost_usd) {
                    (Some(a), Some(b)) => Some(a + b),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
            }
            HarnessEvent::ApprovalRequest { id, title, options } => {
                self.items.push(Item::Approval {
                    id,
                    title,
                    options,
                    resolved: None,
                });
            }
            HarnessEvent::Done { .. } => {
                self.busy = false;
                self.expire_approvals();
                self.flush_queued();
            }
            HarnessEvent::Error { message } => {
                self.busy = false;
                self.expire_approvals();
                self.items.push(Item::Error(message));
            }
            HarnessEvent::Notice { message } => self.items.push(Item::Notice(message)),
            HarnessEvent::Catalog {
                models,
                modes,
                commands,
                config_options,
            } => {
                if !models.is_empty() {
                    self.catalog_models = models;
                }
                if !modes.is_empty() {
                    self.catalog_modes = modes;
                }
                if !commands.is_empty() {
                    self.catalog_commands = commands;
                }
                if !config_options.is_empty() {
                    self.catalog_config_options = config_options;
                }
            }
            HarnessEvent::RateLimits { windows } => {
                self.rate_limits = windows;
            }
            HarnessEvent::UserInputRequest { id, questions } => {
                self.busy = true;
                self.items.push(Item::Question {
                    id,
                    questions,
                    answer: None,
                });
            }
            HarnessEvent::Compacted {} => {
                self.items.push(Item::Notice("context compacted".into()));
            }
            HarnessEvent::Rewound { turns } => {
                self.items
                    .push(Item::Notice(format!("rewound {turns} turn(s)")));
            }
            HarnessEvent::ModeChanged { mode } => {
                self.reported_mode = Some(mode);
            }
            HarnessEvent::ModelChanged { model } => {
                self.reported_model = Some(model);
            }
        }
    }

    pub fn apply_events(&mut self, events: Vec<HarnessEvent>) {
        for ev in events {
            self.fold(ev);
        }
    }

    pub fn pending_approval(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|it| match it {
            Item::Approval {
                id, resolved: None, ..
            } => Some(id.as_str()),
            _ => None,
        })
    }

    pub fn catalog_models(&self) -> &[ModelInfo] {
        &self.catalog_models
    }

    pub fn catalog_modes(&self) -> &[String] {
        &self.catalog_modes
    }

    pub fn catalog_commands(&self) -> &[CommandInfo] {
        &self.catalog_commands
    }

    pub fn catalog_config_options(&self) -> &[ConfigOptionInfo] {
        &self.catalog_config_options
    }

    pub fn rate_limits(&self) -> &[RateWindow] {
        &self.rate_limits
    }

    pub fn pending_user_input(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|it| match it {
            Item::Question {
                id, answer: None, ..
            } => Some(id.as_str()),
            _ => None,
        })
    }

    pub fn respond_user_input(&mut self, req_id: &str, answers: &str) -> Result<(), String> {
        self.ensure_started()?;
        let id = self.session_id().ok_or("session not started")?;
        self.adapter
            .respond_user_input(&id, req_id, answers)
            .map_err(|e| e.to_string())?;
        if let Some(Item::Question { answer, .. }) = self
            .items
            .iter_mut()
            .rev()
            .find(|it| matches!(it, Item::Question { id: qid, .. } if *qid == req_id))
        {
            *answer = Some(truncate(answers, 60));
        }
        Ok(())
    }

    pub fn compact(&mut self) -> Result<(), String> {
        self.ensure_started()?;
        let id = self.session_id().ok_or("session not started")?;
        self.adapter.compact(&id).map_err(|e| e.to_string())
    }

    /// Fork; the returned native id is discarded (Codex adopts it async).
    pub fn fork(&mut self) -> Result<(), String> {
        self.ensure_started()?;
        let id = self.session_id().ok_or("session not started")?;
        self.adapter
            .fork(&id)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn rollback(&mut self, turns: u32) -> Result<(), String> {
        self.ensure_started()?;
        let id = self.session_id().ok_or("session not started")?;
        self.adapter.rollback(&id, turns).map_err(|e| e.to_string())
    }

    /// Record a user item like `submit`, then steer; on steer error the
    /// text goes to the one-slot queue and this returns Ok (queueing is
    /// always possible).
    pub fn steer_submit(&mut self, text: &str) -> Result<(), String> {
        self.scroll = 0;
        self.items.push(Item::User(text.to_string()));
        if self.handle.is_none() && self.ensure_started().is_err() {
            self.queued = Some(text.to_string());
            return Ok(());
        }
        let Some(id) = self.session_id() else {
            self.queued = Some(text.to_string());
            return Ok(());
        };
        if self.adapter.steer(&id, text).is_err() {
            self.queued = Some(text.to_string());
        }
        Ok(())
    }

    /// Best-effort stop; the adapter result is ignored.
    pub fn stop(&mut self) {
        if let Some(id) = self.session_id() {
            let _ = self.adapter.stop(&id);
        }
        self.busy = false;
    }

    /// Clear the model: `cfg.model` is cleared first, then the adapter is
    /// told `""`. `Unsupported` is treated as Ok; other errors return Err
    /// but `cfg.model` stays cleared.
    pub fn clear_model(&mut self) -> Result<(), String> {
        self.cfg.model = None;
        if let Some(id) = self.session_id() {
            match self.adapter.set_model(&id, "") {
                Ok(()) => {}
                Err(HarnessError::Unsupported(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    pub fn scroll_reset(&mut self) {
        self.scroll = 0;
    }

    pub fn respond_pending(&mut self, decision: ec_harness::Approval) -> Result<(), String> {
        let Some(req) = self.pending_approval().map(str::to_owned) else {
            return Err("no pending approval".into());
        };
        self.ensure_started()?;
        let id = self.session_id().ok_or("session not started")?;
        self.adapter
            .respond_approval(&id, &req, decision)
            .map_err(|e| e.to_string())?;
        if let Some(Item::Approval { resolved, .. }) =
            self.items.iter_mut().rev().find(
                |it| matches!(it, Item::Approval { id: rid, resolved: None, .. } if *rid == req),
            )
        {
            *resolved = Some(decision.as_str().to_string());
        }
        Ok(())
    }

    pub fn last_agent_text(&self) -> Option<String> {
        self.items.iter().rev().find_map(|it| match it {
            Item::Agent(t) => Some(t.clone()),
            _ => None,
        })
    }

    /// Toggle expansion of the Tool item at transcript index `idx`.
    /// Returns false when out of bounds or not a Tool.
    pub fn toggle_tool(&mut self, idx: usize) -> bool {
        match self.items.get_mut(idx) {
            Some(Item::Tool { expanded, .. }) => {
                *expanded = !*expanded;
                true
            }
            _ => false,
        }
    }

    pub fn toggle_last_tool(&mut self) -> bool {
        let Some(idx) = self
            .items
            .iter()
            .rposition(|it| matches!(it, Item::Tool { .. }))
        else {
            return false;
        };
        self.toggle_tool(idx)
    }

    /// Item index whose first-line row (from the last `render`) contains `pos`.
    pub fn item_at(&self, pos: Position) -> Option<usize> {
        self.item_rows
            .borrow()
            .iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(i, _)| *i)
    }

    /// Tool item index whose first-line row (from the last `render`) contains `pos`.
    pub fn tool_at(&self, pos: Position) -> Option<usize> {
        self.tool_rows
            .borrow()
            .iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(i, _)| *i)
    }

    pub fn set_model(&mut self, model: &str) -> Result<(), String> {
        if let Some(id) = self.session_id() {
            self.adapter
                .set_model(&id, model)
                .map_err(|e| e.to_string())?;
        }
        self.cfg.model = Some(model.to_string());
        Ok(())
    }
    pub fn set_effort(&mut self, effort: Option<Effort>) -> Result<(), String> {
        if let Some(id) = self.session_id() {
            self.adapter
                .set_effort(&id, effort)
                .map_err(|e| e.to_string())?;
        }
        self.cfg.effort = effort;
        Ok(())
    }
    pub fn set_mode(&mut self, mode: Option<&str>) -> Result<(), String> {
        let clean = mode
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(id) = self.session_id() {
            self.adapter
                .set_mode(&id, clean.as_deref())
                .map_err(|e| e.to_string())?;
        }
        self.cfg.mode = clean.clone();
        if clean.is_some() {
            self.reported_mode = clean;
        }
        Ok(())
    }
    pub fn set_mode_name(&mut self, name: &str) -> Result<(), String> {
        self.set_mode(if name.trim().is_empty() {
            None
        } else {
            Some(name)
        })
    }

    /// Clear the transcript (items, scroll, queued prompt, selection).
    /// Usage and catalog state are kept.
    pub fn clear_transcript(&mut self) {
        self.items.clear();
        self.scroll = 0;
        self.queued = None;
        self.sel_clear();
        self.vis_lines.borrow_mut().clear();
        self.plain_text.borrow_mut().clear();
    }

    pub fn push_notice(&mut self, msg: String) {
        self.items.push(Item::Notice(msg));
    }

    /// The pending user-input request (id + questions), if any.
    pub fn pending_question(&self) -> Option<(String, Vec<QuestionInfo>)> {
        self.items.iter().rev().find_map(|it| match it {
            Item::Question {
                id,
                questions,
                answer: None,
            } => Some((id.clone(), questions.clone())),
            _ => None,
        })
    }

    // ---- transcript drag selection -------------------------------------
    // Plain text = every item's plain lines (see `plain_lines`) joined
    // by '\n'; decorative display prefixes (›, ∴, ▸, indents) are NOT in
    // it, so a copy carries the text without the decoration.

    fn offset_at(&self, pos: Position) -> Option<usize> {
        let vis = self.vis_lines.borrow();
        if vis.is_empty() {
            return None;
        }
        let row = vis
            .iter()
            .find(|r| r.rect.y == pos.y)
            .or_else(|| {
                if pos.y < vis.first().expect("nonempty").rect.y {
                    vis.first()
                } else {
                    vis.last()
                }
            })
            .expect("nonempty");
        let col = (pos.x.saturating_sub(row.rect.x).saturating_sub(row.col0)) as usize;
        Some(row.start + col_to_byte(&row.text, col))
    }

    /// Start a new selection anchored at `pos` (last render's rows).
    pub fn sel_set(&mut self, pos: Position) {
        match self.offset_at(pos) {
            Some(off) => {
                self.sel_anchor = Some(off);
                self.sel = Some((off, off));
            }
            None => self.sel_clear(),
        }
    }

    pub fn sel_extend(&mut self, pos: Position) {
        let Some(off) = self.offset_at(pos) else {
            return;
        };
        let anchor = self
            .sel_anchor
            .or_else(|| self.sel.map(|(s, _)| s))
            .unwrap_or(off);
        self.sel_anchor = Some(anchor);
        self.sel = Some((anchor.min(off), anchor.max(off)));
    }

    pub fn sel_clear(&mut self) {
        self.sel = None;
        self.sel_anchor = None;
    }

    pub fn selected_text(&self) -> Option<String> {
        let (s, e) = self.sel?;
        if s >= e {
            return None;
        }
        let pt = self.plain_text.borrow();
        let (s, e) = (s.min(pt.len()), e.min(pt.len()));
        pt.get(s..e).filter(|t| !t.is_empty()).map(str::to_string)
    }

    pub fn interrupt(&mut self) -> Result<(), String> {
        self.expire_approvals();
        self.busy = false;
        let Some(id) = self.session_id() else {
            return Ok(());
        };
        self.adapter.interrupt(&id).map_err(|e| e.to_string())
    }

    /// Point-in-time context fill percentage (`0..=100`), when known.
    pub fn context_pct(&self) -> Option<u64> {
        let win = self.context_window.filter(|&w| w > 0)?;
        let used = self.context_used?;
        Some(((used.saturating_mul(100)) / win).min(100))
    }

    pub fn status_line(&self) -> String {
        let mut parts: Vec<String> = vec![self.cfg.kind.as_str().to_string()];
        if let Some(m) = self
            .cfg
            .model
            .as_deref()
            .or(self.reported_model.as_deref())
        {
            parts.push(m.to_string());
        }
        if let Some(e) = self.cfg.effort {
            parts.push(e.as_str().to_string());
        }
        if let Some(md) = self
            .cfg
            .mode
            .as_deref()
            .or(self.reported_mode.as_deref())
        {
            parts.push(md.to_string());
        }
        if self.usage.prompt_tokens > 0 || self.usage.completion_tokens > 0 {
            parts.push(format!(
                "{} in / {} out tok",
                self.usage.prompt_tokens, self.usage.completion_tokens
            ));
        }
        if let Some(pct) = self.context_pct()
            && pct >= 80
        {
            parts.push(format!("ctx {pct}% · /compact"));
        }
        if let Some(cost) = self.usage.cost_usd {
            parts.push(format_cost(cost));
        }
        let base = parts.join(" · ");
        if self.busy {
            let glyph = SPINNER[(self.tick_count % 8) as usize];
            format!("{glyph} working · {base}")
        } else {
            base
        }
    }
}

fn item_lines(
    item: &Item,
    width: usize,
    cwd: Option<&std::path::Path>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    match item {
        Item::User(t) => {
            let card_bg = theme.c(theme.bg_card);
            let rail = theme.purple().bg(card_bg);
            let body = Style::new().fg(theme.c(theme.fg)).bg(card_bg);
            let mut v: Vec<Line<'static>> = t
                .lines()
                .map(|l| {
                    let clean = sanitize(l);
                    let pad = width.saturating_sub(text_width(&clean) + 3);
                    Line::from(vec![
                        Span::styled("▎ ", rail),
                        Span::styled(format!("{clean}{}", " ".repeat(pad)), body),
                    ])
                })
                .collect();
            if v.is_empty() {
                v.push(Line::from(Span::styled("▎ ", rail)));
            }
            v
        }
        Item::Agent(t) => crate::markdown::render(&sanitize(t), width, cwd, theme),
        Item::Reasoning(t) => t
            .lines()
            .map(|l| {
                Line::from(vec![
                    Span::styled("│ ", Style::new().fg(theme.c(theme.border))),
                    Span::styled(
                        sanitize(l),
                        theme.dim().add_modifier(Modifier::ITALIC),
                    ),
                ])
            })
            .collect(),
        Item::Tool {
            title,
            kind,
            status,
            output,
            expanded,
            ..
        } => {
            let status_clean = sanitize(status);
            let status_style = match status_clean.as_str() {
                "done" | "completed" => theme.green(),
                "running" | "in_progress" => theme.yellow(),
                "failed" | "error" => theme.red(),
                _ => theme.dim(),
            };
            let mut v = vec![Line::from(vec![
                Span::styled(if *expanded { "▾ " } else { "▸ " }, theme.purple()),
                Span::styled(sanitize(title), theme.muted()),
                Span::styled(
                    if status_clean.is_empty() {
                        String::new()
                    } else {
                        format!(" {status_clean}")
                    },
                    status_style,
                ),
                Span::styled(
                    if kind.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", sanitize(kind))
                    },
                    theme.dim(),
                ),
            ])];
            if *expanded {
                v.extend(
                    output.lines().map(|l| {
                        Line::from(Span::styled(format!("  {}", sanitize(l)), theme.dim()))
                    }),
                );
            } else {
                v.extend(
                    output.lines().take(3).map(|l| {
                        Line::from(Span::styled(format!("  {}", sanitize(l)), theme.dim()))
                    }),
                );
            }
            v
        }
        Item::Approval {
            title,
            options,
            resolved,
            ..
        } => {
            let mut v = vec![Line::from(Span::styled(
                format!("  Approval: {title}"),
                theme.purple().add_modifier(Modifier::BOLD),
            ))];
            match resolved {
                Some(d) => v.push(Line::from(Span::styled(format!("  → {d}"), theme.dim()))),
                None => {
                    v.push(Line::from(Span::styled(
                        "  Alt+A approve · Alt+T always · Alt+R deny · right-click options",
                        theme.dim(),
                    )));
                    for (i, o) in options.iter().enumerate() {
                        v.push(Line::from(vec![
                            Span::styled(format!("  [{}] ", i + 1), theme.purple()),
                            Span::styled(o.clone(), theme.fg()),
                        ]));
                    }
                }
            }
            v
        }
        Item::Question {
            questions, answer, ..
        } => {
            let header = questions
                .first()
                .map(|q| {
                    if q.header.is_empty() {
                        q.question.clone()
                    } else {
                        q.header.clone()
                    }
                })
                .unwrap_or_default();
            let n_options: usize = questions.iter().map(|q| q.options.len()).sum();
            let suffix = if answer.is_some() { " · answered" } else { "" };
            vec![Line::from(Span::styled(
                format!("∴ question · {header} · {n_options} options{suffix}"),
                theme.dim(),
            ))]
        }
        Item::Notice(t) => {
            let mut v: Vec<Line<'static>> = t
                .lines()
                .map(|l| Line::from(Span::styled(sanitize(l), theme.dim())))
                .collect();
            if v.is_empty() {
                v.push(Line::from(""));
            }
            v
        }
        Item::Error(t) => {
            let mut v: Vec<Line<'static>> = t
                .lines()
                .enumerate()
                .map(|(i, l)| {
                    let txt = sanitize(l);
                    Line::from(Span::styled(
                        if i == 0 { format!("error: {txt}") } else { txt },
                        theme.red(),
                    ))
                })
                .collect();
            if v.is_empty() {
                v.push(Line::from(Span::styled("error: ", theme.red())));
            }
            v
        }
    }
}

fn text_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

/// Byte index of the first char starting at or after display column
/// `col` in `text` (`text.len()` past the end).
fn col_to_byte(text: &str, col: usize) -> usize {
    let mut acc = 0usize;
    for (b, c) in text.char_indices() {
        if acc >= col {
            return b;
        }
        acc += UnicodeWidthChar::width(c).unwrap_or(0);
    }
    text.len()
}

/// Display width of the chars before byte offset `byte` in `text`.
fn byte_to_col(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())]
        .chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

/// Plain (copyable) lines of an item, paired with the display-column
/// width of the decorative prefix `item_lines` puts before each line.
/// Counts must mirror `item_lines` exactly (render pads defensively).
/// Plain lines are sanitized and prefix-free: reasoning without `∴`,
/// tool rows as `title status kind` + output lines without `▸`/indent,
/// user/agent text bare. The transcript plain text is these lines, for
/// all items in order, joined by '\n'.
fn plain_lines(item: &Item) -> Vec<(String, usize)> {
    match item {
        Item::User(t) => t.lines().map(|l| (sanitize(l), 2)).collect(),
        Item::Agent(t) => t.lines().map(|l| (sanitize(l), 0)).collect(),
        Item::Reasoning(t) => t.lines().map(|l| (sanitize(l), 2)).collect(),
        Item::Tool {
            title,
            kind,
            status,
            output,
            expanded,
            ..
        } => {
            let mut first = sanitize(title);
            if !status.is_empty() {
                first.push(' ');
                first.push_str(&sanitize(status));
            }
            if !kind.is_empty() {
                first.push(' ');
                first.push_str(&sanitize(kind));
            }
            let mut v = vec![(first, 2)];
            let lines: Box<dyn Iterator<Item = &str>> = if *expanded {
                Box::new(output.lines())
            } else {
                Box::new(output.lines().take(3))
            };
            v.extend(lines.map(|l| (sanitize(l), 2)));
            v
        }
        Item::Approval {
            title,
            options,
            resolved,
            ..
        } => {
            let mut v = vec![(format!("Approval: {}", sanitize(title)), 2)];
            match resolved {
                Some(d) => v.push((format!("→ {}", sanitize(d)), 2)),
                None => {
                    v.push((
                        "Alt+A approve · Alt+T always · Alt+R deny · right-click options"
                            .to_string(),
                        2,
                    ));
                    for (i, o) in options.iter().enumerate() {
                        v.push((format!("[{}] {}", i + 1, sanitize(o)), 2));
                    }
                }
            }
            v
        }
        Item::Question {
            questions, answer, ..
        } => {
            let header = questions
                .first()
                .map(|q| {
                    if q.header.is_empty() {
                        q.question.clone()
                    } else {
                        q.header.clone()
                    }
                })
                .unwrap_or_default();
            let n_options: usize = questions.iter().map(|q| q.options.len()).sum();
            let suffix = if answer.is_some() { " · answered" } else { "" };
            vec![(
                sanitize(&format!(
                    "question · {header} · {n_options} options{suffix}"
                )),
                2,
            )]
        }
        Item::Notice(t) => {
            let mut v: Vec<(String, usize)> = t.lines().map(|l| (sanitize(l), 0)).collect();
            if v.is_empty() {
                v.push((String::new(), 0));
            }
            v
        }
        Item::Error(t) => {
            let mut v: Vec<(String, usize)> = t
                .lines()
                .enumerate()
                .map(|(i, l)| (sanitize(l), if i == 0 { 7 } else { 0 }))
                .collect();
            if v.is_empty() {
                v.push((String::new(), 7));
            }
            v
        }
    }
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    session: &LiveSession,
    composer: &crate::composer::Composer,
    show_composer: bool,
) -> Option<Rect> {
    // Rows: transcript, [composer], dim separator, status strip.
    let composer_h = if show_composer {
        composer
            .height_for(area.width)
            .min(area.height.saturating_sub(2))
    } else {
        3
    };
    let layout = if show_composer {
        Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(composer_h),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area)
    } else {
        Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area)
    };
    let (composer_row, sep_row, status_row) = if show_composer {
        (Some(layout[1]), layout[2], layout[3])
    } else {
        (None, layout[1], layout[2])
    };
    // Transcript left margin aligns with the app's content column.
    let margin = content_margin(area.width).min(2);
    let text_area = Rect {
        x: layout[0].x.saturating_add(margin),
        width: layout[0].width.saturating_sub(margin),
        ..layout[0]
    };
    let inner_width = text_area.width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    // (item idx, wrapped offset of its first line, is_tool)
    let mut firsts: Vec<(usize, usize, bool)> = Vec::new();
    // (wrapped offset, single-line prompt summary) for sticky top prompt bar.
    let mut user_prompts: Vec<(usize, String)> = Vec::new();
    // (wrapped offset, plain segment, plain start, prefix cols)
    let mut vis_all: Vec<(usize, String, usize, u16)> = Vec::new();
    let mut plain_all: Vec<String> = Vec::new();
    let mut offset = 0usize; // wrapped (visual) rows so far
    let mut plain_off = 0usize; // byte offset of the next plain line
    let mut prev_plain_end: Option<usize> = None;
    for (idx, item) in session.items.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::from(""));
            // The blank separator row maps to the '\n' joining the
            // previous item's last plain line to this item's first.
            if let Some(end) = prev_plain_end {
                vis_all.push((offset, String::new(), end, 0));
            }
            offset += 1;
        }
        firsts.push((idx, offset, matches!(item, Item::Tool { .. })));
        if let Item::User(t) = item {
            let one_line: String = sanitize(t).split_whitespace().collect::<Vec<_>>().join(" ");
            if !one_line.is_empty() {
                user_prompts.push((offset, one_line));
            }
        }
        let disp = item_lines(item, inner_width, Some(&session.cfg.cwd), theme);
        let mut plain = plain_lines(item);
        if matches!(item, Item::Agent(_)) {
            plain = disp
                .iter()
                .map(|l| {
                    let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                    (t, 0)
                })
                .collect();
        } else if plain.len() < disp.len() {
            for l in &disp[plain.len()..] {
                let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                plain.push((t, 0));
            }
        }
        plain.truncate(disp.len());
        for ((pline, prefix), dline) in plain.into_iter().zip(disp) {
            let disp_w = dline.width();
            let nchunks = if disp_w == 0 {
                1
            } else {
                disp_w.div_ceil(inner_width)
            };
            let plain_w = text_width(&pline);
            for c in 0..nchunks {
                let p_start = (c * inner_width).saturating_sub(prefix).min(plain_w);
                let p_end = ((c + 1) * inner_width)
                    .saturating_sub(prefix)
                    .min(plain_w)
                    .max(p_start);
                let (b0, b1) = (col_to_byte(&pline, p_start), col_to_byte(&pline, p_end));
                vis_all.push((
                    offset,
                    pline.get(b0..b1).unwrap_or("").to_string(),
                    plain_off + b0,
                    if c == 0 {
                        u16::try_from(prefix).unwrap_or(u16::MAX)
                    } else {
                        0
                    },
                ));
                offset += 1;
            }
            prev_plain_end = Some(plain_off + pline.len());
            plain_off += pline.len() + 1; // +1 for the '\n' join
            plain_all.push(pline);
            lines.push(dline);
        }
    }
    let total_wrapped = offset;
    *session.plain_text.borrow_mut() = plain_all.join("\n");
    let para = Paragraph::new(lines)
        .block(Block::new().style(Style::new().bg(theme.c(theme.bg))))
        .wrap(Wrap { trim: false });
    let raw_height = text_area.height as usize;
    let raw_start = total_wrapped
        .saturating_sub(raw_height)
        .saturating_sub(session.scroll);

    // Sticky top prompt bar: when the latest user prompt above the viewport
    // has scrolled out of view, pin a 1-row bar at the top of the transcript.
    let sticky_prompt: Option<&str> = if raw_height >= 3 {
        user_prompts
            .iter()
            .rev()
            .find(|(off, _)| *off < raw_start)
            .map(|(_, text)| text.as_str())
    } else {
        None
    };

    let (sticky_row, view_area) = if sticky_prompt.is_some() {
        (
            Some(Rect {
                height: 1,
                ..layout[0]
            }),
            Rect {
                y: text_area.y.saturating_add(1),
                height: text_area.height.saturating_sub(1),
                ..text_area
            },
        )
    } else {
        (None, text_area)
    };

    let height = view_area.height as usize;
    // scroll = lines up from bottom; render clamps the upper bound.
    let start = total_wrapped
        .saturating_sub(height)
        .saturating_sub(session.scroll);
    // Bottom-up chat flow: when content is shorter than the viewport, anchor
    // it toward the bottom above the composer.
    let pad_top = height.saturating_sub(total_wrapped);
    let render_area = Rect {
        y: view_area.y.saturating_add(pad_top as u16),
        height: view_area.height.saturating_sub(pad_top as u16),
        ..view_area
    };

    // Record visible first-line rects for hit-testing (item_at/tool_at)
    // and visible visual rows for drag selection (vis_lines).
    {
        let mut items = Vec::new();
        let mut tools = Vec::new();
        for (idx, off, is_tool) in firsts {
            if off >= start && off < start + height {
                let rect = Rect {
                    x: render_area.x,
                    y: render_area.y.saturating_add((off - start) as u16),
                    width: render_area.width,
                    height: 1,
                };
                items.push((idx, rect));
                if is_tool {
                    tools.push((idx, rect));
                }
            }
        }
        *session.item_rows.borrow_mut() = items;
        *session.tool_rows.borrow_mut() = tools;
        let vis: Vec<VisRow> = vis_all
            .into_iter()
            .filter(|(off, _, _, _)| *off >= start && *off < start + height)
            .map(|(off, text, start_b, col0)| VisRow {
                rect: Rect {
                    x: render_area.x,
                    y: render_area.y.saturating_add((off - start) as u16),
                    width: render_area.width,
                    height: 1,
                },
                text,
                start: start_b,
                col0,
            })
            .collect();
        *session.vis_lines.borrow_mut() = vis;
    }
    frame.render_widget(Clear, layout[0]);
    frame.render_widget(
        Block::new().style(Style::new().bg(theme.c(theme.bg))),
        layout[0],
    );
    if let (Some(bar_area), Some(prompt_text)) = (sticky_row, sticky_prompt) {
        let bar_bg = theme.c(theme.bg_card);
        let hint = " ↑ ";
        let max_w = (bar_area.width as usize).saturating_sub(hint.len() + 4);
        let shown = truncate(prompt_text, max_w);
        let pad = (bar_area.width as usize).saturating_sub(text_width(&shown) + hint.len() + 3);
        let bar = Line::from(vec![
            Span::styled(" ▎ ", theme.purple().bg(bar_bg)),
            Span::styled(shown, Style::new().fg(theme.c(theme.fg)).bg(bar_bg)),
            Span::styled(" ".repeat(pad), Style::new().bg(bar_bg)),
            Span::styled(hint, theme.dim().bg(bar_bg)),
        ]);
        frame.render_widget(Paragraph::new(bar), bar_area);
    }
    if render_area.height > 0 {
        frame.render_widget(
            para.scroll((start.min(u16::MAX as usize) as u16, 0)),
            render_area,
        );
    }
    // Selection highlight over the rendered text.
    if let Some((sel_s, sel_e)) = session.sel.filter(|(s, e)| s < e) {
        let sel_style = Style::new().bg(theme.c(theme.bg_sel));
        let vis = session.vis_lines.borrow();
        for row in vis.iter() {
            let row_end = row.start + row.text.len();
            let (ov_s, ov_e) = (sel_s.max(row.start), sel_e.min(row_end));
            if ov_s >= ov_e {
                continue;
            }
            let col_s = row.col0 as usize + byte_to_col(&row.text, ov_s - row.start);
            let col_e = row.col0 as usize + byte_to_col(&row.text, ov_e - row.start);
            if col_e > col_s {
                let rect = Rect {
                    x: row.rect.x.saturating_add(col_s as u16),
                    width: (col_e - col_s) as u16,
                    ..row.rect
                };
                frame.buffer_mut().set_style(rect, sel_style);
            }
        }
    }
    if let Some(box_area) = composer_row {
        frame.render_widget(
            Block::new().style(Style::new().bg(theme.c(theme.bg))),
            box_area,
        );
        composer.render(frame, box_area, theme, " message · /commands · @file ");
    }
    let sep_label = if session.scroll > 0 {
        " scrolled up — End for latest "
    } else {
        ""
    };
    let sep_text: String = format!("{sep_label}{}", "─".repeat(sep_row.width as usize))
        .chars()
        .take(sep_row.width as usize)
        .collect();
    frame.render_widget(
        Paragraph::new(Span::styled(
            sep_text,
            Style::new().fg(theme.c(theme.border)),
        )),
        sep_row,
    );
    let status_style = if session.busy {
        theme.purple().bg(theme.c(theme.bg_surface))
    } else if session.context_pct().is_some_and(|p| p >= 80) {
        theme.yellow().bg(theme.c(theme.bg_surface))
    } else if composer_row.is_some() {
        theme.muted().bg(theme.c(theme.bg_surface))
    } else {
        theme.dim().bg(theme.c(theme.bg_surface))
    };
    frame.render_widget(
        Block::new().style(Style::new().bg(theme.c(theme.bg_surface))),
        status_row,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!(" {}", session.status_line()),
            status_style,
        )),
        status_row,
    );
    composer_row
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ec_context::HarnessId;
    use ec_harness::{Capabilities, HarnessError};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub(crate) struct Stub {
        pub sent: Arc<Mutex<Vec<String>>>,
        pub calls: Arc<Mutex<Vec<String>>>,
        pub fail_model: bool,
        pub fail_model_unsupported: bool,
        pub fail_send: bool,
        pub fail_start: bool,
        pub fail_steer: bool,
    }
    impl HarnessAdapter for Stub {
        fn kind(&self) -> HarnessId {
            HarnessId::Claude
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn start_session(&mut self, _cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
            if self.fail_start {
                return Err(HarnessError::Other("no start".into()));
            }
            Ok(SessionHandle {
                id: ec_harness::SessionId("s1".into()),
            })
        }
        fn send_prompt(
            &mut self,
            _id: &ec_harness::SessionId,
            t: &str,
        ) -> Result<(), HarnessError> {
            if self.fail_send {
                return Err(HarnessError::Other("boom".into()));
            }
            self.sent.lock().unwrap().push(t.to_string());
            Ok(())
        }
        fn set_model(&mut self, _i: &ec_harness::SessionId, m: &str) -> Result<(), HarnessError> {
            self.calls.lock().unwrap().push(format!("set_model:{m}"));
            if self.fail_model_unsupported {
                return Err(HarnessError::Unsupported("no model switch".into()));
            }
            if self.fail_model {
                return Err(HarnessError::Other("bad model".into()));
            }
            Ok(())
        }
        fn set_effort(
            &mut self,
            _i: &ec_harness::SessionId,
            _e: Option<Effort>,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_mode(
            &mut self,
            _i: &ec_harness::SessionId,
            _m: Option<&str>,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn respond_approval(
            &mut self,
            _i: &ec_harness::SessionId,
            _r: &str,
            _d: ec_harness::Approval,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn interrupt(&mut self, _i: &ec_harness::SessionId) -> Result<(), HarnessError> {
            Ok(())
        }
        fn poll_events(&mut self) -> Vec<HarnessEvent> {
            Vec::new()
        }
        fn compact(&mut self, _i: &ec_harness::SessionId) -> Result<(), HarnessError> {
            self.calls.lock().unwrap().push("compact".into());
            Ok(())
        }
        fn fork(
            &mut self,
            _i: &ec_harness::SessionId,
        ) -> Result<ec_harness::SessionId, HarnessError> {
            self.calls.lock().unwrap().push("fork".into());
            Ok(ec_harness::SessionId("fork1".into()))
        }
        fn rollback(&mut self, _i: &ec_harness::SessionId, turns: u32) -> Result<(), HarnessError> {
            self.calls.lock().unwrap().push(format!("rollback:{turns}"));
            Ok(())
        }
        fn steer(&mut self, _i: &ec_harness::SessionId, t: &str) -> Result<(), HarnessError> {
            self.calls.lock().unwrap().push(format!("steer:{t}"));
            if self.fail_steer {
                return Err(HarnessError::Other("no steer".into()));
            }
            Ok(())
        }
        fn respond_user_input(
            &mut self,
            _i: &ec_harness::SessionId,
            req: &str,
            answers: &str,
        ) -> Result<(), HarnessError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("respond_user_input:{req}:{answers}"));
            Ok(())
        }
        fn stop(&mut self, _i: &ec_harness::SessionId) -> Result<(), HarnessError> {
            self.calls.lock().unwrap().push("stop".into());
            Ok(())
        }
    }

    pub(crate) fn live() -> LiveSession {
        LiveSession::new(
            Box::new(Stub::default()),
            SessionConfig::new(HarnessId::Claude, "."),
            None,
        )
    }

    fn live_with(stub: Stub) -> (LiveSession, Arc<Mutex<Vec<String>>>) {
        let sent = stub.sent.clone();
        (
            LiveSession::new(
                Box::new(stub),
                SessionConfig::new(HarnessId::Claude, "."),
                None,
            ),
            sent,
        )
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn live_with_calls(
        stub: Stub,
    ) -> (
        LiveSession,
        Arc<Mutex<Vec<String>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let sent = stub.sent.clone();
        let calls = stub.calls.clone();
        (
            LiveSession::new(
                Box::new(stub),
                SessionConfig::new(HarnessId::Claude, "."),
                None,
            ),
            sent,
            calls,
        )
    }

    #[test]
    fn fold_table() {
        let mut s = live();
        s.apply_events(vec![
            HarnessEvent::Text { text: "hel".into() },
            HarnessEvent::Text { text: "lo".into() },
            HarnessEvent::Reasoning { text: "th".into() },
            HarnessEvent::Reasoning { text: "ink".into() },
            HarnessEvent::ToolCall {
                id: "t1".into(),
                title: "run tests".into(),
                kind: "bash".into(),
                status: "running".into(),
            },
            HarnessEvent::ToolResult {
                id: "t1".into(),
                output: "3 passed".into(),
            },
            HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 10,
                completion_tokens: 5,
                cached_tokens: 0,
                cost_usd: Some(0.01),
                ..Default::default()
            }),
            HarnessEvent::ApprovalRequest {
                id: "a1".into(),
                title: "run rm?".into(),
                options: vec!["once".into(), "reject".into()],
            },
            HarnessEvent::Text {
                text: "after".into(),
            },
        ]);
        // Text merges into one Agent; Reasoning merges; then Tool attaches output.
        assert_eq!(s.items[0], Item::Agent("hello".into()));
        assert_eq!(s.items[1], Item::Reasoning("think".into()));
        match &s.items[2] {
            Item::Tool { output, .. } => assert_eq!(output, "3 passed"),
            other => panic!("{other:?}"),
        }
        assert_eq!(s.usage.prompt_tokens, 10);
        assert_eq!(s.pending_approval(), Some("a1"));
        assert_eq!(s.items.last(), Some(&Item::Agent("after".into())));
        s.respond_pending(ec_harness::Approval::Once).unwrap();
        assert_eq!(s.pending_approval(), None);
    }

    #[test]
    fn scroll_by_clamps_below_zero_and_submit_resets() {
        let mut s = live();
        for (delta, want) in [(3isize, 3usize), (2, 5), (-2, 3), (-99, 0), (-1, 0), (4, 4)] {
            s.scroll_by(delta);
            assert_eq!(s.scroll, want, "delta {delta}");
        }
        s.submit("hi");
        assert_eq!(s.scroll, 0);
        assert_eq!(s.items.last(), Some(&Item::User("hi".into())));
    }

    #[test]
    fn render_offsets_transcript_by_scroll() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut s = live();
        for i in 0..12 {
            s.items.push(Item::Agent(format!("line{i}")));
        }
        s.items.push(Item::Approval {
            id: "a1".into(),
            title: "run it?".into(),
            options: vec!["once".into()],
            resolved: None,
        });
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 8,
        };
        let text_of = |sess: &LiveSession| {
            let backend = TestBackend::new(40, 8);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|f| {
                let _ = render(
                    f,
                    area,
                    &theme,
                    sess,
                    &crate::composer::Composer::new(),
                    false,
                );
            })
            .unwrap();
            term.backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
        };
        let bottom = text_of(&s);
        assert!(bottom.contains("Approval"), "bottom view:\n{bottom}");
        assert!(bottom.contains("Alt+A approve"), "hint:\n{bottom}");
        s.scroll_by(1000); // render clamps upper bound to the top
        let top = text_of(&s);
        assert!(top.contains("line0"), "scrolled-up view:\n{top}");
        assert!(!top.contains("Approval"), "scrolled-up view:\n{top}");
    }

    #[test]
    fn done_and_error_clear_busy() {
        let mut s = live();
        s.fold(HarnessEvent::Text { text: "x".into() });
        assert!(s.busy);
        s.fold(HarnessEvent::Done {
            stop: "end_turn".into(),
        });
        assert!(!s.busy);
    }

    #[test]
    fn reasoning_and_toolcall_set_busy() {
        let mut s = live();
        s.fold(HarnessEvent::Reasoning { text: "t".into() });
        assert!(s.busy);
        let mut s = live();
        s.fold(HarnessEvent::ToolCall {
            id: "t1".into(),
            title: "x".into(),
            kind: "bash".into(),
            status: "running".into(),
        });
        assert!(s.busy);
    }

    #[test]
    fn submit_while_busy_queues_and_done_flushes() {
        let (mut s, sent) = live_with(Stub::default());
        s.submit("first");
        assert_eq!(*sent.lock().unwrap(), vec!["first".to_string()]);
        assert!(s.busy);
        s.submit("second");
        assert_eq!(
            *sent.lock().unwrap(),
            vec!["first".to_string()],
            "queued, not sent"
        );
        assert_eq!(s.queued.as_deref(), Some("second"));
        assert_eq!(s.items[1], Item::User("second".into()));
        s.fold(HarnessEvent::Done { stop: "end".into() });
        assert_eq!(
            *sent.lock().unwrap(),
            vec!["first".to_string(), "second".to_string()]
        );
        assert_eq!(s.queued, None);
        assert!(s.busy, "flush send succeeded");
    }

    #[test]
    fn queued_before_start_flushes_on_session_started() {
        let (mut s, sent) = live_with(Stub {
            fail_start: true,
            ..Default::default()
        });
        s.submit("early");
        assert_eq!(s.queued.as_deref(), Some("early"));
        assert!(sent.lock().unwrap().is_empty());
        s.fold(HarnessEvent::SessionStarted {
            id: ec_harness::SessionId("s9".into()),
        });
        assert_eq!(*sent.lock().unwrap(), vec!["early".to_string()]);
    }

    #[test]
    fn send_failure_idle_keeps_busy_false_and_running_keeps_true() {
        let (mut s, _sent) = live_with(Stub {
            fail_send: true,
            ..Default::default()
        });
        s.submit("hi");
        assert!(!s.busy);
        assert!(matches!(s.items.last(), Some(Item::Error(_))));
        // While busy (turn running), a failed queued flush keeps busy via
        // events: send_raw must not clear it. Simulate by folding Text.
        let (mut s2, _s2) = live_with(Stub::default());
        s2.submit("ok");
        s2.fold(HarnessEvent::Text { text: "x".into() });
        assert!(s2.busy);
        s2.fold(HarnessEvent::Done { stop: "e".into() });
        assert!(!s2.busy);
    }

    #[test]
    fn tool_call_upserts_by_id_and_result_marks_done() {
        let mut s = live();
        s.fold(HarnessEvent::ToolCall {
            id: "t1".into(),
            title: "old".into(),
            kind: "bash".into(),
            status: "running".into(),
        });
        s.fold(HarnessEvent::ToolCall {
            id: "t1".into(),
            title: "new".into(),
            kind: "read".into(),
            status: "ok".into(),
        });
        assert_eq!(s.items.len(), 1);
        match &s.items[0] {
            Item::Tool {
                title,
                kind,
                status,
                ..
            } => {
                assert_eq!(
                    (title.as_str(), kind.as_str(), status.as_str()),
                    ("new", "read", "ok")
                );
            }
            o => panic!("{o:?}"),
        }
        s.fold(HarnessEvent::ToolResult {
            id: "t1".into(),
            output: "out".into(),
        });
        match &s.items[0] {
            Item::Tool { output, status, .. } => {
                assert_eq!(output, "out");
                assert_eq!(status, "done");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn unknown_tool_result_is_notice_not_tool() {
        let mut s = live();
        s.fold(HarnessEvent::ToolResult {
            id: "nope".into(),
            output: "xyz".into(),
        });
        assert_eq!(s.items, vec![Item::Notice("tool output: xyz".into())]);
    }

    #[test]
    fn usage_accumulates_and_cost_formats() {
        let mut s = live();
        s.fold(HarnessEvent::Usage(UsageSnapshot {
            prompt_tokens: 10,
            completion_tokens: 5,
            cached_tokens: 2,
            cache_write_tokens: 7,
            context_window: Some(200_000),
            context_used: Some(1_000),
            cost_usd: Some(0.001),
        }));
        s.fold(HarnessEvent::Usage(UsageSnapshot {
            prompt_tokens: 3,
            completion_tokens: 4,
            cached_tokens: 1,
            cache_write_tokens: 3,
            cost_usd: None,
            ..Default::default()
        }));
        assert_eq!(
            (
                s.usage.prompt_tokens,
                s.usage.completion_tokens,
                s.usage.cached_tokens
            ),
            (13, 9, 3)
        );
        assert_eq!(s.usage.cost_usd, Some(0.001));
        assert_eq!(s.usage.cache_write_tokens, 10);
        assert_eq!(s.context_window, Some(200_000));
        assert_eq!(s.context_used, Some(1_000));
        assert!(s.status_line().contains("$0.001"), "{}", s.status_line());
        s.fold(HarnessEvent::Usage(UsageSnapshot {
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            cost_usd: Some(0.02),
            ..Default::default()
        }));
        assert!(s.status_line().contains("$0.02"), "{}", s.status_line());
        // All-None stays None and omits noise from the status line.
        let mut s2 = live();
        s2.fold(HarnessEvent::Usage(UsageSnapshot::default()));
        assert_eq!(s2.usage.cost_usd, None);
        assert!(!s2.status_line().contains('$'));
    }

    #[test]
    fn approvals_expire_on_done_error_and_interrupt() {
        for ev in [
            HarnessEvent::Done { stop: "e".into() },
            HarnessEvent::Error {
                message: "m".into(),
            },
        ] {
            let mut s = live();
            s.fold(HarnessEvent::ApprovalRequest {
                id: "a1".into(),
                title: "run?".into(),
                options: vec!["once".into()],
            });
            s.fold(ev);
            match &s.items[0] {
                Item::Approval { resolved, .. } => assert_eq!(resolved.as_deref(), Some("expired")),
                o => panic!("{o:?}"),
            }
            assert_eq!(s.pending_approval(), None);
            assert!(s.respond_pending(ec_harness::Approval::Once).is_err());
        }
        let mut s = live();
        s.fold(HarnessEvent::ApprovalRequest {
            id: "a2".into(),
            title: "run?".into(),
            options: vec!["once".into()],
        });
        s.interrupt().unwrap();
        match &s.items[0] {
            Item::Approval { resolved, .. } => assert_eq!(resolved.as_deref(), Some("expired")),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn setter_rollback_on_adapter_error() {
        let (mut s, _sent) = live_with(Stub {
            fail_model: true,
            ..Default::default()
        });
        s.ensure_started().unwrap();
        let before = s.cfg.model.clone();
        assert!(s.set_model("nope").is_err());
        assert_eq!(s.cfg.model, before);
        // Success path assigns.
        let mut s2 = live();
        s2.set_model("m1").unwrap();
        assert_eq!(s2.cfg.model.as_deref(), Some("m1"));
    }

    #[test]
    fn sanitize_table() {
        assert_eq!(sanitize("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(sanitize("\x1b[1;2Hpos"), "pos");
        assert_eq!(sanitize("\x1b]0;title\x07after"), "after");
        assert_eq!(sanitize("\x1b]8;;http://x\x1b\\link"), "link");
        assert_eq!(sanitize("a\tb"), "a    b");
        assert_eq!(sanitize("a\x00\x01\x07\x7fb"), "ab");
        assert_eq!(sanitize("keep\nnewline"), "keep\nnewline");
        assert_eq!(sanitize("a\rb"), "ab");
    }

    #[test]
    fn markdown_quotes_every_user_line() {
        assert_eq!(Item::User("one\ntwo".into()).markdown(), "> one\n> two");
    }

    #[test]
    fn toggle_tool_by_idx() {
        let mut s = live();
        s.items.push(Item::Agent("a".into()));
        s.items.push(Item::Tool {
            id: "t".into(),
            title: "x".into(),
            kind: String::new(),
            status: "done".into(),
            output: "o".into(),
            expanded: false,
        });
        assert!(s.toggle_tool(1));
        assert!(matches!(&s.items[1], Item::Tool { expanded: true, .. }));
        assert!(!s.toggle_tool(0));
        assert!(!s.toggle_tool(99));
        assert!(s.toggle_last_tool());
        assert!(matches!(
            &s.items[1],
            Item::Tool {
                expanded: false,
                ..
            }
        ));
    }

    #[test]
    fn busy_status_line_shows_spinner_and_working() {
        let mut s = live();
        assert!(!s.status_line().contains("working"));
        s.fold(HarnessEvent::Text { text: "x".into() });
        assert!(s.status_line().contains("⠋ working"), "{}", s.status_line());
        s.tick();
        assert!(s.status_line().contains("⠙ working"), "{}", s.status_line());
    }

    #[test]
    fn collapsed_tool_shows_three_lines_and_rows_hit_test() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut s = live();
        s.items.push(Item::Tool {
            id: "t".into(),
            title: "run".into(),
            kind: "bash".into(),
            status: "done".into(),
            output: "l1\nl2\nl3\nl4".into(),
            expanded: false,
        });
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 10,
        };
        let backend = TestBackend::new(40, 10);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| {
            let _ = render(
                f,
                area,
                &theme,
                &s,
                &crate::composer::Composer::new(),
                false,
            );
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            text.contains("l1") && text.contains("l2") && text.contains("l3"),
            "{text}"
        );
        assert!(!text.contains("l4"), "collapsed hides 4th line:\n{text}");
        // Bottom-up chat places the 4-row tool block anchored at the bottom of
        // the transcript area; hit-test using its recorded row rect.
        let tool_y = s.tool_rows.borrow()[0].1.y;
        let pos = Position::new(3, tool_y);
        assert_eq!(s.tool_at(pos), Some(0));
        assert_eq!(s.item_at(pos), Some(0));
        assert_eq!(s.tool_at(Position::new(3, tool_y.saturating_add(5))), None);
    }

    #[test]
    fn notice_and_error_render_multiline_sanitized() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut s = live();
        s.items.push(Item::Notice("one\n\x1b[31mtwo\x1b[0m".into()));
        s.items.push(Item::Error("e1\ne2".into()));
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 12,
        };
        let backend = TestBackend::new(40, 12);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| {
            let _ = render(
                f,
                area,
                &theme,
                &s,
                &crate::composer::Composer::new(),
                false,
            );
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("one") && text.contains("two"), "{text}");
        assert!(text.contains("e1") && text.contains("e2"), "{text}");
        assert!(!text.contains('\x1b'), "escape leaked:\n{text:?}");
    }
    #[test]
    fn catalog_merge_keeps_nonempty_fields() {
        let mut s = live();
        s.fold(HarnessEvent::Catalog {
            models: vec![ModelInfo {
                id: "m1".into(),
                label: "M1".into(),
            }],
            modes: vec!["ask".into()],
            commands: vec![],
            config_options: vec![],
        });
        s.fold(HarnessEvent::Catalog {
            models: vec![],
            modes: vec![],
            commands: vec![CommandInfo {
                name: "compact".into(),
                description: "c".into(),
            }],
            config_options: vec![ConfigOptionInfo {
                id: "effort".into(),
                options: vec!["low".into()],
            }],
        });
        assert_eq!(s.catalog_models().len(), 1);
        assert_eq!(s.catalog_models()[0].id, "m1");
        assert_eq!(s.catalog_modes(), ["ask".to_string()].as_slice());
        assert_eq!(s.catalog_commands().len(), 1);
        assert_eq!(s.catalog_config_options().len(), 1);
        s.fold(HarnessEvent::RateLimits {
            windows: vec![RateWindow {
                label: "5h".into(),
                used_percent: 42.0,
                resets_at: None,
            }],
        });
        assert_eq!(s.rate_limits().len(), 1);
        assert_eq!(s.rate_limits()[0].label, "5h");
    }

    #[test]
    fn question_item_and_respond_marks_answer() {
        let (mut s, _sent, calls) = live_with_calls(Stub::default());
        s.fold(HarnessEvent::UserInputRequest {
            id: "q1".into(),
            questions: vec![QuestionInfo {
                header: "Pick".into(),
                question: "Which?".into(),
                options: vec![("a".into(), "A".into()), ("b".into(), "B".into())],
                multi_select: false,
            }],
        });
        assert_eq!(s.pending_user_input(), Some("q1"));
        match &s.items[0] {
            Item::Question { answer, .. } => assert_eq!(*answer, None),
            o => panic!("{o:?}"),
        }
        assert!(s.items[0].markdown().contains("Pick"));
        s.respond_user_input("q1", "a").unwrap();
        assert_eq!(s.pending_user_input(), None);
        match &s.items[0] {
            Item::Question { answer, .. } => assert_eq!(answer.as_deref(), Some("a")),
            o => panic!("{o:?}"),
        }
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "respond_user_input:q1:a")
        );
        // Long answers truncate.
        let (mut s2, _s, _c) = live_with_calls(Stub::default());
        s2.fold(HarnessEvent::UserInputRequest {
            id: "q2".into(),
            questions: vec![],
        });
        s2.respond_user_input("q2", &"x".repeat(100)).unwrap();
        match &s2.items[0] {
            Item::Question { answer, .. } => {
                assert!(answer.as_deref().unwrap().chars().count() <= 61)
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn compacted_and_rewound_notices() {
        let mut s = live();
        s.fold(HarnessEvent::Compacted {});
        s.fold(HarnessEvent::Rewound { turns: 2 });
        assert_eq!(s.items[0], Item::Notice("context compacted".into()));
        assert_eq!(s.items[1], Item::Notice("rewound 2 turn(s)".into()));
    }

    #[test]
    fn compact_fork_rollback_delegate_and_steer_queues_on_error() {
        let (mut s, _sent, calls) = live_with_calls(Stub::default());
        s.compact().unwrap();
        s.fork().unwrap();
        s.rollback(3).unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "compact".to_string(),
                "fork".to_string(),
                "rollback:3".to_string()
            ]
        );
        s.steer_submit("steer me").unwrap();
        assert!(calls.lock().unwrap().iter().any(|c| c == "steer:steer me"));
        assert_eq!(s.items.last(), Some(&Item::User("steer me".into())));
        let (mut s2, _sent2, _calls2) = live_with_calls(Stub {
            fail_steer: true,
            ..Default::default()
        });
        s2.steer_submit("queued steer").unwrap();
        assert_eq!(s2.queued.as_deref(), Some("queued steer"));
        assert_eq!(s2.items.last(), Some(&Item::User("queued steer".into())));
    }

    #[test]
    fn stop_and_clear_model() {
        let (mut s, _sent, calls) = live_with_calls(Stub::default());
        s.ensure_started().unwrap();
        s.cfg.model = Some("m1".into());
        s.busy = true;
        s.stop();
        assert!(!s.busy);
        assert!(calls.lock().unwrap().iter().any(|c| c == "stop"));
        s.clear_model().unwrap();
        assert_eq!(s.cfg.model, None);
        assert!(calls.lock().unwrap().iter().any(|c| c == "set_model:"));
        // Unsupported treated as Ok, cfg stays cleared.
        let (mut s2, _sent2, _c2) = live_with_calls(Stub {
            fail_model_unsupported: true,
            ..Default::default()
        });
        s2.ensure_started().unwrap();
        s2.cfg.model = Some("m1".into());
        s2.clear_model().unwrap();
        assert_eq!(s2.cfg.model, None);
    }

    #[test]
    fn transcript_selection_plain_text_and_offsets() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut s = live();
        s.items.push(Item::User("hello world".into()));
        s.items.push(Item::Agent("foo\nbar baz".into()));
        s.items.push(Item::Reasoning("think hard".into()));
        s.items.push(Item::Tool {
            id: "t".into(),
            title: "run tests".into(),
            kind: "bash".into(),
            status: "done".into(),
            output: "3 passed".into(),
            expanded: false,
        });
        let area = Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 14,
        };
        let mut term = Terminal::new(TestBackend::new(60, 14)).unwrap();
        term.draw(|f| {
            let _ = render(
                f,
                area,
                &theme,
                &s,
                &crate::composer::Composer::new(),
                false,
            );
        })
        .unwrap();
        // Plain text: items joined by '\n', decorative prefixes gone.
        assert_eq!(
            s.plain_text.borrow().as_str(),
            "hello world\nfoo\nbar baz\nthink hard\nrun tests done bash\n3 passed"
        );
        // Bottom-up layout anchors the 9 visual rows above the composer;
        // read row 0's rendered y and offset from there.
        let y0 = s.vis_lines.borrow()[0].rect.y;
        s.sel_set(Position::new(1 + 2 + 6, y0));
        assert_eq!(s.selected_text(), None, "anchor alone is empty");
        s.sel_extend(Position::new(1 + 3, y0 + 3));
        assert_eq!(s.selected_text().as_deref(), Some("world\nfoo\nbar"));
        // Backwards extension orders the offsets around the anchor (6).
        s.sel_extend(Position::new(1 + 2 + 1, y0));
        assert_eq!(s.selected_text().as_deref(), Some("ello "));
        s.sel_clear();
        assert_eq!(s.sel, None);
        assert_eq!(s.selected_text(), None);
    }

    #[test]
    fn sticky_top_prompt_bar_appears_when_prompt_scrolls_off() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::new(true);
        let mut s = live();
        s.items.push(Item::User("build the sticky prompt bar".into()));
        let long_reply = (0..25)
            .map(|i| format!("line {i} of a long assistant response"))
            .collect::<Vec<_>>()
            .join("\n");
        s.items.push(Item::Agent(long_reply));
        let composer = crate::composer::Composer::new();
        let mut term = Terminal::new(TestBackend::new(60, 12)).unwrap();
        term.draw(|f| {
            let _ = render(f, f.area(), &theme, &s, &composer, true);
        })
        .unwrap();
        let top_row: String = (0..60)
            .map(|x| term.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(
            top_row.contains("build the sticky prompt bar") && top_row.contains('↑'),
            "expected sticky prompt bar on row 0, got: {top_row:?}"
        );
    }

    #[test]
    fn clear_transcript_keeps_usage_and_catalog() {
        let mut s = live();
        s.fold(HarnessEvent::Catalog {
            models: vec![ModelInfo {
                id: "m1".into(),
                label: "M1".into(),
            }],
            modes: vec![],
            commands: vec![],
            config_options: vec![],
        });
        s.fold(HarnessEvent::Usage(UsageSnapshot {
            prompt_tokens: 7,
            ..Default::default()
        }));
        s.items.push(Item::Agent("hi".into()));
        s.scroll = 4;
        s.queued = Some("later".into());
        s.sel = Some((0, 2));
        s.clear_transcript();
        assert!(s.items.is_empty());
        assert_eq!(s.scroll, 0);
        assert_eq!(s.queued, None);
        assert_eq!(s.sel, None);
        assert_eq!(s.usage.prompt_tokens, 7);
        assert_eq!(s.catalog_models().len(), 1);
    }

    #[test]
    fn set_mode_name_passes_native_mode_through() {
        let mut s = live();
        s.set_mode_name("plan").unwrap();
        assert_eq!(s.cfg.mode.as_deref(), Some("plan"));
        s.set_mode_name("agent").unwrap();
        assert_eq!(s.cfg.mode.as_deref(), Some("agent"));
        s.set_mode_name("").unwrap();
        assert_eq!(s.cfg.mode, None);
    }
}
