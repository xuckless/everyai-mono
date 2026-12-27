//! The application: every open session, what is shown over them, and what
//! each [`Action`] does. Keys and mouse are in `input`, drawing in `view`.

use crate::action::{Action, BINDINGS, COMMANDS, TYPING_KEYS, command, keys_for};
use crate::ask::{Ask, Reply};
use crate::board::{Board, order};
use crate::composer::Composer;
use crate::diff::tally;
use crate::info::Info;
use crate::jobs::{Done, Jobs, TabId, probe};
use crate::menubar::Menu;
use crate::panel::{Panel, View, session_changes};
use crate::picker::{Picker, PickerItem};
use crate::rail::Rail;
use crate::session::{Attention, Item, Queue, Request, Session, merge_catalog};
use crate::tab::{Focus, Stage, Tab};
use crate::text::{ago, clip, count, plural};
use crate::theme::Theme;
use crate::{Config, clip as clipboard, git};
use ec_context::{
    Handoff, HarnessId, Prefs, RecallQuery, SessionSummary, Store, StoreDir, SyncAction,
    SyncOptions, detect_harnesses, handoff_packet, project_files, read_history, recall, skills,
    sync,
};
use ec_harness::{
    Catalog, HarnessAdapter, HarnessError, Origin, SessionConfig, SessionId, TodoStatus,
};
use ratatui::layout::{Position, Rect};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Factory = Arc<dyn Fn(HarnessId, Option<&str>) -> Box<dyn HarnessAdapter> + Send + Sync>;

/// Work only the main loop can do: it owns the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Edit(PathBuf, Option<u32>),
    /// Write the current prompt in the editor.
    Draft,
    /// Run a command in the foreground.
    Run(Vec<String>),
    /// Tell the user outside the window.
    Notify(String),
}

/// What an open picker is choosing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Harness,
    Handoff,
    Review,
    Model,
    Effort,
    Mode,
    View,
    Attach,
    Skill,
    Session,
    Palette,
}

pub enum Modal {
    Menu(Menu),
    Pick(Picker, Pick),
    Info(Info),
    Board(Board),
    /// One line to type, at the top of the conversation.
    Line(Box<Composer>, LineFor),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineFor {
    Rename(TabId),
    Find { missed: bool },
}

/// What a context menu was opened on, until its action has run.
#[derive(Debug, Clone, Default)]
pub struct Context {
    pub tab: Option<TabId>,
    pub entry: Option<usize>,
    pub file: Option<(PathBuf, Option<u32>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Known {
    Asking,
    Ready(Catalog),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Bad,
}

pub struct Toast {
    pub text: String,
    pub tone: Tone,
    until: Instant,
}

/// What a click on a drawn area does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Act(Action),
    Menu(usize),
    Tab(usize),
    CloseTab(usize),
    Rail,
    Transcript,
    Panel,
    Divider,
    Composer,
    /// A row of the open approval or question.
    Choice(usize),
    Ask,
    SendQueued(usize),
    DropQueued(usize),
    Recent(usize),
    Toggle(HarnessId),
    Isolate,
    Todos,
    ToEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    None,
    Transcript { moved: bool },
    Composer,
    Divider,
}

/// Sessions kept for "reopen closed tab".
const CLOSED_MAX: usize = 20;
const TOAST: Duration = Duration::from_secs(5);
/// How long a second press counts as the confirmation of the first.
const CONFIRM: Duration = Duration::from_secs(3);
const RECENT: usize = 6;

pub struct App {
    pub theme: Theme,
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub store: Store,
    pub prefs: Prefs,
    make: Factory,
    pub jobs: Jobs,

    pub tabs: Vec<Tab>,
    pub active: usize,
    closed: Vec<Tab>,
    next_id: TabId,

    pub modal: Option<Modal>,
    pub context: Context,
    pub toast: Option<Toast>,
    /// An action waiting for its second press.
    armed: Option<(Action, Instant)>,

    pub branches: HashMap<PathBuf, Option<String>>,
    pub files: HashMap<PathBuf, Vec<String>>,
    pub installed: Option<Vec<HarnessId>>,
    pub recent: Vec<SessionSummary>,
    /// Behind the open session picker.
    found: Vec<SessionSummary>,
    pub catalogs: HashMap<HarnessId, Known>,
    /// Prompts sent, oldest first.
    pub prompts: Vec<String>,

    pub rail: Rail,
    pub show_rail: bool,
    pub todos_open: bool,
    /// The side panel's share of the width, in percent.
    pub panel_share: u16,

    /// Clickable areas of the last frame; later ones are on top.
    pub hits: Vec<(Rect, Target)>,
    pub hover: Option<Target>,
    pub drag: Drag,
    pub focused: bool,
    pub started: Instant,
    pub effects: Vec<Effect>,
    pub quit: bool,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl App {
    pub fn new(cfg: Config, theme: Theme, make: Factory) -> Self {
        let store = Store::resolve(&cfg.home, &cfg.cwd);
        let mut prefs = Prefs::load(&store.global);
        let kind = cfg
            .harness
            .or(prefs.last_harness)
            .unwrap_or(HarnessId::Claude);
        let mut own = prefs.harness(kind);
        for (saved, given) in [
            (&mut own.model, cfg.overrides.model),
            (&mut own.effort, cfg.overrides.effort),
            (&mut own.mode, cfg.overrides.mode),
            (&mut own.binary, cfg.overrides.binary),
        ] {
            if given.is_some() {
                *saved = given;
            }
        }
        // In memory only: a flag is for this run.
        prefs.set_harness(kind, own);
        let mut app = Self {
            theme,
            home: cfg.home,
            cwd: cfg.cwd.clone(),
            store,
            prefs,
            make,
            jobs: Jobs::default(),
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            next_id: 0,
            modal: None,
            context: Context::default(),
            toast: None,
            armed: None,
            branches: HashMap::new(),
            files: HashMap::new(),
            installed: None,
            recent: Vec::new(),
            found: Vec::new(),
            catalogs: HashMap::new(),
            prompts: Vec::new(),
            rail: Rail::new(),
            show_rail: true,
            todos_open: false,
            panel_share: 45,
            hits: Vec::new(),
            hover: None,
            drag: Drag::None,
            focused: true,
            started: Instant::now(),
            effects: Vec::new(),
            quit: false,
        };
        let origin = cfg
            .resume
            .map_or(Origin::New, |id| Origin::Resume(SessionId(id)));
        app.open(kind, cfg.cwd, origin);
        app.begin(cfg.sync);
        if let Some(prompt) = cfg.prompt {
            app.tab().composer.set_text(&prompt);
            app.send();
        }
        app
    }

    /// Start-up work, all of it in the background.
    fn begin(&mut self, link: bool) {
        let home = self.home.clone();
        self.jobs.spawn(move || {
            Done::Installed(
                detect_harnesses(&home, None)
                    .into_iter()
                    .filter(|d| d.present)
                    .map(|d| d.id)
                    .collect(),
            )
        });
        let (home, cwd) = (self.home.clone(), self.cwd.clone());
        self.jobs.spawn(move || {
            Done::Recent(recall(
                &home,
                &RecallQuery {
                    project: Some(&cwd),
                    limit: RECENT,
                    ..Default::default()
                },
            ))
        });
        if link {
            self.link(false);
        }
        if let Origin::Resume(id) = self.tab().session.cfg.origin.clone() {
            let (home, kind, tab) = (
                self.home.clone(),
                self.tab().session.cfg.kind,
                self.tab().id,
            );
            self.tab().stage = Stage::Loading;
            self.jobs.spawn(move || {
                let q = RecallQuery {
                    harness: Some(kind),
                    limit: usize::MAX,
                    ..Default::default()
                };
                let found = recall(&home, &q).into_iter().find(|s| s.session_id == id.0);
                Done::History(
                    tab,
                    found.map_or_else(
                        || Err(format!("no {} session {id} on this computer", kind.label())),
                        |s| read_history(&s).map_err(|e| e.to_string()),
                    ),
                )
            });
        }
    }

    fn link(&self, say: bool) {
        let store = self.store.clone();
        self.jobs.spawn(move || {
            let report = sync(&store, SyncOptions::default());
            let n = |a| report.count(a);
            let (made, conflicts, errors) = (
                n(SyncAction::Created),
                n(SyncAction::Conflict),
                n(SyncAction::Error),
            );
            if errors > 0 {
                Done::Fail(format!(
                    "{} couldn't be linked. /doctor says why.",
                    plural(errors, "item")
                ))
            } else if say || made > 0 {
                let extra = if conflicts > 0 {
                    format!(", {} left alone", plural(conflicts, "conflict"))
                } else {
                    String::new()
                };
                Done::Say(format!(
                    "{} linked, {} already right{extra}",
                    made,
                    n(SyncAction::Ok)
                ))
            } else {
                Done::Say(String::new())
            }
        });
    }

    // ---- tabs ----------------------------------------------------------------

    pub fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn cur(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn config(&self, kind: HarnessId, cwd: PathBuf, origin: Origin) -> SessionConfig {
        let own = self.prefs.harness(kind);
        SessionConfig {
            origin,
            model: own.model,
            effort: own.effort,
            mode: own.mode,
            binary: own.binary,
            ..SessionConfig::new(kind, cwd)
        }
    }

    fn session(&self, kind: HarnessId, cwd: PathBuf, origin: Origin) -> Session {
        let cfg = self.config(kind, cwd, origin);
        Session::new((self.make)(kind, cfg.binary.as_deref()), cfg)
    }

    /// A new tab in front. Returns its index.
    pub fn open(&mut self, kind: HarnessId, cwd: PathBuf, origin: Origin) -> usize {
        let session = self.session(kind, cwd.clone(), origin);
        self.next_id += 1;
        self.tabs.push(Tab::new(self.next_id, session));
        self.active = self.tabs.len() - 1;
        self.look_up_branch(cwd);
        self.ask_catalog(kind);
        self.active
    }

    pub fn look_up_branch(&mut self, dir: PathBuf) {
        self.jobs.spawn(move || {
            let branch = git::branch(&dir);
            Done::Branch(dir, branch)
        });
    }

    pub fn go(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            self.modal = None;
            self.drag = Drag::None;
            let cwd = self.cur().session.cfg.cwd.clone();
            self.look_up_branch(cwd);
        }
    }

    /// The next agent in the order the rail shows.
    fn step_tab(&mut self, by: isize) {
        let order = order(&self.cards());
        let at = order.iter().position(|i| *i == self.active).unwrap_or(0) as isize;
        let n = order.len() as isize;
        self.go(order[(at + by).rem_euclid(n) as usize]);
    }

    fn close(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let title = self.tabs[i].title();
        if self.tabs[i].session.working()
            && !self.confirmed(
                Action::CloseTab,
                &format!(
                    "“{}” is still working. Close again to stop it.",
                    clip(&title, 30)
                ),
            )
        {
            return;
        }
        let mut tab = self.tabs.remove(i);
        let cfg = &tab.session.cfg;
        let fresh = (self.make)(cfg.kind, cfg.binary.as_deref());
        let mut old = tab.session.detach(fresh);
        std::thread::spawn(move || old.stop());
        if !tab.is_blank() {
            self.closed.push(tab);
            if self.closed.len() > CLOSED_MAX {
                self.closed.remove(0);
            }
        }
        if self.active > i || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.open(
                self.prefs.last_harness.unwrap_or(HarnessId::Claude),
                self.cwd.clone(),
                Origin::New,
            );
        }
    }

    /// True on the second press in a row; the first explains itself.
    pub fn confirmed(&mut self, action: Action, why: &str) -> bool {
        if self
            .armed
            .take()
            .is_some_and(|(a, at)| a == action && at.elapsed() < CONFIRM)
        {
            self.toast = None;
            return true;
        }
        self.armed = Some((action, Instant::now()));
        self.say(why);
        false
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.show(text.into(), Tone::Plain);
    }

    pub fn fail(&mut self, text: impl Into<String>) {
        self.show(text.into(), Tone::Bad);
    }

    fn show(&mut self, text: String, tone: Tone) {
        if !text.is_empty() {
            self.toast = Some(Toast {
                text,
                tone,
                until: Instant::now() + TOAST,
            });
        }
    }

    fn check(&mut self, result: Result<(), HarnessError>) -> bool {
        match result {
            Ok(()) => true,
            Err(e) => {
                self.fail(e.to_string());
                false
            }
        }
    }

    /// Stop every harness, side by side.
    pub fn shut_down(&mut self) {
        std::thread::scope(|s| {
            for tab in &mut self.tabs {
                s.spawn(|| tab.session.shut_down());
            }
        });
    }

    // ---- sending -------------------------------------------------------------

    /// Send what is in the input.
    pub fn send(&mut self) {
        let text = self.cur().composer.text().trim().to_owned();
        if text.is_empty() {
            return self.send_nothing();
        }
        if let Some(rest) = text.strip_prefix('/')
            && self.slash(rest)
        {
            return;
        }
        let text = text
            .strip_prefix("//")
            .map_or_else(|| text.clone(), |t| format!("/{t}"));
        if self.cur().is_blank() && (self.cur().isolate || !self.cur().also.is_empty()) {
            return self.launch(text);
        }
        self.deliver(self.active, text);
    }

    /// Enter on an empty input: go on with what is waiting.
    fn send_nothing(&mut self) {
        let tab = self.tab();
        if tab.session.queue_state == Queue::Held && !tab.session.queue.is_empty() {
            let sent = tab.session.send_queued_now(0);
            self.check(sent);
        } else if tab.session.seed.is_some() {
            self.deliver(
                self.active,
                "Go on from where the last session stopped.".into(),
            );
        }
    }

    /// Give `text` to tab `i`; if it can't go out it is back in the input.
    fn deliver(&mut self, i: usize, text: String) {
        let tab = &mut self.tabs[i];
        if tab.stage != Stage::Ready {
            tab.composer.set_text(&text);
            return self.say("One moment, this session is still being prepared.");
        }
        match tab.session.submit(&text) {
            Ok(()) => {
                tab.composer.set_text("");
                tab.complete = None;
                tab.past = None;
                tab.transcript.to_end();
                let kind = tab.session.cfg.kind;
                if self.prompts.last() != Some(&text) {
                    self.prompts.push(text);
                }
                if self.prefs.last_harness != Some(kind) {
                    self.prefs.last_harness = Some(kind);
                    self.save_prefs();
                }
            }
            Err(e) => {
                tab.composer.set_text(&text);
                self.fail(e.to_string());
            }
        }
    }

    /// Send into the running turn instead of after it.
    pub fn send_now(&mut self) {
        let tab = self.tab();
        if !tab.session.working() {
            return self.send();
        }
        let text = tab.composer.text().trim().to_owned();
        if !text.is_empty() {
            tab.session.queue.push_front(text);
            tab.composer.set_text("");
            tab.transcript.to_end();
        }
        let sent = tab.session.send_queued_now(0);
        self.check(sent);
    }

    /// Start the first prompt in worktrees: one per chosen harness.
    fn launch(&mut self, text: String) {
        let first = self.active;
        let cwd = self.cur().session.cfg.cwd.clone();
        if ec_context::git_root(&cwd).is_none() {
            return self.fail("Worktrees need a git repository, and this folder isn't in one.");
        }
        let also = std::mem::take(&mut self.tab().also);
        let group = (!also.is_empty()).then(|| clip(&text, 60));
        let mut tabs = vec![first];
        for kind in also {
            tabs.push(self.open(kind, cwd.clone(), Origin::New));
        }
        for i in tabs {
            self.tabs[i].composer.set_text("");
            self.tabs[i].group.clone_from(&group);
            self.isolate(i, Some(text.clone()));
        }
        self.active = first;
    }

    /// Move tab `i` into a worktree of its own, then send `prompt`.
    fn isolate(&mut self, i: usize, prompt: Option<String>) {
        let base = self.store.global.join("worktrees");
        let tab = &mut self.tabs[i];
        let cwd = tab.session.cfg.cwd.clone();
        let words = prompt.clone().unwrap_or_else(|| "session".into());
        let name = git::slug(&format!("{} {words}", tab.session.cfg.kind.as_str()));
        tab.stage = Stage::Worktree(prompt);
        let id = tab.id;
        self.jobs
            .spawn(move || Done::Worktree(id, git::add_worktree(&cwd, &base, &name)));
    }

    /// Run a slash command. False: it isn't one, send the text as it is.
    fn slash(&mut self, rest: &str) -> bool {
        let (name, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if let Some(cmd) = command(name) {
            self.tab().composer.set_text("");
            self.act(cmd.action, arg.trim());
            return true;
        }
        let own = self.catalog(self.active).commands;
        let is_word = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "-_:.".contains(c));
        if is_word && !own.is_empty() && own.iter().all(|c| c.id != name) {
            let label = self.cur().session.cfg.kind.label();
            self.fail(format!(
                "There is no /{name} here or in {label}. Start with // to send it anyway."
            ));
            return true;
        }
        false
    }

    // ---- catalogs ------------------------------------------------------------

    /// Find out what a harness offers, once.
    pub fn ask_catalog(&mut self, kind: HarnessId) {
        if matches!(
            self.catalogs.get(&kind),
            Some(Known::Asking | Known::Ready(_))
        ) {
            return;
        }
        let cfg = self.config(kind, self.cwd.clone(), Origin::New);
        if kind == HarnessId::Acp && cfg.binary.is_none() {
            return;
        }
        self.catalogs.insert(kind, Known::Asking);
        let adapter = (self.make)(kind, cfg.binary.as_deref());
        self.jobs
            .spawn(move || Done::Catalog(kind, probe(adapter, cfg)));
    }

    /// What tab `i`'s harness offers: its own word first, the probe's second.
    pub fn catalog(&self, i: usize) -> Catalog {
        let s = &self.tabs[i].session;
        let mut all = match self.catalogs.get(&s.cfg.kind) {
            Some(Known::Ready(c)) => c.clone(),
            _ => Catalog::default(),
        };
        merge_catalog(&mut all, s.catalog.clone());
        all
    }

    fn save_prefs(&mut self) {
        if let Err(e) = self.prefs.save(&self.store.global) {
            self.fail(format!("Couldn't save preferences: {e}"));
        }
    }

    /// Set model, effort or mode here and as this harness's default.
    fn choose(&mut self, what: &Pick, value: Option<String>) {
        let s = &mut self.tab().session;
        let set = match what {
            Pick::Model => s.set_model(value.clone()),
            Pick::Effort => s.set_effort(value.clone()),
            _ => s.set_mode(value.clone()),
        };
        let kind = s.cfg.kind;
        if !self.check(set) {
            return;
        }
        let mut own = self.prefs.harness(kind);
        *match what {
            Pick::Model => &mut own.model,
            Pick::Effort => &mut own.effort,
            _ => &mut own.mode,
        } = value;
        self.prefs.set_harness(kind, own);
        self.save_prefs();
    }

    /// The choices for one setting of this session, the default first.
    fn setting_items(&self, what: &Pick) -> Vec<PickerItem> {
        let cat = self.catalog(self.active);
        let s = &self.cur().session;
        let mut items: Vec<PickerItem> = match what {
            Pick::Model => cat
                .models
                .iter()
                .map(|m| {
                    PickerItem::with_detail(
                        &m.label,
                        if m.description.is_empty() {
                            &m.id
                        } else {
                            &m.description
                        },
                        &m.id,
                    )
                })
                .collect(),
            Pick::Effort => {
                let own = cat
                    .models
                    .iter()
                    .find(|m| Some(m.id.as_str()) == s.model())
                    .map(|m| &m.efforts);
                own.filter(|e| !e.is_empty())
                    .unwrap_or(&cat.efforts)
                    .iter()
                    .map(|e| PickerItem::new(e, e))
                    .collect()
            }
            _ => cat
                .modes
                .iter()
                .map(|m| PickerItem::with_detail(&m.label, &m.description, &m.id))
                .collect(),
        };
        // Some harnesses list their default themselves.
        if !items.is_empty() && items.iter().all(|i| i.value != "default") {
            items.insert(
                0,
                PickerItem::with_detail(
                    "Default",
                    format!("whatever {} is set to", s.cfg.kind.label()),
                    "",
                ),
            );
        }
        items
    }

    fn setting(&mut self, what: Pick, arg: &str) {
        let kind = self.cur().session.cfg.kind;
        self.ask_catalog(kind);
        let caps = self.cur().session.capabilities();
        let (able, title) = match what {
            Pick::Model => (caps.model, "Model"),
            Pick::Effort => (caps.effort, "Effort"),
            _ => (caps.mode, "Mode"),
        };
        if !able {
            return self.fail(format!(
                "{} doesn't let everycode change its {}.",
                kind.label(),
                title.to_lowercase()
            ));
        }
        let items = self.setting_items(&what);
        if !arg.is_empty() {
            let arg = arg.to_lowercase();
            let exact =
                |i: &&PickerItem| i.value.to_lowercase() == arg || i.label.to_lowercase() == arg;
            let part = |i: &&PickerItem| {
                i.value.to_lowercase().contains(&arg) || i.label.to_lowercase().contains(&arg)
            };
            // Before the harness has answered, trust what was typed.
            let value = match items.iter().find(exact).or_else(|| items.iter().find(part)) {
                Some(item) => item.value.clone(),
                None if items.is_empty() => arg,
                None => {
                    return self.fail(format!(
                        "{} has no {} called “{arg}”.",
                        kind.label(),
                        title.to_lowercase()
                    ));
                }
            };
            return self.choose(&what, Some(value).filter(|v| !v.is_empty()));
        }
        let s = &self.cur().session;
        let current = match what {
            Pick::Model => s.model(),
            Pick::Effort => s.effort(),
            _ => s.mode(),
        }
        .unwrap_or("")
        .to_owned();
        let empty = self.waiting_text(kind);
        self.pick(format!("{title} for {}", kind.label()), items, what, empty);
        if let Some(Modal::Pick(p, _)) = &mut self.modal
            && let Some(at) = p.items.iter().position(|i| i.value == current)
        {
            p.select(at);
        }
    }

    fn waiting_text(&self, kind: HarnessId) -> String {
        match self.catalogs.get(&kind) {
            Some(Known::Asking) => format!("Asking {}…", kind.label()),
            Some(Known::Failed(why)) => format!("{} didn't answer: {why}", kind.label()),
            _ => "Nothing to choose from".into(),
        }
    }

    fn pick(
        &mut self,
        title: impl Into<String>,
        items: Vec<PickerItem>,
        what: Pick,
        empty: impl Into<String>,
    ) {
        let mut picker = Picker::new(title, items);
        picker.empty = empty.into();
        self.modal = Some(Modal::Pick(picker, what));
    }

    fn harness_items(&self, skip: Option<HarnessId>) -> Vec<PickerItem> {
        HarnessId::ALL
            .into_iter()
            .filter(|k| Some(*k) != skip)
            .filter(|k| *k != HarnessId::Acp || self.prefs.harness(*k).binary.is_some())
            .map(|k| {
                let here = self.installed.as_ref().is_none_or(|i| i.contains(&k))
                    || self.prefs.harness(k).binary.is_some();
                let own = self.prefs.harness(k);
                let detail = if here {
                    own.model.unwrap_or_default()
                } else {
                    "not installed".into()
                };
                PickerItem::with_detail(k.label(), detail, k.as_str())
            })
            .collect()
    }

    /// Finish a picker with `value`.
    fn type_line(&mut self, text: &str, what: LineFor) {
        let mut line = Composer::new();
        line.set_text(text);
        line.select_all();
        self.modal = Some(Modal::Line(Box::new(line), what));
    }

    /// Show the next (1) or previous (-1) place with the words being typed.
    pub fn find(&mut self, dir: isize) {
        let i = self.active;
        if let Some(Modal::Line(line, LineFor::Find { missed })) = &mut self.modal {
            let tab = &mut self.tabs[i];
            let found = tab.transcript.find(&tab.session, line.text(), dir);
            *missed = !found && !line.is_empty();
        }
    }

    pub fn picked(&mut self, what: Pick, value: String) {
        let harness = HarnessId::parse(&value);
        match what {
            Pick::Harness => self.act(Action::PickHarness, &value),
            Pick::Handoff => {
                if let Some(k) = harness {
                    self.hand_off(k, None);
                }
            }
            Pick::Review => self.act(Action::Review, &value),
            Pick::Model | Pick::Effort | Pick::Mode => {
                self.choose(&what, Some(value).filter(|v| !v.is_empty()));
            }
            Pick::View => {
                let path = self.cur().session.cfg.cwd.join(value);
                self.view_file(path, None);
            }
            Pick::Attach => {
                let mention = crate::paste::mention(Path::new(&value), Path::new(""));
                self.insert(&format!("{mention} "));
            }
            Pick::Skill => self.insert(&value),
            Pick::Session => {
                if let Some(s) = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| self.found.get(i))
                    .cloned()
                {
                    self.resume(s);
                }
            }
            Pick::Palette => match value.split_once(':') {
                Some(("tab", id)) => {
                    if let Some(i) = id.parse().ok().and_then(|id| self.index_of(id)) {
                        self.go(i);
                    }
                }
                _ => {
                    if let Some(c) = command(&value) {
                        if c.arg.starts_with('<') {
                            self.tab().composer.set_text(&format!("/{} ", c.name));
                        } else {
                            self.act(c.action, "");
                        }
                    }
                }
            },
        }
    }

    pub fn insert(&mut self, text: &str) {
        let tab = self.tab();
        tab.focus = Focus::Composer;
        tab.composer.insert_str(text);
    }

    // ---- sessions ------------------------------------------------------------

    /// Open a past session, or go to it when it is open already.
    pub fn resume(&mut self, s: SessionSummary) {
        let id = SessionId(s.session_id.clone());
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.session.id.as_ref() == Some(&id))
        {
            return self.go(i);
        }
        let blank = self.cur().is_blank() && self.cur().composer.is_empty();
        let old = self.active;
        let cwd = s
            .cwd
            .clone()
            .filter(|c| c.is_dir())
            .unwrap_or_else(|| self.cwd.clone());
        let i = self.open(s.harness, cwd, Origin::Resume(id));
        let tab = &mut self.tabs[i];
        tab.name = Some(s.title.clone());
        tab.stage = Stage::Loading;
        let tab = tab.id;
        self.jobs
            .spawn(move || Done::History(tab, read_history(&s).map_err(|e| e.to_string())));
        if blank {
            self.close(old);
        }
    }

    /// Carry this session over to `kind`. With `ask` it starts at once.
    fn hand_off(&mut self, kind: HarnessId, ask: Option<&str>) {
        let tab = self.cur();
        let s = &tab.session;
        if s.entries.is_empty() {
            return self.act(Action::PickHarness, kind.as_str());
        }
        let todos: Vec<String> = s
            .todos
            .iter()
            .filter(|t| t.status != TodoStatus::Done)
            .map(|t| t.text.clone())
            .collect();
        let title = tab.title();
        let seed = handoff_packet(&Handoff {
            from: s.cfg.kind,
            title: &title,
            cwd: &s.cfg.cwd,
            items: &s.history(),
            todos: &todos,
            transcript: None,
        });
        let (cwd, origin, from) = (s.cfg.cwd.clone(), tab.origin.clone(), s.cfg.kind.label());
        let group = tab.group.clone();
        let i = self.open(kind, cwd, Origin::New);
        let new = &mut self.tabs[i];
        new.session.seed = Some(seed);
        new.origin = origin;
        new.group = group;
        new.name = Some(format!(
            "{}{title}",
            if ask.is_some() { "Review: " } else { "" }
        ));
        new.session.push(Item::Notice(format!(
            "Handed over from {from}. Your first message takes the summary along."
        )));
        if let Some(ask) = ask {
            self.deliver(i, ask.to_owned());
        }
    }

    fn fork(&mut self) {
        let s = &self.cur().session;
        let Some(id) = s.id.clone().filter(|_| s.capabilities().fork) else {
            let why = if s.id.is_none() {
                "There is nothing to fork yet.".into()
            } else {
                format!(
                    "{} can't fork. Hand off to carry the session over.",
                    s.cfg.kind.label()
                )
            };
            return self.fail(why);
        };
        let (kind, cwd, history) = (s.cfg.kind, s.cfg.cwd.clone(), s.history());
        let (name, origin) = (
            format!("Fork: {}", self.cur().title()),
            self.cur().origin.clone(),
        );
        let i = self.open(kind, cwd, Origin::Fork(id));
        self.tabs[i].name = Some(name);
        self.tabs[i].origin = origin;
        self.tabs[i].session.load_history(history);
        self.tabs[i].session.push(Item::Notice(
            "Forked here. The other tab goes on by itself.".into(),
        ));
    }

    fn sessions(&mut self, words: &str, everywhere: bool) {
        self.pick(
            if words.is_empty() {
                "Past sessions".into()
            } else {
                format!("Past sessions about “{words}”")
            },
            Vec::new(),
            Pick::Session,
            "Looking…",
        );
        let (home, cwd, words) = (
            self.home.clone(),
            self.cur().session.cfg.cwd.clone(),
            words.to_owned(),
        );
        self.jobs.spawn(move || {
            let project = (!everywhere).then_some(cwd.as_path());
            let found = recall(
                &home,
                &RecallQuery {
                    text: &words,
                    harness: None,
                    project,
                    limit: 200,
                },
            );
            Done::Found(words, found)
        });
    }

    /// The files of this session's folder, asked for again each time.
    pub fn want_files(&mut self) {
        let dir = self.cur().session.cfg.cwd.clone();
        self.jobs.spawn(move || {
            let files = project_files(&dir, 50_000);
            Done::Files(dir, files)
        });
    }

    fn file_picker(&mut self, title: &str, what: Pick) {
        self.want_files();
        let items = self.file_items();
        self.pick(title, items, what, "Reading the folder…");
    }

    fn file_items(&self) -> Vec<PickerItem> {
        let files = self.files.get(&self.cur().session.cfg.cwd);
        files
            .into_iter()
            .flatten()
            .map(|f| PickerItem::new(f, f))
            .collect()
    }

    pub fn view_file(&mut self, path: PathBuf, line: Option<u32>) {
        let path = self.cur().session.cfg.cwd.join(path);
        let mut panel = Panel::new(View::File { path, line });
        panel.load_file();
        self.tab().panel = Some(panel);
    }

    pub fn show_changes(&mut self, view: View) {
        self.tab().panel = Some(Panel::new(view));
        self.refresh_panel(self.active);
    }

    fn refresh_panel(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        let Some(panel) = &mut tab.panel else {
            return;
        };
        match panel.view {
            View::Session => panel.set_diffs(Ok(session_changes(&tab.session))),
            View::Repo => {
                let (id, dir) = (tab.id, tab.session.cfg.cwd.clone());
                self.jobs
                    .spawn(move || Done::Changes(id, git::changes(&dir)));
            }
            View::File { .. } => panel.load_file(),
        }
    }

    // ---- actions ---------------------------------------------------------------

    /// The tab a context menu was opened on, else the one in front.
    fn target(&self) -> usize {
        self.context
            .tab
            .and_then(|id| self.index_of(id))
            .unwrap_or(self.active)
    }

    /// The entry a context menu was opened on, else the last reply.
    fn target_text(&self) -> Option<String> {
        let entries = &self.cur().session.entries;
        if let Some(e) = self.context.entry.and_then(|i| entries.get(i)) {
            return Some(match &e.item {
                Item::User(t) | Item::Notice(t) | Item::Error(t) | Item::Answered(t) => t.clone(),
                Item::Agent { text, .. } | Item::Reasoning { text, .. } => text.clone(),
                Item::Tool(t) => crate::session::tool_summary(t),
                Item::Compacted | Item::TurnEnd { .. } => return None,
            });
        }
        entries.iter().rev().find_map(|e| match &e.item {
            Item::Agent { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    pub fn copy(&mut self, text: &str) {
        match clipboard::set(text) {
            Ok(()) => self.say("Copied"),
            Err(e) => self.fail(format!("Couldn't copy: {e}")),
        }
    }

    fn keep(&mut self, dir: StoreDir, file: &str) {
        let Some(text) = self.target_text() else {
            return self.fail("There is no reply to save yet.");
        };
        let title = self.cur().title();
        let saved = self.store.ensure_dir(dir).and_then(|d| {
            use std::io::Write;
            let path = d.join(file);
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            write!(f, "\n## {title}\n\n{}\n", text.trim())?;
            Ok(path)
        });
        match saved {
            Ok(path) => {
                let shown =
                    crate::text::short_path(&path.display().to_string(), &self.cwd, &self.home);
                self.say(format!("Saved to {shown}"));
            }
            Err(e) => self.fail(format!("Couldn't save: {e}")),
        }
    }

    pub fn act(&mut self, action: Action, arg: &str) {
        self.run(action, arg);
        self.context = Context::default();
    }

    fn run(&mut self, action: Action, arg: &str) {
        let kind = self.cur().session.cfg.kind;
        match action {
            Action::None => {}
            Action::NewTab => {
                let cwd = self
                    .cur()
                    .origin
                    .clone()
                    .unwrap_or_else(|| self.cur().session.cfg.cwd.clone());
                self.open(self.prefs.last_harness.unwrap_or(kind), cwd, Origin::New);
            }
            Action::CloseTab => self.close(self.target()),
            Action::CloseOthers => {
                let keep = self.tabs[self.target()].id;
                let busy = self
                    .tabs
                    .iter()
                    .filter(|t| t.id != keep && !t.pinned && t.session.working())
                    .count();
                if busy > 0
                    && !self.confirmed(
                        action,
                        &format!(
                            "{} still working. Again to stop and close them.",
                            plural(busy, "session")
                        ),
                    )
                {
                    return;
                }
                for i in (0..self.tabs.len()).rev() {
                    if self.tabs[i].id != keep && !self.tabs[i].pinned {
                        self.armed = Some((Action::CloseTab, Instant::now()));
                        self.close(i);
                    }
                }
                self.armed = None;
            }
            Action::ReopenTab => match self.closed.pop() {
                Some(tab) => {
                    self.tabs.push(tab);
                    self.active = self.tabs.len() - 1;
                }
                None => self.say("No closed tab to reopen."),
            },
            Action::NextTab => self.step_tab(1),
            Action::PrevTab => self.step_tab(-1),
            Action::PinTab => {
                let i = self.target();
                self.tabs[i].pinned ^= true;
            }
            Action::RenameTab if arg.is_empty() => {
                let tab = &self.tabs[self.target()];
                self.type_line(&tab.title(), LineFor::Rename(tab.id));
            }
            Action::Find => {
                self.type_line(arg, LineFor::Find { missed: false });
                if !arg.is_empty() {
                    self.find(-1);
                }
            }
            Action::RenameTab => self.tab().name = Some(arg.to_owned()),
            Action::NextWaiting => self.next_waiting(),
            Action::Board => self.modal = Some(Modal::Board(Board::new(self.active))),
            Action::ToggleRail => self.show_rail ^= true,
            Action::Quit => {
                let busy = self.tabs.iter().filter(|t| t.session.working()).count();
                if busy == 0
                    || self.confirmed(
                        action,
                        &format!(
                            "{} still working. Again to stop and leave.",
                            plural(busy, "session")
                        ),
                    )
                {
                    self.quit = true;
                }
            }

            Action::Copy => {
                let tab = self.cur();
                match tab
                    .transcript
                    .selected_text()
                    .or_else(|| tab.composer.selected_text())
                    .or_else(|| self.target_text())
                {
                    Some(t) => self.copy(&t),
                    None => self.say("Nothing to copy."),
                }
            }
            Action::CopyEntry => {
                if let Some(t) = self.target_text() {
                    self.copy(&t);
                }
            }
            Action::CopyOutput => {
                let entry = self
                    .context
                    .entry
                    .and_then(|i| self.cur().session.entries.get(i));
                if let Some(Item::Tool(t)) = entry.map(|e| &e.item) {
                    let output = t.output.clone();
                    self.copy(&output);
                }
            }
            Action::Paste => {
                let (id, store) = (self.cur().id, self.store.clone());
                self.jobs.spawn(move || match clipboard::text() {
                    Some(t) => Done::Insert(id, t),
                    None => save_clipboard_image(id, &store),
                });
            }
            Action::ClearInput => self.tab().composer.clear(),
            Action::Editor => self.effects.push(Effect::Draft),
            Action::AttachFile => self.file_picker("Attach a file", Pick::Attach),
            Action::AttachSkill => {
                self.pick(
                    "Insert a skill",
                    Vec::new(),
                    Pick::Skill,
                    "Looking for skills…",
                );
                let store = self.store.clone();
                self.jobs.spawn(move || Done::Skills(skills(&store)));
            }

            Action::Palette => {
                let mut items: Vec<PickerItem> = COMMANDS
                    .iter()
                    .map(|c| {
                        PickerItem::with_detail(
                            c.about,
                            format!("/{} {}", c.name, keys_for(c.action)).trim_end(),
                            c.name,
                        )
                    })
                    .collect();
                items.extend(self.tabs.iter().map(|t| {
                    PickerItem::with_detail(
                        format!("Go to “{}”", t.title()),
                        t.session.cfg.kind.label(),
                        format!("tab:{}", t.id),
                    )
                }));
                self.pick("What next?", items, Pick::Palette, "No such command");
            }
            Action::Changes => {
                let open = matches!(
                    self.cur().panel,
                    Some(Panel {
                        view: View::Session | View::Repo,
                        ..
                    })
                );
                if open {
                    self.tab().panel = None;
                } else {
                    // A session that edited nothing itself still has a repository.
                    let own = self.cur().session.edits > 0
                        && !session_changes(&self.cur().session).is_empty();
                    self.show_changes(if own { View::Session } else { View::Repo });
                }
            }
            Action::ChangesScope => {
                let repo = matches!(
                    self.cur().panel,
                    Some(Panel {
                        view: View::Repo,
                        ..
                    })
                );
                self.show_changes(if repo { View::Session } else { View::Repo });
            }
            Action::ClosePanel => self.tab().panel = None,
            Action::ViewFile => match self.context.file.clone() {
                Some((path, line)) => self.view_file(path, line),
                None => self.file_picker("Open a file", Pick::View),
            },
            Action::EditFile => {
                let shown = match &self.cur().panel {
                    Some(Panel {
                        view: View::File { path, line },
                        ..
                    }) => Some((path.clone(), *line)),
                    _ => None,
                };
                if let Some((path, line)) = self.context.file.clone().or(shown) {
                    let path = self.cur().session.cfg.cwd.join(path);
                    self.effects.push(Effect::Edit(path, line));
                }
            }
            Action::Unfold => {
                if let Some(i) = self.context.entry {
                    self.toggle(i);
                }
            }
            Action::UnfoldAll => {
                let tab = self.tab();
                tab.transcript.unfold_all(&mut tab.session);
            }
            Action::ToTop => self.tab().transcript.to_start(),
            Action::ToEnd => self.tab().transcript.to_end(),

            Action::Stop => {
                let i = self.target();
                let stopped = self.tabs[i].session.stop_turn();
                self.check(stopped);
            }
            Action::Clear => {
                if self.cur().session.working()
                    && !self.confirmed(action, "Still working. Again to stop and start over.")
                {
                    return;
                }
                let cwd = self.cur().session.cfg.cwd.clone();
                let new = self.session(kind, cwd, Origin::New);
                let mut old = std::mem::replace(&mut self.tab().session, new);
                std::thread::spawn(move || old.shut_down());
                let tab = self.tab();
                tab.transcript.reset();
                (tab.name, tab.group, tab.ask, tab.changed) = (None, None, None, None);
                tab.focus = Focus::Composer;
                self.refresh_panel(self.active);
            }
            Action::Compact => {
                let done = self.tab().session.compact();
                self.check(done);
            }
            Action::Fork => {
                self.go(self.target());
                self.fork();
            }
            Action::Rewind => {
                let turns = arg.parse().unwrap_or(1).max(1);
                if self.cur().session.working() {
                    return self.fail("Stop the agent first.");
                }
                let done = self.tab().session.rollback(turns);
                self.check(done);
            }
            Action::Usage => self.modal = Some(Modal::Info(self.usage())),
            Action::Handoff => match HarnessId::parse(arg) {
                Some(k) => self.hand_off(k, None),
                None => {
                    let items = self.harness_items(None);
                    self.pick("Hand this session to", items, Pick::Handoff, "");
                }
            },
            Action::HandoffTo(k) => self.hand_off(k, None),
            Action::Review => match HarnessId::parse(arg) {
                Some(k) => self.hand_off(k, Some(REVIEW)),
                None if self.cur().session.entries.is_empty() => {
                    self.fail("There is nothing to review yet.")
                }
                None => {
                    let items = self.harness_items(Some(kind));
                    self.pick("Who should review it?", items, Pick::Review, "");
                }
            },
            Action::FanOut => self.fan_out(arg),
            Action::Broadcast => self.broadcast(arg),
            Action::Worktree => {
                if !self.cur().session.entries.is_empty() {
                    let cwd = self.cur().session.cfg.cwd.clone();
                    self.open(kind, cwd, Origin::New);
                }
                self.tab().isolate ^= true;
                let on = self.cur().isolate;
                self.say(if on {
                    "The first message will start in its own worktree."
                } else {
                    "Back to working in this folder."
                });
            }
            Action::Land => self.land(),
            Action::DropWorktree => self.drop_worktree(),

            Action::PickHarness => match HarnessId::parse(arg) {
                Some(k) if !self.cur().session.entries.is_empty() && k != kind => {
                    self.hand_off(k, None)
                }
                Some(k) => self.switch_harness(k),
                None => {
                    let items = self.harness_items(None);
                    let title = if self.cur().session.entries.is_empty() {
                        "Harness"
                    } else {
                        "Go on in another harness"
                    };
                    self.pick(title, items, Pick::Harness, "");
                }
            },
            Action::PickModel => self.setting(Pick::Model, arg),
            Action::PickEffort => self.setting(Pick::Effort, arg),
            Action::PickMode => self.setting(Pick::Mode, arg),
            Action::NextMode => {
                let modes = self.catalog(self.active).modes;
                if modes.is_empty() {
                    return self.say(self.waiting_text(kind));
                }
                let at = modes
                    .iter()
                    .position(|m| Some(m.id.as_str()) == self.cur().session.mode());
                let next = modes[at.map_or(0, |i| (i + 1) % modes.len())].id.clone();
                self.choose(&Pick::Mode, Some(next));
            }
            Action::SignIn => {
                let Some((_, argv)) = SIGN_IN.iter().find(|(k, _)| *k == kind) else {
                    return self.say("Sign in with the agent's own program, then come back.");
                };
                self.effects
                    .push(Effect::Run(argv.iter().map(|a| (*a).to_owned()).collect()));
            }

            Action::Sessions => self.sessions(arg, false),
            Action::SearchSessions => self.sessions(arg, true),
            Action::SaveMemory => self.keep(StoreDir::Memory, "notes.md"),
            Action::SaveScratch => self.keep(StoreDir::Scratch, "scratchpad.md"),
            Action::Sync => self.link(true),
            Action::Doctor => self.doctor(),
            Action::Help => self.modal = Some(Modal::Info(self.help())),
        }
    }

    /// Another harness for a session that hasn't begun.
    fn switch_harness(&mut self, kind: HarnessId) {
        let old = &self.cur().session;
        if old.cfg.kind == kind {
            return;
        }
        let mut new = self.session(kind, old.cfg.cwd.clone(), Origin::New);
        new.seed.clone_from(&old.seed);
        let tab = self.tab();
        tab.also.retain(|k| *k != kind);
        tab.session = new;
        self.prefs.last_harness = Some(kind);
        self.save_prefs();
        self.ask_catalog(kind);
    }

    /// Add or remove a harness on the start screen; the last one stays.
    pub fn toggle_harness(&mut self, kind: HarnessId) {
        let lead = self.cur().session.cfg.kind;
        let tab = self.tab();
        if kind != lead {
            match tab.also.iter().position(|k| *k == kind) {
                Some(i) => drop(tab.also.remove(i)),
                None => tab.also.push(kind),
            }
        } else if !tab.also.is_empty() {
            let next = tab.also.remove(0);
            self.switch_harness(next);
        }
    }

    pub fn toggle(&mut self, entry: usize) {
        use crate::session::Fold;
        if let Some(e) = self.tab().session.entries.get_mut(entry) {
            e.fold = if e.fold == Fold::Open {
                Fold::Auto
            } else {
                Fold::Open
            };
        }
    }

    fn next_waiting(&mut self) {
        let order = order(&self.cards());
        let urgent = |a: Attention| match a {
            Attention::NeedsYou => 0,
            Attention::Failed => 1,
            Attention::Finished => 2,
            Attention::Working | Attention::None => 9,
        };
        let next = order
            .into_iter()
            .filter(|i| *i != self.active)
            .min_by_key(|i| urgent(self.tabs[*i].session.attention()));
        match next.filter(|i| urgent(self.tabs[*i].session.attention()) < 9) {
            Some(i) => self.go(i),
            None => self.say("Nobody else is waiting for you."),
        }
    }

    /// `claude codex fix the tests`: the same prompt to each.
    fn fan_out(&mut self, arg: &str) {
        let mut rest = arg;
        let mut kinds: Vec<HarnessId> = Vec::new();
        while let Some((word, tail)) = rest.split_once(char::is_whitespace)
            && let Some(k) = HarnessId::parse(word.trim_end_matches(','))
        {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
            rest = tail.trim_start();
        }
        if kinds.is_empty() || rest.is_empty() {
            return self.fail("Say who and what: /fan claude codex fix the failing tests");
        }
        if !self.cur().is_blank() {
            let cwd = self
                .cur()
                .origin
                .clone()
                .unwrap_or_else(|| self.cur().session.cfg.cwd.clone());
            self.open(kinds[0], cwd, Origin::New);
        }
        self.switch_harness(kinds[0]);
        self.tab().also = kinds.split_off(1);
        self.launch(rest.to_owned());
    }

    fn broadcast(&mut self, text: &str) {
        if text.is_empty() {
            return self.fail("Say what: /all run the tests and fix what fails");
        }
        let to: Vec<usize> = (0..self.tabs.len())
            .filter(|i| !self.tabs[*i].is_blank())
            .collect();
        let mut sent = 0;
        for i in to {
            let tab = &mut self.tabs[i];
            sent += usize::from(tab.stage == Stage::Ready && tab.session.submit(text).is_ok());
        }
        self.say(format!("Sent to {}", plural(sent, "session")));
    }

    fn land(&mut self) {
        let tab = self.cur();
        let Some(origin) = tab.origin.clone() else {
            return self.fail("This session works in your checkout already.");
        };
        if tab.session.working() {
            return self.fail("Wait for the agent, or stop it, before bringing its changes over.");
        }
        let (id, dir) = (tab.id, tab.session.cfg.cwd.clone());
        self.jobs
            .spawn(move || Done::Landed(id, git::land(&dir, &origin)));
    }

    fn drop_worktree(&mut self) {
        let tab = self.cur();
        if tab.origin.is_none() {
            return self.fail("This session has no worktree of its own.");
        }
        if tab.session.working() {
            return self.fail("Stop the agent first.");
        }
        let (id, dir) = (tab.id, tab.session.cfg.cwd.clone());
        let sure = self.tab().drop_asked.take();
        if sure.is_some_and(|at| at.elapsed() < CONFIRM) {
            self.toast = None;
            return self
                .jobs
                .spawn(move || Done::Dropped(id, git::remove_worktree(&dir)));
        }
        self.jobs
            .spawn(move || Done::Losing(id, git::only_here(&dir)));
    }

    // ---- information -----------------------------------------------------------

    fn usage(&self) -> Info {
        let mut sections = Vec::new();
        for tab in self.tabs.iter().filter(|t| !t.is_blank()) {
            let s = &tab.session;
            let u = &s.usage;
            let mut rows = vec![(
                "Tokens".to_owned(),
                format!(
                    "{} in · {} out · {} from cache",
                    count(u.input_tokens),
                    count(u.output_tokens),
                    count(u.cache_read_tokens)
                ),
            )];
            if let Some(cost) = u.cost_usd {
                rows.push(("Cost".into(), format!("${cost:.2}")));
            }
            if let (Some(p), Some(window)) = (s.context_percent(), u.context_window) {
                rows.push(("Context".into(), format!("{p}% of {}", count(window))));
            }
            for w in &s.limits {
                let reset = w
                    .resets_at
                    .filter(|r| *r > now())
                    .map(|r| format!(", resets in {}", ago(now(), r)));
                rows.push((
                    w.label.clone(),
                    format!("{:.0}% used{}", w.used_percent, reset.unwrap_or_default()),
                ));
            }
            sections.push((
                format!("{} · {}", s.cfg.kind.label(), clip(&tab.title(), 40)),
                rows,
            ));
        }
        if sections.is_empty() {
            sections.push(("Nothing used yet".into(), Vec::new()));
        }
        Info::from_table("Usage", &sections, &self.theme)
    }

    fn help(&self) -> Info {
        let keys = |a: Action| COMMANDS.iter().find(|c| c.action == a).map(|c| c.about);
        let mut global: Vec<(String, String)> = Vec::new();
        for b in BINDINGS {
            let label = match b.action {
                Action::CloseTab => "Close this tab",
                Action::NextTab => "Next agent",
                Action::PrevTab => "Previous agent",
                Action::NextMode => "Next permission mode",
                Action::UnfoldAll => "Show or fold all details",
                Action::Palette => "Everything everycode can do",
                a => keys(a).unwrap_or(""),
            };
            match global.iter_mut().find(|(_, l)| l == label) {
                Some((keys, _)) if !keys.contains(b.keys) => {
                    keys.push_str(&format!("  {}", b.keys))
                }
                Some(_) => {}
                None if label.is_empty() => {}
                None => global.push((b.keys.to_owned(), label.to_owned())),
            }
        }
        let typing = TYPING_KEYS
            .iter()
            .map(|(k, d)| ((*k).to_owned(), (*d).to_owned()))
            .collect();
        let commands = COMMANDS
            .iter()
            .map(|c| {
                (
                    format!("/{} {}", c.name, c.arg).trim_end().to_owned(),
                    c.about.to_owned(),
                )
            })
            .collect();
        Info::from_table(
            "Keys and commands",
            &[
                ("Writing".into(), typing),
                ("Anywhere".into(), global),
                ("Commands".into(), commands),
            ],
            &self.theme,
        )
    }

    fn doctor(&mut self) {
        let (home, store, theme) = (self.home.clone(), self.store.clone(), self.theme);
        self.say("Checking…");
        self.jobs.spawn(move || {
            let short = |p: &Path| {
                crate::text::short_path(&p.display().to_string(), Path::new("/-"), &home)
            };
            let harnesses = detect_harnesses(&home, None)
                .into_iter()
                .filter(|d| d.id != HarnessId::Acp)
                .map(|d| {
                    (
                        d.id.label().to_owned(),
                        d.binary
                            .map_or_else(|| "not installed".into(), |b| short(&b)),
                    )
                })
                .collect();
            let report = sync(
                &store,
                SyncOptions {
                    dry_run: true,
                    adopt: false,
                },
            );
            let links = report
                .entries
                .iter()
                .filter(|e| !matches!(e.action, SyncAction::Ok | SyncAction::Kept))
                .map(|e| {
                    (
                        format!("{:?}", e.action),
                        format!("{} {}", short(&e.path), e.detail),
                    )
                })
                .chain([("Right".to_owned(), report.count(SyncAction::Ok).to_string())])
                .collect();
            let var = |v: &str| std::env::var(v).unwrap_or_else(|_| "not set".into());
            let terminal = vec![
                ("TERM".to_owned(), var("TERM")),
                ("COLORTERM".to_owned(), var("COLORTERM")),
                ("Editor".to_owned(), var("EDITOR")),
            ];
            let places = vec![
                ("Yours".to_owned(), short(&store.global)),
                (
                    "This project's".to_owned(),
                    store
                        .repo
                        .as_deref()
                        .map_or_else(|| "not in a repository".into(), short),
                ),
            ];
            Done::Info(Info::from_table(
                "Doctor",
                &[
                    ("Harnesses".into(), harnesses),
                    ("Links".into(), links),
                    ("Context folders".into(), places),
                    ("Terminal".into(), terminal),
                ],
                &theme,
            ))
        });
    }

    // ---- time passing ------------------------------------------------------------

    /// Take in what harnesses and jobs have to say. True when something changed.
    pub fn poll(&mut self) -> bool {
        let mut dirty = false;
        while let Ok(done) = self.jobs.rx.try_recv() {
            self.finish(done);
            dirty = true;
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.until <= Instant::now())
        {
            self.toast = None;
            dirty = true;
        }
        for i in 0..self.tabs.len() {
            let tab = &mut self.tabs[i];
            dirty |= tab.session.poll();
            let open = tab.session.requests.front();
            if tab.ask.as_ref().map(|a| a.id.as_str()) != open.map(Request::id) {
                tab.ask = open.map(Ask::new);
                // Whoever is typing keeps typing; Tab goes to the question.
                tab.focus = if tab.ask.is_some() && tab.composer.is_empty() {
                    Focus::Ask
                } else {
                    Focus::Composer
                };
                dirty = true;
            }
            if tab.edits != tab.session.edits {
                tab.edits = tab.session.edits;
                let (a, r) = session_changes(&tab.session)
                    .iter()
                    .map(|f| tally(&f.lines))
                    .fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
                tab.changed = (a + r > 0).then_some((a, r));
                self.refresh_panel(i);
                dirty = true;
            }
            self.watch(i);
        }
        dirty
    }

    /// Tell the user about a session they aren't looking at.
    fn watch(&mut self, i: usize) {
        let looking = self.focused && i == self.active;
        let tab = &mut self.tabs[i];
        let is = tab.session.attention();
        let was = std::mem::replace(&mut tab.attention, is);
        if looking {
            tab.session.unseen = None;
        }
        let what = match is {
            _ if is == was || looking => return,
            Attention::NeedsYou => "needs you",
            Attention::Finished => "is done",
            Attention::Failed => "failed",
            Attention::Working | Attention::None => return,
        };
        let text = format!(
            "{} {what}: {}",
            tab.session.cfg.kind.label(),
            clip(&tab.title(), 50)
        );
        if self.focused {
            self.say(format!(
                "{text}  ({} goes there)",
                keys_for(Action::NextWaiting)
            ));
        } else {
            self.effects.push(Effect::Notify(text));
        }
    }

    fn finish(&mut self, done: Done) {
        match done {
            Done::Branch(dir, branch) => drop(self.branches.insert(dir, branch)),
            Done::Installed(list) => self.installed = Some(list),
            Done::Recent(list) => self.recent = list,
            Done::Files(dir, files) => {
                self.files.insert(dir, files);
                if matches!(&self.modal, Some(Modal::Pick(_, Pick::View | Pick::Attach))) {
                    let items = self.file_items();
                    if let Some(Modal::Pick(p, _)) = &mut self.modal {
                        p.empty = "No such file".into();
                        p.set_items(items);
                    }
                }
                self.complete(true);
            }
            Done::Found(words, found) => {
                if let Some(Modal::Pick(p, Pick::Session)) = &mut self.modal {
                    p.empty = if words.is_empty() {
                        "No past sessions here".into()
                    } else {
                        format!("Nothing about “{words}”")
                    };
                    p.set_items(
                        found
                            .iter()
                            .enumerate()
                            .map(|(i, s)| {
                                let age = s
                                    .updated
                                    .map_or(String::new(), |u| format!(" · {}", ago(u, now())));
                                let dir = s
                                    .cwd
                                    .as_ref()
                                    .and_then(|c| c.file_name())
                                    .map_or(String::new(), |d| {
                                        format!(" · {}", d.to_string_lossy())
                                    });
                                PickerItem::with_detail(
                                    &s.title,
                                    format!("{}{dir}{age}", s.harness.label()),
                                    i.to_string(),
                                )
                            })
                            .collect(),
                    );
                    self.found = found;
                }
            }
            Done::History(id, history) => {
                let Some(i) = self.index_of(id) else {
                    return;
                };
                self.tabs[i].stage = Stage::Ready;
                match history {
                    Ok(items) => {
                        self.tabs[i].session.load_history(items);
                        self.tabs[i].transcript.to_end();
                    }
                    Err(e) => {
                        self.tabs[i].session.push(Item::Notice(format!(
                            "The earlier messages can't be shown ({e}). The session itself goes on with your next message."
                        )));
                    }
                }
            }
            Done::Changes(id, diffs) => {
                if let Some(i) = self.index_of(id)
                    && let Some(panel) =
                        self.tabs[i].panel.as_mut().filter(|p| p.view == View::Repo)
                {
                    panel.set_diffs(diffs);
                }
            }
            Done::Catalog(kind, result) => {
                self.catalogs
                    .insert(kind, result.map_or_else(Known::Failed, Known::Ready));
                if self.cur().session.cfg.kind == kind
                    && let Some(Modal::Pick(_, what @ (Pick::Model | Pick::Effort | Pick::Mode))) =
                        &self.modal
                {
                    let (items, empty) =
                        (self.setting_items(&what.clone()), self.waiting_text(kind));
                    if let Some(Modal::Pick(p, _)) = &mut self.modal {
                        p.empty = empty;
                        p.set_items(items);
                    }
                }
            }
            Done::Worktree(id, result) => {
                let Some(i) = self.index_of(id) else {
                    return;
                };
                let tab = &mut self.tabs[i];
                let Stage::Worktree(prompt) = std::mem::take(&mut tab.stage) else {
                    return;
                };
                match result {
                    Ok(path) => {
                        let origin = std::mem::replace(&mut tab.session.cfg.cwd, path.clone());
                        tab.origin.get_or_insert(origin);
                        tab.isolate = false;
                        self.look_up_branch(path);
                        if let Some(prompt) = prompt {
                            self.deliver(i, prompt);
                        }
                    }
                    Err(e) => {
                        tab.composer.set_text(&prompt.unwrap_or_default());
                        self.fail(format!("Couldn't make a worktree: {e}"));
                    }
                }
            }
            Done::Landed(_, Ok(l)) => self.say(format!(
                "{} changed in your checkout, not committed yet. /drop deletes the worktree.",
                plural(l.files, "file")
            )),
            Done::Landed(_, Err(e))
            | Done::Losing(_, Err(e))
            | Done::Dropped(_, Err(e))
            | Done::Fail(e) => self.fail(e),
            Done::Dropped(id, Ok(())) => {
                if let Some(i) = self.index_of(id) {
                    let origin = self.tabs[i].origin.take();
                    if let Some(origin) = origin {
                        self.tabs[i].session.cfg.cwd = origin;
                    }
                    self.close(i);
                }
                self.say("Worktree deleted.");
            }
            Done::Losing(id, Ok(what)) => {
                if let Some(i) = self.index_of(id) {
                    self.tabs[i].drop_asked = Some(Instant::now());
                }
                self.say(match what {
                    Some(what) => format!("The worktree has {what}. Again deletes them for good."),
                    None => "This deletes the worktree with its ignored files, such as a .env. Again to go ahead.".into(),
                });
            }
            Done::Skills(list) => {
                let lead = if self.cur().session.cfg.kind == HarnessId::Codex {
                    "$"
                } else {
                    "/"
                };
                if let Some(Modal::Pick(p, Pick::Skill)) = &mut self.modal {
                    p.empty = "No skills found".into();
                    p.set_items(
                        list.into_iter()
                            .map(|s| {
                                PickerItem::with_detail(
                                    &s.name,
                                    &s.description,
                                    format!("{lead}{} ", s.name),
                                )
                            })
                            .collect(),
                    );
                }
            }
            Done::Insert(id, text) => {
                if let Some(i) = self.index_of(id) {
                    self.tabs[i].composer.insert_str(&text);
                }
            }
            Done::Info(info) => {
                self.toast = None;
                self.modal = Some(Modal::Info(info));
            }
            Done::Say(text) => self.say(text),
        }
    }

    /// Answer tab `i`'s open request.
    pub fn reply(&mut self, i: usize, reply: Reply) {
        let s = &mut self.tabs[i].session;
        let sent = match &reply {
            Reply::Approve(option) => s.answer_approval(*option),
            Reply::Answer(answers) => s.answer_question(Some(answers)),
            Reply::Decline => s.answer_question(None),
        };
        self.check(sent);
    }

    pub fn animating(&self) -> bool {
        self.tabs
            .iter()
            .any(|t| t.session.working() || t.stage != Stage::Ready)
    }

    pub fn frame(&self) -> usize {
        (self.started.elapsed().as_millis() / 100) as usize
    }

    pub fn hit(&self, pos: Position) -> Option<&Target> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, t)| t)
    }
}

const REVIEW: &str = "Review the work described in the handoff. Read the changed files and look for bugs, missed cases and anything the request asked for that wasn't done. Don't change any files. Say what is wrong with file and line, most serious first, or say that it is fine.";

const SIGN_IN: &[(HarnessId, &[&str])] = &[
    (HarnessId::Claude, &["claude", "auth", "login"]),
    (HarnessId::Codex, &["codex", "login"]),
    (HarnessId::OpenCode, &["opencode", "auth", "login"]),
    (HarnessId::Antigravity, &["agy"]),
];

pub fn save_clipboard_image(id: TabId, store: &Store) -> Done {
    let saved = store
        .ensure_dir(StoreDir::Scratch)
        .map(|d| d.join(format!("pasted-{}.png", now())));
    match saved {
        Ok(path) if clipboard::save_image(&path) => Done::Insert(
            id,
            format!("{} ", crate::paste::mention(&path, Path::new(""))),
        ),
        Ok(_) => Done::Fail("The clipboard is empty, or can't be read here.".into()),
        Err(e) => Done::Fail(format!("Couldn't save the picture: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{Fake, approval};
    use ec_harness::{HarnessEvent, TurnOutcome};
    use ratatui::crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An app on an empty home folder, with every harness it makes a fake.
    struct Rig {
        app: App,
        made: Arc<Mutex<Vec<Fake>>>,
        term: Terminal<TestBackend>,
        root: PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn rig(repo: bool) -> Rig {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ec-app-{}-{n}", std::process::id()));
        let cwd = root.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("a.txt"), "one\n").unwrap();
        if repo {
            for args in [&["init", "-q"][..], &["add", "."], &["commit", "-qm", "x"]] {
                let ok = std::process::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .current_dir(&cwd)
                    .status()
                    .unwrap();
                assert!(ok.success());
            }
        }
        let made: Arc<Mutex<Vec<Fake>>> = Arc::default();
        let list = made.clone();
        let make: Factory = Arc::new(move |_, _| {
            let fake = Fake::default();
            list.lock().unwrap().push(fake.clone());
            Box::new(fake)
        });
        let cfg = Config {
            cwd,
            home: root.join("home"),
            ..Config::default()
        };
        let app = App::new(cfg, Theme::new(true), make);
        Rig {
            app,
            made,
            term: Terminal::new(TestBackend::new(120, 40)).unwrap(),
            root,
        }
    }

    impl Rig {
        fn press(&mut self, code: KeyCode, mods: KeyModifiers) {
            self.app.on_key(KeyEvent::new(code, mods));
        }
        fn write(&mut self, text: &str) {
            for c in text.chars() {
                self.press(
                    if c == '\n' {
                        KeyCode::Enter
                    } else {
                        KeyCode::Char(c)
                    },
                    KeyModifiers::NONE,
                );
            }
        }
        fn draw(&mut self) -> String {
            self.term.draw(|f| self.app.draw(f)).unwrap();
            let buf = self.term.backend().buffer();
            let w = usize::from(buf.area.width);
            buf.content()
                .chunks(w)
                .map(|r| r.iter().map(|c| c.symbol()).collect::<String>() + "\n")
                .collect()
        }
        /// Prompts and steers that reached any harness.
        fn sent(&self) -> Vec<String> {
            let made = self.made.lock().unwrap();
            made.iter()
                .flat_map(|f| f.0.lock().unwrap().calls.clone())
                .filter(|c| c.starts_with("send") || c.starts_with("steer"))
                .collect()
        }
        fn end_turn(&mut self, i: usize) {
            self.app.tabs[i]
                .session
                .fold(HarnessEvent::TurnEnded(TurnOutcome::Completed));
        }
        fn wait(&mut self, done: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !done(&self.app) {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "nothing happened"
                );
                self.app.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn typing_sends_queues_and_takes_back() {
        let mut r = rig(false);
        r.write("first\n");
        r.write("second\n");
        r.write("third\n");
        assert_eq!(r.sent(), ["send first"]);
        assert_eq!(r.app.cur().session.queue, ["second", "third"]);
        r.press(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(r.app.cur().composer.text(), "third");
        r.press(KeyCode::Char('s'), KeyModifiers::CONTROL);
        r.end_turn(0);
        assert_eq!(r.sent(), ["send first", "send third"]);
        r.end_turn(0);
        assert_eq!(r.sent().last().unwrap(), "send second");
        // Earlier prompts, and back to the draft.
        r.write("draft");
        for _ in 0..2 {
            r.press(KeyCode::Up, KeyModifiers::NONE);
        }
        for _ in 0..3 {
            r.press(KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(r.app.cur().composer.text(), "draft");
    }

    #[test]
    fn slash_commands() {
        let mut r = rig(false);
        for (line, seen) in [
            ("/help", "Keys and commands"),
            ("/usage", "Nothing used yet"),
            ("/harness codex", "Message Codex|Codex do?"),
            ("/rename My tab", "My tab"),
            ("/rename", "Name · enter keep"),
            ("/find nowhere", "Not in this conversation"),
            ("/mode", "Mode for Codex"),
            ("/board", "My tab"),
            ("/fan nobody", "Say who and what"),
            ("/land", "works in your checkout already"),
            ("/rewind 1", ""),
        ] {
            r.app.modal = None;
            r.app.tab().composer.set_text(line);
            r.app.send();
            let shown = r.draw() + &r.app.cur().title();
            assert!(
                seen.split('|').any(|s| shown.contains(s)),
                "{line} should show {seen:?}:\n{shown}"
            );
            assert!(r.app.cur().composer.is_empty(), "{line}");
        }
        assert_eq!(
            r.sent(),
            Vec::<String>::new(),
            "commands never reach the harness"
        );
        r.app.modal = None;
        r.write("/usr/bin is where?\n");
        assert_eq!(
            r.sent(),
            ["send /usr/bin is where?"],
            "a path is not a command"
        );
    }

    #[test]
    fn renaming_and_finding_leave_the_draft_alone() {
        let mut r = rig(false);
        r.write("a needle here\ndraft");
        r.app.act(Action::RenameTab, "");
        r.write("tidy up\n");
        assert_eq!(r.app.cur().title(), "tidy up");
        r.app.act(Action::Find, "");
        r.write("needle");
        assert!(r.draw().contains("Find · enter older"));
        r.write("s");
        assert!(r.draw().contains("Not in this conversation"));
        r.press(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(r.app.cur().composer.text(), "draft");
        assert!(r.app.modal.is_none());
    }

    #[test]
    fn refused_messages_come_back() {
        let mut r = rig(false);
        for f in r.made.lock().unwrap().iter() {
            f.0.lock().unwrap().fail = Some(HarnessError::Spawn("claude isn't installed".into()));
        }
        r.write("hello\n");
        assert_eq!(r.app.cur().composer.text(), "hello");
        assert!(r.draw().contains("isn't installed"));
        // Worktrees need git: nothing starts, nothing is lost.
        let mut r = rig(false);
        r.app.tab().isolate = true;
        r.write("hello\n");
        assert_eq!(
            (r.app.cur().composer.text(), r.app.tabs.len()),
            ("hello", 1)
        );
    }

    #[test]
    fn one_prompt_to_several_harnesses_each_in_a_worktree() {
        let mut r = rig(true);
        r.write("/fan claude codex fix it\n");
        r.wait(|a| a.tabs.len() == 2 && a.tabs.iter().all(|t| t.session.working()));
        assert_eq!(r.sent(), ["send fix it", "send fix it"]);
        let places: Vec<PathBuf> = r
            .app
            .tabs
            .iter()
            .map(|t| t.session.cfg.cwd.clone())
            .collect();
        assert!(
            places[0] != places[1] && places.iter().all(|p| p.join("a.txt").is_file()),
            "{places:?}"
        );
        assert_eq!(r.app.tabs[0].group, r.app.tabs[1].group);

        // What one of them did comes back into the checkout.
        std::fs::write(places[0].join("a.txt"), "two\n").unwrap();
        r.end_turn(0);
        r.app.go(0);
        r.app.act(Action::Land, "");
        r.wait(|a| a.toast.is_some());
        assert_eq!(
            std::fs::read_to_string(r.root.join("work/a.txt")).unwrap(),
            "two\n"
        );
    }

    #[test]
    fn other_agents_ask_without_stealing_keys() {
        let mut r = rig(false);
        r.write("one\n");
        r.press(KeyCode::Char('t'), KeyModifiers::CONTROL);
        r.write("half a tho");
        r.app.tabs[0].session.fold(approval("1"));
        r.app.poll();
        assert!(r.app.toast.as_ref().unwrap().text.contains("needs you"));
        r.write("ught y");
        assert_eq!(r.app.cur().composer.text(), "half a thought y");
        assert_eq!(r.app.tabs[0].session.requests.len(), 1);
        r.press(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(r.app.active, 0);
        assert!(r.draw().contains("Run a command"));
        std::thread::sleep(Duration::from_millis(450));
        r.write("y");
        assert!(r.app.tabs[0].session.requests.is_empty());
    }

    #[test]
    fn closing_and_reopening_keeps_the_conversation() {
        let mut r = rig(false);
        r.write("one\n");
        r.app
            .tab()
            .session
            .fold(HarnessEvent::SessionStarted(SessionId("s1".into())));
        r.press(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert!(!r.app.cur().is_blank(), "a working session asks first");
        r.press(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert!(r.app.cur().is_blank());
        r.app.act(Action::ReopenTab, "");
        assert_eq!(r.app.cur().title(), "one");
        r.write("two\n");
        assert_eq!(r.sent().last().unwrap(), "send two");
        assert_eq!(
            r.app.cur().session.cfg.origin,
            Origin::Resume(SessionId("s1".into()))
        );
    }

    #[test]
    fn a_handoff_takes_the_summary_along() {
        let mut r = rig(false);
        r.write("build the thing\n");
        r.app.tab().session.fold(HarnessEvent::Text {
            block: "1".into(),
            text: "Built it.".into(),
        });
        r.end_turn(0);
        r.write("/review codex\n");
        assert_eq!(r.app.tabs.len(), 2);
        let sent = r.sent().pop().unwrap();
        for part in ["build the thing", "Built it.", "Review the work"] {
            assert!(sent.contains(part), "{part} missing from {sent}");
        }
        assert!(
            !r.draw().contains("You are taking over"),
            "the brief itself stays out of sight"
        );
    }

    /// Any keys and clicks in any order, at any size: it keeps drawing.
    #[test]
    fn nothing_the_user_does_breaks_it() {
        let mut r = rig(true);
        let mut seed = 7_u64;
        let mut roll = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        const CODES: &[KeyCode] = &[
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::F(1),
            KeyCode::F(3),
            KeyCode::F(10),
        ];
        const LETTERS: &[char] = &[
            '/', '@', 'a', 'é', '漢', '👩', ' ', '1', 'y', 'n', 't', 'k', 'b', 'o', 's', 'w', 'z',
            '\\',
        ];
        for step in 0..6_000 {
            let (w, h) = (
                r.term.backend().buffer().area.width,
                r.term.backend().buffer().area.height,
            );
            match roll(12) {
                0..=2 => {
                    let mods = [
                        KeyModifiers::NONE,
                        KeyModifiers::SHIFT,
                        KeyModifiers::CONTROL,
                        KeyModifiers::ALT,
                    ][roll(4)];
                    r.press(CODES[roll(CODES.len())], mods);
                }
                3..=6 => {
                    let mods = [
                        KeyModifiers::NONE,
                        KeyModifiers::NONE,
                        KeyModifiers::CONTROL,
                        KeyModifiers::ALT,
                    ][roll(4)];
                    r.press(KeyCode::Char(LETTERS[roll(LETTERS.len())]), mods);
                }
                7 | 8 => {
                    let left = MouseButton::Left;
                    let kind = [
                        MouseEventKind::Down(left),
                        MouseEventKind::Up(left),
                        MouseEventKind::Drag(left),
                        MouseEventKind::Down(MouseButton::Right),
                        MouseEventKind::Moved,
                        MouseEventKind::ScrollUp,
                        MouseEventKind::ScrollDown,
                        MouseEventKind::Down(left),
                    ][roll(8)];
                    let (column, row) = (roll(w.into()) as u16, roll(h.into()) as u16);
                    r.app.on_mouse(MouseEvent {
                        kind,
                        column,
                        row,
                        modifiers: KeyModifiers::NONE,
                    });
                }
                9 => {
                    let i = roll(r.app.tabs.len());
                    let s = &mut r.app.tabs[i].session;
                    match roll(5) {
                        0 => s.fold(approval(&step.to_string())),
                        1 => s.fold(HarnessEvent::TurnEnded(TurnOutcome::Completed)),
                        2 => s.fold(HarnessEvent::Exited("gone".into())),
                        3 => s.fold(HarnessEvent::Rewound { turns: 1 }),
                        _ => s.fold(HarnessEvent::Text {
                            block: step.to_string(),
                            text: "# Hi\n\n- some `code` 漢字\n".repeat(3),
                        }),
                    }
                }
                10 => r.app.on_paste(["", "two\nlines", "漢"][roll(3)]),
                _ => {
                    let size = Rect::new(0, 0, 1 + roll(160) as u16, 1 + roll(50) as u16);
                    r.term.backend_mut().resize(size.width, size.height);
                    r.term.resize(size).unwrap();
                }
            }
            r.app.poll();
            r.app.effects.clear();
            r.app.quit = false;
            // Enough tabs to be interesting, few enough to be quick.
            if r.app.tabs.len() > 6 {
                r.app.tabs.truncate(3);
                r.app.active = 0;
            }
            assert!(
                !r.app.tabs.is_empty() && r.app.active < r.app.tabs.len(),
                "step {step}"
            );
            r.draw();
        }
    }
}
