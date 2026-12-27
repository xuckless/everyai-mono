//! The brief that carries a conversation to another harness.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::history::{HistoryItem, clip, start_of};
use crate::store::HarnessId;

pub struct Handoff<'a> {
    pub from: HarnessId,
    pub title: &'a str,
    pub cwd: &'a Path,
    pub items: &'a [HistoryItem],
    pub todos: &'a [String],
    /// Where the full transcript is, if the next agent could read it.
    pub transcript: Option<&'a Path>,
}

/// The size aimed for, in bytes. Only the steps in the middle give way to it.
const PACKET_CAP: usize = 12 * 1024;
const GOAL_CAP: usize = 1500;
const LAST_USER_CAP: usize = 2000;
const LAST_AGENT_CAP: usize = 4000;
const LINE_CAP: usize = 240;
const LIST_CAP: usize = 1200;

/// A request and what came of it.
#[derive(Default)]
struct Turn<'a> {
    request: &'a str,
    reply: &'a str,
    /// (name, summary, failed)
    calls: Vec<(&'a str, &'a str, bool)>,
}

/// Compact Markdown: the goal, what was done, files touched, open todos, the
/// working tree, and the last exchange in full.
pub fn handoff_packet(h: &Handoff) -> String {
    let turns = turns(h.items);
    let mut out = format!(
        "# Handoff from {}\n\nYou are taking over this conversation. Check the files before relying on what it says about them.\n\n- Title: {}\n- Directory: {}\n",
        h.from.label(),
        one_line(h.title),
        h.cwd.display()
    );
    if let Some(path) = h.transcript {
        out.push_str(&format!("- Full transcript: {}\n", path.display()));
    }
    let tree = git_status(h.cwd);
    if let Some((branch, _)) = &tree {
        out.push_str(&format!("- Branch: {branch}\n"));
    }

    let (last, earlier) = match turns.split_last() {
        Some((last, earlier)) => (Some(last), earlier),
        None => (None, &[][..]),
    };
    if let Some(first) = earlier.first() {
        section(&mut out, "Goal", &clip(first.request, GOAL_CAP));
    }

    let mut after = String::new();
    section(&mut after, "Files touched", &list(files_touched(h)));
    section(
        &mut after,
        "Open todos",
        &list(h.todos.iter().map(|t| one_line(t))),
    );
    if let Some((_, changes)) = tree {
        section(&mut after, "Uncommitted changes", &list(changes));
    }
    if let Some(last) = last {
        section(&mut after, "Last exchange", &exchange(last));
    }

    // The steps in between get the room that is left, newest first.
    let mut room = PACKET_CAP.saturating_sub(out.len() + after.len() + 100);
    let mut steps: Vec<String> = Vec::new();
    for turn in earlier.iter().rev() {
        let reply = match turn.reply {
            "" => "(stopped before a reply)".to_owned(),
            text => one_line(text),
        };
        let step = format!("- {}\n  → {reply}", one_line(turn.request));
        if step.len() + 1 > room {
            steps.push(format!(
                "- ({} earlier requests)",
                earlier.len() - steps.len()
            ));
            break;
        }
        room -= step.len() + 1;
        steps.push(step);
    }
    steps.reverse();
    section(&mut out, "What was done", &steps.join("\n"));
    out + &after
}

fn turns(items: &[HistoryItem]) -> Vec<Turn<'_>> {
    let mut turns: Vec<Turn> = Vec::new();
    for item in items {
        if let HistoryItem::User(request) = item {
            turns.push(Turn {
                request,
                ..Turn::default()
            });
        } else if let Some(turn) = turns.last_mut() {
            match item {
                HistoryItem::Agent(text) => turn.reply = text,
                HistoryItem::Tool {
                    name,
                    summary,
                    failed,
                    ..
                } => turn.calls.push((name, summary, *failed)),
                _ => {}
            }
        }
    }
    turns
}

fn exchange(turn: &Turn) -> String {
    let mut text = format!("**User:**\n\n{}\n", clip(turn.request, LAST_USER_CAP));
    if !turn.calls.is_empty() {
        let skipped = turn.calls.len().saturating_sub(8);
        text.push_str(&format!("\n**Last steps** (of {}):\n", turn.calls.len()));
        for (name, summary, failed) in &turn.calls[skipped..] {
            let mark = if *failed { " (failed)" } else { "" };
            text.push_str(&format!("- {name}: {}{mark}\n", one_line(summary)));
        }
    }
    match turn.reply {
        "" => text.push_str("\nNo reply yet: this request is still open."),
        reply => {
            text.push_str("\n**Agent:**\n\n");
            text.push_str(&clip(reply, LAST_AGENT_CAP));
        }
    }
    text
}

/// Tools that write files, by the harnesses' names for them.
const EDITORS: &[&str] = &[
    "edit",
    "write",
    "multiedit",
    "notebookedit",
    "patch",
    "apply_patch",
    "create_file",
    "write_file",
    "edit_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
];

fn files_touched(h: &Handoff) -> BTreeSet<String> {
    h.items
        .iter()
        .filter_map(|item| match item {
            HistoryItem::Tool {
                name,
                summary,
                failed: false,
                ..
            } if EDITORS.contains(&name.to_lowercase().as_str()) && !summary.is_empty() => {
                let path = Path::new(summary);
                let path = path.strip_prefix(h.cwd).unwrap_or(path);
                Some(one_line(&path.to_string_lossy()))
            }
            _ => None,
        })
        .collect()
}

fn section(out: &mut String, name: &str, body: &str) {
    if !body.is_empty() {
        out.push_str(&format!("\n## {name}\n\n{}\n", body.trim_end()));
    }
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().collect();
    let mut text = String::new();
    for (i, item) in items.iter().enumerate() {
        if text.len() + item.len() > LIST_CAP {
            text.push_str(&format!("- and {} more\n", items.len() - i));
            break;
        }
        text.push_str(&format!("- {item}\n"));
    }
    text
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match start_of(&line, LINE_CAP) {
        cut if cut.len() < line.len() => format!("{cut}…"),
        _ => line,
    }
}

/// The branch (with its distance from upstream) and the changed files.
fn git_status(cwd: &Path) -> Option<(String, Vec<String>)> {
    let output = Command::new("git")
        .args(["--no-optional-locks", "status", "--short", "--branch"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let branch = lines.next()?.trim_start_matches("## ").to_owned();
    Some((branch, lines.map(str::to_owned).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git, temp_dir, write};

    fn tool(name: &str, summary: &str, failed: bool) -> HistoryItem {
        HistoryItem::Tool {
            name: name.into(),
            summary: summary.into(),
            output: "out".into(),
            failed,
        }
    }

    fn user(text: &str) -> HistoryItem {
        HistoryItem::User(text.into())
    }

    fn agent(text: &str) -> HistoryItem {
        HistoryItem::Agent(text.into())
    }

    #[test]
    fn says_what_the_next_agent_needs() {
        let repo = temp_dir("handoff");
        git(&repo, &["init", "-q", "-b", "topic"]);
        write(&repo.join("new.rs"), "");
        let source = repo.join("src/lex.rs");
        let items = [
            user("Make the lexer faster"),
            tool("Bash", "cargo bench", false),
            agent("Profiling it first."),
            tool("Edit", &source.to_string_lossy(), false),
            tool("write", "src/table.rs", false),
            tool("Edit", "src/refused.rs", true),
            agent("It is twice as fast."),
            user("Now document it"),
            tool("Bash", "cargo doc", true),
        ];
        let transcript = Path::new("/logs/s1.jsonl");
        let mut handoff = Handoff {
            from: HarnessId::Claude,
            title: "Lexer speed",
            cwd: &repo,
            items: &items,
            todos: &["Write the README part".into()],
            transcript: Some(transcript),
        };
        let packet = handoff_packet(&handoff);
        let expected = [
            "# Handoff from Claude Code\n",
            "- Title: Lexer speed\n",
            "- Full transcript: /logs/s1.jsonl\n",
            "- Branch: No commits yet on topic\n",
            "\n## Goal\n\nMake the lexer faster\n",
            "\n## What was done\n\n- Make the lexer faster\n  → It is twice as fast.\n",
            "\n## Files touched\n\n- src/lex.rs\n- src/table.rs\n",
            "\n## Open todos\n\n- Write the README part\n",
            "\n## Uncommitted changes\n\n- ?? new.rs\n",
            "\n## Last exchange\n\n**User:**\n\nNow document it\n",
            "- Bash: cargo doc (failed)\n",
            "No reply yet: this request is still open.",
        ];
        let mut from = 0;
        for part in expected {
            let at = packet[from..].find(part);
            assert!(
                at.is_some(),
                "missing or out of order: {part:?} in\n{packet}"
            );
            from += at.unwrap() + part.len();
        }

        // Nothing said yet: no empty sections.
        handoff.items = &[];
        handoff.todos = &[];
        let packet = handoff_packet(&handoff);
        assert!(
            !packet.contains("## Goal") && !packet.contains("## Last"),
            "{packet}"
        );
    }

    #[test]
    fn stays_within_its_size() {
        let long = "日本語 words ".repeat(2000);
        let mut items = Vec::new();
        for i in 0..200 {
            items.push(user(&format!("request {i} {long}")));
            items.push(tool("edit", &format!("src/file_{i}.rs"), false));
            items.push(agent(&format!("reply {i} {long}")));
        }
        let dir = temp_dir("handoff-size");
        let todos = vec![long.clone(); 100];
        let packet = handoff_packet(&Handoff {
            from: HarnessId::Codex,
            title: &long,
            cwd: &dir,
            items: &items,
            todos: &todos,
            transcript: None,
        });
        assert!(packet.len() <= 14 * 1024, "{} bytes", packet.len());
        for part in ["request 0 ", "request 199 ", "reply 199 ", "- and 96 more"] {
            assert!(packet.contains(part), "missing {part:?}");
        }
    }
}
