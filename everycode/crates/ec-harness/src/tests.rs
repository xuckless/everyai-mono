//! Every adapter against the same scripted agent (`testdata/fake_agent.py`),
//! and against lines the real harnesses wrote. What a session looks like from
//! outside may not depend on the protocol, so the expectations are shared.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{
    Answer, Decision, HarnessAdapter, HarnessEvent, HarnessId, Origin, SessionConfig, SessionId,
    ToolInput, ToolOutput, ToolStatus, ToolUpdate, TurnOutcome, adapter_for,
};

const ALL: [HarnessId; 3] = [HarnessId::Claude, HarnessId::Codex, HarnessId::Acp];
const TESTDATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata");

/// Events as short lines. A tool call is one line, when it ends.
#[derive(Default)]
struct Trace {
    lines: Vec<String>,
    tools: HashMap<String, ToolUpdate>,
    text: (String, usize),
}

impl Trace {
    fn add(&mut self, event: &HarnessEvent) {
        let line = match event {
            HarnessEvent::SessionStarted(_) => return,
            HarnessEvent::TurnStarted => "start".into(),
            HarnessEvent::TurnEnded(TurnOutcome::Failed(why)) => format!("failed: {why}"),
            HarnessEvent::TurnEnded(outcome) => format!("{outcome:?}").to_lowercase(),
            HarnessEvent::Exited(why) => format!("exited: {why}"),
            HarnessEvent::Notice(notice) => format!("notice: {notice}"),
            HarnessEvent::ModelChanged(m) => format!("model {m}"),
            HarnessEvent::EffortChanged(e) => format!("effort {e}"),
            HarnessEvent::ApprovalRequest(a) => format!("approve? {}", a.title),
            HarnessEvent::QuestionRequest { questions, .. } => {
                format!("question? {}", questions[0].question)
            }
            HarnessEvent::RequestClosed(_) => "closed".into(),
            HarnessEvent::Text { block, text } => {
                // Pieces of one block read as one line.
                if self.text == (block.clone(), self.lines.len()) {
                    self.lines
                        .last_mut()
                        .expect("its first piece")
                        .push_str(text);
                    return;
                }
                self.text = (block.clone(), self.lines.len() + 1);
                format!("text {text}")
            }
            HarnessEvent::Tool(update) => return self.tool(update),
            _ => return,
        };
        self.lines.push(line);
    }

    fn tool(&mut self, update: &ToolUpdate) {
        let tool = self.tools.entry(update.id.clone()).or_default();
        tool.kind = update.kind.or(tool.kind);
        tool.input = update.input.clone().or(tool.input.take());
        tool.output = update.output.clone().or(tool.output.take());
        let Some(status) = update.status.filter(|s| *s != ToolStatus::Running) else {
            return;
        };
        let tool = self.tools.remove(&update.id).expect("added above");
        let kind = tool.kind.expect("a tool call says its kind");
        let input = match tool.input.expect("a tool call says its input") {
            ToolInput::Command(c) | ToolInput::Path(c) | ToolInput::Text(c) => c,
            ToolInput::Changes(changes) => {
                let paths: Vec<_> = changes.iter().map(|c| c.path().to_owned()).collect();
                paths.join(", ")
            }
        };
        let output = match tool.output {
            Some(ToolOutput::Replace(o) | ToolOutput::Append(o)) if status == ToolStatus::Done => {
                format!(": {}", o.lines().next().unwrap_or_default())
            }
            _ => String::new(),
        };
        self.lines
            .push(format!("{kind:?} {input} {status:?}{output}"));
    }
}

struct Run {
    adapter: Box<dyn HarnessAdapter>,
    trace: Trace,
    /// How approvals are answered; `None` leaves them open.
    decision: Option<Decision>,
    session: Option<String>,
}

fn config(kind: HarnessId, flags: &str) -> SessionConfig {
    let mut cfg = SessionConfig::new(kind, ".");
    cfg.binary = Some(format!("python3 {TESTDATA}/fake_agent.py {flags}"));
    cfg
}

impl Run {
    fn new(kind: HarnessId) -> Self {
        Self {
            adapter: adapter_for(kind, None),
            trace: Trace::default(),
            decision: Some(Decision::Allow),
            session: None,
        }
    }

    fn start(cfg: SessionConfig) -> Self {
        let mut run = Self::new(cfg.kind);
        run.adapter.start(cfg).expect("start");
        run
    }

    /// Poll, answering what is asked, until `done` holds for an event.
    fn until(&mut self, mut done: impl FnMut(&HarnessEvent) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut found = false;
            for event in self.adapter.poll_events() {
                self.trace.add(&event);
                match &event {
                    HarnessEvent::SessionStarted(id) => self.session = Some(id.0.clone()),
                    HarnessEvent::ApprovalRequest(ask) => {
                        let mut options = ask.options.iter();
                        if let Some(o) = options.find(|o| Some(o.decision) == self.decision) {
                            let sent = self.adapter.respond_approval(&ask.id, &o.id);
                            sent.expect("an open request");
                        }
                    }
                    HarnessEvent::QuestionRequest { id, .. } => {
                        let answer = Answer {
                            selected: vec!["Tea".into()],
                            other: Some("Rum".into()),
                        };
                        let sent = self.adapter.respond_question(id, Some(&[answer]));
                        sent.expect("an open request");
                    }
                    _ => {}
                }
                found |= done(&event);
            }
            if found {
                return;
            }
            let so_far = &self.trace.lines;
            assert!(Instant::now() < deadline, "nothing more came: {so_far:#?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn say(&mut self, prompt: &str) {
        self.adapter.send_prompt(prompt).expect("send");
    }

    fn turns(&mut self, mut count: usize) {
        self.until(|e| {
            count -= usize::from(matches!(e, HarnessEvent::TurnEnded(_)));
            count == 0
        });
    }

    /// Everything since the last look, without the opening settings.
    fn lines(&mut self) -> Vec<String> {
        let settings = |l: &String| !l.starts_with("model ") && !l.starts_with("effort ");
        let lines = std::mem::take(&mut self.trace.lines);
        lines.into_iter().filter(settings).collect()
    }
}

#[test]
fn turns_look_the_same_whatever_the_harness() {
    use Decision::{Allow, AllowAlways, Deny};
    const TOOLS: [&str; 5] = [
        "start",
        "text Working",
        "Edit a.txt Done",
        "Shell ls Done: listing",
        "completed",
    ];
    // The second time around the tool ids are the same again.
    let tools = [TOOLS, TOOLS].concat();
    let asked = "approve? Run a command";
    let cases: &[(&str, &[&str], Decision, &[&str])] = &[
        (
            "tools, and prompts queued in order",
            &["tools", "tools"],
            Allow,
            &tools,
        ),
        (
            "allow",
            &["ask"],
            Allow,
            &["start", asked, "Shell touch x Done: ok", "completed"],
        ),
        (
            "always allow",
            &["ask"],
            AllowAlways,
            &[
                "start",
                asked,
                "text remembered",
                "Shell touch x Done: ok",
                "completed",
            ],
        ),
        (
            "deny",
            &["ask"],
            Deny,
            &["start", asked, "Shell touch x Cancelled", "completed"],
        ),
        (
            "a request nobody knows",
            &["unknown"],
            Allow,
            &["start", "text refused", "completed"],
        ),
    ];
    for kind in ALL {
        for (name, prompts, decision, want) in cases {
            let mut run = Run::start(config(kind, ""));
            run.decision = Some(*decision);
            for prompt in *prompts {
                run.say(prompt);
            }
            run.turns(prompts.len());
            let got: Vec<_> = run.lines();
            let got: Vec<_> = got.iter().map(|l| l.trim_end_matches(": edited")).collect();
            assert_eq!(got, *want, "{kind:?}: {name}");
        }
    }
}

#[test]
fn questions_are_answered() {
    for kind in [HarnessId::Claude, HarnessId::Codex] {
        let mut run = Run::start(config(kind, ""));
        run.say("question");
        run.turns(1);
        let want = ["start", "question? Drink?", "text Tea, Rum", "completed"];
        assert_eq!(run.lines(), want, "{kind:?}");
    }
}

#[test]
fn interrupting_closes_everything_and_the_session_goes_on() {
    for kind in ALL {
        for prompt in ["wait", "ask"] {
            let mut run = Run::start(config(kind, ""));
            run.decision = None;
            run.say(prompt);
            run.until(|e| match prompt {
                "wait" => matches!(e, HarnessEvent::Tool(_)),
                _ => matches!(e, HarnessEvent::ApprovalRequest(_)),
            });
            run.adapter.interrupt().expect("interrupt");
            run.turns(1);
            assert_eq!(
                run.trace.lines.last().map(String::as_str),
                Some("interrupted")
            );
            assert!(run.trace.tools.is_empty(), "{kind:?}: a tool still runs");
            let closed = run.lines().contains(&"closed".to_owned());
            assert_eq!(closed, prompt == "ask", "{kind:?}: {prompt}");
            run.say("who");
            run.turns(1);
            assert_eq!(
                run.lines(),
                ["start", "text new s1", "completed"],
                "{kind:?}"
            );
        }
    }
}

#[test]
fn a_death_ends_the_turn_and_the_next_prompt_resumes() {
    const FORGOT: &str = "notice: The agent restarted and can't reopen its session, \
                          so it goes on without the earlier conversation.";
    for (kind, flags, after) in [
        (
            HarnessId::Claude,
            "",
            vec!["start", "text resumed s1", "completed"],
        ),
        (
            HarnessId::Codex,
            "",
            vec!["start", "text resumed s1", "completed"],
        ),
        (
            HarnessId::Acp,
            "",
            vec!["start", "text resumed s1", "completed"],
        ),
        (
            HarnessId::Acp,
            "--amnesia",
            vec!["start", FORGOT, "text new s1", "completed"],
        ),
    ] {
        let mut run = Run::start(config(kind, flags));
        run.say("die");
        run.until(|e| matches!(e, HarnessEvent::Exited(_)));
        let why = "python3 stopped with exit code 7: ";
        let lines = run.lines();
        assert_eq!(lines[..2], ["start", "Shell sleep Cancelled"], "{kind:?}");
        assert!(lines[2].starts_with(&format!("failed: {why}")), "{lines:?}");
        assert!(lines[3].starts_with(&format!("exited: {why}")), "{lines:?}");
        assert!(lines[3].ends_with("boom"), "{lines:?}");
        run.say("who");
        run.turns(1);
        assert_eq!(run.lines(), after, "{kind:?} {flags}");
    }
}

#[test]
fn sessions_are_resumed_and_forked() {
    let old = || SessionId("s1".into());
    for kind in ALL {
        for (origin, says, id) in [
            (Origin::New, "text new s1", "s1"),
            (Origin::Resume(old()), "text resumed s1", "s1"),
            (Origin::Fork(old()), "text forked s2", "s2"),
        ] {
            let mut cfg = config(kind, "");
            cfg.origin = origin;
            let mut run = Run::start(cfg);
            run.say("who");
            run.turns(1);
            assert_eq!(run.lines(), ["start", says, "completed"], "{kind:?}");
            assert_eq!(run.session.as_deref(), Some(id), "{kind:?}");
        }
    }
    // Asked for by the user, a session that can't be reopened is an error.
    let mut cfg = config(HarnessId::Acp, "--amnesia");
    cfg.origin = Origin::Resume(old());
    let mut run = Run::start(cfg);
    run.until(|e| matches!(e, HarnessEvent::Exited(_)));
    assert_eq!(
        run.lines(),
        ["exited: This agent can't reopen earlier sessions."]
    );
}

#[test]
fn settings_round_trip() {
    for kind in ALL {
        let mut cfg = config(kind, "");
        cfg.model = Some("m1".into());
        let mut run = Run::start(cfg);
        run.until(|e| *e == HarnessEvent::ModelChanged("m1".into()));
        run.say("who");
        run.turns(1);
        run.trace.lines.clear();
        type Set = fn(&mut dyn HarnessAdapter);
        let changes: [(Set, &str); 4] = [
            (|a| a.set_model(None).expect("set"), "model m0"),
            (|a| a.set_effort(Some("high")).expect("set"), "effort high"),
            (|a| a.set_effort(None).expect("set"), "effort low"),
            // Turned down: what still holds is said again.
            (|a| a.set_model(Some("bad")).expect("set"), "model m0"),
        ];
        for (change, want) in changes {
            change(run.adapter.as_mut());
            run.until(|e| {
                matches!(
                    e,
                    HarnessEvent::ModelChanged(_) | HarnessEvent::EffortChanged(_)
                )
            });
            let last = run.trace.lines.last().map(String::as_str);
            assert_eq!(last, Some(want), "{kind:?}");
        }
        let refused = "notice: Couldn't change the model: no such model";
        assert!(run.trace.lines.iter().any(|l| l == refused), "{kind:?}");
    }
}

#[test]
fn a_probe_learns_the_catalog_without_a_session() {
    for (kind, models) in [
        (HarnessId::Claude, 2),
        (HarnessId::Codex, 2),
        (HarnessId::OpenCode, 2),
        (HarnessId::Antigravity, 2),
        // Agents we don't know only name theirs inside a session.
        (HarnessId::Acp, 0),
    ] {
        let mut run = Run::new(kind);
        run.adapter
            .probe(config(kind, "--no-session"))
            .expect("probe");
        let mut found = None;
        run.until(|e| match e {
            HarnessEvent::Catalog(c) => {
                found = Some(c.models.len());
                true
            }
            _ => matches!(e, HarnessEvent::Exited(_)),
        });
        assert_eq!(found, Some(models), "{kind:?}");
        assert_eq!(run.lines(), Vec::<String>::new(), "{kind:?}");
        assert!(run.adapter.send_prompt("who").is_err(), "{kind:?}");
    }
}

#[test]
fn signed_out_says_how_to_sign_in() {
    for (kind, hint) in [
        (HarnessId::Claude, "Run `claude auth login`."),
        (HarnessId::Codex, "Run `codex login`."),
        (HarnessId::Acp, "Sign in with its own program first."),
    ] {
        let mut run = Run::start(config(kind, "--signed-out"));
        run.say("who");
        run.turns(1);
        let last = run.lines().pop().unwrap_or_default();
        assert!(
            last.starts_with("failed: ") || last.starts_with("exited: "),
            "{last}"
        );
        assert!(last.ends_with(hint), "{kind:?}: {last}");
    }
}

/// Also by dropping it, and also what the harness itself had started.
#[cfg(unix)]
#[test]
fn ending_an_adapter_leaves_nothing_running() {
    type End = fn(Box<dyn HarnessAdapter>);
    let ends: [(&str, End); 2] = [("stop", |mut a| a.stop()), ("drop", |a| drop(a))];
    for kind in ALL {
        for (name, end) in ends {
            let mut run = Run::start(config(kind, ""));
            run.say("child");
            run.turns(1);
            let said = run.lines().swap_remove(1);
            let pid = said.trim_start_matches("text ").to_owned();
            // A zombie waiting for init has ended too.
            let lives = || {
                let ps = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid])
                    .output()
                    .expect("ps");
                !matches!(ps.stdout.first(), None | Some(b'Z'))
            };
            assert!(lives(), "{kind:?}: the child runs");
            end(run.adapter);
            assert!(!lives(), "{kind:?}: {name} left the child running");
        }
    }
}

/// Lines captured from the real harnesses (paths and ids replaced).
#[test]
fn real_output_reads_as_it_should() {
    use crate::session::replay;
    let read = |name: &str| {
        std::fs::read_to_string(format!("{TESTDATA}/{name}.jsonl")).expect("a fixture")
    };
    let acp = crate::acp::Acp::mid_turn;
    let codex = crate::codex::Codex::mid_turn("00000000-0000-0000-0000-000000000047");
    let agy = acp("00000000-0000-0000-0000-000000000052");
    for (name, events, want) in [
        (
            "claude",
            replay(crate::claude::Claude::default(), &read("claude")),
            &[
                "approve? Run a command",
                "Shell touch b.txt Done: (Bash completed with no output)",
                "text I ran `touch b.txt` ",
                "closed",
                "completed",
            ][..],
        ),
        (
            "codex",
            replay(codex, &read("codex")),
            &[
                "approve? Edit /work/repo/a.txt",
                "closed",
                "Edit /work/repo/a.txt Done",
                "approve? Run a command",
                "closed",
                "Shell touch c.txt Cancelled",
                "text `bye` was added to [",
                "completed",
            ],
        ),
        (
            "opencode",
            replay(acp("ses_d4a23a42affe469RuIgWiCgqU2"), &read("opencode")),
            &[
                "Read /work/repo2 Done: Read directory /work/repo2, entries 1-2",
                "Read /work/repo2/a.txt Done: Read file /work/repo2/a.txt, lines 1-1",
                "Edit /work/repo2/a.txt Done: Edited a.txt (1 replacement)",
                "Shell touch d.txt Done: (no output, exit code 0)",
                "text Todo list:\n1. Add \"b",
            ],
        ),
        (
            "antigravity",
            replay(agy, &read("antigravity")),
            &[
                "Read /work/repo3/a.txt Done: Showing lines 1-1 of 1",
                "Edit /work/repo3/a.txt Done",
                "approve? Run a command",
                "Shell touch e.txt Done: Command exited with code 0.",
                "Read /work/repo3/a.txt Done: Showing lines 1-2 of 2",
                "text Added the line `bye`",
            ],
        ),
    ] {
        let mut trace = Trace::default();
        events.iter().for_each(|e| trace.add(e));
        // Only how the model's own words begin.
        let short = trace.lines.iter().map(|l| match l.strip_prefix("text ") {
            Some(text) => format!("text {}", text.chars().take(20).collect::<String>()),
            None => l.clone(),
        });
        assert_eq!(short.collect::<Vec<_>>(), want, "{name}");
    }
}
