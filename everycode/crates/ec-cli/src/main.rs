//! `everycode` binary entry point (TODO §2.5/§4.1): sync/status/recall CLI,
//! a pre-launch context sync before the TUI, and a headless one-prompt mode.

use std::path::PathBuf;
use std::process;
use std::time::{Duration, Instant};

use ec_context::{
    ApplyReport, HarnessId, LinkAction, Manifest, Prefs, Store, apply_links, detect_harnesses,
    detect_skink, handoff_packet, plan_links, read_sessions, read_sessions_recent, search_sessions,
};
use ec_harness::{Effort, HarnessEvent, SessionConfig, adapter_for};

const USAGE: &str = "\
Usage: everycode [COMMAND] [FLAGS]

Commands:
  (none)      sync context links and open the TUI
  sync        create/verify context symlinks (--dry-run, --adopt)
  status      show store paths, detected harnesses, and link health
  recall      search past sessions (--harness X, --handoff, --recent N)
  headless    run one prompt without the TUI (also: --headless)

Flags (anywhere after the subcommand):
  --harness X    claude|codex|opencode|antigravity|acp (default claude)
  --model X      model override
  --effort X     low|medium|high|max
  --mode X       native harness mode override (default: harness's own)
  --binary X     harness binary override
  --prompt ...   prompt for headless mode
  --seed ...     seed prompt prepended to the first prompt
  --recent N     recall: only the N most recent sessions (--limit is an alias)
  --handoff      recall: print the handoff packet for the first match
  --dry-run      sync: report planned links without applying them
  --adopt        sync: adopt conflicting real files into the store
  -h, --help     show this help
  -V, --version  show version
";

/// The whole CLI surface as one explicit value: parse produces exactly one
/// of these, `run` dispatches on it. No mode flags scattered through `main`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cmd {
    Tui {
        harness: Option<HarnessId>,
        binary: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
        mode: Option<String>,
        seed_prompt: Option<String>,
    },
    Sync {
        dry_run: bool,
        adopt: bool,
    },
    Status,
    Recall {
        query: String,
        harness: Option<HarnessId>,
        handoff: bool,
        recent: Option<usize>,
    },
    Headless {
        harness: Option<HarnessId>,
        binary: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
        mode: Option<String>,
        seed_prompt: Option<String>,
        prompt: Option<String>,
    },
    Help,
    Version,
}

/// Subcommand words -> state. Add a command by adding a row here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sub {
    Tui,
    Sync,
    Status,
    Recall,
    Headless,
}

const SUBCOMMANDS: [(&str, Sub); 5] = [
    ("tui", Sub::Tui),
    ("sync", Sub::Sync),
    ("status", Sub::Status),
    ("recall", Sub::Recall),
    ("headless", Sub::Headless),
];

fn usage_err(msg: &str) -> String {
    format!("{msg}\n{USAGE}")
}

/// Pure argv -> `Cmd` (table of flag rows below). Flags may appear anywhere
/// after the subcommand; in `recall`, bare words join into the query.
fn parse_args(args: &[String]) -> Result<Cmd, String> {
    let mut sub: Option<Sub> = None;
    let mut headless_flag = false;
    let mut help = false;
    let mut version = false;
    let mut dry_run = false;
    let mut adopt = false;
    let mut handoff = false;
    let mut harness_opt: Option<HarnessId> = None;
    let mut binary: Option<String> = None;
    let mut model: Option<String> = None;
    let mut effort: Option<Effort> = None;
    let mut mode: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut seed: Option<String> = None;
    let mut recent: Option<usize> = None;
    let mut words: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        // Value-taking flags: the next argv entry is the value.
        if matches!(
            arg,
            "--harness"
                | "--model"
                | "--effort"
                | "--mode"
                | "--binary"
                | "--prompt"
                | "--seed"
                | "--recent"
                | "--limit"
        ) {
            let flag = arg.to_string();
            i += 1;
            let Some(value) = args.get(i) else {
                return Err(usage_err(&format!("missing value for {flag}")));
            };
            match flag.as_str() {
                "--harness" => {
                    harness_opt = Some(
                        HarnessId::parse(value)
                            .ok_or_else(|| usage_err(&format!("bad harness `{value}`")))?,
                    );
                }
                "--effort" => {
                    effort = Some(
                        Effort::parse(value)
                            .ok_or_else(|| usage_err(&format!("bad effort `{value}`")))?,
                    );
                }
                "--mode" => {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        return Err(usage_err("bad mode `` (empty)"));
                    }
                    mode = Some(trimmed.to_owned());
                }
                "--recent" | "--limit" => {
                    recent = Some(value.parse::<usize>().map_err(|_| {
                        usage_err(&format!(
                            "bad value for {flag}: `{value}` (expected a number)"
                        ))
                    })?);
                }
                "--model" => model = Some(value.clone()),
                "--binary" => binary = Some(value.clone()),
                "--prompt" => prompt = Some(value.clone()),
                "--seed" => seed = Some(value.clone()),
                _ => unreachable!("flag set checked above"),
            }
        } else {
            match arg {
                "-h" | "--help" => help = true,
                "-V" | "--version" => version = true,
                "--headless" => headless_flag = true,
                "--dry-run" => dry_run = true,
                "--adopt" => adopt = true,
                "--handoff" => handoff = true,
                _ if arg.starts_with('-') => {
                    return Err(usage_err(&format!("unknown flag {arg}")));
                }
                _ if sub == Some(Sub::Recall) => words.push(arg.to_string()),
                _ if sub.is_none() => match SUBCOMMANDS.iter().find(|(name, _)| *name == arg) {
                    Some((_, s)) => sub = Some(*s),
                    None => return Err(usage_err(&format!("unknown command {arg}"))),
                },
                _ => return Err(usage_err(&format!("unexpected argument {arg}"))),
            }
        }
        i += 1;
    }

    if help {
        return Ok(Cmd::Help);
    }
    if version {
        return Ok(Cmd::Version);
    }

    // No subcommand word: `--headless` selects headless, otherwise the TUI.
    let sub = sub.unwrap_or(if headless_flag {
        Sub::Headless
    } else {
        Sub::Tui
    });
    Ok(match sub {
        Sub::Tui => Cmd::Tui {
            harness: harness_opt,
            binary,
            model,
            effort,
            mode,
            seed_prompt: seed,
        },
        Sub::Sync => Cmd::Sync { dry_run, adopt },
        Sub::Status => Cmd::Status,
        Sub::Recall => Cmd::Recall {
            query: words.join(" "),
            harness: harness_opt,
            handoff,
            recent,
        },
        Sub::Headless => Cmd::Headless {
            harness: harness_opt,
            binary,
            model,
            effort,
            mode,
            seed_prompt: seed,
            prompt,
        },
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse_args(&args) {
        Ok(Cmd::Help) => {
            print!("{USAGE}");
            0
        }
        Ok(Cmd::Version) => {
            println!("everycode {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Ok(cmd) => match run(cmd) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("everycode: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("{e}");
            2
        }
    };
    process::exit(code);
}

fn run(cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Tui {
            harness,
            binary,
            model,
            effort,
            mode,
            seed_prompt,
        } => {
            let (store, _home, cwd) = ensured_store()?;
            apply_links(&store, &plan_links(&store), false).map_err(|e| e.to_string())?;
            let prefs = Prefs::load(&store.global);
            let harness = harness
                .or_else(|| prefs.last_harness_id())
                .unwrap_or(HarnessId::Claude);
            let mode = mode.or_else(|| prefs.mode_for(harness).map(str::to_owned));
            let model = model.or_else(|| prefs.model_for(harness).map(str::to_owned));
            let effort = effort.or_else(|| prefs.effort_for(harness).and_then(Effort::parse));
            ec_tui::run(ec_tui::TuiConfig {
                cwd,
                harness,
                binary,
                model,
                effort,
                mode,
                seed_prompt,
            })
            .map_err(|e| e.to_string())
        }
        Cmd::Sync { dry_run, adopt } => cmd_sync(dry_run, adopt),
        Cmd::Status => cmd_status(),
        Cmd::Recall {
            query,
            harness,
            handoff,
            recent,
        } => cmd_recall(&query, harness, handoff, recent),
        Cmd::Headless {
            harness,
            binary,
            model,
            effort,
            mode,
            seed_prompt,
            prompt,
        } => cmd_headless(harness, binary, model, effort, mode, seed_prompt, prompt),
        // Handled in `main` before dispatch.
        Cmd::Help | Cmd::Version => Ok(()),
    }
}

#[allow(deprecated)]
fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// (store, home, cwd) resolved, with the canonical store created.
fn ensured_store() -> Result<(Store, PathBuf, PathBuf), String> {
    let home = home_dir();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let store = Store::resolve(&home, &cwd);
    store.ensure().map_err(|e| e.to_string())?;
    Ok((store, home, cwd))
}

fn action_label(action: LinkAction) -> &'static str {
    match action {
        LinkAction::Ok => "OK",
        LinkAction::Create => "CREATE",
        LinkAction::Adopt => "ADOPT",
        LinkAction::Broken => "BROKEN",
        LinkAction::Conflict => "CONFLICT",
    }
}

fn print_report(report: &ApplyReport) {
    println!(
        "created={} adopted={} fixed_broken={} skipped_conflict={}",
        report.created, report.adopted, report.fixed_broken, report.skipped_conflict
    );
}

fn cmd_sync(dry_run: bool, adopt: bool) -> Result<(), String> {
    let (store, _home, _cwd) = ensured_store()?;
    let plans = plan_links(&store);
    let (mut ok, mut create, mut adopt_n, mut broken, mut conflict) = (0, 0, 0, 0, 0);
    for plan in &plans {
        println!(
            "{} {} {} -> {}",
            action_label(plan.action),
            plan.category,
            plan.target.display(),
            plan.source.display()
        );
        match plan.action {
            LinkAction::Ok => ok += 1,
            LinkAction::Create => create += 1,
            LinkAction::Adopt => adopt_n += 1,
            LinkAction::Broken => broken += 1,
            LinkAction::Conflict => conflict += 1,
        }
    }
    println!(
        "summary: total={} ok={ok} create={create} adopt={adopt_n} broken={broken} conflict={conflict}",
        plans.len()
    );
    if dry_run {
        println!("(dry-run: no changes)");
        return Ok(());
    }
    let report = apply_links(&store, &plans, adopt).map_err(|e| e.to_string())?;
    print_report(&report);
    Ok(())
}

fn cmd_status() -> Result<(), String> {
    let home = home_dir();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let store = Store::resolve(&home, &cwd);

    println!("global: {}", store.global.display());
    println!(
        "repo: {}",
        store
            .repo
            .as_ref()
            .map_or("-".to_string(), |p| p.display().to_string())
    );
    println!(
        "git root: {}",
        store
            .repo_root
            .as_ref()
            .map_or("-".to_string(), |p| p.display().to_string())
    );

    println!("harness  present  binary  config");
    for detected in detect_harnesses(&home, None) {
        println!(
            "{}  {}  {}  {}",
            detected.id.as_str(),
            if detected.present { "yes" } else { "no" },
            detected
                .binary
                .as_ref()
                .map_or("-".to_string(), |p| p.display().to_string()),
            detected.config_dir.display()
        );
    }
    println!(
        "skink: {}",
        detect_skink(None).map_or("not found".to_string(), |p| p.display().to_string())
    );

    let plans = plan_links(&store);
    let (mut ok, mut create, mut adopt, mut broken, mut conflict) = (0, 0, 0, 0, 0);
    for plan in &plans {
        match plan.action {
            LinkAction::Ok => ok += 1,
            LinkAction::Create => create += 1,
            LinkAction::Adopt => adopt += 1,
            LinkAction::Broken => broken += 1,
            LinkAction::Conflict => conflict += 1,
        }
    }
    println!(
        "links: ok={ok} create={create} adopt={adopt} broken={broken} conflict={conflict} total={}",
        plans.len()
    );

    for dir in [&store.global].into_iter().chain(store.repo.iter()) {
        let path = dir.join("manifest.toml");
        if path.is_file() {
            let manifest = Manifest::load(&path).map_err(|e| e.to_string())?;
            println!(
                "manifest {}: ignore={}",
                path.display(),
                manifest.ignore.len()
            );
        }
    }
    Ok(())
}

fn cmd_recall(
    query: &str,
    harness: Option<HarnessId>,
    handoff: bool,
    recent: Option<usize>,
) -> Result<(), String> {
    let home = home_dir();
    let sessions = match recent {
        Some(n) => read_sessions_recent(&home, n),
        None => read_sessions(&home),
    };
    let results = search_sessions(&sessions, query, harness);
    if handoff {
        return match results.first() {
            Some(first) => {
                println!("{}", handoff_packet(first));
                Ok(())
            }
            None => Err("no sessions match".to_string()),
        };
    }
    if results.is_empty() {
        println!("no matching sessions");
        return Ok(());
    }
    for s in &results {
        println!(
            "{} {} {} {}",
            s.harness.as_str(),
            s.session_id,
            s.timestamp.as_deref().unwrap_or("-"),
            s.title
        );
        if let Some(repo) = &s.repo {
            println!("  {repo}");
        }
    }
    Ok(())
}

fn cmd_headless(
    harness: Option<HarnessId>,
    binary: Option<String>,
    model: Option<String>,
    effort: Option<Effort>,
    mode: Option<String>,
    seed_prompt: Option<String>,
    prompt: Option<String>,
) -> Result<(), String> {
    let (store, home, cwd) = ensured_store()?;
    let prefs = Prefs::load(&store.global);
    let harness = harness
        .or_else(|| prefs.last_harness_id())
        .unwrap_or(HarnessId::Claude);
    let mode = mode.or_else(|| prefs.mode_for(harness).map(str::to_owned));
    let model = model.or_else(|| prefs.model_for(harness).map(str::to_owned));
    let effort = effort.or_else(|| prefs.effort_for(harness).and_then(Effort::parse));
    let report = apply_links(&store, &plan_links(&store), false).map_err(|e| e.to_string())?;
    print_report(&report);

    let detected = detect_harnesses(&home, None)
        .into_iter()
        .find(|d| d.id == harness);
    let detected_binary = detected.and_then(|d| d.binary);
    let Some(binary_display) = binary
        .clone()
        .or_else(|| detected_binary.as_ref().map(|p| p.display().to_string()))
    else {
        return Err(format!("harness binary not found: {}", harness.as_str()));
    };

    let Some(prompt) = prompt else {
        println!("headless ok: {} {binary_display}", harness.as_str());
        return Ok(());
    };

    let mut adapter = adapter_for(harness, binary.as_deref());
    let mut cfg = SessionConfig::new(harness, cwd);
    cfg.model = model;
    cfg.effort = effort;
    cfg.mode = mode;
    cfg.seed_prompt = seed_prompt;
    cfg.binary = binary;
    let handle = adapter.start_session(cfg).map_err(|e| e.to_string())?;
    let mut session_id = handle.id.clone();
    adapter
        .send_prompt(&session_id, &prompt)
        .map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let mut done = false;
        for event in adapter.poll_events() {
            match event {
                HarnessEvent::Text { text } | HarnessEvent::Reasoning { text } => {
                    println!("{}", short(&text))
                }
                HarnessEvent::ToolCall { title, status, .. } => println!("tool {title} [{status}]"),
                HarnessEvent::ToolResult { output, .. } => println!("{}", short(&output)),
                HarnessEvent::Usage(u) => println!(
                    "usage in={} out={} cached={} cost={}",
                    u.prompt_tokens,
                    u.completion_tokens,
                    u.cached_tokens,
                    u.cost_usd.map_or("-".to_string(), |c| c.to_string())
                ),
                HarnessEvent::ApprovalRequest { id, title, .. } => {
                    println!("approval {id}: {title}")
                }
                HarnessEvent::Done { stop } => {
                    println!("done {stop}");
                    done = true;
                }
                HarnessEvent::Error { message } => return Err(message),
                HarnessEvent::Notice { message } => println!("{}", short(&message)),
                HarnessEvent::SessionStarted { id } => {
                    println!("started {id}");
                    session_id = id;
                }
                HarnessEvent::Catalog {
                    models,
                    modes,
                    commands,
                    config_options,
                } => println!(
                    "catalog models={} modes={} commands={} config_options={}",
                    models.len(),
                    modes.len(),
                    commands.len(),
                    config_options.len()
                ),
                HarnessEvent::RateLimits { windows } => {
                    for w in windows {
                        println!(
                            "rate-limit {} used={:.0}% resets={}",
                            w.label,
                            w.used_percent,
                            w.resets_at.as_deref().unwrap_or("-")
                        );
                    }
                }
                HarnessEvent::UserInputRequest { id, questions } => {
                    println!("user-input {id}: {} question(s)", questions.len())
                }
                HarnessEvent::Compacted {} => println!("compacted"),
                HarnessEvent::Rewound { turns } => println!("rewound {turns}"),
                HarnessEvent::ModeChanged { .. } | HarnessEvent::ModelChanged { .. } => {}
            }
        }
        if done {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = adapter.interrupt(&session_id);
            return Err("headless timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One-line cap for headless event printing (command lists, tool output).
fn short(s: &str) -> String {
    let mut out: String = s.chars().take(200).collect();
    if s.chars().count() > 200 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Cmd, String> {
        parse_args(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    fn tui() -> Cmd {
        Cmd::Tui {
            harness: None,
            binary: None,
            model: None,
            effort: None,
            mode: None,
            seed_prompt: None,
        }
    }

    fn headless() -> Cmd {
        Cmd::Headless {
            harness: None,
            binary: None,
            model: None,
            effort: None,
            mode: None,
            seed_prompt: None,
            prompt: None,
        }
    }

    #[test]
    fn parse_table() {
        let cases: Vec<(&str, Vec<&str>, Cmd)> = vec![
            ("no args defaults to tui", vec![], tui()),
            (
                "tui flags before any subcommand",
                vec![
                    "--harness",
                    "opencode",
                    "--model",
                    "m1",
                    "--effort",
                    "high",
                    "--mode",
                    "plan",
                    "--binary",
                    "/bin/oc",
                    "--seed",
                    "hi",
                ],
                Cmd::Tui {
                    harness: Some(HarnessId::OpenCode),
                    binary: Some("/bin/oc".into()),
                    model: Some("m1".into()),
                    effort: Some(Effort::High),
                    mode: Some("plan".into()),
                    seed_prompt: Some("hi".into()),
                },
            ),
            (
                "explicit tui word",
                vec!["tui", "--effort", "low"],
                Cmd::Tui {
                    harness: None,
                    binary: None,
                    model: None,
                    effort: Some(Effort::Low),
                    mode: None,
                    seed_prompt: None,
                },
            ),
            ("version long", vec!["--version"], Cmd::Version),
            ("version short", vec!["-V"], Cmd::Version),
            ("help long", vec!["--help"], Cmd::Help),
            ("help short", vec!["-h"], Cmd::Help),
            ("help after subcommand", vec!["sync", "--help"], Cmd::Help),
            (
                "sync bare",
                vec!["sync"],
                Cmd::Sync {
                    dry_run: false,
                    adopt: false,
                },
            ),
            (
                "sync flags",
                vec!["sync", "--dry-run", "--adopt"],
                Cmd::Sync {
                    dry_run: true,
                    adopt: true,
                },
            ),
            (
                "sync flags reversed",
                vec!["sync", "--adopt", "--dry-run"],
                Cmd::Sync {
                    dry_run: true,
                    adopt: true,
                },
            ),
            ("status bare", vec!["status"], Cmd::Status),
            (
                "recall bare",
                vec!["recall"],
                Cmd::Recall {
                    query: String::new(),
                    harness: None,
                    handoff: false,
                    recent: None,
                },
            ),
            (
                "recall words join + flags anywhere",
                vec![
                    "recall",
                    "fix",
                    "the",
                    "bug",
                    "--harness",
                    "codex",
                    "--handoff",
                    "--recent",
                    "5",
                ],
                Cmd::Recall {
                    query: "fix the bug".into(),
                    harness: Some(HarnessId::Codex),
                    handoff: true,
                    recent: Some(5),
                },
            ),
            (
                "recall --limit alias, flag before query",
                vec!["recall", "--limit", "3", "q"],
                Cmd::Recall {
                    query: "q".into(),
                    harness: None,
                    handoff: false,
                    recent: Some(3),
                },
            ),
            (
                "recall explicit claude filter preserved",
                vec!["recall", "--harness", "claude", "q"],
                Cmd::Recall {
                    query: "q".into(),
                    harness: Some(HarnessId::Claude),
                    handoff: false,
                    recent: None,
                },
            ),
            ("headless flag, no prompt", vec!["--headless"], headless()),
            (
                "headless flag + prompt",
                vec!["--headless", "--prompt", "hello"],
                Cmd::Headless {
                    harness: None,
                    binary: None,
                    model: None,
                    effort: None,
                    mode: None,
                    seed_prompt: None,
                    prompt: Some("hello".into()),
                },
            ),
            (
                "headless subcommand + flags",
                vec![
                    "headless",
                    "--prompt",
                    "hi",
                    "--seed",
                    "s",
                    "--effort",
                    "low",
                    "--mode",
                    "never",
                    "--harness",
                    "codex",
                ],
                Cmd::Headless {
                    harness: Some(HarnessId::Codex),
                    binary: None,
                    model: None,
                    effort: Some(Effort::Low),
                    mode: Some("never".into()),
                    seed_prompt: Some("s".into()),
                    prompt: Some("hi".into()),
                },
            ),
        ];
        for (name, args, want) in cases {
            assert_eq!(p(&args), Ok(want), "{name}");
        }
    }

    #[test]
    fn parse_errors() {
        let cases: Vec<(&str, Vec<&str>)> = vec![
            ("unknown flag", vec!["--bogus"]),
            ("unknown short flag", vec!["-x"]),
            ("unknown command", vec!["frobnicate"]),
            (
                "bad harness (gemini is not a harness)",
                vec!["sync", "--harness", "gemini"],
            ),
            (
                "bad harness on recall",
                vec!["recall", "--harness", "bogus"],
            ),
            ("bad effort", vec!["--effort", "turbo"]),
            ("empty mode", vec!["--mode", ""]),
            ("missing model value", vec!["--model"]),
            ("missing prompt value", vec!["headless", "--prompt"]),
            ("missing recent value", vec!["recall", "--recent"]),
            ("recent non-number", vec!["recall", "--recent", "many"]),
            ("recent negative", vec!["recall", "--recent", "-1"]),
            ("limit non-number", vec!["recall", "--limit", "1.5"]),
            ("extra positional after sync", vec!["sync", "extra"]),
            ("extra positional after status", vec!["status", "extra"]),
        ];
        for (name, args) in cases {
            let err = p(&args).expect_err(name);
            assert!(
                err.contains("Usage:"),
                "{name}: error should carry usage, got:\n{err}"
            );
        }
    }
}
