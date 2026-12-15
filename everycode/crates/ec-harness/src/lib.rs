//! Thin multi-harness orchestration layer for `everycode`.
//!
//! Vocabulary (`SessionId`, `AgentId`, `TurnId`, `Effort`) follows Skink's
//! wire-free agent vocabulary (`skink-ai/src/agent.rs`, MIT/Apache-2.0,
//! Copyright the Skink authors), re-expressed for the unified harness
//! contract. Adapter logic (Claude Code stream-json spawning/parsing, Codex
//! app-server thread/turn lifecycle, generic ACP) follows the adapter
//! designs described in T3 Code (`pingdotgg/t3code`, MIT) per
//! `everycode/TODO.md` §3B — no local T3 Code checkout was available, so that
//! logic is implemented from the spec, not ported line-by-line. The ACP
//! framing (NDJSON JSON-RPC, `session/*` methods, permission outcome shape)
//! follows Skink's `skink-ai/src/acp/{wire,client}.rs` (MIT/Apache-2.0).

pub mod acp;
pub mod claude;
pub mod codex;
pub mod opencode;
pub mod process;

use std::fmt;
use std::path::PathBuf;

pub use ec_context::HarnessId;

/// Agent/process-assigned handle (Skink `AgentId` vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AgentId(pub u64);

/// Harness-assigned conversation id (ACP `sessionId`, Claude `--resume` id,
/// Codex thread id). Before the harness assigns one, adapters use a
/// `pending-…` placeholder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub String);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One prompt turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TurnId(pub u64);

/// How hard the model should think.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    /// Accepts the canonical spellings plus `xhigh` (Claude Code's extra
    /// tier, folded into `Max`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" | "minimal" | "min" => Some(Self::Low),
            "medium" | "med" | "normal" => Some(Self::Medium),
            "high" => Some(Self::High),
            "max" | "xhigh" | "maximum" | "highest" => Some(Self::Max),
            _ => None,
        }
    }
}

/// Normalized permission stance requested from a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Ask,
    AutoEdit,
    Plan,
    FullAuto,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoEdit => "auto-edit",
            Self::Plan => "plan",
            Self::FullAuto => "full-auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "auto-edit" | "autoedit" | "auto_edit" | "edit" => Some(Self::AutoEdit),
            "plan" => Some(Self::Plan),
            "full-auto" | "fullauto" | "full_auto" | "bypass" => Some(Self::FullAuto),
            _ => None,
        }
    }

    /// One-line description of the approval stance, for status bars/help.
    pub fn permission_hint(self) -> &'static str {
        match self {
            Self::Ask => "ask before commands and edits",
            Self::AutoEdit => "edits run; commands may ask",
            Self::Plan => "read-only; plan for approval first",
            Self::FullAuto => "no approvals; runs without asking",
        }
    }
}

/// What a harness can be asked to do after a session starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub supports_effort: bool,
    pub supports_mode: bool,
    pub supports_usage: bool,
    pub supports_resume: bool,
    pub supports_approvals: bool,
}

/// Token/cost totals reported by a harness (per turn, or cumulative where
/// the harness only reports cumulative numbers).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsageSnapshot {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// How to open a session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub kind: HarnessId,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Effort,
    pub mode: Mode,
    /// Resume this native session instead of starting a new one.
    pub resume: Option<SessionId>,
    /// Text prepended to the first prompt (e.g. a handoff packet).
    pub seed_prompt: Option<String>,
    /// Binary override (required for the generic `Acp` kind).
    pub binary: Option<String>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            kind: HarnessId::Claude,
            cwd: PathBuf::from("."),
            model: None,
            effort: Effort::default(),
            mode: Mode::default(),
            resume: None,
            seed_prompt: None,
            binary: None,
        }
    }
}

impl SessionConfig {
    pub fn new(kind: HarnessId, cwd: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            cwd: cwd.into(),
            ..Self::default()
        }
    }
}

/// Handle returned by `start_session`. `id` is the harness's native session
/// id once known (adapters emit `SessionStarted` when it arrives and may
/// update their internal id; callers should re-read it from that event).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionHandle {
    pub id: SessionId,
}

/// One normalized thing a harness told us.
#[derive(Debug, Clone, PartialEq)]
pub enum HarnessEvent {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    ToolCall {
        id: String,
        title: String,
        kind: String,
        status: String,
    },
    ToolResult {
        id: String,
        output: String,
    },
    Usage(UsageSnapshot),
    ApprovalRequest {
        id: String,
        title: String,
        options: Vec<String>,
    },
    Done {
        stop: String,
    },
    Error {
        message: String,
    },
    Notice {
        message: String,
    },
    SessionStarted {
        id: SessionId,
    },
}

/// The user's answer to an `ApprovalRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Once,
    Always,
    Reject,
}

impl Approval {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessError {
    Spawn(String),
    Unsupported(String),
    NotStarted,
    Closed(String),
    Other(String),
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(m) => write!(f, "spawn failed: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::NotStarted => write!(f, "session not started"),
            Self::Closed(m) => write!(f, "closed: {m}"),
            Self::Other(m) => write!(f, "error: {m}"),
        }
    }
}

impl std::error::Error for HarnessError {}

/// One native harness session behind a normalized control surface.
///
/// `poll_events` is non-blocking (Skink's poll seam): drain it after each
/// UI tick; an empty vec means "nothing new".
pub trait HarnessAdapter: Send {
    fn kind(&self) -> HarnessId;
    fn capabilities(&self) -> Capabilities;
    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError>;
    fn send_prompt(&mut self, id: &SessionId, text: &str) -> Result<(), HarnessError>;
    fn set_model(&mut self, id: &SessionId, model: &str) -> Result<(), HarnessError>;
    fn set_effort(&mut self, id: &SessionId, effort: Effort) -> Result<(), HarnessError>;
    fn set_mode(&mut self, id: &SessionId, mode: Mode) -> Result<(), HarnessError>;
    fn respond_approval(
        &mut self,
        id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError>;
    fn interrupt(&mut self, id: &SessionId) -> Result<(), HarnessError>;
    fn poll_events(&mut self) -> Vec<HarnessEvent>;
}

/// Build the adapter for `kind`. `binary` overrides the program for the
/// generic ACP kind (and the named ones, when a nonstandard path is needed).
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

/// Known ACP agents as `(kind, program, args)` — the same short list Skink
/// ships (Zed's list), narrowed to the harnesses everycode supports.
pub fn known_acp_agents() -> Vec<(HarnessId, &'static str, Vec<&'static str>)> {
    vec![
        (HarnessId::OpenCode, "opencode", vec!["acp"]),
        (HarnessId::Antigravity, "agy", vec!["acp"]),
        (HarnessId::Acp, "acp", vec![]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_parse_table() {
        for (s, want) in [
            ("low", Effort::Low),
            ("medium", Effort::Medium),
            ("high", Effort::High),
            ("max", Effort::Max),
            (" xhigh ", Effort::Max),
            ("LOW", Effort::Low),
        ] {
            assert_eq!(Effort::parse(s), Some(want), "{s}");
        }
        assert_eq!(Effort::parse("turbo"), None);
        assert_eq!(Effort::Low.as_str(), "low");
        assert_eq!(Effort::Max.as_str(), "max");
    }

    #[test]
    fn mode_parse_table() {
        for (s, want) in [
            ("ask", Mode::Ask),
            ("auto-edit", Mode::AutoEdit),
            ("plan", Mode::Plan),
            ("full-auto", Mode::FullAuto),
            ("auto_edit", Mode::AutoEdit),
            ("FULL-AUTO", Mode::FullAuto),
        ] {
            assert_eq!(Mode::parse(s), Some(want), "{s}");
        }
        assert_eq!(Mode::parse("yolo"), None);
        assert_eq!(Mode::FullAuto.as_str(), "full-auto");
        assert!(!Mode::Plan.permission_hint().is_empty());
    }

    #[test]
    fn approval_and_ids() {
        assert_eq!(Approval::Once.as_str(), "once");
        assert_eq!(Approval::Always.as_str(), "always");
        assert_eq!(Approval::Reject.as_str(), "reject");
        assert_eq!(SessionId("abc".into()).to_string(), "abc");
        let _ = (AgentId(1), TurnId(2));
    }

    #[test]
    fn factory_kinds_and_trait_object() {
        for kind in [
            HarnessId::Claude,
            HarnessId::Codex,
            HarnessId::OpenCode,
            HarnessId::Antigravity,
            HarnessId::Acp,
        ] {
            let mut a: Box<dyn HarnessAdapter> = adapter_for(kind, None);
            assert_eq!(a.kind(), kind);
            let _ = a.capabilities();
            assert!(a.poll_events().is_empty());
        }
        let agents = known_acp_agents();
        assert_eq!(agents.len(), 3);
        assert_eq!(agents[0].1, "opencode");
        assert_eq!(agents[1].1, "agy");
    }

    #[test]
    fn generic_acp_without_binary_is_unsupported() {
        let mut a = adapter_for(HarnessId::Acp, None);
        let cfg = SessionConfig::new(HarnessId::Acp, ".");
        match a.start_session(cfg) {
            Err(HarnessError::Unsupported(_)) => {}
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn session_config_default() {
        let c = SessionConfig::default();
        assert_eq!(c.kind, HarnessId::Claude);
        assert_eq!(c.effort, Effort::Medium);
        assert_eq!(c.mode, Mode::Ask);
        assert!(c.resume.is_none() && c.model.is_none());
    }
}
