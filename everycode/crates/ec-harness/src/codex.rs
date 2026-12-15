//! Codex `app-server` adapter: NDJSON JSON-RPC over stdio (`codex app-server
//! --stdio`, verified against the installed binary), thread/turn lifecycle,
//! approval replies, token usage.
//!
//! Logic per `everycode/TODO.md` §3B (from T3 Code's `CodexAdapter.ts`
//! design; implemented from the spec — see `lib.rs` header). Protocol shapes
//! verified against the installed binary's generated schema
//! (`codex app-server generate-json-schema`): `initialize` needs
//! `clientInfo{name,version}`; `thread/start` takes `approvalPolicy`
//! (`AskForApproval`: `untrusted|on-request|never|{granular}`) and `model`;
//! `turn/start` takes `input`, `model`, `effort` (string); usage arrives on
//! `thread/tokenUsage/updated` as thread-CUMULATIVE `tokenUsage.total`
//! (`tokenUsage.last` is only the last model call); approval decisions are
//! `accept|acceptForSession|decline|cancel`.
//!
//! Usage semantics: `parse_line` emits the raw cumulative totals, and
//! `poll_events` converts each `Usage` into a per-event delta (see
//! `CodexAdapter::usage_delta`) before pushing it out, so accumulating
//! consumers never double-count Codex's cumulative numbers.
//!
//! Phase 5.3 schema facts (verified against codex-cli 0.174.0's
//! `generate-json-schema`):
//! - `thread/start`, `thread/resume` and `thread/fork` take approval as
//!   `approvalPolicy` and sandbox as `"sandbox": SandboxMode` — a STRING
//!   enum (`read-only|workspace-write|danger-full-access`), NOT a
//!   `sandboxPolicy` object. The object form (`{"type":"workspaceWrite"}`
//!   etc., `SandboxPolicy`) appears only on `turn/start`.
//! - `model/list` takes `{cursor?,includeHidden?,limit?,modelProvider?}`
//!   (all optional) and returns `{data:[{id,displayName,model,…}],
//!   nextCursor}`.
//! - `thread/compact/start {threadId}` returns `{}`; completion arrives as
//!   the `thread/compacted` notification `{threadId,turnId}`
//!   (`ContextCompactedNotification`, marked deprecated in favour of the
//!   `contextCompaction` item — both are mapped to `Compacted` here).
//! - There is NO `thread/rollback`/`numTurns` in this protocol version:
//!   turn-count rollback is `thread/revert {threadId,beforeTurnId}`
//!   (replaces history with the prefix before one turn), answered by
//!   `ThreadRevertResponse{thread,…}`; `thread/reverted {threadId}` also
//!   exists but carries no turn count.
//! - `turn/steer` requires `{threadId, expectedTurnId, input}` —
//!   `expectedTurnId` is a precondition on the active turn; `input` items
//!   are `UserInput` (`{"type":"text","text":…}` like `turn/start`).
//! - `account/rateLimits/read {}` returns
//!   `{rateLimits:{primary,secondary:{usedPercent,resetsAt(int64|null),
//!   windowDurationMins}},…}` (`GetAccountRateLimitsResponse`).
//! - `thread/tokenUsage/updated` params carry `tokenUsage:
//!   ThreadTokenUsage{last,total,modelContextWindow(int64|null)}` —
//!   `modelContextWindow` is a sibling of `last`/`total`, and each
//!   `TokenUsageBreakdown` carries `cacheWriteInputTokens`.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::Process;
use crate::{
    Approval, Capabilities, Effort, HarnessAdapter, HarnessError, HarnessEvent, HarnessId,
    ModelInfo, RateWindow, SessionConfig, SessionHandle, SessionId, UsageSnapshot,
};

/// Codex client state machine (one explicit value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexState {
    Starting,
    Initializing,
    ThreadStarting,
    Ready,
    Closed,
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// `(approvalPolicy, sandbox)` for an explicit native Codex mode string.
/// Returns `None` when no mode override is set so Codex keeps its own defaults.
fn mode_policies(mode: &str) -> Option<(&'static str, &'static str)> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "on-request" => Some(("on-request", "workspace-write")),
        "untrusted" => Some(("untrusted", "workspace-write")),
        "read-only" | "plan" => Some(("on-request", "read-only")),
        "never" => Some(("never", "danger-full-access")),
        _ => None,
    }
}

/// Thread id from a `thread/start|resume|fork` result (`thread.id`, with a
/// flat `threadId` fallback for shapes tests/fixtures use).
fn thread_id_from(result: &Value) -> Option<String> {
    result
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|t| !t.is_empty())
        .or_else(|| {
            let t = s(result, "threadId");
            (!t.is_empty()).then_some(t)
        })
}

/// `model/list` result → `Catalog` event (`data[].id`/`displayName`/`model`
/// per schema; first non-empty of displayName/id/model labels each entry,
/// entries with no usable id are skipped).
fn catalog_from(result: &Value) -> HarnessEvent {
    let models = result
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|m| {
                    let id = [s(m, "id"), s(m, "model")]
                        .into_iter()
                        .find(|x| !x.is_empty())?;
                    let label = [s(m, "displayName"), id.clone()]
                        .into_iter()
                        .find(|x| !x.is_empty())
                        .unwrap_or_else(|| id.clone());
                    Some(ModelInfo { id, label })
                })
                .collect()
        })
        .unwrap_or_default();
    HarnessEvent::Catalog {
        models,
        modes: Vec::new(),
        commands: Vec::new(),
        config_options: Vec::new(),
    }
}

/// `account/rateLimits/read` result → `RateLimits` event. Each present,
/// non-null `primary`/`secondary` window becomes a row; `resetsAt` (unix
/// seconds) is kept as its raw seconds string.
fn rate_limits_from(result: &Value) -> Option<HarnessEvent> {
    let snap = result.get("rateLimits").unwrap_or(result);
    if !snap.is_object() {
        return None;
    }
    let windows = ["primary", "secondary"]
        .into_iter()
        .filter_map(|label| {
            let w = snap.get(label).filter(|w| !w.is_null())?;
            let resets_at = match w.get("resetsAt") {
                None | Some(Value::Null) => None,
                Some(v) => v
                    .as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
                    .or_else(|| v.as_f64().map(|n| (n as i64).to_string()))
                    .or_else(|| v.as_str().map(str::to_owned)),
            };
            Some(RateWindow {
                label: label.to_owned(),
                used_percent: w.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0),
                resets_at,
            })
        })
        .collect();
    Some(HarnessEvent::RateLimits { windows })
}

/// Turn to revert before, for a turn-count rollback over the turns this
/// adapter has seen: rewinding `n` turns of `[t1, t2, t3]` reverts before
/// `t(4-n)` (`thread/revert` semantics). `None` when `n` is 0 or exceeds
/// the known history.
fn rollback_before_turn(turn_ids: &[String], turns: u32) -> Option<String> {
    let idx = turn_ids.len().checked_sub(turns as usize)?;
    if turns == 0 {
        return None;
    }
    turn_ids.get(idx).cloned()
}

fn usage_from(v: &Value) -> Option<UsageSnapshot> {
    // Accept TokenUsageBreakdown-shaped objects at any tested nesting.
    // `thread/tokenUsage/updated` carries both `total` (thread-cumulative)
    // and `last` (single model call); prefer `total` — it is the cumulative
    // value `usage_delta` diffs against. Fall back to `last` only when no
    // `total` is present.
    let node = v
        .get("tokenUsage")
        .and_then(|t| t.get("total"))
        .or_else(|| v.get("tokenUsage").and_then(|t| t.get("last")))
        .or_else(|| v.get("usage"))
        .or_else(|| v.get("tokenUsage"))
        .unwrap_or(v);
    let pick = |k: &str| node.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (p, c, cached, cache_write) = (
        pick("inputTokens"),
        pick("outputTokens"),
        pick("cachedInputTokens"),
        pick("cacheWriteInputTokens"),
    );
    if p == 0 && c == 0 && cached == 0 && node.get("inputTokens").is_none() {
        return None;
    }
    // `modelContextWindow` sits inside `tokenUsage`, sibling of
    // `last`/`total` (verified — see module header), not inside the
    // breakdown `node` was picked from.
    let context_window = v
        .get("tokenUsage")
        .and_then(|t| t.get("modelContextWindow"))
        .or_else(|| v.get("modelContextWindow"))
        .and_then(Value::as_u64)
        .filter(|w| *w > 0);
    Some(UsageSnapshot {
        prompt_tokens: p,
        completion_tokens: c,
        cached_tokens: cached,
        cache_write_tokens: cache_write,
        cost_usd: None,
        context_window,
        // Point-in-time context in use = cumulative input tokens of the
        // snapshot this came from (pre-delta value; `usage_delta` carries
        // it through unchanged rather than differencing it).
        context_used: Some(p),
    })
}

/// Parse one app-server line into events. Server *requests* become
/// `ApprovalRequest`s; responses/notifications the state machine needs
/// (thread id, turn completion) also surface here for tests, while
/// `poll_events` drives the lifecycle transitions.
///
/// `Usage` events carry Codex's raw CUMULATIVE totals; `poll_events`
/// converts them into deltas (see `CodexAdapter::usage_delta`) before
/// pushing them out, so this function's output must not be accumulated
/// directly.
pub fn parse_line(line: &str) -> Vec<HarnessEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let method = v.get("method").and_then(Value::as_str).unwrap_or("");
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    let mut out = Vec::new();
    match method {
        "item/agentMessage/delta" => {
            let t = s(&params, "delta");
            if !t.is_empty() {
                out.push(HarnessEvent::Text { text: t });
            }
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" | "item/reasoning/delta" => {
            let t = s(&params, "delta");
            if !t.is_empty() {
                out.push(HarnessEvent::Reasoning { text: t });
            }
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item") {
                let kind = s(item, "type");
                // Message items stream as deltas; only real tools surface here.
                const MESSAGE_KINDS: &[&str] = &["agentMessage", "reasoning", "userMessage"];
                // Current compaction signal (the `thread/compacted`
                // notification is deprecated in its favour): surface the
                // completion, not a tool row.
                if kind == "contextCompaction" {
                    if method == "item/completed" {
                        out.push(HarnessEvent::Compacted {});
                    }
                } else if !kind.is_empty() && !MESSAGE_KINDS.contains(&kind.as_str()) {
                    let title = {
                        let cmd = item
                            .get("command")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .filter(|c| !c.is_empty())
                            .unwrap_or_else(|| s(item, "command"));
                        if cmd.is_empty() { kind.clone() } else { cmd }
                    };
                    out.push(HarnessEvent::ToolCall {
                        id: s(item, "id"),
                        title,
                        kind: kind.clone(),
                        status: if method == "item/started" {
                            "running".into()
                        } else {
                            "completed".into()
                        },
                    });
                    if method == "item/completed" {
                        let output = s(item, "aggregatedOutput");
                        if !output.is_empty() {
                            out.push(HarnessEvent::ToolResult {
                                id: s(item, "id"),
                                output: crate::cap_tool_output(output),
                            });
                        }
                    }
                }
            }
        }
        "thread/tokenUsage/updated" => {
            if let Some(u) = usage_from(&params) {
                out.push(HarnessEvent::Usage(u));
            }
        }
        // Verified completion notification for `thread/compact/start`
        // (`{threadId, turnId}`); deprecated but still in the schema.
        "thread/compacted" => out.push(HarnessEvent::Compacted {}),
        "error" => {
            let will_retry = params
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let msg = params
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| params.get("message").and_then(Value::as_str))
                .unwrap_or("codex error")
                .to_owned();
            if will_retry {
                out.push(HarnessEvent::Notice {
                    message: format!("retrying: {msg}"),
                });
            } else {
                let message = crate::format_rate_limit_notice(&params, &msg).unwrap_or(msg);
                out.push(HarnessEvent::Error { message });
            }
        }
        "turn/completed" => {
            let turn = params.get("turn").cloned().unwrap_or(Value::Null);
            if let Some(u) = usage_from(&turn) {
                out.push(HarnessEvent::Usage(u));
            }
            let status = s(&turn, "status");
            if status == "failed" {
                let msg = turn
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("codex turn failed")
                    .to_owned();
                out.push(HarnessEvent::Error { message: msg });
            } else {
                out.push(HarnessEvent::Done {
                    stop: if status.is_empty() {
                        "completed".into()
                    } else {
                        status
                    },
                });
            }
        }
        "thread/started" => {
            if let Some(id) = params.pointer("/thread/id").and_then(Value::as_str) {
                out.push(HarnessEvent::SessionStarted {
                    id: SessionId(id.to_owned()),
                });
            }
        }
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => {
            let title = approval_title(&params, method);
            if let Some(id) = v.get("id") {
                out.push(HarnessEvent::ApprovalRequest {
                    id: id.to_string(),
                    title,
                    options: vec!["accept".into(), "acceptForSession".into(), "decline".into()],
                });
            }
        }
        _ => {}
    }
    out
}

fn approval_title(params: &Value, method: &str) -> String {
    if let Some(cmd) = params
        .get("command")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|c| !c.is_empty())
    {
        return cmd;
    }
    if let Some(changes) = params.get("changes").and_then(Value::as_array) {
        let paths: Vec<String> = changes
            .iter()
            .map(|c| s(c, "path"))
            .filter(|p| !p.is_empty())
            .collect();
        if !paths.is_empty() {
            return format!("file change: {}", paths.join(", "));
        }
    }
    method.rsplit('/').nth(1).unwrap_or(method).to_owned()
}

/// Codex app-server adapter.
pub struct CodexAdapter {
    binary: String,
    state: CodexState,
    proc: Option<Process>,
    next_id: u64,
    pending: HashMap<u64, String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    cwd: String,
    model: Option<String>,
    effort: Option<Effort>,
    mode: Option<String>,
    seed_prompt: Option<String>,
    resume: Option<String>,
    queued_prompt: Option<String>,
    notices: Vec<HarnessEvent>,
    /// Raw JSON-RPC id (stringified form is the map key) per approval.
    pending_approvals: HashMap<String, Value>,
    /// Thread id whose `SessionStarted` was already emitted (the
    /// `thread/started` notification and the `thread/start` result race).
    emitted_started: Option<String>,
    /// Last cumulative usage totals seen (tokens only; Codex reports no
    /// cost). `usage_delta` diffs each new cumulative snapshot against
    /// this; reset to zero when the thread id changes.
    prev_usage: UsageSnapshot,
    /// Turn ids seen on this thread, in order (for `thread/revert`
    /// rollbacks, which address turns by id — see `rollback_before_turn`).
    turn_ids: Vec<String>,
    /// Thread id for which `model/list` was already requested (the
    /// catalog is asked for once per thread, when it becomes Ready).
    catalog_for: Option<String>,
    /// First reasoning delta method seen per `itemId` (dedupes summary vs raw text).
    reasoning_stream_kind: HashMap<String, String>,
}

impl CodexAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self {
            binary: binary.unwrap_or("codex").to_owned(),
            state: CodexState::Starting,
            proc: None,
            next_id: 1,
            pending: HashMap::new(),
            thread_id: None,
            turn_id: None,
            cwd: ".".into(),
            model: None,
            effort: None,
            mode: None,
            seed_prompt: None,
            resume: None,
            queued_prompt: None,
            notices: Vec::new(),
            pending_approvals: HashMap::new(),
            emitted_started: None,
            prev_usage: UsageSnapshot::default(),
            turn_ids: Vec::new(),
            catalog_for: None,
            reasoning_stream_kind: HashMap::new(),
        }
    }

    /// Convert one cumulative Codex usage snapshot into the delta since
    /// the previously seen snapshot (per component), and remember the new
    /// cumulative totals. A component that went DOWN (cur < prev, e.g. a
    /// new/resumed thread restarting its counters) is treated as fresh:
    /// its delta is the current value itself. Cost is always `None` —
    /// Codex usage carries no cost. `prev_usage` then becomes `cur`, so
    /// the next delta is measured from the reset point.
    ///
    /// `context_window`/`context_used` are point-in-time, not cumulative,
    /// so they are never differenced: the delta carries through the
    /// latest cumulative snapshot's values, falling back to the previous
    /// snapshot's when the newest one doesn't report them.
    fn usage_delta(&mut self, u: UsageSnapshot) -> UsageSnapshot {
        let comp = |cur: u64, prev: u64| if cur < prev { cur } else { cur - prev };
        let delta = UsageSnapshot {
            prompt_tokens: comp(u.prompt_tokens, self.prev_usage.prompt_tokens),
            completion_tokens: comp(u.completion_tokens, self.prev_usage.completion_tokens),
            cached_tokens: comp(u.cached_tokens, self.prev_usage.cached_tokens),
            cache_write_tokens: comp(u.cache_write_tokens, self.prev_usage.cache_write_tokens),
            cost_usd: None,
            context_window: u.context_window.or(self.prev_usage.context_window),
            context_used: u.context_used.or(self.prev_usage.context_used),
        };
        self.prev_usage = u;
        delta
    }

    /// `Usage` events from `parse_line` are cumulative; rewrite them as
    /// deltas. All other events pass through unchanged.
    fn as_delta(&mut self, ev: HarnessEvent) -> HarnessEvent {
        match ev {
            HarnessEvent::Usage(u) => HarnessEvent::Usage(self.usage_delta(u)),
            other => other,
        }
    }

    /// Emit `SessionStarted` once per thread id.
    fn push_started(&mut self, id: &str, out: &mut Vec<HarnessEvent>) {
        if self.emitted_started.as_deref() != Some(id) {
            self.emitted_started = Some(id.to_owned());
            out.push(HarnessEvent::SessionStarted {
                id: SessionId(id.to_owned()),
            });
        }
    }

    pub fn state(&self) -> CodexState {
        self.state
    }

    fn send(&mut self, value: Value) -> Result<(), HarnessError> {
        let p = self.proc.as_ref().ok_or(HarnessError::NotStarted)?;
        p.write_line(&value.to_string())
            .map_err(HarnessError::Closed)
    }

    fn call(&mut self, method: &str, params: Value, purpose: &str) -> Result<u64, HarnessError> {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, purpose.to_owned());
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        Ok(id)
    }

    fn flush_prompt(&mut self, out: &mut Vec<HarnessEvent>) {
        if self.state != CodexState::Ready {
            return;
        }
        let Some(mut text) = self.queued_prompt.take() else {
            return;
        };
        if let Some(seed) = self.seed_prompt.take()
            && !seed.is_empty()
        {
            text = format!("{seed}\n\n{text}");
        }
        let mut params = json!({
            "threadId": self.thread_id.clone().unwrap_or_default(),
            "input": [{"type":"text","text":text}],
        });
        if let Some(e) = self.effort {
            params["effort"] = json!(e.as_str());
        }
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        if let Err(e) = self.call("turn/start", params, "turn_start") {
            out.push(HarnessEvent::Error {
                message: e.to_string(),
            });
        }
    }

    fn on_thread_result(&mut self, result: &Value, out: &mut Vec<HarnessEvent>) {
        match thread_id_from(result) {
            Some(tid) => {
                // A different thread restarts cumulative usage counters.
                if self.thread_id.as_deref() != Some(tid.as_str()) {
                    self.prev_usage = UsageSnapshot::default();
                }
                self.thread_id = Some(tid.clone());
                self.state = CodexState::Ready;
                self.push_started(&tid, out);
                self.maybe_request_catalog();
                self.flush_prompt(out);
            }
            None => {
                out.push(HarnessEvent::Error {
                    message: "thread/start result has no thread id".into(),
                });
                self.state = CodexState::Closed;
            }
        }
    }

    /// Ask for the model catalog once per Ready thread (`model/list`,
    /// purpose `"models"`; the result becomes a `Catalog` event in
    /// `poll_events`). A failed send is dropped silently — the catalog is
    /// best-effort and an older server without `model/list` must not spam
    /// errors on every poll.
    fn maybe_request_catalog(&mut self) {
        if self.state != CodexState::Ready {
            return;
        }
        let Some(tid) = self.thread_id.clone() else {
            return;
        };
        if self.catalog_for.as_deref() == Some(tid.as_str()) {
            return;
        }
        self.catalog_for = Some(tid);
        let _ = self.call("model/list", json!({}), "models");
    }

    /// Remember a turn id (in order, once) for `thread/revert` rollbacks.
    fn record_turn(&mut self, id: &str) {
        if !id.is_empty() && !self.turn_ids.iter().any(|t| t == id) {
            self.turn_ids.push(id.to_owned());
        }
    }

    /// `thread/fork` result: adopt the new thread. The forked thread
    /// restarts cumulative usage counters and turn history; the new id
    /// reaches callers as `SessionStarted` (the synchronous `fork()` call
    /// can only return the pre-fork id — see there).
    fn on_fork_result(&mut self, result: &Value, out: &mut Vec<HarnessEvent>) {
        match thread_id_from(result) {
            Some(tid) => {
                self.thread_id = Some(tid.clone());
                self.prev_usage = UsageSnapshot::default();
                self.turn_id = None;
                self.turn_ids.clear();
                self.catalog_for = None;
                self.state = CodexState::Ready;
                self.push_started(&tid, out);
                self.maybe_request_catalog();
            }
            None => out.push(HarnessEvent::Error {
                message: "thread/fork result has no thread id".into(),
            }),
        }
    }

    /// Successful `thread/revert`: drop the rewound turns from the known
    /// history and report the rewind.
    fn on_rollback_result(&mut self, turns: u32, out: &mut Vec<HarnessEvent>) {
        let keep = self.turn_ids.len().saturating_sub(turns as usize);
        self.turn_ids.truncate(keep);
        out.push(HarnessEvent::Rewound { turns });
    }
}

impl HarnessAdapter for CodexAdapter {
    fn kind(&self) -> HarnessId {
        HarnessId::Codex
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            supports_effort: true,
            supports_mode: true,
            supports_usage: true,
            supports_resume: true,
            supports_approvals: true,
            supports_compact: true,
            supports_fork: true,
            supports_rollback: true,
            supports_steer: true,
            supports_rate_limits: true,
            supports_user_input: false,
        }
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        self.cwd = cfg.cwd.to_string_lossy().into_owned();
        self.model = cfg.model.clone();
        self.effort = cfg.effort;
        self.mode = cfg.mode.clone();
        self.resume = cfg.resume.as_ref().map(|s| s.0.clone());
        self.seed_prompt = if cfg.resume.is_none() {
            cfg.seed_prompt.clone()
        } else {
            None
        };
        self.thread_id = cfg.resume.as_ref().map(|s| s.0.clone());
        self.state = CodexState::Starting;
        let env = self
            .thread_id
            .clone()
            .unwrap_or_else(|| "pending-codex".to_owned());
        self.proc = Some(
            Process::spawn(
                &self.binary,
                &["app-server", "--stdio"],
                &cfg.cwd,
                Some(&env),
            )
            .map_err(HarnessError::Spawn)?,
        );
        self.state = CodexState::Initializing;
        self.call(
            "initialize",
            json!({
                "clientInfo": {"name":"everycode","version":env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true}
            }),
            "initialize",
        )?;
        let id = cfg
            .resume
            .unwrap_or_else(|| SessionId("pending-codex".into()));
        Ok(SessionHandle { id })
    }

    fn send_prompt(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        if self.queued_prompt.is_some() {
            return Err(HarnessError::Other("codex prompt already queued".into()));
        }
        self.queued_prompt = Some(text.to_owned());
        let mut scratch = Vec::new();
        self.flush_prompt(&mut scratch);
        self.notices.extend(scratch);
        Ok(())
    }

    fn set_model(&mut self, _id: &SessionId, model: &str) -> Result<(), HarnessError> {
        self.model = Some(model.to_owned());
        self.notices.push(HarnessEvent::Notice {
            message: format!("model {model} applies to next prompt"),
        });
        Ok(())
    }

    fn set_effort(&mut self, _id: &SessionId, effort: Option<Effort>) -> Result<(), HarnessError> {
        self.effort = effort;
        Ok(())
    }

    fn set_mode(&mut self, _id: &SessionId, mode: Option<&str>) -> Result<(), HarnessError> {
        // No live setter for approval policy exists in the protocol: the
        // stored mode is applied (approvalPolicy + sandbox) the next time
        // a thread is started/resumed/forked.
        self.mode = mode
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(())
    }

    fn respond_approval(
        &mut self,
        _id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError> {
        let Some(raw_id) = self.pending_approvals.remove(req_id) else {
            return Err(HarnessError::Other(format!("unknown approval {req_id}")));
        };
        let decision = match decision {
            Approval::Once => "accept",
            Approval::Always => "acceptForSession",
            Approval::Reject => "decline",
        };
        self.send(json!({
            "jsonrpc":"2.0","id":raw_id,
            "result":{"decision":decision}
        }))
    }

    fn interrupt(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        let mut params = json!({"threadId": self.thread_id.clone().unwrap_or_default()});
        if let Some(t) = &self.turn_id {
            params["turnId"] = json!(t);
        }
        self.send(json!({"jsonrpc":"2.0","method":"turn/interrupt","params":params}))
    }

    fn compact(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        let tid = self.thread_id.clone().ok_or(HarnessError::NotStarted)?;
        // Completion does not arrive on this result (empty per schema) but
        // as the `thread/compacted` notification / `contextCompaction`
        // item, mapped to `Compacted` in `parse_line`.
        self.call("thread/compact/start", json!({"threadId": tid}), "compact")?;
        Ok(())
    }

    fn fork(&mut self, _id: &SessionId) -> Result<SessionId, HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        let tid = self.thread_id.clone().ok_or(HarnessError::NotStarted)?;
        let mut params = json!({"threadId": tid});
        if let Some((approval, sandbox)) = self.mode.as_deref().and_then(mode_policies) {
            params["approvalPolicy"] = json!(approval);
            params["sandbox"] = json!(sandbox);
        }
        self.call("thread/fork", params, "fork")?;
        // The new thread id only arrives with the async result (handled in
        // `poll_events`/`on_fork_result`, which emits `SessionStarted` for
        // it); synchronously, return the pre-fork id as the handle.
        Ok(SessionId(self.thread_id.clone().unwrap_or_default()))
    }

    fn rollback(&mut self, _id: &SessionId, turns: u32) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        let tid = self.thread_id.clone().ok_or(HarnessError::NotStarted)?;
        // Verified protocol (codex-cli 0.174.0) has no turn-count rollback:
        // `thread/revert` addresses the turn to revert before, so resolve
        // the count against the turns this adapter has seen. The count
        // rides in the purpose string so the async result can emit
        // `Rewound { turns }`.
        let Some(before) = rollback_before_turn(&self.turn_ids, turns) else {
            return Err(HarnessError::Other(format!(
                "cannot rollback {turns} turn(s): {} turn(s) known",
                self.turn_ids.len()
            )));
        };
        self.call(
            "thread/revert",
            json!({"threadId": tid, "beforeTurnId": before}),
            &format!("rollback:{turns}"),
        )?;
        Ok(())
    }

    fn steer(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        // `turn/steer` requires `expectedTurnId` (verified precondition on
        // the active turn). With no active turn, fall back to queueing a
        // normal prompt through the existing flush mechanism.
        if let (Some(tid), Some(turn)) = (self.thread_id.clone(), self.turn_id.clone()) {
            self.call(
                "turn/steer",
                json!({
                    "threadId": tid,
                    "expectedTurnId": turn,
                    "input": [{"type": "text", "text": text}],
                }),
                "steer",
            )?;
            return Ok(());
        }
        if self.queued_prompt.is_some() {
            return Err(HarnessError::Other("codex prompt already queued".into()));
        }
        self.queued_prompt = Some(text.to_owned());
        let mut scratch = Vec::new();
        self.flush_prompt(&mut scratch);
        self.notices.extend(scratch);
        Ok(())
    }

    fn read_rate_limits(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        self.call("account/rateLimits/read", json!({}), "rate_limits")?;
        Ok(())
    }

    fn stop(&mut self, id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        if self.turn_id.is_some() {
            self.interrupt(id)?;
        }
        if let Some(p) = self.proc.as_mut() {
            p.terminate_graceful(Duration::from_millis(500));
        }
        self.turn_id = None;
        self.state = CodexState::Closed;
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        let mut out = std::mem::take(&mut self.notices);
        let Some(p) = self.proc.as_ref() else {
            return out;
        };
        let lines = p.try_drain();
        for line in &lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let method = v
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            // Server request (has method + id): record raw id for replies.
            if !method.is_empty() && v.get("id").is_some() {
                if let Some(id) = v.get("id") {
                    self.pending_approvals.insert(id.to_string(), id.clone());
                }
                out.extend(parse_line(line).into_iter().map(|ev| self.as_delta(ev)));
                continue;
            }
            if let Some(id) = v.get("id").and_then(Value::as_u64) {
                let purpose = self.pending.remove(&id);
                if let Some(err) = v.get("error") {
                    out.push(HarnessEvent::Error {
                        message: err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("codex error")
                            .to_owned(),
                    });
                    continue;
                }
                let result = v.get("result").cloned().unwrap_or(Value::Null);
                // Rollback purposes carry their turn count (`rollback:N`)
                // so the result can emit `Rewound { turns: N }`.
                if let Some(turns) = purpose
                    .as_deref()
                    .and_then(|p| p.strip_prefix("rollback:"))
                    .and_then(|n| n.parse::<u32>().ok())
                {
                    self.on_rollback_result(turns, &mut out);
                    continue;
                }
                match purpose.as_deref() {
                    Some("initialize") => {
                        self.state = CodexState::ThreadStarting;
                        let mut params = json!({
                            "cwd": self.cwd,
                        });
                        if let Some((approval, sandbox)) =
                            self.mode.as_deref().and_then(mode_policies)
                        {
                            params["approvalPolicy"] = json!(approval);
                            params["sandbox"] = json!(sandbox);
                        }
                        if let Some(m) = &self.model {
                            params["model"] = json!(m);
                        }
                        if let Some(tid) = &self.resume {
                            params["threadId"] = json!(tid);
                            let _ = self.call("thread/resume", params, "thread");
                        } else {
                            let _ = self.call("thread/start", params, "thread");
                        }
                    }
                    Some("thread") => self.on_thread_result(&result, &mut out),
                    Some("fork") => self.on_fork_result(&result, &mut out),
                    Some("models") => out.push(catalog_from(&result)),
                    Some("rate_limits") => {
                        if let Some(ev) = rate_limits_from(&result) {
                            out.push(ev);
                        }
                    }
                    Some("turn_start") | Some("steer") => {
                        if let Some(t) = result
                            .pointer("/turn/id")
                            .or_else(|| result.get("turnId"))
                            .and_then(Value::as_str)
                        {
                            self.record_turn(t);
                            self.turn_id = Some(t.to_owned());
                        }
                    }
                    // `compact` results are empty; completion is the
                    // `thread/compacted` notification (see `parse_line`).
                    _ => {}
                }
                continue;
            }
            // Notification.
            if (method == "turn/started" || method == "turn/completed")
                && let Some(t) = v.pointer("/params/turn/id").and_then(Value::as_str)
            {
                self.record_turn(t);
            }
            if method == "turn/completed" {
                self.turn_id = None;
                self.reasoning_stream_kind.clear();
            }
            if matches!(
                method.as_str(),
                "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" | "item/reasoning/delta"
            ) && let Some(item_id) = v
                .pointer("/params/itemId")
                .or_else(|| v.pointer("/params/id"))
                .and_then(Value::as_str)
            {
                let first = self
                    .reasoning_stream_kind
                    .entry(item_id.to_owned())
                    .or_insert_with(|| method.clone());
                if *first != method {
                    continue;
                }
            }
            if method == "thread/started"
                && let Some(id) = v.pointer("/params/thread/id").and_then(Value::as_str)
                && self.thread_id.as_deref() != Some(id)
            {
                self.thread_id = Some(id.to_owned());
                if self.state == CodexState::ThreadStarting {
                    self.state = CodexState::Ready;
                    self.push_started(id, &mut out);
                    self.maybe_request_catalog();
                    self.flush_prompt(&mut out);
                    continue;
                }
            }
            for ev in parse_line(line) {
                match ev {
                    HarnessEvent::SessionStarted { id } => self.push_started(&id.0, &mut out),
                    // Codex usage is cumulative; emit only the delta.
                    HarnessEvent::Usage(u) => out.push(HarnessEvent::Usage(self.usage_delta(u))),
                    other => out.push(other),
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_initialize_result_and_thread_started() {
        // Responses carry no events in parse_line; the lifecycle is driven
        // by poll_events. Thread-started notifications surface the id.
        assert!(
            parse_line(r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex"}}"#).is_empty()
        );
        let ev = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/started","params":{"thread":{"id":"thr_1","cwd":"/tmp"}}}"#,
        );
        assert_eq!(
            ev,
            vec![HarnessEvent::SessionStarted {
                id: SessionId("thr_1".into())
            }]
        );
    }

    #[test]
    fn parse_deltas() {
        let t = parse_line(
            r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"threadId":"thr_1","turnId":"turn_1","itemId":"i1","delta":"hello"}}"#,
        );
        assert_eq!(
            t,
            vec![HarnessEvent::Text {
                text: "hello".into()
            }]
        );
        let r = parse_line(
            r#"{"jsonrpc":"2.0","method":"item/reasoning/textDelta","params":{"delta":"thinking..."}}"#,
        );
        assert_eq!(
            r,
            vec![HarnessEvent::Reasoning {
                text: "thinking...".into()
            }]
        );
    }

    #[test]
    fn parse_turn_completed_usage_and_token_usage() {
        let u = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{"threadId":"thr_1","turnId":"turn_1","tokenUsage":{"last":{"inputTokens":120,"outputTokens":30,"cachedInputTokens":100,"totalTokens":150},"total":{"inputTokens":120,"outputTokens":30,"cachedInputTokens":100,"totalTokens":150}}}}"#,
        );
        assert_eq!(
            u,
            vec![HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 120,
                completion_tokens: 30,
                cached_tokens: 100,
                cache_write_tokens: 0,
                cost_usd: None,
                context_window: None,
                context_used: Some(120),
            })]
        );
        let done = parse_line(
            r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"thr_1","turn":{"id":"turn_1","status":"completed"}}}"#,
        );
        assert_eq!(
            done,
            vec![HarnessEvent::Done {
                stop: "completed".into()
            }]
        );
        let failed = parse_line(
            r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"failed","error":{"message":"boom"}}}}"#,
        );
        assert_eq!(
            failed,
            vec![HarnessEvent::Error {
                message: "boom".into()
            }]
        );
    }

    #[test]
    fn parse_approval_request_shapes() {
        let cmd = parse_line(
            r#"{"jsonrpc":"2.0","id":42,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr_1","turnId":"turn_1","itemId":"i1","command":["cargo","test"]}}"#,
        );
        assert_eq!(
            cmd,
            vec![HarnessEvent::ApprovalRequest {
                id: "42".into(),
                title: "cargo test".into(),
                options: vec![
                    "accept".to_string(),
                    "acceptForSession".into(),
                    "decline".into(),
                ],
            }]
        );
        let fc = parse_line(
            r#"{"jsonrpc":"2.0","id":"req-9","method":"item/fileChange/requestApproval","params":{"changes":[{"path":"src/lib.rs"}]}}"#,
        );
        assert!(
            matches!(&fc[0], HarnessEvent::ApprovalRequest { id, title, .. } if id=="\"req-9\"" && title.contains("src/lib.rs"))
        );
    }

    #[test]
    fn mode_policies_table() {
        // (approvalPolicy, sandbox) per verified native Codex schema spellings.
        let cases = [
            ("on-request", Some(("on-request", "workspace-write"))),
            ("untrusted", Some(("untrusted", "workspace-write"))),
            ("read-only", Some(("on-request", "read-only"))),
            ("never", Some(("never", "danger-full-access"))),
            ("unknown", None),
        ];
        for (mode, want) in cases {
            assert_eq!(mode_policies(mode), want, "{mode}");
        }
    }

    #[test]
    fn message_items_are_not_tools_and_started_emits_once() {
        for kind in ["userMessage", "agentMessage", "reasoning"] {
            let line = format!(
                r#"{{"jsonrpc":"2.0","method":"item/started","params":{{"item":{{"id":"i1","type":"{kind}"}}}}}}"#
            );
            assert!(
                parse_line(&line).is_empty(),
                "{kind} must not surface as a tool"
            );
        }
        let mut a = CodexAdapter::new(Some("codex"));
        let mut out = Vec::new();
        a.push_started("t1", &mut out);
        a.push_started("t1", &mut out);
        a.push_started("t2", &mut out);
        assert_eq!(
            out,
            vec![
                HarnessEvent::SessionStarted {
                    id: SessionId("t1".into())
                },
                HarnessEvent::SessionStarted {
                    id: SessionId("t2".into())
                },
            ]
        );
    }

    #[test]
    fn usage_delta_diffs_cumulative_totals() {
        fn snap(p: u64, c: u64, t: u64, cost: Option<f64>) -> UsageSnapshot {
            UsageSnapshot {
                prompt_tokens: p,
                completion_tokens: c,
                cached_tokens: t,
                cache_write_tokens: 0,
                cost_usd: cost,
                context_window: None,
                context_used: None,
            }
        }
        // (cumulative input, expected delta): 100 -> 150 -> 150 emits
        // 100, 50, 0; a component dropping (reset) emits its current
        // value, and the next delta is measured from the reset point.
        let cases: &[(UsageSnapshot, UsageSnapshot)] = &[
            (snap(100, 50, 20, None), snap(100, 50, 20, None)),
            (snap(150, 80, 20, None), snap(50, 30, 0, None)),
            (snap(150, 80, 20, Some(1.5)), snap(0, 0, 0, None)),
            (snap(10, 5, 100, None), snap(10, 5, 80, None)),
            (snap(15, 5, 100, None), snap(5, 0, 0, None)),
        ];
        let mut a = CodexAdapter::new(Some("codex"));
        for (i, (cur, want)) in cases.iter().enumerate() {
            assert_eq!(a.usage_delta(*cur), *want, "case {i}");
        }
    }

    #[test]
    fn usage_delta_resets_on_thread_change() {
        fn snap(p: u64) -> UsageSnapshot {
            UsageSnapshot {
                prompt_tokens: p,
                completion_tokens: 0,
                cached_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: None,
                context_window: None,
                context_used: None,
            }
        }
        let mut a = CodexAdapter::new(Some("codex"));
        let mut out = Vec::new();
        a.on_thread_result(&json!({"thread": {"id": "thr_1"}}), &mut out);
        assert_eq!(a.usage_delta(snap(100)), snap(100));
        // Same thread again: no reset, delta is against the previous total.
        a.on_thread_result(&json!({"thread": {"id": "thr_1"}}), &mut out);
        assert_eq!(a.usage_delta(snap(150)), snap(50));
        // New thread: counters restart, so the full cumulative value emits.
        a.on_thread_result(&json!({"thread": {"id": "thr_2"}}), &mut out);
        assert_eq!(a.usage_delta(snap(150)), snap(150));
    }

    #[test]
    fn parse_token_usage_prefers_cumulative_total() {
        // `last` (last model call) != `total` (thread cumulative): the raw
        // parse_line event is the cumulative total that poll_events diffs.
        let u = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{"threadId":"thr_1","turnId":"turn_1","tokenUsage":{"last":{"inputTokens":10,"outputTokens":2,"cachedInputTokens":3,"totalTokens":12},"total":{"inputTokens":200,"outputTokens":40,"cachedInputTokens":60,"totalTokens":240}}}}"#,
        );
        assert_eq!(
            u,
            vec![HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 200,
                completion_tokens: 40,
                cached_tokens: 60,
                cache_write_tokens: 0,
                cost_usd: None,
                context_window: None,
                context_used: Some(200),
            })]
        );
        // Without `total`, fall back to `last`.
        let u = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{"threadId":"thr_1","turnId":"turn_1","tokenUsage":{"last":{"inputTokens":10,"outputTokens":2,"cachedInputTokens":3,"totalTokens":12}}}}"#,
        );
        assert_eq!(
            u,
            vec![HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 10,
                completion_tokens: 2,
                cached_tokens: 3,
                cache_write_tokens: 0,
                cost_usd: None,
                context_window: None,
                context_used: Some(10),
            })]
        );
    }

    #[test]
    fn parse_item_started_tool() {
        let ev = parse_line(
            r#"{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"i9","type":"commandExecution","command":["ls"]}}}"#,
        );
        assert!(
            matches!(&ev[0], HarnessEvent::ToolCall { id, kind, status, .. } if id=="i9" && kind=="commandExecution" && status=="running")
        );
    }

    #[test]
    fn capabilities_advertise_phase53_surface() {
        let c = CodexAdapter::new(Some("codex")).capabilities();
        assert!(c.supports_compact && c.supports_fork && c.supports_rollback);
        assert!(c.supports_steer && c.supports_rate_limits && c.supports_usage);
        assert!(!c.supports_user_input);
    }

    #[test]
    fn catalog_from_model_list_result() {
        // Verified `model/list` result shape: data[].{id,displayName,model}.
        let ev = catalog_from(&json!({
            "data": [
                {"id": "gpt-5-codex", "displayName": "GPT-5 Codex", "model": "gpt-5-codex"},
                {"id": "gpt-5", "displayName": "", "model": "gpt-5"},
                {"model": "only-model"},
                {"displayName": "no id at all"},
            ],
            "nextCursor": null,
        }));
        assert_eq!(
            ev,
            HarnessEvent::Catalog {
                models: vec![
                    ModelInfo {
                        id: "gpt-5-codex".into(),
                        label: "GPT-5 Codex".into(),
                    },
                    ModelInfo {
                        id: "gpt-5".into(),
                        label: "gpt-5".into(),
                    },
                    ModelInfo {
                        id: "only-model".into(),
                        label: "only-model".into(),
                    },
                ],
                modes: vec![],
                commands: vec![],
                config_options: vec![],
            }
        );
    }

    #[test]
    fn rate_limits_from_result() {
        // Verified `account/rateLimits/read` result shape.
        let cases: &[(Value, Option<Vec<RateWindow>>)] = &[
            (
                json!({"rateLimits": {
                    "primary": {"usedPercent": 42, "resetsAt": 1893456000, "windowDurationMins": 300},
                    "secondary": {"usedPercent": 7, "resetsAt": null}
                }}),
                Some(vec![
                    RateWindow {
                        label: "primary".into(),
                        used_percent: 42.0,
                        resets_at: Some("1893456000".into()),
                    },
                    RateWindow {
                        label: "secondary".into(),
                        used_percent: 7.0,
                        resets_at: None,
                    },
                ]),
            ),
            (
                json!({"rateLimits": {"primary": {"usedPercent": 0, "resetsAt": null}, "secondary": null}}),
                Some(vec![RateWindow {
                    label: "primary".into(),
                    used_percent: 0.0,
                    resets_at: None,
                }]),
            ),
            (json!({}), Some(vec![])),
            (json!("nope"), None),
        ];
        for (i, (result, want)) in cases.iter().enumerate() {
            let got = match rate_limits_from(result) {
                Some(HarnessEvent::RateLimits { windows }) => Some(windows),
                Some(_) => panic!("case {i}: not a RateLimits event"),
                None => None,
            };
            assert_eq!(got.as_ref(), want.as_ref(), "case {i}");
        }
    }

    #[test]
    fn compact_completion_parses_to_compacted() {
        // Verified notification: `thread/compacted {threadId, turnId}`.
        let ev = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/compacted","params":{"threadId":"thr_1","turnId":"turn_9"}}"#,
        );
        assert_eq!(ev, vec![HarnessEvent::Compacted {}]);
        // Current signal: a completed `contextCompaction` item; the
        // started half must not surface as a tool row either.
        let started = parse_line(
            r#"{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"i1","type":"contextCompaction"}}}"#,
        );
        assert!(started.is_empty(), "started: {started:?}");
        let done = parse_line(
            r#"{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"i1","type":"contextCompaction"}}}"#,
        );
        assert_eq!(done, vec![HarnessEvent::Compacted {}]);
    }

    #[test]
    fn rollback_before_turn_table() {
        let ids: Vec<String> = ["t1", "t2", "t3"].iter().map(|s| s.to_string()).collect();
        let cases: &[(u32, Option<&str>)] = &[
            (0, None),
            (1, Some("t3")),
            (2, Some("t2")),
            (3, Some("t1")),
            (4, None),
        ];
        for (turns, want) in cases {
            assert_eq!(
                rollback_before_turn(&ids, *turns).as_deref(),
                *want,
                "turns={turns}"
            );
        }
        assert_eq!(rollback_before_turn(&[], 1), None);
    }

    #[test]
    fn fork_result_adopts_new_thread_and_resets_usage() {
        let mut a = CodexAdapter::new(Some("codex"));
        a.thread_id = Some("thr_1".into());
        a.turn_ids = vec!["t1".into()];
        a.prev_usage = UsageSnapshot {
            prompt_tokens: 500,
            ..UsageSnapshot::default()
        };
        let mut out = Vec::new();
        a.on_fork_result(&json!({"thread": {"id": "thr_2"}}), &mut out);
        assert_eq!(a.thread_id.as_deref(), Some("thr_2"));
        assert_eq!(a.prev_usage, UsageSnapshot::default());
        assert!(a.turn_ids.is_empty() && a.turn_id.is_none());
        assert_eq!(a.state, CodexState::Ready);
        assert!(
            out.iter()
                .any(|ev| matches!(ev, HarnessEvent::SessionStarted { id } if id.0 == "thr_2")),
            "{out:?}"
        );
        // A fork result without a thread id is an error, never a Panic.
        let mut out = Vec::new();
        a.on_fork_result(&json!({}), &mut out);
        assert!(matches!(out[0], HarnessEvent::Error { .. }), "{out:?}");
        assert_eq!(
            thread_id_from(&json!({"threadId": "flat"})).as_deref(),
            Some("flat")
        );
    }

    #[test]
    fn rollback_result_truncates_history_and_emits_rewound() {
        let mut a = CodexAdapter::new(Some("codex"));
        a.turn_ids = vec!["t1".into(), "t2".into(), "t3".into()];
        let mut out = Vec::new();
        a.on_rollback_result(2, &mut out);
        assert_eq!(a.turn_ids, vec!["t1".to_string()]);
        assert_eq!(out, vec![HarnessEvent::Rewound { turns: 2 }]);
    }

    #[test]
    fn token_usage_carries_context_window_and_cache_write() {
        // Verified shape: `modelContextWindow` is a sibling of
        // `last`/`total` inside `tokenUsage`.
        let u = parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{"threadId":"thr_1","turnId":"turn_1","tokenUsage":{"modelContextWindow":272000,"last":{"inputTokens":10,"outputTokens":2,"cachedInputTokens":3,"cacheWriteInputTokens":1,"totalTokens":12},"total":{"inputTokens":200,"outputTokens":40,"cachedInputTokens":60,"cacheWriteInputTokens":55,"totalTokens":240}}}}"#,
        );
        assert_eq!(
            u,
            vec![HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 200,
                completion_tokens: 40,
                cached_tokens: 60,
                cache_write_tokens: 55,
                cost_usd: None,
                context_window: Some(272000),
                context_used: Some(200),
            })]
        );
    }

    #[test]
    fn usage_delta_preserves_context_fields_from_latest_snapshot() {
        fn snap(p: u64, cache_write: u64, window: Option<u64>, used: Option<u64>) -> UsageSnapshot {
            UsageSnapshot {
                prompt_tokens: p,
                completion_tokens: 0,
                cached_tokens: 0,
                cache_write_tokens: cache_write,
                cost_usd: None,
                context_window: window,
                context_used: used,
            }
        }
        let mut a = CodexAdapter::new(Some("codex"));
        // First snapshot: context fields ride through the delta unchanged.
        assert_eq!(
            a.usage_delta(snap(100, 10, Some(200_000), Some(80))),
            snap(100, 10, Some(200_000), Some(80))
        );
        // Second: cache-write diffs like other components; a missing
        // context_window keeps the latest known one, context_used moves
        // to the newest cumulative input total (never differenced).
        assert_eq!(
            a.usage_delta(snap(150, 25, None, Some(140))),
            snap(50, 15, Some(200_000), Some(140))
        );
        // A newer explicit window replaces the preserved one.
        assert_eq!(
            a.usage_delta(snap(150, 25, Some(128_000), Some(140))),
            snap(0, 0, Some(128_000), Some(140))
        );
    }
}
