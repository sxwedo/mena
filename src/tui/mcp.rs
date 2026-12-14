use std::collections::HashMap;

use anyhow::{Result, anyhow};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Cell, Paragraph, Row};
use unicode_width::UnicodeWidthChar;

use super::widgets::{
    Surface, TablePane, UI, apply_search_input, badge, bold, bsp, fg, filter_matching_indices,
    hints_line, is_key_press, is_plain_key, key_hints, keymap_popup, panel_block, panel_title,
    render_chrome, render_modal, render_table_pane, scroll_meter, sp, surface_for_digit,
    two_pane_split,
};
use crate::mcp::{McpDetail, McpRegistration};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum McpFocus {
    #[default]
    List,
    Detail,
}

pub(crate) struct McpDetailLayout {
    pub(crate) registration_index: usize,
    pub(crate) width: u16,
    pub(crate) lines: Vec<Line<'static>>,
}
pub(crate) struct McpNotice {
    pub(crate) message: String,
    pub(crate) error: bool,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct McpApp {
    pub(crate) registrations: Vec<McpRegistration>,
    pub(crate) visible: Vec<usize>,
    pub(crate) selected_index: usize,
    pub(crate) query: String,
    pub(crate) is_searching: bool,
    pub(crate) focus: McpFocus,
    pub(crate) detail_scroll: usize,
    pub(crate) detail_max_scroll: usize,
    pub(crate) detail_layout: Option<McpDetailLayout>,
    pub(crate) full_screen_detail: bool,
    pub(crate) probe_in_progress: Option<usize>,
    pub(crate) exit_after_probe: bool,
    pub(crate) pending_probe: Option<usize>,
    pub(crate) pending_delete: Option<usize>,
    pub(crate) show_help: bool,
    pub(crate) notice: Option<McpNotice>,
    search_index: Vec<String>,
    probe_details: HashMap<usize, McpDetail>,
    probe_errors: HashMap<usize, String>,
    detail_texts: HashMap<usize, String>,
}

impl McpApp {
    pub(crate) fn new(registrations: Vec<McpRegistration>) -> Self {
        Self {
            search_index: registrations.iter().map(registration_search_text).collect(),
            visible: (0..registrations.len()).collect(),
            registrations,
            ..Self::default()
        }
    }
    pub(crate) fn recompute_filter(&mut self) {
        let prev = self.selected_catalog_index();
        self.visible = filter_matching_indices(&self.search_index, &self.query);
        self.selected_index = prev
            .and_then(|s| self.visible.iter().position(|&i| i == s))
            .unwrap_or_default();
        if self.selected_catalog_index() != prev {
            (self.detail_scroll, self.detail_max_scroll) = (0, 0);
        }
    }
    pub(crate) fn selected_catalog_index(&self) -> Option<usize> {
        self.visible.get(self.selected_index).copied()
    }
    pub(crate) fn selected_registration(&self) -> Option<&McpRegistration> {
        self.selected_catalog_index()
            .and_then(|i| self.registrations.get(i))
    }
    pub(crate) fn selected_probe_error(&self) -> Option<&str> {
        self.selected_catalog_index()
            .and_then(|i| self.probe_errors.get(&i))
            .map(String::as_str)
    }
    pub(crate) fn selected_detail_text(&mut self) -> Option<&str> {
        let idx = self.selected_catalog_index()?;
        if !self.detail_texts.contains_key(&idx) {
            let probe = self.probe_details.get(&idx).and_then(|d| d.probe.as_ref());
            self.detail_texts.insert(
                idx,
                crate::view::render_mcp_registration_detail(&self.registrations[idx], probe),
            );
        }
        self.detail_texts.get(&idx).map(String::as_str)
    }
    pub(crate) const fn select_next(&mut self) {
        if self.selected_index + 1 < self.visible.len() {
            self.selected_index += 1;
            self.reset_detail_scroll();
        }
    }
    pub(crate) const fn select_previous(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
            self.reset_detail_scroll();
        }
    }
    pub(crate) const fn select_first(&mut self) {
        if !self.visible.is_empty() && self.selected_index != 0 {
            self.selected_index = 0;
            self.reset_detail_scroll();
        }
    }
    pub(crate) const fn select_last(&mut self) {
        let last = self.visible.len().saturating_sub(1);
        if !self.visible.is_empty() && self.selected_index != last {
            self.selected_index = last;
            self.reset_detail_scroll();
        }
    }
    pub(crate) fn scroll_detail(&mut self, amt: isize) {
        self.detail_scroll = self
            .detail_scroll
            .saturating_add_signed(amt)
            .min(self.detail_max_scroll);
    }
    pub(crate) fn arm_probe(&mut self) {
        if self.probe_in_progress.is_none() && self.selected_catalog_index().is_some() {
            (self.pending_probe, self.notice) = (self.selected_catalog_index(), None);
        }
    }
    pub(crate) const fn cancel_probe(&mut self) {
        self.pending_probe = None;
    }
    pub(crate) fn begin_probe(&mut self, index: usize) -> Option<usize> {
        if self.probe_in_progress.is_some() || index >= self.registrations.len() {
            return None;
        }
        (
            self.probe_in_progress,
            self.notice,
            self.exit_after_probe,
            self.detail_layout,
        ) = (Some(index), None, false, None);
        self.probe_errors.remove(&index);
        Some(index)
    }
    pub(crate) fn begin_external_edit(&mut self) -> Option<usize> {
        self.check_writable("editing", crate::mcp::ensure_source_editable)
    }
    pub(crate) fn begin_toggle(&mut self) -> Option<usize> {
        self.check_writable("toggling", crate::mcp::ensure_source_editable)
    }
    pub(crate) fn begin_delete(&mut self) {
        if let Some(i) = self.check_writable("deleting", crate::mcp::ensure_config_deletable) {
            self.pending_delete = Some(i);
        }
    }
    pub(crate) const fn cancel_delete(&mut self) {
        self.pending_delete = None;
    }
    fn check_writable(
        &mut self,
        verb: &str,
        guard: impl FnOnce(&McpRegistration) -> Result<()>,
    ) -> Option<usize> {
        if self.probe_in_progress.is_some() {
            self.notice = Some(McpNotice {
                message: format!("wait for the active probe before {verb} configuration"),
                error: true,
            });
            return None;
        }
        let idx = self.selected_catalog_index()?;
        match guard(&self.registrations[idx]) {
            Ok(()) => {
                self.notice = None;
                Some(idx)
            }
            Err(e) => {
                self.notice = Some(McpNotice {
                    message: format!("{e:#}"),
                    error: true,
                });
                None
            }
        }
    }
    pub(crate) fn finish_source_action(
        &mut self,
        index: usize,
        action: &str,
        completed: &str,
        result: Result<Vec<McpRegistration>>,
    ) {
        let src = self.registrations.get(index).map_or_else(
            || "selected MCP source".into(),
            |r| r.source.display().to_string(),
        );
        self.notice = Some(match result {
            Ok(regs) => {
                self.replace_registrations(regs, index);
                McpNotice {
                    message: format!("{completed} {src}"),
                    error: false,
                }
            }
            Err(e) => McpNotice {
                message: format!("could not {action} config: {e:#}"),
                error: true,
            },
        });
    }
    pub(crate) fn finish_toggle(
        &mut self,
        index: usize,
        result: Result<(McpRegistration, Vec<McpRegistration>)>,
    ) {
        self.notice = Some(match result {
            Ok((u, regs)) => {
                self.replace_registrations(regs, index);
                McpNotice {
                    message: format!(
                        "{} {}",
                        if u.enabled { "enabled" } else { "disabled" },
                        u.selector
                    ),
                    error: false,
                }
            }
            Err(e) => McpNotice {
                message: format!("toggle failed: {e:#}"),
                error: true,
            },
        });
    }
    pub(crate) fn finish_delete(&mut self, index: usize, result: Result<Vec<McpRegistration>>) {
        let sel = self.registrations.get(index).map_or_else(
            || "selected MCP registration".into(),
            |r| r.selector.clone(),
        );
        self.pending_delete = None;
        self.notice = Some(match result {
            Ok(regs) => {
                self.replace_registrations(regs, index);
                McpNotice {
                    message: format!("deleted {sel}"),
                    error: false,
                }
            }
            Err(e) => McpNotice {
                message: format!("{e:#}"),
                error: true,
            },
        });
    }
    pub(crate) fn replace_registrations(
        &mut self,
        registrations: Vec<McpRegistration>,
        old_index: usize,
    ) {
        let prev_id = self
            .registrations
            .get(old_index)
            .map(|r| (r.selector.clone(), r.source.clone()));
        let prev_pos = self.selected_index;
        self.registrations = registrations;
        self.search_index = self
            .registrations
            .iter()
            .map(registration_search_text)
            .collect();
        self.probe_details.clear();
        self.probe_errors.clear();
        self.detail_texts.clear();
        self.detail_layout = None;
        self.visible.clear();
        self.selected_index = 0;
        self.recompute_filter();
        self.selected_index = prev_id
            .and_then(|(s, p)| {
                self.visible.iter().position(|&i| {
                    self.registrations[i].selector == s && self.registrations[i].source == p
                })
            })
            .unwrap_or_else(|| prev_pos.min(self.visible.len().saturating_sub(1)));
        self.reset_detail_scroll();
    }
    pub(crate) fn finish_probe(&mut self, index: usize, result: Result<McpDetail>) {
        if self.probe_in_progress == Some(index) {
            self.probe_in_progress = None;
        }
        let res = result.and_then(|d| {
            let exp = self
                .registrations
                .get(index)
                .ok_or_else(|| anyhow!("MCP probe returned an out-of-range catalog index"))?;
            if d.registration != *exp {
                anyhow::bail!(
                    "MCP probe result for `{}` did not match selected registration `{}`",
                    d.registration.selector,
                    exp.selector
                );
            }
            Ok(d)
        });
        match res {
            Ok(d) => {
                self.probe_details.insert(index, d);
                self.probe_errors.remove(&index);
            }
            Err(e) => {
                self.probe_errors.insert(index, format!("{e:#}"));
            }
        }
        self.detail_texts.remove(&index);
        self.detail_layout = None;
        if self.selected_catalog_index() == Some(index) {
            self.reset_detail_scroll();
        }
    }
    const fn reset_detail_scroll(&mut self) {
        self.detail_scroll = 0;
        self.detail_max_scroll = 0;
    }
}

fn registration_search_text(r: &McpRegistration) -> String {
    let mut s = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        r.selector,
        r.name,
        r.provider,
        r.scope,
        r.transport.as_str(),
        r.display_name.as_deref().unwrap_or_default(),
        r.description.as_deref().unwrap_or_default(),
        r.command.as_deref().unwrap_or_default(),
        r.url.as_deref().unwrap_or_default(),
        r.source.to_string_lossy()
    );
    for v in r
        .args
        .iter()
        .chain(&r.tool_policy.include)
        .chain(&r.tool_policy.exclude)
        .chain(&r.warnings)
    {
        s.push('\n');
        s.push_str(v);
    }
    s.make_ascii_lowercase();
    s
}

pub(crate) enum McpAction {
    Continue,
    Quit,
    Jump(Surface),
    Reload,
    Probe { index: usize },
    Open { index: usize },
    Edit { index: usize },
    Toggle { index: usize },
    Delete { index: usize },
}

pub(crate) fn handle_event(app: &mut McpApp, input: &Event) -> McpAction {
    match input {
        Event::Key(key) if is_key_press(key) => handle_key(app, *key),
        Event::Mouse(m) if app.pending_delete.is_none() && app.pending_probe.is_none() => {
            let list = app.focus == McpFocus::List && !app.full_screen_detail;
            match m.kind {
                MouseEventKind::ScrollDown if list => {
                    app.select_next();
                    app.select_next();
                }
                MouseEventKind::ScrollDown => app.scroll_detail(2),
                MouseEventKind::ScrollUp if list => {
                    app.select_previous();
                    app.select_previous();
                }
                MouseEventKind::ScrollUp => app.scroll_detail(-2),
                _ => {}
            }
            McpAction::Continue
        }
        _ => McpAction::Continue,
    }
}

pub(crate) fn handle_key(app: &mut McpApp, key: KeyEvent) -> McpAction {
    if app.show_help {
        app.show_help = false;
        return McpAction::Continue;
    }
    if let Some(i) = app.pending_probe {
        return match key.code {
            KeyCode::Char('y') => {
                app.cancel_probe();
                app.begin_probe(i)
                    .map_or(McpAction::Continue, |index| McpAction::Probe { index })
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                app.cancel_probe();
                McpAction::Continue
            }
            _ => McpAction::Continue,
        };
    }
    if let Some(i) = app.pending_delete {
        return match key.code {
            KeyCode::Char('y') => McpAction::Delete { index: i },
            KeyCode::Char('n') | KeyCode::Esc => {
                app.cancel_delete();
                McpAction::Continue
            }
            _ => McpAction::Continue,
        };
    }
    if app.is_searching {
        if apply_search_input(&mut app.query, &mut app.is_searching, key) {
            app.recompute_filter();
        }
        return McpAction::Continue;
    }
    let list_mode = app.focus == McpFocus::List && !app.full_screen_detail;
    match key.code {
        KeyCode::F(5) => return McpAction::Reload,
        KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return McpAction::Reload;
        }
        KeyCode::Char('q') | KeyCode::Esc if app.full_screen_detail => {
            app.full_screen_detail = false;
        }
        KeyCode::Esc if app.focus == McpFocus::Detail => app.focus = McpFocus::List,
        KeyCode::Char('q') | KeyCode::Esc => return McpAction::Quit,
        KeyCode::Char('/') => app.is_searching = true,
        KeyCode::Char('p') => app.arm_probe(),
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Char('d') => app.begin_delete(),
        KeyCode::Char(d @ '1'..='4') if is_plain_key(key) => {
            return surface_for_digit(d)
                .filter(|s| *s != Surface::Mcp)
                .map_or(McpAction::Continue, McpAction::Jump);
        }
        KeyCode::Char('o') => {
            return app
                .selected_catalog_index()
                .map_or(McpAction::Continue, |index| McpAction::Open { index });
        }
        KeyCode::Char('e') => {
            return app
                .begin_external_edit()
                .map_or(McpAction::Continue, |index| McpAction::Edit { index });
        }
        KeyCode::Char('t') => {
            return app
                .begin_toggle()
                .map_or(McpAction::Continue, |index| McpAction::Toggle { index });
        }
        KeyCode::Enter if app.selected_registration().is_some() => {
            app.full_screen_detail = !app.full_screen_detail;
            if app.full_screen_detail {
                app.focus = McpFocus::Detail;
            }
        }
        KeyCode::Tab if !app.full_screen_detail => {
            app.focus = if app.focus == McpFocus::List {
                McpFocus::Detail
            } else {
                McpFocus::List
            };
        }
        KeyCode::Right | KeyCode::Char('l') if !app.full_screen_detail => {
            app.focus = McpFocus::Detail;
        }
        KeyCode::Left | KeyCode::Char('h') if !app.full_screen_detail => app.focus = McpFocus::List,
        KeyCode::Down | KeyCode::Char('j') if list_mode => app.select_next(),
        KeyCode::Down | KeyCode::Char('j') => app.scroll_detail(1),
        KeyCode::Up | KeyCode::Char('k') if list_mode => app.select_previous(),
        KeyCode::Up | KeyCode::Char('k') => app.scroll_detail(-1),
        KeyCode::PageDown => app.scroll_detail(10),
        KeyCode::PageUp => app.scroll_detail(-10),
        KeyCode::Home if list_mode => app.select_first(),
        KeyCode::Home => app.detail_scroll = 0,
        KeyCode::End if list_mode => app.select_last(),
        KeyCode::End => app.detail_scroll = app.detail_max_scroll,
        _ => {}
    }
    McpAction::Continue
}

pub(crate) fn draw_mcp(frame: &mut Frame<'_>, app: &mut McpApp) {
    let ctx = if app.is_searching {
        vec![
            badge("Filter", UI.amber),
            sp("  Query: ", UI.muted),
            bsp(format!("{}▌", app.query), UI.amber),
            sp(
                format!(
                    "  {}/{} visible",
                    app.visible.len(),
                    app.registrations.len()
                ),
                UI.muted,
            ),
        ]
    } else if let Some(n) = &app.notice {
        vec![
            badge(
                if n.error { "Error" } else { "Done" },
                if n.error { UI.danger } else { UI.success },
            ),
            sp(
                format!("  {}", n.message),
                if n.error { UI.danger } else { UI.text_soft },
            ),
        ]
    } else {
        let info = app.probe_in_progress.map_or_else(
            || format!("{} registrations", app.registrations.len()),
            |i| {
                format!(
                    "{} {}",
                    if app.exit_after_probe {
                        "finishing probe before exit:"
                    } else {
                        "probing"
                    },
                    app.registrations
                        .get(i)
                        .map_or("registration", |r| r.selector.as_str())
                )
            },
        );
        vec![
            badge("Static", UI.cyan),
            sp(format!("  {info}"), UI.text_soft),
        ]
    };
    let areas = render_chrome(frame, 1, " MCP registrations ", "MCP", ctx);
    if app.full_screen_detail {
        render_detail(frame, areas[1], app);
    } else {
        let [la, da] = two_pane_split(areas[1], if areas[1].width >= 130 { 45 } else { 42 });
        render_list(frame, la, app);
        render_detail(frame, da, app);
    }
    frame.render_widget(
        Paragraph::new(hints_line(
            areas[2].width,
            "t:toggle|o:open|e:edit|d:delete|p:probe|/:filter|Enter:focus|?:keys|q:back",
            "p:probe|/:filter|Enter:focus|?:keys|q:back",
        ))
        .alignment(Alignment::Center),
        areas[2],
    );
    render_mcp_modals(frame, app);
}

fn render_mcp_modals(frame: &mut Frame<'_>, app: &McpApp) {
    if let Some(i) = app.pending_delete
        && let Some(r) = app.registrations.get(i)
    {
        let lines = vec![
            Line::from(bsp(
                "Permanently remove this registration from its native config?",
                UI.danger,
            )),
            Line::default(),
            Line::from(vec![sp("Target: ", UI.muted), bsp(&r.selector, UI.text)]),
            Line::from(vec![
                sp("Source: ", UI.muted),
                sp(r.source.display().to_string(), UI.text_soft),
            ]),
            Line::default(),
            key_hints("y:delete permanently|n/Esc:cancel"),
        ];
        render_modal(
            frame,
            88,
            10,
            panel_title(
                "Delete registration",
                Some("This cannot be undone".into()),
                true,
            ),
            UI.danger,
            lines,
            Alignment::Center,
        );
    }
    if let Some(i) = app.pending_probe
        && let Some(r) = app.registrations.get(i)
    {
        let target = r
            .command
            .clone()
            .or_else(|| r.url.clone())
            .unwrap_or_else(|| r.transport.as_str().into());
        let lines = vec![
            Line::from(vec![sp("Target: ", UI.muted), bsp(&r.selector, UI.text)]),
            Line::from(vec![
                sp("Source: ", UI.muted),
                sp(r.source.display().to_string(), UI.text_soft),
            ]),
            Line::from(vec![sp("Will run: ", UI.muted), sp(target, UI.text_soft)]),
            Line::default(),
            Line::from(sp(
                "Starts the server process or contacts the endpoint to read protocol metadata. Tools, resources, and prompts are never called.",
                UI.amber,
            )),
            Line::default(),
            key_hints("y:probe now|n/Esc:cancel"),
        ];
        render_modal(
            frame,
            88,
            10,
            panel_title("Live probe", Some("explicit network action".into()), true),
            UI.signal,
            lines,
            Alignment::Center,
        );
    }
    if app.show_help {
        keymap_popup(
            frame,
            "MCP",
            "↑/↓ j/k:move the list, scroll after Tab|Enter:toggle the full-screen inspector|Tab ←→ h/l:switch between list and detail|/:filter registrations|t:toggle enabled/disabled in place|o / e:open / edit config in $VISUAL/$EDITOR|d:delete a writable registration (y confirms)|p:probe: starts server or contacts endpoint|Ctrl+r / F5:reload registrations|1/2/4:switch to Sessions / Skills / Memories|?:toggle this keymap|q / Esc:back, or exit",
        );
    }
}

fn render_list(frame: &mut Frame<'_>, area: Rect, app: &McpApp) {
    let compact = area.width < 54;
    let (mut rows, mut selected_row, mut cur_prov) = (
        Vec::with_capacity(app.visible.len() * 2),
        None,
        None::<&str>,
    );
    for (vi, &ci) in app.visible.iter().enumerate() {
        let r = &app.registrations[ci];
        if cur_prov != Some(r.provider.as_str()) {
            cur_prov = Some(&r.provider);
            let cnt = app
                .visible
                .iter()
                .filter(|&&i| app.registrations[i].provider == r.provider)
                .count();
            let mut cells = vec![Cell::from(format!("{} · {cnt}", r.provider))];
            cells.resize_with(if compact { 2 } else { 4 }, || Cell::from(""));
            rows.push(Row::new(cells).style(bold(UI.text_soft).bg(UI.panel_alt)));
        }
        if vi == app.selected_index {
            selected_row = Some(rows.len());
        }
        let (st, st_col) = if !r.valid {
            ("Invalid", UI.danger)
        } else if r.enabled {
            ("Enabled", UI.success)
        } else {
            ("Disabled", UI.muted)
        };
        let st_cell = Cell::from(sp(st, st_col));
        rows.push(if compact {
            Row::new([Cell::from(format!("{}/{}", r.scope, r.name)), st_cell])
        } else {
            Row::new([
                Cell::from(r.name.clone()),
                Cell::from(r.scope.clone()),
                Cell::from(r.transport.as_str()),
                st_cell,
            ])
        });
    }
    let active = app.focus == McpFocus::List && !app.full_screen_detail;
    let (widths, hdrs): (&[Constraint], &[&str]) = if compact {
        (
            &[Constraint::Min(12), Constraint::Length(9)],
            &["Scope / name", "Status"],
        )
    } else {
        (
            &[
                Constraint::Min(16),
                Constraint::Length(9),
                Constraint::Length(16),
                Constraint::Length(9),
            ],
            &["Name", "Scope", "Transport", "Status"],
        )
    };
    render_table_pane(
        frame,
        area,
        TablePane {
            rows,
            widths,
            headers: hdrs,
            title: panel_title(
                "Registrations",
                Some(format!(
                    "{} visible · {} total",
                    app.visible.len(),
                    app.registrations.len()
                )),
                active,
            ),
            active,
            symbol: "> ",
            selected: selected_row,
        },
    );
}

fn render_detail(frame: &mut Frame<'_>, area: Rect, app: &mut McpApp) {
    let active = app.focus == McpFocus::Detail || app.full_screen_detail;
    let selected = app.selected_registration().map(|r| {
        (
            app.selected_catalog_index().expect("idx"),
            r.selector.clone(),
            app.probe_in_progress == app.selected_catalog_index(),
        )
    });
    let title = selected.as_ref().map_or_else(
        || panel_title("Details", None, active),
        |(_, sel, probing)| {
            panel_title(
                "Details",
                Some(format!(
                    "{sel}{} · {}",
                    if *probing { " · probing" } else { "" },
                    scroll_meter(app.detail_scroll, app.detail_max_scroll, 5)
                )),
                active,
            )
        },
    );
    let mut block = panel_block(title, active);
    if app.full_screen_detail {
        block = block.border_style(fg(UI.signal));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some((idx, _, probing)) = selected else {
        frame.render_widget(
            Paragraph::new("No MCP registration selected").style(fg(UI.muted).bg(UI.panel)),
            inner,
        );
        (app.detail_scroll, app.detail_max_scroll) = (0, 0);
        return;
    };
    if app
        .detail_layout
        .as_ref()
        .is_none_or(|l| l.registration_index != idx || l.width != inner.width)
    {
        let probe_err = app.selected_probe_error().map(str::to_owned);
        let mut txt = app.selected_detail_text().unwrap_or_default().to_owned();
        if probing {
            txt.push_str("\nLive metadata probe in progress (tools are never called).\n");
        }
        if let Some(e) = probe_err {
            txt.push_str("\nProbe request failed: ");
            txt.push_str(&e);
            txt.push('\n');
        }
        app.detail_layout = Some(McpDetailLayout {
            registration_index: idx,
            width: inner.width,
            lines: style_and_wrap(&txt, inner.width),
        });
    }
    let layout = app.detail_layout.as_ref().expect("detail layout");
    app.detail_max_scroll = layout.lines.len().saturating_sub(usize::from(inner.height));
    app.detail_scroll = app.detail_scroll.min(app.detail_max_scroll);
    let visible: Vec<_> = layout
        .lines
        .iter()
        .skip(app.detail_scroll)
        .take(usize::from(inner.height))
        .cloned()
        .collect();
    frame.render_widget(Paragraph::new(Text::from(visible)), inner);
}

fn style_and_wrap(content: &str, width: u16) -> Vec<Line<'static>> {
    let w = usize::from(width.max(1));
    let mut lines = Vec::new();
    for raw in content.lines() {
        let style: Style = if raw.starts_with("MCP ") {
            bold(UI.text)
        } else if raw == "Static registration metadata" || raw.starts_with("Runtime ") {
            bold(UI.signal)
        } else if raw.contains("Error:") || raw.starts_with("Probe request failed:") {
            fg(UI.danger)
        } else if raw.contains("Warning:") {
            fg(UI.amber)
        } else {
            fg(UI.text_soft)
        };
        let (mut cur, mut cw) = (String::new(), 0usize);
        for ch in raw.chars() {
            let (reps, c) = if ch == '\t' { (4, ' ') } else { (1, ch) };
            let char_w = UnicodeWidthChar::width(c).unwrap_or_default();
            for _ in 0..reps {
                if !cur.is_empty() && cw + char_w > w {
                    lines.push(Line::from(Span::styled(std::mem::take(&mut cur), style)));
                    cw = 0;
                }
                cur.push(c);
                cw += char_w;
            }
        }
        lines.push(if cur.is_empty() {
            Line::default()
        } else {
            Line::from(Span::styled(cur, style))
        });
    }
    if lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}
