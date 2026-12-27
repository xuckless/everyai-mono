//! Codex over `codex app-server` (JSON-RPC on stdio), written against the
//! schema codex-cli 0.174.0 generates, experimental API included.
//!
//! Every thread starts with the user's own configuration and is then moved to
//! what was asked for with `thread/settings/update`; that call also makes
//! changes live and its notification confirms them.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::rpc::{Incoming, Rpc, id_text, notify, reject, reply};
use crate::session::{Adapter, Input, Protocol, Session, Setting};
use crate::tools::{self, content_text, owned, text};
use crate::{
    Answer, Approval, ApprovalOption, Capabilities, Catalog, Choice, Decision, FileChange,
    HarnessEvent, HarnessId, ModelInfo, Origin, Question, RateWindow, SessionConfig, ToolInput,
    ToolKind, ToolOutput, ToolStatus, ToolUpdate, TurnOutcome, Usage,
};

pub type CodexAdapter = Adapter<Codex>;

impl CodexAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self::with(
            HarnessId::Codex,
            binary.unwrap_or("codex"),
            Codex::default(),
        )
    }
}

/// A mode is a preset over Codex's separate switches, as in its own
/// `/permissions` menu. To add one, add a row.
struct Preset {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    approval: &'static str,
    reviewer: &'static str,
    /// A built-in permission profile.
    permissions: &'static str,
    collaboration: &'static str,
}

const PRESETS: &[Preset] = &[
    Preset {
        id: "read-only",
        label: "Read only",
        description: "Read files; ask before edits, commands that write, or the internet",
        approval: "on-request",
        reviewer: "user",
        permissions: ":read-only",
        collaboration: "default",
    },
    Preset {
        id: "auto",
        label: "Default",
        description: "Edit and run commands in the workspace; ask to go beyond it",
        approval: "on-request",
        reviewer: "user",
        permissions: ":workspace",
        collaboration: "default",
    },
    Preset {
        id: "auto-review",
        label: "Auto-review",
        description: "Like Default, but a reviewer agent answers the requests",
        approval: "on-request",
        reviewer: "auto_review",
        permissions: ":workspace",
        collaboration: "default",
    },
    Preset {
        id: "plan",
        label: "Plan",
        description: "Explore and plan without changing anything",
        approval: "on-request",
        reviewer: "user",
        permissions: ":read-only",
        collaboration: "plan",
    },
    Preset {
        id: "full-access",
        label: "Full access",
        description: "Edit anything and use the internet without asking",
        approval: "never",
        reviewer: "user",
        permissions: ":danger-full-access",
        collaboration: "default",
    },
];

/// Sandbox names as the config, the policy and the profiles spell them.
const SANDBOXES: &[(&str, &str, &str)] = &[
    ("read-only", "readOnly", ":read-only"),
    ("workspace-write", "workspaceWrite", ":workspace"),
    (
        "danger-full-access",
        "dangerFullAccess",
        ":danger-full-access",
    ),
];

/// What a call of ours was for.
enum Ours {
    Initialize,
    Account,
    Config,
    Models,
    Skills,
    Limits,
    /// thread/start, resume or fork.
    Thread,
    /// The settings a session starts with.
    Opening,
    Set(Setting),
    Turn,
    Steer(String),
    /// Which turns there are, to rewind this many.
    Turns(u32),
    Revert(u32),
    /// Nothing depends on the answer.
    Other,
}

/// The handshake asks several things at once and is done when all are in.
#[derive(Default)]
struct Opening {
    models: Option<Vec<Value>>,
    config: Option<Value>,
    skills: Option<Vec<Value>>,
}

#[derive(Default)]
pub struct Codex {
    rpc: Rpc<Ours>,
    opening: Opening,
    thread: String,
    turn: String,
    /// The thread's own model, which switching to plan mode must repeat.
    model: String,
    effort: Option<String>,
    /// Subagent threads, by the tool call that shows them.
    children: HashMap<String, String>,
    /// Changes of the edits in flight, for their approvals.
    edits: HashMap<String, ToolInput>,
    /// Messages and thoughts already written out piece by piece.
    streamed: std::collections::HashSet<String>,
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

/// `/usr/bin/zsh -lc 'touch c.txt'` is the user's `touch c.txt`.
fn unwrap_shell(command: &str) -> String {
    let script = command
        .split_once(" -lc ")
        .or_else(|| command.split_once(" -c "))
        .filter(|(shell, _)| !shell.contains(' ') && shell.ends_with("sh"))
        .map(|(_, script)| script);
    let Some(script) = script else {
        return command.to_owned();
    };
    let bare = script.strip_prefix('\'').and_then(|s| s.strip_suffix('\''));
    match bare.map(|b| b.replace("'\\''", "'").replace("'\"'\"'", "'")) {
        Some(bare) => bare,
        None => script
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .map_or(script, |b| b)
            .replace("\\\"", "\""),
    }
}

fn file_changes(changes: &[Value]) -> ToolInput {
    let change = |c: &Value| {
        let (path, diff) = (owned(c, "path"), owned(c, "diff"));
        // New and deleted files come as their content, not as a diff.
        match text(&c["kind"], "type") {
            "add" => FileChange::Replace {
                path,
                old: String::new(),
                new: diff,
            },
            "delete" => FileChange::Replace {
                path,
                old: diff,
                new: String::new(),
            },
            _ => FileChange::Patch {
                path: c["kind"]["move_path"].as_str().map_or(path, str::to_owned),
                diff,
            },
        }
    };
    ToolInput::Changes(changes.iter().map(change).collect())
}

fn status_of(status: &str) -> ToolStatus {
    match status {
        "completed" => ToolStatus::Done,
        "failed" => ToolStatus::Failed,
        "declined" | "interrupted" => ToolStatus::Cancelled,
        _ => ToolStatus::Running,
    }
}

/// A thread item as a tool call, if it is one.
fn tool_of(item: &Value) -> Option<ToolUpdate> {
    let output = |text: String| (!text.is_empty()).then_some(ToolOutput::Replace(text));
    let named = |name: String, kind, input: String, out: Option<ToolOutput>| ToolUpdate {
        id: owned(item, "id"),
        name: Some(name),
        kind: Some(kind),
        input: Some(ToolInput::Text(input)).filter(|i| *i != ToolInput::Text(String::new())),
        status: Some(status_of(text(item, "status"))),
        output: out,
        parent: None,
    };
    let args = || match &item["arguments"] {
        Value::Null => String::new(),
        args => args.to_string(),
    };
    Some(match text(item, "type") {
        "commandExecution" => ToolUpdate {
            input: Some(ToolInput::Command(unwrap_shell(text(item, "command")))),
            ..named(
                "shell".into(),
                ToolKind::Shell,
                String::new(),
                item["aggregatedOutput"]
                    .as_str()
                    .and_then(|o| output(o.into())),
            )
        },
        "fileChange" => ToolUpdate {
            input: Some(file_changes(list(item, "changes"))),
            ..named("apply_patch".into(), ToolKind::Edit, String::new(), None)
        },
        "mcpToolCall" => {
            let said = match item["error"]["message"].as_str() {
                Some(error) => error.to_owned(),
                None => content_text(&item["result"]["content"]),
            };
            named(
                format!("mcp__{}__{}", text(item, "server"), text(item, "tool")),
                ToolKind::Other,
                args(),
                output(said),
            )
        }
        "dynamicToolCall" => named(owned(item, "tool"), ToolKind::Other, args(), None),
        "webSearch" => {
            let action = &item["action"];
            let what = [
                text(item, "query"),
                text(action, "query"),
                text(action, "url"),
            ];
            let what = what.into_iter().find(|w| !w.is_empty()).unwrap_or_default();
            named("web_search".into(), ToolKind::Web, what.into(), None)
        }
        "imageView" => ToolUpdate {
            input: Some(ToolInput::Path(owned(item, "path"))),
            ..named("view_image".into(), ToolKind::Read, String::new(), None)
        },
        "imageGeneration" => named(
            "image_generation".into(),
            ToolKind::Other,
            String::new(),
            None,
        ),
        "collabAgentToolCall" => named(
            owned(item, "tool"),
            ToolKind::Agent,
            owned(item, "prompt"),
            None,
        ),
        _ => return None,
    })
}

fn usage(u: &Value) -> Usage {
    let total = |key: &str| u["total"][key].as_u64().unwrap_or(0);
    let (read, write) = (total("cachedInputTokens"), total("cacheWriteInputTokens"));
    Usage {
        // Codex counts cached tokens as input too.
        input_tokens: total("inputTokens").saturating_sub(read + write),
        output_tokens: total("outputTokens"),
        cache_read_tokens: read,
        cache_write_tokens: write,
        cost_usd: None,
        context_window: u["modelContextWindow"].as_u64(),
        context_used: u["last"]["totalTokens"].as_u64(),
    }
}

fn windows(limits: &Value) -> Vec<RateWindow> {
    ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let w = &limits[key];
            let minutes = w["windowDurationMins"].as_u64();
            Some(RateWindow {
                label: match minutes {
                    Some(m) if m >= 1440 => format!("{} d", m / 1440),
                    Some(m) => format!("{} h", m.div_ceil(60)),
                    None => (*key).into(),
                },
                used_percent: w["usedPercent"].as_f64()?,
                resets_at: w["resetsAt"].as_u64(),
            })
        })
        .collect()
}

fn models(list: &[Value]) -> Vec<ModelInfo> {
    list.iter()
        .map(|m| ModelInfo {
            id: owned(m, "model"),
            label: owned(m, "displayName"),
            description: owned(m, "description"),
            efforts: self::list(m, "supportedReasoningEfforts")
                .iter()
                .map(|e| owned(e, "reasoningEffort"))
                .collect(),
        })
        .collect()
}

/// The preset these settings amount to, if any.
fn mode_of(settings: &Value) -> Option<&'static str> {
    let profile = settings["activePermissionProfile"]["id"]
        .as_str()
        .or_else(|| {
            let policy = ["sandboxPolicy", "sandbox"]
                .iter()
                .find_map(|key| settings[key]["type"].as_str())?;
            let known = SANDBOXES.iter().find(|(_, name, _)| *name == policy)?;
            Some(known.2)
        })?;
    let collaboration = settings["collaborationMode"]["mode"]
        .as_str()
        .unwrap_or("default");
    PRESETS
        .iter()
        .find(|p| {
            p.permissions == profile
                && p.collaboration == collaboration
                && settings["approvalPolicy"] == p.approval
                && settings["approvalsReviewer"].as_str().unwrap_or("user") == p.reviewer
        })
        .map(|p| p.id)
}

fn failure(s: &Session, error: &Value) -> TurnOutcome {
    let said = owned(error, "message");
    let detail = text(error, "additionalDetails");
    let whole = if detail.is_empty() || said.contains(detail) {
        said
    } else {
        format!("{said}: {detail}")
    };
    TurnOutcome::Failed(match whole.as_str() {
        "" => "Codex stopped without saying why.".into(),
        whole => s.explain(whole),
    })
}

/// Options for a decision Codex accepts; the option's id is the decision.
fn decision_option(decision: &Value) -> Option<ApprovalOption> {
    let (label, kind) = if let Some(plain) = decision.as_str() {
        match plain {
            "accept" => ("Allow".into(), Decision::Allow),
            "acceptForSession" => ("Allow for this session".into(), Decision::AllowAlways),
            "decline" => ("Deny".into(), Decision::Deny),
            _ => return None,
        }
    } else if let Some(rule) =
        decision["acceptWithExecpolicyAmendment"]["execpolicy_amendment"].as_array()
    {
        let words: Vec<_> = rule.iter().filter_map(Value::as_str).collect();
        let label = format!("Always allow `{}`", words.join(" "));
        (label, Decision::AllowAlways)
    } else {
        let rule = &decision["applyNetworkPolicyAmendment"]["network_policy_amendment"];
        let host = rule["host"].as_str()?;
        match text(rule, "action") {
            "allow" => (format!("Always allow {host}"), Decision::AllowAlways),
            _ => (format!("Always block {host}"), Decision::Deny),
        }
    };
    Some(ApprovalOption {
        id: decision.to_string(),
        label,
        decision: kind,
    })
}

fn options(rows: &[(&str, &str, Decision)]) -> Vec<ApprovalOption> {
    rows.iter()
        .map(|(id, label, decision)| ApprovalOption {
            id: (*id).into(),
            label: (*label).into(),
            decision: *decision,
        })
        .collect()
}

/// An MCP server's form as questions, one per field.
fn form_questions(params: &Value) -> Vec<Question> {
    let fields = params["requestedSchema"]["properties"].as_object();
    fields
        .into_iter()
        .flatten()
        .map(|(name, field)| {
            let choice = |label: &str| Choice {
                id: label.into(),
                label: label.into(),
                description: String::new(),
            };
            let options = match text(field, "type") {
                "boolean" => vec![choice("Yes"), choice("No")],
                "array" => enum_of(&field["items"]).into_iter().map(choice).collect(),
                _ => enum_of(field).into_iter().map(choice).collect(),
            };
            Question {
                id: name.clone(),
                header: field["title"].as_str().unwrap_or(name).to_owned(),
                question: field["description"]
                    .as_str()
                    .unwrap_or_else(|| text(params, "message"))
                    .to_owned(),
                options,
                multi_select: field["type"] == "array",
            }
        })
        .collect()
}

fn enum_of(field: &Value) -> Vec<&str> {
    let titled = ["oneOf", "anyOf"]
        .iter()
        .flat_map(|key| list(field, key))
        .filter_map(|o| o["const"].as_str());
    let plain = list(field, "enum").iter().filter_map(Value::as_str);
    plain.chain(titled).collect()
}

fn form_answer(field: &Value, chosen: Vec<String>) -> Value {
    let first = chosen.first().cloned().unwrap_or_default();
    match text(field, "type") {
        "boolean" => (first == "Yes").into(),
        "array" => chosen.into(),
        "integer" => first.parse::<i64>().map_or(first.into(), Value::from),
        "number" => first.parse::<f64>().map_or(first.into(), Value::from),
        _ => first.into(),
    }
}

impl Codex {
    #[cfg(test)]
    pub fn mid_turn(thread: &str) -> Self {
        Self {
            thread: thread.to_owned(),
            ..Self::default()
        }
    }

    fn call(&mut self, s: &Session, method: &str, params: Value, what: Ours) {
        self.rpc.call(s, method, params, what);
    }

    /// One setting as fields of `thread/settings/update`. `None` finds the
    /// value the user's configuration gives it.
    fn change(&self, setting: Setting, to: Option<&str>, cwd: &str) -> Value {
        let config = self.opening.config.as_ref().unwrap_or(&Value::Null);
        let models = self.opening.models.as_deref().unwrap_or_default();
        match setting {
            Setting::Model => {
                let fallback = models.iter().find(|m| m["isDefault"] == true);
                let default = config["model"]
                    .as_str()
                    .or_else(|| fallback?["model"].as_str());
                json!({"model": to.or(default)})
            }
            Setting::Effort => {
                let model = models.iter().find(|m| m["model"] == self.model.as_str());
                let default = config["model_reasoning_effort"]
                    .as_str()
                    .or_else(|| model?["defaultReasoningEffort"].as_str());
                json!({"effort": to.or(default)})
            }
            Setting::Mode => {
                let preset = PRESETS.iter().find(|p| Some(p.id) == to);
                let (approval, reviewer, permissions, collaboration) = match preset {
                    Some(p) => (
                        p.approval.into(),
                        p.reviewer,
                        p.permissions,
                        p.collaboration,
                    ),
                    None => {
                        let approval = Some(&config["approval_policy"]).filter(|a| !a.is_null());
                        (
                            approval.cloned().unwrap_or_else(|| "on-request".into()),
                            config["approvals_reviewer"].as_str().unwrap_or("user"),
                            default_permissions(config, cwd),
                            "default",
                        )
                    }
                };
                json!({
                    "approvalPolicy": approval,
                    "approvalsReviewer": reviewer,
                    "permissions": permissions,
                    "collaborationMode": {
                        "mode": collaboration,
                        "settings": {
                            "model": self.model,
                            "reasoning_effort": self.effort,
                            "developer_instructions": null,
                        },
                    },
                })
            }
        }
    }

    fn update(&mut self, s: &Session, mut change: Value, what: Ours) {
        change["threadId"] = self.thread.clone().into();
        self.call(s, "thread/settings/update", change, what);
    }

    /// Each answer to the opening questions; the last one opens the thread.
    fn opened(&mut self, s: &mut Session) {
        let Opening {
            models: Some(all),
            config: Some(_),
            skills: Some(skills),
        } = &self.opening
        else {
            return;
        };
        let models = models(all);
        let mut efforts: Vec<String> = Vec::new();
        for effort in models.iter().flat_map(|m| &m.efforts) {
            if !efforts.contains(effort) {
                efforts.push(effort.clone());
            }
        }
        s.catalog(Catalog {
            models,
            modes: PRESETS
                .iter()
                .map(|p| Choice {
                    id: p.id.into(),
                    label: p.label.into(),
                    description: p.description.into(),
                })
                .collect(),
            efforts,
            commands: skills
                .iter()
                .map(|skill| Choice {
                    id: owned(skill, "name"),
                    label: owned(skill, "name"),
                    description: owned(skill, "description"),
                })
                .collect(),
        });
        s.probed();
        if s.probing() {
            return;
        }
        let cwd = s.cwd();
        let (method, params) = match s.origin() {
            Origin::New => ("thread/start", json!({"cwd": cwd})),
            Origin::Resume(id) => {
                let params = json!({"threadId": id.0, "cwd": cwd, "excludeTurns": true});
                ("thread/resume", params)
            }
            Origin::Fork(id) => {
                let params = json!({"threadId": id.0, "cwd": cwd, "excludeTurns": true});
                ("thread/fork", params)
            }
        };
        self.call(s, method, params, Ours::Thread);
    }

    fn learn(&mut self, s: &mut Session, settings: &Value) {
        if let Some(model) = settings["model"].as_str() {
            self.model = model.to_owned();
            s.confirm(Setting::Model, model);
        }
        let effort = ["effort", "reasoningEffort"]
            .iter()
            .find_map(|key| settings[key].as_str());
        if let Some(effort) = effort {
            self.effort = Some(effort.to_owned());
            s.confirm(Setting::Effort, effort);
        }
        if let Some(mode) = mode_of(settings) {
            s.confirm(Setting::Mode, mode);
        }
    }

    fn on_reply(
        &mut self,
        s: &mut Session,
        what: Ours,
        result: Result<Value, crate::rpc::RpcError>,
    ) {
        let result = match (result, what) {
            (Ok(result), what) => (result, what),
            (Err(e), Ours::Set(setting)) => return s.refuse(setting, &e.message),
            (Err(e), Ours::Turn) => {
                let why = s.explain(&e.message);
                return s.end_turn(TurnOutcome::Failed(why));
            }
            // The turn ended first: the message gets its own.
            (Err(_), Ours::Steer(text)) => return s.requeue(text),
            (Err(e), Ours::Turns(_) | Ours::Revert(_)) => {
                s.emit(HarnessEvent::Notice(format!(
                    "Couldn't rewind: {}",
                    e.message
                )));
                return s.ready();
            }
            (Err(e), Ours::Opening) => {
                s.emit(HarnessEvent::Notice(format!(
                    "Couldn't apply the settings: {}",
                    e.message
                )));
                return s.ready();
            }
            (Err(_), Ours::Other | Ours::Limits) => return,
            // Optional: without skills there are just no commands.
            (Err(_), Ours::Skills) => (json!({}), Ours::Skills),
            (Err(_), Ours::Config) => (json!({}), Ours::Config),
            (Err(e), _) => return s.fail(&e.message),
        };
        match result {
            (_, Ours::Initialize) => {
                notify(s, "initialized", json!({}));
                let cwd = s.cwd();
                for (method, params, what) in [
                    ("account/read", json!({}), Ours::Account),
                    ("config/read", json!({"cwd": cwd}), Ours::Config),
                    ("model/list", json!({"limit": 100}), Ours::Models),
                    ("skills/list", json!({"cwds": [cwd]}), Ours::Skills),
                    ("account/rateLimits/read", Value::Null, Ours::Limits),
                ] {
                    self.call(s, method, params, what);
                }
            }
            (r, Ours::Account) => {
                if r["account"].is_null() && r["requiresOpenaiAuth"] == true {
                    s.fail("Not signed in");
                }
            }
            (mut r, Ours::Config) => {
                self.opening.config = Some(r["config"].take());
                self.opened(s);
            }
            (r, Ours::Models) => {
                self.opening.models = Some(list(&r, "data").to_vec());
                self.opened(s);
            }
            (r, Ours::Skills) => {
                let all = list(&r, "data").iter().flat_map(|d| list(d, "skills"));
                self.opening.skills =
                    Some(all.filter(|k| k["enabled"] != false).cloned().collect());
                self.opened(s);
            }
            (r, Ours::Limits) => self.on_limits(s, &r["rateLimits"]),
            (r, Ours::Thread) => {
                self.thread = owned(&r["thread"], "id");
                s.started(&self.thread);
                self.learn(s, &r);
                let cwd = s.cwd();
                let mut opening = serde_json::Map::new();
                for setting in Setting::ALL {
                    if let Some(to) = setting.of(&s.cfg)
                        && let Value::Object(change) = self.change(setting, Some(to), &cwd)
                    {
                        if setting == Setting::Model {
                            self.model = to.to_owned();
                        } else if setting == Setting::Effort {
                            self.effort = Some(to.to_owned());
                        }
                        opening.extend(change);
                    }
                }
                if opening.is_empty() {
                    s.ready();
                } else {
                    self.update(s, opening.into(), Ours::Opening);
                }
            }
            (_, Ours::Opening) => s.ready(),
            (r, Ours::Turn) => self.on_turn_id(s, &r["turn"]),
            (r, Ours::Turns(wanted)) => {
                let turns = list(&r, "data");
                let Some(first) = turns.last() else {
                    s.emit(HarnessEvent::Notice("There are no turns to rewind.".into()));
                    return s.ready();
                };
                let going = wanted.min(turns.len() as u32);
                let params = json!({"threadId": self.thread, "beforeTurnId": first["id"]});
                self.call(s, "thread/revert", params, Ours::Revert(going));
            }
            (_, Ours::Revert(turns)) => {
                s.emit(HarnessEvent::Rewound { turns });
                s.ready();
            }
            (_, Ours::Set(_) | Ours::Steer(_) | Ours::Other) => {}
        }
    }

    /// The running turn's id, which stopping it needs.
    fn on_turn_id(&mut self, s: &Session, turn: &Value) {
        let id = text(turn, "id");
        if id.is_empty() || self.turn == id {
            return;
        }
        self.turn = id.to_owned();
        if s.stopping() {
            self.stop_turn(s);
        }
    }

    fn stop_turn(&mut self, s: &Session) {
        let params = json!({"threadId": self.thread, "turnId": self.turn});
        self.call(s, "turn/interrupt", params, Ours::Other);
    }

    fn on_limits(&self, s: &mut Session, limits: &Value) {
        let windows = windows(limits);
        if !windows.is_empty() {
            s.emit(HarnessEvent::RateLimits(windows));
        }
    }

    fn on_note(&mut self, s: &mut Session, method: &str, p: &Value) {
        let thread = text(p, "threadId");
        let ours = thread.is_empty() || thread == self.thread;
        let parent = self.children.get(thread).cloned();
        match method {
            "item/started" | "item/completed" if ours || parent.is_some() => {
                self.on_item(s, &p["item"], method == "item/completed", parent);
            }
            "item/commandExecution/outputDelta" if ours || parent.is_some() => s.tool(ToolUpdate {
                id: owned(p, "itemId"),
                output: Some(ToolOutput::Append(owned(p, "delta"))),
                ..ToolUpdate::default()
            }),
            "serverRequest/resolved" => s.close(&id_text(&p["requestId"])),
            // The rest is about the conversation itself, not a subagent's.
            _ if !ours => {}
            "turn/started" => {
                s.wake();
                self.on_turn_id(s, &p["turn"]);
            }
            "turn/completed" => {
                self.turn.clear();
                self.edits.clear();
                self.streamed.clear();
                let turn = &p["turn"];
                s.end_turn(match text(turn, "status") {
                    "completed" => TurnOutcome::Completed,
                    "interrupted" => TurnOutcome::Interrupted,
                    _ => failure(s, &turn["error"]),
                });
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                let block = owned(p, "itemId");
                self.streamed.insert(block.clone());
                s.emit(HarnessEvent::Text {
                    block,
                    text: owned(p, "delta"),
                });
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let id = text(p, "itemId");
                self.streamed.insert(id.to_owned());
                let part = p["summaryIndex"].as_u64().or(p["contentIndex"].as_u64());
                s.emit(HarnessEvent::Reasoning {
                    block: format!("{id}:{}", part.unwrap_or(0)),
                    text: owned(p, "delta"),
                });
            }
            "turn/plan/updated" => {
                s.emit(HarnessEvent::Todos(tools::todos(&p["plan"], &["step"])));
            }
            "thread/tokenUsage/updated" => s.emit(HarnessEvent::Usage(usage(&p["tokenUsage"]))),
            "account/rateLimits/updated" => self.on_limits(s, &p["rateLimits"]),
            "thread/settings/updated" => self.learn(s, &p["threadSettings"]),
            "error" if p["willRetry"] == true => {
                s.emit(HarnessEvent::Retrying(owned(&p["error"], "message")));
            }
            "model/rerouted" => s.emit(HarnessEvent::Notice(format!(
                "Codex moved this turn from {} to {}.",
                text(p, "fromModel"),
                text(p, "toModel")
            ))),
            "warning" | "guardianWarning" => {
                s.emit(HarnessEvent::Notice(owned(p, "message")));
            }
            "configWarning" => s.emit(HarnessEvent::Notice(owned(p, "summary"))),
            "mcpServer/startupStatus/updated" if p["status"] == "failed" => {
                s.emit(HarnessEvent::Notice(format!(
                    "The MCP server {} didn't start: {}",
                    text(p, "name"),
                    text(p, "error")
                )));
            }
            _ => {}
        }
    }

    fn on_item(&mut self, s: &mut Session, item: &Value, done: bool, parent: Option<String>) {
        let id = text(item, "id");
        if let Some(mut update) = tool_of(item) {
            // Some items have no status of their own.
            if done && update.status == Some(ToolStatus::Running) {
                update.status = Some(ToolStatus::Done);
            }
            for child in list(item, "receiverThreadIds")
                .iter()
                .filter_map(Value::as_str)
            {
                self.children
                    .entry(child.into())
                    .or_insert_with(|| id.into());
            }
            if let (Some(ToolKind::Edit), Some(input)) = (update.kind, &update.input) {
                self.edits.insert(id.to_owned(), input.clone());
            }
            update.parent = parent;
            return s.tool(update);
        }
        if parent.is_some() {
            return;
        }
        match text(item, "type") {
            "agentMessage" | "plan" if done && !self.streamed.contains(id) => {
                s.emit(HarnessEvent::Text {
                    block: id.to_owned(),
                    text: owned(item, "text"),
                });
            }
            "reasoning" if done && !self.streamed.contains(id) => {
                for (n, part) in list(item, "summary").iter().enumerate() {
                    s.emit(HarnessEvent::Reasoning {
                        block: format!("{id}:{n}"),
                        text: part.as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
            "subAgentActivity" => {
                let child = owned(item, "agentThreadId");
                self.children.insert(child.clone(), child.clone());
                s.tool(ToolUpdate {
                    id: child,
                    name: Some("agent".into()),
                    kind: Some(ToolKind::Agent),
                    input: Some(ToolInput::Text(owned(item, "agentPath"))),
                    status: Some(match text(item, "kind") {
                        "completed" => ToolStatus::Done,
                        "interrupted" => ToolStatus::Cancelled,
                        _ => ToolStatus::Running,
                    }),
                    ..ToolUpdate::default()
                });
            }
            "contextCompaction" if done => s.emit(HarnessEvent::Compacted),
            _ => {}
        }
    }

    fn on_request(&mut self, s: &mut Session, id: &Value, method: &str, p: &Value) {
        let key = id_text(id);
        let item = p["itemId"].as_str();
        let approval = |title: String, input, options| Approval {
            id: key.clone(),
            tool_id: item.filter(|i| s.knows_tool(i)).map(str::to_owned),
            title,
            input,
            reason: p["reason"].as_str().map(str::to_owned),
            options,
        };
        let event = match method {
            "item/commandExecution/requestApproval" => {
                let offered = list(p, "availableDecisions");
                let mut options: Vec<_> = offered.iter().filter_map(decision_option).collect();
                let usual = ["accept", "acceptForSession", "decline"].map(Value::from);
                if options.is_empty() {
                    options = usual.iter().filter_map(decision_option).collect();
                }
                // Codex lists only "cancel" (which also stops the turn) but takes this too.
                if !options.iter().any(|o| o.id == "\"decline\"") {
                    options.extend(decision_option(&usual[2]));
                }
                let title = match p["networkApprovalContext"]["host"].as_str() {
                    Some(host) => format!("Connect to {host}"),
                    None => "Run a command".into(),
                };
                let command = p["command"].as_str().map(unwrap_shell);
                HarnessEvent::ApprovalRequest(approval(
                    title,
                    command.map(ToolInput::Command),
                    options,
                ))
            }
            "item/fileChange/requestApproval" => {
                let input = item.and_then(|i| self.edits.get(i)).cloned();
                let title = match p["grantRoot"].as_str() {
                    Some(root) => format!("Edit files under {root}"),
                    None => tools::title(ToolKind::Edit, "", input.as_ref()),
                };
                let usual = ["accept", "acceptForSession", "decline"].map(Value::from);
                let options = usual.iter().filter_map(decision_option).collect();
                HarnessEvent::ApprovalRequest(approval(title, input, options))
            }
            "item/permissions/requestApproval" => HarnessEvent::ApprovalRequest(approval(
                "Get more access".into(),
                Some(ToolInput::Text(p["permissions"].to_string())),
                options(&[
                    ("turn", "Allow for this turn", Decision::Allow),
                    ("session", "Allow for this session", Decision::AllowAlways),
                    ("deny", "Deny", Decision::Deny),
                ]),
            )),
            "item/tool/requestUserInput" => HarnessEvent::QuestionRequest {
                id: key.clone(),
                questions: list(p, "questions")
                    .iter()
                    .map(|q| Question {
                        id: owned(q, "id"),
                        header: owned(q, "header"),
                        question: owned(q, "question"),
                        options: list(q, "options")
                            .iter()
                            .map(|o| Choice {
                                id: owned(o, "label"),
                                label: owned(o, "label"),
                                description: owned(o, "description"),
                            })
                            .collect(),
                        multi_select: false,
                    })
                    .collect(),
            },
            "mcpServer/elicitation/request" => {
                let questions = form_questions(p);
                if questions.is_empty() {
                    let server = text(p, "serverName");
                    let mut offered = vec![("accept", "Allow", Decision::Allow)];
                    let persist = &p["_meta"]["persist"];
                    let can = |scope: &str| {
                        *persist == scope || list(&p["_meta"], "persist").iter().any(|v| v == scope)
                    };
                    if can("session") {
                        offered.push(("session", "Allow for this session", Decision::AllowAlways));
                    }
                    if can("always") {
                        offered.push(("always", "Always allow", Decision::AllowAlways));
                    }
                    offered.push(("decline", "Deny", Decision::Deny));
                    let what = [text(p, "message"), text(p, "url")].join("\n");
                    let what = ToolInput::Text(what.trim().to_owned());
                    HarnessEvent::ApprovalRequest(approval(
                        format!("{server} asks"),
                        Some(what),
                        options(&offered),
                    ))
                } else {
                    HarnessEvent::QuestionRequest {
                        id: key.clone(),
                        questions,
                    }
                }
            }
            _ => return reject(s, id, method),
        };
        s.ask(key, json!({"id": id, "method": method, "params": p}), event);
    }
}

/// The sandbox Codex picks by itself: configured, else by trust in the folder.
fn default_permissions(config: &Value, cwd: &str) -> &'static str {
    let set = config["sandbox_mode"].as_str();
    if let Some(known) = SANDBOXES.iter().find(|(name, ..)| Some(*name) == set) {
        return known.2;
    }
    let projects = config["projects"].as_object().into_iter().flatten();
    let trusted = projects
        .filter(|(_, p)| p["trust_level"] == "trusted")
        .any(|(root, _)| std::path::Path::new(cwd).starts_with(root));
    if trusted { ":workspace" } else { ":read-only" }
}

impl Protocol for Codex {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            model: true,
            effort: true,
            mode: true,
            compact: true,
            fork: true,
            rollback: true,
            steer: true,
        }
    }

    fn args(&self, _cfg: &SessionConfig, _origin: Option<&Origin>) -> Vec<String> {
        vec!["app-server".into()]
    }

    fn greet(&mut self, s: &mut Session) {
        *self = Self::default();
        let params = json!({
            "clientInfo": {"name": "everycode", "title": "everycode", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true, "requestAttestation": false},
        });
        self.call(s, "initialize", params, Ours::Initialize);
    }

    fn message(&mut self, s: &mut Session, msg: Value) {
        match self.rpc.read(msg) {
            Some(Incoming::Reply(what, result)) => self.on_reply(s, what, result),
            Some(Incoming::Note { method, params }) => self.on_note(s, &method, &params),
            Some(Incoming::Request { id, method, params }) => {
                self.on_request(s, &id, &method, &params);
            }
            None => {}
        }
    }

    fn submit(&mut self, s: &mut Session, input: Input) {
        self.turn.clear();
        match input {
            Input::Prompt(prompt) => {
                let params = json!({"threadId": self.thread, "input": self.input(&prompt)});
                self.call(s, "turn/start", params, Ours::Turn);
            }
            Input::Compact => {
                let params = json!({"threadId": self.thread});
                self.call(s, "thread/compact/start", params, Ours::Turn);
            }
        }
    }

    fn steer(&mut self, s: &mut Session, prompt: &str) {
        let params = json!({
            "threadId": self.thread,
            "input": self.input(prompt),
            "expectedTurnId": self.turn,
        });
        self.call(s, "turn/steer", params, Ours::Steer(prompt.to_owned()));
    }

    fn interrupt(&mut self, s: &mut Session) {
        // Without an id yet, `on_turn_id` stops the turn once it has one.
        if !self.turn.is_empty() {
            self.stop_turn(s);
        }
    }

    fn apply(&mut self, s: &mut Session, setting: Setting, to: Option<&str>) {
        let change = self.change(setting, to, &s.cwd());
        self.update(s, change, Ours::Set(setting));
    }

    fn approve(&mut self, s: &mut Session, ask: Value, option: &str) {
        let result = match (text(&ask, "method"), option) {
            ("item/permissions/requestApproval", "deny") => {
                json!({"permissions": {}, "scope": "turn"})
            }
            ("item/permissions/requestApproval", scope) => {
                json!({"permissions": ask["params"]["permissions"], "scope": scope})
            }
            ("mcpServer/elicitation/request", "decline") => {
                json!({"action": "decline", "content": null, "_meta": null})
            }
            ("mcpServer/elicitation/request", "accept") => {
                json!({"action": "accept", "content": {}, "_meta": null})
            }
            ("mcpServer/elicitation/request", scope) => {
                json!({"action": "accept", "content": {}, "_meta": {"persist": scope}})
            }
            (_, decision) => {
                let decision: Value =
                    serde_json::from_str(decision).unwrap_or_else(|_| "decline".into());
                json!({ "decision": decision })
            }
        };
        reply(s, &ask["id"], result);
    }

    fn answer(&mut self, s: &mut Session, ask: Value, answers: Option<&[Answer]>) {
        let params = &ask["params"];
        let answers = answers.map(|all| all.iter().map(tools::chosen).collect::<Vec<_>>());
        let result = if text(&ask, "method") == "mcpServer/elicitation/request" {
            match answers {
                None => json!({"action": "decline", "content": null, "_meta": null}),
                Some(all) => {
                    let fields = params["requestedSchema"]["properties"].as_object();
                    let content: serde_json::Map<_, _> = fields
                        .into_iter()
                        .flatten()
                        .zip(all)
                        .filter(|(_, chosen)| !chosen.is_empty())
                        .map(|((name, field), chosen)| (name.clone(), form_answer(field, chosen)))
                        .collect();
                    json!({"action": "accept", "content": content, "_meta": null})
                }
            }
        } else {
            let by_id: serde_json::Map<_, _> = list(params, "questions")
                .iter()
                .zip(answers.unwrap_or_default())
                .map(|(q, chosen)| (owned(q, "id"), json!({ "answers": chosen })))
                .collect();
            json!({ "answers": by_id })
        };
        reply(s, &ask["id"], result);
    }

    fn rollback(&mut self, s: &mut Session, turns: u32) {
        s.hold();
        let params = json!({"threadId": self.thread, "limit": turns, "itemsView": "notLoaded"});
        self.call(s, "thread/turns/list", params, Ours::Turns(turns));
    }
}

impl Codex {
    /// A prompt as Codex takes it: `/skill rest` names a skill it offered.
    fn input(&self, prompt: &str) -> Value {
        let word = prompt
            .strip_prefix('/')
            .and_then(|p| p.split_whitespace().next());
        let skills = self.opening.skills.as_deref().unwrap_or_default();
        let skill = skills.iter().find(|k| Some(text(k, "name")) == word);
        let as_text = |text: &str| json!({"type": "text", "text": text, "text_elements": []});
        match skill {
            Some(skill) => json!([
                {"type": "skill", "name": skill["name"], "path": skill["path"]},
                as_text(&format!("${}", &prompt[1..])),
            ]),
            None => json!([as_text(prompt)]),
        }
    }
}
