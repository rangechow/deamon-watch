//! Build information for the local dw client, independent of the selected service.
use crate::app::BUILD_VERSION;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::env::consts::{ARCH, OS};

pub(super) fn about_lines() -> Vec<Line<'static>> {
    let accent = Style::default().fg(Color::LightCyan);
    vec![
        Line::default(),
        Line::styled("deamon-watch", accent.add_modifier(Modifier::BOLD)),
        Line::from(vec![
            Span::raw(format!("dw {BUILD_VERSION}")),
            Span::styled(format!("  ·  TUI client  ·  {OS}/{ARCH}"), Style::default().fg(Color::Gray)),
        ]),
        Line::from("Manage foreground services and daemons on a single host."),
        Line::default(),
        Line::styled("Download dw on GitHub", Style::default().add_modifier(Modifier::BOLD)),
        Line::styled(env!("CARGO_PKG_REPOSITORY"), accent.add_modifier(Modifier::UNDERLINED)),
        Line::default(),
    ]
}
