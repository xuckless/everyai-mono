//! `everycode run`: one prompt, without the interface.

use std::collections::HashMap;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use ec_harness::{
    Approval, Choice, Decision, FileChange, HarnessAdapter, HarnessError, HarnessEvent,
    SessionConfig, ToolInput, ToolOutput, ToolStatus, ToolUpdate, TurnOutcome, Usage,
};
use serde_json::{Value, json};

use crate::output::{DIM, Paint, RED, YELLOW, line};

pub const FAILED: i32 = 1;
pub const INTERRUPTED: i32 = 130;

/// How long an interrupted turn has to end before the harness is just stopped.
const GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);
const TOOL_COLS: usize = 120;

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub prompt: String,
    pub json: bool,
    pub yes: bool,
    pub timeout: Option<Duration>,
    /// Both streams are one screen: keep notices off the answer's line.
    pub screen: bool,
    /// Colour for stderr.
    pub paint: Paint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Running,
    /// Asked to stop; this is the exit code, whatever the harness answers.
    Interrupting {
        code: i32,
        until: Instant,
    },
    Over(i32),
}

/// Drive one turn and stop the harness. `signalled` says whether Ctrl+C or a
/// termination request has arrived since it was last asked. Returns the exit
/// code.
pub fn run(
    adapter: &mut dyn HarnessAdapter,
    cfg: SessionConfig,
    options: &Options,
    signalled: &mut dyn FnMut() -> bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut session = Session {
        options,
        out,
        err,
        turn: Turn::Running,
        tools: HashMap::new(),
        block: None,
        tail: 0,
        usage: None,
        broken: None,
    };
    let started = adapter
        .start(cfg)
        .and_then(|()| adapter.send_prompt(&options.prompt));
    match started {
        Ok(()) => session.drive(adapter, signalled),
        Err(e) => session.fail(&e.to_string()),
    }
    adapter.stop();
    session.finish()
}

struct Session<'a> {
    options: &'a Options,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    turn: Turn,
    tools: HashMap<String, Tool>,
    /// The block of assistant text being written.
    block: Option<String>,
    /// Newlines the text written so far ends with, up to two.
    tail: usize,
    usage: Option<Usage>,
    /// Why stdout stopped taking writes.
    broken: Option<io::Error>,
}

#[derive(Default)]
struct Tool {
    name: String,
    input: String,
    /// The status last shown; `None` before the first line.
    shown: Option<ToolStatus>,
}

impl Session<'_> {
    fn drive(&mut self, adapter: &mut dyn HarnessAdapter, signalled: &mut dyn FnMut() -> bool) {
        // A timeout too far off to represent is no timeout.
        let deadline = self
            .options
            .timeout
            .and_then(|t| Instant::now().checked_add(t));
        loop {
            if signalled() {
                match self.turn {
                    Turn::Running => self.interrupt(adapter, INTERRUPTED),
                    // Asked twice: don't wait for the harness.
                    _ => self.turn = Turn::Over(INTERRUPTED),
                }
            }
            for event in adapter.poll_events() {
                // Nothing more is allowed once nobody is reading.
                if self.broken.is_none() {
                    self.event(adapter, event);
                }
            }
            if self.broken.is_some() || matches!(self.turn, Turn::Over(_)) {
                return;
            }
            match self.turn {
                Turn::Running if deadline.is_some_and(|d| Instant::now() >= d) => {
                    let secs = self.options.timeout.unwrap_or_default().as_secs();
                    self.note(RED, &format!("timed out after {secs} s"));
                    self.interrupt(adapter, FAILED);
                }
                Turn::Interrupting { code, until } if Instant::now() >= until => {
                    self.turn = Turn::Over(code);
                }
                _ => thread::sleep(POLL),
            }
        }
    }

    fn interrupt(&mut self, adapter: &mut dyn HarnessAdapter, code: i32) {
        self.turn = match adapter.interrupt() {
            Ok(()) => Turn::Interrupting {
                code,
                until: Instant::now() + GRACE,
            },
            Err(_) => Turn::Over(code),
        };
    }

    /// End the turn, unless an interrupt already decided how it ends.
    fn over(&mut self, code: i32) {
        self.turn = Turn::Over(match self.turn {
            Turn::Running => code,
            Turn::Interrupting { code, .. } | Turn::Over(code) => code,
        });
    }

    fn fail(&mut self, why: &str) {
        self.note(RED, &format!("error: {why}"));
        self.over(FAILED);
    }

    /// A line on stderr.
    fn note(&mut self, color: &str, text: &str) {
        if self.options.screen && self.tail == 0 && self.block.is_some() {
            let _ = writeln!(self.err);
        }
        let _ = writeln!(self.err, "{}", self.options.paint.on(color, text));
    }

    /// A line about the turn, which JSON output already carries as an event.
    fn progress(&mut self, color: &str, text: &str) {
        if !self.options.json {
            self.note(color, text);
        }
    }

    fn write(&mut self, text: &str) {
        let written = self
            .out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush());
        if let Err(e) = written {
            self.broken.get_or_insert(e);
        }
    }

    fn text(&mut self, block: String, text: &str) {
        if text.is_empty() {
            return;
        }
        // A new block is a new paragraph.
        if self.block.as_ref().is_some_and(|b| *b != block) {
            self.write(&"\n\n"[self.tail..]);
            self.tail = 2;
        }
        self.block = Some(block);
        let newlines = text.len() - text.trim_end_matches('\n').len();
        self.tail = if newlines == text.len() {
            self.tail + newlines
        } else {
            newlines
        }
        .min(2);
        self.write(text);
    }

    fn event(&mut self, adapter: &mut dyn HarnessAdapter, event: HarnessEvent) {
        if self.options.json {
            let text = format!("{}\n", to_json(&event));
            self.write(&text);
        }
        match event {
            HarnessEvent::Text { block, text } if !self.options.json => self.text(block, &text),
            HarnessEvent::SessionStarted(id) => {
                self.progress(DIM, &format!("session {}", line(&id.0, TOOL_COLS)));
            }
            HarnessEvent::Tool(update) => self.tool(update),
            HarnessEvent::ApprovalRequest(approval) => self.approve(adapter, &approval),
            HarnessEvent::QuestionRequest { id, questions } => {
                let asked: Vec<&str> = questions.iter().map(|q| q.question.as_str()).collect();
                let asked = line(&asked.join(" / "), TOOL_COLS);
                self.note(YELLOW, &format!("declined a question: {asked}"));
                let answered = adapter.respond_question(&id, None);
                self.answered(adapter, answered);
            }
            HarnessEvent::Usage(usage) => self.usage = Some(usage),
            HarnessEvent::Notice(text) | HarnessEvent::Retrying(text) => {
                self.progress(YELLOW, &line(&text, usize::MAX));
            }
            HarnessEvent::Compacted => self.progress(DIM, "context compacted"),
            HarnessEvent::TurnEnded(outcome) => match outcome {
                TurnOutcome::Completed => self.over(0),
                TurnOutcome::Interrupted => self.over(INTERRUPTED),
                TurnOutcome::Stopped(why) => {
                    self.progress(YELLOW, &format!("stopped: {}", line(&why, usize::MAX)));
                    self.over(0);
                }
                TurnOutcome::Failed(why) => self.fail(&line(&why, usize::MAX)),
            },
            // A turn that already ended keeps its result.
            HarnessEvent::Exited(why) if self.turn == Turn::Running => {
                let why = line(&why, usize::MAX);
                let colon = if why.is_empty() { "" } else { ": " };
                self.fail(&format!("the harness exited mid-turn{colon}{why}"));
            }
            HarnessEvent::Exited(_) => self.over(FAILED),
            _ => {}
        }
    }

    /// A harness left waiting would wait for ever, so a lost answer ends the
    /// turn.
    fn answered(&mut self, adapter: &mut dyn HarnessAdapter, result: Result<(), HarnessError>) {
        if let Err(e) = result {
            self.note(
                RED,
                &format!("error: the answer didn't reach the harness: {e}"),
            );
            self.interrupt(adapter, FAILED);
        }
    }

    /// Nobody can be asked: `--yes` allows this once, otherwise refuse.
    fn approve(&mut self, adapter: &mut dyn HarnessAdapter, approval: &Approval) {
        let option = |want| approval.options.iter().find(|o| o.decision == want);
        let allow = self.options.yes.then(|| option(Decision::Allow)).flatten();
        let input = approval.input.as_ref().map_or(String::new(), summary);
        let what = line(&format!("{} {input}", approval.title), TOOL_COLS);
        let Some(chosen) = allow.or_else(|| option(Decision::Deny)) else {
            self.note(
                RED,
                &format!("error: can't refuse, so interrupting: {what}"),
            );
            return self.interrupt(adapter, FAILED);
        };
        let said = match (chosen.decision, self.options.yes) {
            (Decision::Deny, false) => format!("denied (--yes allows): {what}"),
            (Decision::Deny, true) => format!("denied (no way to allow only once): {what}"),
            _ => format!("allowed once: {what}"),
        };
        self.note(YELLOW, &said);
        let answered = adapter.respond_approval(&approval.id, &chosen.id);
        self.answered(adapter, answered);
    }

    fn tool(&mut self, update: ToolUpdate) {
        let tool = self.tools.entry(update.id).or_default();
        if let Some(name) = update.name {
            tool.name = name;
        }
        if let Some(input) = &update.input {
            tool.input = summary(input);
        }
        let status = update.status.or(tool.shown).unwrap_or_default();
        let mark = match (tool.shown, status) {
            // Announced once there is something to say.
            (None, ToolStatus::Running) if tool.input.is_empty() => return,
            (None, ToolStatus::Running | ToolStatus::Done) => "▸",
            (Some(old), _) if old == status => return,
            (_, ToolStatus::Failed) => "✗ failed:",
            (_, ToolStatus::Cancelled) => "✗ cancelled:",
            _ => {
                tool.shown = Some(status);
                return;
            }
        };
        tool.shown = Some(status);
        // Some harnesses title a call with its subject.
        let input = if tool.name.contains(&tool.input) {
            ""
        } else {
            &tool.input
        };
        let text = line(&format!("{mark} {} {input}", tool.name), TOOL_COLS);
        self.progress(DIM, &text);
    }

    fn finish(mut self) -> i32 {
        if self.block.is_some() && self.tail == 0 {
            self.write("\n");
        }
        if let Some(u) = self.usage {
            let cost = u.cost_usd.map_or(String::new(), |c| format!(" · ${c:.4}"));
            let text = format!(
                "tokens: {} in · {} out · {} cached{cost}",
                u.input_tokens, u.output_tokens, u.cache_read_tokens
            );
            self.progress(DIM, &text);
        }
        match (self.broken.take(), self.turn) {
            // The reader went away (`| head`): nothing to report.
            (Some(e), _) if e.kind() == io::ErrorKind::BrokenPipe => 0,
            (Some(e), _) => {
                self.note(RED, &format!("error: can't write the output: {e}"));
                FAILED
            }
            (None, Turn::Over(code)) => code,
            (None, Turn::Interrupting { code, .. }) => code,
            (None, Turn::Running) => FAILED,
        }
    }
}

fn summary(input: &ToolInput) -> String {
    match input {
        ToolInput::Command(s) | ToolInput::Path(s) | ToolInput::Text(s) => s.clone(),
        ToolInput::Changes(changes) => {
            let paths: Vec<&str> = changes.iter().map(|c| c.path()).collect();
            paths.join(", ")
        }
    }
}

fn input_json(input: &ToolInput) -> Value {
    match input {
        ToolInput::Command(s) => json!({"command": s}),
        ToolInput::Path(s) => json!({"path": s}),
        ToolInput::Text(s) => json!({"text": s}),
        ToolInput::Changes(changes) => json!({"changes": changes.iter().map(|c| match c {
            FileChange::Replace { path, old, new } => json!({"path": path, "old": old, "new": new}),
            FileChange::Patch { path, diff } => json!({"path": path, "diff": diff}),
        }).collect::<Vec<_>>()}),
    }
}

/// The `--json` form of an event: `type` names it, absent fields are unchanged.
fn to_json(event: &HarnessEvent) -> Value {
    use HarnessEvent as E;
    let choices = |list: &[Choice]| -> Vec<Value> {
        list.iter()
            .map(|c| json!({"id": c.id, "label": c.label, "description": c.description}))
            .collect()
    };
    match event {
        E::SessionStarted(id) => json!({"type": "session_started", "id": id.0}),
        E::TurnStarted => json!({"type": "turn_started"}),
        E::TurnEnded(outcome) => {
            let (outcome, reason) = match outcome {
                TurnOutcome::Completed => ("completed", None),
                TurnOutcome::Interrupted => ("interrupted", None),
                TurnOutcome::Stopped(why) => ("stopped", Some(why)),
                TurnOutcome::Failed(why) => ("failed", Some(why)),
            };
            json!({"type": "turn_ended", "outcome": outcome, "reason": reason})
        }
        E::Exited(why) => json!({"type": "exited", "reason": why}),
        E::Text { block, text } => json!({"type": "text", "block": block, "text": text}),
        E::Reasoning { block, text } => json!({"type": "reasoning", "block": block, "text": text}),
        E::Tool(t) => {
            let output = t.output.as_ref().map(|o| match o {
                ToolOutput::Append(s) => json!({"append": s}),
                ToolOutput::Replace(s) => json!({"replace": s}),
            });
            let mut value = json!({
                "type": "tool",
                "id": t.id,
                "name": t.name,
                "kind": t.kind.map(|k| format!("{k:?}").to_lowercase()),
                "input": t.input.as_ref().map(input_json),
                "status": t.status.map(|s| format!("{s:?}").to_lowercase()),
                "output": output,
                "parent": t.parent,
            });
            if let Value::Object(fields) = &mut value {
                fields.retain(|_, v| !v.is_null());
            }
            value
        }
        E::Todos(todos) => json!({"type": "todos", "todos": todos.iter().map(|t| {
            json!({"text": t.text, "status": format!("{:?}", t.status).to_lowercase()})
        }).collect::<Vec<_>>()}),
        E::ApprovalRequest(a) => json!({
            "type": "approval_request",
            "id": a.id,
            "tool_id": a.tool_id,
            "title": a.title,
            "input": a.input.as_ref().map(input_json),
            "reason": a.reason,
        }),
        E::RequestClosed(id) => json!({"type": "request_closed", "id": id}),
        E::QuestionRequest { id, questions } => json!({
            "type": "question_request",
            "id": id,
            "questions": questions.iter().map(|q| json!({
                "id": q.id,
                "header": q.header,
                "question": q.question,
                "options": choices(&q.options),
                "multi_select": q.multi_select,
            })).collect::<Vec<_>>(),
        }),
        E::Usage(u) => json!({
            "type": "usage",
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
            "cache_read_tokens": u.cache_read_tokens,
            "cache_write_tokens": u.cache_write_tokens,
            "cost_usd": u.cost_usd,
            "context_window": u.context_window,
            "context_used": u.context_used,
        }),
        E::RateLimits(windows) => json!({"type": "rate_limits", "windows": windows.iter().map(|w| {
            json!({"label": w.label, "used_percent": w.used_percent, "resets_at": w.resets_at})
        }).collect::<Vec<_>>()}),
        E::Catalog(c) => json!({
            "type": "catalog",
            "models": c.models.iter().map(|m| json!({
                "id": m.id,
                "label": m.label,
                "description": m.description,
                "efforts": m.efforts,
            })).collect::<Vec<_>>(),
            "modes": choices(&c.modes),
            "efforts": c.efforts,
            "commands": choices(&c.commands),
        }),
        E::ModelChanged(model) => json!({"type": "model_changed", "model": model}),
        E::ModeChanged(mode) => json!({"type": "mode_changed", "mode": mode}),
        E::EffortChanged(effort) => json!({"type": "effort_changed", "effort": effort}),
        E::Compacted => json!({"type": "compacted"}),
        E::Rewound { turns } => json!({"type": "rewound", "turns": turns}),
        E::Notice(text) => json!({"type": "notice", "text": text}),
        E::Retrying(text) => json!({"type": "retrying", "text": text}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ec_harness::{
        Answer, ApprovalOption, Capabilities, HarnessId, Question, SessionId, ToolKind,
    };
    use std::collections::VecDeque;

    /// Plays one batch of events per poll, and records what it was told.
    #[derive(Default)]
    struct Fake {
        batches: VecDeque<Vec<HarnessEvent>>,
        /// Played once interrupted.
        after_interrupt: Vec<HarnessEvent>,
        refuse_start: Option<&'static str>,
        calls: Vec<String>,
    }

    impl HarnessAdapter for Fake {
        fn kind(&self) -> HarnessId {
            HarnessId::Claude
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn start(&mut self, _: SessionConfig) -> Result<(), HarnessError> {
            match self.refuse_start {
                Some(why) => Err(HarnessError::Spawn(why.into())),
                None => Ok(()),
            }
        }
        fn probe(&mut self, _: SessionConfig) -> Result<(), HarnessError> {
            unreachable!("run never probes")
        }
        fn poll_events(&mut self) -> Vec<HarnessEvent> {
            self.batches.pop_front().unwrap_or_default()
        }
        fn send_prompt(&mut self, text: &str) -> Result<(), HarnessError> {
            self.calls.push(format!("prompt {text}"));
            Ok(())
        }
        fn interrupt(&mut self) -> Result<(), HarnessError> {
            self.calls.push("interrupt".into());
            self.batches
                .push_back(std::mem::take(&mut self.after_interrupt));
            Ok(())
        }
        fn respond_approval(&mut self, req: &str, option: &str) -> Result<(), HarnessError> {
            self.calls.push(format!("approval {req} {option}"));
            Ok(())
        }
        fn respond_question(
            &mut self,
            req: &str,
            answers: Option<&[Answer]>,
        ) -> Result<(), HarnessError> {
            self.calls
                .push(format!("question {req} {}", answers.is_some()));
            Ok(())
        }
        fn stop(&mut self) {
            self.calls.push("stop".into());
        }
    }

    struct Ran {
        code: i32,
        out: String,
        err: String,
        calls: Vec<String>,
    }

    /// `signal_at` is the poll, counted from 0, before which Ctrl+C arrives.
    fn play(mut fake: Fake, options: Options, signal_at: Option<usize>) -> Ran {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut polls = 0;
        let mut signalled = || {
            polls += 1;
            signal_at == Some(polls - 1)
        };
        let cfg = SessionConfig::new(HarnessId::Claude, "/tmp");
        let code = run(&mut fake, cfg, &options, &mut signalled, &mut out, &mut err);
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            calls: fake.calls,
        }
    }

    fn text(block: &str, text: &str) -> HarnessEvent {
        HarnessEvent::Text {
            block: block.into(),
            text: text.into(),
        }
    }

    fn ended(outcome: TurnOutcome) -> HarnessEvent {
        HarnessEvent::TurnEnded(outcome)
    }

    fn approval(decisions: &[Decision]) -> HarnessEvent {
        HarnessEvent::ApprovalRequest(Approval {
            id: "a1".into(),
            tool_id: None,
            title: "Run a command".into(),
            input: Some(ToolInput::Command("rm\n-rf x".into())),
            reason: None,
            options: decisions
                .iter()
                .map(|&decision| ApprovalOption {
                    id: format!("{decision:?}"),
                    label: String::new(),
                    decision,
                })
                .collect(),
        })
    }

    fn fake(events: Vec<HarnessEvent>) -> Fake {
        Fake {
            batches: VecDeque::from([events]),
            ..Fake::default()
        }
    }

    #[test]
    fn answer_streams_as_it_arrives() {
        let tool = |status, input: Option<&str>| {
            HarnessEvent::Tool(ToolUpdate {
                id: "t".into(),
                name: Some("Bash".into()),
                kind: Some(ToolKind::Shell),
                input: input.map(|i| ToolInput::Command(i.into())),
                status,
                ..ToolUpdate::default()
            })
        };
        let ran = play(
            fake(vec![
                HarnessEvent::SessionStarted(SessionId("s1".into())),
                text("a", "Hel"),
                text("a", "lo\n"),
                tool(None, None),
                tool(None, Some("cargo test")),
                tool(Some(ToolStatus::Running), None),
                tool(Some(ToolStatus::Failed), None),
                text("b", "Done"),
                HarnessEvent::Usage(Usage {
                    input_tokens: 3,
                    cost_usd: Some(0.5),
                    ..Usage::default()
                }),
                ended(TurnOutcome::Completed),
            ]),
            Options {
                prompt: "hi".into(),
                ..Options::default()
            },
            None,
        );
        assert_eq!(ran.code, 0);
        assert_eq!(ran.out, "Hello\n\nDone\n");
        assert_eq!(
            ran.err,
            "session s1\n▸ Bash cargo test\n✗ failed: Bash cargo test\ntokens: 3 in · 0 out · 0 cached · $0.5000\n"
        );
        assert_eq!(ran.calls, ["prompt hi", "stop"]);
    }

    #[test]
    fn approvals_are_never_allowed_for_good() {
        use Decision::{Allow, AllowAlways, Deny};
        for (yes, offered, call, says) in [
            (
                false,
                &[Allow, Deny][..],
                "approval a1 Deny",
                "denied (--yes allows)",
            ),
            (
                true,
                &[AllowAlways, Allow, Deny],
                "approval a1 Allow",
                "allowed once",
            ),
            (
                true,
                &[AllowAlways, Deny],
                "approval a1 Deny",
                "no way to allow only once",
            ),
            (false, &[Allow], "interrupt", "can't refuse"),
            (true, &[AllowAlways], "interrupt", "can't refuse"),
        ] {
            let mut harness = fake(vec![approval(offered)]);
            harness
                .batches
                .push_back(vec![ended(TurnOutcome::Completed)]);
            harness.after_interrupt = vec![ended(TurnOutcome::Interrupted)];
            let options = Options {
                yes,
                ..Options::default()
            };
            let ran = play(harness, options, None);
            assert_eq!(ran.calls[1], call, "{offered:?}");
            assert!(ran.err.contains(says), "{}", ran.err);
            assert!(ran.err.contains("Run a command rm -rf x"), "{}", ran.err);
            assert_eq!(ran.code, i32::from(call == "interrupt"));
        }
    }

    #[test]
    fn questions_are_declined() {
        let ask = HarnessEvent::QuestionRequest {
            id: "q1".into(),
            questions: vec![Question {
                id: "0".into(),
                header: String::new(),
                question: "Which one?".into(),
                options: Vec::new(),
                multi_select: false,
            }],
        };
        let ran = play(
            fake(vec![ask, ended(TurnOutcome::Completed)]),
            Options::default(),
            None,
        );
        assert_eq!(ran.calls[1], "question q1 false");
        assert_eq!(ran.err, "declined a question: Which one?\n");
    }

    #[test]
    fn every_ending_has_its_exit_code_and_stops_the_harness() {
        let exited = |why: &str| HarnessEvent::Exited(why.into());
        let failed = |why: &str| ended(TurnOutcome::Failed(why.into()));
        let stopped = ended(TurnOutcome::Stopped("token limit".into()));
        for (name, events, code, says) in [
            ("completed", vec![ended(TurnOutcome::Completed)], 0, ""),
            ("stopped", vec![stopped], 0, "stopped: token limit"),
            ("failed", vec![failed("boom")], FAILED, "error: boom"),
            (
                "interrupted",
                vec![ended(TurnOutcome::Interrupted)],
                INTERRUPTED,
                "",
            ),
            (
                "failed then exit",
                vec![failed("died"), exited("status 1")],
                FAILED,
                "error: died",
            ),
            (
                "exit alone",
                vec![exited("status 9")],
                FAILED,
                "exited mid-turn: status 9",
            ),
            (
                "exit after completion",
                vec![ended(TurnOutcome::Completed), exited("")],
                0,
                "",
            ),
        ] {
            let ran = play(fake(events), Options::default(), None);
            assert_eq!(ran.code, code, "{name}");
            assert!(ran.err.contains(says), "{name}: {}", ran.err);
            assert_eq!(ran.calls.last().unwrap(), "stop", "{name}");
        }
        let refused = Fake {
            refuse_start: Some("install claude first"),
            ..Fake::default()
        };
        let ran = play(refused, Options::default(), None);
        assert_eq!(
            (ran.code, ran.calls.as_slice()),
            (FAILED, &["stop".to_owned()][..])
        );
        assert!(ran.err.contains("install claude first"), "{}", ran.err);
    }

    #[test]
    fn interrupt_and_timeout() {
        let timeout = Some(Duration::ZERO);
        // Ctrl+C wins even when the harness then reports a failure or success.
        for (signal_at, timeout, answer, code) in [
            (
                Some(0),
                None,
                vec![ended(TurnOutcome::Interrupted)],
                INTERRUPTED,
            ),
            (
                Some(0),
                None,
                vec![ended(TurnOutcome::Completed)],
                INTERRUPTED,
            ),
            (
                Some(0),
                None,
                vec![HarnessEvent::Exited("killed".into())],
                INTERRUPTED,
            ),
            (None, timeout, vec![ended(TurnOutcome::Interrupted)], FAILED),
        ] {
            let harness = Fake {
                after_interrupt: answer,
                ..Fake::default()
            };
            let options = Options {
                timeout,
                ..Options::default()
            };
            let ran = play(harness, options, signal_at);
            assert_eq!(ran.code, code);
            assert_eq!(ran.calls[1..], ["interrupt", "stop"]);
        }
    }

    #[test]
    fn a_huge_timeout_is_none() {
        let options = Options {
            timeout: Some(Duration::from_secs(u64::MAX)),
            ..Options::default()
        };
        let ran = play(fake(vec![ended(TurnOutcome::Completed)]), options, None);
        assert_eq!(ran.code, 0);
    }

    #[test]
    fn a_second_interrupt_does_not_wait() {
        let mut polls = 0;
        let mut fake = Fake::default();
        let code = run(
            &mut fake,
            SessionConfig::new(HarnessId::Claude, "/tmp"),
            &Options::default(),
            &mut || {
                polls += 1;
                polls <= 2
            },
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert_eq!(code, INTERRUPTED);
        assert_eq!(fake.calls[1..], ["interrupt", "stop"]);
    }

    #[test]
    fn json_prints_one_object_per_event() {
        let ran = play(
            fake(vec![
                HarnessEvent::TurnStarted,
                text("a", "x\ny"),
                approval(&[Decision::Deny]),
                HarnessEvent::Tool(ToolUpdate {
                    id: "t".into(),
                    status: Some(ToolStatus::Done),
                    ..ToolUpdate::default()
                }),
                ended(TurnOutcome::Completed),
            ]),
            Options {
                json: true,
                ..Options::default()
            },
            None,
        );
        let lines: Vec<Value> = ran
            .out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let types: Vec<&str> = lines.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "turn_started",
                "text",
                "approval_request",
                "tool",
                "turn_ended"
            ]
        );
        assert_eq!(lines[1]["text"], "x\ny");
        assert_eq!(
            lines[3],
            json!({"type": "tool", "id": "t", "status": "done"})
        );
        assert!(ran.err.starts_with("denied"), "{}", ran.err);
    }

    #[test]
    fn a_closed_pipe_ends_quietly_and_a_full_disk_does_not() {
        struct Broken(io::ErrorKind);
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for (kind, code) in [
            (io::ErrorKind::BrokenPipe, 0),
            (io::ErrorKind::StorageFull, FAILED),
        ] {
            let mut harness = fake(vec![text("a", "hi")]);
            let mut err = Vec::new();
            let got = run(
                &mut harness,
                SessionConfig::new(HarnessId::Claude, "/tmp"),
                &Options::default(),
                &mut || false,
                &mut Broken(kind),
                &mut err,
            );
            assert_eq!(got, code, "{kind:?}");
            assert_eq!(harness.calls.last().unwrap(), "stop");
            assert_eq!(err.is_empty(), code == 0);
        }
    }
}
