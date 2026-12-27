//! Draws the state. Every string from the server goes through
//! [`sanitize`] here, and only here.

use rakitra_tokens::{
    Ansi, Color as Token, MUTED_FOREGROUND, PRIMARY, STATUS_INFO, STATUS_OFFLINE, STATUS_ONLINE,
    STATUS_WARNING,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Table, TableState};

use super::State;
use super::screen::{Content, Page, Tone};
use crate::sanitize;

/// The widest a column grows to fit its cells.
const MAX_COLUMN: usize = 48;

/// Which colours the terminal gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Theme {
    /// `NO_COLOR`: words and reverse video only.
    Plain,
    Ansi,
    TrueColor,
}

impl Theme {
    /// From the values of `NO_COLOR` and `COLORTERM`.
    pub(super) fn from_env(no_color: Option<&str>, color_term: Option<&str>) -> Self {
        if no_color.is_some_and(|value| !value.is_empty()) {
            Self::Plain
        } else if matches!(color_term, Some("truecolor" | "24bit")) {
            Self::TrueColor
        } else {
            Self::Ansi
        }
    }

    fn color(self, token: Token) -> Style {
        match self {
            Self::Plain => Style::new(),
            Self::Ansi => Style::new().fg(ansi(token.ansi)),
            Self::TrueColor => {
                let [red, green, blue] = token.rgb;
                Style::new().fg(Color::Rgb(red, green, blue))
            }
        }
    }

    pub(super) fn tone(self, tone: Tone) -> Style {
        match tone {
            Tone::Plain => Style::new(),
            Tone::Good => self.color(STATUS_ONLINE),
            Tone::Bad => self.color(STATUS_OFFLINE),
            Tone::Warn => self.color(STATUS_WARNING),
            Tone::Info => self.color(STATUS_INFO),
            Tone::Muted => self.color(MUTED_FOREGROUND),
        }
    }

    fn primary(self) -> Style {
        self.color(PRIMARY).add_modifier(Modifier::BOLD)
    }
}

const fn ansi(color: Ansi) -> Color {
    match color {
        Ansi::Black => Color::Black,
        Ansi::Red => Color::Red,
        Ansi::Green => Color::Green,
        Ansi::Yellow => Color::Yellow,
        Ansi::Blue => Color::Blue,
        Ansi::Magenta => Color::Magenta,
        Ansi::Cyan => Color::Cyan,
        Ansi::White => Color::Gray,
        Ansi::BrightBlack => Color::DarkGray,
        Ansi::BrightRed => Color::LightRed,
        Ansi::BrightGreen => Color::LightGreen,
        Ansi::BrightYellow => Color::LightYellow,
        Ansi::BrightBlue => Color::LightBlue,
        Ansi::BrightMagenta => Color::LightMagenta,
        Ansi::BrightCyan => Color::LightCyan,
        Ansi::BrightWhite => Color::White,
    }
}

fn title(page: &Page) -> String {
    match page {
        Page::Apps => "Apps".to_owned(),
    }
}

fn keys(page: &Page) -> &'static str {
    match page {
        Page::Apps => "↑↓ move  r refresh  q quit",
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, state: &mut State, theme: Theme) {
    let [head, body, notice, help] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let heading = Line::from(vec![
        Span::styled("Rakitra", theme.primary()),
        Span::styled(
            format!("  {}", sanitize(&state.remote)),
            theme.tone(Tone::Muted),
        ),
        Span::raw(format!("  {}", sanitize(&title(state.page())))),
    ]);
    frame.render_widget(Paragraph::new(heading), head);
    content(frame, body, &state.content, &mut state.table, theme);
    if let Some((text, tone)) = &state.notice {
        let line = Line::styled(sanitize(text), theme.tone(*tone));
        frame.render_widget(Paragraph::new(line), notice);
    }
    let line = Line::styled(keys(state.page()), theme.tone(Tone::Muted));
    frame.render_widget(Paragraph::new(line), help);
}

fn content(
    frame: &mut Frame<'_>,
    area: Rect,
    content: &Content,
    table: &mut TableState,
    theme: Theme,
) {
    let height = u16::try_from(content.lines.len()).unwrap_or(u16::MAX);
    let [top, rest] =
        Layout::vertical([Constraint::Length(height), Constraint::Fill(1)]).areas(area);
    let lines: Vec<Line<'_>> = content
        .lines
        .iter()
        .map(|(text, tone)| Line::styled(sanitize(text), theme.tone(*tone)))
        .collect();
    frame.render_widget(Paragraph::new(lines), top);
    if content.header.is_empty() {
        return;
    }
    let widths = widths(content);
    let rows = content.rows.iter().map(|row| {
        Row::new(
            row.cells
                .iter()
                .map(|(text, tone)| Span::styled(sanitize(text), theme.tone(*tone))),
        )
    });
    let widget = Table::new(rows, widths)
        .header(Row::new(content.header.iter().copied()).style(Modifier::BOLD))
        .column_spacing(2)
        .row_highlight_style(Modifier::REVERSED);
    frame.render_stateful_widget(widget, rest, table);
}

/// Each column as wide as its widest cell, the last one taking the rest.
fn widths(content: &Content) -> Vec<Constraint> {
    let columns = content.header.len();
    content
        .header
        .iter()
        .enumerate()
        .map(|(index, name)| {
            if index.saturating_add(1) == columns {
                return Constraint::Fill(1);
            }
            let widest = content
                .rows
                .iter()
                .filter_map(|row| row.cells.get(index))
                .map(|(text, _)| text.chars().count())
                .fold(name.chars().count(), usize::max)
                .min(MAX_COLUMN);
            Constraint::Length(u16::try_from(widest).unwrap_or(u16::MAX))
        })
        .collect()
}
