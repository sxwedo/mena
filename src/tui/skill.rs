use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Cell, Paragraph, Row, Wrap};

use super::widgets::{
    Surface, TablePane, UI, apply_search_input, bold, bsp, fg, filter_context, footer_status_str,
    is_key_press, is_plain_key, keymap_popup, panel_block, panel_title, render_chrome,
    render_table_pane, row_style, scroll_meter, sp, surface_for_digit, two_pane_split,
};
use crate::skill::{AgentSkill, SkillChildItem, SkillDetail, SkillEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillFocus {
    #[default]
    List,
    Detail,
}

#[derive(Debug, Clone)]
pub(crate) enum SkillRow {
    Skill {
        skill_idx: usize,
        has_children: bool,
        expanded: bool,
    },
    Item {
        skill_idx: usize,
        full_path: PathBuf,
        name: String,
        is_dir: bool,
        expanded: bool,
        depth: usize,
        is_last: bool,
    },
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct SkillsApp {
    pub(crate) skills: Vec<AgentSkill>,
    pub(crate) expanded_dirs: HashSet<PathBuf>,
    pub(crate) visible_rows: Vec<SkillRow>,
    directory_children: HashMap<PathBuf, Vec<SkillChildItem>>,
    pub(crate) selected_index: usize,
    pub(crate) search_query: String,
    pub(crate) is_searching: bool,
    pub(crate) current_detail: Option<SkillDetail>,
    pub(crate) preview_error: Option<String>,
    pub(crate) preview_path: Option<PathBuf>,
    pub(crate) preview_scroll: u16,
    pub(crate) full_screen_preview: bool,
    pub(crate) focus: SkillFocus,
    pub(crate) show_symlinks: bool,
    pub(crate) show_help: bool,
    pub(crate) status: Option<String>,
    haystacks: Vec<String>,
}

impl SkillsApp {
    pub(crate) fn new(skills: Vec<AgentSkill>) -> Self {
        let directory_children = skills
            .iter()
            .filter(|s| !s.children.is_empty())
            .filter_map(|s| {
                s.path
                    .parent()
                    .map(|d| (d.to_path_buf(), s.children.clone()))
            })
            .collect();
        let haystacks = skills.iter().map(skill_haystack).collect();
        let mut app = Self {
            skills,
            directory_children,
            haystacks,
            ..Self::default()
        };
        app.rebuild_rows();
        app
    }
    pub(crate) fn refresh_catalog(&mut self, skills: Vec<AgentSkill>) {
        let selected = self.selected_preview_path();
        for s in &skills {
            if let Some(d) = s.path.parent() {
                self.directory_children
                    .insert(d.to_path_buf(), s.children.clone());
            }
        }
        self.haystacks = skills.iter().map(skill_haystack).collect();
        self.skills = skills;
        self.rebuild_rows();
        if let Some(idx) = selected.and_then(|p| {
            self.visible_rows.iter().position(|r| match r {
                SkillRow::Skill { skill_idx, .. } => self.skills[*skill_idx].path == p,
                SkillRow::Item { full_path, .. } => *full_path == p,
            })
        }) {
            self.selected_index = idx;
        }
    }
    pub(crate) fn rebuild_rows(&mut self) {
        let terms: Vec<String> = self
            .search_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.visible_rows.clear();
        for (skill_idx, skill) in self.skills.iter().enumerate() {
            if (!self.show_symlinks && skill.is_symlink)
                || !terms.iter().all(|t| self.haystacks[skill_idx].contains(t))
            {
                continue;
            }
            let dir = skill.path.parent().map(PathBuf::from);
            let has_children = dir
                .as_ref()
                .and_then(|d| self.directory_children.get(d))
                .is_some_and(|c| !c.is_empty());
            let expanded = dir.as_ref().is_some_and(|d| self.expanded_dirs.contains(d));
            self.visible_rows.push(SkillRow::Skill {
                skill_idx,
                has_children,
                expanded,
            });
            if expanded
                && let Some(d) = dir
                && let Some(children) = self.directory_children.get(&d)
            {
                walk_children(
                    &mut self.visible_rows,
                    &self.expanded_dirs,
                    &self.directory_children,
                    skill_idx,
                    children,
                    1,
                );
            }
        }
        if self.selected_index >= self.visible_rows.len() {
            self.selected_index = self.visible_rows.len().saturating_sub(1);
        }
        (
            self.preview_scroll,
            self.current_detail,
            self.preview_error,
            self.preview_path,
        ) = (0, None, None, None);
    }
    pub(crate) fn cache_children(&mut self, dir: PathBuf, children: Vec<SkillChildItem>) {
        self.directory_children.insert(dir, children);
    }
    pub(crate) fn selected_preview_path(&self) -> Option<PathBuf> {
        match self.visible_rows.get(self.selected_index)? {
            SkillRow::Skill { skill_idx, .. } => Some(self.skills[*skill_idx].path.clone()),
            SkillRow::Item { full_path, .. } => Some(full_path.clone()),
        }
    }
    pub(crate) fn selected_open_path(&self) -> Option<PathBuf> {
        let p = self.selected_preview_path()?;
        Some(if p.is_dir() {
            p
        } else {
            p.parent().map_or_else(|| p.clone(), Path::to_path_buf)
        })
    }
    pub(crate) fn toggle_expand(&mut self) {
        let dir = match self.visible_rows.get(self.selected_index) {
            Some(SkillRow::Skill {
                skill_idx,
                has_children: true,
                ..
            }) => self.skills[*skill_idx].path.parent().map(PathBuf::from),
            Some(SkillRow::Item {
                full_path,
                is_dir: true,
                ..
            }) => Some(full_path.clone()),
            _ => None,
        };
        if let Some(d) = dir {
            if !self.expanded_dirs.remove(&d) {
                self.expanded_dirs.insert(d);
            }
            self.rebuild_rows();
        }
    }
    pub(crate) fn collapse_current(&mut self) {
        let Some(row) = self.visible_rows.get(self.selected_index).cloned() else {
            return;
        };
        let path_idx = match row {
            SkillRow::Skill {
                skill_idx,
                expanded: true,
                ..
            } => self.skills[skill_idx]
                .path
                .parent()
                .map(|p| (self.selected_index, p.to_path_buf())),
            SkillRow::Item {
                full_path,
                is_dir: true,
                expanded: true,
                ..
            } => Some((self.selected_index, full_path)),
            SkillRow::Item {
                skill_idx, depth, ..
            } => {
                let target = depth.saturating_sub(1);
                self.visible_rows
                    .iter()
                    .enumerate()
                    .find_map(|(i, r)| match r {
                        SkillRow::Skill {
                            skill_idx: si,
                            expanded: true,
                            ..
                        } if *si == skill_idx && target == 0 => {
                            Some((i, self.skills[skill_idx].path.parent()?.to_path_buf()))
                        }
                        SkillRow::Item {
                            skill_idx: si,
                            full_path,
                            depth: d,
                            expanded: true,
                            ..
                        } if *si == skill_idx && *d == target => Some((i, full_path.clone())),
                        _ => None,
                    })
            }
            SkillRow::Skill { .. } => None,
        };
        if let Some((idx, path)) = path_idx {
            self.expanded_dirs.remove(&path);
            self.rebuild_rows();
            if idx < self.visible_rows.len() {
                self.selected_index = idx;
            }
        }
    }
    pub(crate) const fn select_next(&mut self) {
        if self.selected_index + 1 < self.visible_rows.len() {
            self.selected_index += 1;
        }
    }
    pub(crate) const fn select_prev(&mut self) {
        self.selected_index = self.selected_index.saturating_sub(1);
    }
}

fn skill_haystack(s: &AgentSkill) -> String {
    format!(
        "{} {} {} {} {} {}",
        s.name,
        s.provider,
        s.scope,
        s.location,
        s.triggers.join(" "),
        s.description.as_deref().unwrap_or_default()
    )
    .to_lowercase()
}

fn walk_children(
    rows: &mut Vec<SkillRow>,
    expanded: &HashSet<PathBuf>,
    map: &HashMap<PathBuf, Vec<SkillChildItem>>,
    skill_idx: usize,
    children: &[SkillChildItem],
    depth: usize,
) {
    for (i, ch) in children.iter().enumerate() {
        let exp = ch.is_dir && expanded.contains(&ch.path);
        rows.push(SkillRow::Item {
            skill_idx,
            full_path: ch.path.clone(),
            name: ch.name.clone(),
            is_dir: ch.is_dir,
            expanded: exp,
            depth,
            is_last: i + 1 == children.len(),
        });
        if exp && let Some(sub) = map.get(&ch.path) {
            walk_children(rows, expanded, map, skill_idx, sub, depth + 1);
        }
    }
}

pub(crate) enum SkillAction {
    None,
    Quit,
    Jump(Surface),
    Reload,
    Open(PathBuf),
}

pub(crate) fn ensure_skill_preview(
    app: &mut SkillsApp,
    load_entry: &mut impl FnMut(&AgentSkill, &Path) -> Result<SkillEntry>,
) {
    let cur = app.selected_preview_path();
    if app.preview_path != cur {
        app.preview_path.clone_from(&cur);
        (app.current_detail, app.preview_error, app.preview_scroll) = (None, None, 0);
    }
    if app.current_detail.is_none()
        && app.preview_error.is_none()
        && let Some(p) = cur.as_deref()
        && let Some(idx) = app.visible_rows.get(app.selected_index).map(|r| match r {
            SkillRow::Skill { skill_idx, .. } | SkillRow::Item { skill_idx, .. } => *skill_idx,
        })
    {
        match load_entry(&app.skills[idx].clone(), p) {
            Ok(entry) => {
                app.cache_children(p.to_path_buf(), entry.children);
                app.current_detail = Some(entry.detail);
            }
            Err(e) => app.preview_error = Some(format!("{e:#}")),
        }
    }
}

pub(crate) fn handle_skill_input(app: &mut SkillsApp, input: &Event) -> SkillAction {
    match input {
        Event::Mouse(m) => {
            let list = app.focus == SkillFocus::List && !app.full_screen_preview;
            match m.kind {
                MouseEventKind::ScrollDown if list => app.select_next(),
                MouseEventKind::ScrollDown => {
                    app.preview_scroll = app.preview_scroll.saturating_add(2);
                }
                MouseEventKind::ScrollUp if list => app.select_prev(),
                MouseEventKind::ScrollUp => {
                    app.preview_scroll = app.preview_scroll.saturating_sub(2);
                }
                _ => {}
            }
            SkillAction::None
        }
        Event::Key(key) if is_key_press(key) => handle_skill_key(app, *key),
        _ => SkillAction::None,
    }
}

fn handle_skill_key(app: &mut SkillsApp, key: KeyEvent) -> SkillAction {
    app.status = None;
    if app.show_help {
        app.show_help = false;
        return SkillAction::None;
    }
    if app.is_searching {
        if apply_search_input(&mut app.search_query, &mut app.is_searching, key) {
            app.rebuild_rows();
        }
        return SkillAction::None;
    }
    let list_mode = app.focus == SkillFocus::List && !app.full_screen_preview;
    match key.code {
        KeyCode::F(5) => return SkillAction::Reload,
        KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return SkillAction::Reload;
        }
        KeyCode::Char('q') | KeyCode::Esc if app.full_screen_preview => {
            app.full_screen_preview = false;
        }
        KeyCode::Esc if app.focus == SkillFocus::Detail => app.focus = SkillFocus::List,
        KeyCode::Char('q') | KeyCode::Esc => return SkillAction::Quit,
        KeyCode::Char('s') => {
            app.show_symlinks = !app.show_symlinks;
            app.rebuild_rows();
        }
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Char('/') => app.is_searching = true,
        KeyCode::Char(d @ '1'..='4') if is_plain_key(key) => {
            if let Some(s) = surface_for_digit(d).filter(|s| *s != Surface::Skills) {
                return SkillAction::Jump(s);
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right if list_mode => app.toggle_expand(),
        KeyCode::Enter => app.full_screen_preview = !app.full_screen_preview,
        KeyCode::Tab | KeyCode::Char('l') if !app.full_screen_preview => {
            app.focus = if app.focus == SkillFocus::List {
                SkillFocus::Detail
            } else {
                SkillFocus::List
            };
        }
        KeyCode::Right if !app.full_screen_preview => app.focus = SkillFocus::List,
        KeyCode::Left | KeyCode::Char('h') if list_mode => app.collapse_current(),
        KeyCode::Left | KeyCode::Char('h') if !app.full_screen_preview => {
            app.focus = SkillFocus::List;
        }
        KeyCode::Down | KeyCode::Char('j') if list_mode => app.select_next(),
        KeyCode::Down | KeyCode::Char('j') => {
            app.preview_scroll = app.preview_scroll.saturating_add(1);
        }
        KeyCode::Up | KeyCode::Char('k') if list_mode => app.select_prev(),
        KeyCode::Up | KeyCode::Char('k') => {
            app.preview_scroll = app.preview_scroll.saturating_sub(1);
        }
        KeyCode::PageDown => app.preview_scroll = app.preview_scroll.saturating_add(10),
        KeyCode::PageUp => app.preview_scroll = app.preview_scroll.saturating_sub(10),
        KeyCode::Char('o') => {
            if let Some(p) = app.selected_open_path() {
                return SkillAction::Open(p);
            }
        }
        _ => {}
    }
    SkillAction::None
}

pub(crate) fn draw_skills(frame: &mut Frame<'_>, app: &SkillsApp) {
    let count = app
        .visible_rows
        .iter()
        .filter(|r| matches!(r, SkillRow::Skill { .. }))
        .count();
    let chunks = render_chrome(
        frame,
        1,
        " Skills ",
        "Skills",
        filter_context(
            app.is_searching,
            &app.search_query,
            count,
            app.skills.len(),
            "skills loaded",
        ),
    );
    if app.full_screen_preview {
        render_preview(frame, chunks[1], app);
    } else {
        let [la, pa] = two_pane_split(chunks[1], 40);
        render_list(frame, la, app);
        render_preview(frame, pa, app);
    }
    let sym = if app.show_symlinks {
        "links:on"
    } else {
        "links:off"
    };
    footer_status_str(
        frame,
        chunks[2],
        app.status.as_deref().map(|s| (s, true)),
        &format!(
            "Space/→:expand|←:collapse|Tab:pane|↑/↓:move|s:{sym}|/:filter|o:open|?:keys|q:quit"
        ),
        "Tab:pane|/:filter|o:open|?:keys|q:quit",
        false,
    );
    if app.show_help {
        keymap_popup(
            frame,
            "Skills",
            "↑/↓ j/k:move through the tree|Space/→/Enter:expand or collapse a directory|← / h:collapse the nearest ancestor|Tab / l:switch between tree and preview|PgUp/PgDn:scroll the preview|/:filter by name, provider, scope, trigger|s:show or hide symlinked skills|o:open the selected file's directory|Ctrl+r / F5:reload skills|1/3/4:switch to Sessions / MCP / Memories|?:toggle this keymap|q / Esc:close the preview or quit",
        );
    }
}

fn skill_row_widget(app: &SkillsApp, row: &SkillRow, sel: bool) -> Row<'static> {
    let rs = row_style(sel);
    match row {
        SkillRow::Skill {
            skill_idx,
            has_children,
            expanded,
        } => {
            let s = &app.skills[*skill_idx];
            let exp = if *has_children {
                if *expanded { "▾ " } else { "▸ " }
            } else {
                "  "
            };
            let name = format!(
                "{}{}{}{}",
                if sel { "> " } else { "  " },
                exp,
                if s.is_symlink { "@ " } else { "◆ " },
                s.name
            );
            let raw = s
                .description
                .as_deref()
                .unwrap_or("-")
                .lines()
                .next()
                .unwrap_or("-")
                .trim();
            let desc = if raw.chars().count() > 36 {
                format!("{}...", raw.chars().take(33).collect::<String>())
            } else {
                raw.to_owned()
            };
            let (t_str, t_col) = if s.is_symlink {
                ("link", UI.amber)
            } else if *has_children {
                ("dir", UI.cyan)
            } else {
                ("md", UI.muted)
            };
            Row::new([
                Cell::from(Span::styled(
                    name,
                    if sel { bold(UI.text) } else { fg(UI.text_soft) },
                )),
                Cell::from(sp(desc, if sel { UI.text_soft } else { UI.muted })),
                Cell::from(sp(format!("[{t_str}]"), t_col)),
            ])
            .style(rs)
        }
        SkillRow::Item {
            name,
            full_path,
            is_dir,
            expanded,
            depth,
            is_last,
            ..
        } => {
            let prefix = format!(
                "{}{}{}{}",
                "  ".repeat(depth.saturating_sub(1)),
                if *is_last { "└─ " } else { "├─ " },
                if *is_dir {
                    if *expanded { "▾ " } else { "▸ " }
                } else {
                    ""
                },
                if *is_dir { "▣ " } else { "· " }
            );
            let ext = if *is_dir {
                "dir"
            } else {
                full_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("file")
            };
            let col = if *is_dir { UI.cyan } else { UI.muted };
            Row::new([
                Cell::from(Span::styled(
                    format!("{prefix}{name}"),
                    if sel { bold(UI.text) } else { fg(col) },
                )),
                Cell::from(""),
                Cell::from(sp(format!("[{ext}]"), col)),
            ])
            .style(rs)
        }
    }
}

fn render_list(frame: &mut Frame<'_>, area: Rect, app: &SkillsApp) {
    let rows: Vec<Row> = app
        .visible_rows
        .iter()
        .enumerate()
        .map(|(i, row)| skill_row_widget(app, row, i == app.selected_index))
        .collect();
    let active = app.focus == SkillFocus::List && !app.full_screen_preview;
    render_table_pane(
        frame,
        area,
        TablePane {
            rows,
            widths: &[
                Constraint::Min(22),
                Constraint::Min(28),
                Constraint::Length(8),
            ],
            headers: &["Name", "Description", "Type"],
            title: panel_title(
                "Skills",
                Some(format!("{} items", app.visible_rows.len())),
                active,
            ),
            active,
            symbol: "",
            selected: (!app.visible_rows.is_empty()).then_some(app.selected_index),
        },
    );
}

fn render_preview(frame: &mut Frame<'_>, area: Rect, app: &SkillsApp) {
    let active = app.focus == SkillFocus::Detail || app.full_screen_preview;
    let Some(detail) = &app.current_detail else {
        let block = panel_block(panel_title("Preview", None, active), active);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(app.preview_error.as_deref().unwrap_or("No skill selected"))
                .style(fg(UI.muted).bg(UI.panel)),
            inner,
        );
        return;
    };
    let s = &detail.skill;
    let suffix = if app.full_screen_preview {
        " · Full screen"
    } else {
        ""
    };
    let mut block = panel_block(
        panel_title("Preview", Some(format!("{}{suffix}", s.name)), active),
        active,
    );
    if app.full_screen_preview {
        block = block.border_style(fg(UI.signal));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let sep = "─".repeat(usize::from(inner.width));
    let mut lines = vec![
        Line::from(vec![sp("Name:        ", UI.muted), bsp(&s.name, UI.text)]),
        Line::from(vec![
            sp("Provider:    ", UI.muted),
            sp(&s.provider, UI.text_soft),
            sp("   Scope: ", UI.muted),
            sp(&s.scope, UI.cyan),
            sp("   Type: ", UI.muted),
            sp(
                if s.is_symlink { "symlink" } else { "file" },
                if s.is_symlink { UI.amber } else { UI.text_soft },
            ),
            sp("   Status: ", UI.muted),
            sp(
                if s.valid { "Valid" } else { "Invalid" },
                if s.valid { UI.success } else { UI.danger },
            ),
        ]),
        Line::from(vec![
            sp("Location:    ", UI.muted),
            sp(&s.location, UI.cyan),
        ]),
        Line::from(vec![
            sp("Path:        ", UI.muted),
            sp(s.path.display().to_string(), UI.text_soft),
        ]),
    ];
    if !s.triggers.is_empty() {
        lines.push(Line::from(vec![
            sp("Triggers:    ", UI.muted),
            sp(s.triggers.join(", "), UI.cyan),
        ]));
    }
    if let Some(d) = &s.description {
        lines.push(Line::from(vec![
            sp("Summary:     ", UI.muted),
            sp(d, UI.text_soft),
        ]));
    }
    lines.push(Line::from(sp(&sep, UI.grid)));
    render_markdown_lines(&detail.content, &sep, &mut lines);
    let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let max_s = total.saturating_sub(inner.height);
    let scroll = app.preview_scroll.min(max_s);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .scroll((scroll, 0))
            .wrap(Wrap { trim: false }),
        inner,
    );
    if inner.width > 35 && inner.height > 2 {
        let info = format!(
            " {} · line {}/{} ",
            scroll_meter(usize::from(scroll), usize::from(max_s), 5),
            scroll + 1,
            total
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(info, fg(UI.muted).bg(UI.panel)))),
            Rect::new(inner.x + inner.width.saturating_sub(32), inner.y, 30, 1),
        );
    }
}

fn render_markdown_lines(content: &str, sep: &str, lines: &mut Vec<Line<'static>>) {
    let mut in_code = false;
    for cl in content.lines() {
        if cl.trim_start().starts_with("```") {
            in_code = !in_code;
            lines.push(Line::from(sp(cl, UI.muted)));
        } else if in_code {
            lines.push(Line::from(vec![
                sp("│ ", UI.cyan),
                Span::styled(cl.to_owned(), fg(UI.text).bg(UI.panel_alt)),
            ]));
        } else if let Some(r) = cl.strip_prefix("# ").or_else(|| cl.strip_prefix("## ")) {
            lines.push(Line::from(vec![sp("│ ", UI.signal), bsp(r, UI.text)]));
        } else if let Some(r) = cl.strip_prefix("### ") {
            lines.push(Line::from(vec![sp("▌ ", UI.cyan), bsp(r, UI.cyan)]));
        } else if cl.starts_with("---") {
            lines.push(Line::from(sp(sep, UI.grid)));
        } else if let Some(r) = cl.strip_prefix("- ").or_else(|| cl.strip_prefix("* ")) {
            let mut v = vec![sp("  + ", UI.signal)];
            v.extend(parse_inline(r));
            lines.push(Line::from(v));
        } else {
            lines.push(Line::from(parse_inline(cl)));
        }
    }
}

fn parse_inline(mut cur: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    while !cur.is_empty() {
        if let Some(s) = cur.find('`')
            && let Some(e) = cur[s + 1..].find('`')
        {
            if s > 0 {
                spans.push(Span::raw(cur[..s].to_owned()));
            }
            spans.push(Span::styled(
                format!(" {} ", &cur[s + 1..s + 1 + e]),
                fg(UI.cyan).bg(UI.panel_alt),
            ));
            cur = &cur[s + 2 + e..];
        } else if let Some(s) = cur.find("**")
            && let Some(e) = cur[s + 2..].find("**")
        {
            if s > 0 {
                spans.push(Span::raw(cur[..s].to_owned()));
            }
            spans.push(bsp(&cur[s + 2..s + 2 + e], UI.text));
            cur = &cur[s + 4 + e..];
        } else {
            spans.push(Span::raw(cur.to_owned()));
            break;
        }
    }
    spans
}
