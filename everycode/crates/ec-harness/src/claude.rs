//! Claude Code over its SDK protocol: one `claude -p` process with stream-json
//! both ways. Checked against claude 2.1.358.
//!
//! - `initialize` answers with the catalog and spends nothing; settings change
//!   through control requests, also mid-turn.
//! - Approvals and questions are `can_use_tool` requests; a question is
//!   answered by allowing it with an `answers` map in the input.
//! - A `result` line ends each turn. Its `modelUsage` and cost are totals for
//!   the session, also across resumes.
//!
//! The task-list folding and result outcomes follow T3 Code's `ClaudeAdapter`
//! (MIT, Copyright (c) 2026 T3 Tools Inc.); see `THIRD_PARTY_NOTICES.md`.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::session::{Adapter, Input, Protocol, Session, Setting};
use crate::tools::{self, content_text, owned, text};
use crate::{
    Answer, Approval, ApprovalOption, Capabilities, Catalog, Choice, Decision, HarnessEvent,
    HarnessId, ModelInfo, Origin, Question, RateWindow, SessionConfig, Todo, ToolInput, ToolKind,
    ToolOutput, ToolStatus, ToolUpdate, TurnOutcome, Usage,
};

pub type ClaudeAdapter = Adapter<Claude>;

impl ClaudeAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self::with(
            HarnessId::Claude,
            binary.unwrap_or("claude"),
            Claude::default(),
        )
    }
}

const FLAGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--permission-prompt-tool",
    "stdio",
    "--thinking-display",
    "summarized",
];

/// (id, label, description)
const MODES: &[(&str, &str, &str)] = &[
    ("default", "Default", "Ask before edits and commands"),
    (
        "acceptEdits",
        "Accept edits",
        "Edit files in the project without asking",
    ),
    ("plan", "Plan", "Read and plan, change nothing"),
    ("auto", "Auto", "Claude judges which actions need asking"),
    (
        "dontAsk",
        "Don't ask",
        "Refuse whatever isn't already allowed",
    ),
    ("bypassPermissions", "Bypass permissions", "Never ask"),
];

/// Tools whose name alone says what they do; the rest are `Other`.
const KINDS: &[(&str, ToolKind)] = &[
    ("Read", ToolKind::Read),
    ("NotebookRead", ToolKind::Read),
    ("LS", ToolKind::Read),
    ("Edit", ToolKind::Edit),
    ("MultiEdit", ToolKind::Edit),
    ("Write", ToolKind::Edit),
    ("NotebookEdit", ToolKind::Edit),
    ("Bash", ToolKind::Shell),
    ("PowerShell", ToolKind::Shell),
    ("Monitor", ToolKind::Shell),
    ("Grep", ToolKind::Search),
    ("Glob", ToolKind::Search),
    ("ToolSearch", ToolKind::Search),
    ("WebFetch", ToolKind::Web),
    ("WebSearch", ToolKind::Web),
    ("Task", ToolKind::Agent),
    ("Agent", ToolKind::Agent),
];

/// Bookkeeping that shows as the to-do list, not as tool calls.
const TODO_TOOLS: &[&str] = &[
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
];

/// Ends that aren't faults: (where the result says so, value, what to say).
const STOPS: &[(&str, &str, &str)] = &[
    (
        "subtype",
        "error_max_turns",
        "Claude reached its turn limit.",
    ),
    (
        "subtype",
        "error_max_budget_usd",
        "Claude reached its budget.",
    ),
    (
        "terminal_reason",
        "budget_exhausted",
        "Claude used up the turn's token budget.",
    ),
    (
        "stop_reason",
        "max_tokens",
        "Claude reached its output limit.",
    ),
    ("stop_reason", "refusal", "Claude declined to answer."),
];

const LIMIT_LABELS: &[(&str, &str)] = &[
    ("five_hour", "5 h"),
    ("seven_day", "7 d"),
    ("seven_day_opus", "7 d Opus"),
    ("seven_day_sonnet", "7 d Sonnet"),
];

/// What a control request of ours was for.
enum Ours {
    Initialize,
    Settings,
    Set(Setting, Option<String>),
    Interrupt,
}

#[derive(Default)]
pub struct Claude {
    next: u64,
    waiting: HashMap<String, Ours>,
    models: Vec<Value>,
    default_mode: String,
    /// The message now streaming; its blocks are named after it.
    streaming: String,
    /// The model writing it, whose context window counts.
    model: String,
    /// Messages whose text came as deltas, so their full copy is skipped.
    streamed: HashSet<String>,
    /// To-do calls waiting for their result, by tool id.
    todo_calls: HashMap<String, (String, Value)>,
    tasks: Vec<(String, Todo)>,
    usage: Usage,
}

fn count(v: &Value, key: &str) -> u64 {
    v[key].as_u64().unwrap_or(0)
}

fn kind_of(tool: &str) -> ToolKind {
    let known = KINDS.iter().find(|(name, _)| *name == tool);
    known.map_or(ToolKind::Other, |(_, kind)| *kind)
}

fn input_of(tool: &str, args: &Value) -> Option<ToolInput> {
    if tool == "AskUserQuestion" {
        let asked = questions(args).into_iter().map(|q| q.question);
        return Some(ToolInput::Text(asked.collect::<Vec<_>>().join("\n")));
    }
    tools::input(kind_of(tool), args)
}

fn questions(input: &Value) -> Vec<Question> {
    let list = input["questions"].as_array().map_or(&[][..], Vec::as_slice);
    list.iter()
        .map(|q| Question {
            id: owned(q, "question"),
            header: owned(q, "header"),
            question: owned(q, "question"),
            options: q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| Choice {
                    id: owned(o, "label"),
                    label: owned(o, "label"),
                    description: owned(o, "description"),
                })
                .collect(),
            multi_select: q["multiSelect"].as_bool().unwrap_or(false),
        })
        .collect()
}

fn models(list: &[Value]) -> Vec<ModelInfo> {
    list.iter()
        .map(|m| ModelInfo {
            id: owned(m, "value"),
            label: owned(m, "displayName"),
            description: owned(m, "description"),
            efforts: strings(&m["supportedEffortLevels"]),
        })
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    let all = v.as_array().into_iter().flatten();
    all.filter_map(Value::as_str).map(str::to_owned).collect()
}

fn commands(list: &Value) -> Vec<Choice> {
    let all = list.as_array().into_iter().flatten();
    all.map(|c| Choice {
        id: owned(c, "name"),
        label: owned(c, "name"),
        description: owned(c, "description"),
    })
    .collect()
}

fn catalog(init: &Value) -> Catalog {
    let list = init["models"].as_array().map_or(&[][..], Vec::as_slice);
    let models = models(list);
    let mut efforts: Vec<String> = Vec::new();
    for effort in models.iter().flat_map(|m| &m.efforts) {
        if !efforts.contains(effort) {
            efforts.push(effort.clone());
        }
    }
    let auto = list.iter().any(|m| m["supportsAutoMode"] == true);
    Catalog {
        models,
        modes: MODES
            .iter()
            .filter(|(id, ..)| *id != "auto" || auto)
            .map(|(id, label, description)| Choice {
                id: (*id).into(),
                label: (*label).into(),
                description: (*description).into(),
            })
            .collect(),
        efforts,
        commands: commands(&init["commands"]),
    }
}

/// How a `result` line ended its turn.
fn outcome(result: &Value) -> TurnOutcome {
    if text(result, "terminal_reason").starts_with("aborted") {
        return TurnOutcome::Interrupted;
    }
    let stop = STOPS.iter().find(|(key, is, _)| text(result, key) == *is);
    if let Some((_, _, why)) = stop {
        return TurnOutcome::Stopped((*why).into());
    }
    if result["is_error"] != true && text(result, "subtype") == "success" {
        return TurnOutcome::Completed;
    }
    // `[ede_diagnostic]` lines are for the harness's own developers.
    let errors = strings(&result["errors"]);
    let said = [text(result, "result")]
        .into_iter()
        .chain(errors.iter().map(String::as_str))
        .find(|e| !e.is_empty() && !e.starts_with("[ede_diagnostic]"));
    TurnOutcome::Failed(said.map_or_else(
        || {
            format!(
                "Claude stopped with an error ({}).",
                text(result, "subtype")
            )
        },
        str::to_owned,
    ))
}

fn windows(info: &Value) -> Vec<RateWindow> {
    let all = info["unifiedWindows"].as_object().into_iter().flatten();
    all.filter_map(|(name, w)| {
        let label = LIMIT_LABELS.iter().find(|(id, _)| id == name);
        Some(RateWindow {
            label: label.map_or_else(|| name.replace('_', " "), |(_, l)| (*l).into()),
            used_percent: w["utilization"].as_f64()? * 100.0,
            resets_at: w["resetsAt"].as_u64(),
        })
    })
    .collect()
}

/// Claude suggests rules to remember and, apart from them, a mode to switch
/// to. They are different promises, so each is its own option.
fn approval_options(request: &Value) -> Vec<ApprovalOption> {
    let option = |id: &str, label: String, decision| ApprovalOption {
        id: id.into(),
        label,
        decision,
    };
    let mut options = vec![option("allow", "Allow".into(), Decision::Allow)];
    let (modes, rules) = suggestions(request);
    if !rules.is_empty() {
        let named: Vec<_> = rules
            .iter()
            .flat_map(|s| s["rules"].as_array().into_iter().flatten())
            .map(|r| match text(r, "ruleContent") {
                "" => owned(r, "toolName"),
                content => format!("{}({content})", text(r, "toolName")),
            })
            .collect();
        let label = if named.is_empty() {
            "Always allow".into()
        } else {
            format!("Always allow {}", named.join(", "))
        };
        options.push(option("always", label, Decision::AllowAlways));
    }
    if let Some(mode) = modes.first() {
        let id = text(mode, "mode");
        let label = MODES.iter().find(|(m, ..)| *m == id).map_or(id, |m| m.1);
        let label = format!("Allow, and switch to {label}");
        options.push(option("mode", label, Decision::AllowAlways));
    }
    options.push(option("deny", "Deny".into(), Decision::Deny));
    options
}

/// (mode switches, everything else)
fn suggestions(request: &Value) -> (Vec<Value>, Vec<Value>) {
    let all = request["permission_suggestions"].as_array().cloned();
    let is_mode = |s: &Value| s["type"] == "setMode";
    all.unwrap_or_default().into_iter().partition(is_mode)
}

/// Fold one finished task-tool call into the list; whether it changed.
fn apply_task(tasks: &mut Vec<(String, Todo)>, tool: &str, args: &Value, result: &Value) -> bool {
    let status = |v: &Value| v["status"].as_str().map(tools::todo_status);
    match tool {
        "TaskList" => {
            let Some(list) = result["tasks"].as_array() else {
                return false;
            };
            *tasks = list
                .iter()
                .map(|t| {
                    let todo = Todo {
                        text: owned(t, "subject"),
                        status: status(t).unwrap_or(tools::todo_status("")),
                    };
                    (owned(t, "id"), todo)
                })
                .collect();
            true
        }
        "TaskCreate" => {
            let Some(id) = result["task"]["id"].as_str() else {
                return false;
            };
            let todo = Todo {
                text: owned(args, "subject"),
                status: tools::todo_status(""),
            };
            tasks.push((id.to_owned(), todo));
            true
        }
        "TaskUpdate" if result["success"] != false => {
            let Some(at) = tasks.iter().position(|(id, _)| id == text(args, "taskId")) else {
                return false;
            };
            if args["status"] == "deleted" {
                tasks.remove(at);
                return true;
            }
            let task = &mut tasks[at].1;
            if let Some(subject) = args["subject"].as_str() {
                task.text = subject.to_owned();
            }
            task.status = status(args).unwrap_or(task.status);
            true
        }
        _ => false,
    }
}

impl Claude {
    fn control(&mut self, s: &Session, request: Value, what: Ours) {
        self.next += 1;
        let id = format!("ec-{}", self.next);
        s.write(&json!({"type": "control_request", "request_id": id, "request": request}));
        self.waiting.insert(id, what);
    }

    fn respond(s: &Session, id: &Value, response: Value) {
        s.write(&json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": id, "response": response},
        }));
    }

    fn say(s: &Session, prompt: &str) {
        s.write(&json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
            "parent_tool_use_id": null,
        }));
    }

    /// The catalog's name for the model the harness resolved.
    fn model_name(&self, resolved: &str) -> String {
        let named = self
            .models
            .iter()
            .find(|m| m["value"] != "default" && m["resolvedModel"] == resolved);
        named.map_or_else(|| resolved.to_owned(), |m| owned(m, "value"))
    }

    fn on_reply(&mut self, s: &mut Session, response: &mut Value) {
        let Some(what) = self.waiting.remove(text(response, "request_id")) else {
            return;
        };
        let failed = (response["subtype"] == "error").then(|| owned(response, "error"));
        let code = owned(response, "error_code");
        let body = response["response"].take();
        match (what, failed) {
            (Ours::Initialize, Some(why)) => s.fail(&why),
            (Ours::Initialize, None) => {
                self.models = body["models"].as_array().cloned().unwrap_or_default();
                s.catalog(catalog(&body));
                if let Some(mode) = body["current_permission_mode"].as_str() {
                    s.confirm(Setting::Mode, mode);
                }
                s.probed();
                self.read_settings(s);
            }
            // Ready only now: a change to a default needs to know it.
            (Ours::Settings, _) => {
                let mode = body["effective"]["permissions"]["defaultMode"].as_str();
                self.default_mode = mode.unwrap_or("default").to_owned();
                if let Some(model) = body["applied"]["model"].as_str() {
                    let named = s.cfg.model.clone();
                    s.confirm(
                        Setting::Model,
                        &named.unwrap_or_else(|| self.model_name(model)),
                    );
                }
                if let Some(effort) = body["applied"]["effort"].as_str() {
                    s.confirm(Setting::Effort, effort);
                }
                s.ready();
            }
            // Switching into bypass needs a process launched for it.
            (Ours::Set(Setting::Mode, _), Some(_)) if code == "bypass_not_launched" => s.relaunch(),
            (Ours::Set(setting, _), Some(why)) => s.refuse(setting, &why),
            (Ours::Set(Setting::Mode, to), None) => {
                s.confirm(Setting::Mode, to.as_deref().unwrap_or(&self.default_mode));
            }
            (Ours::Set(..), None) => self.read_settings(s),
            (Ours::Interrupt, _) => {}
        }
    }

    fn read_settings(&mut self, s: &Session) {
        self.control(s, json!({"subtype": "get_settings"}), Ours::Settings);
    }

    fn on_system(&mut self, s: &mut Session, msg: &Value) {
        match text(msg, "subtype") {
            "init" => {
                s.started(text(msg, "session_id"));
                if let Some(mode) = msg["permissionMode"].as_str() {
                    s.confirm(Setting::Mode, mode);
                }
            }
            "status" => {
                if let Some(mode) = msg["permissionMode"].as_str() {
                    s.confirm(Setting::Mode, mode);
                }
            }
            "compact_boundary" => {
                s.emit(HarnessEvent::Compacted);
                if let Some(left) = msg["compact_metadata"]["post_tokens"].as_u64() {
                    self.usage.context_used = Some(left);
                    s.emit(HarnessEvent::Usage(self.usage));
                }
            }
            "commands_changed" => s.catalog(Catalog {
                commands: commands(&msg["commands"]),
                ..Catalog::default()
            }),
            "api_retry" => {
                let wait = msg["retry_delay_ms"].as_f64().unwrap_or(0.0) / 1000.0;
                s.emit(HarnessEvent::Retrying(format!(
                    "Claude's API didn't answer. Retrying in {wait:.0} s (attempt {} of {}).",
                    count(msg, "attempt"),
                    count(msg, "max_retries"),
                )));
            }
            "informational" | "model_refusal_fallback" if msg["level"] != "info" => {
                let said = text(msg, "content");
                if !said.is_empty() {
                    s.emit(HarnessEvent::Notice(said.to_owned()));
                }
            }
            _ => {}
        }
    }

    /// Text as it is written. Subagents' own words stay with them.
    fn on_stream(&mut self, s: &mut Session, msg: &Value) {
        if !msg["parent_tool_use_id"].is_null() {
            return;
        }
        let event = &msg["event"];
        let block = || format!("{}:{}", self.streaming, count(event, "index"));
        match text(event, "type") {
            "message_start" => {
                s.wake();
                self.streaming = owned(&event["message"], "id");
                self.model = owned(&event["message"], "model");
            }
            "content_block_start" if event["content_block"]["type"] == "tool_use" => {
                let call = &event["content_block"];
                self.on_tool_call(s, call, None, None);
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                let (block, said, thought) =
                    (block(), owned(delta, "text"), owned(delta, "thinking"));
                if said.is_empty() && thought.is_empty() {
                    return;
                }
                self.streamed.insert(self.streaming.clone());
                s.emit(if thought.is_empty() {
                    HarnessEvent::Text { block, text: said }
                } else {
                    HarnessEvent::Reasoning {
                        block,
                        text: thought,
                    }
                });
            }
            "message_delta" => {
                let u = &event["usage"];
                self.usage.context_used = Some(
                    count(u, "input_tokens")
                        + count(u, "cache_read_input_tokens")
                        + count(u, "cache_creation_input_tokens")
                        + count(u, "output_tokens"),
                );
                s.emit(HarnessEvent::Usage(self.usage));
            }
            _ => {}
        }
    }

    fn on_tool_call(
        &mut self,
        s: &mut Session,
        call: &Value,
        args: Option<&Value>,
        parent: Option<&str>,
    ) {
        let name = text(call, "name");
        let id = owned(call, "id");
        if TODO_TOOLS.contains(&name) {
            if let (Some(args), None) = (args, parent) {
                if name == "TodoWrite" {
                    s.emit(HarnessEvent::Todos(tools::todos(
                        &args["todos"],
                        &["content"],
                    )));
                }
                self.todo_calls.insert(id, (name.to_owned(), args.clone()));
            }
            return;
        }
        s.tool(ToolUpdate {
            id,
            name: Some(name.to_owned()),
            kind: Some(kind_of(name)),
            input: args.and_then(|args| input_of(name, args)),
            status: Some(ToolStatus::Running),
            output: None,
            parent: parent.map(str::to_owned),
        });
    }

    fn on_assistant(&mut self, s: &mut Session, msg: &Value) {
        let parent = msg["parent_tool_use_id"].as_str();
        let message = &msg["message"];
        // An API error comes again as the turn's outcome.
        let repeated = parent.is_some()
            || msg["is_api_error_message"] == true
            || self.streamed.contains(text(message, "id"));
        for (n, part) in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let block = format!("{}:{n}", text(msg, "uuid"));
            match text(part, "type") {
                "tool_use" => self.on_tool_call(s, part, Some(&part["input"]), parent),
                "text" if !repeated && !text(part, "text").is_empty() => {
                    s.emit(HarnessEvent::Text {
                        block,
                        text: owned(part, "text"),
                    });
                }
                "thinking" if !repeated && !text(part, "thinking").is_empty() => {
                    s.emit(HarnessEvent::Reasoning {
                        block,
                        text: owned(part, "thinking"),
                    });
                }
                _ => {}
            }
        }
    }

    fn on_user(&mut self, s: &mut Session, msg: &Value) {
        for part in msg["message"]["content"].as_array().into_iter().flatten() {
            if part["type"] != "tool_result" {
                continue;
            }
            let id = text(part, "tool_use_id");
            if let Some((tool, args)) = self.todo_calls.remove(id) {
                if apply_task(&mut self.tasks, &tool, &args, &msg["tool_use_result"]) {
                    let todos = self.tasks.iter().map(|(_, t)| t.clone()).collect();
                    s.emit(HarnessEvent::Todos(todos));
                }
                continue;
            }
            let failed = part["is_error"] == true;
            s.tool(ToolUpdate {
                id: id.to_owned(),
                status: Some(if failed {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Done
                }),
                output: Some(ToolOutput::Replace(content_text(&part["content"]))),
                ..ToolUpdate::default()
            });
        }
        // What a slash command run by the harness itself printed.
        let printed = msg["message"]["content"]
            .as_str()
            .and_then(|c| c.strip_prefix("<local-command-stdout>"))
            .and_then(|c| c.strip_suffix("</local-command-stdout>"));
        let quiet = ["model", "compact"].contains(&text(&msg["local_command_run"], "command"));
        if let Some(printed) = printed.filter(|p| !quiet && !p.trim().is_empty()) {
            s.emit(HarnessEvent::Text {
                block: owned(msg, "uuid"),
                text: crate::process::strip_ansi(printed),
            });
        }
    }

    fn on_result(&mut self, s: &mut Session, result: &Value) {
        if let Some(models) = result["modelUsage"].as_object().filter(|m| !m.is_empty()) {
            let sum = |key| models.values().map(|m| count(m, key)).sum();
            self.usage.input_tokens = sum("inputTokens");
            self.usage.output_tokens = sum("outputTokens");
            self.usage.cache_read_tokens = sum("cacheReadInputTokens");
            self.usage.cache_write_tokens = sum("cacheCreationInputTokens");
            self.usage.cost_usd = result["total_cost_usd"].as_f64();
            let window = models.get(&self.model).map(|m| count(m, "contextWindow"));
            self.usage.context_window = window.or(self.usage.context_window);
            s.emit(HarnessEvent::Usage(self.usage));
        }
        // A session that never got anywhere has nothing to resume: start over.
        if result["startup_failure_reason"] == "resume_target_not_found"
            && !matches!(s.cfg.origin, Origin::Resume(_))
        {
            s.native = None;
        }
        self.streamed.clear();
        let outcome = match outcome(result) {
            TurnOutcome::Failed(why) => TurnOutcome::Failed(s.explain(&why)),
            other => other,
        };
        s.end_turn(outcome);
    }

    fn on_request(&mut self, s: &mut Session, msg: &Value) {
        let request = &msg["request"];
        let id = owned(msg, "request_id");
        let (tool, args) = (text(request, "tool_name"), &request["input"]);
        if request["subtype"] != "can_use_tool" {
            let error = format!("everycode doesn't support {}", text(request, "subtype"));
            s.write(&json!({
                "type": "control_response",
                "response": {"subtype": "error", "request_id": id, "error": error},
            }));
            return;
        }
        if tool == "AskUserQuestion" {
            let event = HarnessEvent::QuestionRequest {
                id: id.clone(),
                questions: questions(args),
            };
            return s.ask(id, msg.clone(), event);
        }
        let kind = kind_of(tool);
        let input = input_of(tool, args);
        let title = match tool {
            "ExitPlanMode" => "Go ahead with this plan".into(),
            _ => tools::title(kind, tool, input.as_ref()),
        };
        let reason = crate::process::strip_ansi(text(request, "decision_reason"));
        let approval = Approval {
            id: id.clone(),
            tool_id: request["tool_use_id"].as_str().map(str::to_owned),
            title,
            input,
            reason: Some(reason).filter(|r| !r.is_empty()),
            options: approval_options(request),
        };
        s.ask(id, msg.clone(), HarnessEvent::ApprovalRequest(approval));
    }

    fn deny(s: &mut Session, ask: &Value, why: &str) {
        s.refuse_tool(text(&ask["request"], "tool_use_id"));
        let response = json!({"behavior": "deny", "message": why});
        Self::respond(s, &ask["request_id"], response);
    }
}

impl Protocol for Claude {
    /// Marks of a Claude Code session everycode itself was started from.
    const DROP_ENV: &'static [&'static str] = &[
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_CHILD_SESSION",
        "CLAUDE_CODE_SESSION_ATTENDED",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "CLAUDE_CODE_CHILD_NOTES_DIR",
        "CLAUDE_EFFORT",
        "CLAUDE_PID",
    ];

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            model: true,
            effort: true,
            mode: true,
            compact: true,
            fork: true,
            rollback: false,
            steer: true,
        }
    }

    fn args(&self, cfg: &SessionConfig, origin: Option<&Origin>) -> Vec<String> {
        let mut args: Vec<String> = FLAGS.iter().map(|f| (*f).to_owned()).collect();
        for (flag, value) in [
            ("--model", &cfg.model),
            ("--effort", &cfg.effort),
            ("--permission-mode", &cfg.mode),
        ] {
            if let Some(value) = value {
                args.extend([flag.to_owned(), value.clone()]);
            }
        }
        match origin {
            None | Some(Origin::New) => {}
            Some(Origin::Resume(id)) => args.extend(["--resume".into(), id.0.clone()]),
            Some(Origin::Fork(id)) => {
                args.extend(["--resume".into(), id.0.clone(), "--fork-session".into()]);
            }
        }
        args
    }

    fn greet(&mut self, s: &mut Session) {
        // Usage totals and tasks belong to the session, not the process.
        *self = Self {
            next: self.next,
            usage: self.usage,
            tasks: std::mem::take(&mut self.tasks),
            ..Self::default()
        };
        self.control(s, json!({"subtype": "initialize"}), Ours::Initialize);
    }

    fn message(&mut self, s: &mut Session, mut msg: Value) {
        match text(&msg, "type") {
            "stream_event" => self.on_stream(s, &msg),
            "assistant" => self.on_assistant(s, &msg),
            "user" => self.on_user(s, &msg),
            "system" => self.on_system(s, &msg),
            "result" => self.on_result(s, &msg),
            "control_request" => self.on_request(s, &msg),
            "control_response" => self.on_reply(s, &mut msg["response"]),
            "control_cancel_request" => s.close(text(&msg, "request_id")),
            "rate_limit_event" => {
                let windows = windows(&msg["rate_limit_info"]);
                if !windows.is_empty() {
                    s.emit(HarnessEvent::RateLimits(windows));
                }
            }
            _ => {}
        }
    }

    fn submit(&mut self, s: &mut Session, input: Input) {
        match input {
            Input::Prompt(text) => Self::say(s, &text),
            Input::Compact => Self::say(s, "/compact"),
        }
    }

    /// Claude reads it at its next step, or as its own turn right after.
    fn steer(&mut self, s: &mut Session, text: &str) {
        Self::say(s, text);
    }

    fn interrupt(&mut self, s: &mut Session) {
        self.control(s, json!({"subtype": "interrupt"}), Ours::Interrupt);
    }

    fn apply(&mut self, s: &mut Session, setting: Setting, to: Option<&str>) {
        let request = match setting {
            Setting::Model => json!({"subtype": "set_model", "model": to}),
            Setting::Effort => {
                json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": to}})
            }
            Setting::Mode => {
                let mode = to.unwrap_or(&self.default_mode);
                json!({"subtype": "set_permission_mode", "mode": mode})
            }
        };
        self.control(s, request, Ours::Set(setting, to.map(str::to_owned)));
    }

    fn approve(&mut self, s: &mut Session, ask: Value, option: &str) {
        let request = &ask["request"];
        let (modes, rules) = suggestions(request);
        let remember = match option {
            "allow" => Vec::new(),
            "always" => rules,
            "mode" => modes,
            _ => return Self::deny(s, &ask, "The user refused this."),
        };
        let mut response = json!({"behavior": "allow", "updatedInput": request["input"]});
        if !remember.is_empty() {
            response["updatedPermissions"] = remember.into();
        }
        Self::respond(s, &ask["request_id"], response);
    }

    fn answer(&mut self, s: &mut Session, ask: Value, answers: Option<&[Answer]>) {
        let Some(answers) = answers else {
            return Self::deny(s, &ask, "The user didn't want to answer.");
        };
        let mut input = ask["request"]["input"].clone();
        let by_question: Map<_, _> = questions(&input)
            .into_iter()
            .zip(answers)
            .map(|(q, a)| (q.question, tools::chosen(a).join(", ").into()))
            .collect();
        input["answers"] = by_question.into();
        let response = json!({"behavior": "allow", "updatedInput": input});
        Self::respond(s, &ask["request_id"], response);
    }
}
