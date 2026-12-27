//! Everything everycode can be asked to do, once: the menus, the palette,
//! slash commands, key bindings and the help screen all read these tables.

use ec_context::HarnessId;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A separator or a submenu title.
    None,
    NewTab,
    CloseTab,
    CloseOthers,
    ReopenTab,
    NextTab,
    PrevTab,
    PinTab,
    RenameTab,
    NextWaiting,
    Board,
    Quit,

    Copy,
    CopyEntry,
    CopyOutput,
    Paste,
    ClearInput,
    Editor,
    AttachFile,
    AttachSkill,

    Palette,
    Changes,
    ChangesScope,
    ClosePanel,
    ViewFile,
    EditFile,
    Unfold,
    UnfoldAll,
    Find,
    ToTop,
    ToEnd,

    Stop,
    Clear,
    Compact,
    Fork,
    Rewind,
    Usage,
    Handoff,
    HandoffTo(HarnessId),
    FanOut,
    Worktree,
    /// Ask another harness to look at this session's work.
    Review,
    /// One message to every open session.
    Broadcast,
    /// Bring a worktree's changes into the checkout it came from.
    Land,
    DropWorktree,
    ToggleRail,

    PickHarness,
    PickModel,
    PickEffort,
    PickMode,
    NextMode,
    SignIn,

    Sessions,
    SearchSessions,
    SaveMemory,
    SaveScratch,
    Sync,
    Doctor,

    Help,
}

pub struct Command {
    /// The slash command, without the slash.
    pub name: &'static str,
    pub about: &'static str,
    /// Shown after the name when it takes an argument.
    pub arg: &'static str,
    pub action: Action,
}

const fn c(name: &'static str, arg: &'static str, about: &'static str, action: Action) -> Command {
    Command {
        name,
        about,
        arg,
        action,
    }
}

/// Slash commands and palette entries. Add one as a row.
pub const COMMANDS: &[Command] = &[
    c("new", "", "New session in a new tab", Action::NewTab),
    c("clear", "", "Start over in this tab", Action::Clear),
    c(
        "sessions",
        "[words]",
        "Find and resume a past session",
        Action::Sessions,
    ),
    c("board", "", "All open sessions at a glance", Action::Board),
    c("find", "[words]", "Find in this conversation", Action::Find),
    c(
        "next",
        "",
        "Go to the next session that needs you",
        Action::NextWaiting,
    ),
    c(
        "harness",
        "[name]",
        "Choose the harness",
        Action::PickHarness,
    ),
    c("model", "[name]", "Choose the model", Action::PickModel),
    c(
        "effort",
        "[level]",
        "Choose how hard the model thinks",
        Action::PickEffort,
    ),
    c(
        "mode",
        "[name]",
        "Choose the permission mode",
        Action::PickMode,
    ),
    c(
        "handoff",
        "[harness]",
        "Continue this session in another harness",
        Action::Handoff,
    ),
    c(
        "fan",
        "<harness…> <prompt>",
        "Give one prompt to several harnesses, each in its own worktree",
        Action::FanOut,
    ),
    c(
        "worktree",
        "",
        "Run this session in its own git worktree",
        Action::Worktree,
    ),
    c(
        "land",
        "",
        "Bring this worktree's changes into your checkout",
        Action::Land,
    ),
    c(
        "drop",
        "",
        "Delete this session's worktree",
        Action::DropWorktree,
    ),
    c(
        "review",
        "[harness]",
        "Have another harness review this session's work",
        Action::Review,
    ),
    c(
        "all",
        "<message>",
        "Send one message to every open session",
        Action::Broadcast,
    ),
    c(
        "rail",
        "",
        "Show or hide the list of agents",
        Action::ToggleRail,
    ),
    c(
        "fork",
        "",
        "Branch this session into a new tab",
        Action::Fork,
    ),
    c(
        "rewind",
        "[turns]",
        "Take back the last turns",
        Action::Rewind,
    ),
    c("compact", "", "Shrink the context", Action::Compact),
    c(
        "usage",
        "",
        "Tokens, cost, context and limits",
        Action::Usage,
    ),
    c(
        "changes",
        "",
        "Show what changed in the files",
        Action::Changes,
    ),
    c("files", "", "Open a file beside the chat", Action::ViewFile),
    c("skills", "", "Insert a skill", Action::AttachSkill),
    c(
        "edit",
        "",
        "Write the prompt in your editor",
        Action::Editor,
    ),
    c("rename", "<title>", "Rename this tab", Action::RenameTab),
    c(
        "memory",
        "",
        "Save the last reply to project memory",
        Action::SaveMemory,
    ),
    c(
        "sync",
        "",
        "Link instructions, skills and memory into every harness",
        Action::Sync,
    ),
    c(
        "doctor",
        "",
        "Check harnesses, links and terminal",
        Action::Doctor,
    ),
    c(
        "login",
        "",
        "How to sign in to this harness",
        Action::SignIn,
    ),
    c("help", "", "Keys and commands", Action::Help),
    c("quit", "", "Stop everything and leave", Action::Quit),
];

/// Other names people type.
const ALIASES: &[(&str, &str)] = &[
    ("resume", "sessions"),
    ("recall", "sessions"),
    ("diff", "changes"),
    ("exit", "quit"),
    ("q", "quit"),
    ("undo", "rewind"),
    ("cost", "usage"),
    ("status", "doctor"),
    ("keys", "help"),
];

pub fn command(name: &str) -> Option<&'static Command> {
    let name = name.to_ascii_lowercase();
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name.as_str(), |(_, real)| real);
    COMMANDS.iter().find(|c| c.name == name)
}

pub struct Binding {
    code: KeyCode,
    mods: KeyModifiers,
    pub keys: &'static str,
    pub action: Action,
}

const fn k(code: KeyCode, mods: KeyModifiers, keys: &'static str, action: Action) -> Binding {
    Binding {
        code,
        mods,
        keys,
        action,
    }
}

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

/// Keys that work wherever the focus is. The first row for an action is the
/// one menus show.
pub const BINDINGS: &[Binding] = &[
    k(KeyCode::Char('t'), CTRL, "Ctrl+T", Action::NewTab),
    k(KeyCode::Char('w'), CTRL, "Ctrl+W", Action::CloseTab),
    k(KeyCode::Char('q'), CTRL, "Ctrl+Q", Action::Quit),
    k(KeyCode::Char('k'), CTRL, "Ctrl+K", Action::Palette),
    k(KeyCode::Char('p'), CTRL, "Ctrl+P", Action::ViewFile),
    k(KeyCode::Char('r'), CTRL, "Ctrl+R", Action::Sessions),
    k(KeyCode::Char('b'), CTRL, "Ctrl+B", Action::Board),
    k(KeyCode::Char('n'), CTRL, "Ctrl+N", Action::NextWaiting),
    k(KeyCode::Char('g'), CTRL, "Ctrl+G", Action::Editor),
    k(KeyCode::Char('o'), CTRL, "Ctrl+O", Action::UnfoldAll),
    k(KeyCode::Char('f'), CTRL, "Ctrl+F", Action::Find),
    k(KeyCode::Char('\\'), CTRL, "Ctrl+\\", Action::Changes),
    // Many terminals send Ctrl+\ as Ctrl+4.
    k(KeyCode::Char('4'), CTRL, "Ctrl+\\", Action::Changes),
    k(KeyCode::Char('d'), CTRL, "Ctrl+D", Action::Changes),
    k(KeyCode::PageDown, CTRL, "Ctrl+PgDn", Action::NextTab),
    k(KeyCode::PageUp, CTRL, "Ctrl+PgUp", Action::PrevTab),
    k(KeyCode::Tab, CTRL, "Ctrl+Tab", Action::NextTab),
    k(KeyCode::Right, ALT, "Alt+→", Action::NextTab),
    k(KeyCode::Left, ALT, "Alt+←", Action::PrevTab),
    k(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
        "Shift+Tab",
        Action::NextMode,
    ),
    k(KeyCode::Char('m'), ALT, "Alt+M", Action::PickModel),
    k(KeyCode::Char('h'), ALT, "Alt+H", Action::PickHarness),
    k(KeyCode::Char('e'), ALT, "Alt+E", Action::PickEffort),
    k(KeyCode::F(1), NONE, "F1", Action::Help),
];

pub fn bound(key: &KeyEvent) -> Option<Action> {
    let code = match key.code {
        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
        other => other,
    };
    let mods = if matches!(code, KeyCode::Char(_)) {
        key.modifiers - KeyModifiers::SHIFT
    } else {
        key.modifiers
    };
    BINDINGS
        .iter()
        .find(|b| {
            b.code == code && (b.mods == mods || (code == KeyCode::BackTab && mods.is_empty()))
        })
        .map(|b| b.action)
}

pub fn keys_for(action: Action) -> &'static str {
    BINDINGS
        .iter()
        .find(|b| b.action == action)
        .map_or("", |b| b.keys)
}

/// Keys handled where they are typed, for the help screen.
pub const TYPING_KEYS: &[(&str, &str)] = &[
    ("Enter", "Send; while the agent works, line up behind it"),
    ("Shift+Enter  Ctrl+J  Alt+Enter", "New line"),
    ("Ctrl+S", "Send now, into the running turn"),
    ("Esc", "Stop the agent"),
    ("↑ ↓", "Earlier prompts (or take back a waiting one)"),
    ("/  @", "Commands and files"),
    ("Ctrl+C", "Copy the selection, clear the input, or leave"),
    ("Ctrl+Z  Ctrl+Y", "Undo, redo"),
    ("PgUp PgDn  Ctrl+Home Ctrl+End", "Scroll the conversation"),
    ("Ctrl+↑ Ctrl+↓", "Your previous and next message"),
    ("Alt+1 … Alt+9", "Go to that tab"),
    ("Tab", "Move between the input and an open question"),
    ("F10", "Menus"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_menu;
    use crate::menubar::{Entry, MENUS};

    #[test]
    fn tables_are_sound() {
        for (i, a) in COMMANDS.iter().enumerate() {
            assert!(
                COMMANDS[i + 1..].iter().all(|b| b.name != a.name),
                "/{} twice",
                a.name
            );
            assert!(command(a.name).is_some());
        }
        for (alias, real) in ALIASES {
            assert!(
                COMMANDS.iter().any(|c| c.name == *real),
                "{alias} -> {real}"
            );
            assert!(
                COMMANDS.iter().all(|c| c.name != *alias),
                "{alias} is a command"
            );
        }
        for (i, a) in BINDINGS.iter().enumerate() {
            assert!(
                BINDINGS[i + 1..]
                    .iter()
                    .all(|b| (a.code, a.mods) != (b.code, b.mods)),
                "{} twice",
                a.keys
            );
        }
    }

    /// An action no menu, context menu, command or key offers can't be used.
    #[test]
    fn every_action_is_offered_somewhere() {
        fn walk(entries: &[Entry], out: &mut Vec<String>) {
            for e in entries {
                out.push(format!("{:?}", e.run));
                walk(e.sub, out);
            }
        }
        let mut offered = Vec::new();
        let tables = MENUS.iter().map(|m| m.1);
        for entries in tables.chain(context_menu::MENUS.iter().map(|m| m.1)) {
            walk(entries, &mut offered);
        }
        let others = COMMANDS.iter().map(|c| c.action);
        for a in others.chain(BINDINGS.iter().map(|b| b.action)) {
            offered.push(format!("{a:?}"));
        }
        let declared = include_str!("action.rs")
            .split_once("pub enum Action {")
            .and_then(|(_, rest)| rest.split_once("\n}"))
            .expect("the enum")
            .0;
        let missing: Vec<&str> = declared
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("//"))
            .map(|l| l.split(['(', ',']).next().unwrap_or(l))
            .filter(|name| !offered.iter().any(|o| o.split('(').next() == Some(name)))
            .collect();
        assert_eq!(missing, Vec::<&str>::new());
    }

    #[test]
    fn keys_reach_actions() {
        for (code, mods, want) in [
            (KeyCode::Char('t'), CTRL, Some(Action::NewTab)),
            (
                KeyCode::Char('T'),
                CTRL | KeyModifiers::SHIFT,
                Some(Action::NewTab),
            ),
            (KeyCode::Char('t'), NONE, None),
            (KeyCode::BackTab, NONE, Some(Action::NextMode)),
            (
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
                Some(Action::NextMode),
            ),
        ] {
            assert_eq!(bound(&KeyEvent::new(code, mods)), want, "{code:?} {mods:?}");
        }
    }
}
