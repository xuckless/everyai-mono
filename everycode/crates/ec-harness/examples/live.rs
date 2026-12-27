//! Drive a real, installed harness and print every event:
//!
//!     cargo run -p ec-harness --example live -- claude [--model M] [--mode M]
//!         [--effort E] [--resume ID | --fork ID] [--cwd DIR] STEP...
//!
//! Steps run in order: "text" sends a prompt and waits for its turn to end,
//! `probe`, `compact`, `rollback:N`, `model:X`, `mode:X`, `effort:X` (empty X
//! = the default), `stop`, `interrupt:text` (prompt, then stop at its first
//! output), `steer:text` (add to the next prompt once it speaks), and
//! `allow`, `always`, `deny`: how approvals are answered from here on.
//! Prompts are real and cost what they cost.

use std::time::{Duration, Instant};

use ec_harness::{
    Answer, Decision, HarnessAdapter, HarnessEvent, HarnessId, Origin, SessionConfig, SessionId,
    adapter_for,
};

struct Live {
    adapter: Box<dyn HarnessAdapter>,
    decision: Decision,
}

impl Live {
    /// Print events until `done` holds, answering whatever is asked.
    fn until(&mut self, limit: u64, mut done: impl FnMut(&HarnessEvent) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(limit);
        let mut found = false;
        while !found && Instant::now() < deadline {
            for event in self.adapter.poll_events() {
                match &event {
                    HarnessEvent::Catalog(c) => println!(
                        "  Catalog: {} models {:?}, modes {:?}, efforts {:?}, {} commands",
                        c.models.len(),
                        c.models.iter().take(4).map(|m| &m.id).collect::<Vec<_>>(),
                        c.modes.iter().map(|m| &m.id).collect::<Vec<_>>(),
                        c.efforts,
                        c.commands.len()
                    ),
                    event => println!("  {event:?}"),
                }
                match &event {
                    HarnessEvent::ApprovalRequest(ask) => {
                        let option = ask.options.iter().find(|o| o.decision == self.decision);
                        if let Some(option) = option.or(ask.options.first()) {
                            println!("> {}", option.label);
                            let sent = self.adapter.respond_approval(&ask.id, &option.id);
                            sent.expect("answer the approval");
                        }
                    }
                    HarnessEvent::QuestionRequest { id, questions } => {
                        let first = |q: &ec_harness::Question| Answer {
                            selected: q.options.iter().take(1).map(|o| o.label.clone()).collect(),
                            other: None,
                        };
                        let answers: Vec<_> = questions.iter().map(first).collect();
                        println!("> {answers:?}");
                        let sent = self.adapter.respond_question(id, Some(&answers));
                        sent.expect("answer the question");
                    }
                    _ => {}
                }
                found |= done(&event);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        found
    }

    fn turn(&mut self) {
        let ended = |e: &HarnessEvent| matches!(e, HarnessEvent::TurnEnded(_));
        if !self.until(180, ended) {
            println!("!! the turn didn't end in 180 s");
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let kind = args.next().and_then(|k| HarnessId::parse(&k));
    let kind = kind.expect("which harness: claude, codex, opencode, antigravity or acp");
    let mut cfg = SessionConfig::new(kind, ".");
    let mut steps = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("a value");
        match arg.as_str() {
            "--model" => cfg.model = Some(value()),
            "--mode" => cfg.mode = Some(value()),
            "--effort" => cfg.effort = Some(value()),
            "--binary" => cfg.binary = Some(value()),
            "--cwd" => cfg.cwd = value().into(),
            "--resume" => cfg.origin = Origin::Resume(SessionId(value())),
            "--fork" => cfg.origin = Origin::Fork(SessionId(value())),
            _ => steps.push(arg),
        }
    }
    let mut live = Live {
        adapter: adapter_for(kind, None),
        decision: Decision::Allow,
    };
    if steps.first().is_some_and(|s| s == "probe") {
        live.adapter.probe(cfg).expect("probe");
        live.until(30, |e| {
            matches!(e, HarnessEvent::Catalog(_) | HarnessEvent::Exited(_))
        });
        live.adapter.stop();
        return;
    }
    live.adapter.start(cfg).expect("start");
    let mut steering = None;
    for step in steps {
        println!("== {step}");
        let (verb, rest) = step.split_once(':').unwrap_or((&step, ""));
        let to = Some(rest).filter(|r| !r.is_empty());
        let a = &mut live.adapter;
        let sent = match verb {
            "allow" => {
                live.decision = Decision::Allow;
                continue;
            }
            "always" => {
                live.decision = Decision::AllowAlways;
                continue;
            }
            "deny" => {
                live.decision = Decision::Deny;
                continue;
            }
            "steer" => {
                steering = Some(rest.to_owned());
                continue;
            }
            "model" | "mode" | "effort" => {
                let sent = match verb {
                    "model" => a.set_model(to),
                    "mode" => a.set_mode(to),
                    _ => a.set_effort(to),
                };
                sent.expect("change the setting");
                live.until(4, |_| false);
                continue;
            }
            "rollback" => {
                a.rollback(rest.parse().expect("how many turns"))
                    .expect("rollback");
                let over = |e: &HarnessEvent| {
                    matches!(e, HarnessEvent::Rewound { .. } | HarnessEvent::Notice(_))
                };
                live.until(20, over);
                continue;
            }
            "stop" => {
                a.stop();
                live.until(1, |e| matches!(e, HarnessEvent::Exited(_)));
                continue;
            }
            "compact" => a.compact(),
            "interrupt" => {
                a.send_prompt(rest).expect("prompt");
                live.until(90, |e| {
                    matches!(e, HarnessEvent::Text { .. } | HarnessEvent::TurnEnded(_))
                });
                live.adapter.interrupt()
            }
            _ => a.send_prompt(&step),
        };
        if let Err(e) = sent {
            println!("!! {e}");
            continue;
        }
        if let Some(text) = steering.take() {
            live.until(90, |e| {
                matches!(e, HarnessEvent::Tool(_) | HarnessEvent::Text { .. })
            });
            live.adapter.steer(&text).expect("steer");
        }
        live.turn();
    }
    live.until(1, |_| false);
    println!("== capabilities: {:?}", live.adapter.capabilities());
    live.adapter.stop();
    live.until(1, |e| matches!(e, HarnessEvent::Exited(_)));
}
