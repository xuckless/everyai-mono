//! Canonical context store, shallow symlink projection, and cross-harness
//! session recall for `everycode`.
//!
//! Attribution: logic written fresh from the everycode spec (TODO §4.1/§4.2);
//! the symlink policy is adopt-first per §4.1 — a real file is never
//! clobbered without explicit adoption.
//!
//! Responsibilities:
//! - Manage canonical `~/.everycode/` (global) and `.everycode/` (repo) trees
//!   for instructions, memory, skills, plans, and scratchpads.
//! - Project shallow symlinks into each harness's native discovery paths
//!   (`CLAUDE.md`, `AGENTS.md`, `~/.claude/skills`, etc.) and record
//!   repo-local links in `.git/info/exclude`.
//! - Read-only indexing and handoff recall across native transcript
//!   directories (Claude Code, Codex, OpenCode, Antigravity) without
//!   converting formats.

pub mod detect;
pub mod links;
pub mod recall;
pub mod store;

pub use detect::{DetectedHarness, detect_harnesses, detect_skink};
pub use links::{ApplyReport, LinkAction, LinkPlan, apply_links, git_exclude, plan_links};
pub use recall::{
    SessionSummary, SessionTurn, handoff_packet, read_session_turns, read_sessions,
    read_sessions_recent, search_sessions,
};
pub use store::{
    HarnessId, Manifest, Prefs, STORE_DIR_NAME, Store, claude_home, codex_home, git_root,
    project_slug,
};

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Unique empty directory under the OS temp dir (no tempfile dep).
    pub fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "everycode-ec-context-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
