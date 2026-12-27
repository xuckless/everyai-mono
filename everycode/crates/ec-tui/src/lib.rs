//! The terminal interface of everycode.
//!
//! `app` holds the state and does the work, `input` turns keys and mouse
//! into actions, `view` draws. A `session` is one conversation with a harness;
//! `transcript` lays it out. Slow work runs in `jobs`, so this thread only ever
//! folds events and draws.

pub mod action;
pub mod app;
pub mod ask;
pub mod banner;
pub mod board;
pub mod clip;
pub mod complete;
pub mod composer;
pub mod context_menu;
pub mod diff;
pub mod editor_exec;
pub mod git;
pub mod highlight;
pub mod info;
pub mod input;
pub mod jobs;
pub mod markdown;
pub mod menubar;
pub mod panel;
pub mod paste;
pub mod picker;
pub mod picture;
pub mod rail;
pub mod session;
pub mod tab;
pub mod terminal;
#[cfg(test)]
mod test_dir;
pub mod text;
pub mod theme;
pub mod transcript;
pub mod view;

use app::{App, Effect};
use ec_context::{HarnessId, HarnessPrefs};
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io::{self, IsTerminal, Stdout, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How everycode was started.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub cwd: PathBuf,
    pub home: PathBuf,
    /// `None` uses the harness of last time.
    pub harness: Option<HarnessId>,
    /// Given on the command line; wins over saved preferences.
    pub overrides: HarnessPrefs,
    /// Sent as soon as the interface is up.
    pub prompt: Option<String>,
    /// A session id of `harness` to open.
    pub resume: Option<String>,
    /// Refresh the context links in the background at start.
    pub sync: bool,
}

/// How often harnesses are listened to: often while they talk.
const BUSY: Duration = Duration::from_millis(25);
const IDLE: Duration = Duration::from_millis(100);
/// Spinners turn, and clocks tick, this often.
const TICK: Duration = Duration::from_millis(100);

pub fn run(cfg: Config) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "the interface needs a terminal; for scripts there is everycode run",
        ));
    }
    let ended = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
        signal_hook::flag::register(signal, ended.clone())?;
    }
    // Raw mode turns Ctrl+C into a key. While an editor or a sign-in has the
    // terminal it is a signal again, meant for them and not for us.
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::default())?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = terminal::leave(&mut io::stdout());
        hook(info);
    }));
    terminal::enter(&mut io::stdout())?;
    let mut app = App::new(
        cfg,
        theme::Theme::detect(),
        Arc::new(ec_harness::adapter_for),
    );
    let result = Terminal::new(CrosstermBackend::new(io::stdout()))
        .and_then(|mut term| event_loop(&mut term, &mut app, &ended));
    let left = terminal::leave(&mut io::stdout());
    app.shut_down();
    result.and(left)
}

/// Reads the terminal on a thread of its own. When the terminal is closed the
/// reader never comes back from its read; the main loop must, to stop the agents.
struct Input {
    events: Receiver<io::Result<Event>>,
    reading: Arc<Mutex<()>>,
    wanted: Arc<AtomicBool>,
}

impl Input {
    fn start() -> Self {
        let (tx, events) = mpsc::channel();
        let (reading, wanted) = (Arc::new(Mutex::new(())), Arc::new(AtomicBool::new(false)));
        let (turn, yields) = (reading.clone(), wanted.clone());
        std::thread::spawn(move || {
            loop {
                if yields.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let _turn = turn.lock();
                let next = match event::poll(IDLE) {
                    Ok(false) => continue,
                    Ok(true) => event::read(),
                    Err(e) => Err(e),
                };
                let failed = next.is_err();
                if tx.send(next).is_err() || failed {
                    return;
                }
            }
        });
        Self {
            events,
            reading,
            wanted,
        }
    }

    /// Run `f` while nothing here reads the terminal: another program has it.
    fn away<T>(&self, f: impl FnOnce() -> T) -> T {
        self.wanted.store(true, Ordering::SeqCst);
        let turn = self.reading.lock();
        let out = f();
        self.wanted.store(false, Ordering::SeqCst);
        drop(turn);
        out
    }

    /// The next event within `wait`.
    fn next(&self, wait: Duration) -> io::Result<Option<Event>> {
        match self.events.recv_timeout(wait) {
            Ok(event) => event.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

fn event_loop(
    term: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    ended: &AtomicBool,
) -> io::Result<()> {
    let mut dirty = true;
    let mut drawn = Instant::now();
    let mut title = String::new();
    let input = Input::start();
    while !app.quit && !ended.load(Ordering::Relaxed) {
        dirty |= app.poll();
        if dirty || (app.animating() && drawn.elapsed() >= TICK) {
            term.draw(|f| app.draw(f))?;
            drawn = Instant::now();
            dirty = false;
            if app.window_title() != title {
                title = app.window_title();
                ratatui::crossterm::execute!(
                    io::stdout(),
                    ratatui::crossterm::terminal::SetTitle(&title)
                )?;
            }
        }
        let mut wait = if app.animating() { BUSY } else { IDLE };
        // Everything typed so far, then one frame.
        while let Some(event) = input.next(wait)? {
            wait = Duration::ZERO;
            dirty |= match event {
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    app.on_key(k);
                    true
                }
                Event::Mouse(m) => app.on_mouse(m),
                Event::Paste(text) => {
                    app.on_paste(&text);
                    true
                }
                Event::Resize(..) => true,
                Event::FocusGained => std::mem::replace(&mut app.focused, true),
                Event::FocusLost => std::mem::replace(&mut app.focused, false),
                Event::Key(_) => false,
            };
            if app.quit || !app.effects.is_empty() {
                break;
            }
        }
        for effect in std::mem::take(&mut app.effects) {
            input.away(|| perform(effect, term, app));
            dirty = true;
        }
    }
    Ok(())
}

fn perform(effect: Effect, term: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut App) {
    let done = match effect {
        Effect::Notify(text) => {
            let mut out = io::stdout();
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            write!(out, "\x07\x1b]9;{text}\x07").and_then(|()| out.flush())
        }
        Effect::Edit(path, line) => editor_exec::edit_file(&path, line, term),
        Effect::Run(argv) => {
            let cwd = app.cur().session.cfg.cwd.clone();
            editor_exec::run_in_terminal(&argv, &cwd, term)
        }
        Effect::Draft => {
            let path =
                std::env::temp_dir().join(format!("everycode-prompt-{}.md", std::process::id()));
            std::fs::write(&path, app.cur().composer.text())
                .and_then(|()| editor_exec::edit_file(&path, None, term))
                .and_then(|()| std::fs::read_to_string(&path))
                .map(|text| {
                    app.tab().composer.set_text(text.trim_end());
                    let _ = std::fs::remove_file(&path);
                })
        }
    };
    if let Err(e) = done {
        app.fail(e.to_string());
    }
}
