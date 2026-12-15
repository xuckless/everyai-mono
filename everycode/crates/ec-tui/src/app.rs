//! App state and event handling. One explicit overlay value; tabs/panes are
//! owned collections; every unwired action degrades to a Notice, never a panic.

use crate::TuiConfig;
use crate::code_view::{CodeCache, render_lines as render_code_lines};
use crate::composer::Composer;
use crate::context_menu::{Facts, Spot, menu_for};
use crate::diff_view::{DiffCache, diff_rows, render_rows as render_diff_rows};
use crate::home::{HomeView, render as render_home};
use crate::menubar::{Bar, DropKey, Dropdown, Menu};
use crate::picker::{Picker, PickerItem};
use crate::session_view::{
    Item, LiveSession, content_margin, format_cost, render as render_session,
};
use crate::splits::{Axis, Drag, PaneId, Panes};
use crate::tabs::{Tab, TabKind, Tabs};
use crate::theme::Theme;
use ec_context::{HarnessId, SessionSummary, Store};
use ec_harness::{Approval, Effort, QuestionInfo, SessionConfig, SessionId, adapter_for};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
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
    Clear,
    Resume,
    Fork,
    Rewind(Option<String>),
    Diff,
    Skills,
    Mcp,
    Doctor,
    Login,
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
        "clear" => Slash::Clear,
        "resume" => Slash::Resume,
        "fork" => Slash::Fork,
        "rewind" => Slash::Rewind(arg),
        "diff" => Slash::Diff,
        "skills" => Slash::Skills,
        "mcp" => Slash::Mcp,
        "doctor" => Slash::Doctor,
        "login" => Slash::Login,
        other => Slash::Unknown(other.to_string()),
    })
}

/// Draft content for a typed `/edit` line: the line minus the `/edit`
/// command word, trimmed (empty for a bare `/edit`).
fn edit_draft(text: &str) -> String {
    let t = text.trim();
    let rest = t.strip_prefix('/').unwrap_or(t);
    let mut parts = rest.splitn(2, char::is_whitespace);
    let _cmd = parts.next().unwrap_or("");
    parts.next().unwrap_or("").trim().to_string()
}

/// JSON string literal for `s` (hand-rolled: ec-tui carries no
/// serde_json dependency).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Answers JSON for the question card:
/// `[{"header":..,"selected":[labels..],"other":..}, …]`.
fn question_answers_json(questions: &[QuestionInfo], answers: &[QAnswer]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let empty = QAnswer::default();
        let a = answers.get(i).unwrap_or(&empty);
        let mut sel: Vec<usize> = a.selected.clone();
        sel.sort_unstable();
        let labels: Vec<String> = sel
            .iter()
            .filter_map(|&oi| q.options.get(oi))
            .map(|(label, _)| json_escape(label))
            .collect();
        parts.push(format!(
            "{{\"header\":{},\"selected\":[{}],\"other\":{}}}",
            json_escape(&q.header),
            labels.join(","),
            json_escape(&a.other)
        ));
    }
    format!("[{}]", parts.join(","))
}

/// Select (single) or toggle (multi) option `opt` of a question.
fn q_select(q: &QuestionInfo, a: &mut QAnswer, opt: usize) {
    if opt >= q.options.len() {
        return;
    }
    if q.multi_select {
        match a.selected.iter().position(|&x| x == opt) {
            Some(p) => {
                a.selected.remove(p);
            }
            None => a.selected.push(opt),
        }
    } else {
        a.selected = vec![opt];
    }
    a.other_active = false;
}

/// Greedy word wrap to `width` display columns; long words hard-break.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![text.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in raw.split_whitespace() {
            if disp_width(word) > width {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                let mut chunk = String::new();
                let mut cw = 0usize;
                for c in word.chars() {
                    let w = UnicodeWidthChar::width(c).unwrap_or(0);
                    if cw + w > width && !chunk.is_empty() {
                        out.push(std::mem::take(&mut chunk));
                        cw = 0;
                    }
                    chunk.push(c);
                    cw += w;
                }
                cur = chunk;
            } else if cur.is_empty() {
                cur = word.to_string();
            } else if disp_width(&cur) + 1 + disp_width(word) <= width {
                cur.push(' ');
                cur.push_str(word);
            } else {
                out.push(std::mem::take(&mut cur));
                cur = word.to_string();
            }
        }
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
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
    SkillInsert,
}

/// One question's answers in the question card.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QAnswer {
    pub selected: Vec<usize>,
    pub other: String,
    pub other_active: bool,
}

/// Clickable parts of the question card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QHit {
    Option(usize),
    Other,
    Next,
    Submit,
    Back,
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
    Usage,
    Question {
        req_id: String,
        questions: Vec<QuestionInfo>,
        idx: usize,
        answers: Vec<QAnswer>,
        hits: Vec<(Rect, QHit)>,
    },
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
    ("/clear — clear transcript / composer", "/clear"),
    ("/resume — resume a past session", "/resume"),
    ("/fork — fork this session", "/fork"),
    ("/rewind — roll back turns", "/rewind"),
    ("/diff — toggle diff split", "/diff"),
    ("/skills — insert a skill", "/skills"),
    ("/mcp — MCP configuration", "/mcp"),
    ("/doctor — write a doctor report", "/doctor"),
    ("/login — harness sign-in hint", "/login"),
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
    pub composer: Composer,
    pub yank: String,
    pub notice_ttl: u32,
    pub composer_drag: bool,
    trigger_restore: Option<(char, usize)>,
    code_cache: CodeCache,
    diff_cache: DiffCache,
    pane_scrolls: HashMap<PaneId, usize>,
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
    /// Request id of a question card dismissed with Esc; the card does
    /// not reopen for the same id (a new id reopens it).
    question_dismissed: Option<String>,
    /// True while a transcript drag-selection is in progress.
    transcript_drag: bool,
    /// Last rendered usage-modal rect (outside-click hit test).
    usage_rect: Option<Rect>,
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
            composer: Composer::new(),
            yank: String::new(),
            notice_ttl: 0,
            composer_drag: false,
            trigger_restore: None,
            code_cache: CodeCache::new(),
            diff_cache: DiffCache::new(),
            pane_scrolls: HashMap::new(),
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
            question_dismissed: None,
            transcript_drag: false,
            usage_rect: None,
        }
    }

    pub fn notice(&mut self, msg: impl Into<String>) {
        self.notice = Some(msg.into());
        self.notice_ttl = 60;
    }

    fn chips(&self) -> String {
        let mut parts = vec![self.cfg.harness.as_str().to_string()];
        if let Some(m) = self.cfg.model.as_deref() {
            parts.push(m.to_string());
        }
        if let Some(e) = self.cfg.effort {
            parts.push(e.as_str().to_string());
        }
        if let Some(md) = self.cfg.mode.as_deref() {
            parts.push(md.to_string());
        }
        parts.join(" · ")
    }

    fn harness_notice(&self, h: HarnessId) -> String {
        match self.tabs.active_tab().live() {
            Some(live) => format!(
                "harness: {} (applies to new sessions; this tab stays on {})",
                h.as_str(),
                live.cfg.kind.as_str()
            ),
            None => format!("harness: {}", h.as_str()),
        }
    }

    fn base_config(&self, kind: HarnessId) -> SessionConfig {
        SessionConfig {
            kind,
            cwd: self.cfg.cwd.clone(),
            model: self.cfg.model.clone(),
            effort: self.cfg.effort,
            mode: self.cfg.mode.clone(),
            resume: None,
            seed_prompt: self.cfg.seed_prompt.clone(),
            binary: self.cfg.binary.clone(),
        }
    }

    fn save_prefs(&self) {
        let store = Store::resolve(&home_dir(), &self.cfg.cwd);
        let mut prefs = ec_context::Prefs::load(&store.global);
        prefs.set_harness(self.cfg.harness);
        prefs.set_mode_for(self.cfg.harness, self.cfg.mode.as_deref());
        prefs.set_model_for(self.cfg.harness, self.cfg.model.as_deref());
        prefs.set_effort_for(self.cfg.harness, self.cfg.effort.map(Effort::as_str));
        let _ = prefs.save(&store.global);
    }

    fn select_harness(&mut self, h: HarnessId) {
        self.cfg.harness = h;
        let store = Store::resolve(&home_dir(), &self.cfg.cwd);
        let prefs = ec_context::Prefs::load(&store.global);
        self.cfg.mode = prefs.mode_for(h).map(str::to_owned);
        self.cfg.model = prefs.model_for(h).map(str::to_owned);
        self.cfg.effort = prefs.effort_for(h).and_then(Effort::parse);
        self.save_prefs();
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

    pub fn on_paste(&mut self, text: String) {
        if let Overlay::Picker(p, _) = &mut self.overlay {
            p.type_str(&text.replace('\n', " "));
            return;
        }
        let converted = crate::paste::convert_paste_lines(&text, &self.cfg.cwd, &home_dir());
        self.composer.insert_str(&converted);
    }

    // ---- picker openers ---------------------------------------------------

    fn open_picker(&mut self, picker: Picker, kind: PickerKind) {
        self.overlay = Overlay::Picker(Box::new(picker), kind);
    }

    fn open_command_picker(&mut self) {
        let mut items: Vec<PickerItem> = COMMAND_ITEMS
            .iter()
            .map(|(l, v)| PickerItem::new(*l, *v))
            .collect();
        if let Some(live) = self.tabs.active_tab().live() {
            for c in live.catalog_commands() {
                let name = c.name.trim_start_matches('/');
                items.push(PickerItem::new(format!("/{name}"), format!("/{name}")));
            }
        }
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
        // Live tab: harness-advertised catalog (+ current model when not
        // advertised). Home: the configured model only.
        let live_items: Option<Vec<PickerItem>> = self.tabs.active_tab().live().map(|live| {
            let mut items = vec![PickerItem::new("default (harness default)", "")];
            for m in live.catalog_models() {
                items.push(PickerItem::new(m.label.clone(), m.id.clone()));
            }
            if let Some(cur) = &live.cfg.model
                && !cur.is_empty()
                && !live.catalog_models().iter().any(|m| &m.id == cur)
            {
                items.push(PickerItem::new(cur.clone(), cur.clone()));
            }
            items
        });
        let items = live_items.unwrap_or_else(|| {
            let mut items = vec![PickerItem::new("default (harness default)", "")];
            if let Some(m) = &self.cfg.model {
                items.push(PickerItem::new(m.clone(), m.clone()));
            }
            items
        });
        self.open_picker(Picker::new("model", items), PickerKind::Model);
    }

    fn open_effort_picker(&mut self) {
        let mut items = vec![PickerItem::new("default (harness default)", "")];
        items.extend(
            ["low", "medium", "high", "max"]
                .iter()
                .map(|e| PickerItem::new(*e, *e)),
        );
        self.open_picker(Picker::new("effort", items), PickerKind::Effort);
    }

    fn open_mode_picker(&mut self) {
        let active_harness = self
            .tabs
            .active_tab()
            .live()
            .map(|live| live.cfg.kind)
            .unwrap_or(self.cfg.harness);
        let catalog: Vec<String> = self
            .tabs
            .active_tab()
            .live()
            .map(|live| live.catalog_modes().to_vec())
            .unwrap_or_default();
        let mut items = vec![PickerItem::new("default (harness default)", "")];
        if !catalog.is_empty() {
            items.extend(catalog.into_iter().map(|m| PickerItem::new(m.clone(), m)));
        } else {
            items.extend(
                ec_harness::native_modes_for(active_harness)
                    .iter()
                    .map(|m| PickerItem::new(*m, *m)),
            );
        }
        self.open_picker(Picker::new("mode", items), PickerKind::Mode);
    }

    fn skill_names(&self) -> Vec<String> {
        let root = ec_context::git_root(&self.cfg.cwd).unwrap_or_else(|| self.cfg.cwd.clone());
        let mut names: Vec<String> = Vec::new();
        for dir in [
            home_dir().join(".everycode").join("skills"),
            root.join(".everycode").join("skills"),
        ] {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    if e.path().is_dir()
                        && let Some(n) = e.file_name().to_str()
                    {
                        names.push(n.to_string());
                    }
                }
            }
        }
        names.sort();
        names.dedup();
        names
    }

    fn open_skill_picker(&mut self) {
        let names = self.skill_names();
        if names.is_empty() {
            self.notice("no skills in ~/.everycode/skills or <repo>/.everycode/skills");
            return;
        }
        let items = names
            .iter()
            .map(|n| PickerItem::new(n.clone(), n.clone()))
            .collect();
        self.open_picker(Picker::new("skills", items), PickerKind::SkillInsert);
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

    fn live_handoff_packet(&self) -> Option<String> {
        let live = self.tabs.active_tab().live()?;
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
        Some(ec_context::handoff_packet(&summary))
    }

    fn do_fork(&mut self) {
        let Some(kind) = self.tabs.active_tab().live().map(|s| s.cfg.kind) else {
            self.notice("no live session to fork");
            return;
        };
        let forked = match self.tabs.active_tab_mut().live_mut() {
            Some(live) => live.fork(),
            None => return,
        };
        if let Err(e) = forked {
            self.notice(format!("fork: {e}"));
            return;
        }
        let Some(packet) = self.live_handoff_packet() else {
            self.notice("no session to fork");
            return;
        };
        let src_title = self.tabs.active_tab().title.clone();
        let title = if src_title.is_empty() {
            format!("→ {} (fork)", kind.as_str())
        } else {
            format!("{src_title} (fork)")
        };
        let mut cfg = self.base_config(kind);
        cfg.seed_prompt = None;
        let adapter = adapter_for(kind, cfg.binary.as_deref());
        let live = LiveSession::new(adapter, cfg, Some(packet));
        self.tabs.push(Tab {
            title,
            pinned: false,
            kind: TabKind::Live(Box::new(live)),
        });
        self.pane_contents
            .insert(self.panes.focused(), PaneContent::Chat);
        self.notice(format!("fork: new tab on {}", kind.as_str()));
    }

    fn do_handoff(&mut self, target: HarnessId) {
        let packet = if let Some(packet) = self.live_handoff_packet() {
            packet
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

    fn usage_lines(&self) -> Option<Vec<String>> {
        let live = self.tabs.active_tab().live()?;
        let mut lines = vec![
            format!(
                "model: {}",
                live.cfg
                    .model
                    .as_deref()
                    .or(live.reported_model.as_deref())
                    .unwrap_or("default")
            ),
            format!(
                "effort: {}",
                live.cfg.effort.map(Effort::as_str).unwrap_or("default")
            ),
            format!(
                "mode: {}",
                live.cfg
                    .mode
                    .as_deref()
                    .or(live.reported_mode.as_deref())
                    .unwrap_or("default")
            ),
            format!("prompt tokens: {}", live.usage.prompt_tokens),
            format!("completion tokens: {}", live.usage.completion_tokens),
            format!("cached read: {}", live.usage.cached_tokens),
            format!("cache write: {}", live.usage.cache_write_tokens),
            format!(
                "cost: {}",
                live.usage
                    .cost_usd
                    .map(format_cost)
                    .unwrap_or_else(|| "—".into())
            ),
        ];
        if let Some(window) = live.context_window.filter(|w| *w > 0) {
            let used = live.context_used.unwrap_or(0);
            let pct = used.saturating_mul(100) / window;
            let filled = ((used.saturating_mul(20) / window) as usize).min(20);
            lines.push(format!("context {used} / {window} ({pct}%)"));
            lines.push(format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled)));
        }
        for w in live.rate_limits() {
            let resets = w
                .resets_at
                .as_deref()
                .map(|r| format!(" · resets {r}"))
                .unwrap_or_default();
            lines.push(format!("{}: {:.0}%{resets}", w.label, w.used_percent));
        }
        lines.push("esc close".to_string());
        Some(lines)
    }

    fn do_mcp_notice(&mut self) {
        let home = home_dir();
        let mut found: Vec<String> = ec_context::detect_harnesses(&home, None)
            .iter()
            .filter(|d| d.present)
            .map(|d| d.config_dir.display().to_string())
            .collect();
        let claude_json = home.join(".claude.json");
        if claude_json.is_file() {
            found.push(claude_json.display().to_string());
        }
        let list = if found.is_empty() {
            "none".to_string()
        } else {
            found.join(", ")
        };
        self.notice(format!(
            "MCP is configured in the harness itself; detected configs: {list}"
        ));
    }

    fn do_login_notice(&mut self) {
        let kind = self
            .tabs
            .active_tab()
            .live()
            .map(|s| s.cfg.kind)
            .unwrap_or(self.cfg.harness);
        let hint = match kind {
            HarnessId::Claude => "run `claude` to sign in",
            HarnessId::Codex => "run `codex login` to sign in",
            HarnessId::OpenCode => "run `opencode auth login` to sign in",
            HarnessId::Antigravity => "run `agy` and follow its sign-in",
            HarnessId::Acp => "managed by the agent binary",
        };
        let binary = ec_context::detect_harnesses(&home_dir(), None)
            .into_iter()
            .find(|d| d.id == kind)
            .and_then(|d| d.binary);
        let suffix = binary
            .as_ref()
            .map(|b| format!(" ({})", b.display()))
            .unwrap_or_default();
        self.notice(format!("{}: {hint}{suffix}", kind.as_str()));
    }

    fn do_doctor(&mut self) {
        let home = home_dir();
        let store = Store::resolve(&home, &self.cfg.cwd);
        let plans = ec_context::plan_links(&store);
        let (mut ok, mut create, mut adopt, mut broken, mut conflict) = (0, 0, 0, 0, 0);
        for p in &plans {
            match p.action {
                ec_context::LinkAction::Ok => ok += 1,
                ec_context::LinkAction::Create => create += 1,
                ec_context::LinkAction::Adopt => adopt += 1,
                ec_context::LinkAction::Broken => broken += 1,
                ec_context::LinkAction::Conflict => conflict += 1,
            }
        }
        let mut report = vec![
            "# everycode doctor".to_string(),
            format!("home: {}", home.display()),
            format!("store global: {}", store.global.display()),
            format!(
                "store repo: {}",
                store
                    .repo
                    .as_ref()
                    .map_or_else(|| "-".to_string(), |r| r.display().to_string())
            ),
            format!(
                "links: ok={ok} create={create} adopt={adopt} broken={broken} conflict={conflict} ({} planned)",
                plans.len()
            ),
            "harnesses:".to_string(),
        ];
        for d in ec_context::detect_harnesses(&home, None) {
            report.push(format!(
                "- {}: present={} binary={} config={}",
                d.id.as_str(),
                d.present,
                d.binary
                    .as_ref()
                    .map_or_else(|| "-".to_string(), |b| b.display().to_string()),
                d.config_dir.display()
            ));
        }
        if let Some(live) = self.tabs.active_tab().live() {
            report.push(format!("session: {}", live.status_line()));
        }
        let root = ec_context::git_root(&self.cfg.cwd).unwrap_or_else(|| self.cfg.cwd.clone());
        let dir = root.join(".everycode").join("scratch");
        let path = dir.join("doctor.md");
        let text = format!("{}\n", report.join("\n"));
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, text));
        match written {
            Ok(()) => {
                let first = "# everycode doctor".to_string();
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.push_notice(first);
                }
                self.notice(format!("doctor report → {}", path.display()));
            }
            Err(e) => self.notice(format!("doctor failed: {e}")),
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

    fn split_allowed(&mut self) -> bool {
        let focused = self.panes.focused();
        if let Some(r) = self.pane_rects.iter().find(|r| r.id == focused)
            && r.outer.width < 24
        {
            self.notice("too narrow to split");
            return false;
        }
        true
    }

    fn toggle_split(&mut self) {
        if self.focused_content() != PaneContent::Chat {
            let id = self.panes.focused();
            if self.panes.close_focused() {
                let _ = self.pane_scrolls.remove(&id);
                self.pane_contents.remove(&id);
            }
            return;
        }
        if !self.split_allowed() {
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
        if let Some((id, _)) = self
            .pane_contents
            .iter()
            .find(|(_, c)| matches!(c, PaneContent::Code { path: p } if *p == path))
            .map(|(id, c)| (*id, c.clone()))
        {
            self.panes.focus(id);
            return;
        }
        if !self.split_allowed() {
            return;
        }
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

    fn last_agent_text(&self) -> Option<String> {
        self.tabs
            .active_tab()
            .live()
            .and_then(|s| s.last_agent_text())
    }

    fn copy_last_agent_text(&mut self) {
        match self.last_agent_text() {
            Some(text) => self.copy_text(text, "last message"),
            None => self.notice("nothing to copy"),
        }
    }

    fn draft_request(&mut self) -> Option<EditorRequest> {
        let content = self.composer.text().to_owned();
        self.draft_content(&content)
    }

    fn draft_content(&mut self, content: &str) -> Option<EditorRequest> {
        let path = std::env::temp_dir().join(format!("everycode-draft-{}.md", std::process::id()));
        if std::fs::write(&path, content).is_err() {
            self.notice("could not write draft file");
            return None;
        }
        self.draft_path = Some(path.clone());
        Some(EditorRequest::Draft(path))
    }

    pub fn reload_draft(&mut self, path: &Path) {
        if let Ok(text) = std::fs::read_to_string(path) {
            let text = text.trim_end_matches('\n').to_string();
            self.composer.set_text(&text);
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
                    let msg = self.harness_notice(h);
                    self.notice(msg);
                }
                None => self.notice(format!("unknown harness: {rest}")),
            }
            return None;
        }
        match run {
            "Quit" => self.quit = true,
            "NewTab" => {
                self.tabs.push(Tab::home());
                self.composer.set_text("");
            }
            "CloseTab" => self.close_tab_at(target_tab),
            "CloseOthers" => {
                for idx in 0..self.tabs.tabs.len() {
                    if idx != target_tab && !self.tabs.tabs[idx].pinned {
                        self.stop_tab(idx);
                    }
                }
                self.tabs.close_others(target_tab);
            }
            "ReopenClosedTab" => {
                if self.tabs.reopen_closed().is_none() {
                    self.notice("no closed tab to reopen");
                }
            }
            "TogglePin" => self.tabs.toggle_pin(target_tab),
            "RenameTab" => {
                let name = cap_chars(self.composer.text().trim(), TAB_TITLE_MAX_CHARS);
                if name.is_empty() {
                    self.notice("type a title in the composer, then Rename tab");
                } else if target_tab < self.tabs.tabs.len() {
                    self.tabs.tabs[target_tab].title = name;
                    self.composer.set_text("");
                }
            }
            "NextTab" => self.tabs.active = (self.tabs.active + 1) % self.tabs.tabs.len(),
            "PrevTab" => {
                let n = self.tabs.tabs.len();
                self.tabs.active = (self.tabs.active + n - 1) % n;
            }
            "Copy" => {
                let text = self
                    .last_agent_text()
                    .unwrap_or_else(|| self.composer.text().to_owned());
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
                    .unwrap_or_else(|| self.composer.text().to_owned());
                self.copy_text(text, "markdown");
            }
            "Paste" => {
                if self.yank.is_empty() {
                    self.notice("nothing yanked (bracketed paste works too)");
                } else {
                    let y = self.yank.clone();
                    self.composer.insert_str(&y);
                }
            }
            "ClearComposer" => {
                self.composer.clear();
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
                if self.tabs.active_tab().live().is_some() {
                    self.overlay = Overlay::Usage;
                } else {
                    self.notice("no live session on this tab");
                }
            }
            "Compact" => {
                let res = self.tabs.active_tab_mut().live_mut().map(|live| live.compact());
                match res {
                    Some(Ok(())) => self.notice("compacting…"),
                    Some(Err(e)) => self.notice(format!("compact: {e}")),
                    None => self.notice("no live session to compact"),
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
                self.composer.set_text("About this diff hunk: ");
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

    fn stop_tab(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.tabs.get_mut(idx)
            && let Some(live) = tab.live_mut()
        {
            live.stop();
        }
    }

    /// Stop every live tab's session (called on quit).
    pub fn shutdown(&mut self) {
        for idx in 0..self.tabs.tabs.len() {
            self.stop_tab(idx);
        }
    }

    fn close_tab_at(&mut self, idx: usize) {
        if idx >= self.tabs.tabs.len() || self.tabs.tabs[idx].pinned || self.tabs.tabs.len() == 1 {
            self.notice("pinned or last tab stays open");
            return;
        }
        self.stop_tab(idx);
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
            if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                let _ = live.clear_model();
            }
            self.save_prefs();
            self.notice("model: harness default");
            return;
        }
        self.cfg.model = Some(value.to_string());
        self.save_prefs();
        if let Some(live) = self.tabs.active_tab_mut().live_mut()
            && let Err(e) = live.set_model(value)
        {
            self.notice(e);
            return;
        }
        self.notice(format!("model: {value}"));
    }

    fn set_effort_value(&mut self, effort: Option<Effort>) {
        self.cfg.effort = effort;
        self.save_prefs();
        if let Some(live) = self.tabs.active_tab_mut().live_mut()
            && let Err(err) = live.set_effort(effort)
        {
            self.notice(err);
            return;
        }
        match effort {
            Some(e) => self.notice(format!("effort: {}", e.as_str())),
            None => self.notice("effort: harness default"),
        }
    }

    fn set_mode_value(&mut self, value: &str) {
        let clean = value.trim();
        let next = if clean.is_empty() || clean.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(clean.to_owned())
        };
        self.cfg.mode = next.clone();
        self.save_prefs();
        if let Some(live) = self.tabs.active_tab_mut().live_mut()
            && let Err(err) = live.set_mode(next.as_deref())
        {
            self.notice(err);
            return;
        }
        match next {
            Some(m) => self.notice(format!("mode: {m}")),
            None => self.notice("mode: harness default"),
        }
    }

    pub fn handle_slash(&mut self, text: &str) -> Option<EditorRequest> {
        match parse_slash(text)? {
            Slash::Harness(None) => self.open_harness_picker(PickerKind::Harness),
            Slash::Harness(Some(arg)) => match HarnessId::parse(&arg) {
                Some(h) => {
                    self.select_harness(h);
                    let msg = self.harness_notice(h);
                    self.notice(msg);
                }
                None => self.notice(format!(
                    "unknown harness: {arg} (claude|codex|opencode|antigravity|acp)"
                )),
            },
            Slash::Model(None) => self.open_model_picker(),
            Slash::Model(Some(m)) => self.set_model_value(&m),
            Slash::Effort(None) => self.open_effort_picker(),
            Slash::Effort(Some(arg)) => {
                if arg.eq_ignore_ascii_case("default") {
                    self.set_effort_value(None);
                } else {
                    match Effort::parse(&arg) {
                        Some(e) => self.set_effort_value(Some(e)),
                        None => {
                            self.notice(format!("unknown effort: {arg} (default|low|medium|high|max)"))
                        }
                    }
                }
            }
            Slash::Mode(None) => self.open_mode_picker(),
            Slash::Mode(Some(arg)) => self.set_mode_value(&arg),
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
            Slash::Edit => {
                let draft = edit_draft(text);
                return self.draft_content(&draft);
            }
            Slash::Quit => self.quit = true,
            Slash::Clear => {
                if self.tabs.active_tab().live().is_some() {
                    if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                        live.clear_transcript();
                    }
                    self.notice("transcript cleared");
                } else {
                    self.composer.set_text("");
                }
            }
            Slash::Resume => self.open_recall_picker(""),
            Slash::Fork => self.do_fork(),
            Slash::Rewind(arg) => {
                let n = match arg {
                    None => 1,
                    Some(s) => match s.trim().parse::<u32>() {
                        Ok(n) => n,
                        Err(_) => {
                            self.notice(format!("rewind: bad turn count {s}"));
                            return None;
                        }
                    },
                };
                let res = self
                    .tabs
                    .active_tab_mut()
                    .live_mut()
                    .map(|live| live.rollback(n));
                match res {
                    Some(Ok(())) => self.notice(format!("rewound {n} turn(s)")),
                    Some(Err(e)) => self.notice(format!("rewind: {e}")),
                    None => self.notice("no live session to rewind"),
                }
            }
            Slash::Diff => self.toggle_split(),
            Slash::Skills => self.open_skill_picker(),
            Slash::Mcp => self.do_mcp_notice(),
            Slash::Doctor => self.do_doctor(),
            Slash::Login => self.do_login_notice(),
            Slash::Unknown(cmd) => {
                let mut forwarded = false;
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.submit(text);
                    forwarded = true;
                }
                if forwarded {
                    self.notice(format!("forwarded /{cmd} to harness"));
                } else {
                    self.notice(format!("unknown command: /{cmd} (Ctrl+K lists them)"));
                }
            }
        }
        None
    }

    fn submit_composer(&mut self) -> Option<EditorRequest> {
        let text = self.composer.text().trim().to_owned();
        self.composer.set_text("");
        if text.is_empty() {
            if self.tabs.active_tab().is_home() {
                let shown = self.recent_shown();
                if !shown.is_empty()
                    && let Some(s) = shown.get(self.home_selected.min(shown.len() - 1))
                {
                    let s = s.clone();
                    self.resume_session(&s);
                }
            }
            return None;
        }
        if text.starts_with('/') {
            return self.handle_slash(&text);
        }
        if self.tabs.active_tab().is_home() {
            self.bind_home_submit(&text);
        } else {
            // Busy live tab: steer into the running turn (steer_submit
            // records the user item and queues on steer error).
            let mut steer_err: Option<String> = None;
            let mut steered = false;
            if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                if live.busy {
                    steered = true;
                    if let Err(e) = live.steer_submit(&text) {
                        steer_err = Some(e);
                    }
                } else {
                    live.submit(&text);
                }
            }
            if steered {
                match steer_err {
                    Some(e) => self.notice(e),
                    None => self.notice("steered"),
                }
            }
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
        let mut live = LiveSession::new(adapter, cfg, None);
        for turn in ec_context::read_session_turns(s) {
            if turn.is_user {
                live.items.push(Item::User(turn.text));
            } else {
                live.items.push(Item::Agent(turn.text));
            }
        }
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
    }

    /// Open the question card for the active live session's pending
    /// user-input request, unless an overlay is up or that request was
    /// Esc-dismissed (a new request id reopens the card).
    fn maybe_open_question(&mut self) {
        if !matches!(self.overlay, Overlay::None) {
            return;
        }
        let Some((id, questions)) = self
            .tabs
            .active_tab()
            .live()
            .and_then(|s| s.pending_question())
        else {
            return;
        };
        if self.question_dismissed.as_deref() == Some(id.as_str()) {
            return;
        }
        let answers = questions.iter().map(|_| QAnswer::default()).collect();
        self.overlay = Overlay::Question {
            req_id: id,
            questions,
            idx: 0,
            answers,
            hits: Vec::new(),
        };
    }

    fn submit_question(
        &mut self,
        req_id: String,
        questions: Vec<QuestionInfo>,
        idx: usize,
        answers: Vec<QAnswer>,
        hits: Vec<(Rect, QHit)>,
    ) -> Option<EditorRequest> {
        let json = question_answers_json(&questions, &answers);
        let res = match self.tabs.active_tab_mut().live_mut() {
            Some(live) => live.respond_user_input(&req_id, &json),
            None => Err("no live session here".to_string()),
        };
        match res {
            Ok(()) => {
                self.question_dismissed = None;
                None
            }
            Err(e) => {
                self.notice(e);
                self.overlay = Overlay::Question {
                    req_id,
                    questions,
                    idx,
                    answers,
                    hits,
                };
                None
            }
        }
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
                    self.select_harness(h);
                    let msg = self.harness_notice(h);
                    self.notice(msg);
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
            PickerKind::Effort => {
                if item.value.is_empty() {
                    self.set_effort_value(None);
                } else if let Some(e) = Effort::parse(&item.value) {
                    self.set_effort_value(Some(e));
                }
                None
            }
            PickerKind::Mode => {
                self.set_mode_value(&item.value);
                None
            }
            PickerKind::SkillInsert => {
                self.composer.insert_str(&format!("@skill:{} ", item.value));
                None
            }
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
                let text = format!("@{} ", item.value);
                self.composer.insert_str(&text);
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
                // Space after an exact command name hands off to the
                // composer with the command + space, so arguments can be
                // typed ("/harness codex") instead of being swallowed by
                // the picker filter.
                if kind == PickerKind::Command
                    && matches!(key.code, KeyCode::Char(' '))
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    let q = picker.input.trim();
                    let exact = !q.is_empty()
                        && !q.chars().any(|c| c.is_whitespace())
                        && picker.items.iter().any(|it| it.value == format!("/{q}"));
                    if exact {
                        self.trigger_restore = None;
                        self.composer.set_text(&format!("/{q} "));
                        return None;
                    }
                }
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        self.overlay = Overlay::Picker(picker, kind);
                        return self.picker_submit();
                    }
                    KeyCode::Up => picker.move_sel(-1),
                    KeyCode::Down => picker.move_sel(1),
                    KeyCode::PageUp => picker.page(-1),
                    KeyCode::PageDown => picker.page(1),
                    KeyCode::Left => picker.move_cursor(-1),
                    KeyCode::Right => picker.move_cursor(1),
                    KeyCode::Home => picker.cursor_home(),
                    KeyCode::End => picker.cursor_end(),
                    KeyCode::Delete => picker.delete(),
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
                    if let Some((c, pos)) = self.trigger_restore.take() {
                        self.composer.set_cursor(pos, false);
                        self.composer.insert_char(c);
                    }
                }
                return None;
            }
            Overlay::Usage => {
                match key.code {
                    KeyCode::Esc | KeyCode::Enter => {
                        self.usage_rect = None;
                    }
                    _ => self.overlay = Overlay::Usage,
                }
                return None;
            }
            Overlay::Question {
                req_id,
                questions,
                mut idx,
                mut answers,
                hits,
            } => {
                let last = questions.len().saturating_sub(1);
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let alt = key.modifiers.contains(KeyModifiers::ALT);
                match key.code {
                    KeyCode::Esc => {
                        self.question_dismissed = Some(req_id.clone());
                        self.notice("question dismissed — harness still waiting");
                        return None;
                    }
                    KeyCode::Left => idx = idx.saturating_sub(1),
                    KeyCode::Right => {
                        if idx < last {
                            idx += 1;
                        }
                    }
                    KeyCode::Enter => {
                        if idx < last {
                            idx += 1;
                        } else {
                            return self.submit_question(req_id, questions, idx, answers, hits);
                        }
                    }
                    KeyCode::Backspace => {
                        if let Some(a) = answers.get_mut(idx)
                            && a.other_active
                        {
                            a.other.pop();
                        }
                    }
                    KeyCode::Char(c) if !ctrl && !alt => {
                        if answers.get(idx).is_some_and(|a| a.other_active) {
                            if let Some(a) = answers.get_mut(idx) {
                                a.other.push(c);
                            }
                        } else if ('1'..='9').contains(&c) {
                            let opt = (c as usize) - ('1' as usize);
                            if let (Some(q), Some(a)) = (questions.get(idx), answers.get_mut(idx)) {
                                q_select(q, a, opt);
                            }
                        } else if (c == 'o' || c == 'O')
                            && let Some(a) = answers.get_mut(idx)
                        {
                            a.other_active = true;
                        }
                    }
                    _ => {}
                }
                self.overlay = Overlay::Question {
                    req_id,
                    questions,
                    idx,
                    answers,
                    hits,
                };
                return None;
            }
            Overlay::None => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::F(10) {
            let bar = Bar::for_width(self.areas.menubar.width);
            self.context_tab = None;
            self.overlay = Overlay::Menu(Box::new(Menu::new(bar, 0)));
            return None;
        }
        // Alt+A / Alt+T / Alt+R answer a pending approval; with none pending
        // they fall through to normal handling below.
        if key.modifiers.contains(KeyModifiers::ALT)
            && !ctrl
            && matches!(key.code, KeyCode::Char('a' | 'A' | 't' | 'T' | 'r' | 'R'))
            && self
                .tabs
                .active_tab()
                .live()
                .is_some_and(|s| s.pending_approval().is_some())
        {
            let decision = match key.code {
                KeyCode::Char('a' | 'A') => Approval::Once,
                KeyCode::Char('t' | 'T') => Approval::Always,
                _ => Approval::Reject,
            };
            self.respond_pending(decision);
            return None;
        }
        // Alt+Backspace deletes the previous word.
        if key.modifiers.contains(KeyModifiers::ALT) && !ctrl && key.code == KeyCode::Backspace {
            self.composer.move_word_left(true);
            self.composer.backspace();
            return None;
        }
        if ctrl {
            return match key.code {
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    self.tabs.push(Tab::home());
                    self.composer.set_text("");
                    None
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    let active = self.tabs.active;
                    self.close_tab_at(active);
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
                    let transcript_sel = self
                        .tabs
                        .active_tab()
                        .live()
                        .and_then(|s| s.selected_text());
                    if let Some(sel) = transcript_sel {
                        self.copy_text(sel, "selection");
                    } else if let Some(sel) = self.composer.selected_text() {
                        self.copy_text(sel, "selection");
                    } else if !self.composer.is_empty() {
                        let text = self.composer.text().to_owned();
                        self.copy_text(text, "composer");
                    } else {
                        self.copy_last_agent_text();
                    }
                    None
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    if self.yank.is_empty() {
                        self.notice("nothing yanked \u{2014} terminal paste inserts directly");
                    } else {
                        let y = self.yank.clone();
                        self.composer.insert_str(&y);
                    }
                    None
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.composer.select_all();
                    None
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    self.composer.move_home(true);
                    self.composer.backspace();
                    None
                }
                KeyCode::Char('z') | KeyCode::Char('Z')
                    if key.modifiers.contains(KeyModifiers::SHIFT) =>
                {
                    self.composer.redo();
                    None
                }
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    self.composer.undo();
                    None
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.composer.redo();
                    None
                }
                KeyCode::Left => {
                    self.composer.move_word_left(false);
                    None
                }
                KeyCode::Right => {
                    self.composer.move_word_right(false);
                    None
                }
                _ => None,
            };
        }

        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                if let Some(live) = self.tabs.active_tab_mut().live_mut()
                    && live.busy
                {
                    match live.interrupt() {
                        Ok(()) => {
                            live.scroll = 0;
                            self.notice("interrupted");
                        }
                        Err(e) => self.notice(e),
                    }
                }
                None
            }
            KeyCode::Enter => self.submit_composer(),
            KeyCode::Backspace => {
                self.composer.backspace();
                None
            }
            KeyCode::Delete => {
                self.composer.delete();
                None
            }
            KeyCode::Left => {
                self.composer.move_left(shift);
                None
            }
            KeyCode::Right => {
                self.composer.move_right(shift);
                None
            }
            KeyCode::Home => {
                self.composer.move_home(shift);
                None
            }
            KeyCode::End => {
                self.composer.move_end(shift);
                if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.scroll = 0;
                }
                None
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let up = key.code == KeyCode::PageUp;
                if self.focused_content() != PaneContent::Chat {
                    let id = self.panes.focused();
                    let cur = self.pane_scrolls.get(&id).copied().unwrap_or(0);
                    let next = if up {
                        cur.saturating_add(10)
                    } else {
                        cur.saturating_sub(10)
                    };
                    self.pane_scrolls.insert(id, next);
                } else {
                    let page = self
                        .areas
                        .transcript_rect
                        .map(|r| r.height as isize)
                        .filter(|h| *h > 0)
                        .unwrap_or(10);
                    if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                        live.scroll_by(if up { page } else { -page });
                    }
                }
                None
            }
            KeyCode::Up | KeyCode::Down => {
                if shift {
                    if key.code == KeyCode::Up {
                        self.composer.move_up(true);
                    } else {
                        self.composer.move_down(true);
                    }
                } else if self.tabs.active_tab().is_home() && !self.recent.is_empty() {
                    let n = self.recent_shown().len() as isize;
                    let d = if key.code == KeyCode::Up { -1 } else { 1 };
                    self.home_selected = (self.home_selected as isize + d).rem_euclid(n) as usize;
                } else if key.code == KeyCode::Up {
                    self.composer.move_up(false);
                } else {
                    self.composer.move_down(false);
                }
                None
            }
            KeyCode::Char('/') if self.composer.is_empty() => {
                self.trigger_restore = Some(('/', self.composer.cursor()));
                self.open_command_picker();
                None
            }
            KeyCode::Char('@') => {
                let cur = self.composer.cursor();
                let prev = if cur == 0 {
                    None
                } else {
                    self.composer.text().chars().nth(cur - 1)
                };
                if prev.is_none_or(|c| c.is_whitespace()) {
                    self.trigger_restore = Some(('@', cur));
                    self.open_file_picker();
                } else {
                    self.composer.insert_char('@');
                }
                None
            }
            KeyCode::Char(c) => {
                self.composer.insert_char(c);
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
                        if let Some((li, i)) = menu.entry_at(pos) {
                            if let Some(run) = menu.activate(li, i) {
                                return self.dispatch(run);
                            }
                        } else if self.areas.menubar.contains(pos)
                            && let Some(&(_, _, idx)) = self
                                .areas
                                .menu_title_rects
                                .iter()
                                .find(|(x0, x1, _)| (*x0..*x1).contains(&ev.column))
                        {
                            menu.switch(idx);
                        } else {
                            // Outside click: close (no restore), swallow.
                            self.context_tab = None;
                            return None;
                        }
                    }
                    MouseEventKind::Moved => {
                        menu.hover(pos);
                    }
                    MouseEventKind::ScrollDown => menu.last().wheel(1),
                    MouseEventKind::ScrollUp => menu.last().wheel(-1),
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
                if matches!(ev.kind, MouseEventKind::Moved)
                    && let Some(level) = stack.iter().rposition(|dd| dd.rect().contains(pos))
                {
                    stack.truncate(level + 1);
                    let _ = stack.last_mut().expect("context stack").hover(pos);
                }
                if matches!(ev.kind, MouseEventKind::ScrollDown) {
                    stack.last_mut().expect("context stack").wheel(1);
                }
                if matches!(ev.kind, MouseEventKind::ScrollUp) {
                    stack.last_mut().expect("context stack").wheel(-1);
                }
                if matches!(ev.kind, MouseEventKind::Down(MouseButton::Left)) {
                    // Deepest level with an entry at pos wins; deeper
                    // levels are dropped before that level handles it.
                    let mut found: Option<usize> = None;
                    for (level, dd) in stack.iter().enumerate().rev() {
                        if dd.entry_at(pos).is_some() {
                            found = Some(level);
                            break;
                        }
                    }
                    match found {
                        Some(level) => {
                            stack.truncate(level + 1);
                            let result = stack.last_mut().expect("context stack").click(ev);
                            match result {
                                Some(DropKey::Run(run)) => return self.dispatch(run),
                                Some(DropKey::Open(i)) => {
                                    let entry = stack.last().expect("context stack").entries[i];
                                    stack.push(Dropdown::new(entry.sub.iter()));
                                }
                                _ => {}
                            }
                        }
                        None => {
                            if !stack.iter().any(|dd| dd.rect().contains(pos)) {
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
                    MouseEventKind::Moved => {
                        if let Some(ranked_idx) = picker.item_at(pos) {
                            picker.select(ranked_idx);
                        }
                    }
                    _ => {}
                }
                self.overlay = Overlay::Picker(picker, kind);
                return None;
            }
            Overlay::Usage => {
                // Outside click closes; any other event is swallowed.
                let outside = matches!(ev.kind, MouseEventKind::Down(MouseButton::Left))
                    && self.usage_rect.is_none_or(|r| !r.contains(pos));
                if !outside {
                    self.overlay = Overlay::Usage;
                } else {
                    self.usage_rect = None;
                }
                return None;
            }
            Overlay::Question {
                req_id,
                questions,
                mut idx,
                mut answers,
                hits,
            } => {
                if matches!(ev.kind, MouseEventKind::Down(MouseButton::Left))
                    && let Some(hit) = hits.iter().find(|(r, _)| r.contains(pos)).map(|(_, h)| *h)
                {
                    let last = questions.len().saturating_sub(1);
                    match hit {
                        QHit::Option(opt) => {
                            if let (Some(q), Some(a)) = (questions.get(idx), answers.get_mut(idx)) {
                                q_select(q, a, opt);
                            }
                        }
                        QHit::Other => {
                            if let Some(a) = answers.get_mut(idx) {
                                a.other_active = true;
                            }
                        }
                        QHit::Next => {
                            if idx < last {
                                idx += 1;
                            }
                        }
                        QHit::Back => idx = idx.saturating_sub(1),
                        QHit::Submit => {
                            return self.submit_question(req_id, questions, idx, answers, hits);
                        }
                    }
                }
                self.overlay = Overlay::Question {
                    req_id,
                    questions,
                    idx,
                    answers,
                    hits,
                };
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
                    self.composer.set_text("");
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
                    if let Some(at) = self.composer.char_at(r, pos) {
                        self.composer.set_cursor(at, false);
                        self.composer_drag = true;
                    }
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
                if let Some(tr) = self.areas.transcript_rect
                    && tr.contains(pos)
                    && let Some(live) = self.tabs.active_tab_mut().live_mut()
                {
                    live.sel_set(pos);
                    self.transcript_drag = true;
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
                if self.transcript_drag {
                    if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                        live.sel_extend(pos);
                    }
                } else if self.composer_drag {
                    if let Some(r) = self.areas.composer_rect
                        && let Some(at) = self.composer.char_at(r, pos)
                    {
                        self.composer.set_cursor(at, true);
                    }
                } else if let Drag::Resizing { path } = self.panes.drag.clone() {
                    let node = self.drag_node;
                    self.panes.drag_to(&path, node, ev.column, ev.row);
                }
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.panes.drag = Drag::Idle;
                if self.transcript_drag {
                    self.transcript_drag = false;
                    let sel = self
                        .tabs
                        .active_tab()
                        .live()
                        .and_then(|s| s.selected_text());
                    if let Some(text) = sel.filter(|t| !t.is_empty()) {
                        let n = text.chars().count();
                        self.yank = text.clone();
                        match crate::clip::set(&text) {
                            Ok(()) => self.notice(format!("copied {n} chars")),
                            Err(e) => self.notice(format!("copy failed: {e}")),
                        }
                    }
                } else if self.composer_drag {
                    self.composer_drag = false;
                    if let Some(sel) = self.composer.selected_text() {
                        self.copy_text(sel, "selection");
                    }
                }
                None
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = matches!(ev.kind, MouseEventKind::ScrollDown);
                let pane = self
                    .pane_rects
                    .iter()
                    .find(|r| r.outer.contains(pos))
                    .map(|r| r.id);
                let (pane_id, content) = match pane {
                    Some(id) => {
                        let c = if id == self.panes.focused() {
                            self.focused_content()
                        } else {
                            self.pane_contents
                                .get(&id)
                                .cloned()
                                .unwrap_or(PaneContent::Chat)
                        };
                        (Some(id), c)
                    }
                    None => (Some(self.panes.focused()), self.focused_content()),
                };
                if content != PaneContent::Chat {
                    if let Some(id) = pane_id {
                        let cur = self.pane_scrolls.get(&id).copied().unwrap_or(0);
                        let next = if down {
                            cur.saturating_sub(3)
                        } else {
                            cur.saturating_add(3)
                        };
                        self.pane_scrolls.insert(id, next);
                    }
                } else if let Some(live) = self.tabs.active_tab_mut().live_mut() {
                    live.scroll_by(if down { -3 } else { 3 });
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
        self.maybe_open_question();
    }

    // ---- rendering --------------------------------------------------------

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(
            Block::new().style(Style::new().bg(self.theme.c(self.theme.bg))),
            area,
        );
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
        if self.notice_ttl > 0 {
            self.notice_ttl -= 1;
            if self.notice_ttl == 0 {
                self.notice = None;
            }
        }
        if let Some(live) = self.tabs.active_tab_mut().live_mut() {
            live.tick();
        }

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
                PaneContent::Diff => {
                    let scroll = self.pane_scrolls.get(&r.id).copied().unwrap_or(0);
                    let used = {
                        let text = self.diff_cache.text(&self.cfg.cwd).to_owned();
                        let rows = diff_rows(&text);
                        let theme = &self.theme;
                        render_diff_rows(frame, &rows, scroll, r.outer, theme)
                    };
                    self.pane_scrolls.insert(r.id, used);
                }
                PaneContent::Code { path } => {
                    let scroll = self.pane_scrolls.get(&r.id).copied().unwrap_or(0);
                    let used = {
                        let lines = self.code_cache.lines(&path).to_vec();
                        let theme = &self.theme;
                        render_code_lines(frame, &lines, scroll, r.outer, theme)
                    };
                    self.pane_scrolls.insert(r.id, used);
                }
                PaneContent::Chat => {
                    if is_focused && self.tabs.active_tab().is_home() {
                        let repo_s = self.repo.clone();
                        let branch_s = self.branch.clone();
                        let chips_s = self.chips();
                        let recent_s = self.recent_shown();
                        // composer rect: banner lines + badge + spacer rows.
                        let banner_h = crate::banner::banner_lines(
                            r.outer.width,
                            &self.repo,
                            &self.branch,
                            &self.theme,
                        )
                        .len() as u16;
                        let composer_h = self
                            .composer
                            .height_for(r.outer.width.min(crate::home::COLUMN_MAX_WIDTH));
                        let layout =
                            crate::home::layout(r.outer, banner_h, composer_h, recent_s.len());
                        self.home_rows = layout.recent_rows.clone();
                        self.areas.composer_rect = Some(layout.composer);
                        let view = HomeView {
                            repo: &repo_s,
                            branch: &branch_s,
                            links_synced: self.links_synced,
                            chips: &chips_s,
                            recent: &recent_s,
                            selected: self.home_selected,
                            composer: &self.composer,
                        };
                        render_home(frame, r.outer, &self.theme, &view);
                    } else if let Some(live) = self.tabs.active_tab().live() {
                        // show the composer on any live tab's chat pane,
                        // whatever pane has focus.
                        let theme = &self.theme;
                        let composer = &self.composer;
                        let rect = render_session(frame, r.outer, theme, live, composer, true);
                        if let Some(cr) = rect {
                            self.areas.composer_rect = Some(cr);
                            self.areas.transcript_rect = Some(Rect {
                                height: r.outer.height.saturating_sub(cr.height.saturating_add(2)),
                                ..r.outer
                            });
                        }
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

        self.maybe_open_question();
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
        let usage_lines = if matches!(self.overlay, Overlay::Usage) {
            self.usage_lines()
        } else {
            None
        };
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
            Overlay::Usage => {
                let Some(lines) = usage_lines else {
                    return;
                };
                let theme = self.theme;
                let width = 64u16
                    .min(area.width.saturating_sub(4).max(area.width.min(4)))
                    .min(area.width.max(1));
                let height = ((lines.len() as u16 + 2).min(area.height.max(1))).max(1);
                let rect = Rect {
                    x: area.x + area.width.saturating_sub(width) / 2,
                    y: area.y + area.height.saturating_sub(height) / 2,
                    width,
                    height,
                };
                self.usage_rect = Some(rect);
                frame.render_widget(Clear, rect);
                let block = Block::new()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.purple())
                    .style(Style::new().bg(theme.c(theme.bg_popup)))
                    .title(Line::from(Span::styled(" usage ", theme.purple())));
                let inner = block.inner(rect);
                frame.render_widget(block, rect);
                let last = lines.len().saturating_sub(1);
                let spans: Vec<Line<'static>> = lines
                    .into_iter()
                    .enumerate()
                    .map(|(i, l)| {
                        Line::from(Span::styled(
                            l,
                            if i == last { theme.dim() } else { theme.fg() },
                        ))
                    })
                    .collect();
                frame.render_widget(
                    Paragraph::new(spans).style(Style::new().bg(theme.c(theme.bg_popup))),
                    inner,
                );
            }
            Overlay::Question {
                questions,
                idx,
                answers,
                hits,
                ..
            } => {
                let theme = self.theme;
                render_question(frame, area, &theme, questions, *idx, answers, hits);
            }
        }
    }
}

/// Centered question-card modal. Content lines are built first (hits
/// recorded relative to the content origin) so the modal height fits
/// the current question exactly.
fn render_question(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    questions: &[QuestionInfo],
    idx: usize,
    answers: &[QAnswer],
    hits: &mut Vec<(Rect, QHit)>,
) {
    hits.clear();
    if area.width == 0 || area.height == 0 || questions.is_empty() {
        return;
    }
    let idx = idx.min(questions.len() - 1);
    let q = &questions[idx];
    let empty = QAnswer::default();
    let ans = answers.get(idx).unwrap_or(&empty);
    let width = 68u16
        .min(area.width.saturating_sub(4).max(area.width.min(4)))
        .min(area.width.max(1));
    // Border (2) + padding (1 each side).
    let content_w = width.saturating_sub(4).max(1) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    // (rel_y, rel_x, width, hit)
    let mut rel_hits: Vec<(u16, u16, u16, QHit)> = Vec::new();
    let push_hit =
        |rel_hits: &mut Vec<(u16, u16, u16, QHit)>, y: usize, x: usize, w: usize, h: QHit| {
            rel_hits.push((
                u16::try_from(y).unwrap_or(u16::MAX),
                u16::try_from(x).unwrap_or(u16::MAX),
                u16::try_from(w.max(1)).unwrap_or(u16::MAX),
                h,
            ));
        };

    // Tabs row: "1/3 · 2/3 · …", current emphasized.
    {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for i in 0..questions.len() {
            if i > 0 {
                spans.push(Span::styled(" · ", theme.dim()));
            }
            let style = if i == idx {
                theme.fg().add_modifier(Modifier::BOLD)
            } else {
                theme.dim()
            };
            spans.push(Span::styled(
                format!("{}/{}", i + 1, questions.len()),
                style,
            ));
        }
        lines.push(Line::from(spans));
    }

    for wl in wrap_text(&q.question, content_w) {
        lines.push(Line::from(Span::styled(wl, theme.fg())));
    }

    for (i, (label, desc)) in q.options.iter().enumerate() {
        let selected = ans.selected.contains(&i);
        let marker = if q.multi_select {
            if selected { "(x) " } else { "[ ] " }
        } else if selected {
            "(•) "
        } else {
            "( ) "
        };
        let y = lines.len();
        lines.push(Line::from(vec![
            Span::styled(marker, theme.purple()),
            Span::styled(format!("{}. {label}", i + 1), theme.fg()),
        ]));
        push_hit(&mut rel_hits, y, 0, content_w, QHit::Option(i));
        if !desc.is_empty() {
            let y = lines.len();
            lines.push(Line::from(Span::styled(format!("    {desc}"), theme.dim())));
            push_hit(&mut rel_hits, y, 0, content_w, QHit::Option(i));
        }
    }

    // Other row (pencil). When active the free text is shown inline.
    {
        let y = lines.len();
        let text = if ans.other_active {
            if ans.other.is_empty() {
                "✎ Other: ".to_string()
            } else {
                format!("✎ Other: {}▏", ans.other)
            }
        } else if ans.other.is_empty() {
            "✎ Other".to_string()
        } else {
            format!("✎ Other: {}", ans.other)
        };
        let style = if ans.other_active {
            theme.purple().add_modifier(Modifier::BOLD)
        } else {
            theme.fg()
        };
        lines.push(Line::from(Span::styled(text, style)));
        push_hit(&mut rel_hits, y, 0, content_w, QHit::Other);
    }

    // Buttons row with exact hit rects.
    {
        let y = lines.len();
        let segments: [(&str, QHit, Style); 3] = [
            ("[Back] ", QHit::Back, theme.dim()),
            ("[Next] ", QHit::Next, theme.fg()),
            (
                "[Submit answers]",
                QHit::Submit,
                theme.purple().add_modifier(Modifier::BOLD),
            ),
        ];
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut x = 0usize;
        for (text, hit, style) in segments {
            let w = disp_width(text);
            push_hit(&mut rel_hits, y, x, w, hit);
            spans.push(Span::styled(text.to_string(), style));
            x += w;
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::from(Span::styled(
        trunc_disp(
            "←→ questions · 1-9 select · enter next · Ctrl+Enter submit",
            content_w,
        ),
        theme.dim(),
    )));

    let height = ((lines.len() as u16 + 4).min(area.height)).max(1);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let content = Rect {
        x: rect.x + 2,
        y: rect.y + 2,
        width: rect.width.saturating_sub(4),
        height: rect.height.saturating_sub(4),
    };
    frame.render_widget(Clear, rect);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.purple())
        .style(Style::new().bg(theme.c(theme.bg_popup)))
        .title(Line::from(Span::styled(
            " Harness question ",
            theme.purple(),
        )));
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(lines).style(Style::new().bg(theme.c(theme.bg_popup))),
        content,
    );
    for (ry, rx, rw, hit) in rel_hits {
        if ry < content.height {
            hits.push((
                Rect {
                    x: content.x.saturating_add(rx),
                    y: content.y.saturating_add(ry),
                    width: rw.min(content.width.saturating_sub(rx)),
                    height: 1,
                },
                hit,
            ));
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
            effort: None,
            mode: None,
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
        let mut app = App::new(test_cfg(), 0);
        let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        for c in "abc".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.composer.text(), "abc");
        // A typing run is one undo step in the multiline composer.
        app.on_key(z);
        assert_eq!(app.composer.text(), "");
        app.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "abc");
        // One bulk paste = one undo step.
        app.on_paste("hello world".into());
        assert_eq!(app.composer.text(), "abchello world");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "abc");
        // Backspace is undoable too.
        app.composer.set_text("");
        app.composer.insert_str("xy");
        app.composer.backspace();
        assert_eq!(app.composer.text(), "x");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "xy");
    }

    #[test]
    fn composer_word_move_ctrl_u_selection_backspace_and_redo() {
        let mut app = App::new(test_cfg(), 0);
        app.composer.set_text("hello world");
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(app.composer.cursor(), 6);
        app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(app.composer.cursor(), 11);
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(app.composer.selection(), Some(10..11));
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "hello worl");
        // Ctrl+U clears to line start.
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "");
        // Ctrl+A + Backspace deletes the selection.
        app.composer.set_text("all of it");
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.selection(), Some(0..9));
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "");
        // Ctrl+Z undoes the delete; Ctrl+Shift+Z redoes it.
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "all of it");
        app.on_key(KeyEvent::new(
            KeyCode::Char('Z'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(app.composer.text(), "");
    }

    #[test]
    fn submit_clears_composer_undo() {
        let mut app = live_app();
        app.composer.set_text("hi");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "");
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "", "submit cleared undo history");
    }

    #[test]
    fn at_boundary_and_slash_escape_restore() {
        // a@b types literally (prev char is not whitespace).
        let mut app = App::new(test_cfg(), 0);
        for c in "a@b".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.composer.text(), "a@b");
        assert!(matches!(app.overlay, Overlay::None));
        // " @x": @ at a boundary opens the file picker; Esc restores @.
        let mut app = App::new(test_cfg(), 0);
        app.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Picker(_, PickerKind::File)));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::None));
        assert_eq!(app.composer.text(), " @");
        assert_eq!(app.composer.cursor(), 2);
        // '/' Esc restores /.
        let mut app = App::new(test_cfg(), 0);
        app.on_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(matches!(
            app.overlay,
            Overlay::Picker(_, PickerKind::Command)
        ));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "/");
    }

    #[test]
    fn home_enter_resumes_selected() {
        let mut app = App::new(test_cfg(), 0);
        app.recent = vec![summary("s1", "first"), summary("s2", "second")];
        app.home_selected = 1;
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let tab = app.tabs.active_tab();
        assert!(!tab.is_home());
        assert_eq!(tab.live().unwrap().cfg.resume, Some(SessionId("s2".into())));
    }

    #[test]
    fn ctrl_c_fallbacks_selection_composer_last_agent() {
        // Selection wins.
        let mut app = App::new(test_cfg(), 0);
        app.composer.set_text("hello");
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.yank, "hello");
        assert!(app.notice.as_deref().unwrap_or("").contains("copied"));
        // Whole composer next.
        let mut app = App::new(test_cfg(), 0);
        app.composer.set_text("whole text");
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.yank, "whole text");
        // Last agent item last.
        let mut app = live_app();
        app.tabs
            .active_tab_mut()
            .live_mut()
            .unwrap()
            .items
            .push(Item::Agent("the answer".into()));
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.yank, "the answer");
    }

    #[test]
    fn notice_ttl_clears_after_draws() {
        let mut app = App::new(test_cfg(), 0);
        app.notice("soon gone");
        draw_app(&mut app, 80, 10);
        assert!(app.notice.is_some());
        for _ in 0..70 {
            draw_app(&mut app, 80, 10);
        }
        assert_eq!(app.notice, None, "TTL expired");
    }

    #[test]
    fn f10_folds_at_narrow_width() {
        let mut app = App::new(test_cfg(), 0);
        app.areas.menubar = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 1,
        };
        app.on_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
        match &app.overlay {
            Overlay::Menu(m) => assert_eq!(m.bar, Bar::Folded),
            _ => panic!("expected folded menu"),
        }
    }

    #[test]
    fn pane_wheel_adjusts_code_pane_scroll() {
        let mut app = App::new(test_cfg(), 0);
        let path =
            std::env::temp_dir().join(format!("everycode-pane-test-{}.txt", std::process::id()));
        std::fs::write(
            &path,
            (0..50).map(|i| format!("line{i}\n")).collect::<String>(),
        )
        .unwrap();
        let id = app.panes.split_current();
        app.pane_contents
            .insert(id, PaneContent::Code { path: path.clone() });
        draw_app(&mut app, 80, 20);
        let rect = app
            .pane_rects
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.outer)
            .expect("code pane rect");
        let pos = (rect.x + 2, rect.y + 2);
        app.on_mouse(mouse(MouseEventKind::ScrollUp, pos.0, pos.1));
        assert_eq!(app.pane_scrolls.get(&id).copied(), Some(3));
        app.on_mouse(mouse(MouseEventKind::ScrollDown, pos.0, pos.1));
        assert_eq!(app.pane_scrolls.get(&id).copied(), Some(0));
        app.on_mouse(mouse(MouseEventKind::ScrollDown, pos.0, pos.1));
        assert_eq!(app.pane_scrolls.get(&id).copied(), Some(0), "clamped at 0");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn close_tab_stops_live_session() {
        let mut app = App::new(test_cfg(), 0);
        let (mut live, _sent, calls) =
            crate::session_view::tests::live_with_calls(Default::default());
        live.ensure_started().unwrap();
        app.tabs.push(Tab {
            title: "live".into(),
            pinned: false,
            kind: TabKind::Live(Box::new(live)),
        });
        app.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert!(
            calls.lock().unwrap().iter().any(|c| c == "stop"),
            "stop recorded on Ctrl+W close"
        );
        assert_eq!(app.tabs.tabs.len(), 1);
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
            effort: None,
            mode: None,
            seed_prompt: None,
        };
        let mut app = App::new(cfg, 0);
        app.composer.set_text("hello there");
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
        // The "/harness …" row of the centered picker (rendered):
        // clicking it submits and opens the harness picker. Locate the
        // row in the buffer (picker height depends on item count).
        let (row_y, col_x) = {
            let buf = term.backend().buffer().clone();
            let w = buf.area().width as usize;
            let mut found = (9u16, 20u16);
            'outer: for y in 0..buf.area().height {
                let line: String = (0..w)
                    .map(|x| buf.content()[y as usize * w + x].symbol())
                    .collect();
                if let Some(x) = line.find("/harness") {
                    found = (y, x as u16);
                    break 'outer;
                }
            }
            found
        };
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            col_x + 2,
            row_y,
        ));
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
        app.composer.set_text("hello");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(scroll(&app), 0, "sending a prompt resets scroll");
    }

    #[test]
    fn composer_click_places_cursor_clamped() {
        let mut app = App::new(test_cfg(), 0);
        app.composer.set_text("hello world");
        app.areas.composer_rect = Some(Rect {
            x: 10,
            y: 5,
            width: 20,
            height: 3,
        });
        for (x, want) in [(14u16, 3usize), (11, 0), (28, 11)] {
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, 6));
            assert_eq!(app.composer.cursor(), want, "click x={x}");
            assert!(app.composer_drag, "down in composer starts drag");
            app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, 6));
        }
        // Right border cell: char_at is None, cursor stays.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 29, 6));
        assert_eq!(app.composer.cursor(), 11);
    }

    #[test]
    fn composer_drag_selects_and_copies_on_up() {
        let mut app = App::new(test_cfg(), 0);
        app.composer.set_text("hello world");
        app.areas.composer_rect = Some(Rect {
            x: 10,
            y: 5,
            width: 20,
            height: 3,
        });
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 11, 6));
        app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 15, 6));
        app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 15, 6));
        assert_eq!(app.yank, "hell");
        assert!(app.notice.as_deref().unwrap_or("").contains("copied"));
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
        // Alt+T answers Always.
        let mut app = live_app();
        app.tabs.active_tab_mut().live_mut().unwrap().fold(
            ec_harness::HarnessEvent::ApprovalRequest {
                id: "a9".into(),
                title: "run it?".into(),
                options: vec!["once".into()],
            },
        );
        app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        let live = app.tabs.active_tab().live().unwrap();
        assert!(live.items.iter().any(|i| matches!(
            i,
            Item::Approval {
                resolved: Some(d),
                ..
            } if d == "always"
        )));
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
        app.composer.set_text(&"n".repeat(80));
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

    #[allow(clippy::type_complexity)]
    fn app_with_calls() -> (
        App,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let (live, sent, calls) = crate::session_view::tests::live_with_calls(Default::default());
        let mut app = App::new(test_cfg(), 0);
        app.tabs.active_tab_mut().kind = TabKind::Live(Box::new(live));
        app.tabs.active_tab_mut().title = "work".into();
        (app, sent, calls)
    }

    fn draw_text(app: &mut App, w: u16, h: u16) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn catalog_pickers_live_tab_and_mode_submit_rejects_unmapped() {
        let mut app = live_app();
        {
            let live = app.tabs.active_tab_mut().live_mut().unwrap();
            live.fold(ec_harness::HarnessEvent::Catalog {
                models: vec![ec_harness::ModelInfo {
                    id: "m1".into(),
                    label: "Model One".into(),
                }],
                modes: vec!["weird-mode".into()],
                commands: vec![ec_harness::CommandInfo {
                    name: "deploy".into(),
                    description: "ship it".into(),
                }],
                config_options: vec![],
            });
            live.cfg.model = Some("current-x".into());
        }
        app.open_model_picker();
        match &app.overlay {
            Overlay::Picker(p, PickerKind::Model) => {
                let values: Vec<&str> = p.items.iter().map(|i| i.value.as_str()).collect();
                assert_eq!(values, ["", "m1", "current-x"]);
                assert_eq!(p.items[1].label, "Model One");
            }
            _ => panic!("expected model picker"),
        }
        app.overlay = Overlay::None;
        app.open_mode_picker();
        match &app.overlay {
            Overlay::Picker(p, PickerKind::Mode) => {
                assert_eq!(p.items.len(), 2);
                assert_eq!(p.items[0].value, "");
                assert_eq!(p.items[1].value, "weird-mode");
            }
            _ => panic!("expected mode picker"),
        }
        // Selecting the advertised native mode mirrors it verbatim.
        if let Overlay::Picker(p, _) = &mut app.overlay {
            p.selected = 1;
        }
        let _ = app.picker_submit();
        assert_eq!(app.notice.as_deref(), Some("mode: weird-mode"));
        assert!(matches!(app.overlay, Overlay::None));
        app.open_command_picker();
        match &app.overlay {
            Overlay::Picker(p, PickerKind::Command) => {
                assert!(
                    p.items
                        .iter()
                        .any(|i| i.value == "/deploy" && i.label == "/deploy"),
                    "catalog command appended: {:?}",
                    p.items.iter().map(|i| &i.value).collect::<Vec<_>>()
                );
            }
            _ => panic!("expected command picker"),
        }
    }

    #[test]
    fn usage_modal_opens_renders_context_bar_and_esc_closes() {
        let mut app = live_app();
        {
            let live = app.tabs.active_tab_mut().live_mut().unwrap();
            live.fold(ec_harness::HarnessEvent::Usage(ec_harness::UsageSnapshot {
                prompt_tokens: 100,
                completion_tokens: 50,
                cached_tokens: 10,
                cache_write_tokens: 5,
                cost_usd: Some(0.01),
                context_window: Some(1000),
                context_used: Some(250),
            }));
            live.fold(ec_harness::HarnessEvent::RateLimits {
                windows: vec![ec_harness::RateWindow {
                    label: "5h".into(),
                    used_percent: 42.0,
                    resets_at: Some("soon".into()),
                }],
            });
        }
        app.composer.set_text("/usage");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Usage), "usage modal opens");
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("250 / 1000 (25%)"), "context line:\n{text}");
        assert!(text.contains("█████"), "context bar:\n{text}");
        assert!(text.contains("5h"), "rate window:\n{text}");
        assert!(text.contains("esc close"), "footer:\n{text}");
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::None), "esc closes");
        // No live session: existing notice fallback.
        let mut home = App::new(test_cfg(), 0);
        home.composer.set_text("/usage");
        home.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(home.overlay, Overlay::None));
        assert_eq!(home.notice.as_deref(), Some("no live session on this tab"));
    }

    #[test]
    fn compact_fork_rewind_dispatch_to_live() {
        let (mut app, _sent, calls) = app_with_calls();
        let _ = app.handle_slash("/compact");
        assert!(calls.lock().unwrap().iter().any(|c| c == "compact"));
        assert_eq!(app.notice.as_deref(), Some("compacting…"));
        let _ = app.handle_slash("/rewind 2");
        assert!(calls.lock().unwrap().iter().any(|c| c == "rollback:2"));
        let tabs_before = app.tabs.tabs.len();
        let _ = app.handle_slash("/fork");
        assert!(calls.lock().unwrap().iter().any(|c| c == "fork"));
        assert_eq!(app.tabs.tabs.len(), tabs_before + 1);
        let forked = app.tabs.active_tab();
        assert!(forked.title.ends_with("(fork)"), "title: {}", forked.title);
        assert_eq!(
            forked.live().unwrap().cfg.kind,
            ec_harness::HarnessId::Claude,
            "fork opens on the same harness"
        );
    }

    #[test]
    fn busy_submit_steers_and_unknown_slash_forwards() {
        let (mut app, sent, calls) = app_with_calls();
        app.tabs
            .active_tab_mut()
            .live_mut()
            .unwrap()
            .fold(ec_harness::HarnessEvent::Text {
                text: "working".into(),
            });
        assert!(app.tabs.active_tab().live().unwrap().busy);
        app.composer.set_text("steer this");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "steer:steer this"),
            "steer recorded: {:?}",
            calls.lock().unwrap()
        );
        assert_eq!(app.notice.as_deref(), Some("steered"));
        assert!(
            app.tabs
                .active_tab()
                .live()
                .unwrap()
                .items
                .iter()
                .any(|i| matches!(i, Item::User(t) if t == "steer this"))
        );
        sent.lock().unwrap().clear();
        // Idle the turn first (while busy, submit() queues by design).
        app.tabs
            .active_tab_mut()
            .live_mut()
            .unwrap()
            .fold(ec_harness::HarnessEvent::Done { stop: "end".into() });
        let _ = app.handle_slash("/bogus hello");
        assert!(
            sent.lock().unwrap().iter().any(|t| t == "/bogus hello"),
            "unknown slash forwarded as prompt: {:?}",
            sent.lock().unwrap()
        );
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("forwarded /bogus"),
            "{:?}",
            app.notice
        );
        // Home tab: unknown slash stays a notice, nothing sent.
        let mut home = App::new(test_cfg(), 0);
        let _ = home.handle_slash("/bogus");
        assert!(
            home.notice
                .as_deref()
                .unwrap_or("")
                .contains("unknown command")
        );
    }

    #[test]
    fn slash_clear_live_and_home_and_diff_toggles() {
        let mut app = live_app();
        app.tabs
            .active_tab_mut()
            .live_mut()
            .unwrap()
            .items
            .push(Item::Agent("hi".into()));
        let _ = app.handle_slash("/clear");
        assert!(app.tabs.active_tab().live().unwrap().items.is_empty());
        let mut home = App::new(test_cfg(), 0);
        home.composer.set_text("draft");
        let _ = home.handle_slash("/clear");
        assert_eq!(home.composer.text(), "");
        let _ = home.handle_slash("/diff");
        assert_eq!(home.focused_content(), PaneContent::Diff);
    }

    #[test]
    fn builtin_mcp_login_notices_and_doctor_writes_report() {
        let mut app = App::new(test_cfg(), 0);
        let _ = app.handle_slash("/mcp");
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("MCP is configured in the harness itself"),
            "{:?}",
            app.notice
        );
        let _ = app.handle_slash("/login");
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("acp: managed by the agent binary"),
            "test_cfg harness is acp: {:?}",
            app.notice
        );
        // Doctor writes <cwd>/.everycode/scratch/doctor.md (no git root
        // under the temp dir, so cwd is the fallback root).
        let root =
            std::env::temp_dir().join(format!("everycode-doctor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        app.cfg.cwd = root.clone();
        let _ = app.handle_slash("/doctor");
        let path = root.join(".everycode/scratch/doctor.md");
        let report = std::fs::read_to_string(&path).expect("doctor report written");
        assert!(report.starts_with("# everycode doctor"), "{report}");
        assert!(report.contains("harnesses:"), "{report}");
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("doctor report →"),
            "{:?}",
            app.notice
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skills_picker_inserts_skill_token() {
        let root =
            std::env::temp_dir().join(format!("everycode-skills-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".everycode/skills/myskill")).unwrap();
        let mut app = App::new(test_cfg(), 0);
        app.cfg.cwd = root.clone();
        let _ = app.handle_slash("/skills");
        match &mut app.overlay {
            Overlay::Picker(p, PickerKind::SkillInsert) => {
                let pos = p
                    .ranked
                    .iter()
                    .position(|&i| p.items[i].value == "myskill")
                    .expect("myskill listed");
                p.select(pos);
            }
            _ => panic!("expected skills picker"),
        }
        let _ = app.picker_submit();
        assert!(
            app.composer.text().contains("@skill:myskill "),
            "composer: {:?}",
            app.composer.text()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn question(id: &str, header: &str, options: Vec<(&str, &str)>) -> ec_harness::HarnessEvent {
        ec_harness::HarnessEvent::UserInputRequest {
            id: id.into(),
            questions: vec![ec_harness::QuestionInfo {
                header: header.into(),
                question: "Which one?".into(),
                options: options
                    .into_iter()
                    .map(|(l, d)| (l.to_string(), d.to_string()))
                    .collect(),
                multi_select: false,
            }],
        }
    }

    #[test]
    fn question_card_auto_open_digit_enter_submit_and_esc_dismiss() {
        let (live, _sent, calls) = crate::session_view::tests::live_with_calls(Default::default());
        let mut app = App::new(test_cfg(), 0);
        app.tabs.active_tab_mut().kind = TabKind::Live(Box::new(live));
        app.tabs.active_tab_mut().live_mut().unwrap().fold(
            ec_harness::HarnessEvent::UserInputRequest {
                id: "q1".into(),
                questions: vec![
                    ec_harness::QuestionInfo {
                        header: "Pick".into(),
                        question: "Which one?".into(),
                        options: vec![("a".into(), "Alpha".into()), ("b".into(), "Beta".into())],
                        multi_select: false,
                    },
                    ec_harness::QuestionInfo {
                        header: "Second".into(),
                        question: "And this?".into(),
                        options: vec![("x".into(), String::new()), ("y".into(), String::new())],
                        multi_select: false,
                    },
                ],
            },
        );
        app.drain_events();
        assert!(
            matches!(&app.overlay, Overlay::Question { req_id, .. } if req_id == "q1"),
            "question card auto-opens"
        );
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("Harness question"), "card header:\n{text}");
        // Digit 2 selects option b; Enter advances; digit 1; Enter submits.
        app.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        match &app.overlay {
            Overlay::Question { answers, .. } => {
                assert_eq!(answers[0].selected, vec![1]);
            }
            _ => panic!("card stays open after select"),
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match &app.overlay {
            Overlay::Question { idx, .. } => assert_eq!(*idx, 1, "enter advances"),
            _ => panic!("card stays open after advance"),
        }
        app.on_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::None), "submit closes");
        let recorded = calls.lock().unwrap().clone();
        let resp = recorded
            .iter()
            .find(|c| c.starts_with("respond_user_input:q1:"))
            .expect("respond_user_input called");
        assert!(resp.contains("\"selected\":[\"b\"]"), "json: {resp}");
        assert!(resp.contains("\"selected\":[\"x\"]"), "json: {resp}");
        // Esc dismiss: a fresh request opens, Esc closes and it stays
        // closed for the same id across drain/draw.
        app.tabs.active_tab_mut().live_mut().unwrap().fold(question(
            "q2",
            "Again",
            vec![("a", "")],
        ));
        app.drain_events();
        assert!(matches!(
            &app.overlay,
            Overlay::Question { req_id, .. } if req_id == "q2"
        ));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::None));
        assert_eq!(app.question_dismissed.as_deref(), Some("q2"));
        assert!(
            app.notice.as_deref().unwrap_or("").contains("dismissed"),
            "{:?}",
            app.notice
        );
        app.drain_events();
        assert!(matches!(app.overlay, Overlay::None), "no reopen same id");
        draw_app(&mut app, 100, 30);
        assert!(matches!(app.overlay, Overlay::None), "draw does not reopen");
    }

    #[test]
    fn transcript_drag_selection_auto_copies_and_ctrl_c_prefers_it() {
        let mut app = live_app();
        {
            let live = app.tabs.active_tab_mut().live_mut().unwrap();
            live.items.push(Item::User("hello world".into()));
            live.items.push(Item::Agent("foo\nbar baz".into()));
        }
        draw_app(&mut app, 60, 14);
        // Bottom-up chat anchors short transcripts above the composer; read
        // the recorded user row y and drag down 3 rows to "bar".
        let user_y = app
            .tabs
            .active_tab()
            .live()
            .unwrap()
            .vis_lines
            .borrow()[0]
            .rect
            .y;
        app.composer.set_text("composer text");
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 9, user_y));
        app.on_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            user_y + 3,
        ));
        assert_eq!(
            app.tabs
                .active_tab()
                .live()
                .unwrap()
                .selected_text()
                .as_deref(),
            Some("world\nfoo\nbar")
        );
        // Ctrl+C prefers the transcript selection over the composer.
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.yank, "world\nfoo\nbar");
        // Mouse-up auto-copies with the "copied N chars" notice.
        app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 4, 5));
        assert_eq!(app.yank, "world\nfoo\nbar");
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("copied 13 chars"),
            "{:?}",
            app.notice
        );
    }

    #[test]
    fn menubar_title_click_switches_outside_closes_wheel_scrolls() {
        let mut app = App::new(test_cfg(), 0);
        draw_app(&mut app, 100, 24);
        app.on_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
        assert!(matches!(&app.overlay, Overlay::Menu(m) if m.menu == 0));
        // Click another bar title: switch menu, stay open.
        let (x0, _, _) = app.areas.menu_title_rects[1];
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x0 + 1, 0));
        assert!(
            matches!(&app.overlay, Overlay::Menu(m) if m.menu == 1),
            "title click switches menu"
        );
        // Outside click: closes and is swallowed (no tab switch etc.).
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 90, 20));
        assert!(matches!(app.overlay, Overlay::None), "outside click closes");
        // Wheel over the open menu scrolls its dropdown.
        app.on_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
        let before = match &app.overlay {
            Overlay::Menu(m) => m.levels()[0].item,
            _ => panic!("menu open"),
        };
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 10, 10));
        match &app.overlay {
            Overlay::Menu(m) => {
                assert!(
                    m.levels()[0].item > before,
                    "wheel moved selection {} -> {}",
                    before,
                    m.levels()[0].item
                );
            }
            _ => panic!("menu survives wheel"),
        }
    }

    #[test]
    fn context_parent_level_click_truncates_and_activates() {
        let mut app = app_with_titles(&["alpha"]);
        draw_app(&mut app, 100, 24);
        let r = app.areas.tab_rects[0].1;
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Right),
            r.x + 1,
            r.y,
        ));
        assert!(matches!(app.overlay, Overlay::Context { .. }));
        // Open the "Hand off…" submenu (3rd index after New/Rename/Pin).
        for _ in 0..3 {
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match &app.overlay {
            Overlay::Context { stack, .. } => assert_eq!(stack.len(), 2, "submenu open"),
            _ => panic!("context open"),
        }
        let tabs_before = app.tabs.tabs.len();
        draw_app(&mut app, 100, 24); // populate level rects/hits
        let parent_first = match &app.overlay {
            Overlay::Context { stack, .. } => {
                let rect = stack[0].rect();
                (rect.x + 2, rect.y + 1)
            }
            _ => panic!("context open"),
        };
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            parent_first.0,
            parent_first.1,
        ));
        assert_eq!(
            app.tabs.tabs.len(),
            tabs_before + 1,
            "parent entry (New tab) activated"
        );
        assert!(matches!(app.overlay, Overlay::None));
    }

    #[test]
    fn picker_moved_hover_selects_row() {
        let mut app = App::new(test_cfg(), 0);
        app.open_command_picker();
        // Locate the "/model" row in the rendered buffer (row by row).
        let (y, x) = {
            use ratatui::{Terminal, backend::TestBackend};
            let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let buf = term.backend().buffer().clone();
            let w = buf.area().width as usize;
            let mut found = None;
            for row_y in 0..buf.area().height {
                let line: String = (0..w)
                    .map(|cx| buf.content()[row_y as usize * w + cx].symbol())
                    .collect();
                if let Some(cx) = line.find("/model") {
                    found = Some((row_y, cx as u16));
                    break;
                }
            }
            found.expect("/model row rendered")
        };
        app.on_mouse(mouse(MouseEventKind::Moved, x + 2, y));
        match &app.overlay {
            Overlay::Picker(p, PickerKind::Command) => {
                assert_eq!(
                    p.selected_item().map(|it| it.value.as_str()),
                    Some("/model"),
                    "hover selects the row under the pointer"
                );
            }
            _ => panic!("picker stays open on hover"),
        }
    }

    #[test]
    fn command_space_hands_off_to_composer_for_args() {
        let mut app = App::new(test_cfg(), 0);
        for c in "/harness".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(matches!(
            app.overlay,
            Overlay::Picker(_, PickerKind::Command)
        ));
        app.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::None), "picker hands off");
        assert_eq!(app.composer.text(), "/harness ");
        // Typing the argument and Enter now reaches handle_slash intact.
        for c in "codex".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.cfg.harness, HarnessId::Codex);
    }
}
