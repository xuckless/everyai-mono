//! Cohesive EveryCode brand palette. Pattern ported from skink-ui
//! (MIT/Apache-2.0): named RGB roles, `c()` maps to truecolor or the
//! xterm-256 cube by `COLORTERM`.

use ratatui::style::{Color, Modifier, Style};

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub true_color: bool,
    /// Deep obsidian canvas.
    pub bg: Rgb,
    /// Elevated chrome surface (menubar, tab bar, status bar, code panels).
    pub bg_surface: Rgb,
    /// Subtle card surface (user prompt rail, inline code, sticky prompt bar).
    pub bg_card: Rgb,
    /// Floating overlays (dropdowns, context menus, pickers, usage modal).
    pub bg_popup: Rgb,
    /// Active tab / selected item highlight.
    pub bg_sel: Rgb,
    /// Subtle divider / unfocused border.
    pub border: Rgb,
    /// Focused border / active rail accent.
    pub border_focus: Rgb,
    /// Primary text.
    pub fg: Rgb,
    /// Secondary / body muted text.
    pub fg_muted: Rgb,
    /// Tertiary / hint / metadata text.
    pub dim: Rgb,
    /// Primary brand accent (electric violet).
    pub purple: Rgb,
    /// Deep brand violet (gradient tail / badges).
    pub brand_deep: Rgb,
    /// Secondary brand accent (ice blue — repo, links, headings).
    pub blue: Rgb,
    /// Tertiary accent (cyan — inline code, slash commands).
    pub cyan: Rgb,
    pub green: Rgb,
    pub red: Rgb,
    pub yellow: Rgb,
}

impl Theme {
    pub fn new(true_color: bool) -> Self {
        Self {
            true_color,
            bg: (0, 0, 0),
            bg_surface: (16, 16, 16),
            bg_card: (22, 22, 22),
            bg_popup: (26, 26, 26),
            bg_sel: (42, 42, 46),
            border: (46, 46, 46),
            border_focus: (155, 114, 255),
            fg: (238, 238, 238),
            fg_muted: (168, 168, 168),
            dim: (108, 108, 108),
            purple: (167, 139, 250),
            brand_deep: (124, 58, 237),
            blue: (96, 165, 250),
            cyan: (56, 189, 248),
            green: (74, 222, 128),
            red: (248, 113, 113),
            yellow: (251, 191, 36),
        }
    }

    /// Truecolor theme iff the terminal advertises it (`COLORTERM`).
    pub fn detect() -> Self {
        let tc = std::env::var("COLORTERM")
            .is_ok_and(|v| v.contains("truecolor") || v.contains("24bit"));
        Self::new(tc)
    }

    pub fn c(&self, rgb: Rgb) -> Color {
        if self.true_color {
            Color::Rgb(rgb.0, rgb.1, rgb.2)
        } else {
            Color::Indexed(to_256(rgb))
        }
    }

    pub fn purple(&self) -> Style {
        Style::new().fg(self.c(self.purple))
    }
    pub fn blue(&self) -> Style {
        Style::new().fg(self.c(self.blue))
    }
    pub fn cyan(&self) -> Style {
        Style::new().fg(self.c(self.cyan))
    }
    pub fn dim(&self) -> Style {
        Style::new().fg(self.c(self.dim))
    }
    pub fn muted(&self) -> Style {
        Style::new().fg(self.c(self.fg_muted))
    }
    pub fn fg(&self) -> Style {
        Style::new().fg(self.c(self.fg))
    }
    pub fn green(&self) -> Style {
        Style::new().fg(self.c(self.green))
    }
    pub fn red(&self) -> Style {
        Style::new().fg(self.c(self.red))
    }
    pub fn yellow(&self) -> Style {
        Style::new().fg(self.c(self.yellow))
    }
    pub fn surface(&self) -> Style {
        Style::new().bg(self.c(self.bg_surface)).fg(self.c(self.fg))
    }
    pub fn card(&self) -> Style {
        Style::new().bg(self.c(self.bg_card)).fg(self.c(self.fg))
    }
    pub fn code_inline(&self) -> Style {
        Style::new()
            .bg(self.c(self.bg_card))
            .fg(self.c(self.cyan))
    }
    pub fn heading(&self, level: u8) -> Style {
        let color = match level {
            1 => self.purple,
            2 => self.blue,
            _ => self.cyan,
        };
        Style::new().fg(self.c(color)).add_modifier(Modifier::BOLD)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::detect()
    }
}

/// Nearest xterm-256 cube/gray index for an RGB triple (skink's `to_256`).
pub fn to_256((r, g, b): Rgb) -> u8 {
    fn pick(v: u8) -> u8 {
        // Cube levels 0,95,135,175,215,255.
        match v {
            0..=47 => 0,
            48..=114 => 1,
            115..=154 => 2,
            155..=194 => 3,
            195..=234 => 4,
            _ => 5,
        }
    }
    let (r6, g6, b6) = (pick(r), pick(g), pick(b));
    let cube = 16 + 36 * r6 + 6 * g6 + b6;
    let gray = ((r as u16 + g as u16 + b as u16) / 3).clamp(8, 238);
    let gray_idx = 232 + ((gray - 8) / 10) as u8;
    let level = |i: u8| -> i32 {
        if i < 232 {
            [0, 95, 135, 175, 215, 255][(i - 16) as usize % 6]
        } else {
            (8 + 10 * (i - 232)) as i32
        }
    };
    let dist = |i: u8| -> i32 {
        let (cr, cg, cb) = match i {
            16..=231 => {
                let n = i - 16;
                (
                    [0, 95, 135, 175, 215, 255][(n / 36) as usize],
                    [0, 95, 135, 175, 215, 255][(n % 36 / 6) as usize],
                    [0, 95, 135, 175, 215, 255][(n % 6) as usize],
                )
            }
            _ => {
                let v = level(i);
                (v, v, v)
            }
        };
        (cr - r as i32).pow(2) + (cg - g as i32).pow(2) + (cb - b as i32).pow(2)
    };
    if dist(cube) <= dist(gray_idx) {
        cube
    } else {
        gray_idx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truecolor_and_256() {
        let t = Theme::new(true);
        assert_eq!(t.c((167, 139, 250)), Color::Rgb(167, 139, 250));
        let t = Theme::new(false);
        assert!(matches!(t.c((167, 139, 250)), Color::Indexed(_)));
        assert_eq!(to_256((0, 0, 0)), 16);
        assert_eq!(to_256((255, 255, 255)), 231);
    }
}
