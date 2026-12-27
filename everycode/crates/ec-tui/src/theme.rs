//! Cohesive EveryCode brand palette. Pattern ported from skink-ui
//! (MIT/Apache-2.0): named RGB roles, `c()` maps to truecolor or the
//! xterm-256 cube by `COLORTERM`, or to no colour at all under `NO_COLOR`.

use ratatui::style::{Color, Modifier, Style};

pub type Rgb = (u8, u8, u8);

/// How much colour the terminal gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    True,
    Indexed,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub depth: Depth,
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
    /// Behind added and removed diff lines.
    pub bg_added: Rgb,
    pub bg_removed: Rgb,
    /// Behind the words that changed within those lines.
    pub bg_added_word: Rgb,
    pub bg_removed_word: Rgb,
}

impl Theme {
    pub fn new(true_color: bool) -> Self {
        Self {
            depth: if true_color {
                Depth::True
            } else {
                Depth::Indexed
            },
            bg: (0, 0, 0),
            bg_surface: (16, 16, 16),
            bg_card: (22, 22, 22),
            bg_popup: (26, 26, 26),
            bg_sel: (42, 42, 46),
            border: (46, 46, 46),
            border_focus: (155, 114, 255),
            fg: (238, 238, 238),
            fg_muted: (168, 168, 168),
            dim: (138, 138, 138),
            purple: (167, 139, 250),
            brand_deep: (124, 58, 237),
            blue: (96, 165, 250),
            cyan: (56, 189, 248),
            green: (74, 222, 128),
            red: (248, 113, 113),
            yellow: (251, 191, 36),
            bg_added: (13, 36, 22),
            bg_removed: (44, 18, 20),
            bg_added_word: (24, 68, 40),
            bg_removed_word: (94, 32, 36),
        }
    }

    /// What the environment asks for: `NO_COLOR`, then `COLORTERM`.
    pub fn detect() -> Self {
        let var = |name| std::env::var(name).unwrap_or_default();
        Self::for_env(&var("NO_COLOR"), &var("COLORTERM"))
    }

    pub fn for_env(no_color: &str, colorterm: &str) -> Self {
        let theme = Self::new(colorterm.contains("truecolor") || colorterm.contains("24bit"));
        match no_color {
            "" => theme,
            _ => Self {
                depth: Depth::Mono,
                ..theme
            },
        }
    }

    pub fn c(&self, rgb: Rgb) -> Color {
        match self.depth {
            Depth::True => Color::Rgb(rgb.0, rgb.1, rgb.2),
            Depth::Mono => Color::Reset,
            // The nearest entry to a dark tint is black or gray; keep the hue.
            Depth::Indexed => Color::Indexed(
                [
                    (self.bg_added, 22),
                    (self.bg_removed, 52),
                    (self.bg_added_word, 28),
                    (self.bg_removed_word, 88),
                ]
                .iter()
                .find(|(tint, _)| *tint == rgb)
                .map_or_else(|| to_256(rgb), |(_, index)| *index),
            ),
        }
    }

    /// The highlight of a selection, still visible without colour.
    pub fn selected(&self) -> Style {
        match self.depth {
            Depth::Mono => Style::new().add_modifier(Modifier::REVERSED),
            _ => Style::new().bg(self.c(self.bg_sel)),
        }
    }

    /// Quiet text (line numbers, comments) on a diff tint, where the usual
    /// dim would be hard to read.
    pub fn on_tint(&self) -> Style {
        match self.depth {
            Depth::Indexed => self.fg(),
            _ => self.muted(),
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
    pub fn border(&self) -> Style {
        Style::new().fg(self.c(self.border))
    }
    pub fn surface(&self) -> Style {
        Style::new().bg(self.c(self.bg_surface)).fg(self.c(self.fg))
    }
    pub fn card(&self) -> Style {
        Style::new().bg(self.c(self.bg_card)).fg(self.c(self.fg))
    }
    pub fn code_inline(&self) -> Style {
        Style::new().bg(self.c(self.bg_card)).fg(self.c(self.cyan))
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
    let gray_idx = 232 + ((gray - 3) / 10) as u8;
    let dist = |i: u8| -> i32 {
        const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
        let (cr, cg, cb) = match i {
            16..=231 => {
                let n = usize::from(i - 16);
                (LEVELS[n / 36], LEVELS[n % 36 / 6], LEVELS[n % 6])
            }
            _ => {
                let v = 8 + 10 * i32::from(i - 232);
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
        assert_eq!(t.c(t.bg_added), Color::Indexed(22));
        assert_eq!(t.c(t.bg_removed), Color::Indexed(52));
    }

    #[test]
    fn environment_table() {
        for (no_color, colorterm, depth) in [
            ("", "truecolor", Depth::True),
            ("", "24bit", Depth::True),
            ("", "", Depth::Indexed),
            ("1", "truecolor", Depth::Mono),
        ] {
            let t = Theme::for_env(no_color, colorterm);
            assert_eq!(t.depth, depth, "{no_color:?} {colorterm:?}");
        }
        let mono = Theme::for_env("1", "");
        assert_eq!(mono.c(mono.fg), Color::Reset);
        assert!(mono.selected().add_modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn text_is_readable_on_every_background() {
        let luminance = |(r, g, b): Rgb| {
            let lin = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let t = Theme::new(true);
        let text = [
            t.fg, t.fg_muted, t.dim, t.purple, t.blue, t.cyan, t.green, t.red, t.yellow,
        ];
        let behind = [
            t.bg,
            t.bg_surface,
            t.bg_card,
            t.bg_popup,
            t.bg_sel,
            t.bg_added,
            t.bg_removed,
        ];
        for fg in text {
            for bg in behind {
                let ratio = (luminance(fg) + 0.05) / (luminance(bg) + 0.05);
                assert!(ratio >= 4.0, "{fg:?} on {bg:?} is {ratio:.2}");
            }
        }
    }
}
