//! Any agent that speaks the Agent Client Protocol (v1) on stdio: Antigravity,
//! OpenCode, and whatever program the user names.
//!
//! An agent offers its model, effort and mode as config options, or (older)
//! as model and mode lists; both read into the same three settings. everycode
//! offers agents no client-side files or terminals, so they use their own.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::rpc::{Incoming, Rpc, RpcError, id_text, notify, reject, reply};
use crate::session::{Adapter, Input, Protocol, Session, Setting};
use crate::tools::{self, content_text, owned, text};
use crate::{
    Answer, Approval, ApprovalOption, Capabilities, Catalog, Choice, Decision, FileChange,
    HarnessEvent, HarnessId, ModelInfo, Origin, SessionConfig, ToolInput, ToolKind, ToolOutput,
    ToolStatus, ToolUpdate, TurnOutcome, Usage,
};

pub type AcpAdapter = Adapter<Acp>;

impl AcpAdapter {
    pub fn new(kind: HarnessId, program: &str, args: &[&str]) -> Self {
        let args = args.iter().map(|a| (*a).to_owned()).collect();
        Self::with(
            kind,
            program,
            Acp {
                args,
                ..Acp::default()
            },
        )
    }
}

const AUTH_REQUIRED: i64 = -32000;

/// Config options that are one of our settings: (category or id, setting).
const OPTIONS: &[(&str, Setting)] = &[
    ("model", Setting::Model),
    ("thought_level", Setting::Effort),
    ("effort", Setting::Effort),
    ("reasoning_effort", Setting::Effort),
    ("mode", Setting::Mode),
];

const KINDS: &[(&str, ToolKind)] = &[
    ("read", ToolKind::Read),
    ("edit", ToolKind::Edit),
    ("delete", ToolKind::Edit),
    ("move", ToolKind::Edit),
    ("search", ToolKind::Search),
    ("execute", ToolKind::Shell),
    ("fetch", ToolKind::Web),
];

enum Ours {
    Initialize,
    /// session/new, resume, load or fork.
    Session,
    /// A setting the session opens with, then the ones after it.
    Opening(Setting),
    Set(Setting, String),
    Prompt,
    Steer(String),
}

/// Where a setting lives in this agent.
enum Home {
    /// A config option, by its id.
    Option(String),
    /// `session/set_model` or `session/set_mode`.
    Method,
}

#[derive(Default)]
pub struct Acp {
    args: Vec<String>,
    rpc: Rpc<Ours>,
    caps: Value,
    steering: bool,
    session: String,
    catalog: Catalog,
    homes: HashMap<Setting, Home>,
    /// What each setting was before anyone changed it.
    defaults: HashMap<Setting, String>,
    /// Settings still to apply before the first prompt, last one first.
    opening: Vec<Setting>,
    /// Usage at the start of the running turn; agents report per turn.
    settled: Usage,
    usage: Usage,
    /// Groups text of agents that don't name their messages.
    block: u64,
    /// Whether the running turn is a compaction not yet reported as done.
    compacting: bool,
    seen: HashSet<String>,
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

fn named(v: &Value, id: &str) -> Choice {
    let id = owned(v, id);
    Choice {
        label: v["name"].as_str().map_or_else(|| id.clone(), str::to_owned),
        description: owned(v, "description"),
        id,
    }
}

/// An option's choices, which may come in groups.
fn choices(option: &Value) -> Vec<Choice> {
    list(option, "options")
        .iter()
        .flat_map(|o| match list(o, "options") {
            [] => std::slice::from_ref(o),
            group => group,
        })
        .map(|o| named(o, "value"))
        .collect()
}

fn as_models(choices: Vec<Choice>) -> Vec<ModelInfo> {
    choices
        .into_iter()
        .map(|c| ModelInfo {
            id: c.id,
            label: c.label,
            description: c.description,
            efforts: Vec::new(),
        })
        .collect()
}

/// The parts of a tool call an update speaks of; the rest stays `None`.
fn tool_update(call: &Value, first: bool) -> ToolUpdate {
    let kind = call["kind"].as_str().map(|kind| {
        let known = KINDS.iter().find(|(name, _)| *name == kind);
        known.map_or(ToolKind::Other, |(_, kind)| *kind)
    });
    let content = list(call, "content");
    let diffs: Vec<FileChange> = content
        .iter()
        .filter(|c| c["type"] == "diff")
        .map(|c| tools::hunk(text(c, "path"), text(c, "oldText"), text(c, "newText")))
        .collect();
    let said = content_text(&call["content"]);
    let raw = &call["rawOutput"];
    let output = [Some(said.as_str()), raw.as_str(), raw["output"].as_str()]
        .into_iter()
        .flatten()
        .find(|o| !o.is_empty())
        .map(|o| ToolOutput::Replace(o.to_owned()));
    let name = call["name"]
        .as_str()
        .or_else(|| call["title"].as_str().filter(|_| first));
    ToolUpdate {
        id: owned(call, "toolCallId"),
        name: name.map(str::to_owned),
        kind: kind.or(first.then_some(ToolKind::Other)),
        input: if diffs.is_empty() {
            tools::input(kind.unwrap_or_default(), &call["rawInput"])
        } else {
            Some(ToolInput::Changes(diffs))
        },
        status: match call["status"].as_str() {
            Some("completed") => Some(ToolStatus::Done),
            Some("failed") => Some(ToolStatus::Failed),
            Some(_) => Some(ToolStatus::Running),
            None => first.then_some(ToolStatus::Running),
        },
        output,
        parent: None,
    }
}

fn outcome(result: &Value) -> TurnOutcome {
    match text(result, "stopReason") {
        "cancelled" => TurnOutcome::Interrupted,
        "max_tokens" => TurnOutcome::Stopped("The model reached its output limit.".into()),
        "max_turn_requests" => TurnOutcome::Stopped("The agent reached its step limit.".into()),
        "refusal" => TurnOutcome::Stopped("The model declined to answer.".into()),
        _ => TurnOutcome::Completed,
    }
}

impl Acp {
    #[cfg(test)]
    pub fn mid_turn(session: &str) -> Self {
        Self {
            session: session.to_owned(),
            ..Self::default()
        }
    }

    fn call(&mut self, s: &Session, method: &str, params: Value, what: Ours) {
        self.rpc.call(s, method, params, what);
    }

    fn can(&self, what: &str) -> bool {
        self.caps["sessionCapabilities"][what].is_object()
    }

    /// Open the session this process is for.
    fn open(&mut self, s: &mut Session) {
        let mut params = json!({"cwd": s.cwd(), "mcpServers": []});
        let loads = self.caps["loadSession"] == true;
        let (method, id) = match s.origin() {
            Origin::New => ("session/new", None),
            // Resuming says nothing; loading replays the history, which is dropped.
            Origin::Resume(id) if self.can("resume") => ("session/resume", Some(id)),
            Origin::Resume(id) if loads => ("session/load", Some(id)),
            // Our own respawn, not something the user asked to reopen.
            Origin::Resume(_) if s.native.is_some() => {
                s.native = None;
                s.emit(HarnessEvent::Notice(
                    "The agent restarted and can't reopen its session, \
                     so it goes on without the earlier conversation."
                        .into(),
                ));
                ("session/new", None)
            }
            Origin::Resume(_) => return s.fail("This agent can't reopen earlier sessions."),
            Origin::Fork(id) if self.can("fork") => ("session/fork", Some(id)),
            Origin::Fork(_) => return s.fail("This agent can't fork a session."),
        };
        if let Some(id) = id {
            // Only a fork answers with an id of its own.
            self.session = id.0.clone();
            params["sessionId"] = id.0.into();
        }
        self.call(s, method, params, Ours::Session);
    }

    /// Read whatever a message says about settings: what there is to choose
    /// (into the catalog) and what is chosen now.
    fn read_settings(&mut self, s: &mut Session, v: &Value) {
        let before = self.catalog.clone();
        let mut now = Vec::new();
        for (key, items, id, current, setting) in [
            (
                "models",
                "availableModels",
                "modelId",
                "currentModelId",
                Setting::Model,
            ),
            (
                "modes",
                "availableModes",
                "id",
                "currentModeId",
                Setting::Mode,
            ),
        ] {
            let all: Vec<_> = list(&v[key], items).iter().map(|m| named(m, id)).collect();
            if !all.is_empty() {
                self.offer(setting, Home::Method, all);
                now.extend(v[key][current].as_str().map(|c| (setting, c.to_owned())));
            }
        }
        // Options come after, and win: agents list both for older clients.
        for option in list(v, "configOptions") {
            let names = [text(option, "category"), text(option, "id")];
            let known = OPTIONS.iter().find(|(name, _)| names.contains(name));
            let all = choices(option);
            if let (Some((_, setting)), false) = (known, all.is_empty()) {
                self.offer(*setting, Home::Option(owned(option, "id")), all);
                now.retain(|(s, _)| s != setting);
                now.extend(
                    option["currentValue"]
                        .as_str()
                        .map(|c| (*setting, c.to_owned())),
                );
            }
        }
        if self.catalog != before {
            s.catalog(self.catalog.clone());
        }
        for (setting, value) in now {
            self.defaults
                .entry(setting)
                .or_insert_with(|| value.clone());
            s.confirm(setting, &value);
        }
    }

    /// One catalog, with whatever has come in by now.
    fn end_probe(&self, s: &mut Session) {
        s.catalog(self.catalog.clone());
        s.probed();
    }

    fn offer(&mut self, setting: Setting, home: Home, all: Vec<Choice>) {
        self.homes.insert(setting, home);
        match setting {
            Setting::Model => self.catalog.models = as_models(all),
            Setting::Mode => self.catalog.modes = all,
            Setting::Effort => self.catalog.efforts = all.into_iter().map(|c| c.id).collect(),
        }
    }

    fn set(&mut self, s: &mut Session, setting: Setting, to: &str, what: Ours) {
        let (method, mut params) = match (self.homes.get(&setting), setting) {
            (Some(Home::Option(id)), _) => (
                "session/set_config_option",
                json!({"configId": id, "value": to}),
            ),
            (Some(Home::Method), Setting::Mode) => ("session/set_mode", json!({"modeId": to})),
            (Some(Home::Method), _) => ("session/set_model", json!({"modelId": to})),
            (None, _) => {
                s.refuse(setting, "this agent doesn't offer one.");
                if matches!(what, Ours::Opening(_)) {
                    self.next_opening(s);
                }
                return;
            }
        };
        params["sessionId"] = self.session.clone().into();
        self.call(s, method, params, what);
    }

    /// Apply the session's settings one at a time (a model decides which
    /// efforts exist), then let prompts go.
    fn next_opening(&mut self, s: &mut Session) {
        while let Some(setting) = self.opening.pop() {
            if let Some(to) = setting.of(&s.cfg).map(str::to_owned) {
                return self.set(s, setting, &to, Ours::Opening(setting));
            }
        }
        s.ready();
    }

    fn on_reply(&mut self, s: &mut Session, what: Ours, result: Result<Value, RpcError>) {
        match (what, result) {
            (Ours::Initialize, Ok(r)) => {
                self.caps = r["agentCapabilities"].clone();
                self.steering = r["_meta"]["steering"]["supported"] == true;
                if s.probing() {
                    // Without a session, which would be stored, there is no more to learn.
                    self.end_probe(s);
                } else {
                    self.open(s);
                }
            }
            (Ours::Session, Ok(r)) => {
                if let Some(id) = r["sessionId"].as_str() {
                    self.session = id.to_owned();
                }
                self.read_settings(s, &r);
                s.started(&self.session);
                self.opening = Setting::ALL.into_iter().rev().collect();
                self.next_opening(s);
            }
            (Ours::Initialize | Ours::Session, Err(e)) => {
                let signed_out = e.code == AUTH_REQUIRED;
                s.fail(if signed_out {
                    "Not signed in"
                } else {
                    &e.message
                });
            }
            (Ours::Opening(setting), result) => {
                match result {
                    Ok(r) => self.on_set(s, setting, None, &r),
                    Err(e) => s.refuse(setting, &e.message),
                }
                self.next_opening(s);
            }
            (Ours::Set(setting, to), Ok(r)) => self.on_set(s, setting, Some(&to), &r),
            (Ours::Set(setting, _), Err(e)) => s.refuse(setting, &e.message),
            (Ours::Prompt, Ok(r)) => {
                self.on_usage(s, &r["usage"]);
                if std::mem::take(&mut self.compacting) {
                    s.emit(HarnessEvent::Compacted);
                }
                s.end_turn(outcome(&r));
            }
            (Ours::Prompt, Err(e)) => {
                self.compacting = false;
                let why = s.explain(&e.message);
                s.end_turn(TurnOutcome::Failed(why));
            }
            (Ours::Steer(text), result) => {
                // No turn took it (it ended first): the message gets its own.
                if !matches!(result, Ok(r) if r["outcome"] == "injected") {
                    s.requeue(text);
                }
            }
        }
    }

    /// A setting took. Agents answer with every option's new state, or nothing.
    fn on_set(&mut self, s: &mut Session, setting: Setting, to: Option<&str>, r: &Value) {
        self.read_settings(s, r);
        if list(r, "configOptions").is_empty() {
            let to = to.or(setting.of(&s.cfg)).map(str::to_owned);
            if let Some(to) = to {
                s.confirm(setting, &to);
            }
        }
    }

    /// One turn's tokens on top of what the turns before it took.
    fn on_usage(&mut self, s: &mut Session, u: &Value) {
        if !u.is_object() {
            return;
        }
        let n = |key: &str| u[key].as_u64().unwrap_or(0);
        let (input, read, write) = (
            n("inputTokens"),
            n("cachedReadTokens"),
            n("cachedWriteTokens"),
        );
        // Agents differ on whether thinking is in the output; the total isn't.
        let output = n("totalTokens").checked_sub(input + read + write);
        self.settled.input_tokens += input;
        self.settled.cache_read_tokens += read;
        self.settled.cache_write_tokens += write;
        self.settled.output_tokens += output.unwrap_or(0).max(n("outputTokens"));
        self.usage = Usage {
            cost_usd: self.usage.cost_usd,
            context_window: self.usage.context_window,
            context_used: self.usage.context_used,
            ..self.settled
        };
        s.emit(HarnessEvent::Usage(self.usage));
    }

    fn on_update(&mut self, s: &mut Session, update: &Value) {
        let what = text(update, "sessionUpdate");
        match what {
            "available_commands_update" => {
                self.catalog.commands = list(update, "availableCommands")
                    .iter()
                    .map(|c| named(c, "name"))
                    .collect();
                return s.catalog(Catalog {
                    commands: self.catalog.commands.clone(),
                    ..Catalog::default()
                });
            }
            "config_option_update" => return self.read_settings(s, update),
            "current_mode_update" => {
                return s.confirm(Setting::Mode, text(update, "currentModeId"));
            }
            "usage_update" => {
                self.usage.context_used = update["used"].as_u64();
                self.usage.context_window = update["size"].as_u64();
                if update["cost"]["currency"] == "USD" {
                    self.usage.cost_usd = update["cost"]["amount"].as_f64();
                }
                return s.emit(HarnessEvent::Usage(self.usage));
            }
            // What follows is conversation, and before the session is open it
            // is history being replayed.
            _ if !s.is_ready() => return,
            _ => {}
        }
        match what {
            "agent_message_chunk" | "agent_thought_chunk" => {
                let text = content_text(&update["content"]);
                if text.is_empty() {
                    return;
                }
                let thought = what == "agent_thought_chunk";
                let block = match update["messageId"].as_str() {
                    // One message can think and speak.
                    // Some reuse a name for the next message, after a tool.
                    Some(id) => format!("{}/{id}", self.block),
                    None => self.block.to_string(),
                };
                s.emit(if thought {
                    HarnessEvent::Reasoning {
                        block: format!("{block}/thought"),
                        text,
                    }
                } else {
                    HarnessEvent::Text { block, text }
                });
            }
            "tool_call" | "tool_call_update" => {
                // Agents may count their calls from one again each turn.
                let new = self.seen.insert(owned(update, "toolCallId"));
                let first = new || what == "tool_call";
                self.block += u64::from(first);
                s.tool(tool_update(update, first));
            }
            "plan" => s.emit(HarnessEvent::Todos(tools::todos(
                &update["entries"],
                &["content"],
            ))),
            "session_info_update" => {
                let compaction = &update["_meta"][crate::opencode::COMPACTION]["status"];
                if compaction == "completed" {
                    self.compacting = false;
                    s.emit(HarnessEvent::Compacted);
                }
            }
            _ => {}
        }
    }

    fn on_permission(&mut self, s: &mut Session, id: &Value, p: &Value) {
        let call = &p["toolCall"];
        let update = tool_update(call, true);
        let options = list(p, "options")
            .iter()
            .map(|o| ApprovalOption {
                id: owned(o, "optionId"),
                label: owned(o, "name"),
                decision: match text(o, "kind") {
                    "allow_once" => Decision::Allow,
                    "allow_always" => Decision::AllowAlways,
                    _ => Decision::Deny,
                },
            })
            .collect();
        let name = update.name.unwrap_or_default();
        let kind = update.kind.unwrap_or_default();
        let key = id_text(id);
        let approval = Approval {
            id: key.clone(),
            tool_id: Some(update.id).filter(|id| s.knows_tool(id)),
            title: match call["title"].as_str() {
                Some(title) if kind == ToolKind::Other => title.to_owned(),
                _ => tools::title(kind, &name, update.input.as_ref()),
            },
            input: update.input,
            reason: None,
            options,
        };
        s.ask(
            key,
            json!({"id": id, "params": p}),
            HarnessEvent::ApprovalRequest(approval),
        );
    }
}

impl Protocol for Acp {
    fn capabilities(&self) -> Capabilities {
        let offers = |setting| self.homes.contains_key(&setting);
        Capabilities {
            model: offers(Setting::Model),
            effort: offers(Setting::Effort),
            mode: offers(Setting::Mode),
            compact: self.catalog.commands.iter().any(|c| c.id == "compact"),
            fork: self.can("fork"),
            rollback: false,
            steer: self.steering,
        }
    }

    /// ACP agents only name their models inside a session, and store those.
    /// The ones we know list them with a command as well.
    fn args(&self, cfg: &SessionConfig, origin: Option<&Origin>) -> Vec<String> {
        match (cfg.kind, origin) {
            (HarnessId::OpenCode | HarnessId::Antigravity, None) => vec!["models".into()],
            _ => self.args.clone(),
        }
    }

    fn greet(&mut self, s: &mut Session) {
        // Token totals belong to the session, not the process.
        *self = Self {
            args: std::mem::take(&mut self.args),
            settled: self.settled,
            usage: self.usage,
            ..Self::default()
        };
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false,
            },
            "clientInfo": {"name": "everycode", "version": env!("CARGO_PKG_VERSION")},
        });
        self.call(s, "initialize", params, Ours::Initialize);
    }

    /// `models` prints one per line: its id, then maybe a tab and its name.
    fn plain(&mut self, s: &mut Session, line: &str) {
        let (id, name) = line.split_once('\t').unwrap_or((line, line));
        if !s.probing() || s.kind() == HarnessId::Acp || id.is_empty() || id.contains(' ') {
            return s.note(line);
        }
        self.catalog.models.push(ModelInfo {
            id: id.to_owned(),
            label: name.to_owned(),
            description: String::new(),
            efforts: Vec::new(),
        });
    }

    fn ended(&mut self, s: &mut Session) {
        if s.probing() && !self.catalog.models.is_empty() {
            self.end_probe(s);
        }
    }

    fn message(&mut self, s: &mut Session, msg: Value) {
        match self.rpc.read(msg) {
            Some(Incoming::Reply(what, result)) => self.on_reply(s, what, result),
            Some(Incoming::Note { method, params }) => {
                // A subagent's session has an id of its own.
                if method == "session/update" && text(&params, "sessionId") == self.session {
                    self.on_update(s, &params["update"]);
                }
            }
            Some(Incoming::Request { id, method, params }) => match method.as_str() {
                "session/request_permission" => self.on_permission(s, &id, &params),
                _ => reject(s, &id, &method),
            },
            None => {}
        }
    }

    fn submit(&mut self, s: &mut Session, input: Input) {
        self.block += 1;
        self.compacting = matches!(input, Input::Compact);
        let prompt = match input {
            Input::Prompt(text) => text,
            Input::Compact => "/compact".into(),
        };
        let params =
            json!({"sessionId": self.session, "prompt": [{"type": "text", "text": prompt}]});
        self.call(s, "session/prompt", params, Ours::Prompt);
    }

    fn steer(&mut self, s: &mut Session, prompt: &str) {
        let params =
            json!({"sessionId": self.session, "prompt": [{"type": "text", "text": prompt}]});
        self.call(
            s,
            crate::opencode::STEER,
            params,
            Ours::Steer(prompt.to_owned()),
        );
    }

    /// The protocol asks for open permission requests to be answered too.
    fn interrupt(&mut self, s: &mut Session) {
        notify(s, "session/cancel", json!({"sessionId": self.session}));
        s.close_all(|s, ask| reply(s, &ask["id"], json!({"outcome": {"outcome": "cancelled"}})));
    }

    fn apply(&mut self, s: &mut Session, setting: Setting, to: Option<&str>) {
        let to = to.or(self.defaults.get(&setting).map(String::as_str));
        if let Some(to) = to.map(str::to_owned) {
            self.set(s, setting, &to, Ours::Set(setting, to.clone()));
        }
    }

    fn approve(&mut self, s: &mut Session, ask: Value, option: &str) {
        let chosen = list(&ask["params"], "options")
            .iter()
            .find(|o| o["optionId"] == option);
        if chosen.is_none_or(|o| text(o, "kind").starts_with("reject")) {
            s.refuse_tool(text(&ask["params"]["toolCall"], "toolCallId"));
        }
        let outcome = match chosen {
            Some(_) => json!({"outcome": "selected", "optionId": option}),
            None => json!({"outcome": "cancelled"}),
        };
        reply(s, &ask["id"], json!({ "outcome": outcome }));
    }

    /// ACP has no questions of its own, so none are ever asked.
    fn answer(&mut self, _s: &mut Session, _ask: Value, _answers: Option<&[Answer]>) {}
}
