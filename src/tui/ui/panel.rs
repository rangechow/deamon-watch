//! Log streaming continues while viewing service details or configuration files.
use super::{Panel, Ui};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

impl Ui {
    fn panel_block(&self, title: String, width: u16) -> Block<'static> {
        let tab = |active: bool, text: &'static str| {
            if active {
                Span::styled(text, Style::default().fg(Color::Black).bg(Color::LightCyan).add_modifier(Modifier::BOLD))
            } else {
                Span::styled(text, Style::default().fg(Color::Gray))
            }
        };
        let browsing = self.browser.is_some();
        let mut tabs = vec![
            tab(!browsing && self.panel == Panel::Logs, " ← Logs "),
            tab(!browsing && self.panel == Panel::Detail, " Detail → "),
        ];
        if browsing || self.selected_svc().is_some_and(|s| s["config_sources"][0].is_string()) {
            tabs.push(tab(browsing, " c Config "));
        }
        let tabs = Line::from(tabs).right_aligned();
        let title = Line::from(title);
        let fits = title.width() + tabs.width() + 4 <= usize::from(width);
        let block = Block::default().borders(Borders::ALL).title(title);
        if fits { block.title_top(tabs) } else { block.title_bottom(tabs) }
    }

    pub(super) fn draw_panel(&mut self, f: &mut Frame, area: Rect) {
        if let Some(browser) = &self.browser {
            let block = self.panel_block(browser.title(), area.width);
            let inner = block.inner(area);
            f.render_widget(block, area);
            self.browser.as_mut().unwrap().draw(f, inner);
            return;
        }
        match self.panel {
            Panel::Logs => self.draw_logs(f, area),
            Panel::Detail => {
                let title = format!(" detail: {} ", self.selected.as_deref().unwrap_or("none"));
                let block = self.panel_block(title, area.width);
                let inner = block.inner(area);
                f.render_widget(block, area);
                if inner.is_empty() {
                    return;
                }
                let paragraph = Paragraph::new(self.detail_lines()).wrap(Wrap { trim: false });
                let max = paragraph.line_count(inner.width).saturating_sub(inner.height as usize);
                self.detail_page = inner.height.saturating_sub(1).max(1);
                self.detail_scroll = self.detail_scroll.min(max.min(u16::MAX as usize) as u16);
                f.render_widget(paragraph.scroll((self.detail_scroll, 0)), inner);
            }
        }
    }

    fn draw_logs(&self, f: &mut Frame, area: Rect) {
        let h = area.height.saturating_sub(2) as usize;
        // the filter applies to what is displayed; the retained history is untouched
        let matched: Vec<&Line<'static>> = match &self.filter {
            Some(f) if !f.is_empty() => {
                let needle = f.to_lowercase();
                self.log_lines
                    .iter()
                    .filter(|l| {
                        let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect::<String>().to_lowercase();
                        text.contains(&needle)
                    })
                    .collect()
            }
            _ => self.log_lines.iter().collect(),
        };
        let n = matched.len();
        let end = n.saturating_sub(self.log_scroll.min(n));
        let start = end.saturating_sub(h);
        let lines: Vec<Line> = matched[start..end].iter().map(|l| (*l).clone()).collect();
        let title = format!(
            " log: {} {}{}{}{} ",
            self.current_source(),
            if self.log_paused { "[paused]" } else { "[follow]" },
            if self.log_wrap { " [wrap]" } else { "" },
            self.filter.as_ref().map(|f| format!(" [filter: {f} — {n} line(s)]")).unwrap_or_default(),
            if self.zoom > 0 { format!(" [zoom {}]", self.zoom) } else { String::new() }
        );
        let mut p = Paragraph::new(lines).block(self.panel_block(title, area.width));
        if self.log_wrap {
            p = p.wrap(Wrap { trim: false });
        }
        f.render_widget(p, area);
    }
}
