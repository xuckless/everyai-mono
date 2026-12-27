//! What every harness session shares, so each adapter only translates its
//! protocol: the process's life, the turn brackets, the prompt queue, open
//! requests and running tools. The contract's rules are kept here, once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::process::Process;
use crate::{
    Answer, Capabilities, Catalog, HarnessAdapter, HarnessError, HarnessEvent, HarnessId, Origin,
    SessionConfig, SessionId, TOOL_OUTPUT_CAP, ToolOutput, ToolStatus, ToolUpdate, TurnOutcome,
};

/// Interrupting again after this long ends the process instead.
const FORCE_AFTER: Duration = Duration::from_secs(3);
const STOP_GRACE: Duration = Duration::from_millis(800);

/// How each harness is signed in to, for when it isn't.
fn sign_in_hint(kind: HarnessId) -> &'static str {
    match kind {
        HarnessId::Claude => "Claude Code isn't signed in. Run `claude auth login`.",
        HarnessId::Codex => "Codex isn't signed in. Run `codex login`.",
        HarnessId::OpenCode => "OpenCode isn't signed in. Run `opencode auth login`.",
        HarnessId::Antigravity => "Antigravity isn't signed in. Run `agy` once and sign in.",
        HarnessId::Acp => "The agent isn't signed in. Sign in with its own program first.",
    }
}

/// Lowercase marks of a harness saying it has no usable sign-in.
const SIGNED_OUT: &[&str] = &[
    "not logged in",
    "not signed in",
    "please run /login",
    "401 unauthorized",
    "authentication required",
    "authentication_failed",
    "auth_required",
];

#[derive(Debug)]
pub enum Input {
    Prompt(String),
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Setting {
    Model,
    Effort,
    Mode,
}

impl Setting {
    /// In the order they must be applied: a model decides which efforts exist.
    pub const ALL: [Self; 3] = [Self::Model, Self::Effort, Self::Mode];

    pub fn of(self, cfg: &SessionConfig) -> Option<&str> {
        match self {
            Self::Model => cfg.model.as_deref(),
            Self::Effort => cfg.effort.as_deref(),
            Self::Mode => cfg.mode.as_deref(),
        }
    }

    fn slot(self, cfg: &mut SessionConfig) -> &mut Option<String> {
        match self {
            Self::Model => &mut cfg.model,
            Self::Effort => &mut cfg.effort,
            Self::Mode => &mut cfg.mode,
        }
    }

    fn changed(self, to: String) -> HarnessEvent {
        match self {
            Self::Model => HarnessEvent::ModelChanged(to),
            Self::Effort => HarnessEvent::EffortChanged(to),
            Self::Mode => HarnessEvent::ModeChanged(to),
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Mode => "mode",
        }
    }
}

/// The process's life. Off -> Starting -> Ready -> Off; Probing -> Off.
/// `send_prompt` turns Off into Starting again.
enum Life {
    Off,
    /// Shaking hands, or busy with something prompts must wait for.
    Starting(Process),
    Ready(Process),
    /// Only here for the catalog.
    Probing(Process),
}

/// Idle -> Waiting (announced, not sent) -> Open -> Stopping -> Idle.
/// Every way back to Idle goes through `end_turn`.
#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Idle,
    Waiting,
    Open,
    Stopping(Instant),
}

/// One harness's protocol. Calls write lines and note what they wait for;
/// `message` turns what comes back into session events.
pub trait Protocol: Send {
    /// Variables of the terminal everycode runs in that would confuse it.
    const DROP_ENV: &'static [&'static str] = &[];

    fn capabilities(&self) -> Capabilities;
    /// What to run. No origin: only the catalog is wanted, and nothing may be
    /// stored or spent for it.
    fn args(&self, cfg: &SessionConfig, origin: Option<&Origin>) -> Vec<String>;
    /// A fresh process: forget the last one and begin the handshake, which
    /// ends in `Session::ready` (or `probed`, or `fail`).
    fn greet(&mut self, s: &mut Session);
    fn message(&mut self, s: &mut Session, msg: Value);
    /// A line that isn't a JSON object: kept, in case it explains the end.
    fn plain(&mut self, s: &mut Session, line: &str) {
        s.note(line);
    }
    /// The process ended by itself, all it wrote has been read.
    fn ended(&mut self, _s: &mut Session) {}
    /// Begin the turn the session just opened.
    fn submit(&mut self, s: &mut Session, input: Input);
    fn steer(&mut self, _s: &mut Session, _text: &str) {}
    fn interrupt(&mut self, s: &mut Session);
    /// Change a setting now; answer with `confirm` or `refuse`.
    fn apply(&mut self, s: &mut Session, setting: Setting, to: Option<&str>);
    fn approve(&mut self, s: &mut Session, ask: Value, option: &str);
    fn answer(&mut self, s: &mut Session, ask: Value, answers: Option<&[Answer]>);
    fn rollback(&mut self, _s: &mut Session, _turns: u32) {}
}

pub struct Session {
    kind: HarnessId,
    program: String,
    pub cfg: SessionConfig,
    /// `start` has been called: there is a session to prompt.
    configured: bool,
    /// The harness's id for the conversation, once it has said it.
    pub native: Option<SessionId>,
    life: Life,
    turn: Turn,
    queue: VecDeque<Input>,
    events: Vec<HarnessEvent>,
    /// Requests the harness waits on: our id and what answering needs.
    asks: Vec<(String, Value)>,
    /// Tools without an end yet, with how much output each has streamed.
    running: HashMap<String, usize>,
    /// Tools the user refused, whose failure is that refusal.
    refused: HashSet<String>,
    /// What the harness last said each setting is.
    now: HashMap<Setting, String>,
    /// What each setting was before the change in flight.
    before: HashMap<Setting, Option<String>>,
    /// Changed while starting; applied once ready.
    unapplied: Vec<Setting>,
    /// Restart (and resume) as soon as no turn runs.
    relaunch: bool,
    probed: bool,
}

impl Session {
    fn new(kind: HarnessId, program: &str) -> Self {
        Self {
            kind,
            program: program.to_owned(),
            cfg: SessionConfig::new(kind, "."),
            configured: false,
            native: None,
            life: Life::Off,
            turn: Turn::Idle,
            queue: VecDeque::new(),
            events: Vec::new(),
            asks: Vec::new(),
            running: HashMap::new(),
            refused: HashSet::new(),
            now: HashMap::new(),
            before: HashMap::new(),
            unapplied: Vec::new(),
            relaunch: false,
            probed: false,
        }
    }

    pub fn kind(&self) -> HarnessId {
        self.kind
    }

    /// The folder as an absolute path, which every protocol asks for.
    pub fn cwd(&self) -> String {
        std::path::absolute(&self.cfg.cwd)
            .unwrap_or_else(|_| self.cfg.cwd.clone())
            .to_string_lossy()
            .into_owned()
    }

    /// Where this process begins: the known session, else as configured.
    pub fn origin(&self) -> Origin {
        match &self.native {
            Some(id) => Origin::Resume(id.clone()),
            None => self.cfg.origin.clone(),
        }
    }

    fn process(&self) -> Option<&Process> {
        match &self.life {
            Life::Off => None,
            Life::Starting(p) | Life::Ready(p) | Life::Probing(p) => Some(p),
        }
    }

    pub fn write(&self, msg: &Value) {
        if let Some(p) = self.process() {
            p.write_line(&msg.to_string());
        }
    }

    pub fn note(&self, line: &str) {
        if let Some(p) = self.process() {
            p.note(line);
        }
    }

    pub fn emit(&mut self, event: HarnessEvent) {
        self.events.push(event);
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.life, Life::Ready(_))
    }

    pub fn probing(&self) -> bool {
        matches!(self.life, Life::Probing(_))
    }

    /// The handshake is done: queued prompts and changes go out.
    pub fn ready(&mut self) {
        self.life = match std::mem::replace(&mut self.life, Life::Off) {
            Life::Starting(p) => Life::Ready(p),
            other => other,
        };
    }

    /// Hold prompts back until the next `ready`.
    pub fn hold(&mut self) {
        self.life = match std::mem::replace(&mut self.life, Life::Off) {
            Life::Ready(p) => Life::Starting(p),
            other => other,
        };
    }

    /// The probe has all it wants.
    pub fn probed(&mut self) {
        self.probed = true;
    }

    pub fn catalog(&mut self, catalog: Catalog) {
        self.emit(HarnessEvent::Catalog(catalog));
    }

    /// The session's native id; also what a respawn resumes.
    pub fn started(&mut self, id: &str) {
        let id = SessionId(id.to_owned());
        if self.native.as_ref() != Some(&id) {
            self.native = Some(id.clone());
            self.emit(HarnessEvent::SessionStarted(id));
        }
    }

    // ---- turns

    /// Work began that nobody prompted (a background task reporting back).
    pub fn wake(&mut self) {
        if self.turn == Turn::Idle {
            self.turn = Turn::Open;
            self.emit(HarnessEvent::TurnStarted);
        }
    }

    pub fn stopping(&self) -> bool {
        matches!(self.turn, Turn::Stopping(_))
    }

    /// The one way a turn ends. Nothing is left running or asking after it.
    pub fn end_turn(&mut self, outcome: TurnOutcome) {
        match self.turn {
            Turn::Idle => return,
            Turn::Waiting => drop(self.queue.pop_front()),
            Turn::Open | Turn::Stopping(_) => {}
        }
        let outcome = match outcome {
            TurnOutcome::Failed(_) if self.stopping() => TurnOutcome::Interrupted,
            other => other,
        };
        let left = match outcome {
            TurnOutcome::Completed => ToolStatus::Done,
            _ => ToolStatus::Cancelled,
        };
        for id in std::mem::take(&mut self.running).into_keys() {
            self.emit(HarnessEvent::Tool(ToolUpdate {
                id,
                status: Some(left),
                ..ToolUpdate::default()
            }));
        }
        self.refused.clear();
        for (id, _) in std::mem::take(&mut self.asks) {
            self.emit(HarnessEvent::RequestClosed(id));
        }
        self.turn = Turn::Idle;
        self.emit(HarnessEvent::TurnEnded(outcome));
    }

    /// A message meant for the running turn came too late: its own turn then.
    pub fn requeue(&mut self, text: String) {
        self.queue.push_front(Input::Prompt(text));
    }

    /// The process is no use any more (a failed handshake).
    pub fn fail(&mut self, reason: &str) {
        let reason = self.explain(reason);
        self.over(TurnOutcome::Failed(reason.clone()), reason);
    }

    fn over(&mut self, outcome: TurnOutcome, reason: String) {
        if let Life::Starting(p) | Life::Ready(p) | Life::Probing(p) =
            std::mem::replace(&mut self.life, Life::Off)
        {
            p.retire();
        }
        self.end_turn(outcome.clone());
        // What was accepted but never sent still gets its brackets.
        while !self.queue.is_empty() {
            self.announce();
            self.end_turn(outcome.clone());
        }
        for (id, _) in std::mem::take(&mut self.asks) {
            self.emit(HarnessEvent::RequestClosed(id));
        }
        self.relaunch = false;
        self.emit(HarnessEvent::Exited(reason));
    }

    fn announce(&mut self) {
        self.turn = Turn::Waiting;
        self.emit(HarnessEvent::TurnStarted);
    }

    /// Say what to do when the harness only says it isn't signed in.
    pub fn explain(&self, text: &str) -> String {
        let lower = text.to_lowercase();
        if SIGNED_OUT.iter().any(|mark| lower.contains(mark)) {
            sign_in_hint(self.kind).to_owned()
        } else {
            text.to_owned()
        }
    }

    // ---- tools and requests

    pub fn tool(&mut self, mut update: ToolUpdate) {
        if update.status == Some(ToolStatus::Failed)
            && (self.stopping() || self.refused.contains(&update.id))
        {
            update.status = Some(ToolStatus::Cancelled);
        }
        match update.status {
            Some(ToolStatus::Running) => {
                self.running.entry(update.id.clone()).or_default();
            }
            Some(_) => drop(self.running.remove(&update.id)),
            None => {}
        }
        match &mut update.output {
            Some(ToolOutput::Append(more)) => {
                let shown = self.running.entry(update.id.clone()).or_default();
                if *shown >= TOOL_OUTPUT_CAP {
                    return;
                }
                *shown += more.len();
            }
            Some(ToolOutput::Replace(all)) => {
                *all = crate::cap_tool_output(crate::process::strip_ansi(all));
            }
            None => {}
        }
        self.emit(HarnessEvent::Tool(update));
    }

    /// Whether the transcript has a tool call with this id still running.
    pub fn knows_tool(&self, id: &str) -> bool {
        self.running.contains_key(id)
    }

    pub fn refuse_tool(&mut self, id: &str) {
        self.refused.insert(id.to_owned());
    }

    /// Put a request to the user; `ask` comes back with the answer.
    pub fn ask(&mut self, id: String, ask: Value, event: HarnessEvent) {
        self.asks.push((id, ask));
        self.emit(event);
    }

    /// The harness withdrew a request.
    pub fn close(&mut self, id: &str) {
        if self.take(id).is_ok() {
            self.emit(HarnessEvent::RequestClosed(id.to_owned()));
        }
    }

    /// Withdraw every open request, telling the harness through `each`.
    pub fn close_all(&mut self, each: impl Fn(&Self, &Value)) {
        for (id, ask) in std::mem::take(&mut self.asks) {
            each(self, &ask);
            self.emit(HarnessEvent::RequestClosed(id));
        }
    }

    fn take(&mut self, id: &str) -> Result<Value, HarnessError> {
        let at = self.asks.iter().position(|(open, _)| open == id);
        at.map(|at| self.asks.remove(at).1)
            .ok_or_else(|| HarnessError::Other("That request is already closed.".into()))
    }

    // ---- settings

    /// The harness says a setting is now `value`.
    pub fn confirm(&mut self, setting: Setting, value: &str) {
        self.before.remove(&setting);
        if self.probing() {
            return;
        }
        if self.now.get(&setting).map(String::as_str) != Some(value) {
            self.now.insert(setting, value.to_owned());
            self.emit(setting.changed(value.to_owned()));
        }
    }

    /// The harness turned a change down: say so, and what still holds.
    pub fn refuse(&mut self, setting: Setting, why: &str) {
        if let Some(before) = self.before.remove(&setting) {
            *setting.slot(&mut self.cfg) = before;
        }
        self.emit(HarnessEvent::Notice(format!(
            "Couldn't change the {}: {why}",
            setting.noun()
        )));
        if let Some(now) = self.now.get(&setting) {
            let now = now.clone();
            self.emit(setting.changed(now));
        }
    }

    /// Only a fresh process can take the change; restart between turns.
    pub fn relaunch(&mut self) {
        self.relaunch = true;
    }
}

/// A [`HarnessAdapter`] for any [`Protocol`].
pub struct Adapter<P> {
    s: Session,
    protocol: P,
}

impl<P: Protocol> Adapter<P> {
    pub fn with(kind: HarnessId, program: &str, protocol: P) -> Self {
        Self {
            s: Session::new(kind, program),
            protocol,
        }
    }

    fn configure(&mut self, cfg: SessionConfig) -> Result<(), HarnessError> {
        if self.s.process().is_some() {
            return Err(HarnessError::Other(
                "The session is already running.".into(),
            ));
        }
        if let Some(program) = &cfg.binary {
            self.s.program = program.clone();
        }
        if self.s.program.is_empty() {
            return Err(HarnessError::Spawn(
                "Say which program speaks ACP, such as `my-agent --acp`.".into(),
            ));
        }
        self.s.native = None;
        self.s.cfg = cfg;
        Ok(())
    }

    fn launch(&mut self, life: fn(Process) -> Life) -> Result<(), HarnessError> {
        let s = &mut self.s;
        let origin = s.configured.then(|| s.origin());
        // A custom program may come with arguments ("my-agent --acp").
        let mut words = s.program.split_whitespace().map(str::to_owned);
        let whole = std::path::Path::new(&s.program).is_file();
        let (program, mut args) = if whole {
            (s.program.clone(), Vec::new())
        } else {
            (words.next().unwrap_or_default(), words.collect())
        };
        args.extend(self.protocol.args(&s.cfg, origin.as_ref()));
        let process = Process::spawn(&program, &args, &s.cfg.cwd, P::DROP_ENV)
            .map_err(HarnessError::Spawn)?;
        s.life = life(process);
        s.relaunch = false;
        s.probed = false;
        s.now.clear();
        s.unapplied.clear();
        self.protocol.greet(s);
        Ok(())
    }

    /// Move whatever can move: finish probes, restart, apply, submit.
    fn pump(&mut self) {
        if self.s.probed
            && self.s.probing()
            && let Life::Probing(p) = std::mem::replace(&mut self.s.life, Life::Off)
        {
            p.retire();
        }
        if self.s.relaunch && self.s.is_ready() && matches!(self.s.turn, Turn::Idle | Turn::Waiting)
        {
            if let Life::Ready(p) = std::mem::replace(&mut self.s.life, Life::Off) {
                p.retire();
            }
            if let Err(e) = self.launch(Life::Starting) {
                self.s.fail(&e.to_string());
            }
        }
        if !matches!(self.s.life, Life::Ready(_)) {
            return;
        }
        for setting in std::mem::take(&mut self.s.unapplied) {
            let to = setting.of(&self.s.cfg).map(str::to_owned);
            self.protocol.apply(&mut self.s, setting, to.as_deref());
        }
        if self.s.turn == Turn::Idle && !self.s.queue.is_empty() {
            self.s.announce();
        }
        if self.s.turn == Turn::Waiting
            && let Some(input) = self.s.queue.pop_front()
        {
            self.s.turn = Turn::Open;
            self.protocol.submit(&mut self.s, input);
        }
    }

    fn enqueue(&mut self, input: Input) -> Result<(), HarnessError> {
        if !self.s.configured {
            return Err(HarnessError::NotStarted);
        }
        if self.s.process().is_none() {
            self.launch(Life::Starting)?;
        }
        self.s.queue.push_back(input);
        if self.s.turn == Turn::Idle {
            self.s.announce();
        }
        self.pump();
        Ok(())
    }

    fn set(&mut self, setting: Setting, to: Option<&str>) -> Result<(), HarnessError> {
        if !self.s.configured {
            return Err(HarnessError::NotStarted);
        }
        let before = std::mem::replace(setting.slot(&mut self.s.cfg), to.map(str::to_owned));
        self.s.before.entry(setting).or_insert(before);
        match self.s.life {
            Life::Ready(_) => self.protocol.apply(&mut self.s, setting, to),
            Life::Starting(_) => self.s.unapplied.push(setting),
            // The next launch reads the config.
            Life::Off | Life::Probing(_) => {}
        }
        Ok(())
    }
}

/// What a protocol makes of these lines in the middle of a turn.
#[cfg(test)]
pub fn replay<P: Protocol>(protocol: P, lines: &str) -> Vec<HarnessEvent> {
    let mut a = Adapter::with(HarnessId::Acp, "cat", protocol);
    let cat = Process::spawn("cat", &[], std::path::Path::new("."), &[]).expect("cat");
    a.s.life = Life::Ready(cat);
    a.s.turn = Turn::Open;
    for line in lines.lines() {
        let msg = serde_json::from_str(line).expect("a JSON line");
        a.protocol.message(&mut a.s, msg);
    }
    std::mem::take(&mut a.s.events)
}

impl<P: Protocol> HarnessAdapter for Adapter<P> {
    fn kind(&self) -> HarnessId {
        self.s.kind
    }

    fn capabilities(&self) -> Capabilities {
        self.protocol.capabilities()
    }

    fn start(&mut self, cfg: SessionConfig) -> Result<(), HarnessError> {
        self.configure(cfg)?;
        self.s.configured = true;
        self.launch(Life::Starting)
            .inspect_err(|_| self.s.configured = false)
    }

    fn probe(&mut self, cfg: SessionConfig) -> Result<(), HarnessError> {
        self.configure(cfg)?;
        self.s.configured = false;
        self.launch(Life::Probing)
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        if let Life::Starting(p) | Life::Ready(p) | Life::Probing(p) = &mut self.s.life {
            let out = p.poll();
            for line in out.lines {
                match serde_json::from_str::<Value>(&line) {
                    Ok(msg) if msg.is_object() => self.protocol.message(&mut self.s, msg),
                    _ => self.protocol.plain(&mut self.s, &line),
                }
                self.pump();
                if self.s.process().is_none() {
                    break;
                }
            }
            if let Some(reason) = out.exit
                && self.s.process().is_some()
            {
                self.protocol.ended(&mut self.s);
                self.pump();
                if self.s.process().is_some() {
                    self.s.fail(&reason);
                }
            }
        }
        std::mem::take(&mut self.s.events)
    }

    fn send_prompt(&mut self, text: &str) -> Result<(), HarnessError> {
        self.enqueue(Input::Prompt(text.to_owned()))
    }

    fn steer(&mut self, text: &str) -> Result<(), HarnessError> {
        if !self.capabilities().steer {
            return Err(HarnessError::Unsupported("take a message mid-turn"));
        }
        if self.s.turn != Turn::Open {
            return self.send_prompt(text);
        }
        self.protocol.steer(&mut self.s, text);
        Ok(())
    }

    fn interrupt(&mut self) -> Result<(), HarnessError> {
        match self.s.turn {
            Turn::Idle => {}
            Turn::Waiting => {
                self.s.end_turn(TurnOutcome::Interrupted);
                self.pump();
            }
            Turn::Open => {
                self.s.turn = Turn::Stopping(Instant::now());
                self.protocol.interrupt(&mut self.s);
            }
            Turn::Stopping(since) if since.elapsed() > FORCE_AFTER => {
                let why =
                    "It didn't stop when asked, so it was ended. It resumes with the next message.";
                self.s.over(TurnOutcome::Interrupted, why.into());
            }
            Turn::Stopping(_) => {}
        }
        Ok(())
    }

    fn respond_approval(&mut self, req: &str, option: &str) -> Result<(), HarnessError> {
        let ask = self.s.take(req)?;
        self.protocol.approve(&mut self.s, ask, option);
        Ok(())
    }

    fn respond_question(
        &mut self,
        req: &str,
        answers: Option<&[Answer]>,
    ) -> Result<(), HarnessError> {
        let ask = self.s.take(req)?;
        self.protocol.answer(&mut self.s, ask, answers);
        Ok(())
    }

    fn set_model(&mut self, model: Option<&str>) -> Result<(), HarnessError> {
        self.set(Setting::Model, model)
    }

    fn set_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        self.set(Setting::Effort, effort)
    }

    fn set_mode(&mut self, mode: Option<&str>) -> Result<(), HarnessError> {
        self.set(Setting::Mode, mode)
    }

    fn compact(&mut self) -> Result<(), HarnessError> {
        if !self.capabilities().compact {
            return Err(HarnessError::Unsupported("compact its context"));
        }
        self.enqueue(Input::Compact)
    }

    fn rollback(&mut self, turns: u32) -> Result<(), HarnessError> {
        if !self.capabilities().rollback {
            return Err(HarnessError::Unsupported("rewind turns"));
        }
        if !matches!(self.s.life, Life::Ready(_)) {
            return Err(HarnessError::NotStarted);
        }
        if self.s.turn != Turn::Idle {
            return Err(HarnessError::Other(
                "Stop the running turn before rewinding.".into(),
            ));
        }
        if turns > 0 {
            self.protocol.rollback(&mut self.s, turns);
        }
        Ok(())
    }

    fn stop(&mut self) {
        let life = std::mem::replace(&mut self.s.life, Life::Off);
        if let Life::Starting(mut p) | Life::Ready(mut p) | Life::Probing(mut p) = life {
            p.terminate(STOP_GRACE);
            self.s.over(TurnOutcome::Interrupted, String::new());
        }
    }
}
