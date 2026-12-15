//! Rich Markdown renderer for chat messages. Ported from Skink's
//! `skink-ui/src/preview.rs` (MIT/Apache-2.0, Copyright the Skink authors)
//! using `pulldown-cmark` GFM, adapted directly to Ratatui `Line<'static>`
//! spans using EveryCode's cohesive brand palette, plus inline raster image
//! previews via `crate::picture`.

use crate::picture;
use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

/// Render CommonMark + GFM `md` into styled Ratatui lines fitted to `width`
/// columns. Local raster images (`![alt](path)`) are resolved against `cwd`
/// when present and rendered inline via half-blocks.
pub fn render(md: &str, width: usize, cwd: Option<&Path>, theme: &Theme) -> Vec<Line<'static>> {
    let width = width.max(12);
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(md, opts);

    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut style_stack: Vec<Style> = vec![theme.fg()];

    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();
    let mut quote_depth: usize = 0;
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut need_list_prefix = false;
    let mut in_heading: Option<u8> = None;

    // GFM table accumulator
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();
    let mut in_cell = false;

    // Image link accumulator
    let mut img_dest: Option<String> = None;
    let mut img_alt = String::new();

    let flush = |out: &mut Vec<Line<'static>>,
                 cur: &mut Vec<Span<'static>>,
                 quote_depth: usize,
                 theme: &Theme| {
        if cur.is_empty() {
            return;
        }
        let mut line_spans = Vec::new();
        for _ in 0..quote_depth {
            line_spans.push(Span::styled("│ ", theme.purple()));
        }
        line_spans.append(cur);
        out.push(Line::from(line_spans));
    };

    let push_blank = |out: &mut Vec<Line<'static>>| {
        if out.last().is_some_and(|l| !l.spans.is_empty()) {
            out.push(Line::default());
        }
    };

    for ev in parser {
        if in_code_block {
            match ev {
                Event::Text(t) | Event::Code(t) => code_buf.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    in_code_block = false;
                    push_blank(&mut out);
                    let bar_style = Style::new()
                        .bg(theme.c(theme.bg_surface))
                        .fg(theme.c(theme.dim));
                    let header_label = if code_lang.is_empty() {
                        "  code".to_string()
                    } else {
                        format!("  {code_lang}")
                    };
                    let pad = width.saturating_sub(header_label.width() + 1);
                    out.push(Line::from(vec![
                        Span::styled("▎", theme.purple().bg(theme.c(theme.bg_surface))),
                        Span::styled(format!("{header_label}{}", " ".repeat(pad)), bar_style),
                    ]));
                    let body_style = Style::new()
                        .bg(theme.c(theme.bg_surface))
                        .fg(theme.c(theme.fg));
                    for raw_line in code_buf.lines() {
                        let clean = raw_line.replace('\t', "    ");
                        let pad = width.saturating_sub(clean.width() + 3);
                        out.push(Line::from(vec![
                            Span::styled("▎ ", theme.dim().bg(theme.c(theme.bg_surface))),
                            Span::styled(format!("{clean}{}", " ".repeat(pad)), body_style),
                        ]));
                    }
                    code_buf.clear();
                    code_lang.clear();
                    push_blank(&mut out);
                }
                _ => {}
            }
            continue;
        }

        if let Some(dest) = img_dest.clone() {
            match ev {
                Event::Text(t) | Event::Code(t) => img_alt.push_str(&t),
                Event::End(TagEnd::Image) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    let resolved = resolve_image(&dest, cwd);
                    let mut rendered = false;
                    if let Some(path) = resolved
                        && picture::is_raster_path(&path)
                        && let Ok((img_lines, (iw, ih))) =
                            picture::load_lines(&path, (width.min(56)) as u16, 14, theme)
                    {
                        let caption = if img_alt.is_empty() {
                            format!("🖼 {} ({iw}×{ih})", dest)
                        } else {
                            format!("🖼 {} ({iw}×{ih})", img_alt)
                        };
                        out.push(Line::from(Span::styled(caption, theme.dim())));
                        out.extend(img_lines);
                        rendered = true;
                    }
                    if !rendered {
                        let label = if img_alt.is_empty() {
                            format!("[image: {dest}]")
                        } else {
                            format!("[image: {img_alt} ({dest})]")
                        };
                        out.push(Line::from(Span::styled(label, theme.blue())));
                    }
                    img_dest = None;
                    img_alt.clear();
                }
                _ => {}
            }
            continue;
        }

        if in_table {
            match ev {
                Event::Start(Tag::TableRow | Tag::TableHead) => cur_row.clear(),
                Event::Start(Tag::TableCell) => {
                    in_cell = true;
                    cur_cell.clear();
                }
                Event::End(TagEnd::TableCell) => {
                    in_cell = false;
                    cur_row.push(cur_cell.trim().to_string());
                    cur_cell.clear();
                }
                Event::End(TagEnd::TableRow | TagEnd::TableHead) => {
                    if !cur_row.is_empty() {
                        table_rows.push(std::mem::take(&mut cur_row));
                    }
                }
                Event::End(TagEnd::Table) => {
                    in_table = false;
                    push_blank(&mut out);
                    render_table(&table_rows, theme, &mut out);
                    table_rows.clear();
                    push_blank(&mut out);
                }
                Event::Text(t) | Event::Code(t) if in_cell => cur_cell.push_str(&t),
                _ => {}
            }
            continue;
        }

        match ev {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    push_blank(&mut out);
                    let lvl = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        _ => 3,
                    };
                    in_heading = Some(lvl);
                    style_stack.push(theme.heading(lvl));
                }
                Tag::Paragraph => {
                    if !list_stack.is_empty() && need_list_prefix {
                        push_list_prefix(&mut cur, &mut list_stack, theme);
                        need_list_prefix = false;
                    }
                }
                Tag::BlockQuote(_) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    quote_depth += 1;
                    style_stack.push(theme.muted().add_modifier(Modifier::ITALIC));
                }
                Tag::CodeBlock(kind) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    in_code_block = true;
                    code_buf.clear();
                    code_lang = match kind {
                        CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                }
                Tag::List(start) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    list_stack.push(start);
                }
                Tag::Item => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    need_list_prefix = true;
                }
                Tag::Emphasis => {
                    let s = current_style(&style_stack, theme).add_modifier(Modifier::ITALIC);
                    style_stack.push(s);
                }
                Tag::Strong => {
                    let s = current_style(&style_stack, theme)
                        .fg(theme.c(theme.fg))
                        .add_modifier(Modifier::BOLD);
                    style_stack.push(s);
                }
                Tag::Strikethrough => {
                    let s = current_style(&style_stack, theme)
                        .fg(theme.c(theme.dim))
                        .add_modifier(Modifier::CROSSED_OUT);
                    style_stack.push(s);
                }
                Tag::Link { .. } => {
                    let s = theme.blue().add_modifier(Modifier::UNDERLINED);
                    style_stack.push(s);
                }
                Tag::Image { dest_url, .. } => {
                    img_dest = Some(dest_url.to_string());
                    img_alt.clear();
                }
                Tag::Table(_) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    in_table = true;
                    table_rows.clear();
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Heading(_) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    if in_heading == Some(1) {
                        let rule = "─".repeat(width.min(48));
                        out.push(Line::from(Span::styled(rule, theme.purple())));
                    }
                    in_heading = None;
                    style_stack.pop();
                    push_blank(&mut out);
                }
                TagEnd::Paragraph => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    if list_stack.is_empty() {
                        push_blank(&mut out);
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    quote_depth = quote_depth.saturating_sub(1);
                    style_stack.pop();
                    push_blank(&mut out);
                }
                TagEnd::List(_) => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    list_stack.pop();
                    if list_stack.is_empty() {
                        push_blank(&mut out);
                    }
                }
                TagEnd::Item => {
                    flush(&mut out, &mut cur, quote_depth, theme);
                    need_list_prefix = false;
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                    style_stack.pop();
                }
                _ => {}
            },
            Event::Text(t) => {
                if need_list_prefix {
                    push_list_prefix(&mut cur, &mut list_stack, theme);
                    need_list_prefix = false;
                }
                let st = current_style(&style_stack, theme);
                cur.push(Span::styled(t.to_string(), st));
            }
            Event::Code(c) => {
                if need_list_prefix {
                    push_list_prefix(&mut cur, &mut list_stack, theme);
                    need_list_prefix = false;
                }
                cur.push(Span::styled(format!(" {c} "), theme.code_inline()));
            }
            Event::SoftBreak | Event::HardBreak => {
                flush(&mut out, &mut cur, quote_depth, theme);
            }
            Event::Rule => {
                flush(&mut out, &mut cur, quote_depth, theme);
                push_blank(&mut out);
                out.push(Line::from(Span::styled(
                    "─".repeat(width.min(64)),
                    Style::new().fg(theme.c(theme.border)),
                )));
                push_blank(&mut out);
            }
            Event::TaskListMarker(checked) => {
                if need_list_prefix {
                    let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                    cur.push(Span::styled(indent, theme.dim()));
                    need_list_prefix = false;
                }
                let (glyph, st) = if checked {
                    ("☑ ", theme.green())
                } else {
                    ("☐ ", theme.dim())
                };
                cur.push(Span::styled(glyph, st));
            }
            _ => {}
        }
    }

    flush(&mut out, &mut cur, quote_depth, theme);
    while out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    if out.is_empty() && !md.trim().is_empty() {
        out.push(Line::from(Span::styled(md.to_string(), theme.fg())));
    }
    out
}

fn current_style(stack: &[Style], theme: &Theme) -> Style {
    stack.last().copied().unwrap_or_else(|| theme.fg())
}

fn push_list_prefix(cur: &mut Vec<Span<'static>>, stack: &mut [Option<u64>], theme: &Theme) {
    let depth = stack.len().saturating_sub(1);
    let indent = "  ".repeat(depth);
    let marker = match stack.last_mut() {
        Some(Some(n)) => {
            let s = format!("{indent}{n}. ");
            *n += 1;
            s
        }
        _ => format!("{indent}• "),
    };
    cur.push(Span::styled(marker, theme.purple()));
}

fn render_table(rows: &[Vec<String>], theme: &Theme, out: &mut Vec<Line<'static>>) {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    let mut widths = vec![0usize; cols];
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.width());
        }
    }
    let sep_style = Style::new().fg(theme.c(theme.border));
    for (ri, r) in rows.iter().enumerate() {
        let mut spans = Vec::new();
        for (ci, w) in widths.iter().enumerate() {
            if ci > 0 {
                spans.push(Span::styled(" │ ", sep_style));
            }
            let cell = r.get(ci).map(String::as_str).unwrap_or("");
            let pad = w.saturating_sub(cell.width());
            let st = if ri == 0 {
                theme.heading(2)
            } else {
                theme.fg()
            };
            spans.push(Span::styled(format!("{cell}{}", " ".repeat(pad)), st));
        }
        out.push(Line::from(spans));
        if ri == 0 {
            let rule: String = widths
                .iter()
                .map(|w| "─".repeat(*w))
                .collect::<Vec<_>>()
                .join("─┼─");
            out.push(Line::from(Span::styled(rule, sep_style)));
        }
    }
}

fn resolve_image(dest: &str, cwd: Option<&Path>) -> Option<std::path::PathBuf> {
    if dest.starts_with("http://") || dest.starts_with("https://") {
        return None;
    }
    let p = Path::new(dest);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let base = cwd?;
    let joined = base.join(p);
    joined.is_file().then_some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_headings_bold_code_lists_and_tables() {
        let md = "### Where I'm strong\n- **Structure:** clean `unicode-width` layout\n\n```rust\nlet x = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n";
        let t = Theme::new(true);
        let lines = render(md, 80, None, &t);
        let joined: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Where I'm strong"), "{joined}");
        assert!(!joined.contains("###"), "raw heading hashes leaked:\n{joined}");
        assert!(!joined.contains("**"), "raw bold markers leaked:\n{joined}");
        assert!(joined.contains("• "), "bullet marker missing:\n{joined}");
        assert!(joined.contains("unicode-width"), "{joined}");
        assert!(joined.contains("let x = 1;"), "{joined}");
        assert!(joined.contains("─┼─"), "table separator missing:\n{joined}");
    }
}
