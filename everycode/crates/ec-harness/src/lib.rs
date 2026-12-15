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

/// Native modes advertised by harnesses that don't send a dynamic mode list
/// up front. ACP agents (`opencode`, `antigravity`, `acp`) advertise their
/// own modes in `session/new` (`availableModes`) and are mirrored verbatim.
pub fn native_modes_for(kind: HarnessId) -> &'static [&'static str] {
    match kind {
        HarnessId::Claude => &[
            "default",
            "acceptEdits",
            "plan",
            "auto",
            "dontAsk",
            "bypassPermissions",
        ],
        HarnessId::Codex => &["on-request", "untrusted", "never", "read-only"],
        HarnessId::OpenCode | HarnessId::Antigravity | HarnessId::Acp => &[],
    }
}

/// What a harness can be asked to do after a session starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub supports_effort: bool,
    pub supports_mode: bool,
    pub supports_usage: bool,
    pub supports_resume: bool,
    pub supports_approvals: bool,
    pub supports_compact: bool,
    pub supports_fork: bool,
    pub supports_rollback: bool,
    pub supports_steer: bool,
    pub supports_rate_limits: bool,
    pub supports_user_input: bool,
}

#[allow(clippy::derivable_impls)]
impl Default for Capabilities {
    fn default() -> Self {
        Self {
            supports_effort: false,
            supports_mode: false,
            supports_usage: false,
            supports_resume: false,
            supports_approvals: false,
            supports_compact: false,
            supports_fork: false,
            supports_rollback: false,
            supports_steer: false,
            supports_rate_limits: false,
            supports_user_input: false,
        }
    }
}

/// Token/cost totals reported by a harness (per turn, or cumulative where
/// the harness only reports cumulative numbers).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsageSnapshot {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: Option<f64>,
    /// Point-in-time context window size (not summed by consumers).
    pub context_window: Option<u64>,
    /// Point-in-time context tokens in use (not summed by consumers).
    pub context_used: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOptionInfo {
    pub id: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RateWindow {
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionInfo {
    pub header: String,
    pub question: String,
    pub options: Vec<(String, String)>,
    pub multi_select: bool,
}

/// How to open a session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub kind: HarnessId,
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Effort override; `None` leaves the harness's own default untouched.
    pub effort: Option<Effort>,
    /// Native harness mode override; `None` leaves the harness's own default untouched.
    pub mode: Option<String>,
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
            effort: None,
            mode: None,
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
    Catalog {
        models: Vec<ModelInfo>,
        modes: Vec<String>,
        commands: Vec<CommandInfo>,
        config_options: Vec<ConfigOptionInfo>,
    },
    RateLimits {
        windows: Vec<RateWindow>,
    },
    UserInputRequest {
        id: String,
        questions: Vec<QuestionInfo>,
    },
    Compacted {},
    Rewound {
        turns: u32,
    },
    /// Harness reported its active native mode (e.g. ACP `currentModeId`).
    ModeChanged {
        mode: String,
    },
    /// Harness reported its active native model (e.g. ACP `currentModelId`).
    ModelChanged {
        model: String,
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
    fn set_effort(&mut self, id: &SessionId, effort: Option<Effort>) -> Result<(), HarnessError>;
    fn set_mode(&mut self, id: &SessionId, mode: Option<&str>) -> Result<(), HarnessError>;
    fn respond_approval(
        &mut self,
        id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError>;
    fn interrupt(&mut self, id: &SessionId) -> Result<(), HarnessError>;
    fn poll_events(&mut self) -> Vec<HarnessEvent>;

    fn compact(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("compact not supported".into()))
    }
    fn fork(&mut self, _id: &SessionId) -> Result<SessionId, HarnessError> {
        Err(HarnessError::Unsupported("fork not supported".into()))
    }
    fn rollback(&mut self, _id: &SessionId, _turns: u32) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("rollback not supported".into()))
    }
    fn steer(&mut self, id: &SessionId, text: &str) -> Result<(), HarnessError> {
        self.send_prompt(id, text)
    }
    fn read_rate_limits(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported(
            "rate limits not supported".into(),
        ))
    }
    fn respond_user_input(
        &mut self,
        _id: &SessionId,
        _req_id: &str,
        _answers: &str,
    ) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported("user input not supported".into()))
    }
    fn stop(&mut self, id: &SessionId) -> Result<(), HarnessError> {
        self.interrupt(id)
    }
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

/// Extract a clean rate-limit / 429 cooldown message when structured fields
/// (`resetAt`/`reset_at`/`retry_after`) or error text carry one (T3 `#39691`).
pub fn format_rate_limit_notice(v: &serde_json::Value, msg: &str) -> Option<String> {
    let ty = v
        .get("error_type")
        .or_else(|| v.pointer("/error/type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let lower = msg.to_ascii_lowercase();
    let is_rl = ty.eq_ignore_ascii_case("rate_limit")
        || ty.eq_ignore_ascii_case("rate_limit_error")
        || lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("too many requests");
    if !is_rl {
        return None;
    }
    let reset = v
        .get("resetAt")
        .or_else(|| v.get("reset_at"))
        .or_else(|| v.pointer("/error/resetAt"))
        .or_else(|| v.pointer("/error/reset_at"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            v.get("retry_after")
                .or_else(|| v.pointer("/error/retry_after"))
                .and_then(serde_json::Value::as_u64)
                .map(|secs| format!("{secs}s"))
        })
        .or_else(|| {
            // Fallback: parse "try again in <token>" or "retry after <token>"
            for marker in ["try again in ", "retry after ", "resets in "] {
                if let Some(pos) = lower.find(marker) {
                    let rest = &msg[pos + marker.len()..];
                    let tok: String = rest
                        .split(['.', ',', ';', '\n', ')'])
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    if !tok.is_empty() && tok.len() <= 32 {
                        return Some(tok);
                    }
                }
            }
            None
        });
    Some(match reset {
        Some(r) => format!("rate limited (resets {r}): {msg}"),
        None => format!("rate limited: {msg}"),
    })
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
    fn native_modes_per_harness() {
        assert!(native_modes_for(HarnessId::Claude).contains(&"plan"));
        assert!(!native_modes_for(HarnessId::Claude).contains(&"ask"));
        assert!(native_modes_for(HarnessId::Codex).contains(&"on-request"));
        assert!(native_modes_for(HarnessId::OpenCode).is_empty());
        assert!(native_modes_for(HarnessId::Antigravity).is_empty());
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
    fn capabilities_default_all_false() {
        let c = Capabilities::default();
        assert!(!c.supports_effort);
        assert!(!c.supports_mode);
        assert!(!c.supports_usage);
        assert!(!c.supports_resume);
        assert!(!c.supports_approvals);
        assert!(!c.supports_compact);
        assert!(!c.supports_fork);
        assert!(!c.supports_rollback);
        assert!(!c.supports_steer);
        assert!(!c.supports_rate_limits);
        assert!(!c.supports_user_input);
    }

    #[test]
    fn usage_snapshot_default_new_fields() {
        let u = UsageSnapshot::default();
        assert_eq!(u.cache_write_tokens, 0);
        assert_eq!(u.context_window, None);
        assert_eq!(u.context_used, None);
    }

    struct StubAdapter {
        sent: Vec<String>,
        interrupted: Vec<SessionId>,
    }

    impl HarnessAdapter for StubAdapter {
        fn kind(&self) -> HarnessId {
            HarnessId::Claude
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn start_session(&mut self, _cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
            Ok(SessionHandle {
                id: SessionId("stub".into()),
            })
        }
        fn send_prompt(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
            self.sent.push(text.to_string());
            Ok(())
        }
        fn set_model(&mut self, _id: &SessionId, _model: &str) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_effort(&mut self, _id: &SessionId, _effort: Option<Effort>) -> Result<(), HarnessError> {
            Ok(())
        }
        fn set_mode(&mut self, _id: &SessionId, _mode: Option<&str>) -> Result<(), HarnessError> {
            Ok(())
        }
        fn respond_approval(
            &mut self,
            _id: &SessionId,
            _req_id: &str,
            _decision: Approval,
        ) -> Result<(), HarnessError> {
            Ok(())
        }
        fn interrupt(&mut self, id: &SessionId) -> Result<(), HarnessError> {
            self.interrupted.push(id.clone());
            Ok(())
        }
        fn poll_events(&mut self) -> Vec<HarnessEvent> {
            Vec::new()
        }
    }

    #[test]
    fn trait_default_methods_unsupported() {
        let mut a = StubAdapter {
            sent: Vec::new(),
            interrupted: Vec::new(),
        };
        let id = SessionId("s1".into());
        assert!(matches!(a.compact(&id), Err(HarnessError::Unsupported(_))));
        assert!(matches!(a.fork(&id), Err(HarnessError::Unsupported(_))));
        assert!(matches!(
            a.rollback(&id, 1),
            Err(HarnessError::Unsupported(_))
        ));
        assert!(matches!(
            a.read_rate_limits(&id),
            Err(HarnessError::Unsupported(_))
        ));
        assert!(matches!(
            a.respond_user_input(&id, "r1", "{}"),
            Err(HarnessError::Unsupported(_))
        ));
    }

    #[test]
    fn trait_default_steer_and_stop_delegate() {
        let mut a = StubAdapter {
            sent: Vec::new(),
            interrupted: Vec::new(),
        };
        let id = SessionId("s1".into());
        a.steer(&id, "hello").unwrap();
        assert_eq!(a.sent, vec!["hello".to_string()]);
        a.stop(&id).unwrap();
        assert_eq!(a.interrupted, vec![id]);
    }

    #[test]
    fn session_config_default() {
        let c = SessionConfig::default();
        assert_eq!(c.kind, HarnessId::Claude);
        assert_eq!(c.effort, None);
        assert_eq!(c.mode, None);
        assert!(c.resume.is_none() && c.model.is_none());
    }
}
