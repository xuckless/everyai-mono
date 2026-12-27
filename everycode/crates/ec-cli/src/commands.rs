//! The commands that look something up and print it.

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ec_context::{
    Handoff, HarnessId, Prefs, RecallQuery, SessionSummary, Store, SyncAction, SyncOptions,
    detect_harnesses, handoff_packet, read_history, recall, sync,
};
use ec_tui::editor_exec;
use serde_json::json;

use crate::args::Opts;
use crate::output::{BOLD, DIM, GREEN, Paint, RED, YELLOW, line, width};

/// What a command prints, and its exit code.
#[derive(Debug, Default)]
pub struct Output {
    pub out: String,
    pub err: String,
    pub code: i32,
}

/// Where a command runs.
pub struct Place {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub paint: Paint,
}

const DEFAULT_LIMIT: usize = 20;
const TITLE_COLS: usize = 60;
const FOLDER_COLS: usize = 24;
const VERSION_TIMEOUT: Duration = Duration::from_secs(3);

/// `path` with the home folder written `~`.
fn tilde(home: &Path, path: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// How long ago, in the largest unit that fits.
fn age(now: u64, then: Option<u64>) -> String {
    const UNITS: [(u64, &str); 6] = [
        (365 * 86_400, "y"),
        (30 * 86_400, "mo"),
        (7 * 86_400, "w"),
        (86_400, "d"),
        (3600, "h"),
        (60, "m"),
    ];
    let Some(then) = then else {
        return "?".to_owned();
    };
    let secs = now.saturating_sub(then);
    UNITS
        .iter()
        .find(|(size, _)| secs >= *size)
        .map_or("now".to_owned(), |(size, unit)| {
            format!("{}{unit}", secs / size)
        })
}

/// Rows with each column as wide as its widest cell.
fn table(rows: &[Vec<String>], colors: &[&str], paint: Paint) -> String {
    let widths: Vec<usize> = (0..colors.len())
        .map(|i| rows.iter().map(|r| width(&r[i])).max().unwrap_or(0))
        .collect();
    let mut text = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let pad = if i + 1 < row.len() {
                " ".repeat(widths[i] - width(cell) + 2)
            } else {
                String::new()
            };
            if colors[i].is_empty() {
                text += cell;
            } else {
                text += &paint.on(colors[i], cell);
            }
            text += &pad;
        }
        text.push('\n');
    }
    text
}

pub fn sessions(place: &Place, opts: &Opts, words: &[String]) -> Output {
    let query = words.join(" ");
    let found = recall(
        &place.home,
        &RecallQuery {
            text: &query,
            harness: opts.harness,
            project: (!opts.all).then_some(place.cwd.as_path()),
            limit: opts.limit.unwrap_or(DEFAULT_LIMIT),
        },
    );
    let mut output = Output::default();
    if opts.json {
        for s in &found {
            let value = json!({
                "harness": s.harness.as_str(),
                "session_id": s.session_id,
                "cwd": s.cwd,
                "title": s.title,
                "updated": s.updated,
                "path": s.path,
            });
            output.out += &format!("{value}\n");
        }
    } else if found.is_empty() {
        let hint = if opts.all {
            ""
        } else {
            " for this project (--all looks everywhere)"
        };
        output.err = format!("No sessions found{hint}.\n");
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let rows: Vec<Vec<String>> = found.iter().map(|s| row(now, s)).collect();
        output.out = table(&rows, &[DIM, "", BOLD, "", DIM], place.paint);
    }
    output
}

fn row(now: u64, s: &SessionSummary) -> Vec<String> {
    let folder = s.cwd.as_deref().map_or("-".to_owned(), |c| {
        c.file_name()
            .unwrap_or(c.as_os_str())
            .to_string_lossy()
            .into_owned()
    });
    vec![
        age(now, s.updated),
        s.harness.as_str().to_owned(),
        line(&folder, FOLDER_COLS),
        line(&s.title, TITLE_COLS),
        line(&s.session_id, usize::MAX),
    ]
}

pub fn handoff(place: &Place, opts: &Opts, words: &[String]) -> Result<Output, String> {
    let id = words
        .first()
        .ok_or("which session? `everycode sessions` lists their ids")?;
    let all = RecallQuery {
        harness: opts.harness,
        limit: usize::MAX,
        ..RecallQuery::default()
    };
    let session = recall(&place.home, &all)
        .into_iter()
        .find(|s| s.session_id == *id)
        .ok_or_else(|| format!("no session `{id}`; `everycode sessions --all` lists them"))?;
    let items = read_history(&session).map_err(|e| format!("can't read that session: {e}"))?;
    let brief = handoff_packet(&Handoff {
        from: session.harness,
        title: &session.title,
        cwd: session.cwd.as_deref().unwrap_or(&place.cwd),
        items: &items,
        todos: &[],
        // OpenCode's is a database of every session, not a transcript to read.
        transcript: (session.harness != HarnessId::OpenCode).then_some(&session.path),
    });
    Ok(Output {
        out: format!("{}\n", brief.trim_end()),
        ..Output::default()
    })
}

/// How each outcome reads, done and in a dry run, in the order listed.
const ACTIONS: [(SyncAction, &str, &str, &str); 7] = [
    (SyncAction::Created, "linked", "would link", GREEN),
    (SyncAction::Adopted, "adopted", "would adopt", GREEN),
    (
        SyncAction::StaleRemoved,
        "removed stale",
        "would remove stale",
        YELLOW,
    ),
    (SyncAction::Kept, "kept", "kept", DIM),
    (SyncAction::Conflict, "conflict", "conflict", YELLOW),
    (SyncAction::Error, "failed", "failed", RED),
    (SyncAction::Ok, "already linked", "already linked", DIM),
];

pub fn sync_links(place: &Place, opts: &Opts) -> Output {
    let store = Store::resolve(&place.home, &place.cwd);
    let report = sync(
        &store,
        SyncOptions {
            dry_run: opts.dry_run,
            adopt: opts.adopt,
        },
    );
    let short = |p: &Path| tilde(&place.home, p);
    let mut text = String::new();
    let mut counts = Vec::new();
    for (action, done, would, color) in ACTIONS {
        let label = if opts.dry_run { would } else { done };
        let count = report.count(action);
        if count == 0 {
            continue;
        }
        counts.push(format!("{count} {label}"));
        // What was already right needs no line of its own.
        if action == SyncAction::Ok {
            continue;
        }
        for entry in report.entries.iter().filter(|e| e.action == action) {
            text += &format!("{}  {}", place.paint.on(color, label), short(&entry.path));
            if let Some(target) = &entry.target {
                text += &format!(" -> {}", short(target));
            }
            if !entry.detail.is_empty() {
                text += &place.paint.on(DIM, &format!("  ({})", entry.detail));
            }
            text.push('\n');
        }
    }
    text += &if counts.is_empty() {
        "Nothing to link yet.\n".to_owned()
    } else {
        format!("{}\n", counts.join(", "))
    };
    if opts.dry_run {
        text += "Dry run: nothing was changed.\n";
    }
    Output {
        out: text,
        code: i32::from(report.count(SyncAction::Error) > 0),
        ..Output::default()
    }
}

const INSTALL: [(HarnessId, &str); 5] = [
    (
        HarnessId::Claude,
        "npm install -g @anthropic-ai/claude-code",
    ),
    (HarnessId::Codex, "npm install -g @openai/codex"),
    (HarnessId::OpenCode, "npm install -g opencode-ai"),
    (
        HarnessId::Antigravity,
        "install Google Antigravity's command line, `agy`",
    ),
    (
        HarnessId::Acp,
        "pass --binary with any Agent Client Protocol agent",
    ),
];

const CLIPBOARD: [&str; 3] = ["wl-copy", "xclip", "pbcopy"];

fn on_path(program: &str) -> bool {
    // Joining an absolute path gives that path.
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// The first line of `<binary> --version`, if it answers in time.
fn version(binary: &Path) -> Option<String> {
    let (part, mut cmd) = ec_proc::Part::command(&binary.to_string_lossy());
    let mut child = cmd
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (send, receive) = mpsc::channel();
    // A thread, because a helper the program leaves behind can hold the pipe.
    thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.take(4096).read_to_end(&mut text);
        let _ = send.send(String::from_utf8_lossy(&text).into_owned());
    });
    let answer = receive.recv_timeout(VERSION_TIMEOUT).ok();
    part.end(&mut child, Duration::ZERO);
    answer?.lines().map(|l| line(l, 40)).find(|l| !l.is_empty())
}

pub fn doctor(place: &Place) -> Output {
    let store = Store::resolve(&place.home, &place.cwd);
    let prefs = Prefs::load(&store.global);
    let paint = place.paint;
    let short = |p: &Path| tilde(&place.home, p);

    // A binary chosen in the interface wins over the one on PATH.
    let found: Vec<(HarnessId, Option<PathBuf>)> = detect_harnesses(&place.home, None)
        .into_iter()
        .map(|d| {
            (
                d.id,
                prefs.harness(d.id).binary.map(PathBuf::from).or(d.binary),
            )
        })
        .collect();
    let versions: Vec<Option<String>> = thread::scope(|scope| {
        let asking: Vec<_> = found
            .iter()
            .map(|(_, binary)| scope.spawn(move || binary.as_deref().and_then(version)))
            .collect();
        asking
            .into_iter()
            .map(|t| t.join().ok().flatten())
            .collect()
    });
    let rows: Vec<Vec<String>> = found
        .iter()
        .zip(versions)
        .map(|((id, binary), version)| {
            let (state, detail) = match binary {
                Some(path) => (
                    version.unwrap_or_else(|| "no version".to_owned()),
                    short(path),
                ),
                None => {
                    let how = INSTALL
                        .iter()
                        .find(|(i, _)| i == id)
                        .map_or("", |(_, how)| how);
                    ("not found".to_owned(), how.to_owned())
                }
            };
            vec![format!("  {}", id.label()), state, detail]
        })
        .collect();

    let mut text = paint.on(BOLD, "Harnesses") + "\n" + &table(&rows, &["", "", DIM], paint);

    let report = sync(
        &store,
        SyncOptions {
            dry_run: true,
            adopt: false,
        },
    );
    let count = |a| report.count(a);
    text += &format!(
        "\n{}\n  {} linked, {} to link, {} stale, {} kept, {} conflicts, {} errors\n",
        paint.on(BOLD, "Links"),
        count(SyncAction::Ok),
        count(SyncAction::Created),
        count(SyncAction::StaleRemoved),
        count(SyncAction::Kept),
        count(SyncAction::Conflict),
        count(SyncAction::Error),
    );
    for entry in &report.entries {
        if matches!(entry.action, SyncAction::Conflict | SyncAction::Error) {
            text += &format!("  {}  ({})\n", short(&entry.path), entry.detail);
        }
    }

    let set = |var| env::var(var).ok().filter(|v: &String| !v.is_empty());
    let clipboard = CLIPBOARD.into_iter().find(|tool| on_path(tool));
    let facts = [
        ("global store", short(&store.global)),
        (
            "project store",
            store
                .repo
                .as_deref()
                .map_or("none (not in a git repository)".into(), short),
        ),
        ("TERM", set("TERM").unwrap_or_else(|| "unset".into())),
        (
            "COLORTERM",
            set("COLORTERM").unwrap_or_else(|| "unset".into()),
        ),
        (
            "clipboard",
            clipboard.map_or(
                "no tool; copying relies on the terminal (OSC 52)".into(),
                str::to_owned,
            ),
        ),
        (
            "editor",
            editor_exec::editor().unwrap_or_else(|| "none found; set EDITOR".into()),
        ),
    ];
    let rows: Vec<Vec<String>> = facts
        .into_iter()
        .map(|(name, value)| vec![format!("  {name}"), value])
        .collect();
    text += &format!(
        "\n{}\n{}",
        paint.on(BOLD, "Here"),
        table(&rows, &["", ""], paint)
    );

    Output {
        out: text,
        ..Output::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_and_short_paths() {
        for (secs, want) in [
            (0, "now"),
            (59, "now"),
            (60, "1m"),
            (7200, "2h"),
            (86_400, "1d"),
            (8 * 86_400, "1w"),
            (40 * 86_400, "1mo"),
            (800 * 86_400, "2y"),
        ] {
            assert_eq!(
                age(1_000_000_000, Some(1_000_000_000 - secs)),
                want,
                "{secs}"
            );
        }
        assert_eq!(age(5, Some(9)), "now");
        assert_eq!(age(5, None), "?");

        for (path, want) in [
            ("/home/a", "~"),
            ("/home/a/x/y", "~/x/y"),
            ("/home/ab", "/home/ab"),
            ("/etc", "/etc"),
        ] {
            assert_eq!(tilde(Path::new("/home/a"), Path::new(path)), want, "{path}");
        }
    }
}
