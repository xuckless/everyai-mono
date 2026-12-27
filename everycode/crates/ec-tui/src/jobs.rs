//! Slow work off the interface thread. Each job answers with one [`Done`].

use crate::diff::FileDiff;
use crate::git::Landing;
use crate::info::Info;
use ec_context::{HarnessId, HistoryItem, SessionSummary, Skill};
use ec_harness::{Catalog, HarnessAdapter, HarnessEvent, SessionConfig};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Tabs are named by id: they may have moved or closed meanwhile.
pub type TabId = u64;

pub enum Done {
    Branch(PathBuf, Option<String>),
    Files(PathBuf, Vec<String>),
    Installed(Vec<HarnessId>),
    Recent(Vec<SessionSummary>),
    /// For the session picker, with the words searched for.
    Found(String, Vec<SessionSummary>),
    History(TabId, Result<Vec<HistoryItem>, String>),
    Changes(TabId, Result<Vec<FileDiff>, String>),
    Catalog(HarnessId, Result<Catalog, String>),
    Worktree(TabId, Result<PathBuf, String>),
    Landed(TabId, Result<Landing, String>),
    Dropped(TabId, Result<(), String>),
    /// What deleting the worktree would lose.
    Losing(TabId, Result<Option<&'static str>, String>),
    Skills(Vec<Skill>),
    /// Text to put into a tab's input.
    Insert(TabId, String),
    Info(Info),
    Say(String),
    Fail(String),
}

pub struct Jobs {
    tx: Sender<Done>,
    pub rx: Receiver<Done>,
}

impl Default for Jobs {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx }
    }
}

impl Jobs {
    pub fn spawn(&self, job: impl FnOnce() -> Done + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // The interface may be gone by now.
            let _ = tx.send(job());
        });
    }
}

const PROBE_LIMIT: Duration = Duration::from_secs(25);

/// Ask a harness what it offers, without a conversation.
pub fn probe(mut adapter: Box<dyn HarnessAdapter>, cfg: SessionConfig) -> Result<Catalog, String> {
    adapter.probe(cfg).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let mut catalog = Catalog::default();
    let mut end = None;
    while end.is_none() && started.elapsed() < PROBE_LIMIT {
        for ev in adapter.poll_events() {
            match ev {
                HarnessEvent::Catalog(c) => {
                    crate::session::merge_catalog(&mut catalog, c);
                    end = Some(Ok(()));
                }
                HarnessEvent::Exited(why) => {
                    end.get_or_insert(Err(why));
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    adapter.stop();
    end.unwrap_or_else(|| Err("no answer".into()))
        .map(|()| catalog)
}
