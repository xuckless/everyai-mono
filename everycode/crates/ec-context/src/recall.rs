//! Find earlier sessions of every harness, newest first.
//!
//! A home holds gigabytes of transcripts, so a list reads directory metadata
//! first and then only the ends of the newest files, in parallel.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::history::{is_v2, open_db, text_of, typed};
use crate::store::{HarnessId, claude_home, codex_home, git_root, project_slug};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub harness: HarnessId,
    pub session_id: String,
    pub cwd: Option<PathBuf>,
    pub title: String,
    /// Unix seconds.
    pub updated: Option<u64>,
    /// The transcript; for OpenCode the database that holds all sessions.
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RecallQuery<'a> {
    /// Every word must appear in the title or in the text read (the ends of
    /// a transcript). Case is ignored; empty matches all.
    pub text: &'a str,
    pub harness: Option<HarnessId>,
    /// Sessions started in this directory's git root, or below it.
    pub project: Option<&'a Path>,
    pub limit: usize,
}

/// How far to look for the session's facts and first prompt.
const HEAD_CAP: u64 = 2 * 1024 * 1024;
/// Titles are written again after every turn, so they are near the end.
const TAIL: u64 = 64 * 1024;
/// How much of each end a text query reads.
const SEARCHED: u64 = 256 * 1024;
const TITLE_CHARS: usize = 80;

/// Sessions the user had, newest first: no subagents, no sessions without a
/// prompt of theirs.
pub fn recall(home: &Path, q: &RecallQuery) -> Vec<SessionSummary> {
    let words: Vec<String> = q.text.split_whitespace().map(str::to_lowercase).collect();
    let project = q.project.map(|p| {
        let root = git_root(p).unwrap_or_else(|| p.to_path_buf());
        (
            fs::canonicalize(&root).unwrap_or_else(|_| root.clone()),
            root,
        )
    });
    let wanted = |s: &SessionSummary, text: &dyn Fn() -> String| {
        let here = project.as_ref().is_none_or(|(real, root)| {
            s.cwd
                .as_ref()
                .is_some_and(|c| c.starts_with(root) || c.starts_with(real))
        });
        let title = s.title.to_lowercase();
        here && (words.iter().all(|w| title.contains(w)) || {
            let text = text().to_lowercase();
            words.iter().all(|w| title.contains(w) || text.contains(w))
        })
    };

    let sources = Sources::gather(home, q.harness, !words.is_empty());
    let mut found: Vec<SessionSummary> = Vec::new();
    // Files are sorted by time, so the first `limit` hits are the newest.
    for batch in sources.candidates.chunks(q.limit.clamp(64, 512)) {
        if found.len() >= q.limit {
            break;
        }
        let hits = parallel(batch, |c| match &c.from {
            From::File(harness) => {
                let s = sources.read(*harness, c)?;
                wanted(&s, &|| ends_text(*harness, &c.path)).then_some(s)
            }
            From::Row(s, text) => wanted(s, &|| text.clone()).then(|| s.clone()),
        });
        for hit in hits.into_iter().flatten() {
            // A project folder that was copied holds its sessions twice.
            let same =
                |s: &SessionSummary| (s.harness, &s.session_id) == (hit.harness, &hit.session_id);
            if !found.iter().any(same) {
                found.push(hit);
            }
        }
    }
    found.truncate(q.limit);
    found
}

struct Candidate {
    updated: u64,
    path: PathBuf,
    from: From,
}

enum From {
    File(HarnessId),
    /// Already complete, with the text to search.
    Row(SessionSummary, String),
}

struct Sources {
    /// Newest first.
    candidates: Vec<Candidate>,
    codex_names: HashMap<String, String>,
    antigravity: HashMap<String, AntigravityRow>,
}

impl Sources {
    fn gather(home: &Path, only: Option<HarnessId>, search: bool) -> Sources {
        let on = |id| only.is_none_or(|o| o == id);
        let mut all = Sources {
            candidates: Vec::new(),
            codex_names: HashMap::new(),
            antigravity: HashMap::new(),
        };
        if on(HarnessId::Claude) {
            // Deeper files belong to subagents.
            for project in children(&claude_home(home).join("projects")) {
                all.add(HarnessId::Claude, children(&project));
            }
        }
        if on(HarnessId::Codex) {
            let codex = codex_home(home);
            let days = children(&codex.join("sessions"))
                .iter()
                .flat_map(|year| children(year))
                .flat_map(|month| children(&month))
                .collect::<Vec<_>>();
            for day in days {
                all.add(HarnessId::Codex, children(&day));
            }
            all.codex_names = codex_names(&codex.join("session_index.jsonl"));
        }
        if on(HarnessId::Antigravity) {
            let dir = home.join(".gemini/antigravity-cli");
            all.antigravity =
                antigravity_rows(&dir.join("conversation_summaries.db")).unwrap_or_default();
            let logs = children(&dir.join("brain"))
                .into_iter()
                .map(|d| d.join(".system_generated/logs/transcript.jsonl"));
            all.add(HarnessId::Antigravity, logs);
        }
        if on(HarnessId::OpenCode) {
            let db = home.join(".local/share/opencode/opencode.db");
            all.candidates
                .extend(opencode_rows(&db, search).unwrap_or_default());
        }
        all.candidates
            .sort_by(|a, b| (b.updated, &b.path).cmp(&(a.updated, &a.path)));
        all
    }

    fn add(&mut self, harness: HarnessId, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if path.extension().is_some_and(|e| e == "jsonl")
                && let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
            {
                let age = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                self.candidates.push(Candidate {
                    updated: age.map_or(0, |d| d.as_secs()),
                    path,
                    from: From::File(harness),
                });
            }
        }
    }

    /// `None` for a session that isn't one of the user's own.
    fn read(&self, harness: HarnessId, c: &Candidate) -> Option<SessionSummary> {
        let facts = match harness {
            HarnessId::Claude => claude(&c.path),
            HarnessId::Codex => codex(&c.path, &self.codex_names),
            HarnessId::Antigravity => antigravity(&c.path, &self.antigravity),
            HarnessId::OpenCode | HarnessId::Acp => None,
        }?;
        Some(SessionSummary {
            harness,
            session_id: facts.id,
            cwd: facts.cwd,
            title: title(&facts.title),
            updated: Some(c.updated),
            path: c.path.clone(),
        })
    }
}

struct Facts {
    id: String,
    cwd: Option<PathBuf>,
    title: String,
}

fn children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect()
}

/// Map in parallel, keeping the order.
fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let next = AtomicUsize::new(0);
    let work = || {
        std::iter::from_fn(|| {
            let i = next.fetch_add(1, Ordering::Relaxed);
            items.get(i).map(|item| (i, f(item)))
        })
        .collect::<Vec<_>>()
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..cores.min(12).min(items.len()))
            .map(|_| scope.spawn(work))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

// ---------------------------------------------------------------------------
// Reading the ends of a file

/// Visit lines from the start until `f` returns false or the cap is reached.
fn head(path: &Path, mut f: impl FnMut(&str) -> bool) {
    let Ok(file) = File::open(path) else {
        return;
    };
    let mut from = BufReader::with_capacity(TAIL as usize, file.take(HEAD_CAP));
    let mut line = Vec::new();
    while from.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        if !f(&String::from_utf8_lossy(&line)) {
            return;
        }
        line.clear();
    }
}

/// The last `size` bytes. The first line is likely cut, and then won't parse.
fn tail(path: &Path, size: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(mut file) = File::open(path) {
        let len = file.metadata().map_or(0, |m| m.len());
        let _ = file
            .seek(SeekFrom::Start(len.saturating_sub(size)))
            .and_then(|_| file.take(size).read_to_end(&mut bytes));
    }
    bytes
}

fn ends_text(harness: HarnessId, path: &Path) -> String {
    let mut start = Vec::new();
    if let Ok(file) = File::open(path) {
        let _ = file.take(SEARCHED).read_to_end(&mut start);
    }
    let mut text = text_of(harness, &start);
    if start.len() as u64 == SEARCHED {
        text.push_str(&text_of(harness, &tail(path, SEARCHED)));
    }
    text
}

fn parse(line: &str) -> Value {
    serde_json::from_str(line).unwrap_or_default()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// One line for a list: the first line with words in it, without Markdown
/// dressing, cut at a word.
fn title(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim_start_matches(['#', '>', '-', '*', '"', '\'', '`', ' ', '\t']))
        .find(|l| l.contains(char::is_alphanumeric))
        .unwrap_or(text)
        .trim_end_matches(['"', '\'', '`', ' ', '\r']);
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((cut, _)) = line.char_indices().nth(TITLE_CHARS) else {
        return line;
    };
    let cut = line[..cut]
        .rfind(' ')
        .filter(|at| *at > cut / 2)
        .unwrap_or(cut);
    format!("{}…", &line[..cut])
}

/// A command alone (`/model`) says nothing about a session.
fn is_bare_command(text: &str) -> bool {
    text.starts_with('/') && !text.contains(char::is_whitespace)
}

// ---------------------------------------------------------------------------
// Claude Code: ~/.claude/projects/<slug>/<session>.jsonl

fn claude(path: &Path) -> Option<Facts> {
    let end = tail(path, TAIL);
    let end = String::from_utf8_lossy(&end);
    let mut custom = None;
    let mut generated = None;
    let mut last_cwd = None;
    for line in end.lines().rev() {
        let (slot, kind, key) = if line.contains("\"custom-title\"") {
            (&mut custom, "custom-title", "customTitle")
        } else if line.contains("\"ai-title\"") {
            (&mut generated, "ai-title", "aiTitle")
        } else {
            if last_cwd.is_none() && line.contains("\"cwd\":") {
                last_cwd = parse(line)["cwd"].as_str().map(PathBuf::from);
            }
            continue;
        };
        if slot.is_none() {
            let v = parse(line);
            if v["type"] == kind {
                *slot = v[key]
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned);
            }
        }
        if custom.is_some() {
            break;
        }
    }

    let known = custom.or(generated);
    let mut cwd = None;
    let mut prompt = None;
    let mut command = None;
    let mut replied = false;
    let mut subagent = false;
    head(path, |line| {
        replied |= line.contains("\"type\":\"assistant\"");
        if !line.contains("\"cwd\":") {
            return true;
        }
        let v = parse(line);
        subagent |= v["isSidechain"] == true;
        if cwd.is_none() {
            cwd = v["cwd"].as_str().map(PathBuf::from);
        }
        if known.is_none() && prompt.is_none() && v["type"] == "user" {
            let text = text_of(HarnessId::Claude, line.as_bytes());
            let text = text.trim();
            if is_bare_command(text) {
                command.get_or_insert_with(|| text.to_owned());
            } else if !text.is_empty() {
                prompt = Some(text.to_owned());
            }
        }
        !subagent && (cwd.is_none() || known.is_none() && prompt.is_none())
    });
    if subagent {
        return None;
    }
    // Sessions resume from the folder they are filed under. A session that
    // moved, or a project that did, names an older one first.
    let slug = path.parent()?.file_name()?.to_string_lossy().into_owned();
    let filed = [&cwd, &last_cwd]
        .into_iter()
        .flatten()
        .find(|c| project_slug(c) == slug)
        .cloned();
    Some(Facts {
        id: stem(path),
        cwd: filed.or(cwd).or(last_cwd),
        title: known.or(prompt).or(command.filter(|_| replied))?,
    })
}

// ---------------------------------------------------------------------------
// Codex: ~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl

/// Names of threads; a rename adds a line, so the last one counts.
fn codex_names(index: &Path) -> HashMap<String, String> {
    fs::read_to_string(index)
        .unwrap_or_default()
        .lines()
        .map(parse)
        .filter_map(|v| {
            let name = v["thread_name"].as_str().filter(|n| !n.trim().is_empty())?;
            Some((v["id"].as_str()?.to_owned(), name.to_owned()))
        })
        .collect()
}

fn codex(path: &Path, names: &HashMap<String, String>) -> Option<Facts> {
    let mut meta = None;
    let mut prompt = None;
    head(path, |line| {
        if meta.is_none() && line.contains("\"session_meta\"") {
            meta = Some(parse(line)["payload"].take());
        } else if line.contains("\"role\":\"user\"") || line.contains("\"UserMessage\"") {
            let text = text_of(HarnessId::Codex, line.as_bytes());
            prompt = Some(text).filter(|t| !t.trim().is_empty());
        }
        prompt.is_none()
    });
    let meta = meta?;
    // As in Codex's own picker: no `codex exec` runs, MCP calls or subagents.
    let source = &meta["source"];
    let own = !matches!(source.as_str(), Some("exec" | "mcp"))
        && source["subagent"].is_null()
        && meta["thread_source"] != "subagent";
    let id = meta["id"].as_str()?.to_owned();
    let prompt = prompt.filter(|_| own)?;
    Some(Facts {
        cwd: meta["cwd"].as_str().map(PathBuf::from),
        title: names.get(&id).cloned().unwrap_or(prompt),
        id,
    })
}

// ---------------------------------------------------------------------------
// Antigravity: ~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs

struct AntigravityRow {
    title: String,
    cwd: Option<PathBuf>,
    subagent: bool,
}

/// Titles and workspaces are only in the CLI's index, not in the transcripts.
fn antigravity_rows(db: &Path) -> rusqlite::Result<HashMap<String, AntigravityRow>> {
    let db = open_db(db)?;
    let mut query = db.prepare(
        "SELECT conversation_id, title, preview, workspace_uris,
                parent_conversation_id <> '' OR agent_name <> ''
         FROM conversation_summaries",
    )?;
    let rows = query.query_map([], |row| {
        let title: String = row.get(1)?;
        let preview: String = row.get(2)?;
        let workspaces = parse(&row.get::<_, String>(3)?);
        Ok((
            row.get(0)?,
            AntigravityRow {
                title: if title.trim().is_empty() {
                    preview
                } else {
                    title
                },
                cwd: workspaces[0].as_str().map(uri_path),
                subagent: row.get(4)?,
            },
        ))
    })?;
    rows.collect()
}

/// `file:///a%20b` → `/a b`
fn uri_path(uri: &str) -> PathBuf {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    let mut bytes = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = after
            .get(..2)
            .filter(|_| first == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        bytes.push(code.unwrap_or(first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}

fn antigravity(path: &Path, rows: &HashMap<String, AntigravityRow>) -> Option<Facts> {
    let id = path
        .ancestors()
        .nth(3)?
        .file_name()?
        .to_string_lossy()
        .into_owned();
    let row = rows.get(&id);
    if row.is_some_and(|r| r.subagent) {
        return None;
    }
    let known = row
        .map(|r| r.title.clone())
        .filter(|t| !t.trim().is_empty());
    let title = known.or_else(|| {
        let mut prompt = None;
        head(path, |line| {
            if line.contains("\"USER_INPUT\"") {
                let text = text_of(HarnessId::Antigravity, line.as_bytes());
                prompt = Some(text).filter(|t| !t.trim().is_empty());
            }
            prompt.is_none()
        });
        prompt
    })?;
    Some(Facts {
        id,
        cwd: row.and_then(|r| r.cwd.clone()),
        title,
    })
}

// ---------------------------------------------------------------------------
// OpenCode: ~/.local/share/opencode/opencode.db

/// Columns: id, directory, updated (ms), title, first prompt, text to search.
/// `?1` is how many prompts to search in.
const SESSIONS_V2: &str = "
    SELECT s.id, s.directory, s.time_updated, s.title,
      (SELECT json_extract(data, '$.text') FROM session_message
        WHERE session_id = s.id AND type = 'user' ORDER BY seq LIMIT 1),
      (SELECT group_concat(t, char(10)) FROM
        (SELECT substr(json_extract(data, '$.text'), 1, 4000) t FROM session_message
          WHERE session_id = s.id AND type = 'user' ORDER BY seq DESC LIMIT ?1))
    FROM session_v2 s WHERE s.parent_id IS NULL AND s.time_archived IS NULL";
const SESSIONS_V1: &str = "
    WITH prompt AS
      (SELECT m.session_id, p.time_created at, json_extract(p.data, '$.text') t
        FROM message m JOIN part p ON p.message_id = m.id
        WHERE json_extract(m.data, '$.role') = 'user'
          AND json_extract(p.data, '$.type') = 'text'
          AND json_extract(p.data, '$.synthetic') IS NOT 1)
    SELECT s.id, s.directory, s.time_updated, s.title,
      (SELECT t FROM prompt WHERE session_id = s.id ORDER BY at LIMIT 1),
      (SELECT group_concat(t, char(10)) FROM
        (SELECT substr(t, 1, 4000) t FROM prompt WHERE session_id = s.id LIMIT ?1))
    FROM session s WHERE s.parent_id IS NULL AND s.time_archived IS NULL";

fn opencode_rows(path: &Path, search: bool) -> rusqlite::Result<Vec<Candidate>> {
    let db = open_db(path)?;
    let mut query = db.prepare(if is_v2(&db)? {
        SESSIONS_V2
    } else {
        SESSIONS_V1
    })?;
    let mut rows = query.query([if search { 100 } else { 0 }])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        // No prompt: opened and left.
        let Some(prompt) = row.get::<_, Option<String>>(4)? else {
            continue;
        };
        // The placeholder until a title is generated.
        let named = row
            .get::<_, Option<String>>(3)?
            .filter(|t| !t.trim().is_empty() && !t.starts_with("New session - "));
        let updated = row.get::<_, i64>(2)?.max(0) as u64 / 1000;
        let summary = SessionSummary {
            harness: HarnessId::OpenCode,
            session_id: row.get(0)?,
            cwd: Some(PathBuf::from(row.get::<_, String>(1)?)),
            title: title(&named.or_else(|| typed(&prompt)).unwrap_or_default()),
            updated: Some(updated),
            path: path.to_path_buf(),
        };
        let text = row.get::<_, Option<String>>(5)?.unwrap_or_default();
        found.push(Candidate {
            updated,
            path: path.to_path_buf(),
            from: From::Row(summary, text),
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::tests::{ANTIGRAVITY, CLAUDE, CODEX, opencode_db};
    use crate::test_support::{temp_dir, write};
    use std::time::Duration;

    /// Write a transcript last changed at `1796000000 + age`.
    fn put(path: &Path, text: &str, at: u64) {
        write(path, text);
        let time = UNIX_EPOCH + Duration::from_secs(1_796_000_000 + at);
        let file = File::options().append(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    fn home() -> PathBuf {
        let home = temp_dir("recall");
        let claude = home.join(".claude/projects/-work-app");
        put(&claude.join("s1.jsonl"), CLAUDE, 90);
        let line = |v: serde_json::Value| v.to_string() + "\n";
        let user = |text: &str| {
            line(
                serde_json::json!({"parentUuid": null, "type": "user", "uuid": "u",
                "cwd": "/work/app/crates/core", "message": {"role": "user", "content": text}}),
            )
        };
        // A long session: its title is only near the end.
        let filler = user("more").repeat(20_000);
        let titled = user("first words")
            + &filler
            + &line(serde_json::json!({"type": "ai-title", "aiTitle": "Old name"}))
            + &line(serde_json::json!({"type": "ai-title", "aiTitle": "Tail title"}));
        put(&claude.join("titled.jsonl"), &titled, 80);
        put(
            &home.join(".claude/projects/-work-copy/titled.jsonl"),
            &titled,
            10,
        );
        let named =
            titled + &line(serde_json::json!({"type": "custom-title", "customTitle": "Mine"}));
        put(&claude.join("named.jsonl"), &named, 70);
        // Nothing of the user's in these.
        let command = "<command-name>/clear</command-name><command-args></command-args>";
        put(&claude.join("cleared.jsonl"), &user(command), 99);
        put(&claude.join("s1/subagents/agent-1.jsonl"), CLAUDE, 99);
        let side = user("You are a worker").replacen('{', "{\"isSidechain\":true,", 1);
        put(&claude.join("agent-2.jsonl"), &side, 99);
        put(&claude.join("empty.jsonl"), "", 99);

        let codex = home.join(".codex");
        let day = codex.join("sessions/2026/12/01");
        put(&day.join("rollout-1.jsonl"), CODEX, 60);
        let other = |id: &str, source: &str| {
            CODEX
                .replace("th-1", id)
                .replace("\"source\":\"cli\"", &format!("\"source\":{source}"))
        };
        put(
            &day.join("rollout-2.jsonl"),
            &other("th-named", "\"vscode\""),
            55,
        );
        put(&day.join("rollout-3.jsonl"), &other("x", "\"exec\""), 99);
        put(
            &day.join("rollout-4.jsonl"),
            &other("y", "{\"subagent\":\"review\"}"),
            99,
        );
        write(
            &codex.join("session_index.jsonl"),
            "{\"id\":\"th-named\",\"thread_name\":\"First\"}\n{\"id\":\"th-named\",\"thread_name\":\"Renamed\"}\n",
        );

        opencode_db(&home, true);

        let agy = home.join(".gemini/antigravity-cli");
        for (id, at) in [("ag-listed", 30), ("ag-new", 20), ("ag-sub", 99)] {
            let log = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
            put(&agy.join(log), ANTIGRAVITY, at);
        }
        rusqlite::Connection::open(agy.join("conversation_summaries.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT,
                   workspace_uris TEXT, parent_conversation_id TEXT, agent_name TEXT);
                 INSERT INTO conversation_summaries VALUES
                   ('ag-listed', 'Project rating', '', '[\"file:///work/my%20web\"]', '', ''),
                   ('ag-sub', '', '', '[]', 'ag-listed', 'research');",
            )
            .unwrap();
        home
    }

    #[test]
    fn lists_the_users_own_sessions_newest_first() {
        let home = home();
        let query = RecallQuery {
            limit: 50,
            ..RecallQuery::default()
        };
        let all: Vec<(String, String, String, u64)> = recall(&home, &query)
            .into_iter()
            .map(|s| {
                let cwd = s.cwd.map(|c| c.display().to_string()).unwrap_or_default();
                (
                    s.session_id,
                    s.title,
                    cwd,
                    s.updated.unwrap() - 1_796_000_000,
                )
            })
            .collect();
        let expected = [
            ("s1", "Fix the parser", "/work/app", 90),
            ("titled", "Tail title", "/work/app/crates/core", 80),
            ("named", "Mine", "/work/app/crates/core", 70),
            ("th-1", "Add rate limiting", "/work/api", 60),
            ("th-named", "Renamed", "/work/api", 55),
            ("oc1", "Bump dependencies", "/work/web", 50),
            ("oc2", "Say hello", "/work/web", 40),
            ("ag-listed", "Project rating", "/work/my web", 30),
            ("ag-new", "Rate this project", "", 20),
        ]
        .map(|(id, title, cwd, at)| (id.into(), title.into(), cwd.into(), at));
        assert_eq!(all, expected);
    }

    #[test]
    fn filters() {
        let home = home();
        let all = RecallQuery {
            limit: 50,
            ..RecallQuery::default()
        };
        let cases: [(&str, RecallQuery, &[&str]); 8] = [
            ("limit", RecallQuery { limit: 2, ..all }, &["s1", "titled"]),
            ("no room", RecallQuery { limit: 0, ..all }, &[]),
            (
                "harness",
                RecallQuery {
                    harness: Some(HarnessId::Codex),
                    ..all
                },
                &["th-1", "th-named"],
            ),
            (
                "project and below",
                RecallQuery {
                    project: Some(Path::new("/work/app")),
                    ..all
                },
                &["s1", "titled", "named"],
            ),
            (
                "title, any case",
                RecallQuery {
                    text: "RATE limiting",
                    ..all
                },
                &["th-1", "th-named"],
            ),
            (
                "what was said",
                RecallQuery {
                    text: "format fixed",
                    ..all
                },
                &["s1"],
            ),
            (
                "title and prompt together",
                RecallQuery {
                    text: "bump the",
                    ..all
                },
                &["oc1"],
            ),
            (
                "nothing",
                RecallQuery {
                    text: "zebra",
                    ..all
                },
                &[],
            ),
        ];
        for (name, query, expected) in cases {
            let ids: Vec<String> = recall(&home, &query)
                .into_iter()
                .map(|s| s.session_id)
                .collect();
            assert_eq!(ids, expected, "{name}");
        }
        assert!(recall(&temp_dir("recall-none"), &all).is_empty());
    }

    #[test]
    fn titles() {
        let long = "word ".repeat(40);
        let cases = [
            ("## Fix  the\tbug\nmore", "Fix the bug"),
            ("\n\n> \"quoted\"", "quoted"),
            ("- item", "item"),
            ("...", "..."),
            ("こんにちは", "こんにちは"),
        ];
        for (text, expected) in cases {
            assert_eq!(title(text), expected);
        }
        let cut = title(&long);
        assert!(cut.ends_with("word…") && cut.chars().count() <= TITLE_CHARS + 1);
        assert_eq!(title(&"é".repeat(200)).chars().count(), TITLE_CHARS + 1);
    }
}
