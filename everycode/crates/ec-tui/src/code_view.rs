//! Read-only code viewer (secondary split pane; editing shells out).
//!
//! Rendering is cache-backed ([`CodeCache`]) so a frame never re-reads the
//! file: the caller owns the cache and reuses it across draws.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use unicode_width::UnicodeWidthChar;

pub const MAX_LINES: usize = 4000;

/// Bytes read at most from a file, before line capping.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// How many leading bytes are sniffed for a NUL (binary) marker.
const BINARY_SNIFF: usize = 8 * 1024;
const BINARY_LINE: &str = "(binary file)";
/// Sentinel `len` marking a metadata-error entry in [`CodeCache`].
const ERROR_LEN: u64 = u64::MAX;

/// Bounded read: at most the first 4 MiB (via `take`), NUL in the first
/// 8 KiB yields the single "(binary file)" line, then up to `cap` lines.
fn read_bounded(path: &Path, cap: usize) -> io::Result<Vec<String>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)?;
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return Ok(vec![BINARY_LINE.to_string()]);
    }
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .take(cap)
        .map(str::to_string)
        .collect())
}

/// Read up to `cap` lines; a file with NUL bytes yields one "(binary …)" line.
/// Kept for compatibility (uncached, bounded like [`CodeCache`]); prefer
/// [`CodeCache::lines`] in the draw loop.
pub fn read_lines(path: &Path, cap: usize) -> io::Result<Vec<String>> {
    read_bounded(path, cap)
}

/// Cache of one file's lines, keyed by (path, mtime, len). Re-reads only
/// when that triple changes; a failed read is cached as its error message.
#[derive(Debug, Default)]
pub struct CodeCache {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    lines: Vec<String>,
}

impl CodeCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lines of `path`, (re)reading only when (path, mtime, len) changed.
    /// Read/metadata errors become a single `"<path>: <error>"` line,
    /// cached under the same key.
    pub fn lines(&mut self, path: &Path) -> &[String] {
        match std::fs::metadata(path) {
            Ok(meta) => {
                let modified = meta.modified().ok();
                let len = meta.len();
                if self.path == path
                    && self.len == len
                    && self.modified == modified
                    && !self.lines.is_empty()
                {
                    return &self.lines;
                }
                self.path = path.to_path_buf();
                self.modified = modified;
                self.len = len;
                self.lines = match read_bounded(path, MAX_LINES) {
                    Ok(lines) => lines,
                    Err(e) => vec![format!("{}: {e}", path.display())],
                };
            }
            Err(e) => {
                if self.path != path || self.len != ERROR_LEN {
                    self.path = path.to_path_buf();
                    self.modified = None;
                    self.len = ERROR_LEN;
                    self.lines = vec![format!("{}: {e}", path.display())];
                }
            }
        }
        &self.lines
    }
}

/// Truncate to `max` terminal columns (no wrap); wide chars count 2.
fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + cw > max {
            break;
        }
        width += cw;
        out.push(ch);
    }
    out
}

/// Render `lines` in `area` starting at `scroll`, clamped to
/// `min(scroll, total - height)`; returns the scroll actually used.
/// Dim line-number gutter; lines are truncated to the area width.
pub fn render_lines(
    frame: &mut Frame,
    lines: &[String],
    scroll: usize,
    area: Rect,
    theme: &Theme,
) -> usize {
    let height = area.height as usize;
    let start = scroll.min(lines.len().saturating_sub(height));
    if area.width == 0 || height == 0 {
        return start;
    }
    let gutter = lines.len().max(1).to_string().len();
    let text_width = (area.width as usize).saturating_sub(gutter + 1);
    let shown: Vec<Line<'static>> = lines[start..(start + height).min(lines.len())]
        .iter()
        .enumerate()
        .map(|(i, l)| {
            Line::from(vec![
                Span::styled(format!("{:>gutter$} ", start + i + 1), theme.dim()),
                Span::styled(truncate(l, text_width), theme.fg()),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
    start
}

pub fn render(frame: &mut Frame, area: Rect, path: &Path, theme: &Theme) {
    match read_lines(path, MAX_LINES) {
        Ok(lines) => {
            render_lines(frame, &lines, 0, area, theme);
        }
        Err(e) => {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!("{}: {e}", path.display()),
                    theme.red(),
                )),
                area,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "everycode-ec-tui-code-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cache_rereads_when_len_changes() {
        let dir = temp_dir("len");
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\n").unwrap();
        let mut cache = CodeCache::new();
        assert_eq!(cache.lines(&path), ["one"]);
        // Same path; different length triggers a re-read deterministically
        // (mtime alone may be too coarse to rely on in a test).
        std::fs::write(&path, "one\ntwo-longer\n").unwrap();
        assert_eq!(cache.lines(&path), ["one", "two-longer"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_binary_marker_and_error_line() {
        let dir = temp_dir("bin");
        let path = dir.join("blob.bin");
        std::fs::write(&path, [0u8, 1, 2, b'a']).unwrap();
        let mut cache = CodeCache::new();
        assert_eq!(cache.lines(&path), ["(binary file)"]);

        let missing = dir.join("nope.txt");
        let first = cache.lines(&missing).to_vec();
        assert_eq!(first.len(), 1);
        assert!(first[0].contains("nope.txt"), "{}", first[0]);
        // Error is cached under the path key: a repeat call returns it as-is.
        assert_eq!(cache.lines(&missing), first.as_slice());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_read_big_file_and_line_cap() {
        let dir = temp_dir("big");
        let path = dir.join("big.txt");
        // > 4 MiB of tiny lines: the read is bounded to 4 MiB by `take`,
        // then capped at MAX_LINES lines.
        std::fs::write(&path, "x\n".repeat(2_500_000)).unwrap();
        let mut cache = CodeCache::new();
        let lines = cache.lines(&path);
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(lines[0], "x");
        assert_eq!(read_lines(&path, 2).unwrap(), ["x", "x"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_lines_clamps_scroll() {
        let lines: Vec<String> = (1..=10).map(|i| format!("line{i}")).collect();
        let mut term = Terminal::new(TestBackend::new(20, 3)).unwrap();
        let mut used = usize::MAX;
        term.draw(|f| {
            let area = f.area();
            used = render_lines(f, &lines, 999, area, &Theme::new(true));
        })
        .unwrap();
        assert_eq!(used, 7);
        let buf = term.backend().buffer().clone();
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("line10"), "{text}");
        assert!(text.contains("line8"), "{text}");
        assert!(!text.contains("line7"), "{text}");
    }
}
