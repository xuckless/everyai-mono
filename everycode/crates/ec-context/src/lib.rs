//! The part of `everycode` that knows the harnesses' files: which harnesses
//! are here, the shared context store and its links into each of them, and
//! their earlier sessions.
//!
//! Transcripts are only ever read. Paths come from the caller's home or
//! [`Store`]; only `CLAUDE_CONFIG_DIR` and `CODEX_HOME` are taken from the
//! environment, as the harnesses do.

mod detect;
mod handoff;
mod history;
mod links;
mod prefs;
mod project;
mod recall;
mod store;

pub use detect::{DetectedHarness, detect_harnesses, detect_skink};
pub use handoff::{Handoff, handoff_packet};
pub use history::{HistoryItem, read_history};
pub use links::{SyncAction, SyncEntry, SyncOptions, SyncReport, sync};
pub use prefs::{HarnessPrefs, Prefs};
pub use project::{Skill, project_files, skills};
pub use recall::{RecallQuery, SessionSummary, recall};
pub use store::{
    HarnessId, STORE_DIR_NAME, Store, StoreDir, claude_home, codex_home, git_root, project_slug,
};

#[cfg(test)]
mod test_support {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A new empty directory under the system's temporary one.
    pub fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ec-context-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    pub fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Everything under `root`: folders end in `/`, links read `-> target`.
    pub fn tree(root: &Path) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if let Ok(to) = fs::read_link(&path) {
                    found.insert(name, format!("-> {}", to.display()));
                } else if path.is_dir() {
                    found.insert(name + "/", String::new());
                    dirs.push(path);
                } else {
                    found.insert(name, fs::read_to_string(&path).unwrap());
                }
            }
        }
        found
    }

    /// Git without the user's own settings.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}
