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

/// Resolve Claude Code's config directory (`CLAUDE_CONFIG_DIR`, else `<home>/.claude`).
pub fn claude_home(home: &Path) -> PathBuf {
    env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"))
}

/// Resolve Codex CLI's home directory (`CODEX_HOME`, else `<home>/.codex`).
pub fn codex_home(home: &Path) -> PathBuf {
    env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Persisted user preferences (`~/.everycode/state.toml`): last chosen
/// harness and per-harness mode/model/effort overrides. Absent keys mean
/// "use the harness's own default; do not override".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_harness: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub modes: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub efforts: std::collections::BTreeMap<String, String>,
}

impl Prefs {
    pub fn state_path(global_store: &Path) -> PathBuf {
        global_store.join("state.toml")
    }

    /// Load prefs from `state.toml`; missing or unreadable files return defaults.
    pub fn load(global_store: &Path) -> Self {
        let path = Self::state_path(global_store);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    /// Best-effort atomic-ish write of `state.toml`.
    pub fn save(&self, global_store: &Path) -> io::Result<()> {
        fs::create_dir_all(global_store)?;
        let body = toml::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(Self::state_path(global_store), body)
    }

    pub fn last_harness_id(&self) -> Option<HarnessId> {
        self.last_harness.as_deref().and_then(HarnessId::parse)
    }

    pub fn set_harness(&mut self, id: HarnessId) {
        self.last_harness = Some(id.as_str().to_owned());
    }

    pub fn mode_for(&self, id: HarnessId) -> Option<&str> {
        self.modes.get(id.as_str()).map(String::as_str)
    }

    pub fn set_mode_for(&mut self, id: HarnessId, mode: Option<&str>) {
        match mode.map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => {
                self.modes.insert(id.as_str().to_owned(), m.to_owned());
            }
            None => {
                self.modes.remove(id.as_str());
            }
        }
    }

    pub fn model_for(&self, id: HarnessId) -> Option<&str> {
        self.models.get(id.as_str()).map(String::as_str)
    }

    pub fn set_model_for(&mut self, id: HarnessId, model: Option<&str>) {
        match model.map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => {
                self.models.insert(id.as_str().to_owned(), m.to_owned());
            }
            None => {
                self.models.remove(id.as_str());
            }
        }
    }

    pub fn effort_for(&self, id: HarnessId) -> Option<&str> {
        self.efforts.get(id.as_str()).map(String::as_str)
    }

    pub fn set_effort_for(&mut self, id: HarnessId, effort: Option<&str>) {
        match effort.map(str::trim).filter(|s| !s.is_empty()) {
            Some(e) => {
                self.efforts.insert(id.as_str().to_owned(), e.to_owned());
            }
            None => {
                self.efforts.remove(id.as_str());
            }
        }
    }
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
