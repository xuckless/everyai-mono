//! One tab: a session and everything the user has open around it.

use crate::ask::Ask;
use crate::complete::Complete;
use crate::composer::Composer;
use crate::jobs::TabId;
use crate::panel::Panel;
use crate::session::{Attention, Item, Session};
use crate::text::clip;
use crate::transcript::Transcript;
use ec_context::HarnessId;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Composer,
    Ask,
}

/// What has to happen before the first prompt can go out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stage {
    #[default]
    Ready,
    /// Making a worktree; the prompt waits here.
    Worktree(Option<String>),
    /// Reading the conversation from disk.
    Loading,
}

pub struct Tab {
    pub id: TabId,
    /// Given by the user, or by the session it was opened from.
    pub name: Option<String>,
    pub pinned: bool,
    /// The prompt shared by sessions launched together.
    pub group: Option<String>,
    pub stage: Stage,
    pub session: Session,
    pub transcript: Transcript,
    pub composer: Composer,
    pub ask: Option<Ask>,
    pub focus: Focus,
    pub panel: Option<Panel>,
    pub complete: Option<Complete>,
    /// Start of a token whose popup was closed with Esc.
    pub dismissed: Option<usize>,
    /// Place in the prompt history while walking it, and the draft left behind.
    pub past: Option<usize>,
    pub draft: String,
    /// The checkout this session's worktree was made from.
    pub origin: Option<PathBuf>,
    /// Harnesses to launch beside this one with the first prompt.
    pub also: Vec<HarnessId>,
    /// Give the first prompt its own worktree.
    pub isolate: bool,
    /// When the user was told what deleting the worktree would lose.
    pub drop_asked: Option<Instant>,
    /// Last seen, to notice changes.
    pub attention: Attention,
    pub edits: u32,
    /// Lines added and removed by this session.
    pub changed: Option<(usize, usize)>,
}

impl Tab {
    pub fn new(id: TabId, session: Session) -> Self {
        Self {
            id,
            name: None,
            pinned: false,
            group: None,
            stage: Stage::Ready,
            session,
            transcript: Transcript::default(),
            composer: Composer::new(),
            ask: None,
            focus: Focus::Composer,
            panel: None,
            complete: None,
            dismissed: None,
            past: None,
            draft: String::new(),
            origin: None,
            also: Vec::new(),
            isolate: false,
            drop_asked: None,
            attention: Attention::None,
            edits: 0,
            changed: None,
        }
    }

    /// Nothing said yet: the start screen shows.
    pub fn is_blank(&self) -> bool {
        self.session.entries.is_empty() && self.stage == Stage::Ready && self.session.id.is_none()
    }

    pub fn title(&self) -> String {
        let first = || {
            self.session.entries.iter().find_map(|e| match &e.item {
                Item::User(t) => Some(clip(t, 60)),
                _ => None,
            })
        };
        let waiting = || match &self.stage {
            Stage::Worktree(Some(t)) => Some(clip(t, 60)),
            _ => None,
        };
        self.name
            .clone()
            .or_else(first)
            .or_else(waiting)
            .unwrap_or_else(|| "New session".into())
    }

    pub fn folder(&self) -> String {
        self.session
            .cfg
            .cwd
            .file_name()
            .map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned())
    }
}
