//! Read-only `git diff` pane. Rows are classified by a table on the prefix.
//!
//! [`DiffCache`] memoises the computed diff for 2s per cwd, so a frame
//! does not spawn git on every draw; untracked files are included.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

pub const MAX_ROWS: usize = 2000;
/// Untracked files appended (best effort) after the tracked diff.
const MAX_UNTRACKED: usize = 20;
/// How long a [`DiffCache`] entry is reused for the same cwd.
const REFRESH: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Add,
    Del,
    Hunk,
    Header,
    Binary,
    Ctx,
}

/// Classify one diff line by prefix (header lines first: `+++`/`---` are not add/del).
pub fn classify(line: &str) -> DiffKind {
    const TABLE: &[(&str, DiffKind)] = &[
        ("diff --git ", DiffKind::Header),
        ("index ", DiffKind::Header),
        ("---", DiffKind::Header),
        ("+++", DiffKind::Header),
        ("Binary files ", DiffKind::Binary),
        ("@@ ", DiffKind::Hunk),
        ("+", DiffKind::Add),
        ("-", DiffKind::Del),
    ];
    for (prefix, kind) in TABLE {
        if line.starts_with(prefix) {
            return *kind;
        }
    }
    DiffKind::Ctx
}

/// Run git, returning stdout lossily decoded on success only.
fn run_git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffScope {
    #[default]
    FullRepo,
    Session,
}

impl DiffScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullRepo => "repo",
            Self::Session => "session",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::FullRepo => Self::Session,
            Self::Session => Self::FullRepo,
        }
    }
}

/// Snapshot current `HEAD` commit sha for session-scoped diffs.
pub fn snapshot_head(cwd: &Path) -> Option<String> {
    run_git(cwd, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Tracked changes: `git diff <base>` (or `HEAD`), falling back to plain
/// `git diff`; "" when neither runs. (Untracked inclusion lives in [`DiffCache`].)
pub fn git_diff_against(cwd: &Path, base: Option<&str>) -> String {
    if let Some(rev) = base
        && let Some(text) = run_git(cwd, &["diff", rev])
    {
        return text;
    }
    git_diff(cwd)
}

/// Tracked changes: `git diff HEAD`, falling back to plain `git diff`;
/// "" when neither runs. (Untracked inclusion lives in [`DiffCache`].)
pub fn git_diff(cwd: &Path) -> String {
    for args in [&["diff", "HEAD"][..], &["diff"][..]] {
        if let Some(text) = run_git(cwd, args) {
            return text;
        }
    }
    String::new()
}

/// Full diff text for `cwd`: tracked diff plus `git diff --no-index`
/// for up to [`MAX_UNTRACKED`] untracked files from
/// `git status --porcelain --untracked-files=normal`.
/// `"(no git repository)"` when git/the probe fails, `"(no diff)"` when
/// a repo has no changes at all.
fn compute_diff(cwd: &Path, scope: DiffScope, base_rev: Option<&str>) -> String {
    if run_git(cwd, &["rev-parse", "--git-dir"]).is_none() {
        return "(no git repository)".to_string();
    }
    let mut text = match scope {
        DiffScope::FullRepo => git_diff(cwd),
        DiffScope::Session => git_diff_against(cwd, base_rev),
    };
    if let Some(status) = run_git(cwd, &["status", "--porcelain", "--untracked-files=normal"]) {
        let mut count = 0;
        for line in status.lines() {
            if count >= MAX_UNTRACKED {
                break;
            }
            let Some(rest) = line.strip_prefix("?? ") else {
                continue;
            };
            count += 1;
            let file = rest
                .trim()
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or_else(|| rest.trim());
            // Exit 1 just means "differences found"; take stdout regardless.
            let Ok(out) = Command::new("git")
                .args(["diff", "--no-index", "--", "/dev/null"])
                .arg(file)
                .current_dir(cwd)
                .output()
            else {
                continue;
            };
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&String::from_utf8_lossy(&out.stdout));
        }
    }
    if text.trim().is_empty() {
        "(no diff)".to_string()
    } else {
        text
    }
}

/// Cached diff text per cwd, recomputed when the cwd/scope changes or the
/// entry is older than 2 seconds.
pub struct DiffCache {
    cwd: PathBuf,
    scope: DiffScope,
    base_rev: Option<String>,
    at: Instant,
    text: String,
}

impl DiffCache {
    pub fn new() -> Self {
        Self {
            cwd: PathBuf::new(),
            scope: DiffScope::FullRepo,
            base_rev: None,
            // Backdated so the first call always computes.
            at: Instant::now()
                .checked_sub(Duration::from_secs(3600))
                .unwrap_or_else(Instant::now),
            text: String::new(),
        }
    }

    pub fn scope(&self) -> DiffScope {
        self.scope
    }

    pub fn toggle_scope(&mut self) -> DiffScope {
        self.scope = self.scope.toggle();
        self.text.clear();
        self.scope
    }

    pub fn text(&mut self, cwd: &Path) -> &str {
        if self.cwd != cwd {
            self.base_rev = snapshot_head(cwd);
        }
        if self.text.is_empty() || self.cwd != cwd || self.at.elapsed() > REFRESH {
            self.text = compute_diff(cwd, self.scope, self.base_rev.as_deref());
            self.cwd = cwd.to_path_buf();
            self.at = Instant::now();
        }
        &self.text
    }
}

impl Default for DiffCache {
    fn default() -> Self {
        Self::new()
    }
}

/// (kind, text) rows, capped at [`MAX_ROWS`].
pub fn diff_rows(text: &str) -> Vec<(DiffKind, String)> {
    text.lines()
        .take(MAX_ROWS)
        .map(|l| (classify(l), l.to_string()))
        .collect()
}

/// Truncate to `max` terminal columns (no wrap); wide chars count 2.
fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + cw > max {
            break;
        }
        width += cw;
        out.push(ch);
    }
    out
}

/// Render `rows` in `area` starting at `scroll`, clamped to
/// `min(scroll, total - height)`; returns the scroll actually used.
pub fn render_rows(
    frame: &mut Frame,
    rows: &[(DiffKind, String)],
    scroll: usize,
    area: Rect,
    theme: &Theme,
) -> usize {
    let height = area.height as usize;
    let start = scroll.min(rows.len().saturating_sub(height));
    if area.width == 0 || height == 0 {
        return start;
    }
    let width = area.width as usize;
    let shown: Vec<Line<'static>> = rows[start..(start + height).min(rows.len())]
        .iter()
        .map(|(kind, l)| {
            let style = match kind {
                DiffKind::Add => theme.green(),
                DiffKind::Del => theme.red(),
                DiffKind::Hunk => theme.purple(),
                DiffKind::Header => theme.blue(),
                DiffKind::Binary => theme.dim(),
                DiffKind::Ctx => theme.fg(),
            };
            Line::from(Span::styled(truncate(l, width), style))
        })
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
    start
}

pub fn render(frame: &mut Frame, area: Rect, cwd: &Path, theme: &Theme) {
    let text = compute_diff(cwd, DiffScope::FullRepo, None);
    if text == "(no diff)" || text == "(no git repository)" {
        frame.render_widget(Paragraph::new(Span::styled(text, theme.dim())), area);
        return;
    }
    let rows = diff_rows(&text);
    render_rows(frame, &rows, 0, area, theme);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "everycode-ec-tui-diff-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git must be available for this test");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn classify_table() {
        for (line, want) in [
            ("diff --git a/x b/x", DiffKind::Header),
            ("index abc1234..def5678", DiffKind::Header),
            ("--- a/x.rs", DiffKind::Header),
            ("+++ b/x.rs", DiffKind::Header),
            ("Binary files a/x.png and b/x.png differ", DiffKind::Binary),
            ("@@ -1,2 +1,3 @@ fn main", DiffKind::Hunk),
            ("+let x = 1;", DiffKind::Add),
            ("-let y = 2;", DiffKind::Del),
            (" let z = 3;", DiffKind::Ctx),
            ("", DiffKind::Ctx),
            ("\\ No newline at end of file", DiffKind::Ctx),
        ] {
            assert_eq!(classify(line), want, "{line:?}");
        }
    }

    #[test]
    fn rows_cap_and_order() {
        let big = "+x\n".repeat(MAX_ROWS + 500);
        let rows = diff_rows(&big);
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(rows.iter().all(|(k, _)| *k == DiffKind::Add));
    }

    #[test]
    fn untracked_files_included_and_cached() {
        let dir = temp_dir("untracked");
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("new.txt"), "untracked-marker-xyz\n").unwrap();

        let mut cache = DiffCache::new();
        let text = cache.text(&dir).to_string();
        assert!(text.contains("untracked-marker-xyz"), "{text}");

        // Within the 2s TTL the cached text is reused verbatim.
        std::fs::write(dir.join("later.txt"), "later-marker-abc\n").unwrap();
        assert!(!cache.text(&dir).contains("later-marker-abc"));

        // After expiry (backdated here instead of sleeping) it recomputes.
        cache.at = Instant::now().checked_sub(Duration::from_secs(3)).unwrap();
        assert!(cache.text(&dir).contains("later-marker-abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_repo_and_no_diff_markers() {
        let plain = temp_dir("plain");
        let mut cache = DiffCache::new();
        assert!(cache.text(&plain).starts_with("(no git repository)"));

        let repo = temp_dir("clean");
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "hi\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        assert_eq!(cache.text(&repo), "(no diff)");
        let _ = std::fs::remove_dir_all(&plain);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn render_rows_clamps_scroll() {
        let rows: Vec<(DiffKind, String)> = (1..=10)
            .map(|i| (DiffKind::Add, format!("+row{i}")))
            .collect();
        let mut term = Terminal::new(TestBackend::new(20, 3)).unwrap();
        let mut used = usize::MAX;
        term.draw(|f| {
            let area = f.area();
            used = render_rows(f, &rows, 999, area, &Theme::new(true));
        })
        .unwrap();
        assert_eq!(used, 7);
        let buf = term.backend().buffer().clone();
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("+row10"), "{text}");
        assert!(!text.contains("+row7"), "{text}");
    }
}
