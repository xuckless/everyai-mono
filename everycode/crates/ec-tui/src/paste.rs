//! What a paste becomes. Dropped or copied files arrive as their paths and
//! turn into `@path` mentions; very long text goes to a scratch file; anything
//! else is inserted exactly as it was.

use std::path::{Path, PathBuf};

/// Longer pastes are kept in a file so the prompt stays readable.
const LONG_BYTES: usize = 16 * 1024;
const LONG_LINES: usize = 200;

#[derive(Debug, PartialEq, Eq)]
pub enum Pasted {
    Text(String),
    /// Worth a file: the caller saves it and mentions the path.
    Long,
}

pub fn read(text: &str, cwd: &Path, home: &Path) -> Pasted {
    // Terminals often paste line breaks as bare carriage returns.
    let text = &text.replace("\r\n", "\n").replace('\r', "\n");
    if text.len() > LONG_BYTES || text.lines().count() > LONG_LINES {
        return Pasted::Long;
    }
    Pasted::Text(as_mentions(text, cwd, home).unwrap_or_else(|| text.to_owned()))
}

/// `@a @b ` when the whole paste is nothing but existing absolute files.
fn as_mentions(text: &str, cwd: &Path, home: &Path) -> Option<String> {
    let whole = text.trim();
    // Some terminals drop a path with spaces in it unquoted.
    let tokens = if file_of(whole, home).is_some_and(|p| p.is_file()) {
        vec![whole.to_owned()]
    } else {
        tokens(whole)
    };
    if tokens.is_empty() || tokens.len() > 50 {
        return None;
    }
    let mut out = String::new();
    for token in tokens {
        let path = file_of(&token, home).filter(|p| p.is_file())?;
        out.push_str(&mention(&path, cwd));
        out.push(' ');
    }
    Some(out)
}

pub fn mention(path: &Path, cwd: &Path) -> String {
    let shown = path.strip_prefix(cwd).unwrap_or(path).display().to_string();
    if shown.contains(char::is_whitespace) {
        format!("@\"{shown}\"")
    } else {
        format!("@{shown}")
    }
}

/// Split like a shell would: spaces separate unless quoted or escaped.
pub(crate) fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') if cur.is_empty() => quote = Some(c),
            (None, '\\') => cur.extend(chars.next()),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn file_of(token: &str, home: &Path) -> Option<PathBuf> {
    if let Some(rest) = token.strip_prefix("file://") {
        let path = rest.strip_prefix("localhost").unwrap_or(rest);
        return path
            .starts_with('/')
            .then(|| PathBuf::from(percent_decode(path)));
    }
    if let Some(rest) = token.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    token.starts_with('/').then(|| PathBuf::from(token))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = s
            .get(i + 1..i + 3)
            // `from_str_radix` alone would take "+5".
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        let dir = std::env::temp_dir().join(format!("ec-paste-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.png", "with space.txt", "a\u{5}.png"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let d = dir.display();
        for (raw, want) in [
            (format!("{d}/a.png"), "@a.png ".to_owned()),
            (
                format!("'{d}/with space.txt'\n"),
                "@\"with space.txt\" ".into(),
            ),
            (
                format!("{d}/with\\ space.txt {d}/a.png"),
                "@\"with space.txt\" @a.png ".into(),
            ),
            (
                format!("file://{d}/with%20space.txt"),
                "@\"with space.txt\" ".into(),
            ),
            ("~/a.png".into(), "@a.png ".into()),
            // Anything that isn't only files is left alone, spacing included.
            (format!("see {d}/a.png"), format!("see {d}/a.png")),
            (
                "  fn x() {\n\tlet  y;\n  }\n".into(),
                "  fn x() {\n\tlet  y;\n  }\n".into(),
            ),
            ("a.png".into(), "a.png".into()),
            (format!("{d}/missing"), format!("{d}/missing")),
            ("it's 100%".into(), "it's 100%".into()),
            (format!("{d}/with space.txt"), "@\"with space.txt\" ".into()),
            (
                format!("file://{d}/a%+5.png"),
                format!("file://{d}/a%+5.png"),
            ),
            ("a\r\nb\rc".into(), "a\nb\nc".into()),
        ] {
            assert_eq!(read(&raw, &dir, &dir), Pasted::Text(want), "{raw:?}");
        }
        for end in ["\n", "\r"] {
            let long = format!("x{end}").repeat(LONG_LINES + 1);
            assert_eq!(read(&long, &dir, &dir), Pasted::Long, "{end:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
