//! Paste-time file → `@path` conversion for the composer.
//!
//! Terminals deliver drag-drop and copy-file pastes as *text*: a dropped file
//! arrives as its path (sometimes quoted, sometimes as a `file://` URI), and a
//! copied file arrives as `file://` URI(s). Image bytes themselves cannot
//! arrive via terminal paste — there is no binary channel in bracketed paste —
//! so an `@path` mention is the attachment mechanism the slash/@ flows
//! already understand.
//!
//! [`convert_paste`] rewrites any whitespace-separated token that resolves to
//! an existing *file* into `@path`; everything else passes through unchanged.
//! Matching is exact-token: trailing punctuation (a comma in prose) defeats
//! the match on purpose — guessing at punctuation is how prose gets mangled.

use std::path::{Path, PathBuf};

/// Tokens longer than this are never converted (a real path is far shorter;
/// the cap keeps a pasted blob of text from becoming a filesystem probe).
const MAX_TOKEN_CHARS: usize = 4096;

/// Convert pasted `text` against `cwd`, expanding `~/` against `$HOME`.
pub fn convert_paste(text: &str, cwd: &Path) -> String {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    convert_paste_with_home(text, cwd, &home)
}

/// [`convert_paste`] with an explicit home directory (the testable core —
/// `$HOME` is process-global, so tests inject it instead of mutating env).
pub fn convert_paste_with_home(text: &str, cwd: &Path, home: &Path) -> String {
    split_tokens(text)
        .iter()
        .map(|t| convert_token(t, cwd, home))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pastes larger than either threshold are saved to `.everycode/scratch/`
/// and inserted as an `@path` mention so the composer stays snappy.
pub const LARGE_PASTE_BYTES: usize = 8 * 1024;
pub const LARGE_PASTE_LINES: usize = 150;

/// Line-preserving [`convert_paste_with_home`]: split on `\n`, convert each
/// line (whitespace within a line still normalizes to single spaces), join
/// with `\n`. Oversized pastes (>8 KiB or >150 lines) are written into
/// `.everycode/scratch/paste-<ms>.txt` and returned as an `@path` mention.
pub fn convert_paste_lines(text: &str, cwd: &Path, home: &Path) -> String {
    if (text.len() > LARGE_PASTE_BYTES || text.lines().count() > LARGE_PASTE_LINES)
        && let Some(mention) = save_large_paste(text, cwd, home)
    {
        return mention;
    }
    text.split('\n')
        .map(|line| convert_paste_with_home(line, cwd, home))
        .collect::<Vec<_>>()
        .join("\n")
}

fn save_large_paste(text: &str, cwd: &Path, home: &Path) -> Option<String> {
    let store = ec_context::Store::resolve(home, cwd);
    let scratch = store
        .repo
        .as_ref()
        .map(|r| r.join("scratch"))
        .unwrap_or_else(|| store.global.join("scratch"));
    std::fs::create_dir_all(&scratch).ok()?;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = scratch.join(format!("paste-{ms}.txt"));
    std::fs::write(&path, text).ok()?;
    let display = path
        .strip_prefix(cwd)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    Some(format!("@{display}"))
}

/// Split on whitespace into one token per word, except that a token opening
/// with a quote runs to the matching closing quote — drag-drop quotes paths
/// containing spaces (`'/tmp/a b.png'`), and those must stay one token.
/// An unmatched opening quote falls back to a plain whitespace token so
/// prose like `'tis fine` still splits (and newline-normalizes) normally.
fn split_tokens(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        if ch == '\'' || ch == '"' {
            // Look ahead for the closing quote before committing to it.
            let mut j = i + ch.len_utf8();
            while j < text.len() {
                let c = text[j..].chars().next().unwrap();
                j += c.len_utf8();
                if c == ch {
                    break;
                }
            }
            if j <= text.len() && text[j - ch.len_utf8()..].starts_with(ch) {
                i = j;
            }
        }
        while i < text.len() {
            let c = text[i..].chars().next().unwrap();
            if c.is_whitespace() {
                break;
            }
            i += c.len_utf8();
        }
        tokens.push(&text[start..i]);
    }
    tokens
}

/// One token → `@path` iff it names an existing file, else the token as-is.
/// Steps, in order: length cap, strip one quote layer, `file://` decode,
/// `~/` expansion, existence-as-file check.
fn convert_token(token: &str, cwd: &Path, home: &Path) -> String {
    if token.chars().count() > MAX_TOKEN_CHARS {
        return token.to_string();
    }
    // 1. Strip ONE layer of surrounding quotes (drag-drop quoting).
    let stripped = strip_one_quote_layer(token);
    // (probe, display): probe is checked on disk, display is what `@` gets.
    let (probe, display): (PathBuf, String) = if let Some(rest) = stripped.strip_prefix("file://") {
        // 2. file:// URI → absolute path, percent-decoded. Only an empty host
        // (file:///abs) or localhost (file://localhost/abs) converts; any
        // other host names a share we cannot probe, so it passes through.
        let abs = if let Some(p) = rest.strip_prefix("localhost/") {
            format!("/{p}")
        } else if rest.starts_with('/') {
            rest.to_string()
        } else {
            return token.to_string();
        };
        let decoded = percent_decode(&abs);
        (PathBuf::from(&decoded), decoded)
    } else if let Some(rest) = stripped.strip_prefix("~/") {
        // 3. ~/ expansion against $HOME (no home known → no expansion).
        if home.as_os_str().is_empty() {
            return token.to_string();
        }
        let abs = home.join(rest);
        (abs.clone(), abs.display().to_string())
    } else {
        // Plain path: absolute as-is, relative resolved against cwd for the
        // probe but displayed in the form the user pasted.
        let p = Path::new(stripped);
        let probe = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        (probe, stripped.to_string())
    };
    // 4. Only real files convert — directories and misses pass through.
    if probe.is_file() {
        format!("@{display}")
    } else {
        token.to_string()
    }
}

fn strip_one_quote_layer(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'\'' || first == b'"') && first == last {
            return &token[1..token.len() - 1];
        }
    }
    token
}

/// `%XX` → byte, then UTF-8 lossy. An invalid or truncated `%` stays literal.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Unique empty directory under the OS temp dir (no tempfile dep,
    /// mirroring ec-context's test_support::temp_dir).
    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "everycode-ec-tui-paste-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = temp_dir("fixture");
            std::fs::write(dir.join("hello.txt"), "hi").unwrap();
            std::fs::write(dir.join("with space.txt"), "hi").unwrap();
            std::fs::write(dir.join("café.txt"), "hi").unwrap();
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join("sub").join("inner.txt"), "hi").unwrap();
            Fixture { dir }
        }
        fn abs(&self, rel: &str) -> String {
            self.dir.join(rel).display().to_string()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn convert_table() {
        let f = Fixture::new();
        let cwd = f.dir.clone();
        let hello = f.abs("hello.txt");
        let spaced = f.abs("with space.txt");
        let fake = f.abs("nope.txt");
        let subdir = f.abs("sub");
        let long = "a".repeat(4097);
        // (name, input, expected) — cwd = fixture dir, home = fixture dir.
        let cases: Vec<(&str, String, String)> = vec![
            (
                "plain abs path",
                format!("look at {hello} please"),
                format!("look at @{hello} please"),
            ),
            (
                "relative existing",
                "see hello.txt now".into(),
                "see @hello.txt now".into(),
            ),
            (
                "relative in subdir",
                "open sub/inner.txt".into(),
                "open @sub/inner.txt".into(),
            ),
            (
                "nonexistent path-like",
                format!("see {fake}"),
                format!("see {fake}"),
            ),
            (
                "prose unchanged",
                "the quick brown fox".into(),
                "the quick brown fox".into(),
            ),
            (
                "newlines normalize to spaces",
                "one\ntwo\r\nthree".into(),
                "one two three".into(),
            ),
            (
                "file uri %20",
                format!("file://{}/with%20space.txt", f.dir.display()),
                format!("@{spaced}"),
            ),
            (
                "file uri localhost",
                format!("file://localhost{hello}"),
                format!("@{hello}"),
            ),
            (
                "file uri utf8 %XX",
                format!("file://{}/caf%C3%A9.txt", f.dir.display()),
                format!("@{}", f.abs("café.txt")),
            ),
            (
                "file uri nonexistent",
                format!("file://{fake}"),
                format!("file://{fake}"),
            ),
            (
                "file uri other host",
                format!("file://nas{hello}"),
                format!("file://nas{hello}"),
            ),
            (
                "single-quoted space path",
                format!("'{spaced}'"),
                format!("@{spaced}"),
            ),
            (
                "double-quoted space path",
                format!("\"{spaced}\""),
                format!("@{spaced}"),
            ),
            (
                "quoted prose unchanged",
                "\"hello world\" ok".into(),
                "\"hello world\" ok".into(),
            ),
            (
                "mixed real and fake",
                format!("{} and {} done", hello, fake),
                format!("@{hello} and {fake} done"),
            ),
            (
                "directory not converted",
                format!("cd {subdir}"),
                format!("cd {subdir}"),
            ),
            // Exact-token rule: a trailing comma means the token is not the
            // path, so it passes through — documented, deliberate.
            (
                "trailing comma defeats match",
                format!("{hello}, then"),
                format!("{hello}, then"),
            ),
            (
                "already a mention",
                format!("@{}", f.abs("hello.txt")),
                format!("@{}", f.abs("hello.txt")),
            ),
            (
                "two paths one paste",
                format!("{hello} {}", f.abs("sub/inner.txt")),
                format!("@{hello} @{}", f.abs("sub/inner.txt")),
            ),
            ("tilde expansion", "~/hello.txt".into(), format!("@{hello}")),
            (
                "tilde nonexistent",
                "~/nope.txt".into(),
                "~/nope.txt".into(),
            ),
            ("overlong token untouched", long.clone(), long),
            ("empty input", "".into(), "".into()),
            ("whitespace only", "  \n\t ".into(), "".into()),
            (
                "unmatched quote is prose",
                "'tis fine\nnow".into(),
                "'tis fine now".into(),
            ),
            (
                "unmatched quote path not converted",
                format!("'{spaced}"),
                format!("'{spaced}"),
            ),
        ];
        for (name, input, want) in cases {
            assert_eq!(
                convert_paste_with_home(&input, &cwd, &f.dir),
                want,
                "case {name}"
            );
        }
    }

    #[test]
    fn convert_paste_lines_preserves_line_structure() {
        let f = Fixture::new();
        let hello = f.abs("hello.txt");
        // Converts per line; blank lines and a trailing newline survive;
        // CRLF normalizes to LF; within a line, whitespace still collapses.
        let cases: Vec<(&str, String, String)> = vec![
            (
                "paths convert per line, blank line kept",
                format!("see {hello}\nsecond hello.txt line\n\nbye\n"),
                format!("see @{hello}\nsecond @hello.txt line\n\nbye\n"),
            ),
            (
                "plain lines unchanged",
                "one\ntwo".into(),
                "one\ntwo".into(),
            ),
            (
                "crlf becomes lf",
                "one\r\ntwo\r\n".into(),
                "one\ntwo\n".into(),
            ),
            (
                "tab within a line collapses",
                "a\tb\nc".into(),
                "a b\nc".into(),
            ),
            ("empty input", "".into(), "".into()),
            ("only a newline", "\n".into(), "\n".into()),
        ];
        for (name, input, want) in cases {
            assert_eq!(
                convert_paste_lines(&input, &f.dir, &f.dir),
                want,
                "case {name}"
            );
        }
    }

    #[test]
    fn tilde_needs_a_home() {
        let f = Fixture::new();
        // Empty home → `~/…` cannot expand → passes through unchanged.
        assert_eq!(
            convert_paste_with_home("~/hello.txt", &f.dir, Path::new("")),
            "~/hello.txt"
        );
    }

    #[test]
    fn app_on_paste_converts_paths() {
        use crate::TuiConfig;
        use crate::app::App;
        use ec_context::HarnessId;

        let f = Fixture::new();
        let hello = f.abs("hello.txt");
        let mut app = App::new(
            TuiConfig {
                cwd: f.dir.clone(),
                harness: HarnessId::Acp,
                binary: None,
                model: None,
                effort: None,
                mode: None,
                seed_prompt: None,
            },
            0,
        );
        app.on_paste(format!("check {hello} and hello.txt"));
        assert_eq!(app.composer, format!("check @{hello} and @hello.txt"));
    }
}
