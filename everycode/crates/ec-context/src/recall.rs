//! Read-only cross-harness session recall. Parsers are defensive and
//! written fresh from the spec (TODO §4.2): native transcript files are
//! read in place, never converted. Unknown shapes are skipped, not fatal.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::store::HarnessId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub harness: HarnessId,
    pub session_id: String,
    pub repo: Option<String>,
    pub timestamp: Option<String>,
    pub title: String,
    pub recent_turns: Vec<String>,
    pub path: PathBuf,
}

/// Read every recognizable session under `home` (`~/.claude/projects`,
/// `~/.codex/sessions`, `~/.local/share/opencode/storage/session`,
/// `~/.gemini/antigravity-cli/brain`). Missing trees yield no sessions.
/// JSONL transcripts are read edge-bounded (head for the title, tail for
/// recent turns) — real homes hold gigabytes of transcripts, and a full
/// parse takes minutes.
pub fn read_sessions(home: &Path) -> Vec<SessionSummary> {
    transcript_files(home)
        .iter()
        .filter_map(|(h, p)| parse_file(*h, home, p))
        .collect()
}

/// The `limit` most recently modified sessions, newest first — for lists
/// that only show recents (TUI home), where parsing every transcript
/// would stall startup.
pub fn read_sessions_recent(home: &Path, limit: usize) -> Vec<SessionSummary> {
    let mut files = transcript_files(home);
    files.sort_by_key(|a| std::cmp::Reverse(modified(&a.1)));
    files.truncate(limit);
    files
        .iter()
        .filter_map(|(h, p)| parse_file(*h, home, p))
        .collect()
}

fn modified(path: &Path) -> std::time::SystemTime {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
}

fn transcript_files(home: &Path) -> Vec<(HarnessId, PathBuf)> {
    let mut out = Vec::new();
    for p in walk_files(&home.join(".claude").join("projects"), "jsonl") {
        out.push((HarnessId::Claude, p));
    }
    for p in walk_files(&home.join(".codex").join("sessions"), "jsonl") {
        out.push((HarnessId::Codex, p));
    }
    let oc = home.join(".local/share/opencode/storage/session");
    for p in walk_files(&oc, "json") {
        out.push((HarnessId::OpenCode, p));
    }
    for p in walk_files(&home.join(".gemini/antigravity-cli/brain"), "jsonl") {
        if p.file_name()
            .map(|n| n == "transcript.jsonl")
            .unwrap_or(false)
        {
            out.push((HarnessId::Antigravity, p));
        }
    }
    out
}

fn parse_file(harness: HarnessId, home: &Path, path: &Path) -> Option<SessionSummary> {
    match harness {
        HarnessId::Claude => parse_claude(path),
        HarnessId::Codex => parse_codex(path),
        HarnessId::OpenCode => parse_opencode(path),
        HarnessId::Antigravity => parse_antigravity(home, path),
        HarnessId::Acp => None,
    }
}

/// Case-insensitive substring search over title + turns + repo.
/// Empty query matches everything (subject to the harness filter).
pub fn search_sessions(
    sessions: &[SessionSummary],
    query: &str,
    harness: Option<HarnessId>,
) -> Vec<SessionSummary> {
    let q = query.trim().to_lowercase();
    sessions
        .iter()
        .filter(|s| harness.is_none() || harness == Some(s.harness))
        .filter(|s| {
            if q.is_empty() {
                return true;
            }
            let haystack = format!(
                "{}\n{}\n{}",
                s.title,
                s.recent_turns.join("\n"),
                s.repo.as_deref().unwrap_or("")
            )
            .to_lowercase();
            haystack.contains(&q)
        })
        .cloned()
        .collect()
}

/// Compact markdown handoff packet for seeding another harness.
pub fn handoff_packet(session: &SessionSummary) -> String {
    let goal = if !session.title.is_empty() {
        session.title.clone()
    } else {
        session.recent_turns.first().cloned().unwrap_or_default()
    };
    let mut recent = String::new();
    if session.recent_turns.is_empty() {
        recent.push_str("(no turns recorded)\n");
    } else {
        for turn in &session.recent_turns {
            recent.push_str("- ");
            recent.push_str(turn);
            recent.push('\n');
        }
    }
    let next = match session.recent_turns.last() {
        Some(last) if last.trim_end().ends_with('?') => format!("{last}\n"),
        _ => "Continue from the last turn above.\n".to_string(),
    };
    format!(
        "# Handoff\n\n\
         - Harness: {}\n\
         - Session: {}\n\
         - Repo: {}\n\
         - When: {}\n\n\
         ## Goal\n{}\n\n\
         ## Recent turns\n{}\n\
         ## Next steps\n{}",
        session.harness.as_str(),
        session.session_id,
        session.repo.as_deref().unwrap_or("unknown"),
        session.timestamp.as_deref().unwrap_or("unknown"),
        goal,
        recent,
        next
    )
}

// ---------------------------------------------------------------------------
// Shared accumulation

#[derive(Default)]
struct Acc {
    session_id: Option<String>,
    repo: Option<String>,
    timestamp: Option<String>,
    /// (is_user, text) in file order.
    turns: Vec<(bool, String)>,
    first_user: Option<String>,
}

impl Acc {
    fn push(&mut self, is_user: bool, text: &str) {
        let text = clean(text);
        if text.is_empty() {
            return;
        }
        if is_user && self.first_user.is_none() {
            self.first_user = Some(text.clone());
        }
        self.turns.push((is_user, text));
    }

    fn set_once(slot: &mut Option<String>, value: Option<String>) {
        if slot.is_none() {
            *slot = value.filter(|s| !s.is_empty());
        }
    }

    fn finish(self, harness: HarnessId, path: PathBuf) -> Option<SessionSummary> {
        if self.turns.is_empty() && self.session_id.is_none() {
            return None;
        }
        let title_source = self
            .first_user
            .clone()
            .or_else(|| self.turns.first().map(|(_, t)| t.clone()))
            .unwrap_or_default();
        let skip = self.turns.len().saturating_sub(8);
        let recent_turns = self.turns[skip..]
            .iter()
            .map(|(_, t)| truncate(t, 300))
            .collect();
        Some(SessionSummary {
            harness,
            session_id: self.session_id.unwrap_or_else(|| {
                path.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }),
            repo: self.repo,
            timestamp: self.timestamp,
            title: truncate(&title_source, 80),
            recent_turns,
            path,
        })
    }
}

fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn str_field(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

/// All text pieces inside a content value: a string, a `{text}` object,
/// or an array of parts/objects (Claude/Codex style).
fn content_texts(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(content_texts).collect(),
        Value::Object(_) => {
            if let Some(t) = str_field(v, &["text", "content", "input_text", "output_text"]) {
                return vec![t];
            }
            // Nested message object.
            if let Some(inner) = v.get("message") {
                return content_texts(inner);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn is_user_role(role: &str) -> bool {
    matches!(role, "user" | "human")
}

/// Generic single-line turn extraction (role + text), used by the
/// Claude and Antigravity parsers as a fallback shape.
fn generic_turn(v: &Value) -> Option<(bool, String)> {
    let (role_raw, text_v): (Option<String>, Option<Value>) = if let Some(msg) = v.get("message") {
        (
            str_field(msg, &["role"]).or_else(|| str_field(v, &["type"])),
            Some(msg.get("content").cloned().unwrap_or(Value::Null)),
        )
    } else {
        (
            str_field(v, &["role", "type", "sender", "author"]),
            ["text", "content", "message", "output", "prompt", "input"]
                .iter()
                .find_map(|k| v.get(*k).cloned()),
        )
    };
    let text = text_v.as_ref().map(|t| content_texts(t).join("\n"))?;
    let role = role_raw.unwrap_or_default();
    Some((is_user_role(&role), text))
}

/// Bytes read from each end of a transcript. Title/session facts live at
/// the head, the last 8 turns at the tail; partial lines at the cut
/// points simply fail to parse and are skipped.
const EDGE_CAP: u64 = 64 * 1024;

fn read_edges(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len <= EDGE_CAP * 2 {
        let mut s = String::new();
        f.read_to_string(&mut s).ok()?;
        return Some(s);
    }
    let mut head = vec![0u8; EDGE_CAP as usize];
    f.read_exact(&mut head).ok()?;
    f.seek(SeekFrom::Start(len - EDGE_CAP)).ok()?;
    let mut tail = vec![0u8; EDGE_CAP as usize];
    f.read_exact(&mut tail).ok()?;
    Some(format!(
        "{}\n{}",
        String::from_utf8_lossy(&head),
        String::from_utf8_lossy(&tail)
    ))
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    match read_edges(path) {
        Some(text) => text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect(),
        None => Vec::new(),
    }
}

/// Recursively collect files with `ext` under `dir`, sorted.
fn walk_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn rec(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                rec(&p, ext, out);
            } else if p.extension().map(|e| e == ext).unwrap_or(false) {
                out.push(p);
            }
        }
    }
    rec(dir, ext, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Claude: ~/.claude/projects/<slug>/*.jsonl

fn parse_claude(path: &Path) -> Option<SessionSummary> {
    let mut acc = Acc::default();
    for line in read_jsonl(path) {
        Acc::set_once(
            &mut acc.session_id,
            str_field(&line, &["sessionId", "session_id"]),
        );
        Acc::set_once(&mut acc.timestamp, str_field(&line, &["timestamp"]));
        Acc::set_once(&mut acc.repo, str_field(&line, &["cwd"]));
        if line.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some((is_user, text)) = generic_turn(&line) {
            // Only real conversation lines carry turns.
            if line.get("message").is_some()
                || matches!(
                    line.get("type").and_then(Value::as_str),
                    Some("user" | "assistant")
                )
            {
                acc.push(is_user, &text);
            }
        }
    }
    acc.finish(HarnessId::Claude, path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Codex: ~/.codex/sessions/**/*.jsonl

fn parse_codex(path: &Path) -> Option<SessionSummary> {
    let mut acc = Acc::default();
    // response_item and event_msg mirror the same turns; collect
    // separately and prefer response_item to avoid duplicates.
    let mut from_items: Vec<(bool, String)> = Vec::new();
    let mut from_events: Vec<(bool, String)> = Vec::new();
    for line in read_jsonl(path) {
        Acc::set_once(&mut acc.timestamp, str_field(&line, &["timestamp"]));
        let Some(payload) = line.get("payload") else {
            continue;
        };
        match line.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                Acc::set_once(
                    &mut acc.session_id,
                    str_field(payload, &["id", "session_id"]),
                );
                Acc::set_once(&mut acc.repo, str_field(payload, &["cwd"]));
            }
            Some("response_item")
                if payload.get("type").and_then(Value::as_str) == Some("message") =>
            {
                let role = str_field(payload, &["role"]).unwrap_or_default();
                if let Some(content) = payload.get("content") {
                    let text = content_texts(content).join("\n");
                    if !clean(&text).is_empty() {
                        from_items.push((is_user_role(&role), text));
                    }
                }
            }
            Some("event_msg") => {
                let kind = str_field(payload, &["type"]).unwrap_or_default();
                let is_user = match kind.as_str() {
                    "user_message" => Some(true),
                    "agent_message" => Some(false),
                    _ => None,
                };
                if let Some(is_user) = is_user
                    && let Some(text) = str_field(payload, &["message", "text"])
                {
                    from_events.push((is_user, text));
                }
            }
            _ => {}
        }
    }
    let chosen = if from_items.is_empty() {
        from_events
    } else {
        from_items
    };
    for (is_user, text) in chosen {
        acc.push(is_user, &text);
    }
    acc.finish(HarnessId::Codex, path.to_path_buf())
}

// ---------------------------------------------------------------------------
// OpenCode: ~/.local/share/opencode/storage/session/**/*.json
// (an `opencode.db` may also sit alongside; unreadable without sqlite,
// so JSON storage is what we scan — absence is tolerated.)

fn parse_opencode(path: &Path) -> Option<SessionSummary> {
    // Single JSON document: whole-file parse, but skip pathological sizes.
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > 8 * 1024 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    opencode_session(&value, path)
}

fn opencode_session(v: &Value, path: &Path) -> Option<SessionSummary> {
    let mut acc = Acc::default();
    Acc::set_once(
        &mut acc.session_id,
        str_field(v, &["id", "sessionID", "session_id"]),
    );
    Acc::set_once(&mut acc.repo, str_field(v, &["directory", "cwd", "repo"]));
    if let Some(created) = v.get("time").and_then(|t| t.get("created")) {
        let ts = match created {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        Acc::set_once(&mut acc.timestamp, ts);
    }
    Acc::set_once(&mut acc.timestamp, str_field(v, &["timestamp"]));

    let messages: Vec<Value> = if let Some(arr) = v.get("messages").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(arr) = v.as_array() {
        arr.clone()
    } else {
        Vec::new()
    };
    for msg in &messages {
        let role = str_field(msg, &["role"])
            .or_else(|| msg.get("info").and_then(|i| str_field(i, &["role"])))
            .unwrap_or_default();
        let content = msg
            .get("content")
            .or_else(|| msg.get("parts"))
            .or_else(|| msg.get("text"));
        if let Some(content) = content {
            let text = content_texts(content).join("\n");
            acc.push(is_user_role(&role), &text);
        }
    }
    // Untitled single-message files: fall back to a title-ish field.
    if acc.turns.is_empty()
        && let Some(title) = str_field(v, &["title", "name"])
    {
        acc.first_user = Some(title);
    }
    acc.finish(HarnessId::OpenCode, path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Antigravity: ~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl

fn parse_antigravity(home: &Path, path: &Path) -> Option<SessionSummary> {
    let brain = home.join(".gemini").join("antigravity-cli").join("brain");
    let mut acc = Acc::default();
    // brain/<session-id>/… — the component after `brain`.
    if let Some(id) = brain_session_id(&brain, path) {
        acc.session_id = Some(id);
    }
    for line in read_jsonl(path) {
        Acc::set_once(
            &mut acc.timestamp,
            str_field(&line, &["timestamp", "time", "created_at"]),
        );
        Acc::set_once(
            &mut acc.repo,
            str_field(&line, &["cwd", "repo", "workspace"]),
        );
        Acc::set_once(
            &mut acc.session_id,
            str_field(&line, &["sessionId", "session_id", "id"]),
        );
        if let Some((is_user, text)) = generic_turn(&line) {
            acc.push(is_user, &text);
        }
    }
    acc.finish(HarnessId::Antigravity, path.to_path_buf())
}

fn brain_session_id(brain: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(brain).ok()?;
    rel.components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn fixture_home(tag: &str) -> PathBuf {
        let home = crate::test_support::temp_dir(tag).join("home");
        write(
            &home.join(".claude/projects/-work-repo/sess1.jsonl"),
            "{\"type\":\"user\",\"sessionId\":\"claude-1\",\"timestamp\":\"2026-11-01T10:00:00Z\",\"cwd\":\"/work/repo\",\"message\":{\"role\":\"user\",\"content\":\"Fix the parser bug please\"}}\n\
             {\"type\":\"assistant\",\"sessionId\":\"claude-1\",\"timestamp\":\"2026-11-01T10:00:05Z\",\"cwd\":\"/work/repo\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Looking at the parser now.\"}]}}\n\
             {\"type\":\"user\",\"sessionId\":\"claude-1\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Should we add a regression test?\"}]}}\n",
        );
        write(
            &home.join(".codex/sessions/2026/11/01/rollout-codex.jsonl"),
            "{\"timestamp\":\"2026-11-02T09:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-1\",\"cwd\":\"/work/api\"}}\n\
             {\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Add rate limiting\"}}\n\
             {\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"Add rate limiting\"}]}}\n\
             {\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Done, middleware added.\"}]}}\n\
             {\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"Done, middleware added.\"}}\n",
        );
        write(
            &home.join(
                ".gemini/antigravity-cli/brain/agy-42/.system_generated/logs/transcript.jsonl",
            ),
            "{\"role\":\"user\",\"text\":\"Refactor the billing module\",\"timestamp\":\"2026-11-03T08:00:00Z\"}\n\
             {\"role\":\"assistant\",\"content\":\"Split complete.\"}\n",
        );
        write(
            &home.join(".local/share/opencode/storage/session/proj/sess9.json"),
            "{\"id\":\"oc-9\",\"title\":\"Bump dependencies\",\"directory\":\"/work/web\",\"time\":{\"created\":1793500000},\"messages\":[{\"role\":\"user\",\"content\":\"Bump dependencies\"},{\"role\":\"assistant\",\"parts\":[{\"type\":\"text\",\"text\":\"Updated lockfile.\"}]}]}",
        );
        home
    }

    #[test]
    fn reads_all_harness_transcripts() {
        let home = fixture_home("recall-read");
        let sessions = read_sessions(&home);
        assert_eq!(sessions.len(), 4, "{sessions:?}");

        let claude = sessions
            .iter()
            .find(|s| s.harness == HarnessId::Claude)
            .unwrap();
        assert_eq!(claude.session_id, "claude-1");
        assert_eq!(claude.repo.as_deref(), Some("/work/repo"));
        assert_eq!(claude.title, "Fix the parser bug please");
        assert_eq!(claude.recent_turns.len(), 3);
        assert_eq!(claude.recent_turns[2], "Should we add a regression test?");

        let codex = sessions
            .iter()
            .find(|s| s.harness == HarnessId::Codex)
            .unwrap();
        assert_eq!(codex.session_id, "codex-1");
        assert_eq!(codex.repo.as_deref(), Some("/work/api"));
        assert_eq!(codex.title, "Add rate limiting");
        // event_msg mirrors must not duplicate response_item turns.
        assert_eq!(codex.recent_turns.len(), 2, "{:?}", codex.recent_turns);

        let agy = sessions
            .iter()
            .find(|s| s.harness == HarnessId::Antigravity)
            .unwrap();
        assert_eq!(agy.session_id, "agy-42");
        assert_eq!(agy.title, "Refactor the billing module");

        let oc = sessions
            .iter()
            .find(|s| s.harness == HarnessId::OpenCode)
            .unwrap();
        assert_eq!(oc.session_id, "oc-9");
        assert_eq!(oc.repo.as_deref(), Some("/work/web"));
        assert_eq!(oc.title, "Bump dependencies");
    }

    #[test]
    fn recent_limit_and_edge_reads() {
        let home = fixture_home("recall-recent");
        let two = read_sessions_recent(&home, 2);
        assert_eq!(two.len(), 2, "{two:?}");
        assert_eq!(read_sessions_recent(&home, 0).len(), 0);

        // A transcript far larger than the edge cap: title comes from the
        // head, the last turn from the tail, the middle is never read.
        let home = crate::test_support::temp_dir("recall-edges").join("home");
        let filler = "{\"type\":\"assistant\",\"sessionId\":\"big\",\"message\":{\"role\":\"assistant\",\"content\":\"filler filler filler\"}}\n"
            .repeat(4000);
        let text = format!(
            "{{\"type\":\"user\",\"sessionId\":\"big\",\"message\":{{\"role\":\"user\",\"content\":\"Head title question\"}}}}\n{filler}{{\"type\":\"user\",\"sessionId\":\"big\",\"message\":{{\"role\":\"user\",\"content\":\"Tail question?\"}}}}\n"
        );
        write(&home.join(".claude/projects/-r/big.jsonl"), &text);
        let sessions = read_sessions(&home);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Head title question");
        assert_eq!(
            sessions[0].recent_turns.last().map(String::as_str),
            Some("Tail question?")
        );
    }

    #[test]
    fn missing_trees_yield_no_sessions() {
        let home = crate::test_support::temp_dir("recall-empty").join("home");
        assert!(read_sessions(&home).is_empty());
    }

    #[test]
    fn search_filters_by_harness_and_query() {
        let home = fixture_home("recall-search");
        let sessions = read_sessions(&home);

        let all = search_sessions(&sessions, "", None);
        assert_eq!(all.len(), 4);

        let claude_only = search_sessions(&sessions, "", Some(HarnessId::Claude));
        assert_eq!(claude_only.len(), 1);
        assert_eq!(claude_only[0].harness, HarnessId::Claude);

        let parser = search_sessions(&sessions, "PARSER", None);
        assert_eq!(parser.len(), 1);
        assert_eq!(parser[0].session_id, "claude-1");

        let by_repo = search_sessions(&sessions, "/work/api", None);
        assert_eq!(by_repo.len(), 1);
        assert_eq!(by_repo[0].harness, HarnessId::Codex);

        let in_turns = search_sessions(&sessions, "regression test", None);
        assert_eq!(in_turns.len(), 1);

        let none = search_sessions(&sessions, "parser", Some(HarnessId::Codex));
        assert!(none.is_empty());
    }

    #[test]
    fn title_and_turns_are_truncated() {
        let home = crate::test_support::temp_dir("recall-truncate").join("home");
        let long = "word ".repeat(50);
        let line = serde_json::json!({
            "type": "user",
            "sessionId": "s",
            "message": {"role": "user", "content": long.trim()},
        })
        .to_string();
        write(
            &home.join(".claude/projects/-r/s.jsonl"),
            &format!("{line}\n"),
        );
        let sessions = read_sessions(&home);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.chars().count(), 80);
        assert!(sessions[0].recent_turns[0].chars().count() <= 300);
    }

    #[test]
    fn handoff_packet_sections_and_next_steps() {
        let interrogative = SessionSummary {
            harness: HarnessId::Claude,
            session_id: "sess-7".into(),
            repo: Some("/work/repo".into()),
            timestamp: Some("2026-11-01T10:00:00Z".into()),
            title: "Fix the parser bug please".into(),
            recent_turns: vec![
                "Fix the parser bug please".into(),
                "Should we add a regression test?".into(),
            ],
            path: PathBuf::from("/nowhere/sess7.jsonl"),
        };
        let packet = handoff_packet(&interrogative);
        for needle in [
            "# Handoff",
            "Harness: claude",
            "Session: sess-7",
            "Repo: /work/repo",
            "When: 2026-11-01T10:00:00Z",
            "## Goal",
            "Fix the parser bug please",
            "## Recent turns",
            "Should we add a regression test?",
            "## Next steps",
        ] {
            assert!(packet.contains(needle), "missing {needle:?} in:\n{packet}");
        }
        // Last turn is a question → it becomes the next step.
        let after_steps = packet.split("## Next steps").nth(1).unwrap();
        assert!(
            after_steps.contains("Should we add a regression test?"),
            "{packet}"
        );
        assert!(!packet.contains("Continue from the last turn above."));

        let mut declarative = interrogative.clone();
        declarative.recent_turns = vec!["Fix it".into(), "Fixed and tested.".into()];
        declarative.title = "Fix it".into();
        let packet = handoff_packet(&declarative);
        let after_steps = packet.split("## Next steps").nth(1).unwrap();
        assert!(
            after_steps.contains("Continue from the last turn above."),
            "{packet}"
        );
    }
}
