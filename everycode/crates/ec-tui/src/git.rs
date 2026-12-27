//! Git as the panel and the orchestrator need it. Every call blocks, so make
//! it on a background thread.

use crate::diff::{self, DiffLine, FileDiff, Mark};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What [`changes`] shows of files git doesn't track yet.
const UNTRACKED_BYTES: u64 = 200 * 1024;
const UNTRACKED_FILES: usize = 200;
/// Branches made by [`add_worktree`], and the only ones removed again.
const BRANCHES: &str = "everycode/";
const SLUG_MAX: usize = 40;

/// What [`land`] brought into the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub files: usize,
}

fn command(dir: &Path) -> Command {
    let mut cmd = ec_proc::command("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=false"])
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Messages are read below.
        .env("LC_ALL", "C");
    // Set inside hooks; they would override -C.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(name);
    }
    if cfg!(test) {
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
    }
    cmd
}

/// Standard output, or git's own complaint in one line.
fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("hint:"))
        .collect();
    Err(if lines.is_empty() {
        format!("git failed ({})", out.status)
    } else {
        lines.join("; ")
    })
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = run(command(dir).args(args))?;
    Ok(String::from_utf8_lossy(&out)
        .trim_end_matches('\n')
        .to_owned())
}

fn nul_list(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
}

fn root(dir: &Path) -> Result<PathBuf, String> {
    git(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

fn git_dir(dir: &Path, which: &str) -> Result<PathBuf, String> {
    git(dir, &["rev-parse", "--path-format=absolute", which]).map(PathBuf::from)
}

pub fn branch(dir: &Path) -> Option<String> {
    git(dir, &["symbolic-ref", "--short", "-q", "HEAD"])
        .or_else(|_| git(dir, &["rev-parse", "--short", "HEAD"]))
        .ok()
}

/// Everything that differs from HEAD, then untracked files. Paths are absolute.
pub fn changes(dir: &Path) -> Result<Vec<FileDiff>, String> {
    let root = root(dir)?;
    let base = git(&root, &["rev-parse", "-q", "--verify", "HEAD"])
        // The empty tree, before the first commit.
        .or_else(|_| git(&root, &["hash-object", "-t", "tree", "--stdin"]))?;
    let patch = run(command(&root).args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        &base,
        "--",
    ]))?;
    let mut files = diff::parse(&String::from_utf8_lossy(&patch), "");
    let others = run(command(&root).args(["ls-files", "--others", "--exclude-standard", "-z"]))?;
    let others: Vec<String> = nul_list(&others).collect();
    files.extend(
        others
            .iter()
            .take(UNTRACKED_FILES)
            .map(|p| untracked(&root, p)),
    );
    for file in &mut files {
        file.path = root.join(&file.path).display().to_string();
    }
    if let Some(left) = others.len().checked_sub(UNTRACKED_FILES + 1) {
        files.push(FileDiff {
            path: format!("{} more new files", left + 1),
            note: "not shown".into(),
            lines: Vec::new(),
        });
    }
    Ok(files)
}

fn untracked(root: &Path, path: &str) -> FileDiff {
    let full = root.join(path);
    let mut bytes = Vec::new();
    let note = match fs::symlink_metadata(&full) {
        Err(_) => "new, unreadable",
        Ok(m) if m.is_symlink() => "new link",
        Ok(m) if m.is_dir() => "new folder with its own repository",
        Ok(m) if !m.is_file() => "new, not a regular file",
        Ok(m) if m.len() > UNTRACKED_BYTES => "new, too large to show",
        Ok(_) => match fs::File::open(&full)
            .and_then(|f| f.take(UNTRACKED_BYTES).read_to_end(&mut bytes))
        {
            Err(_) => "new, unreadable",
            Ok(_) if bytes.contains(&0) => "new, binary",
            Ok(_) => "new",
        },
    };
    let lines = if note == "new" {
        String::from_utf8_lossy(&bytes)
            .lines()
            .zip(1..)
            .map(|(text, n)| DiffLine {
                mark: Mark::Added,
                old: None,
                new: Some(n),
                text: text.to_owned(),
            })
            .collect()
    } else {
        Vec::new()
    };
    FileDiff {
        path: path.to_owned(),
        note: note.into(),
        lines,
    }
}

/// At most 40 characters of a-z, 0-9 and dashes from the first words.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for word in text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if out.is_empty() {
            out = word.chars().take(SLUG_MAX).collect();
        } else if out.len() + 1 + word.len() <= SLUG_MAX {
            out = out + "-" + word;
        } else {
            break;
        }
    }
    if out.is_empty() {
        out = "task".into();
    }
    out.to_ascii_lowercase()
}

pub fn add_worktree(dir: &Path, base: &Path, name: &str) -> Result<PathBuf, String> {
    let root = root(dir)?;
    let inside = git(dir, &["rev-parse", "--show-prefix"])?;
    git(&root, &["rev-parse", "-q", "--verify", "HEAD"])
        .map_err(|_| "the repository has no commits yet".to_owned())?;
    // The main checkout is listed first; a worktree's own folder name is not the repository's.
    let list = git(&root, &["worktree", "list", "--porcelain"])?;
    let main = list.lines().find_map(|l| l.strip_prefix("worktree "));
    let repo = main
        .and_then(|m| Path::new(m).file_name())
        .ok_or("cannot tell the repository's name")?;
    let base = std::path::absolute(base)
        .map_err(|e| e.to_string())?
        .join(repo);
    let stem = slug(name);
    let (dest, branch) = (1..)
        .map(|n| match n {
            1 => stem.clone(),
            n => format!("{stem}-{n}"),
        })
        .map(|name| (base.join(&name), format!("{BRANCHES}{name}")))
        .find(|(dest, branch)| {
            let head = format!("refs/heads/{branch}");
            !dest.exists() && git(&root, &["show-ref", "--verify", "-q", &head]).is_err()
        })
        .ok_or("no free worktree name")?;
    run(command(&root)
        .args(["worktree", "add", "-b", &branch])
        .arg(&dest)
        .arg("HEAD"))?;
    let sub = dest.join(inside);
    // An untracked subfolder isn't checked out.
    fs::create_dir_all(&sub).map_err(|e| e.to_string())?;
    Ok(sub)
}

/// A file in the worktree's git folder, gone when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(dir: &Path, name: &str) -> Self {
        Self(dir.join(format!("{name}-{}", std::process::id())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The worktree as a tree object, through an index of its own.
fn snapshot(root: &Path, gitdir: &Path) -> Result<String, String> {
    if !git(root, &["ls-files", "-u"])?.is_empty() {
        return Err("the worktree has an unfinished merge".into());
    }
    let index = Scratch::new(gitdir, "everycode-index");
    let real = gitdir.join("index");
    if real.exists() {
        // Keeps force-added files. The time must survive the copy, or git
        // trusts entries written in the same instant as the index.
        let copy = fs::copy(&real, &index.0)
            .and_then(|_| fs::metadata(&real)?.modified())
            .and_then(|t| {
                fs::File::options()
                    .write(true)
                    .open(&index.0)?
                    .set_modified(t)
            });
        copy.map_err(|e| format!("cannot copy the index: {e}"))?;
    }
    let with = |args: &[&str]| run(command(root).env("GIT_INDEX_FILE", &index.0).args(args));
    with(&["add", "-A"])?;
    let tree = with(&["write-tree"])?;
    Ok(String::from_utf8_lossy(&tree).trim().to_owned())
}

/// Bring what `worktree` changed since it branched off into `target`'s
/// checkout, uncommitted. All of it or nothing.
pub fn land(worktree: &Path, target: &Path) -> Result<Landing, String> {
    let (from, to) = (root(worktree)?, root(target)?);
    if from == to {
        return Err("the worktree and the target are the same checkout".into());
    }
    if git_dir(&from, "--git-common-dir")? != git_dir(&to, "--git-common-dir")? {
        return Err("the worktree and the target are different repositories".into());
    }
    let heads = (
        git(&from, &["rev-parse", "HEAD"])?,
        git(&to, &["rev-parse", "HEAD"])?,
    );
    let base = git(&from, &["merge-base", &heads.0, &heads.1])?;
    let gitdir = git_dir(&from, "--git-dir")?;
    let tree = snapshot(&from, &gitdir)?;
    let diff = |extra: &[&str]| {
        run(command(&from)
            .args(["diff", "--no-renames", "--no-ext-diff", "--no-textconv"])
            .args(extra)
            .args([&base, &tree, "--"]))
    };
    // ":oldmode newmode ..." then the path, NUL separated.
    let raw = diff(&["--raw", "-z"])?;
    let entries: Vec<String> = nul_list(&raw).collect();
    let mut touched = Vec::new();
    let mut nested = Vec::new();
    for pair in entries.as_chunks::<2>().0 {
        if pair[0].split(' ').take(2).any(|m| m.ends_with("160000")) {
            nested.push(pair[1].as_str());
        }
        touched.push(pair[1].as_str());
    }
    if touched.is_empty() {
        return Err("nothing to bring back: the worktree has no changes".into());
    }
    if !nested.is_empty() {
        return Err(format!(
            "cannot bring back nested repositories or submodules: {}",
            nested.join(", ")
        ));
    }
    let status = run(command(&to).args([
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=all",
    ]))?;
    let dirty: HashSet<String> = nul_list(&status)
        .filter_map(|e| e.get(3..).map(str::to_owned))
        .collect();
    let both: Vec<&str> = touched
        .iter()
        .copied()
        .filter(|p| dirty.contains(*p))
        .collect();
    if !both.is_empty() {
        return Err(format!(
            "the target has uncommitted changes in: {}",
            both.join(", ")
        ));
    }
    let patch = Scratch::new(&gitdir, "everycode-patch");
    let bytes = diff(&[
        "--binary",
        "--full-index",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ])?;
    fs::write(&patch.0, bytes).map_err(|e| format!("cannot write the patch: {e}"))?;
    let apply = |check: &[&str]| {
        run(command(&to)
            .args(["apply", "--whitespace=nowarn"])
            .args(check)
            .arg(&patch.0))
    };
    if let Err(why) = apply(&["--check"]) {
        let failed: Vec<&str> = touched
            .iter()
            .copied()
            .filter(|p| {
                why.split("; ").any(|l| {
                    l.starts_with(&format!("error: {p}: "))
                        || l.starts_with(&format!("error: patch failed: {p}:"))
                })
            })
            .collect();
        return Err(if failed.is_empty() {
            format!("the changes don't apply: {why}")
        } else {
            format!("the changes conflict in: {}", failed.join(", "))
        });
    }
    apply(&[])?;
    Ok(Landing {
        files: touched.len(),
    })
}

/// The root, shared git folder and branch of a worktree made by
/// [`add_worktree`]. `worktree` may be any folder in it.
fn own_worktree(worktree: &Path) -> Result<(PathBuf, PathBuf, String), String> {
    let root = root(worktree)?;
    let common = git_dir(&root, "--git-common-dir")?;
    let branch = git(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_default();
    if git_dir(&root, "--git-dir")? == common || !branch.starts_with(BRANCHES) {
        return Err(format!("{} is not an everycode worktree", root.display()));
    }
    Ok((root, common, branch))
}

/// What [`remove_worktree`] would destroy, when there is something.
pub fn only_here(worktree: &Path) -> Result<Option<&'static str>, String> {
    let (root, _, branch) = own_worktree(worktree)?;
    let status = ["status", "--porcelain", "--untracked-files=all"];
    if !git(&root, &status)?.is_empty() {
        return Ok(Some("uncommitted changes"));
    }
    let (head, exclude) = (
        format!("refs/heads/{branch}"),
        format!("--exclude={branch}"),
    );
    let others = ["--not", &exclude, "--branches", "--remotes"];
    let count = git(
        &root,
        &[&["rev-list", "--count", &head][..], &others].concat(),
    )?;
    Ok((count != "0").then_some("commits that are on no other branch"))
}

/// Remove a worktree made by [`add_worktree`] and its branch, with all that is
/// in it.
pub fn remove_worktree(worktree: &Path) -> Result<(), String> {
    let (root, common, branch) = own_worktree(worktree)?;
    // Run from the git folder: the worktree is about to go.
    run(command(&common)
        .args(["worktree", "remove", "--force"])
        .arg(&root))?;
    git(&common, &["branch", "-D", &branch])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(dir, &[&id[..], args].concat()).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn put(dir: &Path, path: &str, text: &[u8]) {
        let full = dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn commit(dir: &Path) {
        sh(dir, &["add", "-A"]);
        sh(dir, &["commit", "-qm", "c"]);
    }

    /// A repository "repo" with a.txt, b.txt and sub/c.txt committed.
    fn repo() -> (TempDir, PathBuf) {
        let tmp = TempDir::new();
        let dir = tmp.path().join("repo");
        fs::create_dir(&dir).unwrap();
        sh(&dir, &["init", "-qb", "main"]);
        put(&dir, "a.txt", b"one\ntwo\nthree\n");
        put(&dir, "b.txt", b"keep\n");
        put(&dir, "sub/c.txt", b"sea\n");
        commit(&dir);
        (tmp, dir)
    }

    fn summary(dir: &Path) -> Vec<(String, String, usize, usize)> {
        let root = root(dir).unwrap();
        changes(dir)
            .unwrap()
            .into_iter()
            .map(|f| {
                let (a, r) = diff::tally(&f.lines);
                let path = Path::new(&f.path).strip_prefix(&root);
                let path = path.map_or(f.path.clone(), |p| p.display().to_string());
                (path, f.note, a, r)
            })
            .collect()
    }

    fn row(p: &str, note: &str, a: usize, r: usize) -> (String, String, usize, usize) {
        (p.into(), note.into(), a, r)
    }

    #[test]
    fn slug_table() {
        for (text, want) in [
            ("Fix the Login bug!", "fix-the-login-bug"),
            ("", "task"),
            ("日本語 ??", "task"),
            ("../../etc", "etc"),
            (
                "aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd",
                "aaaaaaaaaa-bbbbbbbbbb-cccccccccc",
            ),
            (&"x".repeat(60), &"x".repeat(40)),
        ] {
            assert_eq!(slug(text), want, "{text:?}");
        }
    }

    #[test]
    fn branch_and_errors() {
        let (tmp, dir) = repo();
        assert_eq!(branch(&dir).as_deref(), Some("main"));
        sh(&dir, &["checkout", "-q", "--detach"]);
        assert!(branch(&dir).is_some_and(|b| b.len() >= 7 && b != "main"));
        assert_eq!(branch(tmp.path()), None);
        let err = changes(tmp.path()).unwrap_err();
        assert!(
            err.contains("not a git repository") && !err.contains('\n'),
            "{err}"
        );
    }

    #[test]
    fn changes_cover_the_repository_from_a_subfolder() {
        let (_tmp, dir) = repo();
        put(&dir, "a.txt", b"one\n2\nthree\n");
        sh(&dir, &["add", "a.txt"]);
        sh(&dir, &["mv", "b.txt", "moved b.txt"]);
        put(&dir, "sub/new é.txt", b"x\ny\n");
        put(&dir, "bin", b"\0\x01");
        put(&dir, "big", &vec![b'a'; UNTRACKED_BYTES as usize + 1]);
        assert_eq!(
            summary(&dir.join("sub")),
            [
                row("a.txt", "", 1, 1),
                row("moved b.txt", "renamed from b.txt", 0, 0),
                row("big", "new, too large to show", 0, 0),
                row("bin", "new, binary", 0, 0),
                row("sub/new é.txt", "new", 2, 0),
            ]
        );
    }

    #[test]
    fn changes_before_the_first_commit() {
        let tmp = TempDir::new();
        sh(tmp.path(), &["init", "-qb", "main"]);
        put(tmp.path(), "staged", b"a\n");
        sh(tmp.path(), &["add", "staged"]);
        put(tmp.path(), "loose", b"b\n");
        assert_eq!(
            summary(tmp.path()),
            [row("staged", "new", 1, 0), row("loose", "new", 1, 0)]
        );
        assert_eq!(branch(tmp.path()).as_deref(), Some("main"));
        assert!(add_worktree(tmp.path(), &tmp.path().join("w"), "x").is_err());
    }

    #[test]
    fn many_untracked_files_are_counted() {
        let (_tmp, dir) = repo();
        for i in 0..UNTRACKED_FILES + 3 {
            put(&dir, &format!("n{i:03}"), b"x");
        }
        let files = changes(&dir).unwrap();
        assert_eq!(files.len(), UNTRACKED_FILES + 1);
        assert_eq!(files.last().unwrap().path, "3 more new files");
    }

    #[test]
    fn worktrees_get_free_names_and_keep_the_subfolder() {
        let (tmp, dir) = repo();
        let base = tmp.path().join("trees");
        for want in ["fix", "fix-2", "fix-3"] {
            let got = add_worktree(&dir.join("sub"), &base, "fix").unwrap();
            assert_eq!(got, base.join("repo").join(want).join("sub"));
            assert_eq!(branch(&got), Some(format!("everycode/{want}")));
        }
        // From inside a worktree the folder is still the repository's.
        let from = base.join("repo/fix");
        let got = add_worktree(&from, &base, "../up").unwrap();
        assert_eq!(got, base.join("repo/up/"));
    }

    #[test]
    fn land_brings_everything_back_uncommitted() {
        let (tmp, dir) = repo();
        put(&dir, ".gitignore", b"forced\n");
        commit(&dir);
        let wt = add_worktree(&dir.join("sub"), &tmp.path().join("t"), "w").unwrap();
        let top = root(&wt).unwrap();
        put(&top, "a.txt", b"one\n2\nthree\n");
        commit(&top);
        sh(&top, &["mv", "b.txt", "renamed.txt"]);
        fs::remove_file(top.join("sub/c.txt")).unwrap();
        put(&top, "sub/pic.bin", b"\0\xff\0binary");
        put(&top, "forced", b"f\n");
        sh(&top, &["add", "-f", "forced"]);
        put(&top, "renamed.txt", b"kept\n");
        // The target moved on in another file and has its own loose work.
        put(&dir, "other", b"o\n");
        commit(&dir);
        put(&dir, "mine", b"m\n");
        let before = sh(&top, &["status", "--porcelain"]);
        let head = sh(&dir, &["rev-parse", "HEAD"]);

        assert_eq!(land(&wt, &dir), Ok(Landing { files: 6 }));

        assert_eq!(sh(&top, &["status", "--porcelain"]), before);
        assert_eq!(sh(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(sh(&dir, &["diff", "--cached", "--name-only"]), "");
        for (path, want) in [
            ("a.txt", Some(&b"one\n2\nthree\n"[..])),
            ("b.txt", None),
            ("renamed.txt", Some(b"kept\n")),
            ("sub/c.txt", None),
            ("sub/pic.bin", Some(b"\0\xff\0binary")),
            ("forced", Some(b"f\n")),
            ("mine", Some(b"m\n")),
        ] {
            assert_eq!(fs::read(dir.join(path)).ok().as_deref(), want, "{path}");
        }
    }

    #[test]
    fn land_changes_nothing_when_it_cannot_take_everything() {
        type Setup = fn(&Path, &Path);
        let cases: [(&str, Setup, &str); 5] = [
            (
                "dirty target",
                |dir, wt| {
                    put(wt, "a.txt", b"theirs\n");
                    put(wt, "b.txt", b"new\n");
                    put(dir, "a.txt", b"mine\n");
                },
                "uncommitted changes in: a.txt",
            ),
            (
                "untracked in the way",
                |dir, wt| {
                    put(wt, "n", b"theirs\n");
                    put(dir, "n", b"mine\n");
                },
                "uncommitted changes in: n",
            ),
            (
                "conflicting commits",
                |dir, wt| {
                    put(wt, "a.txt", b"theirs\n");
                    put(wt, "b.txt", b"new\n");
                    put(dir, "a.txt", b"mine\n");
                    commit(dir);
                },
                "conflict in: a.txt",
            ),
            ("nothing", |_, _| {}, "nothing to bring back"),
            (
                "nested repository",
                |_, wt| {
                    let inner = wt.join("inner");
                    fs::create_dir(&inner).unwrap();
                    sh(&inner, &["init", "-q"]);
                    put(&inner, "f", b"f");
                    commit(&inner);
                },
                "nested repositories or submodules: inner",
            ),
        ];
        for (name, setup, want) in cases {
            let (tmp, dir) = repo();
            let wt = add_worktree(&dir, &tmp.path().join("t"), "w").unwrap();
            setup(&dir, &wt);
            let state = |d: &Path| (sh(d, &["status", "--porcelain"]), sh(d, &["diff", "HEAD"]));
            let before = state(&dir);
            let err = land(&wt, &dir).unwrap_err();
            assert!(err.contains(want), "{name}: {err}");
            assert_eq!(state(&dir), before, "{name}");
        }
        let (_tmp, dir) = repo();
        let (_other, stranger) = repo();
        assert!(land(&dir, &dir).is_err());
        assert!(land(&stranger, &dir).is_err());
    }

    #[test]
    fn what_only_a_worktree_has_is_named() {
        type Setup = fn(&Path, &Path);
        let cases: [(&str, Setup, Option<&'static str>); 4] = [
            ("untouched", |_, _| {}, None),
            (
                "uncommitted",
                |_, wt| put(wt, "n", b"x"),
                Some("uncommitted changes"),
            ),
            (
                "commits of its own",
                |_, wt| {
                    put(wt, "n", b"x");
                    commit(wt);
                },
                Some("commits that are on no other branch"),
            ),
            (
                "commits merged elsewhere",
                |dir, wt| {
                    put(wt, "n", b"x");
                    commit(wt);
                    sh(dir, &["merge", "-q", "everycode/w"]);
                },
                None,
            ),
        ];
        for (name, setup, lost) in cases {
            let (tmp, dir) = repo();
            let wt = add_worktree(&dir.join("sub"), &tmp.path().join("t"), "w").unwrap();
            let top = root(&wt).unwrap();
            setup(&dir, &top);
            assert_eq!(only_here(&wt), Ok(lost), "{name}");
            assert_eq!(remove_worktree(&wt), Ok(()), "{name}");
            assert!(!top.exists(), "{name}");
            assert_eq!(sh(&dir, &["branch", "--list", "everycode/*"]), "", "{name}");
        }
    }

    #[test]
    fn remove_takes_only_everycode_worktrees() {
        let (tmp, dir) = repo();
        let other = tmp.path().join("other");
        sh(
            &dir,
            &["worktree", "add", "-qb", "feature", other.to_str().unwrap()],
        );
        sh(&dir, &["checkout", "-qb", "everycode/main-checkout"]);
        for path in [&dir, &other, &tmp.path().to_path_buf()] {
            assert!(remove_worktree(path).is_err(), "{path:?}");
            assert!(path.exists());
        }
    }
}
