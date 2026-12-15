//! Tab bar state. Pattern ported from skink-ui (MIT/Apache-2.0): pinned
//! tabs form a prefix, closing remembers a lite snapshot for reopen, capped
//! at 20, deduped by title.

use crate::session_view::LiveSession;
use ec_harness::{SessionConfig, adapter_for};

pub const CLOSED_MAX: usize = 20;

pub enum TabKind {
    Home,
    Live(Box<LiveSession>),
}

pub struct Tab {
    pub title: String,
    pub pinned: bool,
    pub kind: TabKind,
}

impl Tab {
    pub fn home() -> Self {
        Self {
            title: "New session".into(),
            pinned: false,
            kind: TabKind::Home,
        }
    }
    pub fn is_home(&self) -> bool {
        matches!(self.kind, TabKind::Home)
    }
    pub fn live(&self) -> Option<&LiveSession> {
        match &self.kind {
            TabKind::Home => None,
            TabKind::Live(s) => Some(s),
        }
    }
    pub fn live_mut(&mut self) -> Option<&mut LiveSession> {
        match &mut self.kind {
            TabKind::Home => None,
            TabKind::Live(s) => Some(s),
        }
    }
}

/// What a closed tab can be rebuilt from (no adapter/handle survives).
#[derive(Clone)]
pub enum ClosedKind {
    Home,
    Live {
        cfg: SessionConfig,
        seed: Option<String>,
    },
}

pub struct ClosedTab {
    pub index: usize,
    pub title: String,
    pub pinned: bool,
    pub kind: ClosedKind,
}

pub struct Tabs {
    pub tabs: Vec<Tab>,
    pub active: usize,
    closed: Vec<ClosedTab>,
}

impl Tabs {
    pub fn new() -> Self {
        Self {
            tabs: vec![Tab::home()],
            active: 0,
            closed: Vec::new(),
        }
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

    pub fn push(&mut self, tab: Tab) -> usize {
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.active
    }

    /// Flip pin state; the tab moves to the end of the pinned prefix
    /// (when pinning) or just after it (when unpinning).
    pub fn toggle_pin(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs[idx].pinned = !self.tabs[idx].pinned;
        let others_pinned = (0..self.tabs.len())
            .filter(|&i| i != idx && self.tabs[i].pinned)
            .count();
        self.move_tab(idx, others_pinned);
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = match self.active {
            i if i == from => to,
            i if from < i && i <= to => i - 1,
            i if to <= i && i < from => i + 1,
            i => i,
        };
    }

    fn snapshot(&self, idx: usize) -> ClosedTab {
        let tab = &self.tabs[idx];
        let kind = match &tab.kind {
            TabKind::Home => ClosedKind::Home,
            TabKind::Live(s) => ClosedKind::Live {
                cfg: s.cfg.clone(),
                seed: s.pending_seed.clone(),
            },
        };
        ClosedTab {
            index: idx,
            title: tab.title.clone(),
            pinned: tab.pinned,
            kind,
        }
    }

    fn note_closed(&mut self, idx: usize) {
        let c = self.snapshot(idx);
        self.closed.retain(|x| x.title != c.title);
        if self.closed.len() == CLOSED_MAX {
            self.closed.remove(0);
        }
        self.closed.push(c);
    }

    /// Close tab `idx`. Pinned tabs and the last remaining tab stay.
    /// Returns whether it closed.
    pub fn close_tab(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() || self.tabs[idx].pinned || self.tabs.len() == 1 {
            return false;
        }
        self.note_closed(idx);
        self.tabs.remove(idx);
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
        }
        true
    }

    /// Close every non-pinned tab except `keep` (pinned tabs stay).
    pub fn close_others(&mut self, keep: usize) {
        let mut kept = keep.min(self.tabs.len() - 1);
        for i in (0..self.tabs.len()).rev() {
            if i != keep && self.close_tab(i) && i < kept {
                kept -= 1;
            }
        }
        self.active = kept.min(self.tabs.len() - 1);
    }

    /// Reopen the most recently closed tab, at max(original, pinned prefix).
    /// Returns the new index, or None when the ring is empty.
    pub fn reopen_closed(&mut self) -> Option<usize> {
        let c = self.closed.pop()?;
        let tab = match c.kind {
            ClosedKind::Home => Tab {
                title: c.title.clone(),
                pinned: c.pinned,
                kind: TabKind::Home,
            },
            ClosedKind::Live { cfg, seed } => {
                let adapter = adapter_for(cfg.kind, cfg.binary.as_deref());
                Tab {
                    title: c.title.clone(),
                    pinned: c.pinned,
                    kind: TabKind::Live(Box::new(LiveSession::new(adapter, cfg, seed))),
                }
            }
        };
        let at = c.index.max(self.pinned_count()).min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.active = at;
        Some(at)
    }

    pub fn closed_len(&self) -> usize {
        self.closed.len()
    }
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(t: &Tabs) -> Vec<String> {
        t.tabs.iter().map(|x| x.title.clone()).collect()
    }
    fn home_with(title: &str) -> Tab {
        Tab {
            title: title.into(),
            pinned: false,
            kind: TabKind::Home,
        }
    }

    #[test]
    fn pin_then_unpin_moves_across_prefix() {
        let mut t = Tabs::new();
        t.push(home_with("b"));
        t.push(home_with("c"));
        t.push(home_with("d")); // active = d (index 3)
        t.toggle_pin(3); // pin d -> moves before b? others_pinned=0, to=0
        assert_eq!(titles(&t), ["d", "New session", "b", "c"]);
        assert!(t.tabs[0].pinned);
        t.toggle_pin(0); // unpin d -> after pinned prefix (0 others) -> stays 0? others=0 to=0
        assert_eq!(titles(&t), ["d", "New session", "b", "c"]);
        assert!(!t.tabs[0].pinned);
    }

    #[test]
    fn pinned_stay_on_close_others() {
        let mut t = Tabs::new();
        t.push(home_with("b"));
        t.push(home_with("c"));
        t.tabs[0].pinned = true;
        t.close_others(2); // keep "c"; pinned "New session" stays, b closes
        assert_eq!(titles(&t), ["New session", "c"]);
        assert!(t.tabs[0].pinned);
    }

    #[test]
    fn close_table_and_reopen() {
        let mut t = Tabs::new();
        t.tabs[0].title = "a".into();
        t.push(home_with("b"));
        t.push(home_with("c"));
        assert!(t.close_tab(1)); // b
        assert_eq!(titles(&t), ["a", "c"]);
        // last tab refuses
        assert!(t.close_tab(0)); // a (2 tabs -> closes, 1 left)
        assert!(!t.close_tab(0)); // c alone stays
        assert_eq!(titles(&t), ["c"]);
        // pinned refuses even with others present
        t.push(home_with("d"));
        t.tabs[1].pinned = true;
        assert!(!t.close_tab(1));
        // reopen pops most recent first: "a" closed last
        assert_eq!(t.reopen_closed(), Some(t.pinned_count()));
        assert_eq!(t.tabs[t.active].title, "a");
    }

    #[test]
    fn closed_ring_caps_and_dedups_by_title() {
        let mut t = Tabs::new();
        for i in 0..25 {
            t.push(home_with(&format!("t{i}")));
            t.close_tab(t.tabs.len() - 1);
        }
        assert_eq!(t.closed_len(), 20);
        // Same title again dedups, ring does not grow.
        t.push(home_with("t24"));
        t.close_tab(t.tabs.len() - 1);
        assert_eq!(t.closed_len(), 20);
    }
}
