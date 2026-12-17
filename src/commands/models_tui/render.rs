//! Drawing functions for the models TUI. Pure rendering — no state mutation
//! beyond cloning ListStates for `render_stateful_widget`.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph},
};

use super::App;
use crate::commands::models::{ModelEntry, ProbeStatus};

pub fn ui(f: &mut ratatui::Frame, app: &App) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(f.area());

    draw_header(f, outer[0], app);
    draw_body(f, outer[1], app);
    draw_footer(f, outer[2], app);
}

fn draw_header(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let up = app
        .results
        .iter()
        .filter(|r| matches!(r, Some(p) if matches!(p.status, ProbeStatus::Up { .. })))
        .count();
    let total_models: usize = app
        .results
        .iter()
        .filter_map(|r| r.as_ref())
        .map(|r| r.models.len())
        .sum();

    let status = if app.probing {
        Span::styled(" probing… ", Style::default().fg(Color::Yellow))
    } else {
        Span::styled(
            format!(" {} up · {} models ", up, total_models),
            Style::default().fg(Color::Green),
        )
    };
    let refresh = app
        .last_refresh
        .as_deref()
        .map(|t| {
            Span::styled(
                format!("refreshed {} ", t),
                Style::default().fg(Color::DarkGray),
            )
        })
        .unwrap_or_default();

    let title = Line::from(vec![
        Span::styled(
            " crabjar models ",
            Style::default().fg(Color::Black).bg(Color::Cyan),
        ),
        status,
        refresh,
    ]);
    f.render_widget(Paragraph::new(title).block(Block::default()), area);
}

fn draw_body(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);

    draw_endpoints(f, cols[0], app);
    draw_models(f, cols[1], app);
}

fn status_style(status: &ProbeStatus) -> Style {
    match status {
        ProbeStatus::Up { .. } => Style::default().fg(Color::Green),
        ProbeStatus::AuthFailed => Style::default().fg(Color::Yellow),
        ProbeStatus::Unreachable | ProbeStatus::Http { .. } | ProbeStatus::BadBody => {
            Style::default().fg(Color::Red)
        }
    }
}

fn status_glyph(status: &ProbeStatus) -> &'static str {
    match status {
        ProbeStatus::Up { .. } => "●",
        ProbeStatus::AuthFailed => "◐",
        ProbeStatus::Unreachable => "○",
        ProbeStatus::Http { .. } | ProbeStatus::BadBody => "✕",
    }
}

fn draw_endpoints(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let border = if app.focus_models {
        Style::default()
    } else {
        Style::default().fg(Color::Cyan)
    };
    let items: Vec<ListItem> = app
        .endpoints
        .iter()
        .enumerate()
        .map(
            |(i, ep)| match app.results.get(i).and_then(|r| r.as_ref()) {
                Some(result) => {
                    let detail = match &result.status {
                        ProbeStatus::Up { model_count } => format!("{} models", model_count),
                        other => other.label().to_string(),
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("{} ", status_glyph(&result.status)),
                            status_style(&result.status),
                        ),
                        Span::raw(ep.name.clone()),
                        Span::styled(
                            format!("  {}", detail),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                }
                None => ListItem::new(Line::from(vec![
                    Span::styled("◌ ", Style::default().fg(Color::DarkGray)),
                    Span::raw(ep.name.clone()),
                ])),
            },
        )
        .collect();

    f.render_stateful_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Endpoints ")
                .border_style(border),
        ),
        area,
        &mut app.endpoint_state.clone(),
    );
}

fn draw_models(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let border = if app.focus_models {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default()
    };
    let title = if app.filtering {
        format!(" Models [/{}] ", app.filter)
    } else {
        " Models ".to_string()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(border);

    let Some(idx) = app.selected_endpoint() else {
        f.render_widget(Paragraph::new("no endpoint selected").block(block), area);
        return;
    };

    let body: Vec<Line> = match app.results.get(idx).and_then(|r| r.as_ref()) {
        None => vec![Line::from(Span::styled(
            if app.probing {
                "probing…"
            } else {
                "no results"
            },
            Style::default().fg(Color::DarkGray),
        ))],
        Some(result) => match &result.status {
            ProbeStatus::Up { .. } => {
                let models = app.visible_models();
                if models.is_empty() {
                    vec![Line::from(Span::styled(
                        if app.filter.is_empty() {
                            "no models reported".to_string()
                        } else {
                            format!("no models match /{}", app.filter)
                        },
                        Style::default().fg(Color::DarkGray),
                    ))]
                } else {
                    let selected = app.model_state.selected().unwrap_or(0);
                    models
                        .iter()
                        .enumerate()
                        .map(|(row, m)| model_line(m, row == selected))
                        .collect()
                }
            }
            ProbeStatus::AuthFailed => {
                let mut lines = vec![Line::from(Span::styled(
                    "auth failed (401/403)",
                    status_style(&result.status),
                ))];
                lines.push(
                    result
                        .hint
                        .as_deref()
                        .map(|h| Line::from(Span::styled(h, Style::default().fg(Color::DarkGray))))
                        .unwrap_or_else(|| {
                            Line::from(Span::styled(
                                "check the api_key_env value and that the env var is exported",
                                Style::default().fg(Color::DarkGray),
                            ))
                        }),
                );
                lines
            }
            other => {
                let mut lines = vec![Line::from(Span::styled(
                    format!("{}: {}", other.label(), result.url),
                    status_style(other),
                ))];
                if let Some(err) = &result.error {
                    lines.push(Line::from(Span::styled(
                        truncate(err, 120),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                lines
            }
        },
    };

    f.render_stateful_widget(
        List::new(
            body.into_iter()
                .map(ListItem::new)
                .collect::<Vec<ListItem>>(),
        )
        .block(block),
        area,
        &mut app.model_state.clone(),
    );
}

fn model_line(m: &ModelEntry, selected: bool) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{} ", if selected { "▸" } else { " " }),
        Style::default().fg(Color::Cyan),
    )];
    spans.push(Span::styled(
        m.id.clone(),
        if selected {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        },
    ));
    if m.loaded == Some(true) {
        spans.push(Span::styled(" [loaded]", Style::default().fg(Color::Green)));
    }
    if let Some(q) = &m.quant {
        spans.push(Span::styled(
            format!(" {}", q),
            Style::default().fg(Color::Magenta),
        ));
    }
    if let Some(ctx) = m.context_length {
        spans.push(Span::styled(
            format!(" {}ctx", format_ctx(ctx)),
            Style::default().fg(Color::Blue),
        ));
    }
    Line::from(spans)
}

fn format_ctx(ctx: u64) -> String {
    if ctx >= 1_000_000 {
        format!("{:.1}M", ctx as f64 / 1_000_000.0)
    } else if ctx >= 1_000 {
        format!("{}K", ctx / 1_000)
    } else {
        ctx.to_string()
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut)
    }
}

fn draw_footer(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let help = if app.filtering {
        "type to filter · Enter: apply · Esc: clear"
    } else {
        "j/k: move · Tab/Enter: switch pane · /: filter · r: refresh · q: quit"
    };
    f.render_widget(
        Paragraph::new(Span::styled(help, Style::default().fg(Color::DarkGray))),
        area,
    );
}
