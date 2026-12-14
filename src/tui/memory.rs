use std::path::{Path, PathBuf};

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Cell, Paragraph, Row, Wrap};

use super::widgets::{
    Surface, TablePane, UI, apply_search_input, bold, bsp, fg, filter_context,
    filter_matching_indices, footer_status_str, is_key_press, is_plain_key, key_hints,
    keymap_popup, panel_block, panel_title, render_chrome, render_modal, render_table_pane,
    row_style, scroll_meter, sp, surface_for_digit, two_pane_split,
};
use crate::memory::MemoryFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MemoryFocus {
    #[default]
    List,
    Preview,
}

#[derive(Default)]
pub(crate) struct MemoriesApp {
    pub(crate) files: Vec<MemoryFile>,
    pub(crate) visible: Vec<usize>,
    pub(crate) selected_index: usize,
    pub(crate) query: String,
    pub(crate) is_searching: bool,
    pub(crate) focus: MemoryFocus,
    pub(crate) preview: Option<(PathBuf, Result<String, String>)>,
    pub(crate) preview_scroll: usize,
    pub(crate) preview_max: usize,
    pub(crate) pending_delete: Option<usize>,
    pub(crate) show_help: bool,
    pub(crate) status: Option<(String, bool)>,
    haystacks: Vec<String>,
}

impl MemoriesApp {
    pub(crate) fn new(files: Vec<MemoryFile>) -> Self {
        let mut app = Self {
            haystacks: files.iter().map(memory_haystack).collect(),
            files,
            ..Self::default()
        };
        app.recompute_filter();
        app
    }
    pub(crate) fn replace_files(&mut self, files: Vec<MemoryFile>) {
        let sel = self.selected_file().map(|f| f.path.clone());
        self.haystacks = files.iter().map(memory_haystack).collect();
        self.files = files;
        self.recompute_filter();
        if let Some(i) =
            sel.and_then(|p| self.visible.iter().position(|&k| self.files[k].path == p))
        {
            self.selected_index = i;
        }
    }
    pub(crate) fn recompute_filter(&mut self) {
        self.visible = filter_matching_indices(&self.haystacks, &self.query);
        self.selected_index = self
            .selected_index
            .min(self.visible.len().saturating_sub(1));
        (self.preview, self.preview_scroll) = (None, 0);
    }
    pub(crate) fn selected_file(&self) -> Option<&MemoryFile> {
        self.visible
            .get(self.selected_index)
            .and_then(|&i| self.files.get(i))
    }
    pub(crate) const fn select_next(&mut self) {
        if self.selected_index + 1 < self.visible.len() {
            self.selected_index += 1;
        }
    }
    pub(crate) const fn select_prev(&mut self) {
        self.selected_index = self.selected_index.saturating_sub(1);
    }
    pub(crate) const fn select_first(&mut self) {
        self.selected_index = 0;
    }
    pub(crate) const fn select_last(&mut self) {
        self.selected_index = self.visible.len().saturating_sub(1);
    }
    pub(crate) fn begin_delete(&mut self) {
        if self.selected_file().is_some() {
            (self.pending_delete, self.status) = (Some(self.selected_index), None);
        }
    }
    pub(crate) fn apply_deletion(&mut self, path: &Path) {
        self.files.retain(|f| f.path != path);
        self.haystacks = self.files.iter().map(memory_haystack).collect();
        self.pending_delete = None;
        self.recompute_filter();
    }
}

fn memory_haystack(f: &MemoryFile) -> String {
    format!("{} {} {} {}", f.name, f.provider, f.scope, f.location).to_lowercase()
}

pub(crate) enum MemoryAction {
    None,
    Quit,
    Jump(Surface),
    Reload,
    Edit(PathBuf),
    Delete { path: PathBuf },
}

pub(crate) fn ensure_memory_preview(
    app: &mut MemoriesApp,
    read: &mut impl FnMut(&Path) -> Result<String>,
) {
    let cur = app.selected_file().map(|f| f.path.clone());
    if app.preview.as_ref().map(|(p, _)| p) != cur.as_ref() {
        app.preview = cur.map(|p| (p.clone(), read(&p).map_err(|e| format!("{e:#}"))));
        app.preview_scroll = 0;
    }
}

pub(crate) fn handle_memory_input(app: &mut MemoriesApp, input: &Event) -> MemoryAction {
    match input {
        Event::Mouse(m) => {
            match m.kind {
                MouseEventKind::ScrollDown if app.focus == MemoryFocus::List => app.select_next(),
                MouseEventKind::ScrollDown => {
                    app.preview_scroll = app.preview_scroll.saturating_add(2);
                }
                MouseEventKind::ScrollUp if app.focus == MemoryFocus::List => app.select_prev(),
                MouseEventKind::ScrollUp => {
                    app.preview_scroll = app.preview_scroll.saturating_sub(2);
                }
                _ => {}
            }
            MemoryAction::None
        }
        Event::Key(key) if is_key_press(key) => handle_memory_key(app, *key),
        _ => MemoryAction::None,
    }
}

pub(crate) fn handle_memory_key(app: &mut MemoriesApp, key: KeyEvent) -> MemoryAction {
    if app.show_help {
        app.show_help = false;
        return MemoryAction::None;
    }
    if let Some(del_idx) = app.pending_delete {
        match key.code {
            KeyCode::Char('y') => {
                app.pending_delete = None;
                if let Some(f) = app.visible.get(del_idx).and_then(|&i| app.files.get(i)) {
                    return MemoryAction::Delete {
                        path: f.path.clone(),
                    };
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => app.pending_delete = None,
            _ => {}
        }
        return MemoryAction::None;
    }
    if app.is_searching {
        if apply_search_input(&mut app.query, &mut app.is_searching, key) {
            app.recompute_filter();
        }
        return MemoryAction::None;
    }
    app.status = None;
    match key.code {
        KeyCode::F(5) => return MemoryAction::Reload,
        KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return MemoryAction::Reload;
        }
        KeyCode::Esc if app.focus == MemoryFocus::Preview => app.focus = MemoryFocus::List,
        KeyCode::Char('q') | KeyCode::Esc => return MemoryAction::Quit,
        KeyCode::Up | KeyCode::Char('k') if app.focus == MemoryFocus::List => app.select_prev(),
        KeyCode::Up | KeyCode::Char('k') => {
            app.preview_scroll = app.preview_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') if app.focus == MemoryFocus::List => app.select_next(),
        KeyCode::Down | KeyCode::Char('j') => {
            app.preview_scroll = app.preview_scroll.saturating_add(1);
        }
        KeyCode::Home => app.select_first(),
        KeyCode::End => app.select_last(),
        KeyCode::PageUp => app.preview_scroll = app.preview_scroll.saturating_sub(10),
        KeyCode::PageDown => app.preview_scroll = app.preview_scroll.saturating_add(10),
        KeyCode::Tab | KeyCode::Char('l') => {
            app.focus = if app.focus == MemoryFocus::List {
                MemoryFocus::Preview
            } else {
                MemoryFocus::List
            }
        }
        KeyCode::Char('h') => app.focus = MemoryFocus::List,
        KeyCode::Char('/') => app.is_searching = true,
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Char('d') => app.begin_delete(),
        KeyCode::Char('o') => {
            if let Some(f) = app.selected_file() {
                return MemoryAction::Edit(f.path.clone());
            }
        }
        KeyCode::Char(d @ '1'..='4') if is_plain_key(key) => {
            if let Some(s) = surface_for_digit(d).filter(|s| *s != Surface::Memories) {
                return MemoryAction::Jump(s);
            }
        }
        _ => {}
    }
    MemoryAction::None
}

pub(crate) fn draw_memories(frame: &mut Frame<'_>, app: &mut MemoriesApp) {
    let ctx = filter_context(
        app.is_searching,
        &app.query,
        app.visible.len(),
        app.files.len(),
        "memory files",
    );
    let areas = render_chrome(frame, 1, " Memories ", "Memories", ctx);
    let [list_area, prev_area] = two_pane_split(areas[1], 40);
    render_list(frame, list_area, app);
    render_preview(frame, prev_area, app);
    footer_status_str(
        frame,
        areas[2],
        app.status.as_ref().map(|(m, e)| (m.as_str(), *e)),
        "/:filter|o:edit|d:delete|Tab:pane|?:keys|q:quit",
        "/:filter|o:edit|d:delete|?:keys|q:quit",
        false,
    );
    if let Some(del_idx) = app.pending_delete
        && let Some(f) = app.visible.get(del_idx).and_then(|&i| app.files.get(i))
    {
        let lines = vec![
            Line::from(vec![
                sp("File:   ", UI.muted),
                bsp(format!("{}:{}", f.provider, f.scope), UI.text),
            ]),
            Line::from(vec![sp("Name:   ", UI.muted), sp(&f.name, UI.text)]),
            Line::from(vec![
                sp("Path:   ", UI.muted),
                sp(f.path.display().to_string(), UI.text_soft),
            ]),
            Line::default(),
            key_hints("y:delete permanently|n/Esc:cancel"),
        ];
        render_modal(
            frame,
            84,
            9,
            panel_title(
                "Delete memory file",
                Some("this cannot be undone".into()),
                true,
            ),
            UI.danger,
            lines,
            Alignment::Left,
        );
    }
    if app.show_help {
        keymap_popup(
            frame,
            "Memories",
            "↑/↓ j/k:move through files or scroll the preview|Tab / l:switch between list and preview|/:filter by name, provider, scope, location|o:edit the selected file in $VISUAL/$EDITOR|d:delete the selected file (y confirms)|Ctrl+r / F5:reload memories|1/2/3:switch to Sessions / Skills / MCP|?:toggle this keymap|q / Esc:quit",
        );
    }
}

fn render_list(frame: &mut Frame<'_>, area: Rect, app: &MemoriesApp) {
    let rows: Vec<Row> = app
        .visible
        .iter()
        .enumerate()
        .map(|(vi, &ci)| {
            let (f, sel) = (&app.files[ci], vi == app.selected_index);
            Row::new([
                Cell::from(Span::styled(
                    f.name.clone(),
                    if sel { bold(UI.text) } else { fg(UI.text_soft) },
                )),
                Cell::from(f.provider.clone()),
                Cell::from(f.scope.clone()),
                Cell::from(crate::view::format_bytes(f.size_bytes)),
            ])
            .style(row_style(sel))
        })
        .collect();
    let active = app.focus == MemoryFocus::List;
    render_table_pane(
        frame,
        area,
        TablePane {
            rows,
            widths: &[
                Constraint::Min(20),
                Constraint::Length(10),
                Constraint::Length(9),
                Constraint::Length(10),
            ],
            headers: &["Name", "Provider", "Scope", "Size"],
            title: panel_title(
                "Memory files",
                Some(format!(
                    "{} visible · {} total",
                    app.visible.len(),
                    app.files.len()
                )),
                active,
            ),
            active,
            symbol: "> ",
            selected: (!app.visible.is_empty()).then_some(app.selected_index),
        },
    );
}

fn render_preview(frame: &mut Frame<'_>, area: Rect, app: &mut MemoriesApp) {
    let active = app.focus == MemoryFocus::Preview;
    let block = panel_block(
        panel_title(
            "Preview",
            Some(scroll_meter(app.preview_scroll, app.preview_max, 5)),
            active,
        ),
        active,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some((_, content)) = app.preview.as_ref() else {
        frame.render_widget(Paragraph::new("No memory file selected"), inner);
        app.preview_max = 0;
        return;
    };
    let text = match content {
        Ok(s) => Text::from(s.clone()),
        Err(e) => Text::from(sp(e.clone(), UI.danger)),
    };
    let p = Paragraph::new(text).wrap(Wrap { trim: false });
    app.preview_max = p
        .line_count(inner.width.max(1))
        .saturating_sub(usize::from(inner.height));
    app.preview_scroll = app.preview_scroll.min(app.preview_max);
    frame.render_widget(
        p.scroll((u16::try_from(app.preview_scroll).unwrap_or(u16::MAX), 0)),
        inner,
    );
}
