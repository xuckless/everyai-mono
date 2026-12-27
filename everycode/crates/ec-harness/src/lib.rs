//! The one contract every coding harness is driven through.
//!
//! An adapter wraps a harness process behind [`HarnessAdapter`]: calls never
//! block the UI (they queue or write a line), and everything the harness says
//! comes back from `poll_events` as [`HarnessEvent`]s.
//!
//! The rules adapters keep, and the UI relies on:
//!
//! 1. **Turns are bracketed.** Every accepted `send_prompt` leads to
//!    `TurnStarted` and then exactly one `TurnEnded`, whatever happens: the
//!    harness finishing, an interrupt, an error, or the process dying.
//! 2. **The process ending is an event.** `Exited` follows any open turn's
//!    `TurnEnded`. The next `send_prompt` starts it again and resumes the
//!    session.
//! 3. **Tool updates merge.** Each [`ToolUpdate`] carries only what changed for
//!    that tool id; `None` means "as before".
//! 4. **Names are the harness's own.** Models, modes and efforts pass through
//!    verbatim; `None` always means "leave the harness's default alone".
//! 5. **Usage totals are for the session**, never per-turn deltas.
//!
//! Vocabulary follows Skink's agent types (MIT/Apache-2.0) and T3 Code's
//! provider adapters (MIT); see `THIRD_PARTY_NOTICES.md`.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod opencode;
pub mod process;
mod rpc;
mod session;
#[cfg(test)]
mod tests;
mod tools;

use std::fmt;
use std::path::PathBuf;

pub use ec_context::HarnessId;

/// The harness's own id for a conversation, usable to resume it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub String);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a session begins.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    New,
    Resume(SessionId),
    /// A new session that starts with a copy of this one's history.
    Fork(SessionId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub kind: HarnessId,
    pub cwd: PathBuf,
    pub origin: Origin,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// Program to run instead of the harness's usual one (required for `Acp`).
    pub binary: Option<String>,
}

impl SessionConfig {
    pub fn new(kind: HarnessId, cwd: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            cwd: cwd.into(),
            origin: Origin::New,
            model: None,
            effort: None,
            mode: None,
            binary: None,
        }
    }
}

/// What a harness can do beyond prompting, interrupting and resuming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub model: bool,
    pub effort: bool,
    pub mode: bool,
    pub compact: bool,
    pub fork: bool,
    pub rollback: bool,
    /// A prompt sent during a turn reaches that turn.
    pub steer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub description: String,
    /// Efforts this model takes; empty when the harness doesn't say.
    pub efforts: Vec<String>,
}

/// A mode, or any other named choice a harness advertises.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// What the harness offers. Empty lists mean "not known yet".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalog {
    pub models: Vec<ModelInfo>,
    pub modes: Vec<Choice>,
    pub efforts: Vec<String>,
    /// Slash commands, ids without the leading `/`.
    pub commands: Vec<Choice>,
}

/// Session totals so far, plus the current state of the context window.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: Option<f64>,
    pub context_window: Option<u64>,
    pub context_used: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RateWindow {
    pub label: String,
    pub used_percent: f64,
    /// Unix seconds.
    pub resets_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolKind {
    Read,
    Edit,
    Shell,
    Search,
    Web,
    Agent,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolStatus {
    #[default]
    Running,
    Done,
    Failed,
    /// Refused by the user, or cut off by an interrupt.
    Cancelled,
}

/// One file's change, as whole hunks of old and new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// `old` was replaced by `new` (empty `old` = created or appended).
    Replace {
        path: String,
        old: String,
        new: String,
    },
    /// The harness only gave a unified diff.
    Patch { path: String, diff: String },
}

impl FileChange {
    pub fn path(&self) -> &str {
        match self {
            Self::Replace { path, .. } | Self::Patch { path, .. } => path,
        }
    }
}

/// What a tool was asked to do, in the shape the UI draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolInput {
    Command(String),
    /// A file read or listed.
    Path(String),
    Changes(Vec<FileChange>),
    /// Anything else worth showing: a query, a URL, a subagent's task.
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolOutput {
    /// More of a streaming output.
    Append(String),
    /// The whole output so far.
    Replace(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolUpdate {
    pub id: String,
    /// The harness's tool name ("Bash", "Edit", "mcp__github__search").
    pub name: Option<String>,
    pub kind: Option<ToolKind>,
    pub input: Option<ToolInput>,
    pub status: Option<ToolStatus>,
    pub output: Option<ToolOutput>,
    /// The subagent tool call this one runs inside.
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow, and don't ask for the like again (session or longer).
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOption {
    /// Handed back to `respond_approval`.
    pub id: String,
    pub label: String,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub id: String,
    /// The tool call being asked about, when it has one in the transcript.
    pub tool_id: Option<String>,
    /// "Run a command", "Edit src/main.rs".
    pub title: String,
    pub input: Option<ToolInput>,
    pub reason: Option<String>,
    pub options: Vec<ApprovalOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Choice>,
    pub multi_select: bool,
}

/// The answer to one [`Question`], in the order asked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answer {
    /// Labels of the chosen options.
    pub selected: Vec<String>,
    /// Free text, when the user wrote their own.
    pub other: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    Active,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    /// Ended early for a reason that isn't a fault (token limit, refusal).
    Stopped(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum HarnessEvent {
    /// The native session id is known (again after a fork or a new session).
    SessionStarted(SessionId),
    TurnStarted,
    TurnEnded(TurnOutcome),
    /// The process ended. Text says why, empty when it was asked to.
    Exited(String),
    /// More assistant text. A new `block` starts a new paragraph group.
    Text {
        block: String,
        text: String,
    },
    Reasoning {
        block: String,
        text: String,
    },
    Tool(ToolUpdate),
    /// The agent's whole to-do list, replacing the last one.
    Todos(Vec<Todo>),
    ApprovalRequest(Approval),
    /// The harness no longer waits for this approval or question.
    RequestClosed(String),
    QuestionRequest {
        id: String,
        questions: Vec<Question>,
    },
    Usage(Usage),
    RateLimits(Vec<RateWindow>),
    /// Non-empty lists replace the ones known so far.
    Catalog(Catalog),
    ModelChanged(String),
    ModeChanged(String),
    EffortChanged(String),
    Compacted,
    /// The last `turns` turns are gone from the harness's history.
    Rewound {
        turns: u32,
    },
    /// Worth a line in the transcript; the turn goes on.
    Notice(String),
    /// A passing hiccup the harness handles itself ("retrying in 4 s").
    Retrying(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessError {
    /// The program could not be started; the text says what to do about it.
    Spawn(String),
    Unsupported(&'static str),
    NotStarted,
    Other(String),
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(m) | Self::Other(m) => f.write_str(m),
            Self::Unsupported(what) => write!(f, "this harness can't {what}"),
            Self::NotStarted => f.write_str("the session hasn't started"),
        }
    }
}

impl std::error::Error for HarnessError {}

/// One harness session. See the module docs for the rules.
pub trait HarnessAdapter: Send {
    fn kind(&self) -> HarnessId;
    fn capabilities(&self) -> Capabilities;

    /// Spawn the process and begin (or resume, or fork) the session.
    /// Prompts sent before it is ready are queued, in order.
    fn start(&mut self, cfg: SessionConfig) -> Result<(), HarnessError>;
    /// Learn the catalog without starting a conversation or spending
    /// anything. Ends in a `Catalog` event, or in `Exited`.
    fn probe(&mut self, cfg: SessionConfig) -> Result<(), HarnessError>;
    fn poll_events(&mut self) -> Vec<HarnessEvent>;

    fn send_prompt(&mut self, text: &str) -> Result<(), HarnessError>;
    /// Add to the running turn; only with `Capabilities::steer`.
    fn steer(&mut self, _text: &str) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("take a message mid-turn"))
    }
    /// Ask the running turn to stop; it answers with `TurnEnded`.
    fn interrupt(&mut self) -> Result<(), HarnessError>;
    fn respond_approval(&mut self, req: &str, option: &str) -> Result<(), HarnessError>;
    /// `None` declines to answer.
    fn respond_question(
        &mut self,
        req: &str,
        answers: Option<&[Answer]>,
    ) -> Result<(), HarnessError>;

    fn set_model(&mut self, _model: Option<&str>) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("switch models"))
    }
    fn set_effort(&mut self, _effort: Option<&str>) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("change effort"))
    }
    fn set_mode(&mut self, _mode: Option<&str>) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("switch modes"))
    }
    fn compact(&mut self) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("compact its context"))
    }
    fn rollback(&mut self, _turns: u32) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("rewind turns"))
    }

    /// End the process and everything it started. May take up to a second;
    /// callers closing several sessions do it on threads.
    fn stop(&mut self);
}

/// Maximum bytes kept in a single `ToolResult.output` (T3 `#12758`).
pub const TOOL_OUTPUT_CAP: usize = 32 * 1024;

/// Cap large tool/diff outputs at `TOOL_OUTPUT_CAP` bytes on a UTF-8 char
/// boundary so lockfile/build dumps cannot stall the TUI.
pub fn cap_tool_output(s: String) -> String {
    if s.len() <= TOOL_OUTPUT_CAP {
        return s;
    }
    let mut end = TOOL_OUTPUT_CAP;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let dropped = s.len() - end;
    format!("{}\n… [truncated {dropped} bytes]", &s[..end])
}

/// Build the adapter for `kind`. `binary` replaces its usual program.
pub fn adapter_for(kind: HarnessId, binary: Option<&str>) -> Box<dyn HarnessAdapter> {
    match kind {
        HarnessId::Claude => Box::new(claude::ClaudeAdapter::new(binary)),
        HarnessId::Codex => Box::new(codex::CodexAdapter::new(binary)),
        HarnessId::OpenCode => Box::new(opencode::OpenCodeAdapter::new(binary)),
        HarnessId::Antigravity => Box::new(acp::AcpAdapter::new(
            HarnessId::Antigravity,
            binary.unwrap_or("agy"),
            &["acp"],
        )),
        HarnessId::Acp => Box::new(acp::AcpAdapter::new(
            HarnessId::Acp,
            binary.unwrap_or(""),
            &[],
        )),
    }
}
