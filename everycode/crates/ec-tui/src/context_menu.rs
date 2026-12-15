//! Context-aware right-click menus (TODO §4.4). Pattern ported from
//! skink-ui (MIT/Apache-2.0): a `Spot`/`When` data table indexed by spot.

use crate::menubar::{Entry, SEP, e, s, w};

/// What was clicked; an index into [`CONTEXT_MENUS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    Tab,
    Message,
    CodeBlock,
    ToolRow,
    DiffHunk,
    ContextItem,
    Composer,
    StatusBar,
}

/// Where an entry applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    Selection,
    PendingApproval,
    HasFile,
    HasSession,
}

/// Facts a `When` is evaluated against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub selection: bool,
    pub pending_approval: bool,
    pub has_file: bool,
    pub has_session: bool,
}

impl When {
    pub fn applies(self, f: &Facts) -> bool {
        match self {
            Self::Always => true,
            Self::Selection => f.selection,
            Self::PendingApproval => f.pending_approval,
            Self::HasFile => f.has_file,
            Self::HasSession => f.has_session,
        }
    }
}

const HANDOFF: &[Entry] = &[
    e("Claude Code", "Handoff:CLAUDE"),
    e("Codex", "Handoff:CODEX"),
    e("OpenCode", "Handoff:OPENCODE"),
    e("Antigravity", "Handoff:ANTIGRAVITY"),
];

/// Entries exactly per TODO §4.4, indexed by `Spot as usize`.
pub static CONTEXT_MENUS: &[(&str, &[Entry])] = &[
    (
        "Tab",
        &[
            e("New tab", "NewTab"),
            e("Rename tab", "RenameTab"),
            e("Pin / unpin tab", "TogglePin"),
            s("Hand off to another harness…", HANDOFF),
            e("Open diff split", "ToggleSplit"),
            SEP,
            e("Close tab", "CloseTab"),
            e("Close other tabs", "CloseOthers"),
        ],
    ),
    (
        "Message",
        &[
            e("Copy message", "Copy"),
            e("Copy as markdown", "CopyMarkdown"),
            s("Hand off from here to another harness…", HANDOFF),
            e("Save excerpt to memory", "SaveMemory"),
            e("Save to scratchpad", "SaveScratch"),
        ],
    ),
    (
        "CodeBlock",
        &[
            e("Copy code", "Copy"),
            e("Open in code viewer split", "OpenCodeSplit"),
            e("Open file in skink", "OpenInSkink"),
            e("Save snippet to scratchpad", "SaveScratch"),
        ],
    ),
    (
        "ToolRow",
        &[
            e("Expand / collapse output", "ExpandTool"),
            e("Open touched file in code split", "OpenCodeSplit"),
            e("View diff in split", "ToggleSplit"),
            w(When::PendingApproval, "Approve", "Approve"),
            w(When::PendingApproval, "Deny", "Deny"),
        ],
    ),
    (
        "DiffHunk",
        &[
            e("Copy hunk", "Copy"),
            e("Open file at line in skink", "OpenInSkink"),
            w(
                When::HasSession,
                "Ask harness about this hunk",
                "AskAboutHunk",
            ),
        ],
    ),
    (
        "ContextItem",
        &[
            e("Open in code split", "OpenCodeSplit"),
            e("Edit in skink", "OpenInSkink"),
            e("Reveal symlink target", "RevealTarget"),
            e("Resync link", "ResyncLink"),
        ],
    ),
    (
        "Composer",
        &[
            e("Paste", "Paste"),
            e("Draft prompt in skink", "DraftInSkink"),
            e("Attach @file", "AttachFile"),
            e("Attach @memory / @recall", "Recall"),
            SEP,
            e("Clear", "ClearComposer"),
        ],
    ),
    (
        "StatusBar",
        &[
            e("Switch harness…", "SwitchHarnessMenu"),
            e("Switch model…", "SwitchModel"),
            e("Switch effort…", "SwitchEffort"),
            e("Switch mode…", "SwitchMode"),
            e("Show usage breakdown", "ShowUsage"),
            e("Run sync", "RunSync"),
        ],
    ),
];

/// Entries for `spot` that apply under `facts` (separators kept; the
/// dropdown trims them).
pub fn menu_for(spot: Spot, facts: &Facts) -> Vec<&'static Entry> {
    CONTEXT_MENUS[spot as usize]
        .1
        .iter()
        .filter(|en| en.when.applies(facts))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menubar::Dropdown;
    use crate::theme::Theme;
    use ratatui::{
        Terminal,
        backend::TestBackend,
        layout::Position,
    };

    const SPOTS: [Spot; 8] = [
        Spot::Tab,
        Spot::Message,
        Spot::CodeBlock,
        Spot::ToolRow,
        Spot::DiffHunk,
        Spot::ContextItem,
        Spot::Composer,
        Spot::StatusBar,
    ];

    #[test]
    fn context_dropdown_keeps_frame_margins_at_corner() {
        // Context menus render through Dropdown (app.rs draw_overlay);
        // its render clamps position, so `at` needs no clamp in app.rs.
        let entries = menu_for(Spot::Tab, &Facts::default());
        let mut dd = Dropdown::new(entries.into_iter());
        let theme = Theme::new(true);
        let mut term = Terminal::new(TestBackend::new(40, 12)).unwrap();
        term.draw(|f| {
            dd.render(f, &theme, Position { x: 39, y: 11 }, 0);
        })
        .unwrap();
        let r = dd.rect();
        assert!(r.x >= 1, "left margin: {r:?}");
        assert!(r.y >= 1, "top margin: {r:?}");
        assert!(r.right() <= 39, "right margin: {r:?}");
        assert!(r.bottom() <= 11, "bottom margin: {r:?}");
    }

    #[test]
    fn every_spot_has_an_always_entry() {
        let facts = Facts::default();
        for spot in SPOTS {
            let entries = menu_for(spot, &facts);
            assert!(
                entries
                    .iter()
                    .any(|en| en.when == When::Always && !en.label.is_empty()),
                "{spot:?}"
            );
        }
    }

    #[test]
    fn handoff_submenu_on_tab_and_message() {
        for spot in [Spot::Tab, Spot::Message] {
            let entries = menu_for(spot, &Facts::default());
            let sub = entries
                .iter()
                .find(|en| en.run.is_empty() && !en.sub.is_empty())
                .expect("handoff submenu");
            assert!(sub.label.contains("Hand off"), "{}", sub.label);
            assert!(sub.sub.iter().any(|en| en.run == "Handoff:CLAUDE"));
            assert!(sub.sub.iter().any(|en| en.run == "Handoff:OPENCODE"));
        }
    }

    #[test]
    fn when_filter_hides_approve_without_pending() {
        let no = menu_for(Spot::ToolRow, &Facts::default());
        assert!(!no.iter().any(|en| en.run == "Approve"));
        let yes = menu_for(
            Spot::ToolRow,
            &Facts {
                pending_approval: true,
                ..Default::default()
            },
        );
        assert!(
            yes.iter()
                .any(|en| en.run == "Approve" && en.when == When::PendingApproval)
        );
    }
}
