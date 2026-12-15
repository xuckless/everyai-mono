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

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::process::Process;
use crate::{
    Approval, Capabilities, Effort, HarnessAdapter, HarnessError, HarnessEvent, HarnessId, Mode,
    SessionConfig, SessionHandle, SessionId, UsageSnapshot,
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

fn approval_policy(mode: Mode) -> &'static str {
    // Verified `AskForApproval` enum spellings (see module header).
    match mode {
        Mode::Ask | Mode::AutoEdit | Mode::Plan => "on-request",
        Mode::FullAuto => "never",
    }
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
    let (p, c, cached) = (
        pick("inputTokens"),
        pick("outputTokens"),
        pick("cachedInputTokens"),
    );
    if p == 0 && c == 0 && cached == 0 && node.get("inputTokens").is_none() {
        return None;
    }
    Some(UsageSnapshot {
        prompt_tokens: p,
        completion_tokens: c,
        cached_tokens: cached,
        cost_usd: None,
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
                if !kind.is_empty() && !MESSAGE_KINDS.contains(&kind.as_str()) {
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
                                output,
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
    effort: Effort,
    mode: Mode,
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
            effort: Effort::Medium,
            mode: Mode::Ask,
            seed_prompt: None,
            resume: None,
            queued_prompt: None,
            notices: Vec::new(),
            pending_approvals: HashMap::new(),
            emitted_started: None,
            prev_usage: UsageSnapshot::default(),
        }
    }

    /// Convert one cumulative Codex usage snapshot into the delta since
    /// the previously seen snapshot (per component), and remember the new
    /// cumulative totals. A component that went DOWN (cur < prev, e.g. a
    /// new/resumed thread restarting its counters) is treated as fresh:
    /// its delta is the current value itself. Cost is always `None` —
    /// Codex usage carries no cost. `prev_usage` then becomes `cur`, so
    /// the next delta is measured from the reset point.
    fn usage_delta(&mut self, u: UsageSnapshot) -> UsageSnapshot {
        let comp = |cur: u64, prev: u64| if cur < prev { cur } else { cur - prev };
        let delta = UsageSnapshot {
            prompt_tokens: comp(u.prompt_tokens, self.prev_usage.prompt_tokens),
            completion_tokens: comp(u.completion_tokens, self.prev_usage.completion_tokens),
            cached_tokens: comp(u.cached_tokens, self.prev_usage.cached_tokens),
            cost_usd: None,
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
            "effort": self.effort.as_str(),
        });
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
        let tid = result
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|t| !t.is_empty())
            .or_else(|| {
                let t = s(result, "threadId");
                (!t.is_empty()).then_some(t)
            });
        match tid {
            Some(tid) => {
                // A different thread restarts cumulative usage counters.
                if self.thread_id.as_deref() != Some(tid.as_str()) {
                    self.prev_usage = UsageSnapshot::default();
                }
                self.thread_id = Some(tid.clone());
                self.state = CodexState::Ready;
                self.push_started(&tid, out);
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
        }
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        self.cwd = cfg.cwd.to_string_lossy().into_owned();
        self.model = cfg.model.clone();
        self.effort = cfg.effort;
        self.mode = cfg.mode;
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

    fn set_effort(&mut self, _id: &SessionId, effort: Effort) -> Result<(), HarnessError> {
        self.effort = effort;
        self.notices.push(HarnessEvent::Notice {
            message: format!("effort {} applies to next prompt", effort.as_str()),
        });
        Ok(())
    }

    fn set_mode(&mut self, _id: &SessionId, mode: Mode) -> Result<(), HarnessError> {
        self.mode = mode;
        self.notices.push(HarnessEvent::Notice {
            message: format!(
                "mode {} applies to next thread (approvalPolicy is set at thread start)",
                mode.as_str()
            ),
        });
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
                match purpose.as_deref() {
                    Some("initialize") => {
                        self.state = CodexState::ThreadStarting;
                        let mut params = json!({
                            "cwd": self.cwd,
                            "approvalPolicy": approval_policy(self.mode),
                        });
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
                    Some("turn_start") => {
                        if let Some(t) = result.pointer("/turn/id").and_then(Value::as_str) {
                            self.turn_id = Some(t.to_owned());
                        }
                    }
                    _ => {}
                }
                continue;
            }
            // Notification.
            if method == "turn/completed" {
                self.turn_id = None;
            }
            if method == "thread/started"
                && let Some(id) = v.pointer("/params/thread/id").and_then(Value::as_str)
                && self.thread_id.as_deref() != Some(id)
            {
                self.thread_id = Some(id.to_owned());
                if self.state == CodexState::ThreadStarting {
                    self.state = CodexState::Ready;
                    self.push_started(id, &mut out);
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
                cost_usd: None,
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
    fn approval_policy_mapping() {
        assert_eq!(approval_policy(Mode::Ask), "on-request");
        assert_eq!(approval_policy(Mode::FullAuto), "never");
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
                cost_usd: cost,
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
                cost_usd: None,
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
                cost_usd: None,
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
                cost_usd: None,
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
}
