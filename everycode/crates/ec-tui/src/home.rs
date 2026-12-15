//! OpenCode home screen (new-tab flow): banner, context badge, composer,
//! quick-selector chips, recent sessions.

use crate::banner::banner_lines;
use crate::theme::Theme;
use ec_context::SessionSummary;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};

pub struct HomeView<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub links_synced: usize,
    /// e.g. `claude · sonnet · high · ask`
    pub chips: &'a str,
    pub recent: &'a [SessionSummary],
    pub selected: usize,
    pub composer: &'a str,
}

pub fn render(frame: &mut Frame, area: Rect, theme: &Theme, view: &HomeView) {
    let banner = banner_lines(area.width, view.repo, view.branch, theme);
    let banner_h = banner.len() as u16;
    let rows = Layout::vertical([
        Constraint::Length(banner_h),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);

    frame.render_widget(Paragraph::new(banner).alignment(Alignment::Center), rows[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("context: {} links synced", view.links_synced),
            theme.blue(),
        )))
        .alignment(Alignment::Center),
        rows[1],
    );
    frame.render_widget(Paragraph::new(""), rows[2]);
    frame.render_widget(
        Paragraph::new(format!("{}▏", view.composer)).block(
            Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.purple())
                .title(" message · /commands · @file "),
        ),
        rows[3],
    );
    frame.render_widget(
        Paragraph::new(Span::styled(view.chips.to_string(), theme.dim()))
            .alignment(Alignment::Center),
        rows[4],
    );

    let lines: Vec<Line<'static>> = view
        .recent
        .iter()
        .take(rows[5].height as usize)
        .enumerate()
        .map(|(i, s)| {
            let marker = if i == view.selected { "▸ " } else { "  " };
            let when = s.timestamp.as_deref().unwrap_or("");
            let repo = s.repo.as_deref().unwrap_or("");
            let style = if i == view.selected {
                theme.fg()
            } else {
                theme.dim()
            };
            Line::from(vec![
                Span::styled(format!("{marker}{}", s.title), style),
                Span::styled(
                    format!("  {} · {repo} · {when}", s.harness.as_str()),
                    theme.dim(),
                ),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), rows[5]);
}
