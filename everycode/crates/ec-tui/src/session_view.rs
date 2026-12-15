//! Live harness session: transcript items folded from `HarnessEvent`s, the
//! composer, and the status strip. Layout follows OpenCode's session route.

use crate::theme::Theme;
use ec_harness::{
    Effort, HarnessAdapter, HarnessEvent, Mode, SessionConfig, SessionHandle, UsageSnapshot,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};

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
        }
    }
    pub fn markdown(&self) -> String {
        match self {
            Item::User(t) => format!("> {t}"),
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
    pub pending_seed: Option<String>,
    pub busy: bool,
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
            pending_seed,
            busy: false,
        }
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
            Err(e) => {
                self.items.push(Item::Error(e.to_string()));
                self.busy = false;
            }
        }
    }

    /// Push the user turn, start if needed, and send.
    pub fn submit(&mut self, text: &str) {
        self.items.push(Item::User(text.to_string()));
        if self.ensure_started().is_ok() {
            self.send_raw(text);
        }
    }

    pub fn fold(&mut self, ev: HarnessEvent) {
        match ev {
            HarnessEvent::SessionStarted { id } => {
                self.handle = Some(SessionHandle { id });
            }
            HarnessEvent::Text { text } => {
                self.busy = true;
                match self.items.last_mut() {
                    Some(Item::Agent(s)) => s.push_str(&text),
                    _ => self.items.push(Item::Agent(text)),
                }
            }
            HarnessEvent::Reasoning { text } => match self.items.last_mut() {
                Some(Item::Reasoning(s)) => s.push_str(&text),
                _ => self.items.push(Item::Reasoning(text)),
            },
            HarnessEvent::ToolCall {
                id,
                title,
                kind,
                status,
            } => {
                self.items.push(Item::Tool {
                    id,
                    title,
                    kind,
                    status,
                    output: String::new(),
                    expanded: false,
                });
            }
            HarnessEvent::ToolResult { id, output } => {
                if let Some(Item::Tool { output: out, .. }) = self
                    .items
                    .iter_mut()
                    .rev()
                    .find(|it| matches!(it, Item::Tool { id: tid, .. } if *tid == id))
                {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&output);
                } else {
                    self.items.push(Item::Tool {
                        id,
                        title: String::new(),
                        kind: String::new(),
                        status: "done".into(),
                        output,
                        expanded: false,
                    });
                }
            }
            HarnessEvent::Usage(u) => self.usage = u,
            HarnessEvent::ApprovalRequest { id, title, options } => {
                self.items.push(Item::Approval {
                    id,
                    title,
                    options,
                    resolved: None,
                });
            }
            HarnessEvent::Done { stop } => {
                self.busy = false;
                self.items.push(Item::Notice(format!("done ({stop})")));
            }
            HarnessEvent::Error { message } => {
                self.busy = false;
                self.items.push(Item::Error(message));
            }
            HarnessEvent::Notice { message } => self.items.push(Item::Notice(message)),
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

    pub fn toggle_last_tool(&mut self) -> bool {
        if let Some(Item::Tool { expanded, .. }) = self
            .items
            .iter_mut()
            .rev()
            .find(|it| matches!(it, Item::Tool { .. }))
        {
            *expanded = !*expanded;
            true
        } else {
            false
        }
    }

    pub fn set_model(&mut self, model: &str) -> Result<(), String> {
        self.cfg.model = Some(model.to_string());
        let Some(id) = self.session_id() else {
            return Ok(());
        };
        self.adapter
            .set_model(&id, model)
            .map_err(|e| e.to_string())
    }
    pub fn set_effort(&mut self, effort: Effort) -> Result<(), String> {
        self.cfg.effort = effort;
        let Some(id) = self.session_id() else {
            return Ok(());
        };
        self.adapter
            .set_effort(&id, effort)
            .map_err(|e| e.to_string())
    }
    pub fn set_mode(&mut self, mode: Mode) -> Result<(), String> {
        self.cfg.mode = mode;
        let Some(id) = self.session_id() else {
            return Ok(());
        };
        self.adapter.set_mode(&id, mode).map_err(|e| e.to_string())
    }
    pub fn interrupt(&mut self) -> Result<(), String> {
        let Some(id) = self.session_id() else {
            return Ok(());
        };
        self.busy = false;
        self.adapter.interrupt(&id).map_err(|e| e.to_string())
    }

    pub fn status_line(&self) -> String {
        let cost = self
            .usage
            .cost_usd
            .map(|c| format!("${c:.2}"))
            .unwrap_or_else(|| "—".into());
        format!(
            "{} · {} · {} · {} · {} in / {} out tok · {}",
            self.cfg.kind.as_str(),
            self.cfg.model.as_deref().unwrap_or("default"),
            self.cfg.effort.as_str(),
            self.cfg.mode.as_str(),
            self.usage.prompt_tokens,
            self.usage.completion_tokens,
            cost
        )
    }
}

fn item_lines(item: &Item, theme: &Theme) -> Vec<Line<'static>> {
    match item {
        Item::User(t) => t
            .lines()
            .map(|l| Line::from(Span::styled(format!("› {l}"), theme.fg())))
            .collect(),
        Item::Agent(t) => t
            .lines()
            .map(|l| Line::from(Span::styled(l.to_string(), theme.fg())))
            .collect(),
        Item::Reasoning(t) => t
            .lines()
            .map(|l| Line::from(Span::styled(format!("∴ {l}"), theme.dim())))
            .collect(),
        Item::Tool {
            title,
            kind,
            status,
            output,
            expanded,
            ..
        } => {
            let mut v = vec![Line::from(vec![
                Span::styled("▸ ", theme.purple()),
                Span::styled(title.clone(), theme.fg()),
                Span::styled(format!(" [{status}]"), theme.dim()),
                Span::styled(format!(" {kind}"), theme.dim()),
            ])];
            if *expanded {
                v.extend(
                    output
                        .lines()
                        .map(|l| Line::from(Span::styled(format!("  {l}"), theme.dim()))),
                );
            } else if let Some(first) = output.lines().next() {
                v.push(Line::from(Span::styled(format!("  {first}"), theme.dim())));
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
                format!("Approval: {title}"),
                theme.purple().add_modifier(Modifier::BOLD),
            ))];
            match resolved {
                Some(d) => v.push(Line::from(Span::styled(format!("  → {d}"), theme.dim()))),
                None => {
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
        Item::Notice(t) => vec![Line::from(Span::styled(t.clone(), theme.dim()))],
        Item::Error(t) => vec![Line::from(Span::styled(format!("error: {t}"), theme.red()))],
    }
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    session: &LiveSession,
    composer: &str,
    show_composer: bool,
) {
    let layout = if show_composer {
        Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(area)
    } else {
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(area)
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    for item in &session.items {
        if !lines.is_empty() {
            lines.push(Line::from(""));
        }
        lines.extend(item_lines(item, theme));
    }
    let height = layout[0].height.min(lines.len() as u16);
    let visible = &lines[lines.len().saturating_sub(height as usize)..];
    frame.render_widget(Clear, layout[0]);
    frame.render_widget(
        Paragraph::new(visible.to_vec())
            .block(Block::new().style(Style::new().bg(theme.c(theme.bg))))
            .wrap(Wrap { trim: false }),
        layout[0],
    );
    if show_composer {
        let box_area = layout[1];
        frame.render_widget(Clear, box_area);
        frame.render_widget(
            Paragraph::new(format!("{composer}▏"))
                .block(
                    Block::new()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(theme.purple())
                        .title(" message · /commands · @file "),
                )
                .wrap(Wrap { trim: false }),
            box_area,
        );
        frame.render_widget(
            Paragraph::new(Span::styled(session.status_line(), theme.blue())),
            layout[2],
        );
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(session.status_line(), theme.dim())),
            layout[1],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ec_context::HarnessId;
    use ec_harness::{Capabilities, HarnessError};

    struct Stub;
    impl HarnessAdapter for Stub {
        fn kind(&self) -> HarnessId {
            HarnessId::Claude
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn start_session(&mut self, _cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
            Ok(SessionHandle {
                id: ec_harness::SessionId("s1".into()),
            })
        }
        fn send_prompt(
            &mut self,
            _id: &ec_harness::SessionId,
            _t: &str,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_model(&mut self, _i: &ec_harness::SessionId, _m: &str) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_effort(
            &mut self,
            _i: &ec_harness::SessionId,
            _e: Effort,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_mode(&mut self, _i: &ec_harness::SessionId, _m: Mode) -> Result<(), HarnessError> {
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
    }

    fn live() -> LiveSession {
        LiveSession::new(
            Box::new(Stub),
            SessionConfig::new(HarnessId::Claude, "."),
            None,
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
    fn done_and_error_clear_busy() {
        let mut s = live();
        s.fold(HarnessEvent::Text { text: "x".into() });
        assert!(s.busy);
        s.fold(HarnessEvent::Done {
            stop: "end_turn".into(),
        });
        assert!(!s.busy);
    }
}
