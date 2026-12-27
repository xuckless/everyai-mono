//! Right-click menus: one table row per place that can be clicked.

use crate::action::Action;
use crate::menubar::{Entry, HANDOFF, SEP, e, s, w};

/// What was clicked; an index into [`MENUS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    Tab,
    Message,
    Tool,
    Panel,
    Composer,
    Status,
}

/// Where an entry applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    Selection,
    File,
    Session,
}

/// What is true about the thing clicked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub selection: bool,
    pub file: bool,
    pub session: bool,
}

impl When {
    pub fn applies(self, f: &Facts) -> bool {
        match self {
            Self::Always => true,
            Self::Selection => f.selection,
            Self::File => f.file,
            Self::Session => f.session,
        }
    }
}

pub(crate) static MENUS: &[(Spot, &[Entry])] = &[
    (
        Spot::Tab,
        &[
            e("New session", Action::NewTab),
            e("Rename…", Action::RenameTab),
            e("Pin or unpin", Action::PinTab),
            w(When::Session, "Fork", Action::Fork),
            SEP,
            e("Close", Action::CloseTab),
            e("Close others", Action::CloseOthers),
            e("Reopen closed tab", Action::ReopenTab),
        ],
    ),
    (
        Spot::Message,
        &[
            w(When::Selection, "Copy selection", Action::Copy),
            e("Copy message", Action::CopyEntry),
            e("Show or fold", Action::Unfold),
            SEP,
            s("Hand off to", HANDOFF),
            e("Fork", Action::Fork),
            SEP,
            e("Save to memory", Action::SaveMemory),
            e("Save to scratchpad", Action::SaveScratch),
        ],
    ),
    (
        Spot::Tool,
        &[
            w(When::Selection, "Copy selection", Action::Copy),
            e("Show or fold", Action::Unfold),
            e("Copy output", Action::CopyOutput),
            e("Copy command or path", Action::CopyEntry),
            SEP,
            w(When::File, "Open file beside the chat", Action::ViewFile),
            w(When::File, "Edit file", Action::EditFile),
            e("Show all changes", Action::Changes),
        ],
    ),
    (
        Spot::Panel,
        &[
            w(When::File, "Edit file", Action::EditFile),
            w(When::File, "View whole file", Action::ViewFile),
            e("Show all changes", Action::Changes),
            e("This session or all changes", Action::ChangesScope),
            SEP,
            e("Close panel", Action::ClosePanel),
        ],
    ),
    (
        Spot::Composer,
        &[
            e("Paste", Action::Paste),
            e("Attach file…", Action::AttachFile),
            e("Insert skill…", Action::AttachSkill),
            e("Write in editor", Action::Editor),
            SEP,
            e("Clear", Action::ClearInput),
        ],
    ),
    (
        Spot::Status,
        &[
            e("Harness…", Action::PickHarness),
            e("Model…", Action::PickModel),
            e("Effort…", Action::PickEffort),
            e("Mode…", Action::PickMode),
            SEP,
            w(When::Session, "Usage", Action::Usage),
            w(When::Session, "Compact context", Action::Compact),
        ],
    ),
];

/// Entries for `spot` that apply; the dropdown trims loose separators.
pub fn menu_for(spot: Spot, facts: &Facts) -> Vec<&'static Entry> {
    MENUS
        .iter()
        .filter(|(s, _)| *s == spot)
        .flat_map(|(_, entries)| entries.iter())
        .filter(|en| en.when.applies(facts))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_appear_only_where_they_apply() {
        let labels = |spot, facts: Facts| -> Vec<&str> {
            menu_for(spot, &facts).iter().map(|e| e.label).collect()
        };
        let all = Facts {
            selection: true,
            file: true,
            session: true,
        };
        for (spot, label) in [
            (Spot::Message, "Copy selection"),
            (Spot::Tool, "Edit file"),
            (Spot::Panel, "Edit file"),
            (Spot::Status, "Usage"),
            (Spot::Tab, "Fork"),
        ] {
            assert!(labels(spot, all).contains(&label), "{spot:?} {label}");
            assert!(
                !labels(spot, Facts::default()).contains(&label),
                "{spot:?} {label}"
            );
        }
        for (spot, _) in MENUS {
            assert!(
                labels(*spot, Facts::default())
                    .iter()
                    .any(|l| !l.is_empty()),
                "{spot:?} is empty"
            );
        }
    }
}
