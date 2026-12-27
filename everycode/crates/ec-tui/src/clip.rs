//! The clipboard. Copies go out as OSC 52, which reaches the user's machine
//! even over SSH, and through the desktop's own tool when there is one, since
//! not every terminal takes OSC 52. Reading needs a tool.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Past this many bytes of text the terminal isn't asked: many cut long
/// sequences short or print them.
const OSC_MAX: usize = 750_000;
/// How long reading the clipboard may take, all tools together.
const READ_LIMIT: Duration = Duration::from_secs(2);

const COPY: &[&[&str]] = &[
    &["wl-copy"],
    &["xclip", "-selection", "clipboard"],
    &["pbcopy"],
];
const PASTE: &[&[&str]] = &[
    &["wl-paste", "--no-newline"],
    &["xclip", "-o", "-selection", "clipboard"],
    &["pbpaste"],
];
const PASTE_IMAGE: &[&[&str]] = &[
    &["wl-paste", "--type", "image/png"],
    &["xclip", "-o", "-selection", "clipboard", "-t", "image/png"],
];

fn over_ssh() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
}

pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", encode_base64(text.as_bytes()))
}

/// What to write to the terminal to copy `text`. Inside tmux the sequence
/// goes twice: tmux takes the plain one with `set-clipboard on`, and passes
/// the wrapped one on to the outer terminal with `allow-passthrough on`.
fn sequence(text: &str, tmux: bool) -> Option<String> {
    (text.len() <= OSC_MAX).then(|| {
        let plain = osc52(text);
        if tmux {
            let inner = plain.replace('\x1b', "\x1b\x1b");
            format!("{plain}\x1bPtmux;{inner}\x1b\\")
        } else {
            plain
        }
    })
}

/// Copy `text`. An error when there is no way to get it to the user.
pub fn set(text: &str) -> io::Result<()> {
    // Tests click and drag at random; the user's clipboard is not theirs.
    if cfg!(test) {
        return Ok(());
    }
    match sequence(text, std::env::var_os("TMUX").is_some()) {
        Some(seq) => {
            let mut out = io::stdout().lock();
            out.write_all(seq.as_bytes())?;
            out.flush()?;
        }
        None if over_ssh() => {
            return Err(io::Error::other("too long to copy through the terminal"));
        }
        None => {}
    }
    if !over_ssh() {
        let text = text.to_owned();
        // The tools stay around to serve the selection; don't wait for them.
        std::thread::spawn(move || {
            for argv in COPY {
                let child = Command::new(argv[0])
                    .args(&argv[1..])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                if let Ok(mut child) = child {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(text.as_bytes());
                    }
                    // Installed but unable (no display): try the next.
                    if child.wait().is_ok_and(|s| s.success()) {
                        return;
                    }
                }
            }
        });
    }
    Ok(())
}

/// The first output any of `tools` gives within `limit`.
fn read(tools: &[&[&str]], limit: Duration) -> Option<Vec<u8>> {
    let until = Instant::now() + limit;
    tools.iter().find_map(|argv| {
        let mut child = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        // Read aside, so that a tool that hangs can't hold the caller.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if out.read_to_end(&mut bytes).is_ok() {
                let _ = tx.send(bytes);
            }
        });
        let bytes = rx
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .ok();
        let ok = finished(&mut child, until);
        bytes.filter(|b| ok && !b.is_empty())
    })
}

/// Wait for `child` until `until`, then kill it; either way it is reaped.
fn finished(child: &mut Child, until: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub fn text() -> Option<String> {
    let bytes = (!over_ssh()).then(|| read(PASTE, READ_LIMIT))??;
    String::from_utf8(bytes).ok()
}

/// Save the clipboard's picture to `path`. False when it holds none.
pub fn save_image(path: &Path) -> bool {
    (!over_ssh())
        .then(|| read(PASTE_IMAGE, READ_LIMIT))
        .flatten()
        .filter(|b| crate::picture::format_of(b).is_some())
        .is_some_and(|b| std::fs::write(path, b).is_ok())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        for (raw, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
            ("hello", "aGVsbG8="),
        ] {
            assert_eq!(encode_base64(raw.as_bytes()), want, "{raw:?}");
        }
        assert_eq!(osc52("foo"), "\x1b]52;c;Zm9v\x07");
    }

    #[test]
    fn sequences_for_the_terminal() {
        let long = "x".repeat(OSC_MAX + 1);
        for (text, tmux, want) in [
            ("foo", false, Some("\x1b]52;c;Zm9v\x07")),
            (
                "foo",
                true,
                Some("\x1b]52;c;Zm9v\x07\x1bPtmux;\x1b\x1b]52;c;Zm9v\x07\x1b\\"),
            ),
            (long.as_str(), false, None),
        ] {
            assert_eq!(sequence(text, tmux).as_deref(), want, "tmux {tmux}");
        }
    }

    #[test]
    fn reading_never_hangs() {
        const HANGS: &[&str] = &["sh", "-c", "exec sleep 30"];
        const SAYS: &[&str] = &["sh", "-c", "printf hi"];
        const FAILS: &[&str] = &["sh", "-c", "printf no; exit 1"];
        const MISSING: &[&str] = &["/nonexistent/paste"];
        for (tools, want) in [
            (&[SAYS][..], Some("hi")),
            (&[MISSING, FAILS, SAYS], Some("hi")),
            (&[FAILS], None),
            (&[HANGS], None),
        ] {
            let start = Instant::now();
            let got = read(tools, Duration::from_millis(500));
            assert_eq!(got.as_deref(), want.map(str::as_bytes), "{tools:?}");
            assert!(start.elapsed() < Duration::from_secs(5), "{tools:?}");
        }
    }
}
