//! Harness detection: probe `PATH` for binaries and check for the
//! conventional config directory under the given home. Antigravity is
//! `agy`, never the Gemini CLI.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::store::HarnessId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedHarness {
    pub id: HarnessId,
    /// First matching executable found on `PATH`, if any.
    pub binary: Option<PathBuf>,
    /// A binary was found: the harness can run.
    pub present: bool,
    /// Only its config directory is there (uninstalled, or not on `PATH`).
    pub config_only: bool,
    pub config_dir: PathBuf,
}

fn config_dir_for(home: &Path, id: HarnessId) -> PathBuf {
    match id {
        HarnessId::Claude => crate::store::claude_home(home),
        HarnessId::Codex => crate::store::codex_home(home),
        HarnessId::OpenCode => home.join(".config").join("opencode"),
        HarnessId::Antigravity => home.join(".gemini").join("antigravity-cli"),
        HarnessId::Acp => home.join(".config").join("acp"),
    }
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    fs::metadata(p).map(|m| m.is_file()).unwrap_or(false)
}

/// First executable among `names` found scanning the given `PATH`
/// (or the process `PATH` when `None`).
fn find_in_path(names: &[&str], path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path = match path_env {
        Some(p) => p.to_os_string(),
        None => env::var_os("PATH")?,
    };
    for dir in env::split_paths(&path) {
        for name in names {
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn detect_harnesses(home: &Path, path_env: Option<&OsStr>) -> Vec<DetectedHarness> {
    HarnessId::ALL
        .into_iter()
        .map(|id| {
            let binary = find_in_path(id.binary_names(), path_env);
            let config_dir = config_dir_for(home, id);
            let present = binary.is_some();
            DetectedHarness {
                id,
                binary,
                present,
                config_only: !present && config_dir.is_dir(),
                config_dir,
            }
        })
        .collect()
}

/// Locate the optional `skink` editor binary on `PATH`.
pub fn detect_skink(path_env: Option<&OsStr>) -> Option<PathBuf> {
    find_in_path(&["skink"], path_env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn write_exe(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn detects_binary_on_fake_path_and_config_dir() {
        let root = crate::test_support::temp_dir("detect");
        let home = root.join("home");
        let bin = root.join("bin");
        fs::create_dir_all(&home).unwrap();
        let claude = write_exe(&bin, "claude");
        write_exe(&bin, "skink");
        // A non-executable file must not count.
        fs::write(bin.join("codex"), "not a binary\n").unwrap();

        let path_env: OsString = env::join_paths([&bin]).unwrap();
        let detected = detect_harnesses(&home, Some(&path_env));

        let claude_hit = detected.iter().find(|d| d.id == HarnessId::Claude).unwrap();
        assert_eq!(claude_hit.binary.as_deref(), Some(claude.as_path()));
        assert!(claude_hit.present && !claude_hit.config_only);
        assert_eq!(claude_hit.config_dir, home.join(".claude"));

        let codex = detected.iter().find(|d| d.id == HarnessId::Codex).unwrap();
        assert_eq!(codex.binary, None);
        assert!(!codex.present);

        let agy = detected
            .iter()
            .find(|d| d.id == HarnessId::Antigravity)
            .unwrap();
        assert_eq!(agy.binary, None);
        assert_eq!(agy.config_dir, home.join(".gemini/antigravity-cli"));

        assert_eq!(
            detect_skink(Some(&path_env)).as_deref(),
            Some(bin.join("skink").as_path())
        );
        assert_eq!(detect_skink(Some(OsStr::new(""))), None);
    }

    #[test]
    fn config_dir_alone_is_not_present() {
        let root = crate::test_support::temp_dir("detect-config");
        let home = root.join("home");
        let bin = root.join("empty-bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(home.join(".config/opencode")).unwrap();

        let path_env: OsString = env::join_paths([&bin]).unwrap();
        let detected = detect_harnesses(&home, Some(&path_env));
        let oc = detected
            .iter()
            .find(|d| d.id == HarnessId::OpenCode)
            .unwrap();
        assert_eq!(oc.binary, None);
        assert!(!oc.present && oc.config_only);
        assert_eq!(oc.config_dir, home.join(".config/opencode"));
    }
}
