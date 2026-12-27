//! What the user last picked (`~/.everycode/state.toml`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::{HarnessId, write_atomic};

/// One harness's choices. `None` leaves the harness its own default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
}

impl HarnessPrefs {
    /// Blank values mean the default, as an absent key does.
    fn normalized(self) -> HarnessPrefs {
        let clean = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        HarnessPrefs {
            model: clean(self.model),
            effort: clean(self.effort),
            mode: clean(self.mode),
            binary: clean(self.binary),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefs {
    pub last_harness: Option<HarnessId>,
    harnesses: BTreeMap<&'static str, HarnessPrefs>,
}

/// The file. `modes`, `models` and `efforts` are the shape of 0.1.0's first
/// builds; they are read, never written.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StateFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    last_harness: Option<String>,
    harness: BTreeMap<String, HarnessPrefs>,
    #[serde(skip_serializing)]
    modes: BTreeMap<String, String>,
    #[serde(skip_serializing)]
    models: BTreeMap<String, String>,
    #[serde(skip_serializing)]
    efforts: BTreeMap<String, String>,
}

impl Prefs {
    pub fn state_path(global: &Path) -> PathBuf {
        global.join("state.toml")
    }

    /// A missing or unreadable file gives the defaults.
    pub fn load(global: &Path) -> Prefs {
        let file: StateFile = fs::read_to_string(Prefs::state_path(global))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        let mut prefs = Prefs {
            last_harness: file.last_harness.as_deref().and_then(HarnessId::parse),
            ..Prefs::default()
        };
        for id in HarnessId::ALL {
            let key = id.as_str();
            let own = file.harness.get(key).cloned().unwrap_or_default();
            prefs.set_harness(
                id,
                HarnessPrefs {
                    model: own.model.or_else(|| file.models.get(key).cloned()),
                    effort: own.effort.or_else(|| file.efforts.get(key).cloned()),
                    mode: own.mode.or_else(|| file.modes.get(key).cloned()),
                    binary: own.binary,
                },
            );
        }
        prefs
    }

    pub fn save(&self, global: &Path) -> io::Result<()> {
        let file = StateFile {
            last_harness: self.last_harness.map(|id| id.as_str().to_owned()),
            harness: self
                .harnesses
                .iter()
                .map(|(id, prefs)| ((*id).to_owned(), prefs.clone()))
                .collect(),
            ..StateFile::default()
        };
        let text = toml::to_string_pretty(&file).map_err(io::Error::other)?;
        write_atomic(&Prefs::state_path(global), &text)
    }

    pub fn harness(&self, id: HarnessId) -> HarnessPrefs {
        self.harnesses.get(id.as_str()).cloned().unwrap_or_default()
    }

    pub fn set_harness(&mut self, id: HarnessId, prefs: HarnessPrefs) {
        let prefs = prefs.normalized();
        if prefs == HarnessPrefs::default() {
            self.harnesses.remove(id.as_str());
        } else {
            self.harnesses.insert(id.as_str(), prefs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(s: &str) -> Option<String> {
        Some(s.to_owned())
    }

    #[test]
    fn loads_every_file_shape() {
        let opus = HarnessPrefs {
            model: some("opus"),
            effort: some("high"),
            mode: some("plan"),
            binary: None,
        };
        let cases = [
            ("missing", None, None, HarnessPrefs::default()),
            (
                "malformed",
                Some("last_harness = ["),
                None,
                HarnessPrefs::default(),
            ),
            (
                "old maps",
                Some(
                    "last_harness = \"claude\"\n[modes]\nclaude = \"plan\"\n[models]\nclaude = \"opus\"\n[efforts]\nclaude = \"high\"\n",
                ),
                Some(HarnessId::Claude),
                opus.clone(),
            ),
            (
                "new tables win over old maps",
                Some(
                    "last_harness = \"gone\"\n[models]\nclaude = \"old\"\n[harness.claude]\nmodel = \"opus\"\neffort = \"high\"\nmode = \"plan\"\n",
                ),
                None,
                opus,
            ),
        ];
        for (name, text, last, claude) in cases {
            let dir = crate::test_support::temp_dir("prefs");
            if let Some(text) = text {
                fs::write(Prefs::state_path(&dir), text).unwrap();
            }
            let prefs = Prefs::load(&dir);
            assert_eq!(prefs.last_harness, last, "{name}");
            assert_eq!(prefs.harness(HarnessId::Claude), claude, "{name}");
        }
    }

    #[test]
    fn saves_and_clears() {
        let dir = crate::test_support::temp_dir("prefs-save").join("store");
        let mut prefs = Prefs {
            last_harness: Some(HarnessId::Codex),
            ..Prefs::default()
        };
        let codex = HarnessPrefs {
            model: some("m"),
            binary: some("/opt/codex"),
            ..HarnessPrefs::default()
        };
        prefs.set_harness(HarnessId::Codex, codex.clone());
        prefs.save(&dir).unwrap();
        assert_eq!(Prefs::load(&dir), prefs);
        assert_eq!(Prefs::load(&dir).harness(HarnessId::Codex), codex);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");

        prefs.set_harness(
            HarnessId::Codex,
            HarnessPrefs {
                model: some(" "),
                ..HarnessPrefs::default()
            },
        );
        prefs.save(&dir).unwrap();
        assert_eq!(
            Prefs::load(&dir).harness(HarnessId::Codex),
            HarnessPrefs::default()
        );
    }
}
