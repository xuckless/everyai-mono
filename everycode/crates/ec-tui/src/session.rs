//! One conversation with a harness: its transcript, queue, open requests and
//! turn state, folded from [`HarnessEvent`]s. No drawing here.
//!
//! ```text
//! Idle ──send──▶ Working ──TurnEnded──▶ Idle ──(queue flowing)──▶ Working
//!                   │ stop
//!                   ▼
//!                Stopping ──TurnEnded──▶ Idle, queue held
//!                   │ stop again
//!                   ▼
//!                process ended ──▶ Idle, queue held (next prompt restarts it)
//! ```

use ec_context::HistoryItem;
use ec_harness::{
    Answer, Approval, Catalog, FileChange, HarnessAdapter, HarnessError, HarnessEvent, Origin,
    Question, RateWindow, SessionConfig, SessionId, Todo, ToolInput, ToolKind, ToolOutput,
    ToolStatus, ToolUpdate, TurnOutcome, Usage,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Working(Instant),
    Stopping(Instant),
}

/// Whether waiting messages go out by themselves when a turn ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Queue {
    #[default]
    Flowing,
    /// After a stop or a failure the user decides.
    Held,
}

/// What a tab says about itself when it isn't in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    None,
    Working,
    NeedsYou,
    Finished,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fold {
    #[default]
    Auto,
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    pub input: Option<ToolInput>,
    pub status: ToolStatus,
    pub output: String,
    pub parent: Option<String>,
    pub started: Option<Instant>,
    pub took: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    Agent {
        block: String,
        text: String,
    },
    Reasoning {
        block: String,
        text: String,
    },
    Tool(Tool),
    Notice(String),
    Error(String),
    /// The user's answer to an approval or question, kept for the record.
    Answered(String),
    Compacted,
    TurnEnd {
        took: Duration,
        note: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub item: Item,
    pub fold: Fold,
    /// Goes up with every change; layouts are cached against it.
    pub rev: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Approval(Approval),
    Question {
        id: String,
        questions: Vec<Question>,
    },
}

impl Request {
    pub fn id(&self) -> &str {
        match self {
            Self::Approval(a) => &a.id,
            Self::Question { id, .. } => id,
        }
    }

    /// What is asked, on one line. It stands beside an Allow button, so it
    /// names the command and not only the kind of thing.
    pub fn brief(&self) -> String {
        let text = match self {
            Self::Approval(a) => match &a.input {
                Some(ToolInput::Command(c)) => c,
                _ => &a.title,
            },
            Self::Question { questions, .. } => questions.first().map_or("", |q| &q.question),
        };
        let clean = crate::text::sanitize_source(text);
        clean.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Output kept per tool; the end is what matters.
const OUTPUT_CAP: usize = 200_000;
/// How far back a streamed block may continue.
const BLOCK_REACH: usize = 40;
/// The block of replies read from disk; no harness stream continues it.
const STORED: &str = "\0";

/// A new value for [`Session::epoch`], unique across sessions.
fn stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct Session {
    adapter: Box<dyn HarnessAdapter>,
    pub cfg: SessionConfig,
    pub id: Option<SessionId>,
    started: bool,
    pub phase: Phase,
    pub entries: Vec<Entry>,
    tools: HashMap<String, usize>,
    /// Where each turn begins, oldest first: its prompt, or the first entry
    /// of a turn the harness started itself.
    turns: Vec<usize>,
    epoch: u64,
    /// The process was ended under a turn: whatever it still says about that
    /// turn is dropped, until the next `TurnStarted`.
    stale: bool,
    pub queue: VecDeque<String>,
    pub queue_state: Queue,
    pub requests: VecDeque<Request>,
    pub usage: Usage,
    pub limits: Vec<RateWindow>,
    pub catalog: Catalog,
    pub todos: Vec<Todo>,
    /// What the harness says it is using, when nothing was picked here.
    pub reported_model: Option<String>,
    pub reported_mode: Option<String>,
    pub reported_effort: Option<String>,
    /// A passing problem the harness is dealing with; cleared by progress.
    pub retrying: Option<String>,
    /// How the last turn ended, until the user has looked.
    pub unseen: Option<Attention>,
    /// Counts turns whose files may have changed, for the changes panel.
    pub edits: u32,
    /// Context the next message carries along, unseen in the transcript.
    pub seed: Option<String>,
}

impl Session {
    pub fn new(adapter: Box<dyn HarnessAdapter>, cfg: SessionConfig) -> Self {
        Self {
            adapter,
            id: match &cfg.origin {
                Origin::Resume(id) => Some(id.clone()),
                Origin::New | Origin::Fork(_) => None,
            },
            cfg,
            started: false,
            phase: Phase::Idle,
            entries: Vec::new(),
            tools: HashMap::new(),
            turns: Vec::new(),
            epoch: stamp(),
            stale: false,
            queue: VecDeque::new(),
            queue_state: Queue::Flowing,
            requests: VecDeque::new(),
            usage: Usage::default(),
            limits: Vec::new(),
            catalog: Catalog::default(),
            todos: Vec::new(),
            reported_model: None,
            reported_mode: None,
            reported_effort: None,
            retrying: None,
            unseen: None,
            edits: 0,
            seed: None,
        }
    }

    /// Changes when entries are dropped or the session is another one, so
    /// that anything keyed on entry indices knows to start over.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn capabilities(&self) -> ec_harness::Capabilities {
        self.adapter.capabilities()
    }

    pub fn working(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn attention(&self) -> Attention {
        if !self.requests.is_empty() {
            Attention::NeedsYou
        } else if self.working() {
            Attention::Working
        } else {
            self.unseen.unwrap_or(Attention::None)
        }
    }

    /// Fill the transcript from what the harness kept on disk.
    pub fn load_history(&mut self, history: Vec<HistoryItem>) {
        for item in history {
            let item = match item {
                HistoryItem::User(t) => Item::User(t),
                HistoryItem::Agent(text) => Item::Agent {
                    block: STORED.into(),
                    text,
                },
                HistoryItem::Reasoning(text) => Item::Reasoning {
                    block: STORED.into(),
                    text,
                },
                HistoryItem::Compacted => Item::Compacted,
                HistoryItem::Tool {
                    name,
                    summary,
                    output,
                    failed,
                } => {
                    let kind = kind_of(&name);
                    let input = (!summary.is_empty()).then_some(match kind {
                        ToolKind::Shell => ToolInput::Command(summary),
                        ToolKind::Read | ToolKind::Edit => ToolInput::Path(summary),
                        _ => ToolInput::Text(summary),
                    });
                    Item::Tool(Tool {
                        id: String::new(),
                        name,
                        kind,
                        input,
                        status: if failed {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        },
                        output,
                        parent: None,
                        started: None,
                        took: None,
                    })
                }
            };
            self.push(item);
        }
    }

    /// The conversation as history items, for a handoff.
    pub fn history(&self) -> Vec<HistoryItem> {
        self.entries
            .iter()
            .filter_map(|e| {
                Some(match &e.item {
                    Item::User(t) => HistoryItem::User(t.clone()),
                    Item::Agent { text, .. } => HistoryItem::Agent(text.clone()),
                    Item::Reasoning { text, .. } => HistoryItem::Reasoning(text.clone()),
                    Item::Compacted => HistoryItem::Compacted,
                    Item::Tool(t) => HistoryItem::Tool {
                        name: t.name.clone(),
                        summary: match &t.input {
                            Some(ToolInput::Changes(c)) => c
                                .iter()
                                .map(FileChange::path)
                                .collect::<Vec<_>>()
                                .join(", "),
                            other => input_text(other.as_ref()).to_owned(),
                        },
                        output: t.output.clone(),
                        failed: t.status == ToolStatus::Failed,
                    },
                    _ => return None,
                })
            })
            .collect()
    }

    pub fn push(&mut self, item: Item) -> usize {
        if matches!(item, Item::User(_)) {
            self.turns.push(self.entries.len());
        }
        self.entries.push(Entry {
            item,
            fold: Fold::Auto,
            rev: 0,
        });
        self.entries.len() - 1
    }

    // ---- what the user does ------------------------------------------------

    /// Send now, or line up behind the running turn. On an error nothing was
    /// sent and the text is still the caller's.
    pub fn submit(&mut self, text: &str) -> Result<(), HarnessError> {
        if self.working() {
            self.queue.push_back(text.to_owned());
            return Ok(());
        }
        self.send(text)?;
        self.queue_state = Queue::Flowing;
        Ok(())
    }

    fn send(&mut self, text: &str) -> Result<(), HarnessError> {
        self.start()?;
        match &self.seed {
            Some(seed) => self.adapter.send_prompt(&format!("{seed}\n\n{text}"))?,
            None => self.adapter.send_prompt(text)?,
        }
        self.seed = None;
        self.push(Item::User(text.to_owned()));
        self.phase = Phase::Working(Instant::now());
        self.unseen = None;
        Ok(())
    }

    fn start(&mut self) -> Result<(), HarnessError> {
        if !self.started {
            self.adapter.start(self.cfg.clone())?;
            self.started = true;
        }
        Ok(())
    }

    /// Put queued message `i` into the running turn where the harness can,
    /// else stop the turn and send it next.
    pub fn send_queued_now(&mut self, i: usize) -> Result<(), HarnessError> {
        let Some(text) = self.queue.remove(i) else {
            return Ok(());
        };
        if !self.working() {
            return match self.send(&text) {
                Ok(()) => {
                    self.queue_state = Queue::Flowing;
                    Ok(())
                }
                Err(e) => {
                    self.queue.insert(i, text);
                    Err(e)
                }
            };
        }
        if self.capabilities().steer && matches!(self.phase, Phase::Working(_)) {
            match self.adapter.steer(&text) {
                Ok(()) => {
                    self.push(Item::User(text));
                    // Part of the running turn, not one of its own.
                    self.turns.pop();
                    return Ok(());
                }
                Err(HarnessError::Unsupported(_)) => {}
                Err(e) => {
                    self.queue.insert(i, text);
                    return Err(e);
                }
            }
        }
        self.queue.push_front(text);
        self.interrupt()?;
        self.queue_state = Queue::Flowing;
        Ok(())
    }

    /// Stop the turn; asked again while stopping, end the process.
    pub fn stop_turn(&mut self) -> Result<(), HarnessError> {
        match self.phase {
            Phase::Idle => Ok(()),
            Phase::Working(_) => {
                self.queue_state = Queue::Held;
                self.interrupt()
            }
            Phase::Stopping(_) => {
                self.adapter.stop();
                self.stale = true;
                for ev in self.adapter.poll_events() {
                    if ev != HarnessEvent::TurnStarted {
                        self.apply(ev);
                    }
                }
                self.end_turn(TurnOutcome::Interrupted);
                self.flush();
                Ok(())
            }
        }
    }

    fn interrupt(&mut self) -> Result<(), HarnessError> {
        if let Phase::Working(since) = self.phase {
            self.adapter.interrupt()?;
            self.phase = Phase::Stopping(since);
        }
        Ok(())
    }

    /// Swap in a fresh harness that will pick this conversation up again.
    /// Returns the old one, for the caller to stop.
    pub fn detach(&mut self, fresh: Box<dyn HarnessAdapter>) -> Box<dyn HarnessAdapter> {
        // Held first, so ending the turn sends nothing.
        self.queue_state = Queue::Held;
        self.end_turn(TurnOutcome::Interrupted);
        self.unseen = None;
        self.started = false;
        if let Some(id) = &self.id {
            self.cfg.origin = Origin::Resume(id.clone());
        }
        std::mem::replace(&mut self.adapter, fresh)
    }

    /// End the process. Blocks for up to a second.
    pub fn shut_down(&mut self) {
        if self.started {
            self.adapter.stop();
        }
    }

    pub fn answer_approval(&mut self, option: usize) -> Result<(), HarnessError> {
        let Some(Request::Approval(a)) = self.requests.front() else {
            return Ok(());
        };
        let Some(choice) = a.options.get(option) else {
            return Ok(());
        };
        let line = format!("{} · {}", a.title, choice.label);
        self.adapter.respond_approval(&a.id, &choice.id)?;
        self.requests.pop_front();
        self.push(Item::Answered(line));
        Ok(())
    }

    /// `None` declines to answer.
    pub fn answer_question(&mut self, answers: Option<&[Answer]>) -> Result<(), HarnessError> {
        let Some(Request::Question { id, questions }) = self.requests.front() else {
            return Ok(());
        };
        let line = match answers {
            None => "Declined to answer".to_owned(),
            Some(answers) => questions
                .iter()
                .zip(answers)
                .map(|(q, a)| {
                    let mut picked = a.selected.clone();
                    picked.extend(a.other.clone());
                    format!("{} → {}", q.question, picked.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n"),
        };
        self.adapter.respond_question(id, answers)?;
        self.requests.pop_front();
        self.push(Item::Answered(line));
        Ok(())
    }

    pub fn set_model(&mut self, model: Option<String>) -> Result<(), HarnessError> {
        if self.started {
            self.adapter.set_model(model.as_deref())?;
        }
        self.cfg.model = model;
        Ok(())
    }

    pub fn set_effort(&mut self, effort: Option<String>) -> Result<(), HarnessError> {
        if self.started {
            self.adapter.set_effort(effort.as_deref())?;
        }
        self.cfg.effort = effort;
        Ok(())
    }

    pub fn set_mode(&mut self, mode: Option<String>) -> Result<(), HarnessError> {
        if self.started {
            self.adapter.set_mode(mode.as_deref())?;
            // What it said before no longer holds.
            self.reported_mode = None;
        }
        self.cfg.mode = mode;
        Ok(())
    }

    pub fn compact(&mut self) -> Result<(), HarnessError> {
        self.start()?;
        self.adapter.compact()
    }

    pub fn rollback(&mut self, turns: u32) -> Result<(), HarnessError> {
        self.start()?;
        self.adapter.rollback(turns)
    }

    pub fn model(&self) -> Option<&str> {
        self.cfg.model.as_deref().or(self.reported_model.as_deref())
    }
    pub fn mode(&self) -> Option<&str> {
        self.reported_mode.as_deref().or(self.cfg.mode.as_deref())
    }
    pub fn effort(&self) -> Option<&str> {
        self.cfg
            .effort
            .as_deref()
            .or(self.reported_effort.as_deref())
    }

    /// How full the context window is, 0 to 100.
    pub fn context_percent(&self) -> Option<u64> {
        let window = self.usage.context_window.filter(|w| *w > 0)?;
        Some((self.usage.context_used? * 100 / window).min(100))
    }

    /// The last thing that happened, in a few words.
    pub fn activity(&self) -> String {
        if let Some(r) = self.requests.front() {
            return r.brief();
        }
        if let Some(r) = &self.retrying {
            return r.clone();
        }
        self.entries
            .iter()
            .rev()
            .find_map(|e| match &e.item {
                Item::Tool(t) => {
                    let what = tool_summary(t);
                    Some(if t.name == what {
                        what
                    } else {
                        format!("{} {what}", t.name)
                    })
                }
                // What it is writing now; once done, how the answer begins.
                Item::Agent { text, .. } => {
                    let mut prose = text.lines().filter_map(prose);
                    if self.working() {
                        prose.next_back()
                    } else {
                        prose.next()
                    }
                }
                Item::Error(t) => Some(t.clone()),
                Item::User(t) => Some(t.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    // ---- what the harness says ----------------------------------------------

    /// Take in everything new. Returns whether anything changed.
    pub fn poll(&mut self) -> bool {
        if !self.started {
            return false;
        }
        let events = self.adapter.poll_events();
        let any = !events.is_empty();
        for ev in events {
            self.apply(ev);
        }
        self.flush();
        any
    }

    /// One event on its own; [`Session::poll`] takes a batch.
    pub fn fold(&mut self, ev: HarnessEvent) {
        self.apply(ev);
        self.flush();
    }

    /// Send what is waiting once nothing runs. After the whole batch, so that
    /// the old process's last words can't land on the new turn.
    fn flush(&mut self) {
        if !self.working()
            && self.queue_state == Queue::Flowing
            && let Some(next) = self.queue.pop_front()
            && let Err(e) = self.send(&next)
        {
            self.push(Item::Error(e.to_string()));
            self.queue.push_front(next);
            self.queue_state = Queue::Held;
            self.unseen = Some(Attention::Failed);
        }
    }

    fn apply(&mut self, ev: HarnessEvent) {
        if self.stale {
            match ev {
                HarnessEvent::TurnStarted => self.stale = false,
                HarnessEvent::TurnEnded(_)
                | HarnessEvent::Exited(_)
                | HarnessEvent::Text { .. }
                | HarnessEvent::Reasoning { .. }
                | HarnessEvent::Tool(_)
                | HarnessEvent::Todos(_)
                | HarnessEvent::ApprovalRequest(_)
                | HarnessEvent::QuestionRequest { .. }
                | HarnessEvent::RequestClosed(_)
                | HarnessEvent::Notice(_)
                | HarnessEvent::Retrying(_) => return,
                _ => {}
            }
        }
        if matches!(
            ev,
            HarnessEvent::Text { .. } | HarnessEvent::Reasoning { .. } | HarnessEvent::Tool(_)
        ) {
            self.retrying = None;
        }
        match ev {
            HarnessEvent::SessionStarted(id) => self.id = Some(id),
            HarnessEvent::TurnStarted => {
                if self.phase == Phase::Idle {
                    self.phase = Phase::Working(Instant::now());
                    self.unseen = None;
                    self.turns.push(self.entries.len());
                }
            }
            HarnessEvent::TurnEnded(outcome) => self.end_turn(outcome),
            HarnessEvent::Exited(why) => {
                if self.working() {
                    self.end_turn(TurnOutcome::Failed(why));
                } else {
                    self.requests.clear();
                    self.cancel_running();
                    if !why.is_empty() {
                        // The turn it broke off has said why already.
                        let mut last = self.entries.iter().rev().take(2);
                        let said = last.any(|e| matches!(&e.item, Item::Error(t) if *t == why));
                        let why = if said { "" } else { &format!("{why} ") };
                        self.push(Item::Notice(format!("{why}Your next message restarts it.")));
                        self.unseen = Some(Attention::Failed);
                    }
                }
            }
            HarnessEvent::Text { block, text } => self.append(false, block, &text),
            HarnessEvent::Reasoning { block, text } => self.append(true, block, &text),
            HarnessEvent::Tool(update) => self.update_tool(update),
            HarnessEvent::Todos(todos) => self.todos = todos,
            HarnessEvent::ApprovalRequest(a) => self.open(Request::Approval(a)),
            HarnessEvent::QuestionRequest { id, questions } => {
                self.open(Request::Question { id, questions });
            }
            HarnessEvent::RequestClosed(id) => self.requests.retain(|r| r.id() != id),
            HarnessEvent::Usage(u) => {
                // The window is only reported now and then; keep the last one.
                self.usage = Usage {
                    context_window: u.context_window.or(self.usage.context_window),
                    context_used: u.context_used.or(self.usage.context_used),
                    cost_usd: u.cost_usd.or(self.usage.cost_usd),
                    ..u
                };
            }
            HarnessEvent::RateLimits(w) => self.limits = w,
            HarnessEvent::Catalog(c) => merge_catalog(&mut self.catalog, c),
            HarnessEvent::ModelChanged(m) => self.reported_model = Some(m),
            HarnessEvent::ModeChanged(m) => self.reported_mode = Some(m),
            HarnessEvent::EffortChanged(e) => self.reported_effort = Some(e),
            HarnessEvent::Compacted => {
                self.push(Item::Compacted);
            }
            HarnessEvent::Rewound { turns } => self.rewind(turns),
            HarnessEvent::Notice(m) => {
                self.push(Item::Notice(m));
            }
            HarnessEvent::Retrying(m) => self.retrying = Some(m),
        }
    }

    /// A request asked again under the same id replaces the first.
    fn open(&mut self, request: Request) {
        match self.requests.iter_mut().find(|r| r.id() == request.id()) {
            Some(old) => *old = request,
            None => self.requests.push_back(request),
        }
    }

    fn append(&mut self, reasoning: bool, block: String, more: &str) {
        // Block names may come round again; only this turn's can continue.
        let turn = self.turns.last().copied().unwrap_or(0);
        let found = self.entries[turn..]
            .iter_mut()
            .rev()
            .take(BLOCK_REACH)
            .find_map(|e| match (&mut e.item, reasoning) {
                (Item::Agent { block: b, text }, false)
                | (Item::Reasoning { block: b, text }, true)
                    if *b == block =>
                {
                    Some((text, &mut e.rev))
                }
                _ => None,
            });
        if let Some((text, rev)) = found {
            text.push_str(more);
            *rev += 1;
        } else if !more.trim().is_empty() {
            let text = more.trim_start_matches('\n').to_owned();
            self.push(if reasoning {
                Item::Reasoning { block, text }
            } else {
                Item::Agent { block, text }
            });
        }
    }

    fn update_tool(&mut self, u: ToolUpdate) {
        // An id that starts again after its turn is over is a new call.
        let restarted = |at: usize| {
            u.name.is_some()
                && u.status == Some(ToolStatus::Running)
                && at < self.turns.last().copied().unwrap_or(0)
                && matches!(&self.entries[at].item, Item::Tool(t) if t.status != ToolStatus::Running)
        };
        let at = match self.tools.get(&u.id).copied().filter(|at| !restarted(*at)) {
            Some(at) => at,
            None => {
                let at = self.push(Item::Tool(Tool {
                    id: u.id.clone(),
                    name: String::new(),
                    kind: ToolKind::Other,
                    input: None,
                    status: ToolStatus::Running,
                    output: String::new(),
                    parent: None,
                    started: Some(Instant::now()),
                    took: None,
                }));
                self.tools.insert(u.id.clone(), at);
                at
            }
        };
        let entry = &mut self.entries[at];
        entry.rev += 1;
        let Item::Tool(t) = &mut entry.item else {
            return;
        };
        // A finished call that may have touched files counts once, in
        // whatever order its kind and status arrive.
        let touched = |t: &Tool| {
            matches!(t.kind, ToolKind::Edit | ToolKind::Shell) && t.status != ToolStatus::Running
        };
        let counted = touched(t);
        if let Some(name) = u.name {
            t.name = name;
        }
        if let Some(kind) = u.kind {
            t.kind = kind;
        }
        if u.input.is_some() {
            t.input = u.input;
        }
        if u.parent.is_some() {
            t.parent = u.parent;
        }
        match u.output {
            Some(ToolOutput::Append(more)) => t.output.push_str(&more),
            Some(ToolOutput::Replace(all)) => t.output = all,
            None => {}
        }
        if t.output.len() > OUTPUT_CAP {
            let mut cut = t.output.len() - OUTPUT_CAP / 2;
            while !t.output.is_char_boundary(cut) {
                cut += 1;
            }
            t.output = format!("… earlier output left out\n{}", &t.output[cut..]);
        }
        // A start that arrives after the result doesn't reopen the call.
        if let Some(status) = u.status.filter(|s| *s != ToolStatus::Running) {
            if t.status == ToolStatus::Running {
                t.took = t.started.map(|s| s.elapsed());
            }
            t.status = status;
        }
        if touched(t) && !counted {
            self.edits += 1;
        }
    }

    fn cancel_running(&mut self) {
        for e in &mut self.entries {
            if let Item::Tool(t) = &mut e.item
                && t.status == ToolStatus::Running
            {
                t.status = ToolStatus::Cancelled;
                t.took = t.started.map(|s| s.elapsed());
                e.rev += 1;
                if matches!(t.kind, ToolKind::Edit | ToolKind::Shell) {
                    self.edits += 1;
                }
            }
        }
    }

    fn end_turn(&mut self, outcome: TurnOutcome) {
        let (Phase::Working(since) | Phase::Stopping(since)) = self.phase else {
            return;
        };
        let was_stopping = matches!(self.phase, Phase::Stopping(_));
        self.phase = Phase::Idle;
        self.requests.clear();
        self.retrying = None;
        self.cancel_running();
        let mut note = None;
        self.unseen = Some(Attention::Finished);
        match outcome {
            TurnOutcome::Completed => {}
            TurnOutcome::Interrupted => note = Some("stopped".to_owned()),
            TurnOutcome::Stopped(why) => note = Some(why),
            // Some harnesses report the stop we asked for as an error.
            TurnOutcome::Failed(_) if was_stopping => note = Some("stopped".to_owned()),
            TurnOutcome::Failed(why) => {
                self.push(Item::Error(if why.is_empty() {
                    "The turn failed.".into()
                } else {
                    why
                }));
                self.queue_state = Queue::Held;
                self.unseen = Some(Attention::Failed);
            }
        }
        self.push(Item::TurnEnd {
            took: since.elapsed(),
            note,
        });
    }

    /// Drop the last `turns` turns and all that followed them.
    fn rewind(&mut self, turns: u32) {
        if turns == 0 {
            return;
        }
        let keep = self.turns.len().checked_sub(turns as usize);
        let cut = keep.map_or(0, |k| self.turns[k]);
        self.turns.truncate(keep.unwrap_or(0));
        self.entries.truncate(cut);
        self.tools.retain(|_, at| *at < cut);
        self.epoch = stamp();
    }
}

/// A line of a reply without its Markdown; none for headings, tables and code
/// fences.
fn prose(line: &str) -> Option<String> {
    let line = line.trim().trim_start_matches(['-', '*', '>', ' ']);
    let plain = !line.is_empty() && !line.starts_with(['#', '|', '`']);
    plain.then(|| line.replace(['*', '`'], ""))
}

pub fn merge_catalog(into: &mut Catalog, new: Catalog) {
    fn take<T>(into: &mut Vec<T>, new: Vec<T>) {
        if !new.is_empty() {
            *into = new;
        }
    }
    take(&mut into.models, new.models);
    take(&mut into.modes, new.modes);
    take(&mut into.efforts, new.efforts);
    take(&mut into.commands, new.commands);
}

pub fn input_text(input: Option<&ToolInput>) -> &str {
    match input {
        Some(ToolInput::Command(t) | ToolInput::Path(t) | ToolInput::Text(t)) => t,
        Some(ToolInput::Changes(c)) => c.first().map_or("", FileChange::path),
        None => "",
    }
}

/// The one line that says what a tool call is about.
pub fn tool_summary(t: &Tool) -> String {
    match &t.input {
        Some(ToolInput::Changes(c)) if c.len() > 1 => {
            format!("{} and {} more", c[0].path(), c.len() - 1)
        }
        other => input_text(other.as_ref()).to_owned(),
    }
}

/// Tool names seen in stored transcripts, by what they do.
const KINDS: &[(&[&str], ToolKind)] = &[
    (
        &["read", "ls", "list", "view", "notebookread"],
        ToolKind::Read,
    ),
    (
        &[
            "edit",
            "multiedit",
            "write",
            "apply_patch",
            "patch",
            "notebookedit",
        ],
        ToolKind::Edit,
    ),
    (
        &[
            "bash",
            "shell",
            "exec",
            "exec_command",
            "local_shell",
            "command",
        ],
        ToolKind::Shell,
    ),
    (
        &["grep", "glob", "search", "find", "codebase_search"],
        ToolKind::Search,
    ),
    (
        &["webfetch", "websearch", "web_search", "fetch"],
        ToolKind::Web,
    ),
    (&["task", "agent"], ToolKind::Agent),
];

fn kind_of(name: &str) -> ToolKind {
    let name = name.to_ascii_lowercase();
    KINDS
        .iter()
        .find(|(names, _)| names.contains(&name.as_str()))
        .map_or(ToolKind::Other, |(_, k)| *k)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ec_harness::{ApprovalOption, Capabilities, Decision, HarnessId};
    use std::sync::{Arc, Mutex};

    /// A harness that records calls and says what the test tells it to.
    #[derive(Default)]
    pub struct Script {
        pub calls: Vec<String>,
        pub events: Vec<HarnessEvent>,
        pub fail: Option<HarnessError>,
        pub steer: bool,
    }

    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<Script>>);

    impl Fake {
        fn call(&self, what: String) -> Result<(), HarnessError> {
            let mut s = self.0.lock().unwrap();
            if let Some(e) = s.fail.clone() {
                return Err(e);
            }
            s.calls.push(what);
            Ok(())
        }
        pub fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap().calls)
        }
        pub fn say(&self, ev: HarnessEvent) {
            self.0.lock().unwrap().events.push(ev);
        }
    }

    impl HarnessAdapter for Fake {
        fn kind(&self) -> HarnessId {
            HarnessId::Claude
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                model: true,
                effort: true,
                mode: true,
                compact: true,
                fork: true,
                rollback: true,
                steer: self.0.lock().unwrap().steer,
            }
        }
        fn start(&mut self, _: SessionConfig) -> Result<(), HarnessError> {
            self.call("start".into())
        }
        fn probe(&mut self, _: SessionConfig) -> Result<(), HarnessError> {
            self.call("probe".into())
        }
        fn poll_events(&mut self) -> Vec<HarnessEvent> {
            std::mem::take(&mut self.0.lock().unwrap().events)
        }
        fn send_prompt(&mut self, text: &str) -> Result<(), HarnessError> {
            self.call(format!("send {text}"))
        }
        fn steer(&mut self, text: &str) -> Result<(), HarnessError> {
            self.call(format!("steer {text}"))
        }
        fn interrupt(&mut self) -> Result<(), HarnessError> {
            self.call("interrupt".into())
        }
        fn respond_approval(&mut self, req: &str, option: &str) -> Result<(), HarnessError> {
            self.call(format!("approve {req} {option}"))
        }
        fn respond_question(
            &mut self,
            req: &str,
            a: Option<&[Answer]>,
        ) -> Result<(), HarnessError> {
            self.call(format!(
                "answer {req} {:?}",
                a.map(|a| a.iter().map(|a| a.selected.join("+")).collect::<Vec<_>>())
            ))
        }
        fn set_model(&mut self, m: Option<&str>) -> Result<(), HarnessError> {
            self.call(format!("model {m:?}"))
        }
        fn set_mode(&mut self, m: Option<&str>) -> Result<(), HarnessError> {
            self.call(format!("mode {m:?}"))
        }
        fn set_effort(&mut self, e: Option<&str>) -> Result<(), HarnessError> {
            self.call(format!("effort {e:?}"))
        }
        fn stop(&mut self) {
            let _ = self.call("stop".into());
        }
    }

    pub fn session() -> (Session, Fake) {
        let fake = Fake::default();
        let cfg = SessionConfig::new(HarnessId::Claude, "/work");
        (Session::new(Box::new(fake.clone()), cfg), fake)
    }

    pub fn approval(id: &str) -> HarnessEvent {
        let option = |id: &str, decision| ApprovalOption {
            id: id.into(),
            label: id.into(),
            decision,
        };
        HarnessEvent::ApprovalRequest(Approval {
            id: id.into(),
            tool_id: None,
            title: "Run a command".into(),
            input: Some(ToolInput::Command("ls".into())),
            reason: None,
            options: vec![option("yes", Decision::Allow), option("no", Decision::Deny)],
        })
    }

    fn text(block: &str, t: &str) -> HarnessEvent {
        HarnessEvent::Text {
            block: block.into(),
            text: t.into(),
        }
    }

    #[derive(Clone)]
    enum Do {
        Submit(&'static str),
        Stop,
        Now(usize),
        Ends(TurnOutcome),
        Dies,
        Starts,
        Refuse(bool),
    }

    /// Every (state, event) pair that matters: what is called, where the turn
    /// ends up, and what is still waiting.
    #[test]
    fn turns_and_queue() {
        use Do::*;
        use TurnOutcome::*;
        let failed = || Ends(Failed("boom".into()));
        type Row = (
            &'static str,
            bool,
            Vec<Do>,
            &'static str,
            &'static str,
            usize,
        );
        let rows: Vec<Row> = vec![
            (
                "first message starts",
                false,
                vec![Submit("a")],
                "start send a",
                "working",
                0,
            ),
            (
                "busy queues",
                false,
                vec![Submit("a"), Submit("b"), Submit("c")],
                "start send a",
                "working",
                2,
            ),
            (
                "done sends the next",
                false,
                vec![Submit("a"), Submit("b"), Submit("c"), Ends(Completed)],
                "start send a send b",
                "working",
                1,
            ),
            (
                "done with no queue idles",
                false,
                vec![Submit("a"), Ends(Completed)],
                "start send a",
                "idle",
                0,
            ),
            (
                "stop holds the queue",
                false,
                vec![Submit("a"), Submit("b"), Stop, Ends(Interrupted)],
                "start send a interrupt",
                "idle",
                1,
            ),
            (
                "stopping waits for the harness",
                false,
                vec![Submit("a"), Stop],
                "start send a interrupt",
                "stopping",
                0,
            ),
            (
                "a second stop ends the process",
                false,
                vec![Submit("a"), Stop, Stop],
                "start send a interrupt stop",
                "idle",
                0,
            ),
            (
                "late end after a forced stop",
                false,
                vec![Submit("a"), Stop, Stop, Ends(Interrupted)],
                "start send a interrupt stop",
                "idle",
                0,
            ),
            (
                "the stopped turn's late words don't end the next",
                false,
                vec![
                    Submit("a"),
                    Stop,
                    Stop,
                    Submit("b"),
                    Ends(Interrupted),
                    Dies,
                ],
                "start send a interrupt stop send b",
                "working",
                0,
            ),
            (
                "the next turn's own end does",
                false,
                vec![
                    Submit("a"),
                    Stop,
                    Stop,
                    Submit("b"),
                    Starts,
                    Ends(Completed),
                ],
                "start send a interrupt stop send b",
                "idle",
                0,
            ),
            (
                "an end with no turn does nothing",
                false,
                vec![Ends(Completed)],
                "",
                "idle",
                0,
            ),
            (
                "the harness may start a turn itself",
                false,
                vec![Starts, Submit("a")],
                "",
                "working",
                1,
            ),
            (
                "a refused steer keeps the message",
                true,
                vec![Submit("a"), Submit("b"), Refuse(true), Now(0)],
                "start send a",
                "working",
                1,
            ),
            (
                "a next message that can't be sent stays",
                false,
                vec![Submit("a"), Submit("b"), Refuse(true), Ends(Completed)],
                "start send a",
                "idle",
                1,
            ),
            (
                "a refused send now keeps the message",
                false,
                vec![
                    Submit("a"),
                    Submit("b"),
                    failed(),
                    Refuse(true),
                    Now(0),
                    Refuse(false),
                    Submit("c"),
                ],
                "start send a send c",
                "working",
                1,
            ),
            (
                "failure holds the queue",
                false,
                vec![Submit("a"), Submit("b"), failed()],
                "start send a",
                "idle",
                1,
            ),
            (
                "a new message after a failure flows again",
                false,
                vec![
                    Submit("a"),
                    Submit("b"),
                    failed(),
                    Submit("c"),
                    Ends(Completed),
                ],
                "start send a send c send b",
                "working",
                0,
            ),
            (
                "the process dying ends the turn",
                false,
                vec![Submit("a"), Submit("b"), Dies],
                "start send a",
                "idle",
                1,
            ),
            (
                "send now steers",
                true,
                vec![Submit("a"), Submit("b"), Now(0)],
                "start send a steer b",
                "working",
                0,
            ),
            (
                "send now without steering interrupts",
                false,
                vec![
                    Submit("a"),
                    Submit("b"),
                    Submit("c"),
                    Now(1),
                    Ends(Interrupted),
                ],
                "start send a interrupt send c",
                "working",
                1,
            ),
            (
                "send now when idle just sends",
                false,
                vec![Submit("a"), Submit("b"), failed(), Now(0)],
                "start send a send b",
                "working",
                0,
            ),
            (
                "stop when idle does nothing",
                false,
                vec![Stop],
                "",
                "idle",
                0,
            ),
        ];
        for (name, steer, steps, calls, phase, waiting) in rows {
            let (mut s, fake) = session();
            fake.0.lock().unwrap().steer = steer;
            for step in steps {
                match step {
                    Submit(t) => s.submit(t).unwrap(),
                    Stop => s.stop_turn().unwrap(),
                    // Refusals show up in the calls and the queue.
                    Now(i) => drop(s.send_queued_now(i)),
                    Starts => s.fold(HarnessEvent::TurnStarted),
                    Refuse(on) => {
                        fake.0.lock().unwrap().fail = on.then(|| HarnessError::Other("no".into()));
                    }
                    Ends(o) => s.fold(HarnessEvent::TurnEnded(o)),
                    Dies => s.fold(HarnessEvent::Exited("gone".into())),
                }
            }
            let at = match s.phase {
                Phase::Idle => "idle",
                Phase::Working(_) => "working",
                Phase::Stopping(_) => "stopping",
            };
            assert_eq!(
                (fake.calls().join(" ").as_str(), at, s.queue.len()),
                (calls, phase, waiting),
                "{name}"
            );
        }
    }

    #[test]
    fn a_refused_send_changes_nothing() {
        let (mut s, fake) = session();
        fake.0.lock().unwrap().fail = Some(HarnessError::Spawn("not installed".into()));
        assert!(s.submit("a").is_err());
        assert!(s.entries.is_empty() && !s.working());
        fake.0.lock().unwrap().fail = None;
        s.submit("a").unwrap();
        assert_eq!(fake.calls(), ["start", "send a"]);
    }

    #[test]
    fn streamed_blocks_stay_together_around_tools() {
        let (mut s, _) = session();
        for ev in [
            text("1", "Hel"),
            text("1", "lo"),
            HarnessEvent::Tool(ToolUpdate {
                id: "t".into(),
                ..Default::default()
            }),
            text("1", "!"),
            text("2", "\n\nNext"),
            text("3", "  \n"),
        ] {
            s.fold(ev);
        }
        let texts: Vec<&str> = s
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Agent { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["Hello!", "Next"]);
    }

    #[test]
    fn tool_updates_merge() {
        let (mut s, _) = session();
        s.submit("go").unwrap();
        let up = |f: fn(&mut ToolUpdate)| {
            let mut u = ToolUpdate {
                id: "t".into(),
                ..Default::default()
            };
            f(&mut u);
            HarnessEvent::Tool(u)
        };
        s.fold(up(|u| {
            u.name = Some("Bash".into());
            u.kind = Some(ToolKind::Shell);
            u.input = Some(ToolInput::Command("make".into()));
        }));
        s.fold(up(|u| u.output = Some(ToolOutput::Append("a".into()))));
        s.fold(up(|u| u.output = Some(ToolOutput::Append("b".into()))));
        s.fold(up(|u| u.status = Some(ToolStatus::Failed)));
        s.fold(HarnessEvent::Tool(ToolUpdate {
            id: "cut".into(),
            ..Default::default()
        }));
        s.fold(HarnessEvent::TurnEnded(TurnOutcome::Completed));
        let tools: Vec<&Tool> = s
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Tool(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(
            (tools[0].name.as_str(), tools[0].output.as_str()),
            ("Bash", "ab")
        );
        assert_eq!(tools[0].status, ToolStatus::Failed);
        assert_eq!(
            tools[1].status,
            ToolStatus::Cancelled,
            "left running at the end of the turn"
        );
        assert_eq!(s.edits, 1);
    }

    /// Events as real harnesses order them; what the transcript's tools and
    /// text end up as.
    #[test]
    fn odd_event_orders() {
        let up = |id: &str, name: Option<&str>, status| {
            HarnessEvent::Tool(ToolUpdate {
                id: id.into(),
                name: name.map(str::to_owned),
                kind: name.map(|_| ToolKind::Shell),
                status,
                ..Default::default()
            })
        };
        use ToolStatus::{Done, Running};
        let done = HarnessEvent::TurnEnded(TurnOutcome::Completed);
        type Row = (&'static str, Vec<Option<HarnessEvent>>, &'static str, u32);
        // `None` is the user sending a message.
        let rows: Vec<Row> = vec![
            (
                "result before its start",
                vec![
                    None,
                    Some(up("t", None, Some(Done))),
                    Some(up("t", Some("Bash"), Some(Running))),
                ],
                "> Bash:Done",
                1,
            ),
            (
                "an id seen in an earlier turn starts afresh",
                vec![
                    None,
                    Some(up("t", Some("A"), Some(Done))),
                    Some(done.clone()),
                    None,
                    Some(up("t", Some("B"), Some(Running))),
                    Some(up("t", None, Some(Done))),
                ],
                "> A:Done . > B:Done",
                2,
            ),
            (
                "a late result for an earlier turn merges",
                vec![
                    None,
                    Some(up("t", Some("A"), Some(Running))),
                    Some(done.clone()),
                    None,
                    Some(up("t", None, Some(Done))),
                ],
                "> A:Done . >",
                1,
            ),
            (
                "a block name used again is a new paragraph",
                vec![
                    None,
                    Some(text("0", "one")),
                    Some(done.clone()),
                    None,
                    Some(text("0", "two")),
                ],
                "> one . > two",
                0,
            ),
            (
                "rewinding takes a steered turn whole",
                vec![
                    None,
                    Some(text("0", "one")),
                    Some(done.clone()),
                    None,
                    None,
                    Some(HarnessEvent::Rewound { turns: 1 }),
                ],
                "> one .",
                0,
            ),
        ];
        for (name, steps, want, edits) in rows {
            let (mut s, fake) = session();
            fake.0.lock().unwrap().steer = true;
            for step in steps {
                match step {
                    Some(ev) => s.fold(ev),
                    None if s.working() => {
                        s.submit("steer").unwrap();
                        s.send_queued_now(0).unwrap();
                    }
                    None => s.submit("go").unwrap(),
                }
            }
            let got: Vec<String> = s
                .entries
                .iter()
                .map(|e| match &e.item {
                    Item::User(_) => ">".into(),
                    Item::Agent { text, .. } => text.clone(),
                    Item::Tool(t) => format!("{}:{:?}", t.name, t.status),
                    _ => ".".into(),
                })
                .collect();
            assert_eq!((got.join(" ").as_str(), s.edits), (want, edits), "{name}");
        }
    }

    #[test]
    fn stored_history_is_not_continued() {
        let (mut s, _) = session();
        s.load_history(vec![HistoryItem::Agent("old".into())]);
        s.fold(text("", "new"));
        assert_eq!(s.entries.len(), 2);
    }

    #[test]
    fn a_tab_nobody_sees_says_what_happened() {
        let (mut s, _) = session();
        s.fold(HarnessEvent::Exited("crashed".into()));
        assert_eq!(s.attention(), Attention::Failed);
        s.fold(HarnessEvent::TurnStarted);
        s.fold(approval("1"));
        s.fold(approval("1"));
        assert_eq!(s.requests.len(), 1, "asked twice under one id");
        s.fold(HarnessEvent::Exited("gone".into()));
        assert_eq!((s.attention(), s.requests.len()), (Attention::Failed, 0));
    }

    #[test]
    fn a_failed_answer_keeps_the_request() {
        let (mut s, fake) = session();
        s.submit("go").unwrap();
        s.fold(approval("1"));
        s.fold(HarnessEvent::QuestionRequest {
            id: "q".into(),
            questions: Vec::new(),
        });
        fake.0.lock().unwrap().fail = Some(HarnessError::Other("pipe".into()));
        assert!(s.answer_approval(0).is_err());
        assert_eq!(s.requests.len(), 2);
        s.requests.pop_front();
        assert!(s.answer_question(None).is_err());
        assert_eq!(s.requests.len(), 1);
    }

    #[test]
    fn requests_open_and_close() {
        let (mut s, fake) = session();
        s.submit("go").unwrap();
        fake.calls();
        s.fold(approval("1"));
        s.fold(approval("2"));
        s.fold(approval("3"));
        assert_eq!(s.attention(), Attention::NeedsYou);
        s.answer_approval(9).unwrap();
        s.answer_approval(1).unwrap();
        assert_eq!(fake.calls(), ["approve 1 no"]);
        s.fold(HarnessEvent::RequestClosed("2".into()));
        let next = s.requests.front().unwrap();
        assert_eq!((next.id(), next.brief().as_str()), ("3", "ls"));
        s.fold(HarnessEvent::TurnEnded(TurnOutcome::Interrupted));
        assert!(s.requests.is_empty());
        assert_eq!(s.attention(), Attention::Finished);
    }

    #[test]
    fn rewinding_drops_whole_turns() {
        let (mut s, _) = session();
        for t in ["a", "b", "c"] {
            s.push(Item::User(t.into()));
            s.push(Item::Notice("x".into()));
        }
        s.fold(HarnessEvent::Rewound { turns: 2 });
        assert_eq!(s.entries.len(), 2);
        s.fold(HarnessEvent::Rewound { turns: 5 });
        assert!(s.entries.is_empty());
    }
}
