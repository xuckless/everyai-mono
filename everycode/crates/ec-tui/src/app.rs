//! App state and event handling. One explicit overlay value; tabs/panes are
//! owned collections; every unwired action degrades to a Notice, never a panic.

use crate::TuiConfig;
use crate::code_view;
use crate::context_menu::{Facts, Spot, menu_for};
use crate::diff_view;
use crate::home::{HomeView, render as render_home};
use crate::menubar::{Bar, DropKey, Dropdown, Menu};
use crate::picker::{Picker, PickerItem};
use crate::session_view::{Item, LiveSession, content_margin, render as render_session};
use crate::splits::{Axis, Drag, PaneId, Panes};
use crate::tabs::{Tab, TabKind, Tabs};
use crate::theme::Theme;
use ec_context::{HarnessId, SessionSummary, Store};
use ec_harness::{Approval, Effort, Mode, SessionConfig, SessionId, adapter_for};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use unicode_width::UnicodeWidthChar;

/// Normalize a path for project matching: strip trailing separators
/// (keeping a lone root "/").
fn normalize_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() {
        if s.starts_with('/') {
            PathBuf::from("/")
        } else {
            PathBuf::new()
        }
    } else {
        PathBuf::from(trimmed)
    }
}

fn path_prefix_or_eq(prefix: &Path, path: &Path) -> bool {
    // Path::starts_with is component-wise: /work/app is not a prefix of
    // /work/apple.
    normalize_path(path).starts_with(normalize_path(prefix))
}

/// Pure project-match rule (fs-free, roots supplied by the caller).
/// Matches on equality, equal git roots, or a component-wise prefix
/// relation between the paths or their git roots.
fn same_project_paths(
    repo: &Path,
    dir: &Path,
    repo_root: Option<&Path>,
    dir_root: Option<&Path>,
) -> bool {
    let repo_n = normalize_path(repo);
    let dir_n = normalize_path(dir);
    if repo_n.as_os_str().is_empty() || dir_n.as_os_str().is_empty() {
        return false;
    }
    if repo_n == dir_n {
        return true;
    }
    if let (Some(rr), Some(dr)) = (repo_root, dir_root) {
        let rr_n = normalize_path(rr);
        let dr_n = normalize_path(dr);
        if rr_n == dr_n {
            return true;
        }
        if path_prefix_or_eq(&rr_n, &dr_n) || path_prefix_or_eq(&dr_n, &rr_n) {
            return true;
        }
    }
    if let Some(dr) = dir_root
        && path_prefix_or_eq(dr, &repo_n)
    {
        return true;
    }
    if let Some(rr) = repo_root
        && path_prefix_or_eq(rr, &dir_n)
    {
        return true;
    }
    path_prefix_or_eq(&repo_n, &dir_n) || path_prefix_or_eq(&dir_n, &repo_n)
}

/// Whether a session recorded against `repo` belongs to the project at
/// `cwd`. `None`/empty repos never match (home Recent is per-project;
/// /recall stays global).
fn same_project(repo: Option<&str>, cwd: &Path) -> bool {
    let Some(repo) = repo.filter(|s| !s.is_empty()) else {
        return false;
    };
    let repo_path = Path::new(repo);
    let repo_root = ec_context::git_root(repo_path);
    let dir_root = ec_context::git_root(cwd);
    same_project_paths(repo_path, cwd, repo_root.as_deref(), dir_root.as_deref())
}

const TAB_TITLE_MAX_COLS: usize = 24;
const TAB_TITLE_MAX_CHARS: usize = 64;

/// Display width in terminal columns; control chars count 0 (skipped).
fn disp_width(s: &str) -> usize {
    s.chars()
        .map(|c| {
            if c.is_control() {
                0
            } else {
                UnicodeWidthChar::width(c).unwrap_or(0)
            }
        })
        .sum()
}

/// Truncate to at most `max` display columns, ending in '…' when cut.
/// Control chars are dropped.
fn trunc_disp(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
    if disp_width(&cleaned) <= max {
        return cleaned;
    }
    let budget = max - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for c in cleaned.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

fn cap_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// One tab's rendered pieces and its total display width.
struct TabParts {
    lead: bool,
    pin: String,
    title: String,
    closable: bool,
    trail: bool,
}

impl TabParts {
    fn width(&self) -> usize {
        (self.lead as usize)
            + disp_width(&self.pin)
            + disp_width(&self.title)
            + if self.closable { 2 } else { 0 }
            + (self.trail as usize)
    }
}

/// Build tab parts fitting `max_total` columns: title capped at
/// TAB_TITLE_MAX_COLS, then progressively drop the close button, pin,
/// and padding so the result always fits (when max_total > 0).
fn tab_parts(title: &str, pinned: bool, closable: bool, max_total: usize) -> TabParts {
    if max_total == 0 {
        return TabParts {
            lead: false,
            pin: String::new(),
            title: String::new(),
            closable: false,
            trail: false,
        };
    }
    let pin_full = if pinned {
        "◆ ".to_string()
    } else {
        String::new()
    };
    let configs: [(bool, String, bool, bool); 5] = [
        (true, pin_full.clone(), closable, true),
        (true, pin_full.clone(), false, true),
        (true, String::new(), false, true),
        (true, String::new(), false, false),
        (false, String::new(), false, false),
    ];
    for (lead, pin, close, trail) in configs {
        let non_title =
            (lead as usize) + disp_width(&pin) + if close { 2 } else { 0 } + (trail as usize);
        if non_title > max_total {
            continue;
        }
        let full_title = trunc_disp(title, TAB_TITLE_MAX_COLS);
        let title_disp = if non_title + disp_width(&full_title) <= max_total {
            full_title
        } else {
            trunc_disp(title, max_total - non_title)
        };
        return TabParts {
            lead,
            pin,
            title: title_disp,
            closable: close,
            trail,
        };
    }
    TabParts {
        lead: false,
        pin: String::new(),
        title: trunc_disp(title, max_total),
        closable: false,
        trail: false,
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Run the non-destructive startup sync; returns links acted on.
pub fn sync_links(cwd: &Path) -> Result<usize, String> {
    let store = Store::resolve(&home_dir(), cwd);
    store.ensure().map_err(|e| e.to_string())?;
    let plans = ec_context::plan_links(&store);
    let report = ec_context::apply_links(&store, &plans, false).map_err(|e| e.to_string())?;
    Ok(report.created + report.adopted + report.fixed_broken)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Slash {
    Harness(Option<String>),
    Model(Option<String>),
    Effort(Option<String>),
    Mode(Option<String>),
    Usage,
    Compact,
    Recall(Option<String>),
    Handoff(Option<String>),
    Sync,
    Edit,
    Quit,
    Unknown(String),
}

pub fn parse_slash(text: &str) -> Option<Slash> {
    let rest = text.trim().strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(match cmd.to_ascii_lowercase().as_str() {
        "harness" => Slash::Harness(arg),
        "model" => Slash::Model(arg),
        "effort" => Slash::Effort(arg),
        "mode" => Slash::Mode(arg),
        "usage" => Slash::Usage,
        "compact" => Slash::Compact,
        "recall" => Slash::Recall(arg),
        "handoff" => Slash::Handoff(arg),
        "sync" => Slash::Sync,
        "edit" => Slash::Edit,
        "quit" => Slash::Quit,
        other => Slash::Unknown(other.to_string()),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Command,
    Harness,
    Model,
    Effort,
    Mode,
    Recall,
    Handoff,
    File,
}

pub enum Overlay {
    None,
    Menu(Box<Menu>),
    Context {
        spot: Spot,
        at: Position,
        stack: Vec<Dropdown>,
    },
    Picker(Box<Picker>, PickerKind),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaneContent {
    Chat,
    Code { path: PathBuf },
    Diff,
}

pub enum EditorRequest {
    Edit(PathBuf, Option<u32>),
    Draft(PathBuf),
}

const COMMAND_ITEMS: &[(&str, &str)] = &[
    ("/harness — switch harness", "/harness"),
    ("/model — switch model", "/model"),
    ("/effort — low|medium|high|max", "/effort"),
    ("/mode — ask|auto-edit|plan|full-auto", "/mode"),
    ("/usage — show session usage", "/usage"),
    ("/compact — ask the harness to compact", "/compact"),
    ("/recall — search past sessions", "/recall"),
    ("/handoff — hand off to another harness", "/handoff"),
    ("/sync — resync context links", "/sync"),
    ("/edit — draft in the editor", "/edit"),
    ("/quit — quit everycode", "/quit"),
];

#[derive(Default)]
struct Areas {
    menubar: Rect,
    tabbar: Rect,
    plus: Option<Rect>,
    status: Rect,
    tab_rects: Vec<(usize, Rect)>,
    tab_close_rects: Vec<(usize, Rect)>,
    menu_title_rects: Vec<(u16, u16, usize)>,
    composer_rect: Option<Rect>,
    transcript_rect: Option<Rect>,
    body: Rect,
}

pub struct App {
    pub cfg: TuiConfig,
    pub theme: Theme,
    pub tabs: Tabs,
    pub panes: Panes,
    pub pane_contents: HashMap<PaneId, PaneContent>,
    pub overlay: Overlay,
    pub composer: String,
    pub cursor: usize,
    /// Composer undo stack: (text, cursor) snapshots before each edit.
    pub undo: Vec<(String, usize)>,
    pub yank: String,
    pub notice: Option<String>,
    /// Tab index a tab-bar context menu was opened on (right-click
    /// targeting); None means tab dispatch acts on the active tab.
    pub context_tab: Option<usize>,
    pub quit: bool,
    pub recent: Vec<SessionSummary>,
    /// Hit rects of the home recent-session rows, set during draw.
    home_rows: Vec<Rect>,
    pub recall_cache: Vec<SessionSummary>,
    pub home_selected: usize,
    pub repo: String,
    pub branch: String,
    pub links_synced: usize,
    pub last_code_path: Option<PathBuf>,
    areas: Areas,
    pane_rects: Vec<crate::splits::PaneRect>,
    dividers: Vec<crate::splits::Divider>,
    drag_node: Rect,
    draft_path: Option<PathBuf>,
}

impl App {
    pub fn new(cfg: TuiConfig, links_synced: usize) -> Self {
        let repo_root = ec_context::git_root(&cfg.cwd);
        let repo = repo_root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "everyai-mono".to_string());
        let branch = git_branch(&cfg.cwd);
        let recent: Vec<SessionSummary> = ec_context::read_sessions_recent(&home_dir(), 200)
            .into_iter()
            .filter(|s| same_project(s.repo.as_deref(), &cfg.cwd))
            .collect();
        Self {
            cfg,
            theme: Theme::detect(),
            tabs: Tabs::new(),
            panes: Panes::new(),
            pane_contents: HashMap::new(),
            overlay: Overlay::None,
            composer: String::new(),
            cursor: 0,
            undo: Vec::new(),
            yank: String::new(),
            notice: None,
            context_tab: None,
            quit: false,
            recent,
            home_rows: Vec::new(),
            recall_cache: Vec::new(),
            home_selected: 0,
            repo,
            branch,
            links_synced,
            last_code_path: None,
            areas: Areas::default(),
            pane_rects: Vec::new(),
            dividers: Vec::new(),
            drag_node: Rect::default(),
            draft_path: None,
        }
    }

    pub fn notice(&mut self, msg: impl Into<String>) {
        self.notice = Some(msg.into());
    }

    fn chips(&self) -> String {
        format!(
            "{} · {} · {} · {}",
            self.cfg.harness.as_str(),
            self.cfg.model.as_deref().unwrap_or("default"),
            self.cfg.effort.as_str(),
            self.cfg.mode.as_str()
        )
    }

    fn base_config(&self, kind: HarnessId) -> SessionConfig {
        SessionConfig {
            kind,
            cwd: self.cfg.cwd.clone(),
            model: self.cfg.model.clone(),
            effort: self.cfg.effort,
            mode: self.cfg.mode,
            resume: None,
            seed_prompt: self.cfg.seed_prompt.clone(),
            binary: self.cfg.binary.clone(),
        }
    }

    fn focused_content(&self) -> PaneContent {
        self.pane_contents
            .get(&self.panes.focused())
            .cloned()
            .unwrap_or(PaneContent::Chat)
    }

    /// Recent sessions as shown on home: deduped by title (first wins),
    /// capped at `home::RECENT_MAX`. `home_selected` indexes this list.
    fn recent_shown(&self) -> Vec<SessionSummary> {
        let mut seen = std::collections::HashSet::new();
        let mut shown = Vec::new();
        for s in &self.recent {
            if seen.insert(s.title.as_str()) {
                shown.push(s.clone());
                if shown.len() == crate::home::RECENT_MAX {
                    break;
                }
            }
        }
        shown
    }

    fn facts(&self) -> Facts {
        Facts {
            selection: false,
            pending_approval: self
                .tabs
                .active_tab()
                .live()
                .is_some_and(|s| s.pending_approval().is_some()),
            has_file: matches!(self.focused_content(), PaneContent::Code { .. }),
            has_session: self.tabs.active_tab().live().is_some(),
        }
    }

    // ---- composer editing -------------------------------------------------

    fn byte_at_cursor(&self) -> usize {
        self.composer
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.composer.len())
    }

    /// Snapshot before an edit (Ctrl+Z restores; capped, oldest dropped).
    fn push_undo(&mut self) {
        self.undo.push((self.composer.clone(), self.cursor));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    fn insert_char(&mut self, c: char) {
        self.push_undo();
        let at = self.byte_at_cursor();
        self.composer.insert(at, c);
        self.cursor += 1;
    }

    fn insert_str(&mut self, s: &str) {
        let cleaned: String = s
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .map(|c| if c == '\n' { ' ' } else { c })
            .collect();
        if cleaned.is_empty() {
            return;
        }
        self.push_undo();
        let at = self.byte_at_cursor();
        self.cursor += cleaned.chars().count();
        self.composer.insert_str(at, &cleaned);
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.push_undo();
        self.cursor -= 1;
        let at = self.byte_at_cursor();
        self.composer.remove(at);
    }

    fn delete_at_cursor(&mut self) {
        if self.cursor >= self.composer.chars().count() {
            return;
        }
        self.push_undo();
        let at = self.byte_at_cursor();
        self.composer.remove(at);
    }

    fn undo_edit(&mut self) {
        match self.undo.pop() {
            Some((text, cursor)) => {
                self.composer = text;
                self.cursor = cursor.min(self.composer.chars().count());
            }
            None => self.notice("nothing to undo"),
        }
    }

    pub fn on_paste(&mut self, text: String) {
        if let Overlay::Picker(p, _) = &mut self.overlay {
            p.type_str(&text.replace('\n', " "));
            return;
        }
        self.insert_str(&crate::paste::convert_paste(&text, &self.cfg.cwd));
    }

    // ---- picker openers ---------------------------------------------------

    fn open_picker(&mut self, picker: Picker, kind: PickerKind) {
        self.overlay = Overlay::Picker(Box::new(picker), kind);
    }

    fn open_command_picker(&mut self) {
        let items = COMMAND_ITEMS
            .iter()
            .map(|(l, v)| PickerItem::new(*l, *v))
            .collect();
        self.open_picker(Picker::new("commands", items), PickerKind::Command);
    }

    fn open_harness_picker(&mut self, kind: PickerKind) {
        let items = HarnessId::ALL
            .iter()
            .map(|h| PickerItem::new(h.as_str(), h.as_str()))
            .collect();
        self.open_picker(Picker::new("harness", items), kind);
    }

    fn open_model_picker(&mut self) {
        let mut items = vec![PickerItem::new("default (harness default)", "")];
        if let Some(m) = &self.cfg.model {
            items.push(PickerItem::new(m.clone(), m.clone()));
        }
        if let Some(s) = self
            .tabs
            .active_tab()
            .live()
            .and_then(|s| s.cfg.model.clone())
            && Some(&s) != self.cfg.model.as_ref()
        {
            items.push(PickerItem::new(s.clone(), s));
        }
        self.open_picker(Picker::new("model", items), PickerKind::Model);
    }

    fn open_effort_picker(&mut self) {
        let items = ["low", "medium", "high", "max"]
            .iter()
            .map(|e| PickerItem::new(*e, *e))
            .collect();
        self.open_picker(Picker::new("effort", items), PickerKind::Effort);
    }

    fn open_mode_picker(&mut self) {
        let items = ["ask", "auto-edit", "plan", "full-auto"]
            .iter()
            .map(|m| PickerItem::new(*m, *m))
            .collect();
        self.open_picker(Picker::new("mode", items), PickerKind::Mode);
    }

    fn open_recall_picker(&mut self, query: &str) {
        let all = ec_context::read_sessions_recent(&home_dir(), 200);
        self.recall_cache = ec_context::search_sessions(&all, query, None);
        let items = self
            .recall_cache
            .iter()
            .map(|s| {
                PickerItem::with_detail(
                    if s.title.is_empty() {
                        s.session_id.clone()
                    } else {
                        s.title.clone()
                    },
                    format!(
                        "{} · {}",
                        s.harness.as_str(),
                        s.repo.as_deref().unwrap_or("")
                    ),
                    s.session_id.clone(),
                )
            })
            .collect();
        self.open_picker(Picker::new("recall sessions", items), PickerKind::Recall);
    }

    fn open_file_picker(&mut self) {
        let files = walk_shallow(&self.cfg.cwd, 200);
        let items = files
            .iter()
            .map(|p| {
                let rel = p
                    .strip_prefix(&self.cfg.cwd)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned();
                PickerItem::new(rel, p.to_string_lossy().into_owned())
            })
            .collect();
        self.open_picker(Picker::new("@ file", items), PickerKind::File);
    }

    // ---- actions ----------------------------------------------------------

    fn do_handoff(&mut self, target: HarnessId) {
        let packet = if let Some(live) = self.tabs.active_tab().live() {
            let first_user = live.items.iter().find_map(|it| match it {
                Item::User(t) => Some(t.clone()),
                _ => None,
            });
            let recent: Vec<String> = live.items.iter().map(|it| it.text()).collect();
            let summary = SessionSummary {
                harness: live.cfg.kind,
                session_id: live
                    .session_id()
                    .map(|id| id.0)
                    .unwrap_or_else(|| "live".into()),
                repo: Some(self.repo.clone()),
                timestamp: None,
                title: first_user.unwrap_or_default(),
                recent_turns: recent,
                path: self.cfg.cwd.clone(),
            };
            ec_context::handoff_packet(&summary)
        } else if let Some(s) = self.recent_shown().get(self.home_selected) {
            ec_context::handoff_packet(s)
        } else {
            self.notice("no session to hand off");
            return;
        };
        let mut cfg = self.base_config(target);
        let adapter = adapter_for(target, cfg.binary.as_deref());
        cfg.seed_prompt = None;
        let live = LiveSession::new(adapter, cfg, Some(packet));
        let idx = self.tabs.push(Tab {
            title: format!("→ {}", target.as_str()),
            pinned: false,
            kind: TabKind::Live(Box::new(live)),
        });
        self.pane_contents
            .insert(self.panes.focused(), PaneContent::Chat);
        let _ = idx;
        self.notice(format!("handoff tab on {}", target.as_str()));
    }

    fn run_sync_action(&mut self) {
        match sync_links(&self.cfg.cwd) {
            Ok(n) => {
                self.links_synced = n;
                self.notice(format!("context synced ({n} links)"));
            }
            Err(e) => self.notice(format!("sync failed: {e}")),
        }
    }

    fn save_excerpt(&mut self, dir_name: &str) {
        let Some(text) = self
            .tabs
            .active_tab()
            .live()
            .and_then(|s| s.last_agent_text())
        else {
            self.notice("nothing to save yet");
            return;
        };
        let root = ec_context::git_root(&self.cfg.cwd).unwrap_or_else(|| self.cfg.cwd.clone());
        let dir = root.join(".everycode").join(dir_name);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.notice(format!("save failed: {e}"));
            return;
        }
        let path = dir.join("note.md");
        let entry = format!("{text}\n\n---\n");
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                let _ = f.write_all(entry.as_bytes());
                self.notice(format!("saved to {}", path.display()));
            }
            Err(e) => self.notice(format!("save failed: {e}")),
        }
    }

    fn toggle_split(&mut self) {
        // Close the diff pane if one exists; otherwise split one in.
        let diff_pane = self
            .pane_contents
            .iter()
            .find(|(_, c)| **c == PaneContent::Diff)
            .map(|(id, _)| *id);
        if let Some(id) = diff_pane {
            self.panes.close(id);
            self.pane_contents.remove(&id);
            return;
        }
        let id = self.panes.split_current();
        self.pane_contents.insert(id, PaneContent::Diff);
    }

    fn open_code_split(&mut self) {
        let path = self
            .last_code_path
            .clone()
            .filter(|p| p.is_file())
            .or_else(|| {
                walk_shallow(&self.cfg.cwd, 50)
                    .into_iter()
                    .find(|p| p.is_file())
            });
        let Some(path) = path else {
            self.notice("no file to show");
            return;
        };
        self.last_code_path = Some(path.clone());
        let id = self.panes.split_current();
        self.pane_contents.insert(id, PaneContent::Code { path });
    }

    fn copy_text(&mut self, text: String, what: &str) {
        self.yank = text.clone();
        match crate::clip::set(&text) {
            Ok(()) => self.notice(format!("copied {what} ({} chars)", text.chars().count())),
            Err(e) => self.notice(format!("copy failed: {e}")),
        }
    }

    fn draft_request(&mut self) -> Option<EditorRequest> {
        let path = std::env::temp_dir().join(format!("everycode-draft-{}.md", std::process::id()));
        if std::fs::write(&path, &self.composer).is_err() {
            self.notice("could not write draft file");
            return None;
        }
        self.draft_path = Some(path.clone());
        Some(EditorRequest::Draft(path))
    }

    pub fn reload_draft(&mut self, path: &Path) {
        if let Ok(text) = std::fs::read_to_string(path) {
            self.composer = text.trim_end_matches('\n').to_string();
            self.cursor = self.composer.chars().count();
        }
        let _ = std::fs::remove_file(path);
        self.draft_path = None;
    }

    /// Dispatch a menu/context run string. Returns an editor request when the
    /// action must suspend the TUI (handled by the run loop).
    pub fn dispatch(&mut self, run: &str) -> Option<EditorRequest> {
        // Tab-targeted runs act on the right-clicked tab when a context
        // menu set one; taking it clears it for the next interaction.
        let target_tab = self
            .context_tab
            .take()
            .filter(|&i| i < self.tabs.tabs.len())
            .unwrap_or(self.tabs.active);
        if let Some(rest) = run.strip_prefix("Handoff:") {
            match HarnessId::parse(rest) {
                Some(h) => self.do_handoff(h),
                None => self.notice(format!("unknown harness: {rest}")),
            }
            return None;
        }
        if let Some(rest) = run.strip_prefix("Harness:") {
            match HarnessId::parse(rest) {
                Some(h) => {
                    self.cfg.harness = h;
                    self.notice(format!("harness: {}", h.as_str()));
                }
                None => self.notice(format!("unknown harness: {rest}")),
            }
            return None;
        }
        match run {
            "Quit" => self.quit = true,
            "NewTab" => {
                self.tabs.push(Tab::home());
                self.composer.clear();
                self.cursor = 0;
            }
            "CloseTab" => self.close_tab_at(target_tab),
            "CloseOthers" => self.tabs.close_others(target_tab),
            "ReopenClosedTab" => {
                if self.tabs.reopen_closed().is_none() {
                    self.notice("no closed tab to reopen");
                }
            }
            "TogglePin" => self.tabs.toggle_pin(target_tab),
            "RenameTab" => {
                let name = cap_chars(self.composer.trim(), TAB_TITLE_MAX_CHARS);
                if name.is_empty() {
                    self.notice("type a title in the composer, then Rename tab");
                } else if target_tab < self.tabs.tabs.len() {
                    self.tabs.tabs[target_tab].title = name;
                    self.composer.clear();
                    self.cursor = 0;
                }
            }
            "NextTab" => self.tabs.active = (self.tabs.active + 1) % self.tabs.tabs.len(),
            "PrevTab" => {
                let n = self.tabs.tabs.len();
                self.tabs.active = (self.tabs.active + n - 1) % n;
            }
            "Copy" => {
                let text = self
                    .tabs
                    .active_tab()
                    .live()
                    .and_then(|s| s.last_agent_text())
                    .unwrap_or_else(|| self.composer.clone());
                self.copy_text(text, "last message");
            }
            "CopyMarkdown" => {
                let text = self
                    .tabs
                    .active_tab()
                    .live()
                    .and_then(|s| {
                        s.items.iter().rev().find_map(|it| match it {
                            Item::Agent(_) => Some(it.markdown()),
                            _ => None,
                        })
                    })
                    .unwrap_or_else(|| self.composer.clone());
                self.copy_text(text, "markdown");
            }
            "Paste" => {
                if self.yank.is_empty() {
                    self.notice("nothing yanked (bracketed paste works too)");
                } else {
                    let y = self.yank.clone();
                    self.insert_str(&y);
                }
            }
            "ClearComposer" => {
                self.composer.clear();
                self.cursor = 0;
            }
            "DraftInEditor" | "DraftInSkink" => return self.draft_request(),
            "OpenInSkink" => {
                let path = self.last_code_path.clone().unwrap_or_else(|| self.cfg.cwd.clone());
                return Some(EditorRequest::Edit(path, None));
            }
            "ToggleSplit" => self.toggle_split(),
            "OpenCodeSplit" => self.open_code_split(),
            "CommandPalette" => self.open_command_picker(),
            "SwitchHarnessMenu" => self.open_harness_picker(PickerKind::Harness),
            "SwitchModel" => self.open_model_picker(),
            "SwitchEffort" => self.open_effort_picker(),
            "SwitchMode" => self.open_mode_picker(),
            "ShowUsage" => {
                let msg = self
                    .tabs
                    .active_tab()
                    .live()
                    .map(|s| s.status_line())
                    .unwrap_or_else(|| "no live session on this tab".into());
                self.notice(msg);
            }
            "Compact" => {
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.items.push(Item::Notice("compact requested (harness keeps context)".into()));
                } else {
                    self.notice("no live session to compact");
                }
            }
            "Interrupt" => {
                if let Some(live) = self.tabs.active_tab_mut().live_mut()
                    && let Err(e) = live.interrupt() {
                        self.notice(e);
                    }
            }
            "SyncNow" | "RunSync" | "ResyncLink" => self.run_sync_action(),
            "Recall" => self.open_recall_picker(""),
            "SaveMemory" => self.save_excerpt("memory"),
            "SaveScratch" => self.save_excerpt("scratch"),
            "RevealTarget" => {
                let store = Store::resolve(&home_dir(), &self.cfg.cwd);
                let target = store
                    .repo
                    .as_ref()
                    .map(|r| r.join("instructions.md"))
                    .unwrap_or_else(|| store.global.join("instructions.md"));
                match target.canonicalize() {
                    Ok(p) => self.notice(p.display().to_string()),
                    Err(_) => self.notice(target.display().to_string()),
                }
            }
            "AttachFile" => self.open_file_picker(),
            "ExpandTool" => {
                if self.tabs.active_tab_mut().live_mut().is_none_or(|s| !s.toggle_last_tool()) {
                    self.notice("no tool row here");
                }
            }
            "Approve" => self.respond_pending(Approval::Once),
            "Deny" => self.respond_pending(Approval::Reject),
            "AskAboutHunk" => {
                self.composer = "About this diff hunk: ".into();
                self.cursor = self.composer.chars().count();
                self.notice("ask about the hunk, then Enter");
            }
            "HelpKeys" => {
                self.notice("Ctrl+T new · Ctrl+W close · Ctrl+Q quit · Ctrl+K palette · Ctrl+G draft · Ctrl+\\ split · F10 menus · Ctrl+C copy · / commands · @ files")
            }
            "HelpAbout" => self.notice(format!("everycode — one workspace, every harness ({})", self.chips())),
            other => self.notice(format!("not wired yet: {other}")),
        }
        None
    }

    fn close_tab_at(&mut self, idx: usize) {
        if !self.tabs.close_tab(idx) {
            self.notice("pinned or last tab stays open");
        }
    }

    fn respond_pending(&mut self, decision: Approval) {
        match self.tabs.active_tab_mut().live_mut() {
            Some(live) => {
                if let Err(e) = live.respond_pending(decision) {
                    self.notice(e);
                }
            }
            None => self.notice("no live session here"),
        }
    }

    fn set_model_value(&mut self, value: &str) {
        if value.is_empty() {
            self.cfg.model = None;
            self.notice("model: harness default");
            return;
        }
        self.cfg.model = Some(value.to_string());
        if let Some(live) = self.tabs.active_tab_mut().live_mut()
            && let Err(e) = live.set_model(value)
        {
            self.notice(e);
            return;
        }
        self.notice(format!("model: {value}"));
    }

    pub fn handle_slash(&mut self, text: &str) -> Option<EditorRequest> {
        match parse_slash(text)? {
            Slash::Harness(None) => self.open_harness_picker(PickerKind::Harness),
            Slash::Harness(Some(arg)) => match HarnessId::parse(&arg) {
                Some(h) => {
                    self.cfg.harness = h;
                    self.notice(format!("harness: {}", h.as_str()));
                }
                None => self.notice(format!(
                    "unknown harness: {arg} (claude|codex|opencode|antigravity|acp)"
                )),
            },
            Slash::Model(None) => self.open_model_picker(),
            Slash::Model(Some(m)) => self.set_model_value(&m),
            Slash::Effort(None) => self.open_effort_picker(),
            Slash::Effort(Some(arg)) => match Effort::parse(&arg) {
                Some(e) => {
                    self.cfg.effort = e;
                    if let Some(live) = self.tabs.active_tab_mut().live_mut()
                        && let Err(err) = live.set_effort(e)
                    {
                        self.notice(err);
                        return None;
                    }
                    self.notice(format!("effort: {}", e.as_str()));
                }
                None => self.notice(format!("unknown effort: {arg} (low|medium|high|max)")),
            },
            Slash::Mode(None) => self.open_mode_picker(),
            Slash::Mode(Some(arg)) => match Mode::parse(&arg) {
                Some(m) => {
                    self.cfg.mode = m;
                    if let Some(live) = self.tabs.active_tab_mut().live_mut()
                        && let Err(err) = live.set_mode(m)
                    {
                        self.notice(err);
                        return None;
                    }
                    self.notice(format!("mode: {}", m.as_str()));
                }
                None => self.notice(format!(
                    "unknown mode: {arg} (ask|auto-edit|plan|full-auto)"
                )),
            },
            Slash::Usage => {
                let _ = self.dispatch("ShowUsage");
            }
            Slash::Compact => {
                let _ = self.dispatch("Compact");
            }
            Slash::Recall(q) => self.open_recall_picker(q.as_deref().unwrap_or("")),
            Slash::Handoff(None) => self.open_harness_picker(PickerKind::Handoff),
            Slash::Handoff(Some(arg)) => match HarnessId::parse(&arg) {
                Some(h) => self.do_handoff(h),
                None => self.notice(format!("unknown harness: {arg}")),
            },
            Slash::Sync => self.run_sync_action(),
            Slash::Edit => return self.draft_request(),
            Slash::Quit => self.quit = true,
            Slash::Unknown(cmd) => {
                self.notice(format!("unknown command: /{cmd} (Ctrl+K lists them)"))
            }
        }
        None
    }

    fn submit_composer(&mut self) -> Option<EditorRequest> {
        let text = std::mem::take(&mut self.composer);
        self.cursor = 0;
        self.undo.clear();
        let text = text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        if text.starts_with('/') {
            return self.handle_slash(&text);
        }
        if self.tabs.active_tab().is_home() {
            self.bind_home_submit(&text);
        } else if let Some(live) = self.tabs.active_tab_mut().live_mut() {
            live.submit(&text);
        }
        None
    }

    fn bind_home_submit(&mut self, text: &str) {
        let mut cfg = self.base_config(self.cfg.harness);
        cfg.seed_prompt = self.cfg.seed_prompt.clone();
        let adapter = adapter_for(cfg.kind, cfg.binary.as_deref());
        let mut live = LiveSession::new(adapter, cfg, None);
        live.submit(text);
        let title: String = text.chars().take(32).collect();
        let tab = self.tabs.active_tab_mut();
        tab.title = title;
        tab.kind = TabKind::Live(Box::new(live));
    }

    fn resume_session(&mut self, s: &SessionSummary) {
        let mut cfg = self.base_config(s.harness);
        cfg.resume = Some(SessionId(s.session_id.clone()));
        cfg.seed_prompt = None;
        let adapter = adapter_for(s.harness, cfg.binary.as_deref());
        let live = LiveSession::new(adapter, cfg, None);
        let title = cap_chars(
            if s.title.is_empty() {
                &s.session_id
            } else {
                &s.title
            },
            TAB_TITLE_MAX_CHARS,
        );
        self.tabs.push(Tab {
            title,
            pinned: false,
            kind: TabKind::Live(Box::new(live)),
        });
        self.notice("resumed session (starts on first prompt)");
    }

    fn picker_submit(&mut self) -> Option<EditorRequest> {
        let Overlay::Picker(picker, kind) = &mut self.overlay else {
            return None;
        };
        let Some(item) = picker.selected_item().cloned() else {
            self.overlay = Overlay::None;
            return None;
        };
        let kind = *kind;
        self.overlay = Overlay::None;
        match kind {
            PickerKind::Command => self.handle_slash(&item.value),
            PickerKind::Harness => match HarnessId::parse(&item.value) {
                Some(h) => {
                    self.cfg.harness = h;
                    self.notice(format!("harness: {}", h.as_str()));
                    None
                }
                None => {
                    self.notice(format!("unknown harness: {}", item.value));
                    None
                }
            },
            PickerKind::Model => {
                self.set_model_value(&item.value);
                None
            }
            PickerKind::Effort => match Effort::parse(&item.value) {
                Some(e) => {
                    self.cfg.effort = e;
                    self.notice(format!("effort: {}", e.as_str()));
                    None
                }
                None => None,
            },
            PickerKind::Mode => match Mode::parse(&item.value) {
                Some(m) => {
                    self.cfg.mode = m;
                    self.notice(format!("mode: {}", m.as_str()));
                    None
                }
                None => None,
            },
            PickerKind::Recall => {
                let found = self
                    .recall_cache
                    .iter()
                    .find(|s| s.session_id == item.value)
                    .cloned();
                if let Some(s) = &found {
                    self.resume_session(s);
                }
                None
            }
            PickerKind::Handoff => match HarnessId::parse(&item.value) {
                Some(h) => {
                    self.do_handoff(h);
                    None
                }
                None => None,
            },
            PickerKind::File => {
                self.insert_str(&format!("@{} ", item.value));
                None
            }
        }
    }

    // ---- key/mouse handling ----------------------------------------------

    pub fn on_key(&mut self, key: KeyEvent) -> Option<EditorRequest> {
        // Overlay first (take it out so dispatch can mutate the app).
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::Menu(mut menu) => {
                return match menu.key(key) {
                    DropKey::Run(run) => self.dispatch(run),
                    DropKey::Close => {
                        self.context_tab = None;
                        None
                    }
                    _ => {
                        self.overlay = Overlay::Menu(menu);
                        None
                    }
                };
            }
            Overlay::Context {
                spot,
                at,
                mut stack,
            } => {
                let result = stack.last_mut().expect("context stack").key(key);
                return match result {
                    DropKey::Run(run) => self.dispatch(run),
                    DropKey::Open(i) => {
                        let entry = stack.last().expect("context stack").entries[i];
                        if entry.sub.is_empty() {
                            self.dispatch(entry.run)
                        } else {
                            stack.push(Dropdown::new(entry.sub.iter()));
                            self.overlay = Overlay::Context { spot, at, stack };
                            None
                        }
                    }
                    DropKey::Close => {
                        if stack.len() > 1 {
                            stack.pop();
                            self.overlay = Overlay::Context { spot, at, stack };
                        } else {
                            self.context_tab = None;
                        }
                        None
                    }
                    _ => {
                        self.overlay = Overlay::Context { spot, at, stack };
                        None
                    }
                };
            }
            Overlay::Picker(mut picker, kind) => {
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        self.overlay = Overlay::Picker(picker, kind);
                        return self.picker_submit();
                    }
                    KeyCode::Up => picker.move_sel(-1),
                    KeyCode::Down => picker.move_sel(1),
                    KeyCode::PageUp => picker.move_sel(-5),
                    KeyCode::PageDown => picker.move_sel(5),
                    KeyCode::Backspace => picker.backspace(),
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        picker.type_str(&c.to_string())
                    }
                    _ => {}
                }
                if !matches!(key.code, KeyCode::Esc) {
                    self.overlay = Overlay::Picker(picker, kind);
                } else {
                    self.context_tab = None;
                }
                return None;
            }
            Overlay::None => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::F(10) {
            let bar = Bar::for_width(self.areas.menubar.width.max(80));
            self.context_tab = None;
            self.overlay = Overlay::Menu(Box::new(Menu::new(bar, 0)));
            return None;
        }
        // Alt+A / Alt+R answer a pending approval; with none pending they fall
        // through to normal handling below.
        if key.modifiers.contains(KeyModifiers::ALT)
            && !ctrl
            && matches!(key.code, KeyCode::Char('a' | 'A' | 'r' | 'R'))
            && self
                .tabs
                .active_tab()
                .live()
                .is_some_and(|s| s.pending_approval().is_some())
        {
            let decision = match key.code {
                KeyCode::Char('a' | 'A') => Approval::Once,
                _ => Approval::Reject,
            };
            self.respond_pending(decision);
            return None;
        }
        if ctrl {
            return match key.code {
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    self.tabs.push(Tab::home());
                    self.composer.clear();
                    self.cursor = 0;
                    None
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    if !self.tabs.close_tab(self.tabs.active) {
                        self.notice("pinned or last tab stays open");
                    }
                    None
                }
                KeyCode::Char('q') | KeyCode::Char('Q') => {
                    self.quit = true;
                    None
                }
                KeyCode::Char('k') | KeyCode::Char('K') => {
                    self.open_command_picker();
                    None
                }
                KeyCode::Char('g') | KeyCode::Char('G') => self.draft_request(),
                KeyCode::Char('\\') => {
                    self.toggle_split();
                    None
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    let text = self.composer.clone();
                    if text.is_empty() {
                        self.notice("composer empty — nothing to copy");
                    } else {
                        self.copy_text(text, "composer");
                    }
                    None
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    let y = self.yank.clone();
                    if y.is_empty() {
                        self.notice("nothing yanked");
                    } else {
                        self.insert_str(&y);
                    }
                    None
                }
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    self.undo_edit();
                    None
                }
                _ => None,
            };
        }

        match key.code {
            KeyCode::Esc => {
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    let _ = live.interrupt();
                }
                None
            }
            KeyCode::Enter => self.submit_composer(),
            KeyCode::Backspace => {
                self.backspace();
                None
            }
            KeyCode::Delete => {
                self.delete_at_cursor();
                None
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                None
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.composer.chars().count());
                None
            }
            KeyCode::Home => {
                self.cursor = 0;
                None
            }
            KeyCode::End => {
                self.cursor = self.composer.chars().count();
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.scroll = 0;
                }
                None
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let page = self
                    .areas
                    .transcript_rect
                    .map(|r| r.height as isize)
                    .filter(|h| *h > 0)
                    .unwrap_or(10);
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.scroll_by(if key.code == KeyCode::PageUp {
                        page
                    } else {
                        -page
                    });
                }
                None
            }
            KeyCode::Up | KeyCode::Down => {
                if self.tabs.active_tab().is_home() && !self.recent.is_empty() {
                    let n = self.recent_shown().len() as isize;
                    let d = if key.code == KeyCode::Up { -1 } else { 1 };
                    self.home_selected = (self.home_selected as isize + d).rem_euclid(n) as usize;
                }
                None
            }
            KeyCode::Char('/') if self.composer.is_empty() => {
                self.open_command_picker();
                None
            }
            KeyCode::Char('@') => {
                self.open_file_picker();
                None
            }
            KeyCode::Char(c) => {
                self.insert_char(c);
                None
            }
            _ => None,
        }
    }

    fn spot_at(&self, x: u16, y: u16) -> (Spot, Option<usize>) {
        let a = &self.areas;
        let pos = Position::new(x, y);
        if a.tabbar.contains(pos) {
            let idx = a
                .tab_rects
                .iter()
                .find(|(_, r)| r.contains(pos))
                .map(|(i, _)| *i);
            return (Spot::Tab, idx);
        }
        if a.status.contains(pos) || a.menubar.contains(pos) {
            return (Spot::StatusBar, None);
        }
        if self.areas.composer_rect.is_some_and(|r| r.contains(pos)) {
            return (Spot::Composer, None);
        }
        let focused = self.panes.focused();
        if let Some(r) = self.pane_rects.iter().find(|r| r.id == focused)
            && r.outer.contains(pos)
        {
            return (
                match self.focused_content() {
                    PaneContent::Code { .. } => Spot::CodeBlock,
                    PaneContent::Diff => Spot::DiffHunk,
                    PaneContent::Chat => Spot::Message,
                },
                None,
            );
        }
        (Spot::Message, None)
    }

    fn open_context(&mut self, spot: Spot, at: Position, tab: Option<usize>) {
        self.context_tab = tab;
        let facts = self.facts();
        let entries: Vec<&'static crate::menubar::Entry> = menu_for(spot, &facts);
        let dd = Dropdown::new(entries.into_iter());
        self.overlay = Overlay::Context {
            spot,
            at,
            stack: vec![dd],
        };
    }

    pub fn on_mouse(&mut self, ev: MouseEvent) -> Option<EditorRequest> {
        let pos = Position::new(ev.column, ev.row);
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::Menu(mut menu) => {
                match ev.kind {
                    MouseEventKind::Down(MouseButton::Right) => {
                        let (spot, tab) = self.spot_at(ev.column, ev.row);
                        self.open_context(spot, pos, tab);
                        return None;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let mut hit = None;
                        for li in 0..menu.levels().len() {
                            if let Some(i) = menu.levels()[li].entry_at(pos) {
                                hit = Some((li, i));
                                break;
                            }
                        }
                        if let Some((li, i)) = hit
                            && let Some(run) = menu.activate(li, i)
                        {
                            return self.dispatch(run);
                        }
                    }
                    MouseEventKind::Moved => {
                        menu.hover(pos);
                    }
                    _ => {}
                }
                self.overlay = Overlay::Menu(menu);
                return None;
            }
            Overlay::Context {
                spot,
                at,
                mut stack,
            } => {
                if matches!(ev.kind, MouseEventKind::Down(MouseButton::Right)) {
                    let (spot, tab) = self.spot_at(ev.column, ev.row);
                    self.open_context(spot, pos, tab);
                    return None;
                }
                if matches!(ev.kind, MouseEventKind::Moved) {
                    let _ = stack.last_mut().expect("context stack").hover(pos);
                }
                if matches!(ev.kind, MouseEventKind::Down(MouseButton::Left)) {
                    let result = stack.last_mut().expect("context stack").click(ev);
                    match result {
                        Some(DropKey::Run(run)) => return self.dispatch(run),
                        Some(DropKey::Open(i)) => {
                            let entry = stack.last().expect("context stack").entries[i];
                            stack.push(Dropdown::new(entry.sub.iter()));
                        }
                        _ => {
                            if !stack.last().expect("context stack").rect().contains(pos) {
                                self.context_tab = None;
                                return None;
                            }
                        }
                    }
                }
                self.overlay = Overlay::Context { spot, at, stack };
                return None;
            }
            Overlay::Picker(mut picker, kind) => {
                match ev.kind {
                    MouseEventKind::Down(MouseButton::Right) => {
                        self.context_tab = None;
                        return None;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(ranked_idx) = picker.item_at(pos) {
                            picker.select(ranked_idx);
                            self.overlay = Overlay::Picker(picker, kind);
                            return self.picker_submit();
                        }
                    }
                    _ => {}
                }
                self.overlay = Overlay::Picker(picker, kind);
                return None;
            }
            Overlay::None => {}
        }

        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // Menu bar titles.
                if self.areas.menubar.contains(pos) {
                    if let Some(&(_, _, idx)) = self
                        .areas
                        .menu_title_rects
                        .iter()
                        .find(|(x0, x1, _)| (*x0..*x1).contains(&ev.column))
                    {
                        let bar = Bar::for_width(self.areas.menubar.width);
                        self.context_tab = None;
                        self.overlay = Overlay::Menu(Box::new(Menu::new(bar, idx)));
                    }
                    return None;
                }
                // Close buttons first: a × click closes its own tab
                // instead of activating it.
                if let Some(idx) = self
                    .areas
                    .tab_close_rects
                    .iter()
                    .find(|(_, r)| r.contains(pos))
                    .map(|(i, _)| *i)
                {
                    self.close_tab_at(idx);
                    return None;
                }
                if self.areas.plus.is_some_and(|r| r.contains(pos)) {
                    self.tabs.push(Tab::home());
                    self.composer.clear();
                    self.cursor = 0;
                    return None;
                }
                for (i, r) in &self.areas.tab_rects {
                    if r.contains(pos) {
                        self.tabs.active = *i;
                        return None;
                    }
                }
                if self.tabs.active_tab().is_home() {
                    for (i, r) in self.home_rows.clone().iter().enumerate() {
                        if r.contains(pos) {
                            self.home_selected = i;
                            if let Some(s) = self.recent_shown().get(i).cloned() {
                                self.resume_session(&s);
                            }
                            return None;
                        }
                    }
                }
                if let Some(r) = self.areas.composer_rect
                    && r.contains(pos)
                {
                    let inner_x = r.x.saturating_add(1);
                    self.cursor =
                        (pos.x.saturating_sub(inner_x) as usize).min(self.composer.chars().count());
                    return None;
                }
                for d in &self.dividers.clone() {
                    if d.grip.contains(pos) {
                        self.drag_node = d.node;
                        self.panes.drag = Drag::Resizing {
                            path: d.path.clone(),
                        };
                        return None;
                    }
                }
                if let Some(r) = self.pane_rects.iter().find(|r| r.outer.contains(pos)) {
                    self.panes.focus(r.id);
                }
                None
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let (spot, tab) = self.spot_at(ev.column, ev.row);
                self.open_context(spot, pos, tab);
                None
            }
            MouseEventKind::Down(MouseButton::Middle) => {
                if let Some(idx) = self
                    .areas
                    .tab_rects
                    .iter()
                    .find(|(_, r)| r.contains(pos))
                    .map(|(i, _)| *i)
                {
                    self.close_tab_at(idx);
                }
                None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Drag::Resizing { path } = self.panes.drag.clone() {
                    let node = self.drag_node;
                    self.panes.drag_to(&path, node, ev.column, ev.row);
                }
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.panes.drag = Drag::Idle;
                None
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if matches!(ev.kind, MouseEventKind::ScrollDown) {
                    -3
                } else {
                    3
                };
                let chat_target = match self.pane_rects.iter().find(|r| r.outer.contains(pos)) {
                    Some(r) => {
                        let content = if r.id == self.panes.focused() {
                            self.focused_content()
                        } else {
                            self.pane_contents
                                .get(&r.id)
                                .cloned()
                                .unwrap_or(PaneContent::Chat)
                        };
                        content == PaneContent::Chat
                    }
                    None => self.focused_content() == PaneContent::Chat,
                };
                if chat_target && let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.scroll_by(delta);
                }
                None
            }
            _ => None,
        }
    }

    pub fn drain_events(&mut self) {
        for tab in &mut self.tabs.tabs {
            if let Some(live) = tab.live_mut() {
                let events = live.adapter.poll_events();
                live.apply_events(events);
            }
        }
    }

    // ---- rendering --------------------------------------------------------

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);
        self.areas.menubar = rows[0];
        self.areas.tabbar = rows[1];
        self.areas.body = rows[2];
        self.areas.status = rows[3];
        self.areas.composer_rect = None;
        self.areas.transcript_rect = None;

        self.draw_menubar(frame, rows[0]);
        let margin = content_margin(area.width);
        let tabbar_area = Rect {
            x: rows[1].x.saturating_add(margin),
            width: rows[1].width.saturating_sub(margin),
            ..rows[1]
        };
        self.draw_tabbar(frame, tabbar_area);

        self.home_rows.clear();
        let (rects, dividers) = self.panes.layout(rows[2]);
        self.pane_rects = rects.clone();
        self.dividers = dividers.clone();
        let focused = self.panes.focused();
        for r in &rects {
            let is_focused = r.id == focused;
            let content = if is_focused {
                self.focused_content()
            } else {
                self.pane_contents
                    .get(&r.id)
                    .cloned()
                    .unwrap_or(PaneContent::Chat)
            };
            match content {
                PaneContent::Diff => diff_view::render(frame, r.outer, &self.cfg.cwd, &self.theme),
                PaneContent::Code { path } => code_view::render(frame, r.outer, &path, &self.theme),
                PaneContent::Chat => {
                    if is_focused && self.tabs.active_tab().is_home() {
                        let repo_s = self.repo.clone();
                        let branch_s = self.branch.clone();
                        let chips_s = self.chips();
                        let recent_s = self.recent_shown();
                        let composer_s = self.composer.clone();
                        let view = HomeView {
                            repo: &repo_s,
                            branch: &branch_s,
                            links_synced: self.links_synced,
                            chips: &chips_s,
                            recent: &recent_s,
                            selected: self.home_selected,
                            composer: &composer_s,
                        };
                        // composer rect: banner lines + badge + spacer rows.
                        let banner_h = crate::banner::banner_lines(
                            r.outer.width,
                            &self.repo,
                            &self.branch,
                            &self.theme,
                        )
                        .len() as u16;
                        let layout = crate::home::layout(r.outer, banner_h, recent_s.len());
                        self.home_rows = layout.recent_rows;
                        self.areas.composer_rect = Some(layout.composer);
                        render_home(frame, r.outer, &self.theme, &view);
                    } else if let Some(live) = self.tabs.active_tab().live() {
                        if is_focused {
                            // transcript + composer(3) + separator(1) + status(1)
                            self.areas.transcript_rect = Some(Rect {
                                height: r.outer.height.saturating_sub(5),
                                ..r.outer
                            });
                            self.areas.composer_rect = Some(Rect {
                                y: r.outer.y + r.outer.height.saturating_sub(5),
                                height: 3,
                                ..r.outer
                            });
                        }
                        let composer_s = self.composer.clone();
                        render_session(frame, r.outer, &self.theme, live, &composer_s, is_focused);
                    } else {
                        frame.render_widget(
                            Paragraph::new(Span::styled("no session", self.theme.dim())),
                            r.outer,
                        );
                    }
                }
            }
        }
        for d in &dividers {
            let ch = match d.axis {
                Axis::Columns => "│",
                Axis::Rows => "─",
            };
            frame.render_widget(
                Paragraph::new(Span::styled(ch.to_string(), self.theme.dim())),
                d.grip,
            );
        }

        let status = self.notice.clone().unwrap_or_else(|| {
            "Ctrl+T new · Ctrl+K commands · F10 menus · Ctrl+\\ split · Ctrl+Q quit".into()
        });
        let status_style = if self.notice.is_some() {
            self.theme.purple()
        } else {
            self.theme.dim()
        };
        let status_area = Rect {
            x: rows[3].x.saturating_add(margin),
            width: rows[3].width.saturating_sub(margin),
            ..rows[3]
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(format!(" {status}"), status_style))),
            status_area,
        );

        self.draw_overlay(frame, area);
    }

    fn draw_menubar(&mut self, frame: &mut Frame, area: Rect) {
        let bar = Bar::for_width(area.width);
        let titles = bar.titles(area.x);
        self.areas.menu_title_rects = titles.clone();
        let open_menu = match &self.overlay {
            Overlay::Menu(m) => Some(m.menu),
            _ => None,
        };
        let mut spans: Vec<Span<'static>> = Vec::new();
        spans.push(Span::raw(" "));
        for (i, (name, _)) in bar.menus().iter().enumerate() {
            let style = if open_menu == Some(i) {
                Style::new()
                    .fg(self.theme.c(self.theme.purple))
                    .add_modifier(Modifier::BOLD)
            } else {
                self.theme.fg()
            };
            spans.push(Span::styled(format!("  {name}  "), style));
        }
        let _ = titles;
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .style(Style::new().bg(self.theme.c(self.theme.bg_popup))),
            area,
        );
    }

    fn draw_tabbar(&mut self, frame: &mut Frame, area: Rect) {
        self.areas.tab_rects.clear();
        self.areas.tab_close_rects.clear();
        self.areas.plus = None;
        let mut spans: Vec<Span<'static>> = Vec::new();
        if area.width == 0 || self.tabs.tabs.is_empty() {
            frame.render_widget(Paragraph::new(Line::from(spans)), area);
            return;
        }
        let avail = area.width as usize;
        let multi = self.tabs.tabs.len() > 1;
        let active = self.tabs.active.min(self.tabs.tabs.len() - 1);
        let full_widths: Vec<usize> = self
            .tabs
            .tabs
            .iter()
            .map(|t| tab_parts(&t.title, t.pinned, !t.pinned && multi, usize::MAX / 2).width())
            .collect();
        // Visible window: fit from the left; if the active tab is not in
        // that window, shift so the active tab is the last visible one.
        let mut start = 0usize;
        let mut acc = 0usize;
        let mut active_in_left = false;
        for (i, &fw) in full_widths[..=active].iter().enumerate() {
            match acc.checked_add(fw) {
                Some(v) if v <= avail => {
                    acc = v;
                    if i == active {
                        active_in_left = true;
                    }
                }
                _ => break,
            }
        }
        if !active_in_left {
            let mut acc = 0usize;
            start = active;
            for (i, &fw) in full_widths[..=active].iter().enumerate().rev() {
                match acc.checked_add(fw) {
                    Some(v) if v <= avail => {
                        acc = v;
                        start = i;
                    }
                    _ => break,
                }
            }
        }
        let mut x_used = 0usize;
        for (i, (tab, &fw)) in self
            .tabs
            .tabs
            .iter()
            .zip(full_widths.iter())
            .enumerate()
            .skip(start)
        {
            let remaining = avail.saturating_sub(x_used);
            if remaining == 0 {
                break;
            }
            // Only the first visible tab may be truncated to fit; later
            // tabs that do not fully fit are outside the window.
            if fw > remaining && i != start {
                break;
            }
            let closable = !tab.pinned && multi;
            let parts = tab_parts(&tab.title, tab.pinned, closable, remaining);
            let w = parts.width();
            if w == 0 {
                break;
            }
            let tab_x = area
                .x
                .saturating_add(u16::try_from(x_used).unwrap_or(u16::MAX));
            let tab_w = u16::try_from(w).unwrap_or(u16::MAX);
            let is_active = i == active;
            let style = if is_active {
                Style::new()
                    .fg(self.theme.c(self.theme.fg))
                    .bg(self.theme.c(self.theme.bg_sel))
            } else {
                self.theme.dim()
            };
            let close_style = if is_active { style } else { self.theme.dim() };
            let mut main = String::new();
            if parts.lead {
                main.push(' ');
            }
            main.push_str(&parts.pin);
            main.push_str(&parts.title);
            spans.push(Span::styled(main, style));
            if parts.closable {
                spans.push(Span::styled(" ×", close_style));
                let close_off =
                    (parts.lead as usize) + disp_width(&parts.pin) + disp_width(&parts.title);
                let cx = tab_x.saturating_add(u16::try_from(close_off).unwrap_or(u16::MAX));
                self.areas.tab_close_rects.push((
                    i,
                    Rect {
                        x: cx,
                        y: area.y,
                        width: 2,
                        height: 1,
                    },
                ));
            }
            if parts.trail {
                spans.push(Span::styled(" ", style));
            }
            self.areas.tab_rects.push((
                i,
                Rect {
                    x: tab_x,
                    y: area.y,
                    width: tab_w,
                    height: 1,
                },
            ));
            x_used = x_used.saturating_add(w);
        }
        if x_used.saturating_add(3) <= avail {
            let px = area
                .x
                .saturating_add(u16::try_from(x_used).unwrap_or(u16::MAX));
            self.areas.plus = Some(Rect {
                x: px,
                y: area.y,
                width: 3,
                height: 1,
            });
            spans.push(Span::styled(" + ", self.theme.purple()));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_overlay(&mut self, frame: &mut Frame, area: Rect) {
        match &mut self.overlay {
            Overlay::None => {}
            Overlay::Menu(menu) => {
                let x = self
                    .areas
                    .menu_title_rects
                    .get(menu.menu)
                    .map(|(x0, _, _)| *x0)
                    .unwrap_or(area.x + 1);
                menu.render(frame, &self.theme.clone(), x);
            }
            Overlay::Context { at, stack, .. } => {
                let theme = self.theme;
                let mut pos = *at;
                for dd in stack.iter_mut() {
                    dd.render(frame, &theme, pos, 0);
                    pos.x = pos.x.saturating_add(8);
                    pos.y = pos.y.saturating_add(1);
                }
            }
            Overlay::Picker(picker, _) => {
                let theme = self.theme;
                picker.render(frame, area, &theme);
            }
        }
    }
}

fn git_branch(cwd: &Path) -> String {
    Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn walk_shallow(root: &Path, limit: usize) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, limit: usize) {
        if out.len() >= limit || depth > 3 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if matches!(
                name.as_str(),
                "target" | ".git" | "node_modules" | "dist" | "build"
            ) {
                continue;
            }
            if p.is_dir() {
                walk(&p, depth + 1, out, limit);
            } else {
                out.push(p);
                if out.len() >= limit {
                    return;
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out, limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> TuiConfig {
        TuiConfig {
            cwd: std::env::current_dir().unwrap(),
            harness: HarnessId::Acp,
            binary: None,
            model: None,
            effort: Effort::Medium,
            mode: Mode::Ask,
            seed_prompt: None,
        }
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn live_app() -> App {
        let mut app = App::new(test_cfg(), 0);
        app.tabs.active_tab_mut().kind =
            TabKind::Live(Box::new(crate::session_view::tests::live()));
        app
    }

    fn summary(id: &str, title: &str) -> SessionSummary {
        SessionSummary {
            harness: HarnessId::Codex,
            session_id: id.into(),
            repo: None,
            timestamp: None,
            title: title.into(),
            recent_turns: Vec::new(),
            path: PathBuf::new(),
        }
    }

    #[test]
    fn composer_undo_walks_back_edits() {
        fn cfg() -> TuiConfig {
            TuiConfig {
                cwd: std::env::current_dir().unwrap(),
                harness: HarnessId::Acp,
                binary: None,
                model: None,
                effort: Effort::Medium,
                mode: Mode::Ask,
                seed_prompt: None,
            }
        }
        let mut app = App::new(cfg(), 0);
        let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        for c in "abc".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.composer, "abc");
        app.on_key(z);
        assert_eq!(app.composer, "ab");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer, "");
        // One bulk paste = one undo step.
        app.on_paste("hello world".into());
        assert_eq!(app.composer, "hello world");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer, "");
        // Backspace is undoable too.
        app.insert_str("xy");
        app.backspace();
        assert_eq!(app.composer, "x");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer, "xy");
    }

    #[test]
    fn slash_table() {
        for (input, want) in [
            (
                "/model claude-sonnet",
                Some(Slash::Model(Some("claude-sonnet".into()))),
            ),
            ("/model", Some(Slash::Model(None))),
            ("/effort high", Some(Slash::Effort(Some("high".into())))),
            ("/mode plan", Some(Slash::Mode(Some("plan".into())))),
            ("/harness codex", Some(Slash::Harness(Some("codex".into())))),
            ("/usage", Some(Slash::Usage)),
            ("/compact", Some(Slash::Compact)),
            ("/recall wasm", Some(Slash::Recall(Some("wasm".into())))),
            (
                "/handoff opencode",
                Some(Slash::Handoff(Some("opencode".into()))),
            ),
            ("/sync", Some(Slash::Sync)),
            ("/edit", Some(Slash::Edit)),
            ("/quit", Some(Slash::Quit)),
            ("/bogus x", Some(Slash::Unknown("bogus".into()))),
            ("hello", None),
            ("", None),
        ] {
            assert_eq!(parse_slash(input), want, "{input:?}");
        }
    }

    #[test]
    fn menus_have_real_runs() {
        // Every menubar leaf names a dispatchable run (non-empty).
        fn walk(entries: &[crate::menubar::Entry]) {
            for en in entries {
                if en.sub.is_empty() && !en.label.is_empty() {
                    assert!(!en.run.is_empty(), "{}", en.label);
                }
                walk(en.sub);
            }
        }
        for (_, entries) in crate::menubar::MENUS {
            walk(entries);
        }
    }

    #[test]
    fn home_submit_binds_session_title() {
        let cfg = TuiConfig {
            cwd: std::env::current_dir().unwrap(),
            harness: HarnessId::Acp,
            binary: None,
            model: None,
            effort: Effort::Medium,
            mode: Mode::Ask,
            seed_prompt: None,
        };
        let mut app = App::new(cfg, 0);
        app.composer = "hello there".into();
        app.cursor = 11;
        let _ = app.submit_composer();
        let tab = app.tabs.active_tab();
        assert!(!tab.is_home());
        assert_eq!(tab.title, "hello there");
        // Adapter for generic ACP without binary is unsupported: error item, no panic.
        assert!(
            tab.live()
                .unwrap()
                .items
                .iter()
                .any(|i| matches!(i, Item::Error(_)))
        );
    }

    #[test]
    fn menu_overlay_survives_unhandled_mouse_events() {
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            let mut app = App::new(test_cfg(), 0);
            app.on_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
            assert!(matches!(app.overlay, Overlay::Menu(_)), "opened: {kind:?}");
            app.on_mouse(mouse(kind, 10, 10));
            assert!(
                matches!(app.overlay, Overlay::Menu(_)),
                "menu killed by {kind:?}"
            );
        }
    }

    #[test]
    fn right_click_redispatches_context_from_menu_and_context() {
        let mut app = App::new(test_cfg(), 0);
        app.areas.tabbar = Rect {
            x: 0,
            y: 1,
            width: 80,
            height: 1,
        };
        app.on_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Menu(_)));
        // Right-click on the tab bar while the menu is open: close + fresh
        // context menu at the new spot.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 5, 1));
        match &app.overlay {
            Overlay::Context { spot, at, .. } => {
                assert_eq!(*spot, Spot::Tab);
                assert_eq!(*at, Position::new(5, 1));
            }
            _ => panic!("expected Context on tab bar"),
        }
        // Hover keeps the context menu up.
        app.on_mouse(mouse(MouseEventKind::Moved, 30, 5));
        assert!(matches!(app.overlay, Overlay::Context { .. }));
        // Right-click elsewhere re-dispatches at the new position.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 20, 6));
        match &app.overlay {
            Overlay::Context { at, .. } => assert_eq!(*at, Position::new(20, 6)),
            _ => panic!("expected re-dispatched Context"),
        }
    }

    #[test]
    fn picker_left_click_selects_right_closes() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::new(test_cfg(), 0);
        app.open_command_picker();
        let backend = TestBackend::new(100, 30);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        // First command row of the centered picker (rendered): "/harness …"
        // submits and opens the harness picker.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 20, 9));
        match &app.overlay {
            Overlay::Picker(p, kind) => {
                assert_eq!(p.title, "harness");
                assert_eq!(*kind, PickerKind::Harness);
            }
            _ => panic!("expected harness picker after click-submit"),
        }
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 20, 9));
        assert!(matches!(app.overlay, Overlay::None), "right-click closes");
    }

    #[test]
    fn wheel_and_page_keys_scroll_submit_and_end_reset() {
        let mut app = live_app();
        let scroll = |app: &App| app.tabs.active_tab().live().unwrap().scroll;
        app.on_mouse(mouse(MouseEventKind::ScrollUp, 1, 1));
        assert_eq!(scroll(&app), 3);
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 1, 1));
        assert_eq!(scroll(&app), 0);
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 1, 1));
        assert_eq!(scroll(&app), 0, "never below zero");
        app.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(scroll(&app), 10);
        app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(scroll(&app), 0);
        app.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(scroll(&app), 0, "End jumps to latest");
        app.tabs.active_tab_mut().live_mut().unwrap().scroll_by(4);
        app.composer = "hello".into();
        app.cursor = 5;
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(scroll(&app), 0, "sending a prompt resets scroll");
    }

    #[test]
    fn composer_click_places_cursor_clamped() {
        let mut app = App::new(test_cfg(), 0);
        app.composer = "hello world".into();
        app.areas.composer_rect = Some(Rect {
            x: 10,
            y: 5,
            width: 20,
            height: 3,
        });
        for (x, want) in [(14u16, 3usize), (11, 0), (29, 11)] {
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, 6));
            assert_eq!(app.cursor, want, "click x={x}");
        }
    }

    #[test]
    fn alt_a_r_answer_pending_approval() {
        for c in ['a', 'r'] {
            let mut app = live_app();
            app.tabs.active_tab_mut().live_mut().unwrap().fold(
                ec_harness::HarnessEvent::ApprovalRequest {
                    id: "a1".into(),
                    title: "run it?".into(),
                    options: vec!["once".into()],
                },
            );
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
            let live = app.tabs.active_tab().live().unwrap();
            assert_eq!(live.pending_approval(), None, "Alt+{c} resolves");
            assert!(live.items.iter().any(|i| matches!(
                i,
                Item::Approval {
                    resolved: Some(_),
                    ..
                }
            )));
        }
        // No pending approval: Alt+A fires nothing.
        let mut app = live_app();
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
        let live = app.tabs.active_tab().live().unwrap();
        assert_eq!(live.pending_approval(), None);
        assert!(live.items.is_empty());
    }

    #[test]
    fn recent_row_click_resumes_deduped_entry_and_keys_wrap_deduped() {
        let recent = || {
            vec![
                summary("s1", "dup"),
                summary("s2", "dup"),
                summary("s3", "other"),
            ]
        };
        let mut app = App::new(test_cfg(), 0);
        app.recent = recent();
        app.home_rows = vec![
            Rect {
                x: 0,
                y: 10,
                width: 40,
                height: 1,
            },
            Rect {
                x: 0,
                y: 11,
                width: 40,
                height: 1,
            },
        ];
        // Row 1 is the deduped second entry ("other" / s3), not raw index 1.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 5, 11));
        assert_eq!(app.home_selected, 1);
        let tab = app.tabs.active_tab();
        assert!(!tab.is_home());
        assert_eq!(tab.title, "other");
        assert_eq!(tab.live().unwrap().cfg.resume, Some(SessionId("s3".into())));

        let mut app = App::new(test_cfg(), 0);
        app.recent = recent();
        app.home_selected = 1;
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.home_selected, 0, "wraps over deduped len 2");
        app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.home_selected, 1);
    }

    // ---- tab bar -----------------------------------------------------------

    fn app_with_titles(titles: &[&str]) -> App {
        let mut app = App::new(test_cfg(), 0);
        app.tabs.tabs[0].title = titles[0].into();
        for t in &titles[1..] {
            let mut tab = Tab::home();
            tab.title = (*t).into();
            app.tabs.push(tab);
        }
        app
    }

    fn draw_app(app: &mut App, w: u16, h: u16) {
        use ratatui::{Terminal, backend::TestBackend};
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
    }

    fn tab_titles(app: &App) -> Vec<String> {
        app.tabs.tabs.iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn tabbar_overflow_shows_active_last_and_no_offscreen_rects() {
        // 40 cols -> margin 1, tab area 39 wide. Each 10-char closable tab
        // is 14 wide; from the left only 2 fit, so the window must shift
        // to make the active (4th) tab the last visible one.
        let mut app = app_with_titles(&["aaaaaaaaaa", "aaaaaaaaaa", "aaaaaaaaaa", "aaaaaaaaaa"]);
        assert_eq!(app.tabs.active, 3);
        draw_app(&mut app, 40, 10);
        let visible: Vec<usize> = app.areas.tab_rects.iter().map(|(i, _)| *i).collect();
        assert_eq!(visible, vec![2, 3], "active tab visible last");
        for (_, r) in &app.areas.tab_rects {
            assert!(r.x + r.width <= 40, "rect {r:?} off-screen");
        }
        for (_, r) in &app.areas.tab_close_rects {
            assert!(r.x + r.width <= 40, "close rect {r:?} off-screen");
        }
        // Close rects only for the visible closable tabs.
        let closes: Vec<usize> = app.areas.tab_close_rects.iter().map(|(i, _)| *i).collect();
        assert_eq!(closes, vec![2, 3]);
        // 28 used + 3 for '+' fits in 39.
        let plus = app.areas.plus.expect("plus fits");
        assert!(plus.x + plus.width <= 40);

        // Wider tabs (15-char titles -> 19 wide): two fill 38 of 39, so
        // '+' no longer fits and must be absent.
        let mut app = app_with_titles(&["bbbbbbbbbbbbbbb", "bbbbbbbbbbbbbbb", "bbbbbbbbbbbbbbb"]);
        draw_app(&mut app, 40, 10);
        let visible: Vec<usize> = app.areas.tab_rects.iter().map(|(i, _)| *i).collect();
        assert_eq!(visible, vec![1, 2]);
        assert_eq!(app.areas.plus, None, "plus off-screen -> None");
    }

    #[test]
    fn tabbar_first_tab_truncated_when_nothing_fits() {
        // Even the active (only shifted-in) tab exceeds the width:
        // truncate its label to fit instead of dropping everything.
        let mut app = app_with_titles(&["aaaaaaaaaa", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"]);
        app.tabs.active = 1;
        draw_app(&mut app, 12, 10);
        assert_eq!(app.areas.tab_rects.len(), 1);
        assert_eq!(app.areas.tab_rects[0].0, 1);
        assert!(app.areas.tab_rects[0].1.x + app.areas.tab_rects[0].1.width <= 12);
        assert!(app.areas.plus.is_none() || app.areas.plus.is_some_and(|r| r.x + r.width <= 12));
    }

    #[test]
    fn close_button_click_closes_that_tab() {
        let mut app = app_with_titles(&["alpha", "beta", "gamma"]);
        draw_app(&mut app, 80, 10);
        let (idx, rect) = app
            .areas
            .tab_close_rects
            .iter()
            .find(|(i, _)| *i == 0)
            .copied()
            .expect("tab 0 has a close rect");
        assert_eq!(idx, 0);
        // Click the × cell itself (second column of the " ×" rect).
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            rect.x + 1,
            rect.y,
        ));
        assert_eq!(tab_titles(&app), vec!["beta", "gamma"]);
        assert_eq!(
            app.tabs.active_tab().title,
            "gamma",
            "active shifts-left tab stays"
        );
    }

    #[test]
    fn middle_click_closes_tab_but_not_pinned() {
        let mut app = app_with_titles(&["pin", "mid", "last"]);
        app.tabs.tabs[0].pinned = true;
        draw_app(&mut app, 80, 10);
        // Pinned: no × rect, and middle-click only raises a notice.
        assert!(
            !app.areas.tab_close_rects.iter().any(|(i, _)| *i == 0),
            "pinned tab has no close button"
        );
        let pin_rect = app.areas.tab_rects.iter().find(|(i, _)| *i == 0).unwrap().1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Middle),
            pin_rect.x + 2,
            pin_rect.y,
        ));
        assert_eq!(app.tabs.tabs.len(), 3, "pinned tab stays");
        assert_eq!(app.notice.as_deref(), Some("pinned or last tab stays open"));
        // Unpinned tab: middle-click anywhere on the label closes it.
        let mid_rect = app.areas.tab_rects.iter().find(|(i, _)| *i == 1).unwrap().1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Middle),
            mid_rect.x + 1,
            mid_rect.y,
        ));
        assert_eq!(tab_titles(&app), vec!["pin", "last"]);
    }

    #[test]
    fn single_tab_has_no_close_button() {
        let mut app = app_with_titles(&["only"]);
        draw_app(&mut app, 80, 10);
        assert!(app.areas.tab_close_rects.is_empty());
        assert_eq!(app.areas.tab_rects.len(), 1);
    }

    #[test]
    fn wide_char_title_rects_use_display_width() {
        // "日本語日本語" is 6 chars but 12 display columns; a chars-count
        // width (10) would put tab 3's rect 6 columns too far left.
        let mut app = app_with_titles(&["aa", "日本語日本語", "cc"]);
        draw_app(&mut app, 80, 10);
        let rects: Vec<(usize, Rect)> = app.areas.tab_rects.clone();
        assert_eq!(rects[0].1.width, 6, "aa + padding + close");
        assert_eq!(rects[1].1.width, 16, "12 wide title + padding + close");
        assert_eq!(rects[1].1.x + rects[1].1.width, rects[2].1.x);
        // Click the right half of the wide tab's title (past its midpoint,
        // left of the × at offset 13): activates it, not tab 3. With a
        // chars-count width this x would land in tab 3's logical rect.
        let r = rects[1].1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            r.x + 10,
            r.y,
        ));
        assert_eq!(app.tabs.active, 1);
        let r2 = rects[2].1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            r2.x + 2,
            r2.y,
        ));
        assert_eq!(app.tabs.active, 2);
    }

    #[test]
    fn long_title_truncated_to_24_cols() {
        let mut app = app_with_titles(&["x".repeat(100).as_str(), "y"]);
        draw_app(&mut app, 80, 10);
        // 1 lead + 24 title + 2 close + 1 trail.
        assert_eq!(app.areas.tab_rects[0].1.width, 28);
    }

    #[test]
    fn right_click_dispatch_acts_on_clicked_tab_not_active() {
        let mut app = app_with_titles(&["alpha", "beta", "gamma"]);
        app.tabs.active = 0;
        draw_app(&mut app, 80, 10);
        let r = app.areas.tab_rects.iter().find(|(i, _)| *i == 1).unwrap().1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Right),
            r.x + 2,
            r.y,
        ));
        assert_eq!(app.context_tab, Some(1));
        assert!(matches!(
            app.overlay,
            Overlay::Context {
                spot: Spot::Tab,
                ..
            }
        ));
        let _ = app.dispatch("CloseTab");
        assert_eq!(tab_titles(&app), vec!["alpha", "gamma"], "B closed, not A");
        assert_eq!(app.tabs.active, 0);
        assert_eq!(app.context_tab, None, "dispatch clears the target");
    }

    #[test]
    fn right_click_rename_targets_clicked_tab_and_caps_title() {
        let mut app = app_with_titles(&["alpha", "beta", "gamma"]);
        app.tabs.active = 0;
        draw_app(&mut app, 80, 10);
        let r = app.areas.tab_rects.iter().find(|(i, _)| *i == 2).unwrap().1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Right),
            r.x + 2,
            r.y,
        ));
        assert_eq!(app.context_tab, Some(2));
        app.composer = "n".repeat(80);
        let _ = app.dispatch("RenameTab");
        assert_eq!(app.tabs.tabs[0].title, "alpha", "active tab untouched");
        assert_eq!(
            app.tabs.tabs[2].title.chars().count(),
            64,
            "capped at 64 chars"
        );
        assert!(app.composer.is_empty());
        assert_eq!(app.context_tab, None);
    }

    type ProjectCase = (
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
        bool,
    );

    #[test]
    fn same_project_paths_table() {
        let p = Path::new;
        let cases: Vec<ProjectCase> = vec![
            // exact
            ("/work/app", "/work/app", None, None, true),
            // trailing slash
            ("/work/app/", "/work/app", None, None, true),
            ("/work/app", "/work/app/", None, None, true),
            // session in a subdir of the same repo (equal git roots)
            (
                "/work/app/src",
                "/work/app",
                Some("/work/app"),
                Some("/work/app"),
                true,
            ),
            // cwd in a subdir of the session's repo
            (
                "/work/app",
                "/work/app/src/deep",
                Some("/work/app"),
                Some("/work/app"),
                true,
            ),
            // no git roots: direct subdir relations count
            ("/work/app", "/work/app/src", None, None, true),
            ("/work/app/src", "/work/app", None, None, true),
            // session repo under the cwd's git root
            (
                "/work/app/packages/x",
                "/work/app",
                None,
                Some("/work/app"),
                true,
            ),
            // cwd under the session repo's git root
            (
                "/work/app",
                "/work/app/src/deep",
                Some("/work/app"),
                None,
                true,
            ),
            // different repos
            (
                "/work/other",
                "/work/app",
                Some("/work/other"),
                Some("/work/app"),
                false,
            ),
            // string prefix that is NOT a path-component prefix
            ("/work/apple", "/work/app", None, None, false),
            ("/work/app", "/work/apple", None, None, false),
            (
                "/work/apple",
                "/work/app",
                Some("/work/apple"),
                Some("/work/app"),
                false,
            ),
            // unrelated paths
            ("/elsewhere/x", "/work/app", None, None, false),
        ];
        for (repo, dir, rr, dr, want) in cases {
            assert_eq!(
                same_project_paths(p(repo), p(dir), rr.map(p), dr.map(p)),
                want,
                "repo={repo} dir={dir} rr={rr:?} dr={dr:?}"
            );
        }
        // None / empty repo never matches.
        assert!(!same_project(None, p("/work/app")));
        assert!(!same_project(Some(""), p("/work/app")));
        // Exact match through the fs-wiring wrapper.
        let cwd = std::env::current_dir().unwrap();
        assert!(same_project(Some(&cwd.to_string_lossy()), &cwd));
    }
}
