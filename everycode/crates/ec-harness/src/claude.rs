//! Claude Code adapter: one PERSISTENT bidirectional process per session,
//! `--input-format stream-json --output-format stream-json` NDJSON in both
//! directions (Anthropic Agent SDK protocol), parsed into [`HarnessEvent`]s.
//!
//! Port target: T3 Code's `ClaudeAdapter.ts` per `everycode/TODO.md` §6.2/5.4.
//! Flags verified against the installed binary's `--help` (claude 2.1.347):
//! `--input-format` (`text|stream-json`), `--output-format stream-json`,
//! `--include-partial-messages`, `--verbose`, `--effort`
//! (`low|medium|high|xhigh|max`), `--permission-mode`
//! (`acceptEdits|auto|bypassPermissions|manual|dontAsk|plan`),
//! `--resume <id>`, `--model <model>`.
//!
//! ASSUMPTION (live verification is step 5.8, not done here): `--help` says
//! `--input-format`/`--include-partial-messages` "only work with --print".
//! The Agent SDK's bidirectional mode is `--print` plumbing without the
//! prompt argument, so we spawn the SDK flag set with NO `-p` and NO prompt
//! arg, exactly as the SDK/T3 do; if the binary rejects that, adding `-p`
//! (still no prompt) is the one-line fix. Control-protocol shapes below
//! (`control_request`/`control_response`, `can_use_tool`, `set_model`,
//! `set_permission_mode`, `interrupt`, `modelUsage`, `compact_boundary`)
//! are from the Claude Agent SDK stream-json protocol as specified in
//! TODO §5.4 — ASSUMED until a live run confirms them.
//!
//! Catalog: curated sonnet/opus/haiku aliases plus the active model from
//! the `system/init` line when present. `~/.claude/settings.json` is NOT
//! read (documented simplification; cheap to add later).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::process::Process;
use crate::{
    Approval, Capabilities, Effort, HarnessAdapter, HarnessError, HarnessEvent, HarnessId,
    ModelInfo, QuestionInfo, SessionConfig, SessionHandle, SessionId, UsageSnapshot,
};

/// Claude Code adapter. `start_session` spawns the persistent bidirectional
/// process immediately; prompts are written as stream-json user messages
/// (queued until the `system/init` line arrives, then flushed in `poll_events`).
/// Sending while a turn is running is allowed (steering): the SDK queues it.
pub struct ClaudeAdapter {
    binary: String,
    cfg: Option<SessionConfig>,
    proc: Option<Process>,
    /// Native session id reported by the harness (`session_id` fields).
    native_id: Option<String>,
    /// Last `SessionStarted` id already emitted (dedupe across lines/restarts).
    emitted_started: Option<String>,
    catalog_emitted: bool,
    /// Message ids whose text/thinking already streamed as deltas; their
    /// later `assistant` line repeats the same blocks and is suppressed.
    streamed_msgs: std::collections::HashSet<String>,
    notices: Vec<HarnessEvent>,
    stopped_by_error: bool,
    started: bool,
    /// `system/init` seen for the current process.
    init_seen: bool,
    /// Seed prompt held back until init (fresh sessions only).
    pending_seed: Option<String>,
    /// User texts sent before init, flushed right after the seed.
    queued: Vec<String>,
    /// `can_use_tool` inputs stashed by request_id for `control_response`.
    pending_approvals: HashMap<String, Value>,
    /// Counter for outbound control_request ids (`ec-<n>`).
    control_seq: u64,
    /// A user message is in flight (sent, no Done/Error yet).
    turn_open: bool,
}

impl ClaudeAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self {
            binary: binary.unwrap_or("claude").to_owned(),
            cfg: None,
            proc: None,
            native_id: None,
            emitted_started: None,
            catalog_emitted: false,
            streamed_msgs: std::collections::HashSet::new(),
            notices: Vec::new(),
            stopped_by_error: false,
            started: false,
            init_seen: false,
            pending_seed: None,
            queued: Vec::new(),
            pending_approvals: HashMap::new(),
            control_seq: 0,
            turn_open: false,
        }
    }

    /// The argv for a bidirectional spawn. No `-p`, no prompt argument.
    /// Never overrides `--effort` or `--permission-mode` when `None`.
    pub fn argv_for(
        model: Option<&str>,
        effort: Option<&str>,
        permission_mode: Option<&str>,
        resume: Option<&str>,
    ) -> Vec<String> {
        let mut argv: Vec<String> = vec![
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
        ];
        if let Some(e) = effort.filter(|s| !s.is_empty()) {
            argv.push("--effort".into());
            argv.push(e.to_owned());
        }
        if let Some(pm) = permission_mode.filter(|s| !s.is_empty() && *s != "default") {
            argv.push("--permission-mode".into());
            argv.push(pm.to_owned());
        }
        if let Some(m) = model {
            argv.push("--model".into());
            argv.push(m.to_owned());
        }
        if let Some(r) = resume {
            argv.push("--resume".into());
            argv.push(r.to_owned());
        }
        argv
    }

    /// The argv a spawn right now would use (exposed for tests). The prompt
    /// text is not part of argv anymore — it goes over stdin — but the
    /// parameter is kept so existing callers/tests keep compiling.
    pub fn build_argv(&self, _text: &str) -> Vec<String> {
        let Some(cfg) = &self.cfg else {
            return Vec::new();
        };
        let resume = cfg
            .resume
            .as_ref()
            .map(|s| s.0.clone())
            .or_else(|| self.native_id.clone());
        Self::argv_for(
            cfg.model.as_deref(),
            cfg.effort.map(Effort::as_str),
            cfg.mode.as_deref(),
            resume.as_deref(),
        )
    }

    fn session_env(&self) -> String {
        self.native_id
            .clone()
            .or_else(|| {
                self.cfg
                    .as_ref()
                    .and_then(|c| c.resume.as_ref().map(|s| s.0.clone()))
            })
            .unwrap_or_else(|| "pending-claude".to_owned())
    }

    fn sid(&self) -> String {
        self.native_id.clone().unwrap_or_default()
    }

    /// Spawn (or respawn) the persistent process from the stored config.
    fn spawn_proc(&mut self) -> Result<(), HarnessError> {
        let argv = self.build_argv("");
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let cwd = self.cfg.as_ref().map(|c| c.cwd.clone()).unwrap_or_default();
        let env = self.session_env();
        self.proc = Some(
            Process::spawn(&self.binary, &args, &cwd, Some(&env)).map_err(HarnessError::Spawn)?,
        );
        self.init_seen = false;
        self.streamed_msgs.clear();
        self.stopped_by_error = false;
        Ok(())
    }

    fn next_control_id(&mut self) -> String {
        self.control_seq += 1;
        format!("ec-{}", self.control_seq)
    }

    fn write_value(&self, v: &Value) -> Result<(), HarnessError> {
        let p = self
            .proc
            .as_ref()
            .ok_or_else(|| HarnessError::Closed("claude process not running".into()))?;
        p.write_line(&v.to_string())
            .map_err(|e| HarnessError::Other(format!("write to claude stdin: {e}")))
    }

    /// Write one user text immediately. Real claude emits nothing (not
    /// even init) until the first user message arrives, so gating sends
    /// on init_seen deadlocks; the seed, if any, goes out first here.
    fn send_user_text(&mut self, text: &str) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            self.spawn_proc()?;
        }
        self.turn_open = true;
        if let Some(seed) = self.pending_seed.take() {
            self.write_value(&user_message(&seed, &self.sid()))?;
        }
        self.write_value(&user_message(text, &self.sid()))
    }

    /// Flush seed + queued prompts after an init line (called from poll).
    /// Sends are no longer gated on init (see send_user_text); kept for
    /// texts queued while no process existed.
    fn flush_after_init(&mut self) {
        let seed = self.pending_seed.take();
        let queued = std::mem::take(&mut self.queued);
        if let Some(seed) = seed {
            let _ = self.write_value(&user_message(&seed, &self.sid()));
        }
        for text in &queued {
            let _ = self.write_value(&user_message(text, &self.sid()));
        }
    }

    /// With `--include-partial-messages` every streamed block arrives
    /// twice: once as `content_block_delta`s, once in the closing
    /// `assistant` message (same `api_message_id` / `message.id`).
    /// Record ids that streamed; drop the repeated text/thinking blocks
    /// (tool_use still passes).
    fn dedupe_streamed(&mut self, line: &str, events: &mut Vec<HarnessEvent>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "stream_event" => {
                let streamed = matches!(
                    v.pointer("/event/delta/type").and_then(Value::as_str),
                    Some("text_delta" | "thinking_delta")
                );
                if streamed && let Some(id) = v.get("api_message_id").and_then(Value::as_str) {
                    self.streamed_msgs.insert(id.to_owned());
                }
            }
            "assistant" => {
                if let Some(id) = v.pointer("/message/id").and_then(Value::as_str)
                    && self.streamed_msgs.contains(id)
                {
                    events.retain(|e| {
                        !matches!(
                            e,
                            HarnessEvent::Text { .. } | HarnessEvent::Reasoning { .. }
                        )
                    });
                }
            }
            _ => {}
        }
    }
}

/// Curated model catalog (see module doc: no settings.json reading).
pub fn catalog_models(active: Option<&str>) -> Vec<ModelInfo> {
    let mut models = vec![
        ModelInfo {
            id: "sonnet".into(),
            label: "Sonnet (default)".into(),
        },
        ModelInfo {
            id: "opus".into(),
            label: "Opus".into(),
        },
        ModelInfo {
            id: "haiku".into(),
            label: "Haiku".into(),
        },
    ];
    if let Some(a) = active
        && !a.is_empty()
        && !models.iter().any(|m| m.id == a)
    {
        models.push(ModelInfo {
            id: a.to_owned(),
            label: a.to_owned(),
        });
    }
    models
}

/// One user turn in Agent SDK stream-json input shape.
pub fn user_message(text: &str, session_id: &str) -> Value {
    json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]},
        "parent_tool_use_id": null,
        "session_id": session_id,
    })
}

/// Answer to an `AskUserQuestion` tool_use: a user message carrying the
/// tool_result block with the answers string as its content.
pub fn tool_result_message(tool_use_id: &str, content: &str) -> Value {
    json!({
        "type": "user",
        "message": {"role": "user", "content": [{
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": content,
        }]},
        "parent_tool_use_id": null,
    })
}

/// Outbound control request envelope (our own `ec-<n>` request ids).
pub fn control_request_message(request_id: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": request_id, "request": request})
}

pub fn interrupt_request() -> Value {
    json!({"subtype": "interrupt"})
}

pub fn set_model_request(model: &str) -> Value {
    json!({"subtype": "set_model", "model": model})
}

pub fn set_mode_request(permission_mode: &str) -> Value {
    json!({"subtype": "set_permission_mode", "mode": permission_mode})
}

/// `can_use_tool` grant: success response echoing the stored tool input.
pub fn control_response_allow(request_id: &str, input: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {"behavior": "allow", "updatedInput": input},
        },
    })
}

/// `can_use_tool` refusal.
pub fn control_response_deny(request_id: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {
                "behavior": "deny",
                "message": "Denied by the user in everycode",
                "interrupt": false,
            },
        },
    })
}

/// Native session id carried by a stream-json line, if any.
pub fn session_id_of(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    v.get("session_id")?.as_str().map(str::to_owned)
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// One-line, ≤80-char summary of a tool input for approval titles.
fn approval_title(tool: &str, input: &Value) -> String {
    let detail = ["command", "file_path", "path", "pattern", "description"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string());
    let mut summary: String = detail.chars().take(80).collect();
    if detail.chars().count() > 80 {
        summary.push('…');
    }
    format!("{tool}: {summary}")
}

/// Map an `AskUserQuestion` tool input to normalized questions.
fn questions_of(input: &Value) -> Vec<QuestionInfo> {
    let Some(qs) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    qs.iter()
        .map(|q| {
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|os| {
                    os.iter()
                        .map(|o| (str_field(o, "label"), str_field(o, "description")))
                        .collect()
                })
                .unwrap_or_default();
            QuestionInfo {
                header: str_field(q, "header"),
                question: str_field(q, "question"),
                options,
                multi_select: q
                    .get("multiSelect")
                    .or_else(|| q.get("multi_select"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }
        })
        .collect()
}

/// Usage from a `result` line: prefer `modelUsage` (entry with the largest
/// context window), fall back to the flat `usage` object.
fn usage_from_result(v: &Value) -> Option<UsageSnapshot> {
    let cost = v.get("total_cost_usd").and_then(Value::as_f64);
    if let Some(mu) = v.get("modelUsage").and_then(Value::as_object)
        && !mu.is_empty()
    {
        let best = mu.values().max_by_key(|e| u64_field(e, "contextWindow"));
        if let Some(e) = best {
            let prompt = u64_field(e, "inputTokens");
            let cached = u64_field(e, "cacheReadInputTokens");
            let write = u64_field(e, "cacheCreationInputTokens");
            let window = u64_field(e, "contextWindow");
            return Some(UsageSnapshot {
                prompt_tokens: prompt,
                completion_tokens: u64_field(e, "outputTokens"),
                cached_tokens: cached,
                cache_write_tokens: write,
                cost_usd: cost,
                context_window: (window > 0).then_some(window),
                context_used: Some(prompt + cached + write),
            });
        }
    }
    let u = v.get("usage")?;
    let prompt = u64_field(u, "input_tokens");
    let cached = u64_field(u, "cache_read_input_tokens");
    let write = u64_field(u, "cache_creation_input_tokens");
    Some(UsageSnapshot {
        prompt_tokens: prompt,
        completion_tokens: u64_field(u, "output_tokens"),
        cached_tokens: cached,
        cache_write_tokens: write,
        cost_usd: cost,
        context_window: None,
        context_used: Some(prompt + cached + write),
    })
}

/// Parse one stream-json line into events. Unknown shapes yield nothing.
/// Stateless: the adapter's poll intercepts `control_request` lines first
/// to stash the approvable input by request id; this fn still maps the
/// line to its `ApprovalRequest` event.
pub fn parse_line(line: &str) -> Vec<HarnessEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "system" => match v.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "init" => {
                if let Some(id) = v.get("session_id").and_then(Value::as_str) {
                    out.push(HarnessEvent::SessionStarted {
                        id: SessionId(id.to_owned()),
                    });
                }
                out.push(HarnessEvent::Catalog {
                    models: catalog_models(v.get("model").and_then(Value::as_str)),
                    modes: Vec::new(),
                    commands: Vec::new(),
                    config_options: Vec::new(),
                });
            }
            "compact_boundary" => out.push(HarnessEvent::Compacted {}),
            _ => {}
        },
        "control_request" => {
            let req = v.get("request");
            if req.and_then(|r| r.get("subtype")).and_then(Value::as_str) == Some("can_use_tool")
                && let Some(req) = req
            {
                let tool = str_field(req, "tool_name");
                let empty = Value::Object(Default::default());
                let input = req.get("input").unwrap_or(&empty);
                out.push(HarnessEvent::ApprovalRequest {
                    id: str_field(&v, "request_id"),
                    title: approval_title(&tool, input),
                    options: vec!["allow".into(), "deny".into()],
                });
            }
        }
        "stream_event" => {
            if let Some(delta) = v.pointer("/event/delta") {
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        let t = str_field(delta, "text");
                        if !t.is_empty() {
                            out.push(HarnessEvent::Text { text: t });
                        }
                    }
                    "thinking_delta" => {
                        let t = str_field(delta, "thinking");
                        if !t.is_empty() {
                            out.push(HarnessEvent::Reasoning { text: t });
                        }
                    }
                    _ => {}
                }
            }
        }
        "assistant" => {
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            let t = str_field(b, "text");
                            if !t.is_empty() {
                                out.push(HarnessEvent::Text { text: t });
                            }
                        }
                        "thinking" => {
                            let t = str_field(b, "thinking");
                            if !t.is_empty() {
                                out.push(HarnessEvent::Reasoning { text: t });
                            }
                        }
                        "tool_use" if str_field(b, "name") == "AskUserQuestion" => {
                            let empty = Value::Object(Default::default());
                            let input = b.get("input").unwrap_or(&empty);
                            out.push(HarnessEvent::UserInputRequest {
                                id: str_field(b, "id"),
                                questions: questions_of(input),
                            });
                        }
                        "tool_use" => out.push(HarnessEvent::ToolCall {
                            id: str_field(b, "id"),
                            title: str_field(b, "name"),
                            kind: "tool".into(),
                            status: "running".into(),
                        }),
                        _ => {}
                    }
                }
            }
        }
        "user" => {
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        out.push(HarnessEvent::ToolResult {
                            id: str_field(b, "tool_use_id"),
                            output: crate::cap_tool_output(value_to_string(b.get("content"))),
                        });
                    }
                }
            }
        }
        "result" => {
            if let Some(usage) = usage_from_result(&v) {
                out.push(HarnessEvent::Usage(usage));
            }
            if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                let msg = str_field(&v, "result");
                let message = if let Some(rl) = crate::format_rate_limit_notice(&v, &msg) {
                    rl
                } else if msg.is_empty() {
                    "claude reported an error".into()
                } else {
                    msg
                };
                out.push(HarnessEvent::Error { message });
            } else {
                out.push(HarnessEvent::Done {
                    stop: "end_turn".into(),
                });
            }
        }
        _ => {}
    }
    out
}

fn value_to_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => {
            if let Some(arr) = other.as_array() {
                let parts: Vec<String> = arr
                    .iter()
                    .map(|b| str_field(b, "text"))
                    .filter(|t| !t.is_empty())
                    .collect();
                if !parts.is_empty() {
                    return parts.join("\n");
                }
            }
            other.to_string()
        }
        None => String::new(),
    }
}

impl HarnessAdapter for ClaudeAdapter {
    fn kind(&self) -> HarnessId {
        HarnessId::Claude
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            supports_effort: true,
            supports_mode: true,
            supports_usage: true,
            supports_resume: true,
            supports_approvals: true,
            supports_compact: true,
            supports_fork: false,
            supports_rollback: false,
            supports_steer: true,
            supports_rate_limits: false,
            supports_user_input: true,
        }
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        let id = cfg
            .resume
            .clone()
            .unwrap_or_else(|| SessionId("pending-claude".into()));
        self.native_id = cfg.resume.as_ref().map(|s| s.0.clone());
        // Seed goes as its own first user message after init (fresh only).
        self.pending_seed = match &cfg.resume {
            None => cfg.seed_prompt.as_ref().filter(|s| !s.is_empty()).cloned(),
            Some(_) => None,
        };
        self.cfg = Some(cfg);
        self.started = true;
        self.emitted_started = self.native_id.clone();
        self.catalog_emitted = false;
        self.queued.clear();
        self.pending_approvals.clear();
        self.turn_open = false;
        self.spawn_proc()?;
        Ok(SessionHandle { id })
    }

    fn send_prompt(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
        if !self.started {
            return Err(HarnessError::NotStarted);
        }
        // Allowed while a turn is running (steering): the SDK queues it.
        self.send_user_text(text)
    }

    fn set_model(&mut self, _id: &SessionId, model: &str) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        cfg.model = Some(model.to_owned());
        if self.proc.is_some() {
            let rid = self.next_control_id();
            self.write_value(&control_request_message(&rid, set_model_request(model)))?;
        } else {
            self.notices.push(HarnessEvent::Notice {
                message: format!("model {model} applies on next spawn"),
            });
        }
        Ok(())
    }

    fn set_effort(&mut self, _id: &SessionId, effort: Option<Effort>) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        cfg.effort = effort;
        if self.proc.is_none() {
            return Ok(()); // stored; the next spawn picks it up
        }
        // No live effort control in the SDK: clean restart (SIGINT with
        // grace, then kill — terminate_graceful does both), resuming the
        // native session when its id is known.
        if let Some(mut p) = self.proc.take() {
            p.terminate_graceful(std::time::Duration::from_millis(800));
        }
        self.pending_approvals.clear();
        self.spawn_proc()?;
        let message = if self.native_id.is_some() {
            "effort applies after restart (session resumed)"
        } else {
            "effort applies after restart"
        };
        self.notices.push(HarnessEvent::Notice {
            message: message.into(),
        });
        Ok(())
    }

    fn set_mode(&mut self, _id: &SessionId, mode: Option<&str>) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        let clean = mode.map(str::trim).filter(|s| !s.is_empty());
        cfg.mode = clean.map(str::to_owned);
        if self.proc.is_some() {
            let rid = self.next_control_id();
            let req = set_mode_request(clean.unwrap_or("default"));
            self.write_value(&control_request_message(&rid, req))?;
        }
        Ok(())
    }

    fn respond_approval(
        &mut self,
        _id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError> {
        if !self.started {
            return Err(HarnessError::NotStarted);
        }
        let input = self
            .pending_approvals
            .remove(req_id)
            .unwrap_or_else(|| json!({}));
        let msg = match decision {
            Approval::Once | Approval::Always => control_response_allow(req_id, input),
            Approval::Reject => control_response_deny(req_id),
        };
        self.write_value(&msg)
    }

    fn respond_user_input(
        &mut self,
        _id: &SessionId,
        req_id: &str,
        answers: &str,
    ) -> Result<(), HarnessError> {
        if !self.started {
            return Err(HarnessError::NotStarted);
        }
        if self.proc.is_none() {
            self.spawn_proc()?;
        }
        self.turn_open = true;
        self.write_value(&tool_result_message(req_id, answers))
    }

    fn compact(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if !self.started {
            return Err(HarnessError::NotStarted);
        }
        self.send_user_text("/compact")
    }

    fn interrupt(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_some() {
            let rid = self.next_control_id();
            self.write_value(&control_request_message(&rid, interrupt_request()))?;
        }
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        let mut out = std::mem::take(&mut self.notices);
        let Some(p) = self.proc.as_ref() else {
            return out;
        };
        for line in p.try_drain() {
            // Intercept can_use_tool BEFORE parse_line: stash the input
            // respond_approval must echo back in updatedInput.
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("type").and_then(Value::as_str) == Some("control_request")
                && v.pointer("/request/subtype").and_then(Value::as_str) == Some("can_use_tool")
            {
                let rid = str_field(&v, "request_id");
                let input = v
                    .pointer("/request/input")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if !rid.is_empty() {
                    self.pending_approvals.insert(rid, input);
                }
            }
            let is_init = line.contains("\"init\"")
                && serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|v| {
                        (v.get("type").and_then(Value::as_str) == Some("system"))
                            .then(|| v.get("subtype").and_then(Value::as_str) == Some("init"))
                    })
                    .unwrap_or(false);
            if let Some(id) = session_id_of(&line) {
                self.native_id = Some(id);
            }
            let mut events = parse_line(&line);
            self.dedupe_streamed(&line, &mut events);
            for ev in events {
                match &ev {
                    HarnessEvent::SessionStarted { id } => {
                        if self.emitted_started.as_deref() == Some(id.0.as_str()) {
                            continue;
                        }
                        self.emitted_started = Some(id.0.clone());
                    }
                    HarnessEvent::Catalog { .. } => {
                        if self.catalog_emitted {
                            continue;
                        }
                        self.catalog_emitted = true;
                    }
                    HarnessEvent::Done { .. } | HarnessEvent::Error { .. } => {
                        self.turn_open = false;
                    }
                    _ => {}
                }
                out.push(ev);
            }
            if is_init && !self.init_seen {
                self.init_seen = true;
                self.flush_after_init();
            }
        }
        // Persistent process exited: surface stderr once if a turn was open
        // and no terminal event was parsed for it.
        let exited = self
            .proc
            .as_mut()
            .and_then(Process::try_wait)
            .is_some_and(|r| r.is_ok());
        if exited {
            let tail = self
                .proc
                .as_ref()
                .map(Process::stderr_tail)
                .unwrap_or_default();
            let has_terminal = out
                .iter()
                .any(|e| matches!(e, HarnessEvent::Done { .. } | HarnessEvent::Error { .. }));
            if self.turn_open && !has_terminal && !tail.is_empty() && !self.stopped_by_error {
                self.stopped_by_error = true;
                out.push(HarnessEvent::Error {
                    message: tail.join("\n"),
                });
            }
            self.turn_open = false;
            self.proc = None;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> SessionConfig {
        SessionConfig {
            kind: HarnessId::Claude,
            cwd: ".".into(),
            model: Some("sonnet".into()),
            effort: Some(Effort::High),
            mode: Some("plan".into()),
            resume: Some(SessionId("sess-9".into())),
            seed_prompt: Some("SEED".into()),
            binary: None,
        }
    }

    #[test]
    fn parse_init_line() {
        let ev = parse_line(
            r#"{"type":"system","subtype":"init","session_id":"sess-1","tools":["Read"]}"#,
        );
        assert_eq!(
            ev,
            vec![
                HarnessEvent::SessionStarted {
                    id: SessionId("sess-1".into())
                },
                HarnessEvent::Catalog {
                    models: catalog_models(None),
                    modes: Vec::new(),
                    commands: Vec::new(),
                    config_options: Vec::new(),
                },
            ]
        );
        assert_eq!(
            session_id_of(r#"{"type":"result","session_id":"s2"}"#).as_deref(),
            Some("s2")
        );
        // Active model from init is appended to the curated catalog.
        let ev = parse_line(
            r#"{"type":"system","subtype":"init","session_id":"s","model":"claude-opus-4-5"}"#,
        );
        let HarnessEvent::Catalog { models, .. } = &ev[1] else {
            panic!("expected Catalog, got {ev:?}");
        };
        assert_eq!(models.len(), 4);
        assert_eq!(models[3].id, "claude-opus-4-5");
        assert_eq!(models[0].label, "Sonnet (default)");
    }

    #[test]
    fn parse_stream_deltas() {
        let t = parse_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hel"}}}"#,
        );
        assert_eq!(t, vec![HarnessEvent::Text { text: "hel".into() }]);
        let th = parse_line(
            r#"{"type":"stream_event","event":{"delta":{"type":"thinking_delta","thinking":"hmm"}}}"#,
        );
        assert_eq!(th, vec![HarnessEvent::Reasoning { text: "hmm".into() }]);
    }

    #[test]
    fn streamed_assistant_blocks_are_deduped() {
        // Real capture shape (claude 2026-12): delta lines carry
        // api_message_id; the closing assistant line repeats the text.
        let mut a = ClaudeAdapter::new(None);
        let delta = r#"{"type":"stream_event","api_message_id":"msg_1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"pong"}}}"#;
        let mut ev = parse_line(delta);
        a.dedupe_streamed(delta, &mut ev);
        assert_eq!(
            ev,
            vec![HarnessEvent::Text {
                text: "pong".into()
            }]
        );

        let assistant = r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"pong"},{"type":"tool_use","id":"t1","name":"Read"}]}}"#;
        let mut ev = parse_line(assistant);
        a.dedupe_streamed(assistant, &mut ev);
        assert_eq!(
            ev,
            vec![HarnessEvent::ToolCall {
                id: "t1".into(),
                title: "Read".into(),
                kind: "tool".into(),
                status: "running".into(),
            }],
            "streamed text dropped from the repeat, tool_use kept"
        );

        // A message that never streamed (no partials) passes untouched.
        let plain = r#"{"type":"assistant","message":{"id":"msg_2","content":[{"type":"text","text":"hi"}]}}"#;
        let mut ev = parse_line(plain);
        a.dedupe_streamed(plain, &mut ev);
        assert_eq!(ev, vec![HarnessEvent::Text { text: "hi".into() }]);
    }

    #[test]
    fn parse_assistant_tool_and_user_result() {
        let a = parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t1","name":"Read"}]}}"#,
        );
        assert_eq!(a[0], HarnessEvent::Text { text: "hi".into() });
        assert!(
            matches!(&a[1], HarnessEvent::ToolCall { id, title, .. } if id=="t1" && title=="Read")
        );
        let u = parse_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"file body"}]}}"#,
        );
        assert_eq!(
            u,
            vec![HarnessEvent::ToolResult {
                id: "t1".into(),
                output: "file body".into()
            }]
        );
    }

    #[test]
    fn parse_result_usage_and_error() {
        let ev = parse_line(
            r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":40,"cache_read_input_tokens":90}}"#,
        );
        assert_eq!(
            ev[0],
            HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 100,
                completion_tokens: 40,
                cached_tokens: 90,
                cache_write_tokens: 0,
                cost_usd: Some(0.01),
                context_window: None,
                context_used: Some(190),
            })
        );
        assert_eq!(
            ev[1],
            HarnessEvent::Done {
                stop: "end_turn".into()
            }
        );
        let err = parse_line(r#"{"type":"result","is_error":true,"result":"boom"}"#);
        assert_eq!(
            err,
            vec![HarnessEvent::Error {
                message: "boom".into()
            }]
        );
        assert!(parse_line("not json").is_empty());
    }

    #[test]
    fn parse_model_usage_picks_largest_window() {
        let ev = parse_line(
            r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.5,"modelUsage":{"small":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":3,"cacheCreationInputTokens":4,"contextWindow":32000},"big":{"inputTokens":10,"outputTokens":5,"cacheReadInputTokens":3,"cacheCreationInputTokens":2,"contextWindow":200000}}}"#,
        );
        assert_eq!(
            ev[0],
            HarnessEvent::Usage(UsageSnapshot {
                prompt_tokens: 10,
                completion_tokens: 5,
                cached_tokens: 3,
                cache_write_tokens: 2,
                cost_usd: Some(0.5),
                context_window: Some(200000),
                context_used: Some(15),
            })
        );
        assert!(matches!(ev[1], HarnessEvent::Done { .. }));
    }

    #[test]
    fn parse_control_request_can_use_tool() {
        let ev = parse_line(
            r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls -la"},"permission_suggestions":[]}}"#,
        );
        assert_eq!(
            ev,
            vec![HarnessEvent::ApprovalRequest {
                id: "req-1".into(),
                title: "Bash: ls -la".into(),
                options: vec!["allow".into(), "deny".into()],
            }]
        );
        // Title summary is truncated to 80 chars.
        let long = format!(
            r#"{{"type":"control_request","request_id":"r2","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{}"}}}}}}"#,
            "x".repeat(120)
        );
        let ev = parse_line(&long);
        let HarnessEvent::ApprovalRequest { title, .. } = &ev[0] else {
            panic!("expected ApprovalRequest, got {ev:?}");
        };
        assert!(title.len() <= 90 && title.ends_with('…'), "{title}");
        // Other control subtypes are not approvals.
        assert!(parse_line(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"ec-1","response":{}}}"#
        )
        .is_empty());
    }

    #[test]
    fn parse_ask_user_question_tool_use() {
        let ev = parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"AskUserQuestion","input":{"questions":[{"question":"Which DB?","header":"Database","multiSelect":false,"options":[{"label":"Postgres","description":"pg"},{"label":"SQLite","description":"local"}]},{"question":"ORM?","header":"ORM","multiSelect":true,"options":[{"label":"sqlx","description":""}]}]}}]}}"#,
        );
        assert_eq!(ev.len(), 1, "no ToolCall for AskUserQuestion: {ev:?}");
        assert_eq!(
            ev[0],
            HarnessEvent::UserInputRequest {
                id: "toolu_1".into(),
                questions: vec![
                    QuestionInfo {
                        header: "Database".into(),
                        question: "Which DB?".into(),
                        options: vec![
                            ("Postgres".into(), "pg".into()),
                            ("SQLite".into(), "local".into()),
                        ],
                        multi_select: false,
                    },
                    QuestionInfo {
                        header: "ORM".into(),
                        question: "ORM?".into(),
                        options: vec![("sqlx".into(), String::new())],
                        multi_select: true,
                    },
                ],
            }
        );
    }

    #[test]
    fn parse_compact_boundary() {
        let ev = parse_line(
            r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual"}}"#,
        );
        assert_eq!(ev, vec![HarnessEvent::Compacted {}]);
    }

    #[test]
    fn user_message_shape() {
        let v = user_message("hello", "sess-1");
        assert_eq!(v["type"], "user");
        assert_eq!(v["message"]["role"], "user");
        assert_eq!(v["message"]["content"][0]["type"], "text");
        assert_eq!(v["message"]["content"][0]["text"], "hello");
        assert_eq!(v["parent_tool_use_id"], Value::Null);
        assert_eq!(v["session_id"], "sess-1");
        assert_eq!(user_message("x", "")["session_id"], "");
    }

    #[test]
    fn control_response_shapes() {
        let allow = control_response_allow("req-1", json!({"command": "ls"}));
        assert_eq!(
            allow,
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "req-1",
                    "response": {"behavior": "allow", "updatedInput": {"command": "ls"}},
                },
            })
        );
        let deny = control_response_deny("req-2");
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert_eq!(
            deny["response"]["response"]["message"],
            "Denied by the user in everycode"
        );
        assert_eq!(deny["response"]["response"]["interrupt"], false);
    }

    #[test]
    fn outbound_control_request_shapes() {
        assert_eq!(
            control_request_message("ec-1", interrupt_request()),
            json!({"type": "control_request", "request_id": "ec-1", "request": {"subtype": "interrupt"}})
        );
        assert_eq!(set_model_request("opus")["subtype"], "set_model");
        assert_eq!(set_model_request("opus")["model"], "opus");
        assert_eq!(set_mode_request("plan")["subtype"], "set_permission_mode");
        assert_eq!(set_mode_request("plan")["mode"], "plan");
        let tr = tool_result_message("toolu_1", "{\"q\":\"a\"}");
        assert_eq!(tr["type"], "user");
        assert_eq!(tr["message"]["content"][0]["type"], "tool_result");
        assert_eq!(tr["message"]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(tr["message"]["content"][0]["content"], "{\"q\":\"a\"}");
    }

    #[test]
    fn argv_is_bidirectional_without_p_or_prompt() {
        // /bin/true spawns-and-exits: start_session spawns immediately,
        // and the argv builder is what a respawn would use.
        let mut a = ClaudeAdapter::new(Some("/bin/true"));
        a.start_session(test_cfg()).unwrap();
        let argv = a.build_argv("do it");
        assert!(
            !argv.iter().any(|x| x == "-p" || x == "--print"),
            "{argv:?}"
        );
        assert!(
            !argv
                .iter()
                .any(|x| x.contains("do it") || x.contains("SEED")),
            "{argv:?}"
        );
        let pair = |flag: &str| argv.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
        assert_eq!(pair("--input-format").as_deref(), Some("stream-json"));
        assert_eq!(pair("--output-format").as_deref(), Some("stream-json"));
        assert!(argv.iter().any(|x| x == "--verbose"));
        assert!(argv.iter().any(|x| x == "--include-partial-messages"));
        assert_eq!(pair("--permission-mode").as_deref(), Some("plan"));
        assert_eq!(pair("--effort").as_deref(), Some("high"));
        assert_eq!(pair("--model").as_deref(), Some("sonnet"));
        assert_eq!(pair("--resume").as_deref(), Some("sess-9"));
        let _ = a.interrupt(&SessionId("sess-9".into()));
    }

    #[test]
    fn capabilities_flags() {
        let caps = ClaudeAdapter::new(None).capabilities();
        assert!(caps.supports_approvals && caps.supports_compact && caps.supports_user_input);
        assert!(caps.supports_steer && caps.supports_effort && caps.supports_resume);
        assert!(!caps.supports_fork && !caps.supports_rollback && !caps.supports_rate_limits);
    }

    /// End-to-end over real stdio against a fake bidirectional claude
    /// (python3): init → user msg → can_use_tool control_request → grant →
    /// assistant + result/modelUsage. Skips when python3 is unavailable.
    #[cfg(unix)]
    #[test]
    fn bidirectional_round_trip_with_fake_claude() {
        use std::os::unix::fs::PermissionsExt;
        if !std::process::Command::new("python3")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return; // no python3 on this machine
        }
        const FAKE: &str = r#"#!/usr/bin/env python3
import sys, json
def emit(obj):
    print(json.dumps(obj), flush=True)
emit({"type":"system","subtype":"init","session_id":"fake-1","model":"claude-sonnet-4-5"})
pending = False
for line in sys.stdin:
    try:
        m = json.loads(line)
    except Exception:
        continue
    if m.get("type") == "control_response":
        if pending:
            pending = False
            emit({"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"ran"}]}})
            emit({"type":"result","subtype":"success","is_error":False,"total_cost_usd":0.5,"session_id":"fake-1","modelUsage":{"claude-sonnet-4-5":{"inputTokens":10,"outputTokens":5,"cacheReadInputTokens":3,"cacheCreationInputTokens":2,"contextWindow":200000}}})
        continue
    if m.get("type") == "control_request":
        emit({"type":"control_response","response":{"subtype":"success","request_id":m.get("request_id"),"response":None}})
        continue
    if m.get("type") == "user":
        content = m.get("message", {}).get("content", [])
        if any(isinstance(c, dict) and c.get("type") == "tool_result" for c in content):
            emit({"type":"result","subtype":"success","is_error":False,"session_id":"fake-1"})
            continue
        pending = True
        emit({"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"permission_suggestions":[]}})
"#;
        let path =
            std::env::temp_dir().join(format!("everycode-fake-claude-{}.py", std::process::id()));
        std::fs::write(&path, FAKE).expect("write fake claude");
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
        let bin = path.to_string_lossy().into_owned();

        let mut a = ClaudeAdapter::new(Some(&bin));
        let handle = match a.start_session(SessionConfig::default()) {
            Ok(h) => h,
            Err(HarnessError::Spawn(_)) => {
                let _ = std::fs::remove_file(&path);
                return; // cannot spawn scripts here
            }
            Err(e) => panic!("start_session: {e}"),
        };
        a.send_prompt(&handle.id, "hi").expect("send prompt");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut saw_approval = false;
        let mut saw_usage = false;
        let mut saw_done = false;
        while std::time::Instant::now() < deadline && !saw_done {
            for ev in a.poll_events() {
                match ev {
                    HarnessEvent::ApprovalRequest { id, .. } => {
                        saw_approval = true;
                        a.respond_approval(&handle.id, &id, Approval::Once)
                            .expect("respond approval");
                    }
                    HarnessEvent::Usage(u) => {
                        saw_usage = true;
                        assert_eq!(u.context_window, Some(200000));
                        assert_eq!(u.cache_write_tokens, 2);
                    }
                    HarnessEvent::Done { .. } => saw_done = true,
                    HarnessEvent::Error { message } => panic!("adapter error: {message}"),
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = a.interrupt(&handle.id);
        let _ = std::fs::remove_file(&path);
        assert!(saw_approval, "no ApprovalRequest received");
        assert!(saw_usage, "no Usage received");
        assert!(saw_done, "no Done received");
    }
}
