//! Draws the state. Every string from the server goes through
//! [`sanitize`] here, and only here.

use rakitra_tokens::{
    Ansi, Color as Token, MUTED_FOREGROUND, PRIMARY, STATUS_INFO, STATUS_OFFLINE, STATUS_ONLINE,
    STATUS_WARNING,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Row, Table, TableState, Wrap};

use super::modal::Modal;
use super::screen::{AccountTab, Content, Page, Tab, Tone};
use super::server::Kind;
use super::state::State;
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
        Page::App(app, _) => app.name.clone(),
        Page::Build(app, id) => format!("{}  build of {id}", app.name),
        Page::Panel => "Panel".to_owned(),
        Page::Servers => "Servers".to_owned(),
        Page::Server(server, kind, engine) => match kind.engine(*engine) {
            Some(engine) => format!("{}  {}", server.name, engine.name()),
            None => server.name.clone(),
        },
        Page::ServerLog(server, name, _) => format!("{}  log of {name}", server.name),
        Page::Databases => "Databases".to_owned(),
        Page::Backups(Some(database)) => format!("{}  backups", database.name),
        Page::Backups(None) => "All backups".to_owned(),
        Page::Users => "Users".to_owned(),
        Page::Members(project) => format!("{}  members", project.name),
        Page::Account(_) => "Account".to_owned(),
    }
}

fn keys(page: &Page) -> &'static str {
    match page {
        Page::Servers => "↑↓ move  enter open  esc back  q quit",
        // Room is short: esc, tab and q work here too.
        Page::Server(_, kind, _) => kind.keys(),
        // As many as fit in 80 columns: r and the arrows work here too.
        Page::Apps => "d deploy  p panel  v servers  b dbs  u users  m members  a account  q quit",
        Page::Databases => "enter backups  x delete  o all backups  esc back  q quit",
        Page::Backups(Some(_)) => "b back up now  enter restore  esc back  q quit",
        Page::Backups(None) => "b back up Rakitra  esc back  q quit",
        Page::Users => "a add  e password  o sign out  f reset 2FA  x remove  esc back  q quit",
        Page::Members(_) => "a give role  x take back  esc back  q quit",
        Page::Account(AccountTab::Tokens) => "a make  x delete  tab next  esc back  q quit",
        Page::Account(AccountTab::Passkeys) => "x remove  tab next  esc back  q quit",
        Page::App(_, Tab::Logs) => "↑↓ scroll  tab next  d deploy  esc back  q quit",
        Page::App(_, Tab::Deployments) => {
            "↑↓ move  enter build output  tab next  d deploy  esc back  q quit"
        }
        Page::App(_, Tab::Releases) => {
            "↑↓ move  enter roll back  tab next  d deploy  esc back  q quit"
        }
        Page::App(_, Tab::Domains) => "a add  x remove  c renew  tab next  esc back  q quit",
        Page::App(_, Tab::Env) => "a add  e set  enter show  x remove  tab next  esc back  q quit",
        Page::App(_, Tab::Connections) => "a add  x remove  s strict  tab next  esc back  q quit",
        Page::ServerLog(..) | Page::Build(..) => "↑↓ scroll  esc back  q quit",
        Page::Panel => "m switch mode  c confirm  h set domain  esc back  q quit",
    }
}

/// Numbered tabs, the one shown in reverse video.
fn tabs(names: &[(&'static str, bool)], theme: Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (number, (name, shown)) in (1..).zip(names) {
        let style = if *shown {
            theme.primary().add_modifier(Modifier::REVERSED)
        } else {
            theme.tone(Tone::Muted)
        };
        spans.push(Span::styled(format!(" {number} {name} "), style));
    }
    Line::from(spans)
}

pub(super) fn draw(frame: &mut Frame<'_>, state: &mut State, theme: Theme) {
    let [head, body, notice, help] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let mut heading = vec![Line::from(vec![
        Span::styled("Rakitra", theme.primary()),
        Span::styled(
            format!("  {}", sanitize(&state.remote)),
            theme.tone(Tone::Muted),
        ),
        Span::raw(format!("  {}", sanitize(&title(&state.page)))),
    ])];
    if let Page::App(_, tab) = state.page {
        heading.push(tabs(&Tab::ALL.map(|one| (one.name(), one == tab)), theme));
    }
    if let Page::Server(_, shown, _) = state.page {
        let names = Kind::ALL.map(|kind| (kind.name(), kind == shown));
        heading.push(tabs(&names, theme));
    }
    if let Page::Account(shown) = state.page {
        let names = AccountTab::ALL.map(|tab| (tab.name(), tab == shown));
        heading.push(tabs(&names, theme));
    }
    frame.render_widget(Paragraph::new(heading), head);
    content(frame, body, state, theme);
    if let Some((text, tone)) = &state.notice {
        let line = Line::styled(sanitize(text), theme.tone(*tone));
        frame.render_widget(Paragraph::new(line), notice);
    }
    let line = Line::styled(keys(&state.page), theme.tone(Tone::Muted));
    frame.render_widget(Paragraph::new(line), help);
    if let Some(shown) = &state.modal {
        modal(frame, body, shown, theme);
    }
}

fn content(frame: &mut Frame<'_>, area: Rect, state: &mut State, theme: Theme) {
    let content = &state.content;
    let line = |(text, tone): &(String, Tone)| Line::styled(sanitize(text), theme.tone(*tone));
    if content.header.is_empty() {
        // A text page follows its end, unless it was scrolled up.
        let height = usize::from(area.height);
        let end = content.lines.len().saturating_sub(state.scroll);
        let end = end.max(height.min(content.lines.len()));
        let shown: Vec<_> = content
            .lines
            .iter()
            .take(end)
            .skip(end.saturating_sub(height))
            .map(line)
            .collect();
        frame.render_widget(Paragraph::new(shown), area);
        return;
    }
    table(frame, area, content, &mut state.table, theme);
}

fn table(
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

/// A box in the middle of `area`.
fn modal(frame: &mut Frame<'_>, area: Rect, modal: &Modal, theme: Theme) {
    let (title, lines) = match modal {
        Modal::Confirm { question, .. } => (
            "Confirm".to_owned(),
            vec![
                Line::raw(sanitize(question)),
                Line::styled("y yes  any other key no", theme.tone(Tone::Muted)),
            ],
        ),
        Modal::Form(form) => {
            let mut lines: Vec<_> = form
                .fields
                .iter()
                .enumerate()
                .map(|(at, field)| {
                    let style = if at == form.focus {
                        theme.primary()
                    } else {
                        theme.tone(Tone::Muted)
                    };
                    let mark = if at == form.focus { "> " } else { "  " };
                    Line::from(vec![
                        Span::styled(format!("{mark}{}: ", field.label), style),
                        Span::raw(sanitize(&field.shown())),
                    ])
                })
                .collect();
            if let Some(error) = &form.error {
                lines.push(Line::styled(sanitize(error), theme.tone(Tone::Bad)));
            }
            lines.push(Line::styled(
                "enter send  tab next field  esc cancel",
                theme.tone(Tone::Muted),
            ));
            (form.title.to_owned(), lines)
        }
        Modal::Reveal(shown) => {
            let mut lines: Vec<_> = shown
                .text
                .lines()
                .map(|line| Line::raw(sanitize(line)))
                .collect();
            lines.push(Line::styled("any key closes", theme.tone(Tone::Muted)));
            (sanitize(&shown.title), lines)
        }
    };
    let width = area.width.min(76);
    let inside = usize::from(width.saturating_sub(2)).max(1);
    let rows: usize = lines
        .iter()
        .map(|line| line.width().div_ceil(inside).max(1))
        .sum();
    let height = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(3)
        .min(area.height);
    let [middle] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    let [middle] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(middle);
    frame.render_widget(Clear, middle);
    let block = Block::bordered().title(title).border_style(theme.primary());
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        middle,
    );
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
