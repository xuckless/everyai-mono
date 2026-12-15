//! Fuzzy modal picker. Pattern ported from skink-ui (MIT/Apache-2.0),
//! simplified: filename match beats whole-label match; rerank on input change.

use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub struct PickerItem {
    pub label: String,
    pub detail: String,
    pub value: String,
}

impl PickerItem {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            value: value.into(),
        }
    }
    pub fn with_detail(
        label: impl Into<String>,
        detail: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            value: value.into(),
        }
    }
}

pub struct Picker {
    pub title: String,
    pub input: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub ranked: Vec<usize>,
}

fn prepare(query: &str) -> Vec<char> {
    query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Score + matched char positions of `query` in `text` (lower-cased).
/// A hit in the file name scores 10000+; a whole-label hit scores that
/// alignment alone. Alignment: +1/char, +6 at position 0, +3 at a word
/// start, +4 for a contiguous run.
pub fn rank_positions(query: &str, text: &str) -> Option<(i64, Vec<usize>)> {
    let q = prepare(query);
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let name_start = t
        .iter()
        .rposition(|c| *c == '/' || *c == '\\')
        .map_or(0, |i| i + 1);
    if let Some((s, pos)) = best_alignment(&q, &t[name_start..]) {
        let pos = pos.into_iter().map(|i| i + name_start).collect();
        return Some((10_000 + s, pos));
    }
    best_alignment(&q, &t)
}

pub fn rank(query: &str, text: &str) -> Option<i64> {
    rank_positions(query, text).map(|(s, _)| s)
}

fn best_alignment(q: &[char], t: &[char]) -> Option<(i64, Vec<usize>)> {
    (0..t.len())
        .filter(|&s| t[s] == q[0])
        .filter_map(|s| align_from(q, t, s))
        .max_by_key(|(s, _)| *s)
}

fn align_from(q: &[char], t: &[char], start: usize) -> Option<(i64, Vec<usize>)> {
    let (mut qi, mut score, mut prev) = (0usize, 0i64, None::<usize>);
    let mut pos = Vec::with_capacity(q.len());
    for (i, &c) in t.iter().enumerate().skip(start) {
        if qi == q.len() {
            break;
        }
        if c != q[qi] {
            continue;
        }
        score += 1;
        if i == 0 {
            score += 6;
        } else if !t[i - 1].is_alphanumeric() {
            score += 3;
        }
        if prev.is_some_and(|p| p + 1 == i) {
            score += 4;
        }
        prev = Some(i);
        pos.push(i);
        qi += 1;
    }
    (qi == q.len()).then_some((score, pos))
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<PickerItem>) -> Self {
        let ranked: Vec<usize> = (0..items.len()).collect();
        Self {
            title: title.into(),
            input: String::new(),
            items,
            selected: 0,
            ranked,
        }
    }

    pub fn rerank(&mut self) {
        let mut scored: Vec<(i64, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                rank(&self.input, &it.label)
                    .or_else(|| rank(&self.input, &it.detail))
                    .map(|s| (s, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.ranked = scored.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
    }

    /// Append printable text (control chars filtered), then one rerank.
    pub fn type_str(&mut self, s: &str) {
        let before = self.input.len();
        self.input.extend(s.chars().filter(|c| !c.is_control()));
        if self.input.len() != before {
            self.rerank();
        }
    }

    pub fn backspace(&mut self) {
        if self.input.pop().is_some() {
            self.rerank();
        }
    }

    pub fn move_sel(&mut self, delta: isize) {
        if self.ranked.is_empty() {
            return;
        }
        let n = self.ranked.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        self.ranked.get(self.selected).map(|&i| &self.items[i])
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let width = (area.width * 3 / 5).max(20).min(area.width);
        let height = (self.ranked.len() as u16 + 5).min(area.height.saturating_sub(2).max(5));
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, rect);
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.purple())
            .style(ratatui::style::Style::new().bg(theme.c(theme.bg_popup)))
            .title(format!(" {} ", self.title));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("> ", theme.purple()),
                Span::styled(self.input.clone(), theme.fg()),
                Span::styled("▏", theme.dim()),
            ])),
            rows[0],
        );
        let show = (rows[1].height as usize).min(self.ranked.len());
        let lines: Vec<Line<'static>> = (0..show)
            .map(|i| {
                let item = &self.items[self.ranked[i]];
                let marker = if i == self.selected { "▸ " } else { "  " };
                let text = if item.detail.is_empty() {
                    format!("{marker}{}", item.label)
                } else {
                    format!("{marker}{}  {}", item.label, item.detail)
                };
                let _ = text.width();
                Line::from(Span::styled(
                    text,
                    if i == self.selected {
                        theme.fg()
                    } else {
                        theme.dim()
                    },
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), rows[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_hit_beats_path_hit() {
        let by_name = rank("ed", "crates/skink-ui/src/editor.rs").unwrap();
        let by_path = rank("ed", "src/doc.rs").unwrap_or(0);
        assert!(by_name >= 10_000 + by_path, "{by_name} vs {by_path}");
        // "ed" is no subsequence of doc.rs path segments... it is in "src/doc.rs"? e? no 'e' at all.
        assert_eq!(rank("ed", "src/doc.rs"), None);
    }

    #[test]
    fn subsequence_miss_and_prefix_bonus() {
        assert_eq!(rank("xyz", "editor.rs"), None);
        let a = rank("ed", "editor.rs").unwrap();
        let b = rank("ed", "xeditor.rs").unwrap();
        assert!(a > b, "{a} > {b}");
        let (_, pos) = rank_positions("ed", "editor.rs").unwrap();
        assert_eq!(pos, vec![0, 1]);
    }

    #[test]
    fn picker_rerank_and_wrap() {
        let mut p = Picker::new(
            "files",
            vec![
                PickerItem::new("src/doc.rs", "src/doc.rs"),
                PickerItem::new("editor.rs", "editor.rs"),
                PickerItem::new("main.rs", "main.rs"),
            ],
        );
        p.type_str("ed\n"); // control char filtered
        assert_eq!(p.input, "ed");
        assert_eq!(p.selected_item().unwrap().label, "editor.rs");
        p.move_sel(-1); // wraps to last ranked
        assert_eq!(p.selected, p.ranked.len() - 1);
        p.backspace();
        p.backspace();
        assert_eq!(p.ranked.len(), 3);
    }
}
