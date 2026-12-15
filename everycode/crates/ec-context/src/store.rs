//! Canonical store paths, manifest, git-root and slug helpers.
//!
//! Attribution: logic written fresh from the everycode spec (TODO §4.1);
//! symlink policy is adopt-first per TODO §4.1 — never clobber a real file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
    /// Git worktree root containing `.everycode`, if any.
    pub repo_root: Option<PathBuf>,
    /// `<repo_root>/.everycode`, if inside a repo.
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

    /// Create the canonical directories (and a default `manifest.toml` in
    /// each store that lacks one). Never overwrites existing files.
    pub fn ensure(&self) -> io::Result<()> {
        for sub in ["memory", "skills", "scratch"] {
            fs::create_dir_all(self.global.join(sub))?;
        }
        Manifest::init(&self.global.join("manifest.toml"))?;
        if let Some(repo) = &self.repo {
            for sub in ["memory", "skills", "plans", "scratch"] {
                fs::create_dir_all(repo.join(sub))?;
            }
            Manifest::init(&repo.join("manifest.toml"))?;
        }
        Ok(())
    }
}

/// `manifest.toml` in each canonical store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub ignore: Vec<String>,
}

impl Default for Manifest {
    fn default() -> Self {
        Manifest {
            version: 1,
            ignore: Vec::new(),
        }
    }
}

impl Manifest {
    /// Missing file is a default manifest; malformed TOML is an error.
    pub fn load(path: &Path) -> io::Result<Manifest> {
        match fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Manifest::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let text =
            toml::to_string(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, text)
    }

    /// Write a default manifest iff none exists yet.
    pub fn init(path: &Path) -> io::Result<()> {
        if path.exists() {
            return Ok(());
        }
        Manifest::default().save(path)
    }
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

/// Claude Code's project slug style: path separators and dots become `-`.
pub fn project_slug(repo: &Path) -> String {
    repo.to_string_lossy().replace(['/', '.'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_id_names_and_parse() {
        let cases: [(HarnessId, &str, &[&str]); 5] = [
            (HarnessId::Claude, "claude", &["claude"]),
            (HarnessId::Codex, "codex", &["codex"]),
            (HarnessId::OpenCode, "opencode", &["opencode"]),
            (
                HarnessId::Antigravity,
                "antigravity",
                &["agy", "antigravity"],
            ),
            (HarnessId::Acp, "acp", &["acp"]),
        ];
        for (id, name, bins) in cases {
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
            project_slug(Path::new("/home/x/my.repo")),
            "-home-x-my-repo"
        );
        assert_eq!(project_slug(Path::new("/tmp/repo")), "-tmp-repo");
    }

    #[test]
    fn manifest_round_trip_and_init() {
        let dir = crate::test_support::temp_dir("manifest");
        let path = dir.join("sub/manifest.toml");
        assert_eq!(Manifest::load(&path).unwrap(), Manifest::default());

        let m = Manifest {
            version: 1,
            ignore: vec!["*.log".into()],
        };
        m.save(&path).unwrap();
        assert_eq!(Manifest::load(&path).unwrap(), m);

        // init must not clobber an existing manifest.
        Manifest::init(&path).unwrap();
        assert_eq!(
            Manifest::load(&path).unwrap().ignore,
            vec!["*.log".to_string()]
        );
    }

    #[test]
    fn ensure_creates_store_dirs_and_manifests() {
        let root = crate::test_support::temp_dir("ensure");
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();

        let store = Store::resolve(&home, &repo.join("src"));
        assert_eq!(store.global, home.join(".everycode"));
        assert_eq!(store.repo_root.as_deref(), Some(repo.as_path()));
        assert_eq!(
            store.repo.as_deref(),
            Some(repo.join(".everycode").as_path())
        );

        store.ensure().unwrap();
        for sub in ["memory", "skills", "scratch"] {
            assert!(store.global.join(sub).is_dir(), "global/{sub}");
        }
        assert!(store.global.join("manifest.toml").is_file());
        let repo_store = store.repo.unwrap();
        for sub in ["memory", "skills", "plans", "scratch"] {
            assert!(repo_store.join(sub).is_dir(), "repo/{sub}");
        }
        assert!(repo_store.join("manifest.toml").is_file());

        // Outside a repo: only the global store.
        let plain = Store::resolve(&home, &home);
        assert_eq!(plain.repo_root, None);
        assert_eq!(plain.repo, None);
    }
}
