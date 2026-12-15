//! Claude Code adapter: one `claude -p` process per prompt, `--output-format
//! stream-json` NDJSON parsed into [`HarnessEvent`]s.
//!
//! Logic per `everycode/TODO.md` §3B (from T3 Code's `ClaudeAdapter.ts`
//! design; implemented from the spec — see `lib.rs` header). Flags verified
//! against the installed binary's `--help` (2026-12): `--effort`
//! (`low|medium|high|xhigh|max`), `--permission-mode`
//! (`acceptEdits|auto|bypassPermissions|manual|dontAsk|plan`),
//! `--include-partial-messages`, `--resume <id>`, `--model <model>`.
//! Mapping: Ask→`manual` (prompts; in `-p` mode the host-tool default
//! denies), AutoEdit→`acceptEdits`, Plan→`plan`, FullAuto→`bypassPermissions`.

use serde_json::Value;

use crate::process::Process;
use crate::{
    Approval, Capabilities, Effort, HarnessAdapter, HarnessError, HarnessEvent, HarnessId, Mode,
    SessionConfig, SessionHandle, SessionId, UsageSnapshot,
};

/// Claude Code adapter. One-shot per prompt: `send_prompt` spawns
/// `claude -p …`, `poll_events` parses until the `result` line, then the
/// process exits on its own. The captured native session id is reused via
/// `--resume` on later prompts.
pub struct ClaudeAdapter {
    binary: String,
    cfg: Option<SessionConfig>,
    proc: Option<Process>,
    /// Native session id reported by the harness (`session_id` fields).
    native_id: Option<String>,
    /// Last `SessionStarted` id already emitted (dedupe across lines).
    emitted_started: Option<String>,
    /// Message ids whose text/thinking already streamed as deltas; their
    /// later `assistant` line repeats the same blocks and is suppressed.
    streamed_msgs: std::collections::HashSet<String>,
    /// Set effort/model/mode changed after a spawn started running.
    notices: Vec<HarnessEvent>,
    stopped_by_error: bool,
    started: bool,
}

impl ClaudeAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self {
            binary: binary.unwrap_or("claude").to_owned(),
            cfg: None,
            proc: None,
            native_id: None,
            emitted_started: None,
            streamed_msgs: std::collections::HashSet::new(),
            notices: Vec::new(),
            stopped_by_error: false,
            started: false,
        }
    }

    fn permission_mode(mode: Mode) -> &'static str {
        match mode {
            Mode::Ask => "manual",
            Mode::AutoEdit => "acceptEdits",
            Mode::Plan => "plan",
            Mode::FullAuto => "bypassPermissions",
        }
    }

    /// The argv `send_prompt` would spawn for `text` (exposed for tests).
    pub fn build_argv(&self, text: &str) -> Vec<String> {
        let Some(cfg) = &self.cfg else {
            return Vec::new();
        };
        let mut prompt = text.to_owned();
        let resume = cfg
            .resume
            .as_ref()
            .map(|s| s.0.clone())
            .or_else(|| self.native_id.clone());
        if resume.is_none()
            && let Some(seed) = &cfg.seed_prompt
            && !seed.is_empty()
        {
            prompt = format!("{seed}\n\n{text}");
        }
        let mut argv: Vec<String> = vec![
            "-p".into(),
            prompt,
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
            "--effort".into(),
            cfg.effort.as_str().into(),
            "--permission-mode".into(),
            Self::permission_mode(cfg.mode).into(),
        ];
        if let Some(m) = &cfg.model {
            argv.push("--model".into());
            argv.push(m.clone());
        }
        if let Some(r) = &resume {
            argv.push("--resume".into());
            argv.push(r.clone());
        }
        argv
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

/// Parse one stream-json line into events. Unknown shapes yield nothing.
pub fn parse_line(line: &str) -> Vec<HarnessEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "system" => {
            if v.get("subtype").and_then(Value::as_str) == Some("init")
                && let Some(id) = v.get("session_id").and_then(Value::as_str)
            {
                out.push(HarnessEvent::SessionStarted {
                    id: SessionId(id.to_owned()),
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
                            output: value_to_string(b.get("content")),
                        });
                    }
                }
            }
        }
        "result" => {
            if let Some(u) = v.get("usage") {
                let usage = UsageSnapshot {
                    prompt_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
                    completion_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
                    cached_tokens: u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
                };
                out.push(HarnessEvent::Usage(usage));
            }
            if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                let msg = str_field(&v, "result");
                out.push(HarnessEvent::Error {
                    message: if msg.is_empty() {
                        "claude reported an error".into()
                    } else {
                        msg
                    },
                });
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
            supports_approvals: false,
        }
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        let id = cfg
            .resume
            .clone()
            .unwrap_or_else(|| SessionId("pending-claude".into()));
        self.native_id = cfg.resume.as_ref().map(|s| s.0.clone());
        self.cfg = Some(cfg);
        self.started = true;
        self.stopped_by_error = false;
        Ok(SessionHandle { id })
    }

    fn send_prompt(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
        if !self.started {
            return Err(HarnessError::NotStarted);
        }
        if self.proc.is_some() {
            return Err(HarnessError::Other("claude prompt already running".into()));
        }
        let argv = self.build_argv(text);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let cwd = self.cfg.as_ref().map(|c| c.cwd.clone()).unwrap_or_default();
        let env = self.session_env();
        self.proc = Some(
            Process::spawn(&self.binary, &args, &cwd, Some(&env)).map_err(HarnessError::Spawn)?,
        );
        self.stopped_by_error = false;
        Ok(())
    }

    fn set_model(&mut self, _id: &SessionId, model: &str) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        cfg.model = Some(model.to_owned());
        self.notices.push(HarnessEvent::Notice {
            message: format!("model {model} applies to next prompt"),
        });
        Ok(())
    }

    fn set_effort(&mut self, _id: &SessionId, effort: Effort) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        cfg.effort = effort;
        self.notices.push(HarnessEvent::Notice {
            message: format!("effort {} applies to next prompt", effort.as_str()),
        });
        Ok(())
    }

    fn set_mode(&mut self, _id: &SessionId, mode: Mode) -> Result<(), HarnessError> {
        let Some(cfg) = self.cfg.as_mut() else {
            return Err(HarnessError::NotStarted);
        };
        cfg.mode = mode;
        self.notices.push(HarnessEvent::Notice {
            message: format!("mode {} applies to next prompt", mode.as_str()),
        });
        Ok(())
    }

    fn respond_approval(
        &mut self,
        _id: &SessionId,
        _req_id: &str,
        _decision: Approval,
    ) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported(
            "claude -p sessions take no interactive approvals".into(),
        ))
    }

    fn interrupt(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if let Some(mut p) = self.proc.take() {
            p.kill();
        }
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        let mut out = std::mem::take(&mut self.notices);
        let Some(p) = self.proc.as_ref() else {
            return out;
        };
        for line in p.try_drain() {
            if let Some(id) = session_id_of(&line) {
                self.native_id = Some(id);
            }
            let mut events = parse_line(&line);
            self.dedupe_streamed(&line, &mut events);
            for ev in events {
                if let HarnessEvent::SessionStarted { id } = &ev {
                    if self.emitted_started.as_deref() == Some(id.0.as_str()) {
                        continue;
                    }
                    self.emitted_started = Some(id.0.clone());
                }
                out.push(ev);
            }
        }
        // Child exited without a result line: surface stderr once.
        let exited = self
            .proc
            .as_mut()
            .and_then(Process::try_wait)
            .is_some_and(|r| r.is_ok());
        if exited && !self.stopped_by_error {
            let tail = self
                .proc
                .as_ref()
                .map(Process::stderr_tail)
                .unwrap_or_default();
            // Only report when stderr explains a failure and no Done/Error
            // was parsed for this run.
            let has_terminal = out
                .iter()
                .any(|e| matches!(e, HarnessEvent::Done { .. } | HarnessEvent::Error { .. }));
            if !has_terminal && !tail.is_empty() {
                self.stopped_by_error = true;
                out.push(HarnessEvent::Error {
                    message: tail.join("\n"),
                });
            }
            self.proc = None;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_init_line() {
        let ev = parse_line(
            r#"{"type":"system","subtype":"init","session_id":"sess-1","tools":["Read"]}"#,
        );
        assert_eq!(
            ev,
            vec![HarnessEvent::SessionStarted {
                id: SessionId("sess-1".into())
            }]
        );
        assert_eq!(
            session_id_of(r#"{"type":"result","session_id":"s2"}"#).as_deref(),
            Some("s2")
        );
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
                cost_usd: Some(0.01),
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
    fn argv_maps_mode_and_resume() {
        let mut a = ClaudeAdapter::new(None);
        let cfg = SessionConfig {
            kind: HarnessId::Claude,
            cwd: ".".into(),
            model: Some("sonnet".into()),
            effort: Effort::High,
            mode: Mode::Plan,
            resume: Some(SessionId("sess-9".into())),
            seed_prompt: Some("SEED".into()),
            binary: None,
        };
        a.start_session(cfg).unwrap();
        let argv = a.build_argv("do it");
        assert!(argv.contains(&"--permission-mode".to_string()));
        assert!(argv.contains(&"plan".to_string()));
        assert!(argv.contains(&"sess-9".to_string()), "{argv:?}");
        assert!(
            !argv.iter().any(|x| x.contains("SEED")),
            "seed skipped on resume"
        );
        assert!(argv.contains(&"high".to_string()));
    }
}
