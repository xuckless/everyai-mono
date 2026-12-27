//! The `everycode` command.

mod args;
mod commands;
mod output;
mod run;

use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use ec_context::{HarnessId, HarnessPrefs, Prefs, Store, SyncAction, SyncOptions, sync};
use ec_harness::{Origin, SessionConfig, SessionId, adapter_for};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use args::{Cmd, Opts, Parsed};
use commands::{Output, Place};
use output::Paint;

const USAGE_ERROR: i32 = 2;

fn main() {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if let [watch, mark] = args.as_slice()
        && watch == ec_proc::WATCH
    {
        return ec_proc::watch(mark);
    }
    let output = match args::parse(&args) {
        Ok(Parsed::Help(text)) => Output {
            out: text,
            ..Output::default()
        },
        Ok(Parsed::Version) => Output {
            out: format!("everycode {}\n", env!("CARGO_PKG_VERSION")),
            ..Output::default()
        },
        Ok(Parsed::Call { cmd, words, opts }) => {
            call(cmd, words, *opts).unwrap_or_else(|(code, message)| Output {
                err: format!("everycode: {message}\n"),
                code,
                ..Output::default()
            })
        }
        Err(message) => Output {
            err: format!("everycode: {message}\nTry `everycode --help`.\n"),
            code: USAGE_ERROR,
            ..Output::default()
        },
    };
    let _ = io::stderr().write_all(output.err.as_bytes());
    let mut stdout = io::stdout().lock();
    let written = stdout
        .write_all(output.out.as_bytes())
        .and_then(|()| stdout.flush());
    let code = match written {
        // A closed pipe (`| head`) is the reader's choice.
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
            let _ = writeln!(io::stderr(), "everycode: can't write the output: {e}");
            run::FAILED
        }
        _ => output.code,
    };
    process::exit(code);
}

fn paint(stream: &impl IsTerminal) -> Paint {
    Paint(stream.is_terminal() && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()))
}

/// The error is the exit code and what to say.
type Failure = (i32, String);

fn call(cmd: Cmd, words: Vec<String>, opts: Opts) -> Result<Output, Failure> {
    let failed = |message: String| (run::FAILED, message);
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| failed("HOME is not set; everycode keeps its files under it".into()))?;
    let cwd = match &opts.cwd {
        Some(dir) => fs::canonicalize(dir)
            .ok()
            .filter(|d| d.is_dir())
            .ok_or_else(|| (USAGE_ERROR, format!("no such folder: {}", dir.display())))?,
        None => {
            env::current_dir().map_err(|e| failed(format!("can't tell the current folder: {e}")))?
        }
    };
    // Whatever runs from here on ends with this process, however that ends.
    let _guard = ec_proc::Guard::start()
        .map_err(|e| failed(format!("can't start the watcher that cleans up: {e}")))?;
    let place = Place {
        home,
        cwd,
        paint: paint(&io::stdout()),
    };
    match cmd {
        Cmd::Tui => tui(place, words, opts),
        Cmd::Run => headless(place, words, opts),
        Cmd::Sessions => Ok(commands::sessions(&place, &opts, &words)),
        Cmd::Handoff => commands::handoff(&place, &opts, &words).map_err(|m| {
            (
                if words.is_empty() {
                    USAGE_ERROR
                } else {
                    run::FAILED
                },
                m,
            )
        }),
        Cmd::Sync => Ok(commands::sync_links(&place, &opts)),
        Cmd::Doctor => Ok(commands::doctor(&place)),
        Cmd::Help => unreachable!("parsed into Parsed::Help"),
    }
}

fn tui(place: Place, words: Vec<String>, opts: Opts) -> Result<Output, Failure> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        let message = "the interface needs a terminal; use `everycode run` in scripts";
        return Err((USAGE_ERROR, message.into()));
    }
    ec_tui::run(ec_tui::Config {
        cwd: place.cwd,
        home: place.home,
        harness: opts.harness,
        overrides: HarnessPrefs {
            model: opts.model,
            effort: opts.effort,
            mode: opts.mode,
            binary: opts.binary,
        },
        prompt: (!words.is_empty()).then(|| words.join(" ")),
        resume: opts.resume,
        sync: !opts.no_sync,
    })
    .map_err(|e| (run::FAILED, e.to_string()))?;
    Ok(Output::default())
}

fn headless(place: Place, words: Vec<String>, opts: Opts) -> Result<Output, Failure> {
    let failed = |message: String| (run::FAILED, message);
    let mut prompt = words.join(" ");
    if !io::stdin().is_terminal() {
        let mut piped = Vec::new();
        io::stdin()
            .read_to_end(&mut piped)
            .map_err(|e| failed(format!("can't read the piped input: {e}")))?;
        let piped = String::from_utf8_lossy(&piped);
        if !piped.trim().is_empty() {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(&piped);
        }
    }
    if prompt.trim().is_empty() {
        return Err((
            USAGE_ERROR,
            "nothing to run: give a prompt or pipe one in".into(),
        ));
    }

    // Listening before the harness starts, so no Ctrl+C can orphan it.
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGTERM])
        .map_err(|e| failed(format!("can't listen for Ctrl+C: {e}")))?;

    let store = Store::resolve(&place.home, &place.cwd);
    if !opts.no_sync {
        let report = sync(&store, SyncOptions::default());
        for entry in report
            .entries
            .iter()
            .filter(|e| e.action == SyncAction::Error)
        {
            let _ = writeln!(
                io::stderr(),
                "everycode: couldn't link {}: {}",
                entry.path.display(),
                entry.detail
            );
        }
    }
    let prefs = Prefs::load(&store.global);
    let harness = opts
        .harness
        .or(prefs.last_harness)
        .unwrap_or(HarnessId::Claude);
    let saved = prefs.harness(harness);
    let mut cfg = SessionConfig::new(harness, place.cwd);
    cfg.origin = opts
        .resume
        .map_or(Origin::New, |id| Origin::Resume(SessionId(id)));
    cfg.model = opts.model.or(saved.model);
    cfg.effort = opts.effort.or(saved.effort);
    // The saved mode is left out: a permissive one picked in the interface
    // would let a script act without `--yes`.
    cfg.mode = opts.mode;
    cfg.binary = opts.binary.or(saved.binary);

    let options = run::Options {
        prompt,
        json: opts.json,
        yes: opts.yes,
        timeout: opts.timeout.map(Duration::from_secs),
        screen: io::stdout().is_terminal() && io::stderr().is_terminal(),
        paint: paint(&io::stderr()),
    };
    let mut adapter = adapter_for(harness, cfg.binary.as_deref());
    let code = run::run(
        adapter.as_mut(),
        cfg,
        &options,
        &mut || signals.pending().count() > 0,
        &mut io::stdout().lock(),
        &mut io::stderr(),
    );
    Ok(Output {
        code,
        ..Output::default()
    })
}
