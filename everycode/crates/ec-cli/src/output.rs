//! Shaping text for a terminal.

use unicode_width::UnicodeWidthChar;

/// Colour, when the stream it goes to takes it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Paint(pub bool);

pub const BOLD: &str = "1";
pub const DIM: &str = "2";
pub const RED: &str = "31";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";

impl Paint {
    pub fn on(self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

/// Somebody else's text on one line, with nothing that drives the terminal,
/// at most `cols` columns wide.
pub fn line(text: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let words = text.split_whitespace().enumerate();
    let chars = words.flat_map(|(i, w)| (i > 0).then_some(' ').into_iter().chain(w.chars()));
    for c in chars.filter(|c| !c.is_control()) {
        used += c.width().unwrap_or(0);
        if used > cols {
            while width(&out) >= cols {
                out.pop();
            }
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

pub fn width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_fit_and_are_harmless() {
        for (text, cols, want) in [
            ("a  b\n c", 9, "a b c"),
            ("\x1b[31mred\x07", 9, "[31mred"),
            ("abcdef", 6, "abcdef"),
            ("abcdefg", 6, "abcde…"),
            ("漢字漢字", 6, "漢字…"),
            ("", 3, ""),
        ] {
            assert_eq!(line(text, cols), want, "{text:?}");
        }
    }
}
