//! Harness ids, store paths, and git-root and slug helpers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// One of the coding harnesses everycode can project context into / recall from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HarnessId {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    Acp,
}

impl HarnessId {
    pub const ALL: [HarnessId; 5] = [
        HarnessId::Claude,
        HarnessId::Codex,
        HarnessId::OpenCode,
        HarnessId::Antigravity,
        HarnessId::Acp,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            HarnessId::Claude => "claude",
            HarnessId::Codex => "codex",
            HarnessId::OpenCode => "opencode",
            HarnessId::Antigravity => "antigravity",
            HarnessId::Acp => "acp",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Some(HarnessId::Claude),
            "codex" => Some(HarnessId::Codex),
            "opencode" => Some(HarnessId::OpenCode),
            "antigravity" | "antigravity-cli" | "agy" => Some(HarnessId::Antigravity),
            "acp" => Some(HarnessId::Acp),
            _ => None,
        }
    }

    /// The name shown to the user.
    pub fn label(&self) -> &'static str {
        match self {
            HarnessId::Claude => "Claude Code",
            HarnessId::Codex => "Codex",
            HarnessId::OpenCode => "OpenCode",
            HarnessId::Antigravity => "Antigravity",
            HarnessId::Acp => "ACP agent",
        }
    }

    /// Executable names probed on `PATH`. Antigravity ships as `agy`
    /// (explicitly *not* the Gemini CLI).
    pub fn binary_names(&self) -> &'static [&'static str] {
        match self {
            HarnessId::Claude => &["claude"],
            HarnessId::Codex => &["codex"],
            HarnessId::OpenCode => &["opencode"],
            HarnessId::Antigravity => &["agy", "antigravity"],
            HarnessId::Acp => &["acp"],
        }
    }

    /// Short slug used in config-dir names and CLI arguments.
    pub fn slug(&self) -> &'static str {
        self.as_str()
    }
}

/// Resolved canonical store locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    /// `~/.everycode`
    pub global: PathBuf,
    /// The git worktree root around the working directory, if any.
    pub repo_root: Option<PathBuf>,
    /// `<repo_root>/.everycode`, if inside a repo (it may not exist).
    pub repo: Option<PathBuf>,
}

impl Store {
    pub fn resolve(home: &Path, cwd: &Path) -> Store {
        let repo_root = git_root(cwd);
        let repo = repo_root.as_ref().map(|r| r.join(STORE_DIR_NAME));
        Store {
            global: home.join(STORE_DIR_NAME),
            repo_root,
            repo,
        }
    }

    /// The user's home directory, derived from the `~/.everycode` path.
    pub fn home(&self) -> PathBuf {
        self.global
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// The directory for `kind`: the repo store inside a repo, else the
    /// global one. Nothing is created; see [`Store::ensure_dir`].
    pub fn dir(&self, kind: StoreDir) -> PathBuf {
        self.repo.as_ref().unwrap_or(&self.global).join(kind.name())
    }

    /// Create [`Store::dir`] at the first write into it, and keep a repo's
    /// scratch folder out of git.
    pub fn ensure_dir(&self, kind: StoreDir) -> io::Result<PathBuf> {
        let dir = self.dir(kind);
        fs::create_dir_all(&dir)?;
        if let Some(root) = &self.repo_root {
            crate::links::update_exclude(root, &[])?;
        }
        Ok(dir)
    }
}

/// Folders of a store. They exist only once something was written to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreDir {
    Memory,
    Skills,
    Plans,
    Scratch,
}

impl StoreDir {
    pub fn name(self) -> &'static str {
        match self {
            StoreDir::Memory => "memory",
            StoreDir::Skills => "skills",
            StoreDir::Plans => "plans",
            StoreDir::Scratch => "scratch",
        }
    }
}

/// Replace a file in one step: readers see the old text or the new one.
/// A symlinked file is replaced where it really lives.
pub(crate) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temp, text)
        .and_then(|()| fs::rename(&temp, &path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
}

pub const STORE_DIR_NAME: &str = ".everycode";

/// Walk up from `cwd` looking for a `.git` entry (directory *or* file,
/// the latter being a linked worktree / submodule).
pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    let start = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(cwd)
    };
    let mut dir: Option<&Path> = Some(&start);
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// Claude Code's project folder name: everything but ASCII letters and
/// digits becomes `-`.
pub fn project_slug(dir: &Path) -> String {
    dir.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Resolve Claude Code's config directory (`CLAUDE_CONFIG_DIR`, else `<home>/.claude`).
pub fn claude_home(home: &Path) -> PathBuf {
    env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"))
}

/// Resolve Codex CLI's home directory (`CODEX_HOME`, else `<home>/.codex`).
pub fn codex_home(home: &Path) -> PathBuf {
    env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"))
}

/// Unset in this crate's tests, so none of them can reach a real config dir.
fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty() && !cfg!(test))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_id_names_and_parse() {
        let cases: [(HarnessId, &str, &str, &[&str]); 5] = [
            (HarnessId::Claude, "claude", "Claude Code", &["claude"]),
            (HarnessId::Codex, "codex", "Codex", &["codex"]),
            (HarnessId::OpenCode, "opencode", "OpenCode", &["opencode"]),
            (
                HarnessId::Antigravity,
                "antigravity",
                "Antigravity",
                &["agy", "antigravity"],
            ),
            (HarnessId::Acp, "acp", "ACP agent", &["acp"]),
        ];
        for (id, name, label, bins) in cases {
            assert_eq!(id.label(), label);
            assert_eq!(id.as_str(), name);
            assert_eq!(id.slug(), name);
            assert_eq!(HarnessId::parse(name), Some(id));
            assert_eq!(id.binary_names(), bins);
            assert!(!bins.contains(&"gemini"), "no Gemini CLI binary for {name}");
        }
        assert_eq!(HarnessId::parse("Claude-Code"), Some(HarnessId::Claude));
        assert_eq!(HarnessId::parse("agy"), Some(HarnessId::Antigravity));
        assert_eq!(HarnessId::parse("gemini"), None);
        assert_eq!(HarnessId::parse("bogus"), None);
    }

    #[test]
    fn git_root_and_slug() {
        let root = crate::test_support::temp_dir("gitroot");
        let nested = root.join("a/b/c");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(git_root(&nested), None);
        fs::create_dir_all(root.join(".git")).unwrap();
        assert_eq!(git_root(&nested), Some(root.clone()));
        // `.git` as a file (worktree) also counts.
        let wt = root.join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
        assert_eq!(git_root(&wt), Some(wt.clone()));

        assert_eq!(
            project_slug(Path::new("/home/x/my.repo_2")),
            "-home-x-my-repo-2"
        );
    }

    #[test]
    fn store_dirs_are_created_at_the_first_write() {
        let root = crate::test_support::temp_dir("ensure");
        let (home, repo) = (root.join("home"), root.join("repo"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();

        let store = Store::resolve(&home, &repo.join("src"));
        assert_eq!(store.global, home.join(".everycode"));
        assert_eq!(store.repo_root.as_deref(), Some(repo.as_path()));
        assert_eq!(
            store.dir(StoreDir::Plans),
            repo.join(".everycode").join("plans")
        );
        assert!(!repo.join(".everycode").exists() && !home.exists());

        let scratch = store.ensure_dir(StoreDir::Scratch).unwrap();
        assert!(scratch.is_dir());
        assert_eq!(fs::read_dir(repo.join(".everycode")).unwrap().count(), 1);
        let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/.everycode/scratch\n"), "{exclude}");

        let outside = Store::resolve(&home, &home);
        assert_eq!((&outside.repo_root, &outside.repo), (&None, &None));
        assert_eq!(
            outside.dir(StoreDir::Memory),
            home.join(".everycode/memory")
        );
    }
}
