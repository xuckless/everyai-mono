//! The command line. The two tables, commands and their flags, drive both the
//! parser and the help, so the two cannot disagree.

use std::path::PathBuf;

use ec_context::HarnessId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cmd {
    #[default]
    Tui,
    Run,
    Sessions,
    Handoff,
    Sync,
    Doctor,
    Help,
}

/// Every flag's value; each command reads the ones its table lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    pub harness: Option<HarnessId>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub binary: Option<String>,
    pub resume: Option<String>,
    pub cwd: Option<PathBuf>,
    pub no_sync: bool,
    pub json: bool,
    pub yes: bool,
    pub timeout: Option<u64>,
    pub all: bool,
    pub limit: Option<usize>,
    pub dry_run: bool,
    pub adopt: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// The help text to print.
    Help(String),
    Version,
    Call {
        cmd: Cmd,
        words: Vec<String>,
        opts: Box<Opts>,
    },
}

#[derive(Clone, Copy)]
struct Flag {
    long: &'static str,
    /// Empty when there is none.
    short: &'static str,
    /// What the value is called; empty for a switch.
    value: &'static str,
    help: &'static str,
    /// The error says what the value should have been.
    set: fn(&mut Opts, &str) -> Result<(), String>,
}

struct Command {
    cmd: Cmd,
    /// The first is shown; the rest work too. Empty for the interface.
    names: &'static [&'static str],
    args: &'static str,
    about: &'static str,
    /// The most words it takes.
    words: usize,
    flags: &'static [&'static [Flag]],
}

const fn flag(
    long: &'static str,
    short: &'static str,
    value: &'static str,
    help: &'static str,
    set: fn(&mut Opts, &str) -> Result<(), String>,
) -> Flag {
    Flag {
        long,
        short,
        value,
        help,
        set,
    }
}

fn number<T: std::str::FromStr + PartialOrd + From<u8>>(v: &str) -> Result<T, String> {
    v.parse()
        .ok()
        .filter(|n| *n >= T::from(1u8))
        .ok_or_else(|| "a whole number, 1 or more".to_owned())
}

const CWD: &[Flag] = &[flag("--cwd", "-C", "dir", "work in this folder", |o, v| {
    o.cwd = Some(v.into());
    Ok(())
})];
const HARNESS: Flag = flag(
    "--harness",
    "-H",
    "name",
    "claude, codex, opencode, antigravity or acp",
    |o, v| {
        o.harness = Some(
            HarnessId::parse(v)
                .ok_or_else(|| "claude, codex, opencode, antigravity or acp".to_owned())?,
        );
        Ok(())
    },
);
const JSON: Flag = flag(
    "--json",
    "",
    "",
    "print JSON, one object per line",
    |o, _| {
        o.json = true;
        Ok(())
    },
);
const SESSION: &[Flag] = &[
    HARNESS,
    flag(
        "--model",
        "-m",
        "name",
        "model, as the harness names it",
        |o, v| {
            o.model = Some(v.into());
            Ok(())
        },
    ),
    flag("--effort", "", "level", "reasoning effort", |o, v| {
        o.effort = Some(v.into());
        Ok(())
    }),
    flag(
        "--mode",
        "",
        "name",
        "the harness's own permission mode",
        |o, v| {
            o.mode = Some(v.into());
            Ok(())
        },
    ),
    flag(
        "--binary",
        "",
        "path",
        "program to run for the harness",
        |o, v| {
            o.binary = Some(v.into());
            Ok(())
        },
    ),
    flag(
        "--resume",
        "",
        "id",
        "continue an earlier session",
        |o, v| {
            o.resume = Some(v.into());
            Ok(())
        },
    ),
    flag(
        "--no-sync",
        "",
        "",
        "leave the context links alone",
        |o, _| {
            o.no_sync = true;
            Ok(())
        },
    ),
];
const RUN: &[Flag] = &[
    JSON,
    flag(
        "--yes",
        "-y",
        "",
        "allow what the harness asks to do",
        |o, _| {
            o.yes = true;
            Ok(())
        },
    ),
    flag(
        "--timeout",
        "",
        "seconds",
        "give up after this long",
        |o, v| {
            o.timeout = Some(number(v)?);
            Ok(())
        },
    ),
];
const SESSIONS: &[Flag] = &[
    flag(
        "--all",
        "",
        "",
        "every project, not only this one",
        |o, _| {
            o.all = true;
            Ok(())
        },
    ),
    flag(
        "--limit",
        "-n",
        "count",
        "how many to list (default 20)",
        |o, v| {
            o.limit = Some(number(v)?);
            Ok(())
        },
    ),
    HARNESS,
    JSON,
];
const HANDOFF: &[Flag] = &[HARNESS];
const SYNC: &[Flag] = &[
    flag(
        "--dry-run",
        "",
        "",
        "say what would change, change nothing",
        |o, _| {
            o.dry_run = true;
            Ok(())
        },
    ),
    flag(
        "--adopt",
        "",
        "",
        "move the harnesses' own skills and memory into the store",
        |o, _| {
            o.adopt = true;
            Ok(())
        },
    ),
];

const fn command(
    cmd: Cmd,
    names: &'static [&'static str],
    args: &'static str,
    words: usize,
    about: &'static str,
    flags: &'static [&'static [Flag]],
) -> Command {
    Command {
        cmd,
        names,
        args,
        about,
        words,
        flags,
    }
}

const COMMANDS: &[Command] = &[
    command(
        Cmd::Tui,
        &[],
        "[prompt…]",
        usize::MAX,
        "Open the interface, sending the prompt if given",
        &[SESSION, CWD],
    ),
    command(
        Cmd::Run,
        &["run"],
        "[prompt…]",
        usize::MAX,
        "Run one prompt and print the answer (also reads piped input)",
        &[SESSION, RUN, CWD],
    ),
    command(
        Cmd::Sessions,
        &["sessions", "recall"],
        "[words…]",
        usize::MAX,
        "List past sessions, newest first",
        &[SESSIONS, CWD],
    ),
    command(
        Cmd::Handoff,
        &["handoff"],
        "<session id>",
        1,
        "Print a brief of a session to hand to another agent",
        &[HANDOFF, CWD],
    ),
    command(
        Cmd::Sync,
        &["sync"],
        "",
        0,
        "Link skills, instructions and memory into each harness",
        &[SYNC, CWD],
    ),
    command(
        Cmd::Doctor,
        &["doctor", "status"],
        "",
        0,
        "Check harnesses, links and the terminal",
        &[CWD],
    ),
    command(Cmd::Help, &["help"], "[command]", 1, "Show help", &[]),
];

fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.names.contains(&name))
}

fn flags(command: &'static Command) -> impl Iterator<Item = &'static Flag> {
    command.flags.iter().flat_map(|group| group.iter())
}

fn lookup(command: &'static Command, name: &str) -> Option<&'static Flag> {
    flags(command).find(|f| f.long == name || (!f.short.is_empty() && f.short == name))
}

/// Edits (a swap of neighbours counts as one) from `a` to `b`.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            rows[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let mut best = (rows[i - 1][j] + 1)
                    .min(rows[i][j - 1] + 1)
                    .min(rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    best = best.min(rows[i - 2][j - 2] + 1);
                }
                best
            };
        }
    }
    rows[a.len()][b.len()]
}

fn closest(
    word: &str,
    among: impl Iterator<Item = &'static str>,
    within: usize,
) -> Option<&'static str> {
    among
        .map(|name| (distance(word, name), word.len().abs_diff(name.len()), name))
        .filter(|(d, ..)| *d <= within)
        .min()
        .map(|(.., name)| name)
}

fn command_names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().flat_map(|c| c.names.iter().copied())
}

fn unknown_flag(command: &'static Command, name: &str) -> String {
    let elsewhere: Vec<&str> = COMMANDS
        .iter()
        .filter(|c| lookup(c, name).is_some())
        .map(|c| c.names.first().copied().unwrap_or("everycode"))
        .collect();
    let hint = if !elsewhere.is_empty() {
        format!(" (it belongs to: {})", elsewhere.join(", "))
    } else if let Some(near) = closest(name, flags(command).map(|f| f.long), 2) {
        format!(" (did you mean {near}?)")
    } else {
        String::new()
    };
    format!("unknown flag {name}{hint}")
}

pub fn parse(args: &[String]) -> Result<Parsed, String> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());

    // The command is the first word that isn't a flag or a flag's value.
    let takes_value = |name: &str| {
        COMMANDS
            .iter()
            .any(|c| lookup(c, name).is_some_and(|f| !f.value.is_empty()))
    };
    let mut at = 0;
    while at < end && args[at].len() > 1 && args[at].starts_with('-') {
        at += 1 + usize::from(takes_value(&args[at]));
    }
    let named = (at < end).then(|| find(&args[at])).flatten();
    let command = named.unwrap_or(&COMMANDS[0]);

    for arg in &args[..end] {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help(help(named))),
            "-V" | "--version" => return Ok(Parsed::Version),
            _ => {}
        }
    }

    let mut opts = Box::<Opts>::default();
    let mut words = Vec::new();
    let mut rest = args[..end]
        .iter()
        .enumerate()
        .filter(|(i, _)| named.is_none() || *i != at)
        .map(|(_, a)| a.as_str());
    while let Some(arg) = rest.next() {
        if arg.len() < 2 || !arg.starts_with('-') {
            words.push(arg.to_owned());
            continue;
        }
        let (name, attached) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg, None),
        };
        let flag = lookup(command, name).ok_or_else(|| unknown_flag(command, name))?;
        let value = match (flag.value.is_empty(), attached) {
            (true, None) => "",
            (true, Some(_)) => return Err(format!("{name} takes no value")),
            (false, attached) => attached
                .or_else(|| rest.next().filter(|v| !v.starts_with('-')))
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| format!("{name} needs a value: {name} <{}>", flag.value))?,
        };
        (flag.set)(&mut opts, value)
            .map_err(|want| format!("bad value `{value}` for {name}: expected {want}"))?;
    }

    // A lone near miss of a command is a typo, not a prompt to pay for.
    if named.is_none()
        && end == args.len()
        && let [word] = words.as_slice()
        && word.chars().count() > 2
        && let Some(near) = closest(word, command_names(), 1)
    {
        return Err(format!(
            "unknown command `{word}` (did you mean `{near}`? to send it as a prompt: everycode -- {word})"
        ));
    }
    words.extend(args.iter().skip(end + 1).cloned());

    if words.len() > command.words {
        return Err(format!("unexpected argument `{}`", words[command.words]));
    }
    if command.cmd == Cmd::Help {
        let about = match words.first() {
            None => None,
            Some(word) => Some(find(word).ok_or_else(|| {
                let hint = closest(word, command_names(), 2)
                    .map_or(String::new(), |near| format!(" (did you mean `{near}`?)"));
                format!("unknown command `{word}`{hint}")
            })?),
        };
        return Ok(Parsed::Help(help(about)));
    }
    Ok(Parsed::Call {
        cmd: command.cmd,
        words,
        opts,
    })
}

/// Two columns, the second starting after the widest first.
fn columns(rows: &[(String, &str)]) -> String {
    let width = rows
        .iter()
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(left, right)| format!("  {left:width$}  {right}\n"))
        .collect()
}

/// The overview, or one command's page.
fn help(about: Option<&'static Command>) -> String {
    let command = about.unwrap_or(&COMMANDS[0]);
    let name = command
        .names
        .first()
        .map_or(String::new(), |n| format!(" {n}"));
    let flag_args = if command.flags.is_empty() {
        ""
    } else {
        " [flags]"
    };
    let mut text = format!(
        "{}.\n\nUsage: everycode{name}{flag_args} {}",
        command.about, command.args
    )
    .trim_end()
    .to_owned();
    text.push('\n');
    if let [_, aliases @ ..] = command.names
        && !aliases.is_empty()
    {
        text += &format!("Also: everycode {}\n", aliases.join(", "));
    }
    if about.is_none() {
        let rows: Vec<(String, &str)> = COMMANDS[1..]
            .iter()
            .map(|c| (format!("{} {}", c.names[0], c.args), c.about))
            .collect();
        text += &format!("\nCommands:\n{}", columns(&rows));
    }
    let mut rows: Vec<(String, &str)> = flags(command)
        .map(|f| {
            let short = if f.short.is_empty() {
                "    ".to_owned()
            } else {
                format!("{}, ", f.short)
            };
            let value = if f.value.is_empty() {
                String::new()
            } else {
                format!(" <{}>", f.value)
            };
            (format!("{short}{}{value}", f.long), f.help)
        })
        .collect();
    rows.push(("-h, --help".to_owned(), "show help"));
    if about.is_none() {
        rows.push(("-V, --version".to_owned(), "show the version"));
    }
    text += &format!("\nFlags:\n{}", columns(&rows));
    if about.is_none() {
        text += "\n`--` ends the flags. `everycode <command> --help` shows a command's own.\n";
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> Result<Parsed, String> {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        parse(&args)
    }

    fn call(cmd: Cmd, words: &[&str], set: fn(&mut Opts)) -> Parsed {
        let mut opts = Box::<Opts>::default();
        set(&mut opts);
        let words = words.iter().map(|w| w.to_string()).collect();
        Parsed::Call { cmd, words, opts }
    }

    #[test]
    fn lines_parse() {
        let none: fn(&mut Opts) = |_| {};
        let cases: Vec<(&str, Parsed)> = vec![
            ("", call(Cmd::Tui, &[], none)),
            ("fix the bug", call(Cmd::Tui, &["fix", "the", "bug"], none)),
            ("fix run", call(Cmd::Tui, &["fix", "run"], none)),
            ("run fix sync", call(Cmd::Run, &["fix", "sync"], none)),
            ("-- sync", call(Cmd::Tui, &["sync"], none)),
            ("-- --help", call(Cmd::Tui, &["--help"], none)),
            ("run -- -y --json", call(Cmd::Run, &["-y", "--json"], none)),
            ("run -", call(Cmd::Run, &["-"], none)),
            (
                "-H codex --model=a=b hi",
                call(Cmd::Tui, &["hi"], |o| {
                    o.harness = Some(HarnessId::Codex);
                    o.model = Some("a=b".into());
                }),
            ),
            (
                "-C sync sync --dry-run --adopt",
                call(Cmd::Sync, &[], |o| {
                    o.cwd = Some("sync".into());
                    o.dry_run = true;
                    o.adopt = true;
                }),
            ),
            (
                "--effort low run --mode plan --binary /x --resume id1 --no-sync --json -y --timeout 5 go",
                call(Cmd::Run, &["go"], |o| {
                    o.effort = Some("low".into());
                    o.mode = Some("plan".into());
                    o.binary = Some("/x".into());
                    o.resume = Some("id1".into());
                    o.no_sync = true;
                    o.json = true;
                    o.yes = true;
                    o.timeout = Some(5);
                }),
            ),
            (
                "recall login bug -n 3 --all --json",
                call(Cmd::Sessions, &["login", "bug"], |o| {
                    o.limit = Some(3);
                    o.all = true;
                    o.json = true;
                }),
            ),
            ("status", call(Cmd::Doctor, &[], none)),
            ("handoff abc", call(Cmd::Handoff, &["abc"], none)),
            (
                "--model a --model b",
                call(Cmd::Tui, &[], |o| o.model = Some("b".into())),
            ),
            ("--version", Parsed::Version),
            ("sync -V", Parsed::Version),
        ];
        for (line, want) in cases {
            assert_eq!(run(line), Ok(want), "{line}");
        }
    }

    #[test]
    fn mistakes_say_what_to_do() {
        for (line, part) in [
            ("--modle x", "did you mean --model?"),
            ("sync --dryrun", "did you mean --dry-run?"),
            ("sync --json", "it belongs to: run, sessions"),
            ("--frob", "unknown flag --frob"),
            ("-H codex -m=x run hi", "unknown flag -m=x"),
            ("sesions", "did you mean `sessions`?"),
            ("snyc", "did you mean `sync`?"),
            ("help sinc", "did you mean `sync`?"),
            ("-H gemini", "expected claude, codex"),
            ("--model", "--model needs a value"),
            ("--model --no-sync", "--model needs a value"),
            ("--model=", "--model needs a value"),
            ("--no-sync=1", "takes no value"),
            ("sessions -n 0", "1 or more"),
            ("run --timeout soon", "1 or more"),
            ("sync now", "unexpected argument `now`"),
            ("handoff a b", "unexpected argument `b`"),
        ] {
            let error = run(line).expect_err(line);
            assert!(error.contains(part), "{line}: {error}");
        }
    }

    #[test]
    fn help_lists_every_row_of_its_table() {
        for command in COMMANDS {
            let line = command
                .names
                .first()
                .map_or("--help".to_owned(), |n| format!("{n} --help"));
            let Ok(Parsed::Help(text)) = run(&line) else {
                panic!("{line}");
            };
            for f in flags(command) {
                assert!(
                    text.contains(f.long) && text.contains(f.help),
                    "{line}: {}",
                    f.long
                );
            }
        }
        let Ok(Parsed::Help(text)) = run("--help") else {
            panic!("overview");
        };
        for c in &COMMANDS[1..] {
            assert!(text.contains(c.about), "{text}");
        }
        assert_eq!(run("help run"), run("run -h"));
    }
}
