//! Reading tool calls, whichever harness they come from: what was asked, in
//! the shape the UI draws, found by the argument names harnesses use.

use serde_json::Value;

use crate::{Answer, FileChange, Todo, TodoStatus, ToolInput, ToolKind};

/// Argument names, compared without case, underscores or dashes.
const COMMAND: &[&str] = &["command", "commandline", "cmd"];
const PATH: &[&str] = &[
    "filepath",
    "path",
    "absolutepath",
    "targetfile",
    "notebookpath",
];
const OLD: &[&str] = &["oldstring", "oldtext", "oldstr", "target"];
const NEW: &[&str] = &[
    "newstring",
    "newtext",
    "newstr",
    "replacement",
    "newsource",
    "content",
];
const TEXT: &[&str] = &[
    "query",
    "pattern",
    "url",
    "plan",
    "description",
    "prompt",
    "task",
    "skill",
    "code",
];
/// Lines kept around a change when a harness sends whole files.
const CONTEXT: usize = 3;

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub fn owned(v: &Value, key: &str) -> String {
    text(v, key).to_owned()
}

fn arg<'a>(args: &'a Value, names: &[&str]) -> Option<&'a str> {
    let args = args.as_object()?;
    names.iter().find_map(|name| {
        args.iter().find_map(|(key, value)| {
            let same = key
                .chars()
                .filter(|c| !matches!(c, '_' | '-'))
                .flat_map(char::to_lowercase)
                .eq(name.chars());
            value.as_str().filter(|v| same && !v.is_empty())
        })
    })
}

/// What a tool call was asked to do; `None` while its arguments are unknown.
pub fn input(kind: ToolKind, args: &Value) -> Option<ToolInput> {
    let command = || arg(args, COMMAND).map(|c| ToolInput::Command(c.to_owned()));
    let path = || arg(args, PATH).map(|p| ToolInput::Path(p.to_owned()));
    let anything = || {
        let args = args.as_object().filter(|a| !a.is_empty())?;
        let shown = arg(&Value::Object(args.clone()), TEXT).map(str::to_owned);
        Some(ToolInput::Text(
            shown.unwrap_or_else(|| Value::Object(args.clone()).to_string()),
        ))
    };
    match kind {
        ToolKind::Shell => command(),
        ToolKind::Edit => changes(args).or_else(path).or_else(anything),
        ToolKind::Read => path().or_else(anything),
        ToolKind::Search => {
            let what = arg(args, TEXT)?;
            Some(ToolInput::Text(match arg(args, PATH) {
                Some(path) => format!("{what} in {path}"),
                None => what.to_owned(),
            }))
        }
        ToolKind::Web | ToolKind::Agent | ToolKind::Other => anything(),
    }
}

fn changes(args: &Value) -> Option<ToolInput> {
    let path = arg(args, PATH)?;
    let single = std::slice::from_ref(args);
    let edits = args["edits"].as_array().map_or(single, Vec::as_slice);
    let changes: Vec<_> = edits
        .iter()
        .filter_map(|edit| {
            let (old, new) = (arg(edit, OLD), arg(edit, NEW));
            (old.is_some() || new.is_some()).then(|| FileChange::Replace {
                path: path.to_owned(),
                old: old.unwrap_or_default().to_owned(),
                new: new.unwrap_or_default().to_owned(),
            })
        })
        .collect();
    (!changes.is_empty()).then_some(ToolInput::Changes(changes))
}

/// The changed part of a file sent whole before and after.
pub fn hunk(path: &str, old: &str, new: &str) -> FileChange {
    let (a, b): (Vec<_>, Vec<_>) = (
        old.split_inclusive('\n').collect(),
        new.split_inclusive('\n').collect(),
    );
    let same = |(x, y): &(&&str, &&str)| x == y;
    let head = a.iter().zip(&b).take_while(same).count();
    let most = a.len().min(b.len()) - head;
    let tail = a.iter().rev().zip(b.iter().rev()).take(most);
    let tail = tail.take_while(same).count().saturating_sub(CONTEXT);
    let head = head.saturating_sub(CONTEXT);
    FileChange::Replace {
        path: path.to_owned(),
        old: a[head..a.len() - tail].concat(),
        new: b[head..b.len() - tail].concat(),
    }
}

/// "Run a command", "Edit src/main.rs": the question an approval asks.
pub fn title(kind: ToolKind, name: &str, input: Option<&ToolInput>) -> String {
    match (kind, input) {
        (ToolKind::Shell, _) => "Run a command".into(),
        (ToolKind::Edit, Some(ToolInput::Changes(changes))) => match changes.as_slice() {
            [one] => format!("Edit {}", one.path()),
            many => format!("Edit {} files", many.len()),
        },
        (ToolKind::Edit, _) => "Edit files".into(),
        (ToolKind::Read, Some(ToolInput::Path(path))) => format!("Read {path}"),
        (ToolKind::Web, _) => "Use the web".into(),
        _ => format!("Use {name}"),
    }
}

/// A to-do list whose items keep their text under one of `keys`.
pub fn todos(items: &Value, keys: &[&str]) -> Vec<Todo> {
    let items = items.as_array().map_or(&[][..], Vec::as_slice);
    items
        .iter()
        .filter_map(|item| {
            Some(Todo {
                text: keys.iter().find_map(|key| item[key].as_str())?.to_owned(),
                status: todo_status(text(item, "status")),
            })
        })
        .collect()
}

pub fn todo_status(s: &str) -> TodoStatus {
    match s {
        "completed" => TodoStatus::Done,
        "in_progress" | "inProgress" => TodoStatus::Active,
        _ => TodoStatus::Pending,
    }
}

/// The text of a message or tool result: a string, or content blocks.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let texts: Vec<_> = blocks.iter().map(content_text).collect();
            texts
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        block => match text(block, "type") {
            "text" => owned(block, "text"),
            "content" => content_text(&block["content"]),
            "image" => "[image]".into(),
            _ => String::new(),
        },
    }
}

/// One answer as the plain texts it chose.
pub fn chosen(answer: &Answer) -> Vec<String> {
    let mut all = answer.selected.clone();
    all.extend(answer.other.clone().filter(|o| !o.trim().is_empty()));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn replace(path: &str, old: &str, new: &str) -> FileChange {
        FileChange::Replace {
            path: path.into(),
            old: old.into(),
            new: new.into(),
        }
    }

    #[test]
    fn inputs_from_every_harness_arguments() {
        use ToolInput::{Changes, Command, Path, Text};
        for (kind, args, want) in [
            (
                ToolKind::Shell,
                json!({"command": "ls", "description": "List"}),
                Some(Command("ls".into())),
            ),
            (
                ToolKind::Shell,
                json!({"CommandLine": "touch e"}),
                Some(Command("touch e".into())),
            ),
            (ToolKind::Shell, json!({}), None),
            (
                ToolKind::Read,
                json!({"file_path": "/a"}),
                Some(Path("/a".into())),
            ),
            (
                ToolKind::Read,
                json!({"Path": "/a"}),
                Some(Path("/a".into())),
            ),
            (
                ToolKind::Edit,
                json!({"file_path": "a", "old_string": "x", "new_string": "y"}),
                Some(Changes(vec![replace("a", "x", "y")])),
            ),
            (
                ToolKind::Edit,
                json!({"path": "a", "oldString": "x", "newString": ""}),
                Some(Changes(vec![replace("a", "x", "")])),
            ),
            (
                ToolKind::Edit,
                json!({"Path": "a", "Target": "x", "Replacement": "y"}),
                Some(Changes(vec![replace("a", "x", "y")])),
            ),
            (
                ToolKind::Edit,
                json!({"file_path": "a", "content": "new"}),
                Some(Changes(vec![replace("a", "", "new")])),
            ),
            (
                ToolKind::Edit,
                json!({"file_path": "a", "edits": [{"old_string": "1", "new_string": "2"}, {"old_string": "3", "new_string": "4"}]}),
                Some(Changes(vec![
                    replace("a", "1", "2"),
                    replace("a", "3", "4"),
                ])),
            ),
            (ToolKind::Edit, json!({"path": "a"}), Some(Path("a".into()))),
            (
                ToolKind::Search,
                json!({"pattern": "fn", "path": "src"}),
                Some(Text("fn in src".into())),
            ),
            (
                ToolKind::Web,
                json!({"url": "https://x.y", "prompt": "p"}),
                Some(Text("https://x.y".into())),
            ),
            (
                ToolKind::Agent,
                json!({"prompt": "long", "description": "Find it"}),
                Some(Text("Find it".into())),
            ),
            (
                ToolKind::Other,
                json!({"n": 1}),
                Some(Text("{\"n\":1}".into())),
            ),
            (ToolKind::Other, json!(null), None),
        ] {
            assert_eq!(input(kind, &args), want, "{kind:?} {args}");
        }
    }

    #[test]
    fn whole_files_shrink_to_the_change() {
        let lines = |r: std::ops::Range<u32>| r.map(|n| format!("{n}\n")).collect::<String>();
        let old = lines(0..100);
        for (name, new, want) in [
            (
                "middle",
                old.replace("50\n", "x\n"),
                (
                    "47\n48\n49\n50\n51\n52\n53\n",
                    "47\n48\n49\nx\n51\n52\n53\n",
                ),
            ),
            (
                "appended",
                format!("{old}end\n"),
                ("97\n98\n99\n", "97\n98\n99\nend\n"),
            ),
            ("emptied", String::new(), (old.as_str(), "")),
        ] {
            assert_eq!(
                hunk("a", &old, &new),
                replace("a", want.0, want.1),
                "{name}"
            );
        }
        assert_eq!(hunk("a", "", "new\n"), replace("a", "", "new\n"));
        assert_eq!(hunk("a", "a\na\n", "a\n"), replace("a", "a\na\n", "a\n"));
    }
}
