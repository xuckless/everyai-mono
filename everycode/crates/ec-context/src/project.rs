//! What a project offers the composer: its files and its skills.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::links::skill_names;
use crate::store::{Store, claude_home, codex_home};

/// Folders a walk without git's ignore rules leaves out.
const SKIPPED: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "venv",
    "__pycache__",
];
const WALK_DIRS: usize = 5000;

/// Up to `limit` files, as sorted paths relative to `root`: what git tracks or
/// would, or a bounded walk outside a repository.
pub fn project_files(root: &Path, limit: usize) -> Vec<String> {
    git_files(root, limit)
        .unwrap_or_else(|| walk(root, limit))
        .into_iter()
        .collect()
}

fn git_files(root: &Path, limit: usize) -> Option<BTreeSet<String>> {
    let mut child = Command::new("git")
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut files = BTreeSet::new();
    for path in BufReader::new(child.stdout.take()?).split(0).flatten() {
        if files.len() >= limit {
            // Enough: closing the pipe would end it too, only later.
            let _ = child.kill();
            break;
        }
        let path = String::from_utf8_lossy(&path).into_owned();
        // Deleted files stay in the index until the next commit.
        if root.join(&path).symlink_metadata().is_ok() {
            files.insert(path);
        }
    }
    let status = child.wait().ok()?;
    (status.success() || !files.is_empty()).then_some(files)
}

fn walk(root: &Path, limit: usize) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let mut dirs = VecDeque::from([root.to_path_buf()]);
    for _ in 0..WALK_DIRS {
        let Some(dir) = dirs.pop_front() else {
            break;
        };
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                if !SKIPPED.contains(&&*name) {
                    dirs.push_back(entry.path());
                }
            } else if let Ok(rel) = entry.path().strip_prefix(root) {
                if files.len() >= limit {
                    return files;
                }
                files.insert(rel.to_string_lossy().into_owned());
            }
        }
    }
    files
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The folder's name, which is how harnesses call it.
    pub name: String,
    pub description: String,
    /// Its `SKILL.md`.
    pub path: PathBuf,
}

/// Every skill visible in this project, by name; the project's own win over
/// global ones.
pub fn skills(store: &Store) -> Vec<Skill> {
    let home = store.home();
    let repo = store.repo_root.iter().flat_map(|root| {
        [
            ".everycode/skills",
            ".claude/skills",
            ".agents/skills",
            ".opencode/skill",
            ".opencode/skills",
        ]
        .map(|dir| root.join(dir))
    });
    let global = [
        store.global.join("skills"),
        claude_home(&home).join("skills"),
        home.join(".agents/skills"),
        codex_home(&home).join("skills"),
        home.join(".config/opencode/skill"),
        home.join(".config/opencode/skills"),
    ];
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in repo.chain(global) {
        for name in skill_names(&dir) {
            let path = dir.join(&name).join("SKILL.md");
            found.entry(name).or_insert(path);
        }
    }
    found
        .into_iter()
        .map(|(name, path)| Skill {
            name,
            description: description(&fs::read_to_string(&path).unwrap_or_default()),
            path,
        })
        .collect()
}

/// `description` from a skill's YAML front matter: plain, quoted, or a block,
/// on one line.
fn description(text: &str) -> String {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return String::new();
    }
    let mut lines = lines.take_while(|l| l.trim_end() != "---");
    let Some(first) = lines.find_map(|l| l.strip_prefix("description:")) else {
        return String::new();
    };
    let first = first.trim();
    let block = first.starts_with(['|', '>']);
    // Indented lines go on with the value, as do blank ones in between.
    let value = Some(if block { "" } else { first })
        .into_iter()
        .chain(lines.take_while(|l| l.starts_with([' ', '\t']) || l.trim().is_empty()))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let quoted = |q: char| {
        value
            .strip_prefix(q)
            .and_then(|v| v.strip_suffix(q))
            .filter(|_| !block)
    };
    if let Some(inner) = quoted('"') {
        serde_json::from_str(&value).unwrap_or_else(|_| inner.to_owned())
    } else if let Some(inner) = quoted('\'') {
        inner.replace("''", "'")
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git, temp_dir, write};

    #[test]
    fn lists_files() {
        let root = temp_dir("files");
        for path in [
            "src/main.rs",
            "a b.txt",
            "gone.txt",
            "debug.log",
            "node_modules/x/index.js",
        ] {
            write(&root.join(path), "");
        }
        // Outside a repository: a walk.
        let walked = ["a b.txt", "debug.log", "gone.txt", "src/main.rs"];
        assert_eq!(project_files(&root, 100), walked);
        assert_eq!(project_files(&root, 2).len(), 2);

        write(&root.join(".gitignore"), "*.log\nnode_modules\n");
        git(&root, &["init", "-q"]);
        git(&root, &["add", "gone.txt"]);
        fs::remove_file(root.join("gone.txt")).unwrap();
        let listed = [".gitignore", "a b.txt", "src/main.rs"];
        assert_eq!(project_files(&root, 100), listed);
        assert_eq!(project_files(&root.join("src"), 100), ["main.rs"]);
        assert_eq!(project_files(&root, 2).len(), 2);
        assert!(project_files(&root.join("missing"), 100).is_empty());
    }

    #[test]
    fn descriptions() {
        let cases = [
            (
                "---\nname: a\ndescription: Does a: well\n---\nbody",
                "Does a: well",
            ),
            ("---\ndescription: \"Say \\\"hi\\\"\"\n---\n", "Say \"hi\""),
            ("---\ndescription: 'It''s it'\nname: a\n---\n", "It's it"),
            (
                "---\r\ndescription: >-\r\n  One\r\n\r\n  two\r\nname: a\r\n---\r\n",
                "One two",
            ),
            ("---\ndescription: |\n  \"One\" two\n---\n", "\"One\" two"),
            ("---\ndescription: One\n  two\nother: x\n---\n", "One two"),
            ("---\nname: a\n---\ndescription: in the body\n", ""),
            ("# No front matter\ndescription: x\n", ""),
            ("", ""),
        ];
        for (text, expected) in cases {
            assert_eq!(description(text), expected, "{text}");
        }
    }

    #[test]
    fn project_skills_win_over_global_ones() {
        let root = temp_dir("skills");
        let (home, repo) = (root.join("home"), root.join("repo"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        for (path, description) in [
            ("repo/.agents/skills/both", "project"),
            ("home/.claude/skills/both", "global"),
            ("home/.codex/skills/.system", "hidden"),
            ("home/.config/opencode/skills/own", "opencode"),
        ] {
            let text = format!("---\ndescription: {description}\n---\n");
            write(&root.join(path).join("SKILL.md"), &text);
        }
        let found: Vec<(String, String, PathBuf)> = skills(&Store::resolve(&home, &repo))
            .into_iter()
            .map(|s| (s.name, s.description, s.path))
            .collect();
        let expected = [
            ("both", "project", repo.join(".agents/skills/both/SKILL.md")),
            (
                "own",
                "opencode",
                home.join(".config/opencode/skills/own/SKILL.md"),
            ),
        ]
        .map(|(n, d, p)| (n.to_owned(), d.to_owned(), p));
        assert_eq!(found, expected);
    }
}
