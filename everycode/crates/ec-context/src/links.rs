//! One set of skills, instructions and project memory for every harness, by
//! shallow symlinks.
//!
//! Rules: a link is made only to something that exists, a real file or folder
//! is never replaced, a dangling link is removed only when it points into an
//! everycode store, and only adoption moves content.
//!
//! What each harness reads (checked against Claude Code 2.1.358, Codex 0.174,
//! OpenCode 2.5.1 and Antigravity, 2026-12) decides where links go:
//!
//! | | instructions | repo skills | global skills |
//! |---|---|---|---|
//! | Claude Code | `CLAUDE.md` | `.claude/skills` | `~/.claude/skills` |
//! | Codex | `AGENTS.md` | `.agents/skills` | `~/.agents/skills`, `~/.codex/skills` |
//! | OpenCode | `AGENTS.md` | `.agents`, `.claude`, `.opencode` | `~/.agents`, `~/.claude`, its config |
//! | Antigravity | `AGENTS.md` | `.agents/skills` | `~/.agents/skills`, `~/.gemini` |
//!
//! So a Claude folder plus an `.agents` folder reach all four.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::store::{
    STORE_DIR_NAME, Store, StoreDir, claude_home, codex_home, project_slug, write_atomic,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncOptions {
    /// Report what would happen and change nothing.
    pub dry_run: bool,
    /// Move real skills, project memory and a lone `CLAUDE.md` into the
    /// store, and link back.
    pub adopt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncAction {
    /// The link was already right.
    Ok,
    Created,
    /// A dangling link into an everycode store was removed.
    StaleRemoved,
    /// Content moved into the store, with a link left in its place.
    Adopted,
    /// A real file or folder of the harness's own stays as it is.
    Kept,
    /// Somebody else's link is in the way; it stays as it is.
    Conflict,
    /// The step failed; `detail` says why.
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncEntry {
    /// The file or folder the entry is about.
    pub path: PathBuf,
    /// What it links to (or would).
    pub target: Option<PathBuf>,
    pub action: SyncAction,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub entries: Vec<SyncEntry>,
}

impl SyncReport {
    pub fn count(&self, action: SyncAction) -> usize {
        self.entries.iter().filter(|e| e.action == action).count()
    }
}

/// Plan and apply in one pass.
pub fn sync(store: &Store, opts: SyncOptions) -> SyncReport {
    let mut run = Run {
        store,
        opts,
        report: SyncReport::default(),
        gone: BTreeSet::new(),
    };
    let home = store.home();
    let claude = claude_home(&home);

    if let (Some(root), Some(repo)) = (&store.repo_root, &store.repo) {
        run.sweep_link(&root.join(".opencode/instructions.md"));
        run.instructions(root, repo);
        let found = [
            repo.join("skills"),
            root.join(".claude/skills"),
            root.join(".agents/skills"),
            root.join(".opencode/skill"),
            root.join(".opencode/skills"),
        ];
        run.skills(&found, &[&found[1], &found[2]]);
        run.memory(root, repo, &claude);
    }

    let found = [
        store.global.join("skills"),
        claude.join("skills"),
        home.join(".agents/skills"),
        codex_home(&home).join("skills"),
    ];
    let targets = if claude.is_dir() {
        vec![&found[1], &found[2]]
    } else {
        vec![&found[2]]
    };
    run.skills(&found, &targets);

    if let (Some(root), false) = (&store.repo_root, opts.dry_run) {
        let made: Vec<PathBuf> = run
            .report
            .entries
            .iter()
            .filter(|e| matches!(e.action, SyncAction::Created | SyncAction::Adopted))
            .map(|e| e.path.clone())
            .collect();
        if let Err(e) = update_exclude(root, &made) {
            run.push(&exclude_path(root), None, SyncAction::Error, e.to_string());
        }
    }
    run.report
}

struct Run<'a> {
    store: &'a Store,
    opts: SyncOptions,
    report: SyncReport,
    /// Stale links already removed, or that a dry run would have removed.
    gone: BTreeSet<PathBuf>,
}

impl Run<'_> {
    fn push(
        &mut self,
        path: &Path,
        target: Option<&Path>,
        action: SyncAction,
        detail: impl Into<String>,
    ) {
        self.report.entries.push(SyncEntry {
            path: path.to_path_buf(),
            target: target.map(Path::to_path_buf),
            action,
            detail: detail.into(),
        });
    }

    fn instructions(&mut self, root: &Path, repo: &Path) {
        let names = [root.join("CLAUDE.md"), root.join("AGENTS.md")];
        for path in &names {
            self.sweep_link(path);
        }
        let [claude, agents] = &names;
        let stored = repo.join("instructions.md");
        let is_real = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
        let Some(mut canonical) = [agents, claude, &stored]
            .into_iter()
            .find(|p| is_real(p))
            .cloned()
        else {
            return;
        };
        if self.opts.adopt && canonical == *claude && self.adopt(claude, &stored) {
            canonical = stored;
        }
        for path in &names {
            self.link(path, &canonical);
        }
    }

    /// Make every skill in `found` (store first, then by preference) visible
    /// in `targets`.
    fn skills(&mut self, found: &[PathBuf], targets: &[&PathBuf]) {
        for dir in found {
            for path in read_dir_sorted(dir) {
                self.sweep_link(&path);
            }
        }
        let names: BTreeSet<String> = found.iter().flat_map(|d| skill_names(d)).collect();
        for name in names {
            let copies: Vec<PathBuf> = found
                .iter()
                .map(|d| d.join(&name))
                .filter(|p| is_skill(p))
                .collect();
            let real = copies.iter().find(|p| !p.is_symlink());
            let Some(mut canonical) = real.or(copies.first()).cloned() else {
                continue;
            };
            let stored = found[0].join(&name);
            if self.opts.adopt
                && real.is_some()
                && canonical != stored
                && self.adopt(&canonical, &stored)
            {
                canonical = stored;
            }
            for dir in targets {
                self.link(&dir.join(&name), &canonical);
            }
        }
    }

    /// Claude Code keeps one memory folder per repository, named after its
    /// main checkout.
    fn memory(&mut self, root: &Path, repo: &Path, claude: &Path) {
        let common = git_common_dir(root);
        let main = match common.parent() {
            Some(dir) if common.ends_with(".git") => dir.to_path_buf(),
            _ => root.to_path_buf(),
        };
        let native = claude
            .join("projects")
            .join(project_slug(&main))
            .join("memory");
        self.sweep_link(&native);
        let stored = repo.join(StoreDir::Memory.name());
        if !is_empty(&stored) {
            if claude.is_dir() {
                self.link(&native, &stored);
            }
        } else if self.opts.adopt && !native.is_symlink() && !is_empty(&native) {
            self.adopt(&native, &stored);
        }
    }

    /// Remove `path` if it is a dangling link into an everycode store, and
    /// report any other dangling link.
    fn sweep_link(&mut self, path: &Path) {
        let Ok(dest) = fs::read_link(path) else {
            return;
        };
        let dangling = fs::metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !dangling || self.gone.contains(path) {
            return;
        }
        if !dest.components().any(|c| c.as_os_str() == STORE_DIR_NAME) {
            let detail = "dangling link that everycode did not make";
            return self.push(path, Some(&dest), SyncAction::Conflict, detail);
        }
        if !self.opts.dry_run
            && let Err(e) = fs::remove_file(path)
        {
            return self.push(path, Some(&dest), SyncAction::Error, e.to_string());
        }
        self.gone.insert(path.to_path_buf());
        self.push(
            path,
            Some(&dest),
            SyncAction::StaleRemoved,
            "its target does not exist",
        );
        // Folders an earlier version made only to hold the link.
        if let (Some(root), false) = (&self.store.repo_root, self.opts.dry_run) {
            path.ancestors()
                .skip(1)
                .take_while(|dir| *dir != root && dir.starts_with(root))
                .all(|dir| fs::remove_dir(dir).is_ok());
        }
    }

    /// Make `path` a link to `source` if nothing else is there.
    fn link(&mut self, path: &Path, source: &Path) {
        let adopted = |e: &SyncEntry| e.action == SyncAction::Adopted && e.path == path;
        if path == source || self.report.entries.iter().any(adopted) {
            return;
        }
        if let (Ok(a), Ok(b)) = (fs::canonicalize(path), fs::canonicalize(source))
            && a == b
        {
            return self.push(path, Some(source), SyncAction::Ok, "");
        }
        if let Ok(meta) = fs::symlink_metadata(path)
            && !self.gone.contains(path)
        {
            if meta.is_symlink() {
                // A dangling one was reported by the sweep.
                if let (Ok(dest), true) = (fs::read_link(path), path.exists()) {
                    self.push(path, Some(&dest), SyncAction::Conflict, "links elsewhere");
                }
                return;
            }
            if !(meta.is_dir() && source.is_dir() && is_empty(path)) {
                return self.push(path, None, SyncAction::Kept, "has its own copy");
            }
            if !self.opts.dry_run
                && let Err(e) = fs::remove_dir(path)
            {
                return self.push(path, Some(source), SyncAction::Error, e.to_string());
            }
        }
        let made = if self.opts.dry_run {
            Ok(())
        } else {
            self.symlink(source, path)
        };
        match made {
            Ok(()) => self.push(path, Some(source), SyncAction::Created, ""),
            Err(e) => self.push(path, Some(source), SyncAction::Error, e.to_string()),
        }
    }

    /// Links inside the repo are relative, so they survive moving it.
    fn symlink(&self, source: &Path, path: &Path) -> io::Result<()> {
        fs::metadata(source)?;
        let parent = path.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(parent)?;
        let inside = |p: &Path| {
            self.store
                .repo_root
                .as_ref()
                .is_some_and(|r| p.starts_with(r))
        };
        let (Some(dir), Some(name)) = (source.parent(), source.file_name()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        if inside(source) && inside(path) {
            // Real folders: `..` is resolved physically.
            let to = fs::canonicalize(dir)?.join(name);
            make_symlink(&relative(&fs::canonicalize(parent)?, &to), path)
        } else {
            make_symlink(source, path)
        }
    }

    /// Move `from` into the store at `to` and link back. Returns whether `to`
    /// now holds the content.
    fn adopt(&mut self, from: &Path, to: &Path) -> bool {
        if !is_empty(to) {
            self.push(from, None, SyncAction::Kept, "the store has its own copy");
            return false;
        }
        let done = if self.opts.dry_run {
            Ok(())
        } else {
            self.move_into_store(from, to)
        };
        match done {
            Ok(()) => self.push(from, Some(to), SyncAction::Adopted, "moved into the store"),
            Err(e) => self.push(from, Some(to), SyncAction::Error, e.to_string()),
        }
        self.report
            .entries
            .last()
            .is_some_and(|e| e.action == SyncAction::Adopted)
    }

    /// At every step the content is whole in `from`, its `old` name, or `to`.
    fn move_into_store(&self, from: &Path, to: &Path) -> io::Result<()> {
        let staged = sibling(to, "new");
        let old = sibling(from, "old");
        fs::create_dir_all(to.parent().unwrap_or(Path::new("/")))?;
        remove_any(&staged)?;
        if fs::symlink_metadata(&old).is_ok() {
            return Err(io::Error::other(format!(
                "{} is left from an interrupted move; check it and remove it",
                old.display()
            )));
        }
        let copied = copy_any(from, &staged)
            .and_then(|()| check_links(from, &staged))
            // Replaces an empty placeholder, nothing else.
            .and_then(|()| fs::rename(&staged, to));
        if let Err(e) = copied {
            let _ = remove_any(&staged);
            return Err(e);
        }
        fs::rename(from, &old)
            .and_then(|()| {
                self.symlink(to, from).inspect_err(|_| {
                    let _ = fs::rename(&old, from);
                })
            })
            .inspect_err(|_| {
                let _ = remove_any(to);
            })?;
        remove_any(&old)
    }
}

/// `.name.everycode-tag` beside `path`: hidden, so never taken for a skill.
fn sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.everycode-{tag}"))
}

fn remove_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => Ok(()),
    }
}

fn copy_any(from: &Path, to: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        make_symlink(&fs::read_link(from)?, to)
    } else if kind.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_any(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if kind.is_file() {
        fs::copy(from, to)?;
        fs::File::open(to)?.sync_all()
    } else {
        let what = format!("{} is not a file or folder", from.display());
        Err(io::Error::other(what))
    }
}

/// Refuse a move that would break a relative link inside the folder.
fn check_links(from: &Path, copy: &Path) -> io::Result<()> {
    if copy.is_symlink() {
        if from.exists() && !copy.exists() {
            let what = format!("{} is a link that moving would break", from.display());
            return Err(io::Error::other(what));
        }
    } else if copy.is_dir() {
        for entry in fs::read_dir(copy)? {
            let entry = entry?;
            check_links(&from.join(entry.file_name()), &entry.path())?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(to: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, path)
}

#[cfg(not(unix))]
fn make_symlink(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "links need a Unix system",
    ))
}

/// `to` as seen from the folder `from` (both absolute).
fn relative(from: &Path, to: &Path) -> PathBuf {
    let shared = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    from.components()
        .skip(shared)
        .map(|_| std::path::Component::ParentDir)
        .chain(to.components().skip(shared))
        .collect()
}

/// Missing, a folder without entries, or a file without content.
fn is_empty(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path).is_ok_and(|mut d| d.next().is_none()),
        Ok(m) => m.len() == 0,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

fn read_dir_sorted(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
}

fn is_skill(dir: &Path) -> bool {
    dir.join("SKILL.md").is_file()
}

/// Folders with a `SKILL.md`; hidden ones (`.system`, `.trash`) are the
/// harness's own.
pub(crate) fn skill_names(dir: &Path) -> Vec<String> {
    read_dir_sorted(dir)
        .iter()
        .filter(|p| is_skill(p))
        .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
        .filter(|name| !name.starts_with('.'))
        .collect()
}

// ---------------------------------------------------------------------------
// .git/info/exclude

const EXCLUDE_HEADER: &str = "# everycode-managed";
const EXCLUDE_FOOTER: &str = "# end everycode-managed";

/// The git directory shared by all checkouts of a repository: `.git` itself,
/// the module folder of a submodule, or the main `.git` of a linked worktree.
fn git_common_dir(root: &Path) -> PathBuf {
    let dot_git = root.join(".git");
    let Ok(text) = fs::read_to_string(&dot_git) else {
        return dot_git;
    };
    let git_dir = root.join(text.trim().trim_start_matches("gitdir:").trim());
    let common = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => git_dir.join(rel.trim()),
        Err(_) => git_dir,
    };
    fs::canonicalize(&common).unwrap_or(common)
}

fn exclude_path(root: &Path) -> PathBuf {
    git_common_dir(root).join("info/exclude")
}

/// Every checkout that shares `root`'s exclude file.
fn checkouts(root: &Path) -> Vec<PathBuf> {
    let common = git_common_dir(root);
    let linked = read_dir_sorted(&common.join("worktrees"))
        .into_iter()
        .filter_map(|dir| fs::read_to_string(dir.join("gitdir")).ok())
        .filter_map(|text| Path::new(text.trim()).parent().map(Path::to_path_buf));
    let main = common.parent().filter(|_| common.ends_with(".git"));
    [root.to_path_buf()]
        .into_iter()
        .chain(main.map(Path::to_path_buf))
        .chain(linked)
        .collect()
}

/// Bring everycode's block in the exclude file up to date: the links just
/// made, those listed before that some checkout still has, and the scratch
/// folder where there is a store. Lines outside the block stay as they are.
pub(crate) fn update_exclude(root: &Path, made: &[PathBuf]) -> io::Result<()> {
    let path = exclude_path(root);
    let text = match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        read => read?,
    };
    let (mut kept, listed) = split_block(&text);
    let checkouts = checkouts(root);

    let mut entries: BTreeSet<String> = made
        .iter()
        .filter_map(|p| p.strip_prefix(root).ok())
        .map(|rel| rel.to_string_lossy().into_owned())
        .collect();
    entries.extend(
        listed
            .iter()
            .map(|line| unescape(line.trim_start_matches('/')))
            .filter(|rel| checkouts.iter().any(|c| c.join(rel).is_symlink())),
    );
    if checkouts.iter().any(|c| c.join(STORE_DIR_NAME).is_dir()) {
        entries.insert(format!("{STORE_DIR_NAME}/{}", StoreDir::Scratch.name()));
    }

    if !entries.is_empty() {
        if !kept.is_empty() {
            kept.push('\n');
        }
        kept.push_str(EXCLUDE_HEADER);
        for rel in &entries {
            kept.push_str("\n/");
            kept.push_str(&escape(rel));
        }
        kept.push('\n');
        kept.push_str(EXCLUDE_FOOTER);
        kept.push('\n');
    }
    if kept.trim_end() == text.trim_end() {
        return Ok(());
    }
    write_atomic(&path, &kept)
}

/// The user's lines, and the entries of everycode's block. A header without
/// a footer lists nothing, so no line of the user's is lost.
fn split_block(text: &str) -> (String, Vec<&str>) {
    let mut kept = Vec::new();
    let mut listed = Vec::new();
    let mut open: Option<Vec<&str>> = None;
    for line in text.lines() {
        match (line.trim(), &mut open) {
            (EXCLUDE_HEADER, _) => kept.extend(open.replace(Vec::new()).into_iter().flatten()),
            (EXCLUDE_FOOTER, _) => listed.extend(open.take().into_iter().flatten()),
            (_, Some(block)) => block.push(line),
            (_, None) => kept.push(line),
        }
    }
    kept.extend(open.into_iter().flatten());
    let mut kept = kept.join("\n").trim_end().to_owned();
    if !kept.is_empty() {
        kept.push('\n');
    }
    (kept, listed)
}

fn escape(rel: &str) -> String {
    let mut out = String::new();
    for c in rel.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ' ') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn unescape(pattern: &str) -> String {
    let mut chars = pattern.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::SyncAction::*;
    use super::*;
    use crate::test_support::{git, temp_dir, tree, write};

    /// Paths start with `home/` or `repo/`. A setup text of `-> x` makes a
    /// link, and a path ending in `/` a folder. `@` stands for the test's root.
    struct Case {
        name: &'static str,
        setup: &'static [(&'static str, &'static str)],
        adopt: bool,
        report: &'static [(&'static str, SyncAction)],
        /// Links and files that must exist afterwards.
        after: &'static [(&'static str, &'static str)],
        gone: &'static [&'static str],
    }

    const CASE: Case = Case {
        name: "",
        setup: &[],
        adopt: false,
        report: &[],
        after: &[],
        gone: &[],
    };

    const CASES: &[Case] = &[
        Case {
            name: "a fresh repo and home stay untouched",
            setup: &[("repo/src/", ""), ("home/.claude/", "")],
            ..CASE
        },
        Case {
            name: "AGENTS.md is canonical",
            setup: &[("repo/AGENTS.md", "rules")],
            report: &[("repo/CLAUDE.md", Created)],
            after: &[("repo/CLAUDE.md", "-> AGENTS.md")],
            gone: &["repo/.everycode/", "repo/.opencode/"],
            ..CASE
        },
        Case {
            name: "a lone CLAUDE.md is canonical",
            setup: &[("repo/CLAUDE.md", "rules")],
            report: &[("repo/AGENTS.md", Created)],
            after: &[("repo/AGENTS.md", "-> CLAUDE.md")],
            ..CASE
        },
        Case {
            name: "stored instructions reach both names",
            setup: &[("repo/.everycode/instructions.md", "rules")],
            report: &[("repo/CLAUDE.md", Created), ("repo/AGENTS.md", Created)],
            after: &[
                ("repo/CLAUDE.md", "-> .everycode/instructions.md"),
                ("repo/AGENTS.md", "-> .everycode/instructions.md"),
            ],
            ..CASE
        },
        Case {
            name: "two real instruction files are both kept",
            setup: &[("repo/AGENTS.md", "a"), ("repo/CLAUDE.md", "c")],
            report: &[("repo/CLAUDE.md", Kept)],
            after: &[("repo/AGENTS.md", "a"), ("repo/CLAUDE.md", "c")],
            ..CASE
        },
        Case {
            name: "links of an earlier version are cleaned up",
            setup: &[
                ("repo/AGENTS.md", "-> @/repo/.everycode/instructions.md"),
                ("repo/CLAUDE.md", "-> @/repo/.everycode/instructions.md"),
                (
                    "repo/.opencode/instructions.md",
                    "-> @/repo/.everycode/instructions.md",
                ),
                (
                    "home/.claude/skills/.trash",
                    "-> @/home/.everycode/skills/.trash",
                ),
                (
                    "home/.agents/skills/gone",
                    "-> @/home/.everycode/skills/gone",
                ),
                ("home/.codex/skills/.system/SKILL.md", "own"),
            ],
            report: &[
                ("repo/.opencode/instructions.md", StaleRemoved),
                ("repo/CLAUDE.md", StaleRemoved),
                ("repo/AGENTS.md", StaleRemoved),
                ("home/.claude/skills/.trash", StaleRemoved),
                ("home/.agents/skills/gone", StaleRemoved),
            ],
            after: &[("home/.codex/skills/.system/SKILL.md", "own")],
            gone: &[
                "repo/AGENTS.md",
                "repo/CLAUDE.md",
                "repo/.opencode/",
                "home/.claude/skills/.trash",
                "home/.agents/skills/gone",
            ],
            ..CASE
        },
        Case {
            name: "a stale link is replaced when there is content now",
            setup: &[
                ("repo/AGENTS.md", "rules"),
                ("repo/CLAUDE.md", "-> @/repo/.everycode/instructions.md"),
            ],
            report: &[
                ("repo/CLAUDE.md", StaleRemoved),
                ("repo/CLAUDE.md", Created),
            ],
            after: &[("repo/CLAUDE.md", "-> AGENTS.md")],
            ..CASE
        },
        Case {
            name: "other people's links are reported and left",
            setup: &[
                ("repo/AGENTS.md", "rules"),
                ("repo/CLAUDE.md", "-> docs/missing.md"),
                ("home/elsewhere/x/SKILL.md", "theirs"),
                ("home/.claude/skills/x/SKILL.md", "mine"),
                ("home/.agents/skills/x", "-> @/home/elsewhere/x"),
            ],
            report: &[
                ("repo/CLAUDE.md", Conflict),
                ("home/.agents/skills/x", Conflict),
            ],
            after: &[
                ("repo/CLAUDE.md", "-> docs/missing.md"),
                ("home/.agents/skills/x", "-> @/home/elsewhere/x"),
            ],
            ..CASE
        },
        Case {
            name: "skills are linked from where they live",
            setup: &[
                ("home/.claude/skills/a/SKILL.md", "a"),
                ("home/.claude/skills/not-a-skill/readme", ""),
                ("home/.claude/skills/.hidden/SKILL.md", ""),
                ("home/.codex/skills/b/SKILL.md", "b"),
                ("home/.agents/skills/c/SKILL.md", "one"),
                ("home/.claude/skills/c/SKILL.md", "two"),
                ("repo/.opencode/skill/d/SKILL.md", "d"),
            ],
            report: &[
                ("repo/.claude/skills/d", Created),
                ("repo/.agents/skills/d", Created),
                ("home/.agents/skills/a", Created),
                ("home/.claude/skills/b", Created),
                ("home/.agents/skills/b", Created),
                ("home/.agents/skills/c", Kept),
            ],
            after: &[
                ("repo/.claude/skills/d", "-> ../../.opencode/skill/d"),
                ("home/.agents/skills/a", "-> @/home/.claude/skills/a"),
                ("home/.claude/skills/b", "-> @/home/.codex/skills/b"),
                ("home/.agents/skills/c/SKILL.md", "one"),
            ],
            gone: &[
                "repo/.everycode/",
                "home/.everycode/",
                "home/.codex/skills/a",
            ],
            ..CASE
        },
        Case {
            name: "a skills folder shared by a link needs nothing",
            setup: &[
                ("repo/.agents/skills/a/SKILL.md", "a"),
                ("repo/.claude/skills", "-> ../.agents/skills"),
            ],
            report: &[("repo/.agents/skills/a", Ok)],
            ..CASE
        },
        Case {
            name: "no Claude folder is made for someone without Claude Code",
            setup: &[("home/.everycode/skills/a/SKILL.md", "a")],
            report: &[("home/.agents/skills/a", Created)],
            gone: &["home/.claude/"],
            ..CASE
        },
        Case {
            name: "stored memory replaces an empty native folder",
            setup: &[
                ("repo/.everycode/memory/m.md", "m"),
                ("home/.claude/projects/@slug/memory/", ""),
            ],
            report: &[("home/.claude/projects/@slug/memory", Created)],
            after: &[(
                "home/.claude/projects/@slug/memory",
                "-> @/repo/.everycode/memory",
            )],
            ..CASE
        },
        Case {
            name: "an empty store does not touch native memory",
            setup: &[
                ("repo/.everycode/memory/", ""),
                ("home/.claude/projects/@slug/memory/m.md", "m"),
            ],
            after: &[("home/.claude/projects/@slug/memory/m.md", "m")],
            ..CASE
        },
        Case {
            name: "adopting moves content into the store",
            adopt: true,
            setup: &[
                ("repo/CLAUDE.md", "rules"),
                ("repo/.claude/skills/a/SKILL.md", "a"),
                ("repo/.claude/skills/a/run", "-> SKILL.md"),
                ("home/.claude/projects/@slug/memory/m.md", "m"),
                ("home/.codex/skills/b/SKILL.md", "b"),
            ],
            report: &[
                ("repo/CLAUDE.md", Adopted),
                ("repo/AGENTS.md", Created),
                ("repo/.claude/skills/a", Adopted),
                ("repo/.agents/skills/a", Created),
                ("home/.claude/projects/@slug/memory", Adopted),
                ("home/.codex/skills/b", Adopted),
                ("home/.claude/skills/b", Created),
                ("home/.agents/skills/b", Created),
            ],
            after: &[
                ("repo/.everycode/instructions.md", "rules"),
                ("repo/CLAUDE.md", "-> .everycode/instructions.md"),
                ("repo/AGENTS.md", "-> .everycode/instructions.md"),
                ("repo/.everycode/skills/a/SKILL.md", "a"),
                ("repo/.everycode/skills/a/run", "-> SKILL.md"),
                ("repo/.claude/skills/a", "-> ../../.everycode/skills/a"),
                ("repo/.agents/skills/a", "-> ../../.everycode/skills/a"),
                ("repo/.everycode/memory/m.md", "m"),
                ("home/.codex/skills/b", "-> @/home/.everycode/skills/b"),
            ],
            ..CASE
        },
        Case {
            name: "adopting never overwrites the store or breaks a link",
            adopt: true,
            setup: &[
                ("home/.everycode/skills/a/SKILL.md", "stored"),
                ("home/.claude/skills/a/SKILL.md", "own"),
                ("home/.agents/skills/b/SKILL.md", "b"),
                ("home/.agents/skills/b/up", "-> ../../notes"),
                ("home/.agents/notes", "n"),
            ],
            report: &[
                ("home/.claude/skills/a", Kept),
                ("home/.agents/skills/a", Created),
                ("home/.agents/skills/b", Error),
                ("home/.claude/skills/b", Created),
            ],
            after: &[
                ("home/.everycode/skills/a/SKILL.md", "stored"),
                ("home/.claude/skills/a/SKILL.md", "own"),
                ("home/.agents/skills/b/SKILL.md", "b"),
            ],
            gone: &[
                "home/.everycode/skills/b/",
                "home/.everycode/skills/.b.everycode-new/",
            ],
        },
    ];

    #[test]
    fn sync_rules() {
        for case in CASES {
            let root = temp_dir("sync");
            let slug = project_slug(&root.join("repo"));
            let fill = |s: &str| {
                s.replace("@slug", &slug)
                    .replace('@', &root.display().to_string())
            };
            fs::create_dir_all(root.join("repo/.git")).unwrap();
            fs::create_dir_all(root.join("home")).unwrap();
            for (path, text) in case.setup {
                let path = root.join(fill(path));
                if let Some(to) = text.strip_prefix("-> ") {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    make_symlink(Path::new(&fill(to)), &path).unwrap();
                } else if path.to_string_lossy().ends_with('/') {
                    fs::create_dir_all(path).unwrap();
                } else {
                    write(&path, text);
                }
            }
            let store = Store::resolve(&root.join("home"), &root.join("repo"));
            let opts = SyncOptions {
                adopt: case.adopt,
                dry_run: false,
            };
            let actions = |report: &SyncReport| {
                let mut list: Vec<(PathBuf, String)> = report
                    .entries
                    .iter()
                    .map(|e| (e.path.clone(), format!("{:?}", e.action)))
                    .collect();
                list.sort();
                list
            };

            let before = tree(&root);
            let dry = sync(
                &store,
                SyncOptions {
                    dry_run: true,
                    ..opts
                },
            );
            assert_eq!(tree(&root), before, "{}: a dry run wrote", case.name);

            let report = sync(&store, opts);
            let mut expected: Vec<(PathBuf, String)> = case
                .report
                .iter()
                .map(|(p, a)| (root.join(fill(p)), format!("{a:?}")))
                .collect();
            expected.sort();
            assert_eq!(actions(&report), expected, "{}: {report:#?}", case.name);
            if report.count(Error) == 0 {
                assert_eq!(actions(&dry), expected, "{}: dry run", case.name);
            }

            let after = tree(&root);
            for (path, text) in case.after {
                assert_eq!(
                    after.get(&fill(path)),
                    Some(&fill(text)),
                    "{}: {path}",
                    case.name
                );
            }
            for path in case.gone {
                assert_eq!(after.get(*path), None, "{}: {path}", case.name);
            }
            if case.report.is_empty() {
                assert!(
                    !root.join("repo/.git/info").exists() || root.join("repo/.everycode").exists()
                );
            }

            let again = sync(&store, opts);
            let settled = [Created, StaleRemoved, Adopted];
            assert!(
                settled.iter().all(|a| again.count(*a) == 0),
                "{}: not settled: {again:#?}",
                case.name
            );
            assert_eq!(tree(&root), after, "{}: second run wrote", case.name);
        }
    }

    #[test]
    fn a_move_cut_off_halfway_loses_nothing() {
        let home = temp_dir("cut-off");
        let store = Store::resolve(&home, &home);
        let adopt = SyncOptions {
            adopt: true,
            ..SyncOptions::default()
        };
        // Stopped after the original was set aside, before the link was made.
        write(&home.join(".everycode/skills/a/SKILL.md"), "a");
        write(&home.join(".agents/skills/.a.everycode-old/SKILL.md"), "a");
        assert_eq!(sync(&store, adopt).count(SyncAction::Created), 1);
        assert_eq!(
            fs::read_to_string(home.join(".agents/skills/a/SKILL.md")).unwrap(),
            "a"
        );
        assert!(
            home.join(".agents/skills/.a.everycode-old/SKILL.md")
                .exists()
        );

        // The leftover blocks another move of the same skill, and says so.
        fs::remove_file(home.join(".agents/skills/a")).unwrap();
        fs::remove_dir_all(home.join(".everycode")).unwrap();
        write(&home.join(".agents/skills/a/SKILL.md"), "newer");
        let report = sync(&store, adopt);
        assert_eq!(report.count(SyncAction::Error), 1);
        assert!(report.entries[0].detail.contains(".a.everycode-old"));
        assert_eq!(
            fs::read_to_string(home.join(".agents/skills/a/SKILL.md")).unwrap(),
            "newer"
        );
    }

    #[test]
    fn exclude_block_rules() {
        const BLOCK: &str = "# everycode-managed\n/CLAUDE.md\n# end everycode-managed\n";
        // (name, file before, CLAUDE.md is a link, file after)
        let cases = [
            ("made from nothing", "", true, BLOCK.to_owned()),
            (
                "the user's lines stay",
                "*.log\n\n# mine\n",
                true,
                format!("*.log\n\n# mine\n\n{BLOCK}"),
            ),
            (
                "an older block is rewritten",
                "a\n# everycode-managed\nCLAUDE.md\n.opencode/instructions.md\n# end everycode-managed\nb\n",
                true,
                format!("a\nb\n\n{BLOCK}"),
            ),
            (
                "removed when no longer needed",
                "a\n\n# everycode-managed\n/CLAUDE.md\n# end everycode-managed\n",
                false,
                "a\n".to_owned(),
            ),
            (
                "a block without its end loses no lines",
                "# everycode-managed\nmine\n",
                true,
                format!("mine\n\n{BLOCK}"),
            ),
        ];
        for (name, before, linked, after) in cases {
            let repo = temp_dir("exclude");
            write(&repo.join(".git/info/exclude"), before);
            write(&repo.join("AGENTS.md"), "rules");
            let link = repo.join("CLAUDE.md");
            let mut made = Vec::new();
            if linked {
                make_symlink(Path::new("AGENTS.md"), &link).unwrap();
                made.push(link);
            }
            for _ in 0..2 {
                update_exclude(&repo, &made).unwrap();
                let text = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
                assert_eq!(text, after, "{name}");
            }
        }
    }

    #[test]
    fn git_ignores_links_in_every_checkout() {
        let root = temp_dir("checkouts");
        let main = root.join("main");
        fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q"]);
        write(&main.join("AGENTS.md"), "rules");
        write(&main.join(".claude/skills/odd [x]/SKILL.md"), "s");
        git(&main, &["add", "."]);
        git(&main, &["commit", "-qm", "one"]);
        git(&main, &["worktree", "add", "-q", "../linked"]);
        let linked = root.join("linked");
        git(
            &main,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "--quiet",
                "add",
                "../linked",
                "sub",
            ],
        );
        git(&main, &["commit", "-qm", "two"]);

        let home = root.join("home");
        for repo in [&linked, &main, &main.join("sub")] {
            let store = Store::resolve(&home, repo);
            let report = sync(&store, SyncOptions::default());
            assert_eq!(report.count(SyncAction::Created), 2, "{report:#?}");
            store.ensure_dir(StoreDir::Scratch).unwrap();
            write(&store.dir(StoreDir::Scratch).join("note.md"), "n");
        }
        // The main checkout dropping its link leaves the worktree's hidden.
        fs::remove_file(main.join("CLAUDE.md")).unwrap();
        update_exclude(&main, &[]).unwrap();
        for repo in [&linked, &main.join("sub"), &main] {
            assert_eq!(git(repo, &["status", "--short"]), "", "{}", repo.display());
        }
    }
}
