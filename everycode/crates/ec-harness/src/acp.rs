//! Simplified generic ACP client over NDJSON JSON-RPC 2.0 stdio.
//!
//! Framing/method vocabulary follows Skink's ACP client
//! (`skink-ai/src/acp/{wire,client}.rs`, MIT/Apache-2.0, Copyright the Skink
//! authors), thinned to what everycode needs: no `fs/*` or `terminal/*`
//! host capabilities are advertised (`fs.readTextFile=false`,
//! `terminal=false`), so agents must work within their own process.
//! OpenCode (`opencode acp`) and Antigravity (`agy acp`) both speak this.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::Process;
use crate::{
    Approval, Capabilities, CommandInfo, ConfigOptionInfo, Effort, HarnessAdapter, HarnessError,
    HarnessEvent, HarnessId, ModelInfo, SessionConfig, SessionHandle, SessionId, UsageSnapshot,
};

/// One explicit client state (no boolean soup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpState {
    Starting,
    Initializing,
    NewSession,
    Ready,
    Closed,
}

/// Classification of one inbound NDJSON line.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpMsg {
    /// Reply to one of our requests. An error reply is carried as
    /// `result = {"error": …}` (the caller's driver checks for that key).
    Response {
        id: Value,
        result: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// Agent → client request (needs a reply).
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Ignored,
}

/// Classify one NDJSON line.
pub fn parse_line(line: &str) -> AcpMsg {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return AcpMsg::Ignored;
    };
    let has_method = v.get("method").and_then(Value::as_str).map(str::to_owned);
    let id = v.get("id").cloned();
    if let Some(method) = has_method {
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        return match id {
            Some(id) => AcpMsg::Request { id, method, params },
            None => AcpMsg::Notification { method, params },
        };
    }
    match id {
        Some(id) => AcpMsg::Response {
            id,
            result: v
                .get("result")
                .cloned()
                .or_else(|| v.get("error").map(|e| json!({ "error": e.clone() })))
                .unwrap_or(Value::Null),
        },
        None => AcpMsg::Ignored,
    }
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn content_text(update: &Value) -> String {
    // update.content is a ContentBlock {type:"text", text}; be lenient.
    update
        .get("content")
        .map(|c| {
            c.get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap_or_default()
}

fn num_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f as u64)
    })
}

/// `models.availableModels[]` → catalog models (`modelId`/`id`, `name` label).
pub fn parse_models(result: &Value) -> Vec<ModelInfo> {
    let arr = result
        .pointer("/models/availableModels")
        .or_else(|| result.get("availableModels"))
        .and_then(Value::as_array);
    let Some(ms) = arr else { return Vec::new() };
    ms.iter()
        .filter_map(|m| {
            let id = {
                let x = s(m, "modelId");
                if x.is_empty() { s(m, "id") } else { x }
            };
            if id.is_empty() {
                return None;
            }
            let mut label = s(m, "name");
            if label.is_empty() {
                label = s(m, "label");
            }
            if label.is_empty() {
                label = id.clone();
            }
            Some(ModelInfo { id, label })
        })
        .collect()
}

/// `modes.availableModes[]` ids (`id`/`modeId`).
pub fn parse_modes(result: &Value) -> Vec<String> {
    let arr = result
        .pointer("/modes/availableModes")
        .or_else(|| result.get("availableModes"))
        .and_then(Value::as_array);
    let Some(ms) = arr else { return Vec::new() };
    ms.iter()
        .map(|m| {
            let id = s(m, "id");
            if id.is_empty() { s(m, "modeId") } else { id }
        })
        .filter(|x| !x.is_empty())
        .collect()
}

/// `configOptions[]` → {id, option values}. Options are enum objects
/// (`{value, name, …}`) in the ACP spec, plain strings in some agents.
pub fn parse_config_options(result: &Value) -> Vec<ConfigOptionInfo> {
    let Some(opts) = result.get("configOptions").and_then(Value::as_array) else {
        return Vec::new();
    };
    opts.iter()
        .filter_map(|o| {
            let id = {
                let x = s(o, "id");
                if x.is_empty() { s(o, "configId") } else { x }
            };
            if id.is_empty() {
                return None;
            }
            let options = o
                .get("options")
                .and_then(Value::as_array)
                .map(|os| {
                    os.iter()
                        .filter_map(|v| match v {
                            Value::String(x) => Some(x.clone()),
                            _ => {
                                let val = s(v, "value");
                                if !val.is_empty() {
                                    return Some(val);
                                }
                                let alt = s(v, "id");
                                if !alt.is_empty() {
                                    return Some(alt);
                                }
                                let n = s(v, "name");
                                (!n.is_empty()).then_some(n)
                            }
                        })
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            Some(ConfigOptionInfo { id, options })
        })
        .collect()
}

/// Map a normalized mode onto an advertised ACP mode id: exact match first,
/// then per-mode substring rules (plan→"plan", auto-edit→"accept",
/// ask→"default" else first non-plan, full-auto→"bypass" else last).
pub fn map_mode(want: &str, advertised: &[String]) -> Option<String> {
    if advertised.iter().any(|m| m == want) {
        return Some(want.to_owned());
    }
    let lower: Vec<String> = advertised.iter().map(|m| m.to_ascii_lowercase()).collect();
    let first_contains = |needle: &str| {
        advertised
            .iter()
            .zip(&lower)
            .find(|(_, l)| l.contains(needle))
            .map(|(a, _)| a.clone())
    };
    match want {
        "plan" => first_contains("plan"),
        "auto-edit" => first_contains("accept").or_else(|| first_contains("build")),
        "ask" => first_contains("default")
            .or_else(|| first_contains("build"))
            .or_else(|| {
                advertised
                    .iter()
                    .zip(&lower)
                    .find(|(_, l)| !l.contains("plan"))
                    .map(|(a, _)| a.clone())
            }),
        "full-auto" => first_contains("bypass")
            .or_else(|| first_contains("build"))
            .or_else(|| advertised.last().cloned()),
        _ => None,
    }
}

/// Only send a mode if the agent advertised it (or if the user explicitly
/// passed a mode id when the agent advertised none). Never invent modes.
fn resolve_advertised_mode(want: &str, advertised: &[String]) -> Option<String> {
    let want = want.trim();
    if want.is_empty() {
        return None;
    }
    if advertised.is_empty() {
        return Some(want.to_owned());
    }
    advertised
        .iter()
        .find(|m| m.eq_ignore_ascii_case(want))
        .cloned()
}

/// Pick the config-option value for an effort: exact, else "high" if offered,
/// else the first option naming the effort.
pub fn pick_config_value(effort: Effort, options: &[String]) -> Option<String> {
    let want = effort.as_str();
    if options.iter().any(|o| o == want) {
        return Some(want.to_owned());
    }
    if options.iter().any(|o| o == "high") {
        return Some("high".to_owned());
    }
    options
        .iter()
        .find(|o| o.to_ascii_lowercase().contains(want))
        .cloned()
}

/// Map one `session/update` params object to an event, if it carries one.
pub fn map_update(params: &Value) -> Option<HarnessEvent> {
    let update = params.get("update")?;
    let kind = update.get("sessionUpdate")?.as_str()?;
    let ev = match kind {
        "agent_message_chunk" => HarnessEvent::Text {
            text: content_text(update),
        },
        "agent_thought_chunk" => HarnessEvent::Reasoning {
            text: content_text(update),
        },
        "user_message_chunk" => HarnessEvent::Text {
            text: content_text(update),
        },
        "tool_call" | "tool_call_update" => HarnessEvent::ToolCall {
            id: s(update, "toolCallId"),
            title: s(update, "title"),
            kind: s(update, "kind"),
            status: s(update, "status"),
        },
        "plan" => {
            let lines: Vec<String> = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|es| {
                    es.iter()
                        .map(|e| {
                            let st = s(e, "status");
                            if st.is_empty() {
                                s(e, "content")
                            } else {
                                format!("{} ({})", s(e, "content"), st)
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            HarnessEvent::Notice {
                message: lines.join("\n"),
            }
        }
        // Catalogs merge in the TUI: empty fields here mean "unchanged",
        // not "cleared" — a commands-only update must not wipe the
        // models/modes/config learned at session start.
        "available_commands_update" => {
            let commands: Vec<CommandInfo> = update
                .get("availableCommands")
                .and_then(Value::as_array)
                .map(|cs| {
                    cs.iter()
                        .filter_map(|c| {
                            let name = s(c, "name");
                            if name.is_empty() {
                                None
                            } else {
                                Some(CommandInfo {
                                    name,
                                    description: s(c, "description"),
                                })
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            HarnessEvent::Catalog {
                models: Vec::new(),
                modes: Vec::new(),
                commands,
                config_options: Vec::new(),
            }
        }
        "usage_update" => {
            let first_num =
                |keys: &[&str]| keys.iter().find_map(|k| update.get(*k).and_then(num_u64));
            let used = first_num(&["used", "usedTokens", "contextUsed", "used_tokens"]);
            let size = first_num(&[
                "size",
                "totalTokens",
                "contextWindow",
                "windowSize",
                "total",
            ]);
            if used.is_none() && size.is_none() {
                return None;
            }
            HarnessEvent::Usage(UsageSnapshot {
                context_used: used,
                context_window: size,
                ..UsageSnapshot::default()
            })
        }
        "current_mode_update" => {
            let m = s(update, "currentModeId");
            if m.is_empty() {
                return None;
            }
            HarnessEvent::ModeChanged { mode: m }
        }
        "current_model_update" => {
            let m = s(update, "currentModelId");
            if m.is_empty() {
                return None;
            }
            HarnessEvent::ModelChanged { model: m }
        }
        _ => return None,
    };
    match &ev {
        HarnessEvent::Text { text } | HarnessEvent::Reasoning { text } => {
            if text.is_empty() {
                return None;
            }
        }
        HarnessEvent::Notice { message } if message.is_empty() => return None,
        HarnessEvent::Catalog { commands, .. } if commands.is_empty() => return None,
        _ => {}
    }
    Some(ev)
}

/// Generic ACP adapter (also backs OpenCode/Antigravity via `adapter_for`).
pub struct AcpAdapter {
    kind: HarnessId,
    program: String,
    args: Vec<String>,
    state: AcpState,
    proc: Option<Process>,
    next_id: u64,
    /// `id → purpose` for responses we must interpret (initialize, session
    /// creation, prompts, set_model/set_mode acks).
    pending: HashMap<u64, String>,
    session: Option<SessionId>,
    cwd: String,
    seed_prompt: Option<String>,
    queued_prompt: Option<String>,
    pending_mode: Option<String>,
    pending_model: Option<String>,
    pending_effort: Option<Effort>,
    notices: Vec<HarnessEvent>,
    model_infos: Vec<ModelInfo>,
    modes: Vec<String>,
    config_options: Vec<ConfigOptionInfo>,
    /// Approval request id → offered `(optionId, kind)` pairs.
    approval_options: HashMap<String, Vec<(String, String)>>,
}

impl AcpAdapter {
    pub fn new(kind: HarnessId, program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            kind,
            program: program.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            state: AcpState::Starting,
            proc: None,
            next_id: 1,
            pending: HashMap::new(),
            session: None,
            cwd: ".".into(),
            seed_prompt: None,
            queued_prompt: None,
            pending_mode: None,
            pending_model: None,
            pending_effort: None,
            notices: Vec::new(),
            model_infos: Vec::new(),
            modes: Vec::new(),
            config_options: Vec::new(),
            approval_options: HashMap::new(),
        }
    }

    /// Model ids the agent offered in `session/new` (unstable ACP field).
    pub fn models(&self) -> Vec<String> {
        self.model_infos.iter().map(|m| m.id.clone()).collect()
    }

    /// Config options the agent offered in `session/new` (effort mapping).
    pub fn config_options(&self) -> Vec<ConfigOptionInfo> {
        self.config_options.clone()
    }

    /// Mode ids the agent offered in `session/new`.
    pub fn modes(&self) -> Vec<String> {
        self.modes.clone()
    }

    pub fn state(&self) -> AcpState {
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

    fn notify(&mut self, method: &str, params: Value) -> Result<(), HarnessError> {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }

    fn flush_prompt(&mut self) -> Result<(), HarnessError> {
        if self.state != AcpState::Ready {
            return Ok(());
        }
        let Some(mut text) = self.queued_prompt.take() else {
            return Ok(());
        };
        if let Some(seed) = self.seed_prompt.take()
            && !seed.is_empty()
        {
            text = format!("{seed}\n\n{text}");
        }
        let sid = self
            .session
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
        self.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt":[{"type":"text","text":text}]}),
            "prompt",
        )?;
        Ok(())
    }

    fn on_session_result(&mut self, result: &Value, out: &mut Vec<HarnessEvent>) {
        let sid = s(result, "sessionId");
        if sid.is_empty() {
            out.push(HarnessEvent::Error {
                message: "session/new result has no sessionId".into(),
            });
            self.state = AcpState::Closed;
            return;
        }
        // Store the advertised catalog (session/new and session/load share
        // this path) for set_mode/set_effort mapping, and emit it so the
        // TUI pickers stop being empty.
        self.model_infos = parse_models(result);
        self.modes = parse_modes(result);
        self.config_options = parse_config_options(result);
        self.session = Some(SessionId(sid.clone()));
        self.state = AcpState::Ready;
        out.push(HarnessEvent::SessionStarted { id: SessionId(sid) });
        out.push(HarnessEvent::Catalog {
            models: self.model_infos.clone(),
            modes: self.modes.clone(),
            commands: Vec::new(),
            config_options: self.config_options.clone(),
        });
        // Mirror the harness's active native mode/model without overriding it.
        if let Some(cm) = result
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push(HarnessEvent::ModeChanged {
                mode: cm.to_owned(),
            });
        }
        if let Some(cm) = result
            .pointer("/models/currentModelId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push(HarnessEvent::ModelChanged {
                model: cm.to_owned(),
            });
        }
        // Apply a model/mode/effort ONLY if explicitly requested by the user.
        let sid = self
            .session
            .as_ref()
            .map(|x| x.0.clone())
            .unwrap_or_default();
        if let Some(m) = self.pending_model.take() {
            let _ = self.call(
                "session/set_model",
                json!({"sessionId":sid,"modelId":m}),
                "set_model",
            );
        }
        if let Some(md) = self.pending_mode.take()
            && let Some(mode_id) = resolve_advertised_mode(&md, &self.modes)
        {
            let _ = self.call(
                "session/set_mode",
                json!({"sessionId":sid,"modeId":mode_id}),
                "set_mode",
            );
        }
        if let Some(effort) = self.pending_effort.take()
            && let Err(e) = self.apply_effort(effort, out)
        {
            out.push(HarnessEvent::Error {
                message: e.to_string(),
            });
        }
        if let Err(e) = self.flush_prompt() {
            out.push(HarnessEvent::Error {
                message: e.to_string(),
            });
        }
    }

    /// Send `session/set_config_option` for the thought/effort option the
    /// agent advertised, or notice when it advertises none.
    fn apply_effort(
        &mut self,
        effort: Effort,
        out: &mut Vec<HarnessEvent>,
    ) -> Result<(), HarnessError> {
        let picked = self
            .config_options
            .iter()
            .find(|c| {
                let id = c.id.to_ascii_lowercase();
                id.contains("thought") || id.contains("effort")
            })
            .and_then(|c| pick_config_value(effort, &c.options).map(|v| (c.id.clone(), v)));
        let Some((config_id, value)) = picked else {
            out.push(HarnessEvent::Notice {
                message: "effort not configurable on this agent".into(),
            });
            return Ok(());
        };
        let sid = self
            .session
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
        self.call(
            "session/set_config_option",
            json!({"sessionId": sid, "configId": config_id, "value": value}),
            "set_config_option",
        )?;
        Ok(())
    }

    fn on_permission_request(&mut self, id: &Value, params: &Value, out: &mut Vec<HarnessEvent>) {
        let title = params
            .pointer("/toolCall/title")
            .map(|t| t.as_str().unwrap_or_default().to_owned())
            .unwrap_or_else(|| s(params, "title"));
        let options: Vec<(String, String)> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|os| {
                os.iter()
                    .map(|o| (s(o, "optionId"), s(o, "kind")))
                    .filter(|(id_, _)| !id_.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let req_id = id.to_string();
        self.approval_options
            .insert(req_id.clone(), options.to_vec());
        out.push(HarnessEvent::ApprovalRequest {
            id: req_id,
            title,
            options: options.into_iter().map(|(id_, _)| id_).collect(),
        });
    }

    fn reply_error(&mut self, id: &Value, code: i64, message: &str) {
        let _ = self.send(json!({
            "jsonrpc":"2.0","id":id,
            "error":{"code":code,"message":message}
        }));
    }
}

impl HarnessAdapter for AcpAdapter {
    fn kind(&self) -> HarnessId {
        self.kind
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            supports_effort: true,
            supports_mode: true,
            supports_usage: true,
            supports_resume: true,
            supports_approvals: true,
            supports_compact: false,
            supports_fork: false,
            supports_rollback: false,
            // Not steer: trait-default steer is send_prompt, which would put
            // a second concurrent session/prompt in flight mid-turn. ACP
            // allows one prompt per session and this adapter does not queue
            // mid-turn prompts (flush_prompt queues only pre-Ready), so
            // advertising steer would overpromise.
            supports_steer: false,
            supports_rate_limits: false,
            supports_user_input: false,
        }
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        if self.program.is_empty() {
            return Err(HarnessError::Unsupported(
                "generic ACP agent needs a binary (SessionConfig.binary)".into(),
            ));
        }
        self.cwd = cfg.cwd.to_string_lossy().into_owned();
        self.seed_prompt = if cfg.resume.is_none() {
            cfg.seed_prompt.clone()
        } else {
            None
        };
        self.pending_model = cfg.model.clone();
        self.pending_mode = cfg.mode.clone();
        self.pending_effort = cfg.effort;
        self.session = cfg.resume.clone();
        let resume = cfg.resume.clone();
        self.state = AcpState::Starting;
        let env = resume
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_else(|| format!("pending-{}", self.kind.as_str()));
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        self.proc = Some(
            Process::spawn(&self.program, &args, &cfg.cwd, Some(&env))
                .map_err(HarnessError::Spawn)?,
        );
        self.state = AcpState::Initializing;
        self.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false
                },
                "clientInfo": {"name":"everycode","version":env!("CARGO_PKG_VERSION")}
            }),
            "initialize",
        )?;
        let id = resume.unwrap_or_else(|| SessionId(format!("pending-{}", self.kind.as_str())));
        Ok(SessionHandle { id })
    }

    fn send_prompt(&mut self, _id: &SessionId, text: &str) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        // One prompt in flight at a time is the ACP contract per session;
        // queue (replace only when nothing is ready) rather than fail.
        if self.state == AcpState::Ready && self.queued_prompt.is_none() {
            self.queued_prompt = Some(text.to_owned());
            self.flush_prompt()
        } else if self.queued_prompt.is_some() {
            Err(HarnessError::Other("ACP prompt already queued".into()))
        } else {
            self.queued_prompt = Some(text.to_owned());
            Ok(())
        }
    }

    fn set_model(&mut self, _id: &SessionId, model: &str) -> Result<(), HarnessError> {
        if self.state == AcpState::Ready && self.session.is_some() {
            let sid = self
                .session
                .as_ref()
                .map(|s| s.0.clone())
                .unwrap_or_default();
            self.call(
                "session/set_model",
                json!({"sessionId":sid,"modelId":model}),
                "set_model",
            )?;
        } else {
            self.pending_model = Some(model.to_owned());
        }
        Ok(())
    }

    fn set_effort(&mut self, _id: &SessionId, effort: Option<Effort>) -> Result<(), HarnessError> {
        self.pending_effort = effort;
        if let Some(effort) = effort
            && self.state == AcpState::Ready
            && self.session.is_some()
        {
            self.pending_effort = None;
            let mut out = Vec::new();
            let r = self.apply_effort(effort, &mut out);
            self.notices.extend(out);
            r
        } else {
            Ok(())
        }
    }

    fn set_mode(&mut self, _id: &SessionId, mode: Option<&str>) -> Result<(), HarnessError> {
        let clean = mode
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let Some(want) = clean else {
            self.pending_mode = None;
            return Ok(());
        };
        if self.state == AcpState::Ready && self.session.is_some() {
            let sid = self
                .session
                .as_ref()
                .map(|s| s.0.clone())
                .unwrap_or_default();
            match resolve_advertised_mode(&want, &self.modes) {
                Some(mode_id) => {
                    self.call(
                        "session/set_mode",
                        json!({"sessionId":sid,"modeId":mode_id}),
                        "set_mode",
                    )?;
                }
                None => {
                    self.notices.push(HarnessEvent::Notice {
                        message: format!(
                            "mode {want} not advertised by this agent — keeping its default"
                        ),
                    });
                }
            }
        } else {
            self.pending_mode = Some(want);
        }
        Ok(())
    }

    fn respond_approval(
        &mut self,
        _id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError> {
        let Some(options) = self.approval_options.remove(req_id) else {
            return Err(HarnessError::Other(format!("unknown approval {req_id}")));
        };
        let pick = |pred: &dyn Fn(&str, &str) -> bool| {
            options
                .iter()
                .find(|(oid, kind)| pred(oid, kind))
                .map(|(oid, _)| oid.clone())
        };
        let chosen = match decision {
            Approval::Once => pick(&|oid, kind| {
                kind.contains("allow_once")
                    || oid.contains("allow_once")
                    || oid.contains("allow-once")
            })
            .or_else(|| {
                if options.is_empty() {
                    None
                } else {
                    Some(options[0].0.clone())
                }
            }),
            Approval::Always => pick(&|oid, kind| {
                kind.contains("allow_always")
                    || oid.contains("allow_always")
                    || oid.contains("allow-always")
            })
            .or_else(|| {
                pick(&|oid, kind| kind.contains("allow_once") || oid.contains("allow_once"))
            }),
            Approval::Reject => pick(&|oid, kind| {
                kind.contains("reject_once")
                    || oid.contains("reject_once")
                    || oid.contains("reject-once")
            }),
        };
        let req_json: Value = serde_json::from_str(req_id).unwrap_or_else(|_| json!(req_id));
        match chosen {
            Some(option_id) => self.send(json!({
                "jsonrpc":"2.0","id":req_json,
                "result":{"outcome":{"outcome":"selected","optionId":option_id}}
            })),
            None => self.send(json!({
                "jsonrpc":"2.0","id":req_json,
                "result":{"outcome":{"outcome":"cancelled"}}
            })),
        }
    }

    fn interrupt(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        if self.proc.is_none() {
            return Err(HarnessError::NotStarted);
        }
        let sid = self
            .session
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
        self.notify("session/cancel", json!({"sessionId": sid}))
    }

    fn stop(&mut self, _id: &SessionId) -> Result<(), HarnessError> {
        // Cancel an in-flight prompt, then end the process gracefully
        // (SIGINT → grace → kill) instead of leaving an orphan behind.
        let turn_active = self.pending.values().any(|p| p == "prompt");
        if turn_active {
            let sid = self
                .session
                .as_ref()
                .map(|s| s.0.clone())
                .unwrap_or_default();
            let _ = self.notify("session/cancel", json!({"sessionId": sid}));
        }
        if let Some(mut p) = self.proc.take() {
            p.terminate_graceful(Duration::from_millis(500));
        }
        self.state = AcpState::Closed;
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        let mut out = std::mem::take(&mut self.notices);
        let Some(p) = self.proc.as_ref() else {
            return out;
        };
        let lines = p.try_drain();
        for line in &lines {
            match parse_line(line) {
                AcpMsg::Ignored => {}
                AcpMsg::Response { id, result } => {
                    let n = id.as_u64();
                    let purpose = n.and_then(|n| self.pending.remove(&n));
                    if result.get("error").is_some() {
                        let msg = result
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("agent error")
                            .to_owned();
                        out.push(HarnessEvent::Error { message: msg });
                        continue;
                    }
                    match purpose.as_deref() {
                        Some("initialize") => {
                            self.state = AcpState::NewSession;
                            // Resume via session/load when we have an id,
                            // else session/new. (Capability assumed; agents
                            // without it reply with an error we surface.)
                            if let Some(sid) = self.session.clone() {
                                let sid = sid.0;
                                let cwd = self.cwd.clone();
                                let _ = self.call(
                                    "session/load",
                                    json!({"sessionId":sid,"cwd":cwd,"mcpServers":[]}),
                                    "session",
                                );
                            } else {
                                let cwd = self.cwd.clone();
                                let _ = self.call(
                                    "session/new",
                                    json!({"cwd":cwd,"mcpServers":[]}),
                                    "session",
                                );
                            }
                        }
                        Some("session") => self.on_session_result(&result, &mut out),
                        Some("prompt") => {
                            // Nonstandard usage in the prompt result is ignored;
                            // usage_update notifications are the usage channel.
                            let stop = result
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .unwrap_or("end_turn")
                                .to_owned();
                            out.push(HarnessEvent::Done { stop });
                        }
                        Some(_) | None => {}
                    }
                }
                AcpMsg::Notification { method, params } => {
                    if method == "session/update"
                        && let Some(ev) = map_update(&params)
                    {
                        out.push(ev);
                    }
                }
                AcpMsg::Request { id, method, params } => {
                    if method == "session/request_permission" {
                        self.on_permission_request(&id, &params, &mut out);
                    } else {
                        self.reply_error(&id, -32601, "method not found");
                    }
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
    fn parse_line_classifies() {
        let resp = parse_line(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#);
        assert!(matches!(resp, AcpMsg::Response { id, .. } if id == json!(3)));
        let notif = parse_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#);
        assert!(
            matches!(notif, AcpMsg::Notification { ref method, .. } if method=="session/update")
        );
        let req = parse_line(
            r#"{"jsonrpc":"2.0","id":"77","method":"session/request_permission","params":{}}"#,
        );
        assert!(matches!(req, AcpMsg::Request { ref id, .. } if id == &json!("77")));
        assert_eq!(parse_line("junk"), AcpMsg::Ignored);
        assert_eq!(parse_line(r#"{"no":"id"}"#), AcpMsg::Ignored);
    }

    #[test]
    fn map_update_covers_chunks_and_tools() {
        let text = map_update(
            &json!({"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}}),
        );
        assert_eq!(
            text,
            Some(HarnessEvent::Text {
                text: "hello".into()
            })
        );
        let thought = map_update(
            &json!({"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"thinking"}}}),
        );
        assert_eq!(
            thought,
            Some(HarnessEvent::Reasoning {
                text: "thinking".into()
            })
        );
        let user = map_update(
            &json!({"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"mine"}}}),
        );
        assert_eq!(
            user,
            Some(HarnessEvent::Text {
                text: "mine".into()
            })
        );
        let tool = map_update(
            &json!({"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Read x.rs","kind":"read","status":"pending"}}),
        );
        assert_eq!(
            tool,
            Some(HarnessEvent::ToolCall {
                id: "t1".into(),
                title: "Read x.rs".into(),
                kind: "read".into(),
                status: "pending".into(),
            })
        );
        let upd = map_update(
            &json!({"update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed"}}),
        );
        assert!(
            matches!(upd, Some(HarnessEvent::ToolCall { ref status, .. }) if status=="completed")
        );
        let plan = map_update(
            &json!({"update":{"sessionUpdate":"plan","entries":[{"content":"step 1","status":"in_progress"}]}}),
        );
        assert_eq!(
            plan,
            Some(HarnessEvent::Notice {
                message: "step 1 (in_progress)".into()
            })
        );
        let cmds = map_update(
            &json!({"update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"compact","description":"shrink"}]}}),
        );
        assert_eq!(
            cmds,
            Some(HarnessEvent::Catalog {
                models: Vec::new(),
                modes: Vec::new(),
                commands: vec![CommandInfo {
                    name: "compact".into(),
                    description: "shrink".into(),
                }],
                config_options: Vec::new(),
            })
        );
        let mode = map_update(
            &json!({"update":{"sessionUpdate":"current_mode_update","currentModeId":"plan"}}),
        );
        assert_eq!(
            mode,
            Some(HarnessEvent::ModeChanged {
                mode: "plan".into()
            })
        );
        let model = map_update(
            &json!({"update":{"sessionUpdate":"current_model_update","currentModelId":"sonnet"}}),
        );
        assert_eq!(
            model,
            Some(HarnessEvent::ModelChanged {
                model: "sonnet".into()
            })
        );
        assert_eq!(
            map_update(&json!({"update":{"sessionUpdate":"mystery"}})),
            None
        );
        assert_eq!(map_update(&json!({})), None);
    }

    /// End-to-end over real stdio against a fake ACP agent (python3):
    /// initialize → session/new → prompt → chunk + stopReason.
    #[test]
    fn stdio_round_trip_with_fake_agent() {
        // (spawn failure below returns early when python3 is unavailable)
        const FAKE: &str = r"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    if 'id' not in m:
        continue
    meth = m.get('method', '')
    rid = m['id']
    if meth == 'session/prompt':
        print(json.dumps({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'fake-1','update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'pong'}}}}), flush=True)
        print(json.dumps({'jsonrpc':'2.0','id':rid,'result':{'stopReason':'end_turn'}}), flush=True)
    elif meth == 'session/new':
        print(json.dumps({'jsonrpc':'2.0','id':rid,'result':{'sessionId':'fake-1','modes':{'availableModes':[]},'models':{'availableModels':[]}}}), flush=True)
    elif meth == 'initialize':
        print(json.dumps({'jsonrpc':'2.0','id':rid,'result':{'protocolVersion':1,'agentCapabilities':{},'authMethods':[],'agentInfo':{'name':'fake','version':'0'}}}), flush=True)
    else:
        print(json.dumps({'jsonrpc':'2.0','id':rid,'result':{}}), flush=True)
";
        let mut a = AcpAdapter::new(HarnessId::Acp, "python3", &["-c", FAKE]);
        let cfg = SessionConfig::new(HarnessId::Acp, ".");
        let handle = match a.start_session(cfg) {
            Ok(h) => h,
            Err(HarnessError::Spawn(_)) => return, // no python3 on this machine
            Err(e) => panic!("start_session: {e}"),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut sent = false;
        let mut saw_text = false;
        let mut saw_done = false;
        while std::time::Instant::now() < deadline && !saw_done {
            for ev in a.poll_events() {
                match ev {
                    HarnessEvent::SessionStarted { .. } if !sent => {
                        a.send_prompt(&handle.id, "ping").expect("send prompt");
                        sent = true;
                    }
                    HarnessEvent::Text { text } if text == "pong" => saw_text = true,
                    HarnessEvent::Done { .. } => saw_done = true,
                    HarnessEvent::Error { message } => panic!("adapter error: {message}"),
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = a.interrupt(&handle.id);
        assert!(sent, "session never started");
        assert!(saw_text, "no pong chunk received");
        assert!(saw_done, "no Done received");
    }

    #[test]
    fn session_new_result_emits_catalog_and_stores_it() {
        let mut a = AcpAdapter::new(HarnessId::Acp, "unused", &[]);
        let result = json!({
            "sessionId": "s1",
            "models": {"availableModels": [
                {"modelId": "gpt-x", "name": "GPT X"},
                {"id": "claude-y"}
            ]},
            "modes": {"availableModes": [
                {"id": "default"}, {"modeId": "plan-mode"}, {"id": "accept-edits"}
            ]},
            "configOptions": [
                {"id": "thought_level", "options": [
                    {"value": "low", "name": "Low"}, {"value": "high"}
                ]},
                {"id": "theme", "options": ["light", "dark"]}
            ]
        });
        let mut out = Vec::new();
        a.on_session_result(&result, &mut out);
        assert_eq!(a.models(), ["gpt-x", "claude-y"]);
        assert_eq!(a.modes(), ["default", "plan-mode", "accept-edits"]);
        assert_eq!(a.config_options().len(), 2);
        assert_eq!(
            out,
            vec![
                HarnessEvent::SessionStarted {
                    id: SessionId("s1".into())
                },
                HarnessEvent::Catalog {
                    models: vec![
                        ModelInfo {
                            id: "gpt-x".into(),
                            label: "GPT X".into()
                        },
                        ModelInfo {
                            id: "claude-y".into(),
                            label: "claude-y".into()
                        },
                    ],
                    modes: vec![
                        "default".to_string(),
                        "plan-mode".into(),
                        "accept-edits".into()
                    ],
                    commands: Vec::new(),
                    config_options: vec![
                        ConfigOptionInfo {
                            id: "thought_level".into(),
                            options: vec!["low".into(), "high".into()],
                        },
                        ConfigOptionInfo {
                            id: "theme".into(),
                            options: vec!["light".into(), "dark".into()],
                        },
                    ],
                },
            ]
        );
    }

    #[test]
    fn catalog_parsers_tolerate_missing_fields() {
        assert!(parse_models(&json!({})).is_empty());
        assert!(parse_modes(&json!({"modes": {}})).is_empty());
        assert!(parse_config_options(&json!({"configOptions": [{"options": []}]})).is_empty());
        // Object option without value falls back to id/name; empty strings drop.
        let opts = parse_config_options(&json!({"configOptions": [
            {"id": "effort", "options": [{"id": "a"}, {"name": "b"}, "", {"value": ""}]}
        ]}));
        assert_eq!(opts[0].options, ["a", "b"]);
    }

    #[test]
    fn map_mode_table() {
        let adv: Vec<String> = ["default", "accept-edits", "plan", "bypass-perms"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for (want, got) in [
            ("plan", Some("plan")),
            ("auto-edit", Some("accept-edits")),
            ("ask", Some("default")),
            ("full-auto", Some("bypass-perms")),
            ("bogus", None),
        ] {
            assert_eq!(map_mode(want, &adv).as_deref(), got, "{want}");
        }
        // Ask falls back to first non-plan; full-auto to last.
        let no_default: Vec<String> = ["x-plan", "edit-anything"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            map_mode("ask", &no_default).as_deref(),
            Some("edit-anything")
        );
        assert_eq!(
            map_mode("full-auto", &no_default).as_deref(),
            Some("edit-anything")
        );
        assert_eq!(map_mode("plan", &no_default).as_deref(), Some("x-plan"));
        // No rule match → None (caller sends the original id).
        let only_plan = vec!["plan".to_string()];
        assert_eq!(map_mode("auto-edit", &only_plan), None);
        // OpenCode-style advertised set: build/plan fallbacks.
        let oc: Vec<String> = ["build", "plan"].iter().map(|s| s.to_string()).collect();
        assert_eq!(map_mode("ask", &oc).as_deref(), Some("build"));
        assert_eq!(map_mode("auto-edit", &oc).as_deref(), Some("build"));
        assert_eq!(map_mode("full-auto", &oc).as_deref(), Some("build"));
        assert_eq!(resolve_advertised_mode("plan", &[]).as_deref(), Some("plan"));
        assert_eq!(resolve_advertised_mode("build", &oc).as_deref(), Some("build"));
        assert_eq!(resolve_advertised_mode("ask", &only_plan), None);
        assert_eq!(resolve_advertised_mode("", &oc), None);
    }

    #[test]
    fn pick_config_value_table() {
        let opts: Vec<String> = ["low", "medium", "high"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for (effort, want) in [
            (Effort::Low, Some("low")),
            (Effort::Medium, Some("medium")),
            (Effort::High, Some("high")),
            (Effort::Max, Some("high")), // no exact "max" → high if present
        ] {
            assert_eq!(
                pick_config_value(effort, &opts).as_deref(),
                want,
                "{effort:?}"
            );
        }
        // No "high": first option naming the effort (case-insensitive).
        let named: Vec<String> = ["thinking-max", "fast"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            pick_config_value(Effort::Max, &named).as_deref(),
            Some("thinking-max")
        );
        assert_eq!(pick_config_value(Effort::Low, &named), None);
        assert_eq!(pick_config_value(Effort::High, &[]), None);
    }

    #[test]
    fn usage_update_maps_context_fields() {
        let ev = map_update(
            &json!({"update":{"sessionUpdate":"usage_update","used":1200,"size":200000}}),
        );
        assert_eq!(
            ev,
            Some(HarnessEvent::Usage(UsageSnapshot {
                context_used: Some(1200),
                context_window: Some(200000),
                ..UsageSnapshot::default()
            }))
        );
        // Variant key spellings.
        let ev = map_update(
            &json!({"update":{"sessionUpdate":"usage_update","usedTokens":42,"totalTokens":1000}}),
        );
        assert_eq!(
            ev,
            Some(HarnessEvent::Usage(UsageSnapshot {
                context_used: Some(42),
                context_window: Some(1000),
                ..UsageSnapshot::default()
            }))
        );
        // Neither field present → no event.
        assert_eq!(
            map_update(&json!({"update":{"sessionUpdate":"usage_update"}})),
            None
        );
    }

    #[test]
    fn capabilities_match_acp_reality() {
        let a = AcpAdapter::new(HarnessId::Acp, "unused", &[]);
        let c = a.capabilities();
        assert!(c.supports_effort && c.supports_mode && c.supports_usage);
        assert!(c.supports_resume && c.supports_approvals);
        assert!(!c.supports_compact && !c.supports_fork && !c.supports_rollback);
        assert!(!c.supports_steer && !c.supports_rate_limits && !c.supports_user_input);
    }

    #[test]
    fn generic_acp_needs_binary() {
        let mut a = AcpAdapter::new(HarnessId::Acp, "", &[]);
        let cfg = SessionConfig::new(HarnessId::Acp, ".");
        assert!(matches!(
            a.start_session(cfg),
            Err(HarnessError::Unsupported(_))
        ));
    }
}
