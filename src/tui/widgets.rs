use std::io::{self, Write};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::{DefaultTerminal, Frame};

use crate::settings::SessionDetailColorSettings;

#[derive(Debug, Clone, Copy)]
pub(crate) struct UiPalette {
    pub canvas: Color,
    pub panel: Color,
    pub panel_alt: Color,
    pub selection: Color,
    pub message_selection: Color,
    pub grid: Color,
    pub border: Color,
    pub signal: Color,
    pub success: Color,
    pub cyan: Color,
    pub amber: Color,
    pub danger: Color,
    pub violet: Color,
    pub text: Color,
    pub text_soft: Color,
    pub muted: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

pub(crate) const UI: UiPalette = UiPalette {
    canvas: rgb(17, 20, 24),
    panel: rgb(23, 27, 33),
    panel_alt: rgb(30, 36, 44),
    selection: rgb(37, 50, 68),
    message_selection: rgb(32, 74, 120),
    grid: rgb(43, 50, 60),
    border: rgb(52, 61, 73),
    signal: rgb(124, 167, 217),
    success: rgb(134, 185, 140),
    cyan: rgb(121, 184, 199),
    amber: rgb(211, 170, 110),
    danger: rgb(217, 123, 132),
    violet: rgb(169, 155, 203),
    text: rgb(225, 230, 235),
    text_soft: rgb(168, 176, 186),
    muted: rgb(115, 125, 137),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    Sessions,
    Skills,
    Mcp,
    Memories,
}

pub(crate) const fn surface_for_digit(ch: char) -> Option<Surface> {
    match ch {
        '1' => Some(Surface::Sessions),
        '2' => Some(Surface::Skills),
        '3' => Some(Surface::Mcp),
        '4' => Some(Surface::Memories),
        _ => None,
    }
}

macro_rules! detail_theme {
    ($($field:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy)]
        pub(crate) struct SessionDetailTheme { $(pub $field: Color,)+ }
        impl From<&SessionDetailColorSettings> for SessionDetailTheme {
            fn from(c: &SessionDetailColorSettings) -> Self { Self { $($field: c.$field.to_ratatui(),)+ } }
        }
    };
}
detail_theme!(
    border,
    popup_title,
    metadata_key,
    metadata_value,
    conversation_header,
    empty_text,
    status_success,
    status_error,
    footer_key,
    footer_text,
    footer_separator,
    user_header,
    user_content,
    assistant_header,
    assistant_content,
    skill_header,
    skill_content,
    tool_call_header,
    tool_call_content,
    tool_result_header,
    tool_result_content,
    system_header,
    system_content,
    error_header,
    error_content,
);
impl Default for SessionDetailTheme {
    fn default() -> Self {
        Self::from(&SessionDetailColorSettings::default())
    }
}

pub(crate) struct ManagedTerminal {
    pub terminal: DefaultTerminal,
    alternate_scroll: bool,
}

impl ManagedTerminal {
    pub(crate) fn enter_with_native_selection() -> Result<Self> {
        let mut terminal = ratatui::try_init().context("failed to initialize terminal UI")?;
        if let Err(err) = write_alt_scroll(&mut io::stdout(), true) {
            let _ = ratatui::try_restore();
            return Err(err).context("failed to enable terminal alternate scrolling");
        }
        if let Err(err) = terminal.hide_cursor() {
            let _ = write_alt_scroll(&mut io::stdout(), false);
            let _ = ratatui::try_restore();
            return Err(err).context("failed to hide terminal cursor");
        }
        Ok(Self {
            terminal,
            alternate_scroll: true,
        })
    }
}

impl Drop for ManagedTerminal {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        if self.alternate_scroll {
            let _ = write_alt_scroll(&mut io::stdout(), false);
        }
        let _ = ratatui::try_restore();
    }
}

fn write_alt_scroll(w: &mut impl Write, enabled: bool) -> io::Result<()> {
    w.write_all(if enabled {
        b"\x1b[?1007h"
    } else {
        b"\x1b[?1007l"
    })?;
    w.flush()
}

pub(crate) const fn fg(c: Color) -> Style {
    Style::new().fg(c)
}
pub(crate) const fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}
pub(crate) fn sp(text: impl Into<String>, c: Color) -> Span<'static> {
    Span::styled(text.into(), fg(c))
}
pub(crate) fn bsp(text: impl Into<String>, c: Color) -> Span<'static> {
    Span::styled(text.into(), bold(c))
}
pub(crate) const fn is_key_press(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

pub(crate) const fn is_plain_key(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT))
}

pub(crate) fn apply_search_input(query: &mut String, searching: &mut bool, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::Enter => {
            *searching = false;
            false
        }
        KeyCode::Backspace => {
            query.pop();
            true
        }
        KeyCode::Char(c) if is_plain_key(key) => {
            query.push(c);
            true
        }
        _ => false,
    }
}

pub(crate) fn filter_matching_indices(haystacks: &[String], query: &str) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    haystacks
        .iter()
        .enumerate()
        .filter(|(_, h)| terms.iter().all(|t| h.contains(t)))
        .map(|(i, _)| i)
        .collect()
}

pub(crate) fn parse_pairs(spec: &str) -> Vec<(&str, &str)> {
    spec.split('|').filter_map(|p| p.split_once(':')).collect()
}

pub(crate) fn render_canvas(frame: &mut Frame<'_>) {
    frame.render_widget(
        Block::new().style(Style::new().bg(UI.canvas).fg(UI.text)),
        frame.area(),
    );
}

pub(crate) fn render_header_frame(frame: &mut Frame<'_>, area: Rect, title: &str) {
    if area.width < 4 || area.height < 4 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(UI.border))
        .style(Style::new().bg(UI.panel).fg(UI.text))
        .title(sp(title, UI.text_soft));
    frame.render_widget(block, area);
}

pub(crate) const fn header_inner(area: Rect) -> Rect {
    Rect::new(
        area.x.saturating_add(2),
        area.y.saturating_add(1),
        area.width.saturating_sub(4),
        area.height.saturating_sub(2),
    )
}

pub(crate) fn render_chrome(
    frame: &mut Frame<'_>,
    footer_h: u16,
    frame_title: &str,
    section: &'static str,
    context: Vec<Span<'static>>,
) -> [Rect; 3] {
    render_canvas(frame);
    let r = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(footer_h),
    ])
    .split(frame.area());
    render_header_frame(frame, r[0], frame_title);
    let mut spans = vec![
        bsp(" mena ", UI.text),
        sp("· ", UI.border),
        bsp(section, UI.signal),
        Span::raw("  "),
    ];
    spans.extend(context);
    frame.render_widget(Paragraph::new(Line::from(spans)), header_inner(r[0]));
    [r[0], r[1], r[2]]
}

pub(crate) fn panel_title(
    label: impl Into<String>,
    meta: Option<String>,
    active: bool,
) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        bsp(label, if active { UI.text } else { UI.text_soft }),
    ];
    if let Some(m) = meta {
        spans.extend([sp("  ", UI.border), sp(m, UI.muted)]);
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

pub(crate) fn panel_block(title: Line<'_>, active: bool) -> Block<'_> {
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(if active { UI.signal } else { UI.border }))
        .style(Style::new().bg(UI.panel).fg(UI.text))
        .title(title)
}

pub(crate) const fn selection_style() -> Style {
    Style::new()
        .bg(UI.selection)
        .fg(UI.text)
        .add_modifier(Modifier::BOLD)
}
pub(crate) const fn row_style(selected: bool) -> Style {
    if selected {
        selection_style()
    } else {
        Style::new().fg(UI.text).bg(UI.panel)
    }
}
pub(crate) const fn table_header_style() -> Style {
    Style::new()
        .fg(UI.text_soft)
        .bg(UI.panel_alt)
        .add_modifier(Modifier::BOLD)
}
pub(crate) fn badge(label: impl Into<String>, color: Color) -> Span<'static> {
    bsp(format!("● {}", label.into()), color)
}

pub(crate) fn scroll_meter(pos: usize, max: usize, cells: usize) -> String {
    let pct = pos.saturating_mul(100).checked_div(max).unwrap_or(100);
    let filled = if max == 0 {
        cells
    } else {
        pos.saturating_mul(cells).checked_div(max).unwrap_or(cells)
    }
    .min(cells);
    format!(
        "[{}{}] {pct:>3}%",
        "■".repeat(filled),
        "·".repeat(cells.saturating_sub(filled))
    )
}

pub(crate) fn two_pane_split(area: Rect, list_pct: u16) -> [Rect; 2] {
    let r = if area.width < 100 {
        Layout::vertical([Constraint::Percentage(46), Constraint::Percentage(54)]).split(area)
    } else {
        Layout::horizontal([
            Constraint::Percentage(list_pct),
            Constraint::Percentage(100 - list_pct),
        ])
        .split(area)
    };
    [r[0], r[1]]
}

pub(crate) fn filter_context(
    searching: bool,
    query: &str,
    shown: usize,
    total: usize,
    unit: &str,
) -> Vec<Span<'static>> {
    if searching {
        vec![
            badge("Filter", UI.amber),
            sp("  Query: ", UI.muted),
            bsp(format!("{query}▌"), UI.amber),
        ]
    } else if !query.is_empty() {
        vec![
            badge("Filtered", UI.amber),
            sp(format!("  Query: {query}"), UI.amber),
            sp(format!("  {shown}/{total} loaded"), UI.muted),
        ]
    } else {
        vec![
            badge("All", UI.cyan),
            sp(format!("  {shown} {unit}"), UI.text_soft),
        ]
    }
}

pub(crate) struct TablePane<'a> {
    pub rows: Vec<Row<'a>>,
    pub widths: &'a [Constraint],
    pub headers: &'a [&'a str],
    pub title: Line<'a>,
    pub active: bool,
    pub symbol: &'static str,
    pub selected: Option<usize>,
}

pub(crate) fn render_table_pane(frame: &mut Frame<'_>, area: Rect, pane: TablePane<'_>) {
    let table = Table::new(pane.rows, pane.widths.to_vec())
        .header(Row::new(pane.headers.iter().copied()).style(table_header_style()))
        .row_highlight_style(selection_style())
        .highlight_symbol(pane.symbol)
        .block(panel_block(pane.title, pane.active));
    let mut state = TableState::default();
    state.select(pane.selected);
    frame.render_stateful_widget(table, area, &mut state);
}

pub(crate) fn render_modal(
    frame: &mut Frame<'_>,
    w: u16,
    h: u16,
    title: Line<'_>,
    border: Color,
    lines: Vec<Line<'static>>,
    align: Alignment,
) {
    let area = centered_rect(frame.area(), w, h);
    frame.render_widget(Clear, area);
    let block = panel_block(title, true).border_style(fg(border));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .alignment(align)
            .wrap(Wrap { trim: true }),
        inner,
    );
}

pub(crate) fn keymap_popup(frame: &mut Frame<'_>, section: &'static str, spec: &str) {
    let pairs = parse_pairs(spec);
    let mut lines = vec![Line::from(bsp(section, UI.signal))];
    lines.extend(pairs.iter().map(|(k, a)| {
        Line::from(vec![
            bsp(format!("{k:<14}"), UI.signal),
            sp(*a, UI.text_soft),
        ])
    }));
    render_modal(
        frame,
        64,
        u16::try_from(pairs.len() + 4).unwrap_or(u16::MAX),
        panel_title("Keys", Some("press any key to close".into()), true),
        UI.signal,
        lines,
        Alignment::Left,
    );
}

pub(crate) fn hints_line(width: u16, full: &str, compact: &str) -> Line<'static> {
    hints_themed(width, full, compact, UI.signal, UI.text_soft, UI.grid)
}

pub(crate) fn hints_themed(
    width: u16,
    full: &str,
    compact: &str,
    key: Color,
    text: Color,
    sep: Color,
) -> Line<'static> {
    let f = parse_pairs(full);
    let rendered = themed_key_hints(&f, key, text, sep);
    if rendered.width() <= usize::from(width) {
        return rendered;
    }
    let mut hints = parse_pairs(compact);
    while themed_key_hints(&hints, key, text, sep).width() > usize::from(width) && hints.len() > 1 {
        let rm = hints
            .iter()
            .position(|(k, _)| !matches!(*k, "?" | "q" | "Esc"))
            .unwrap_or(0);
        hints.remove(rm);
    }
    themed_key_hints(&hints, key, text, sep)
}

pub(crate) fn key_hints(spec: &str) -> Line<'static> {
    themed_key_hints(&parse_pairs(spec), UI.signal, UI.text_soft, UI.grid)
}

pub(crate) fn themed_key_hints(
    hints: &[(&str, &str)],
    key: Color,
    text: Color,
    sep: Color,
) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (k, action)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("   "));
        }
        let br = fg(sep).bg(UI.panel_alt);
        spans.extend([
            Span::styled("[", br),
            Span::styled((*k).to_owned(), bold(key).bg(UI.panel_alt)),
            Span::styled("]", br),
            sp(format!(" {action}"), text),
        ]);
    }
    Line::from(spans)
}

pub(crate) fn footer_status_str(
    frame: &mut Frame<'_>,
    area: Rect,
    status: Option<(&str, bool)>,
    full: &str,
    compact: &str,
    centered: bool,
) {
    let line = match status {
        Some((msg, err)) => Line::from(sp(msg, if err { UI.danger } else { UI.success })),
        None => hints_line(area.width, full, compact),
    };
    let p = Paragraph::new(line);
    frame.render_widget(
        if centered {
            p.alignment(Alignment::Center)
        } else {
            p
        },
        area,
    );
}

pub(crate) fn centered_rect(area: Rect, pw: u16, ph: u16) -> Rect {
    let (w, h) = (
        pw.min(area.width.saturating_sub(2)).max(1),
        ph.min(area.height.saturating_sub(2)).max(1),
    );
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

pub(crate) fn thinking_orb_spans(tick: usize, label: &str) -> Vec<Span<'static>> {
    const ORBS: &[&str] = &[" ⠂⠄⠂ ", " ⠅⠤⠅ ", " ⣁⠶⣁ ", " ⣾⠽⣷ ", " ⣴⠾⣦ ", " ⠅⠤⠅ "];
    vec![
        sp(ORBS[tick % ORBS.len()], UI.signal),
        sp(format!(" {label} "), UI.text_soft),
    ]
}
