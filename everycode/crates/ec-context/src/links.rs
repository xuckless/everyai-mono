//! Adopt-first shallow symlink planner/applier and `.git/info/exclude`
//! management. Logic written fresh from the spec (TODO §4.1): a plan entry
//! is `Adopt` only when adopting would actually import the target into the
//! canonical store; real files with different content are `Conflict` and
//! are never overwritten.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::store::{Store, project_slug};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAction {
    /// Target already symlinks to the canonical source.
    Ok,
    /// Target absent: create the symlink.
    Create,
    /// Target is a real file/dir adoptable into the canonical source.
    Adopt,
    /// Target is a dangling symlink: replace it.
    Broken,
    /// Target is a real file/dir (or foreign symlink) we must not clobber.
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPlan {
    pub source: PathBuf,
    pub target: PathBuf,
    pub action: LinkAction,
    pub category: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub created: usize,
    pub adopted: usize,
    pub fixed_broken: usize,
    pub skipped_conflict: usize,
    pub entries: Vec<LinkPlan>,
}

/// Compute the full projection plan for a store. Pure-ish: only metadata
/// reads (symlink targets, existence, empty-dir checks).
pub fn plan_links(store: &Store) -> Vec<LinkPlan> {
    let mut plans = Vec::new();
    let home = store.home();

    if let (Some(root), Some(repo)) = (&store.repo_root, &store.repo) {
        // Project instructions: canonical is a real repo `AGENTS.md` if
        // present, else `.everycode/instructions.md`.
        let agents = root.join("AGENTS.md");
        let canonical = if is_real_file(&agents) {
            agents.clone()
        } else {
            repo.join("instructions.md")
        };
        let mut targets = vec![root.join("CLAUDE.md")];
        if canonical != agents {
            targets.push(agents.clone());
        }
        targets.push(root.join(".opencode").join("instructions.md"));
        for target in targets {
            plans.push(classify(&canonical, target, "instructions"));
        }

        // Repo skills (adopt real dirs from harness skill folders).
        let canonical_skills = repo.join("skills");
        let mut names = dir_names(&canonical_skills);
        names.extend(dir_names(&root.join(".claude").join("skills")));
        names.extend(dir_names(&root.join(".opencode").join("skill")));
        let names: BTreeSet<String> = names.into_iter().collect();
        for name in &names {
            let source = canonical_skills.join(name);
            for target in [
                root.join(".claude").join("skills").join(name),
                root.join(".opencode").join("skill").join(name),
                root.join(".agents").join("skills").join(name),
            ] {
                plans.push(classify(&source, target, "repo-skills"));
            }
        }

        // Project memory → Claude's per-project memory dir.
        let memory_target = crate::store::claude_home(&home)
            .join("projects")
            .join(project_slug(root))
            .join("memory");
        plans.push(classify(
            &repo.join("memory"),
            memory_target,
            "project-memory",
        ));
    }

    // Global skills (adopt real dirs from harness skill folders).
    let global_skills = store.global.join("skills");
    let mut names = dir_names(&global_skills);
    let claude_skills = crate::store::claude_home(&home).join("skills");
    let codex_skills = crate::store::codex_home(&home).join("skills");
    names.extend(dir_names(&claude_skills));
    names.extend(dir_names(&home.join(".agents").join("skills")));
    names.extend(dir_names(&codex_skills));
    let names: BTreeSet<String> = names.into_iter().collect();
    for name in &names {
        let source = global_skills.join(name);
        for target in [
            claude_skills.join(name),
            home.join(".agents").join("skills").join(name),
            codex_skills.join(name),
        ] {
            plans.push(classify(&source, target, "global-skills"));
        }
    }

    plans
}

fn classify(source: &Path, target: PathBuf, category: &'static str) -> LinkPlan {
    let action = LinkAction::classify(source, &target);
    LinkPlan {
        source: source.to_path_buf(),
        target,
        action,
        category,
    }
}

impl LinkAction {
    fn classify(source: &Path, target: &Path) -> LinkAction {
        let meta = match fs::symlink_metadata(target) {
            Ok(m) => m,
            Err(_) => return LinkAction::Create,
        };
        if meta.file_type().is_symlink() {
            let dest = resolve_link(target);
            if normalize(&dest) == normalize(source) {
                // Points at the source; Ok only if it actually resolves.
                if fs::metadata(target).is_ok() {
                    return LinkAction::Ok;
                }
                return LinkAction::Broken;
            }
            if fs::metadata(target).is_err() {
                return LinkAction::Broken;
            }
            return LinkAction::Conflict;
        }
        // Real file/dir at target.
        if importable(source, target, &meta) {
            LinkAction::Adopt
        } else {
            LinkAction::Conflict
        }
    }
}

/// Adopt would succeed without destroying anything: the source is missing,
/// or is an empty placeholder (dir or 0-byte file) while the target holds
/// the real content.
fn importable(source: &Path, target: &Path, target_meta: &fs::Metadata) -> bool {
    if normalize(source) == normalize(target) {
        return false;
    }
    match fs::symlink_metadata(source) {
        Err(_) => true,
        Ok(sm) => {
            if sm.is_dir() && target_meta.is_dir() {
                is_empty_dir(source)
            } else if sm.is_file() && target_meta.is_file() {
                sm.len() == 0
            } else {
                false
            }
        }
    }
}

fn is_real_file(p: &Path) -> bool {
    fs::symlink_metadata(p)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

pub(crate) fn is_empty_dir(p: &Path) -> bool {
    match fs::read_dir(p) {
        Ok(mut it) => it.next().is_none(),
        Err(_) => false,
    }
}

/// Names of subdirectories (following symlinks) under `dir`, sorted.
fn dir_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && let Some(name) = entry.file_name().to_str()
            {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Absolute, lexically-normalized form (no fs access): resolves `.`/`..`
/// components against the parent of a relative link.
fn normalize(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn resolve_link(target: &Path) -> PathBuf {
    match fs::read_link(target) {
        Ok(dest) if dest.is_absolute() => dest,
        Ok(dest) => target.parent().map(|p| p.join(&dest)).unwrap_or(dest),
        Err(_) => target.to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// Applying

/// Apply a plan. `Create`/`Broken` link immediately; `Adopt` only when
/// `adopt` is true (move/copy target content into the canonical source,
/// then symlink back — never overwriting an occupied source); `Conflict`
/// entries are skipped. Afterwards repo-local links are recorded in
/// `<repo>/.git/info/exclude`.
pub fn apply_links(store: &Store, plans: &[LinkPlan], adopt: bool) -> io::Result<ApplyReport> {
    let mut report = ApplyReport {
        entries: plans.to_vec(),
        ..ApplyReport::default()
    };
    let mut exclude_targets: Vec<PathBuf> = Vec::new();

    for plan in plans {
        let acted = match plan.action {
            LinkAction::Ok => {
                exclude_targets.push(plan.target.clone());
                false
            }
            LinkAction::Create => match make_link(&plan.source, &plan.target) {
                Ok(()) => {
                    report.created += 1;
                    exclude_targets.push(plan.target.clone());
                    true
                }
                Err(_) => {
                    report.skipped_conflict += 1;
                    false
                }
            },
            LinkAction::Broken => match make_link(&plan.source, &plan.target) {
                Ok(()) => {
                    report.fixed_broken += 1;
                    exclude_targets.push(plan.target.clone());
                    true
                }
                Err(_) => {
                    report.skipped_conflict += 1;
                    false
                }
            },
            LinkAction::Adopt => {
                if !adopt {
                    report.skipped_conflict += 1;
                    false
                } else {
                    match adopt_into(&plan.source, &plan.target) {
                        Ok(true) => {
                            report.adopted += 1;
                            exclude_targets.push(plan.target.clone());
                            true
                        }
                        _ => {
                            report.skipped_conflict += 1;
                            false
                        }
                    }
                }
            }
            LinkAction::Conflict => {
                report.skipped_conflict += 1;
                false
            }
        };
        let _ = acted;
    }

    if let Some(root) = &store.repo_root {
        let repo_targets: Vec<PathBuf> = exclude_targets
            .into_iter()
            .filter(|t| t.starts_with(root))
            .collect();
        git_exclude(root, &repo_targets)?;
    }
    Ok(report)
}

/// Create `target` as a symlink to `source`, replacing a dangling symlink
/// or absent target. Non-unix platforms cannot link: the caller counts
/// those entries as skipped.
fn make_link(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        match fs::symlink_metadata(target) {
            Ok(m) if m.file_type().is_symlink() => fs::remove_file(target)?,
            Ok(m) if m.is_dir() => fs::remove_dir_all(target)?,
            Ok(_) => fs::remove_file(target)?,
            Err(_) => {}
        }
        std::os::unix::fs::symlink(source, target)
    }
    #[cfg(not(unix))]
    {
        let _ = (source, target);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks need unix",
        ))
    }
}

/// Move (rename, falling back to copy) `target` into `source`, then link
/// `target -> source`. Returns `Ok(false)` without touching anything when
/// the source is already occupied by real content.
fn adopt_into(source: &Path, target: &Path) -> io::Result<bool> {
    if let Ok(sm) = fs::symlink_metadata(source) {
        let placeholder = (sm.is_dir() && is_empty_dir(source)) || (sm.is_file() && sm.len() == 0);
        if !placeholder {
            return Ok(false);
        }
        if sm.is_dir() {
            fs::remove_dir(source)?;
        } else {
            fs::remove_file(source)?;
        }
    }
    if let Some(parent) = source.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(target, source).is_err() {
        copy_any(target, source)?;
        if target.is_dir() {
            fs::remove_dir_all(target)?;
        } else {
            fs::remove_file(target)?;
        }
    }
    make_link(source, target)?;
    Ok(true)
}

fn copy_any(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_any(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// .git/info/exclude

const EXCLUDE_HEADER: &str = "# everycode-managed";
const EXCLUDE_FOOTER: &str = "# end everycode-managed";

/// Maintain the `# everycode-managed` block in `.git/info/exclude` listing
/// the given repo-relative target paths. Idempotent; lines outside the
/// block are preserved verbatim. Replaces any previous managed block.
pub fn git_exclude(repo_root: &Path, targets: &[PathBuf]) -> io::Result<()> {
    let exclude = exclude_path(repo_root);
    if let Some(parent) = exclude.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&exclude).unwrap_or_default();

    let mut kept: Vec<&str> = Vec::new();
    let mut in_block = false;
    for line in existing.lines() {
        if line.trim() == EXCLUDE_HEADER {
            in_block = true;
            continue;
        }
        if line.trim() == EXCLUDE_FOOTER {
            in_block = false;
            continue;
        }
        if !in_block {
            kept.push(line);
        }
    }
    while matches!(kept.last(), Some(l) if l.is_empty()) {
        kept.pop();
    }

    let mut rels: Vec<String> = Vec::new();
    for t in targets {
        let rel = t.strip_prefix(repo_root).unwrap_or(t);
        let s = rel.to_string_lossy().replace('\\', "/");
        if !s.is_empty() && s != "." && !rels.contains(&s) {
            rels.push(s);
        }
    }

    let mut out = String::new();
    for line in &kept {
        out.push_str(line);
        out.push('\n');
    }
    if !rels.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(EXCLUDE_HEADER);
        out.push('\n');
        for rel in &rels {
            out.push_str(rel);
            out.push('\n');
        }
        out.push_str(EXCLUDE_FOOTER);
        out.push('\n');
    }
    fs::write(&exclude, out)
}

/// `<repo>/.git/info/exclude`, honoring `gitdir:` files for worktrees.
fn exclude_path(repo_root: &Path) -> PathBuf {
    let dot_git = repo_root.join(".git");
    if dot_git.is_file()
        && let Ok(text) = fs::read_to_string(&dot_git)
        && let Some(dir) = text.trim().strip_prefix("gitdir:")
    {
        let dir = PathBuf::from(dir.trim());
        let base = if dir.is_absolute() {
            dir
        } else {
            repo_root.join(dir)
        };
        return base.join("info").join("exclude");
    }
    dot_git.join("info").join("exclude")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        home: PathBuf,
        repo: PathBuf,
        store: Store,
    }

    impl Fixture {
        fn new(tag: &str) -> Fixture {
            let root = crate::test_support::temp_dir(tag);
            let home = root.join("home");
            let repo = root.join("repo");
            fs::create_dir_all(repo.join(".git")).unwrap();
            fs::create_dir_all(&home).unwrap();
            let store = Store::resolve(&home, &repo);
            store.ensure().unwrap();
            Fixture { home, repo, store }
        }

        fn plan_for(&self, target: &Path) -> LinkPlan {
            plan_links(&self.store)
                .into_iter()
                .find(|p| p.target == target)
                .unwrap_or_else(|| panic!("no plan for {}", target.display()))
        }

        fn canonical_instructions(&self) -> PathBuf {
            self.store.repo.clone().unwrap().join("instructions.md")
        }
    }

    #[test]
    fn create_then_ok_then_broken() {
        let fx = Fixture::new("links-create");
        let claude_md = fx.repo.join("CLAUDE.md");

        let plan = fx.plan_for(&claude_md);
        assert_eq!(plan.action, LinkAction::Create);
        assert_eq!(plan.category, "instructions");

        let report = apply_links(&fx.store, &[plan], false).unwrap();
        assert_eq!(report.created, 1);
        assert_eq!(
            fs::read_link(&claude_md).unwrap(),
            fx.canonical_instructions()
        );

        // Re-planning a healthy projection is Ok (source file now exists
        // via ensure? instructions.md is absent, so it is Broken—create it).
        fs::write(fx.canonical_instructions(), "rules\n").unwrap();
        assert_eq!(fx.plan_for(&claude_md).action, LinkAction::Ok);

        // Dangling symlink elsewhere is Broken and gets replaced.
        let agents = fx.repo.join("AGENTS.md");
        let _ = fs::remove_file(&agents);
        symlink("/nonexistent/elsewhere", &agents).unwrap();
        assert_eq!(fx.plan_for(&agents).action, LinkAction::Broken);
        let report = apply_links(&fx.store, &plan_links(&fx.store), false).unwrap();
        assert!(report.fixed_broken >= 1, "{report:?}");
        assert_eq!(fs::read_link(&agents).unwrap(), fx.canonical_instructions());
    }

    #[test]
    fn conflict_is_never_overwritten() {
        let fx = Fixture::new("links-conflict");
        fs::write(fx.canonical_instructions(), "canonical\n").unwrap();
        let claude_md = fx.repo.join("CLAUDE.md");
        fs::write(&claude_md, "hand edited\n").unwrap();

        let plan = fx.plan_for(&claude_md);
        assert_eq!(plan.action, LinkAction::Conflict);

        let report = apply_links(&fx.store, &[plan], true).unwrap();
        assert_eq!(report.skipped_conflict, 1);
        assert_eq!(report.adopted, 0);
        assert_eq!(fs::read_to_string(&claude_md).unwrap(), "hand edited\n");
        assert_eq!(
            fs::read_to_string(fx.canonical_instructions()).unwrap(),
            "canonical\n"
        );
    }

    #[test]
    fn adopt_moves_real_claude_md_into_canonical() {
        let fx = Fixture::new("links-adopt-claude");
        // No AGENTS.md, no canonical instructions: real CLAUDE.md is adoptable.
        let claude_md = fx.repo.join("CLAUDE.md");
        fs::write(&claude_md, "my project rules\n").unwrap();

        let plan = fx.plan_for(&claude_md);
        assert_eq!(plan.action, LinkAction::Adopt);
        assert_eq!(plan.source, fx.canonical_instructions());

        // Without --adopt nothing moves.
        let report = apply_links(&fx.store, std::slice::from_ref(&plan), false).unwrap();
        assert_eq!(report.adopted, 0);
        assert_eq!(
            fs::read_to_string(&claude_md).unwrap(),
            "my project rules\n"
        );
        assert!(!fx.canonical_instructions().exists());

        let report = apply_links(&fx.store, &plan_links(&fx.store), true).unwrap();
        assert_eq!(report.adopted, 1);
        assert_eq!(
            fs::read_to_string(fx.canonical_instructions()).unwrap(),
            "my project rules\n"
        );
        assert_eq!(
            fs::read_link(&claude_md).unwrap(),
            fx.canonical_instructions()
        );
        // AGENTS.md now projects to the same canonical file.
        assert_eq!(
            fs::read_link(fx.repo.join("AGENTS.md")).unwrap(),
            fx.canonical_instructions()
        );
    }

    #[test]
    fn agents_md_is_canonical_when_present() {
        let fx = Fixture::new("links-agents-canonical");
        let agents = fx.repo.join("AGENTS.md");
        fs::write(&agents, "agents rules\n").unwrap();

        let plans = plan_links(&fx.store);
        // No plan targets the source itself…
        assert!(!plans.iter().any(|p| p.target == agents));
        // …and CLAUDE.md projects onto AGENTS.md.
        let plan = fx.plan_for(&fx.repo.join("CLAUDE.md"));
        assert_eq!(plan.source, agents);
        assert_eq!(plan.action, LinkAction::Create);

        let report = apply_links(&fx.store, &[plan], false).unwrap();
        assert_eq!(report.created, 1);
        assert_eq!(fs::read_link(fx.repo.join("CLAUDE.md")).unwrap(), agents);
        assert_eq!(
            fs::read_to_string(fx.repo.join("CLAUDE.md")).unwrap(),
            "agents rules\n"
        );
    }

    #[test]
    fn adopt_repo_skill_from_claude_dir() {
        let fx = Fixture::new("links-adopt-skill");
        let skill = fx.repo.join(".claude/skills/demo");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "# demo\n").unwrap();

        let plan = fx.plan_for(&skill);
        assert_eq!(plan.action, LinkAction::Adopt);
        assert_eq!(plan.category, "repo-skills");
        assert_eq!(
            plan.source,
            fx.store.repo.clone().unwrap().join("skills/demo")
        );

        apply_links(&fx.store, &plan_links(&fx.store), true).unwrap();
        let canonical = fx.store.repo.clone().unwrap().join("skills/demo/SKILL.md");
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "# demo\n");
        assert_eq!(
            fs::read_link(&skill).unwrap(),
            fx.store.repo.clone().unwrap().join("skills/demo")
        );
        // Other projections are now symlinks too.
        assert!(fx.repo.join(".opencode/skill/demo").is_symlink());
        assert!(fx.repo.join(".agents/skills/demo").is_symlink());
    }

    #[test]
    fn adopt_project_memory_into_empty_canonical() {
        let fx = Fixture::new("links-memory");
        let slug = project_slug(&fx.repo);
        let target = fx.home.join(".claude/projects").join(&slug).join("memory");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("notes.md"), "remember this\n").unwrap();

        // Canonical `.everycode/memory` exists but is empty (from ensure()).
        let plan = fx.plan_for(&target);
        assert_eq!(plan.action, LinkAction::Adopt);
        assert_eq!(plan.category, "project-memory");

        apply_links(&fx.store, &[plan], true).unwrap();
        let canonical = fx.store.repo.clone().unwrap().join("memory/notes.md");
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "remember this\n");
        assert!(target.is_symlink());
    }

    #[test]
    fn git_exclude_block_is_idempotent_and_preserves_lines() {
        let fx = Fixture::new("links-exclude");
        let exclude = fx.repo.join(".git/info/exclude");
        fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        fs::write(&exclude, "*.log\n# mine\n").unwrap();

        let targets = vec![
            fx.repo.join("CLAUDE.md"),
            fx.repo.join(".claude/skills/demo"),
        ];
        git_exclude(&fx.repo, &targets).unwrap();
        let once = fs::read_to_string(&exclude).unwrap();
        git_exclude(&fx.repo, &targets).unwrap();
        let twice = fs::read_to_string(&exclude).unwrap();

        assert_eq!(once, twice);
        assert_eq!(once.matches(EXCLUDE_HEADER).count(), 1);
        assert!(once.contains("*.log\n"));
        assert!(once.contains("# mine\n"));
        assert!(once.contains("CLAUDE.md\n"));
        assert!(once.contains(".claude/skills/demo\n"));
        assert!(once.trim_end().ends_with(EXCLUDE_FOOTER));
    }

    #[test]
    fn apply_writes_git_exclude_for_created_links() {
        let fx = Fixture::new("links-apply-exclude");
        apply_links(&fx.store, &plan_links(&fx.store), false).unwrap();
        let exclude = fs::read_to_string(fx.repo.join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("CLAUDE.md"), "{exclude}");
        assert!(exclude.contains(".opencode/instructions.md"), "{exclude}");

        // Applying again (now Ok/Create mix) never duplicates the block.
        apply_links(&fx.store, &plan_links(&fx.store), false).unwrap();
        let again = fs::read_to_string(fx.repo.join(".git/info/exclude")).unwrap();
        assert_eq!(again.matches(EXCLUDE_HEADER).count(), 1);
    }

    #[test]
    fn global_skill_projection_targets_all_harnesses() {
        let fx = Fixture::new("links-global-skill");
        let skill = fx.store.global.join("skills/shared");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "# shared\n").unwrap();

        for target in [
            fx.home.join(".claude/skills/shared"),
            fx.home.join(".agents/skills/shared"),
            fx.home.join(".codex/skills/shared"),
        ] {
            let plan = fx.plan_for(&target);
            assert_eq!(plan.action, LinkAction::Create, "{}", target.display());
            assert_eq!(plan.category, "global-skills");
        }
    }
}
