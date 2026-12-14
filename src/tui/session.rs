use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};
use unicode_width::UnicodeWidthStr;

use super::widgets::{
    SessionDetailTheme, Surface, UI, badge, bold, bsp, centered_rect, fg, hints_line, hints_themed,
    is_key_press, is_plain_key, keymap_popup, panel_block, panel_title, parse_pairs, render_chrome,
    render_modal, scroll_meter, selection_style, sp, surface_for_digit, table_header_style,
    themed_key_hints, thinking_orb_spans,
};
use crate::session::{
    AgentSession, BackgroundSearch, DeletionSummary, DetailScope, SearchEvent, SessionDetail,
    SessionMessage, SessionMessageKind, SessionProtection,
};
use crate::view::{
    TOOL_TOKEN_ACCOUNTING_NOTE, format_age, format_cost, format_message_header,
    format_metric_error, format_model_usage_summary, format_response_summary,
    format_token_breakdown, format_tool_summary, format_unix_timestamp, now_unix_secs,
    project_label as view_project_label,
};

pub(crate) type DeleteCallback<'a> = &'a mut dyn FnMut(&AgentSession) -> Result<DeletionSummary>;
pub(crate) type DetailCallback<'a> = &'a mut dyn FnMut(&AgentSession) -> Result<SessionDetail>;
pub(crate) type ExportCallback<'a> =
    &'a mut dyn FnMut(&SessionDetail, DetailScope) -> Result<PathBuf>;
pub(crate) type CopyCallback<'a> = &'a mut dyn FnMut(&SessionDetail, DetailScope) -> Result<()>;
pub(crate) type RenameCallback<'a> =
    &'a mut dyn FnMut(&AgentSession, &str) -> Result<Option<String>>;

#[derive(Default)]
pub(crate) struct SessionBrowserCallbacks<'a> {
    pub(crate) load_detail: Option<DetailCallback<'a>>,
    pub(crate) export: Option<ExportCallback<'a>>,
    pub(crate) copy: Option<CopyCallback<'a>>,
    pub(crate) delete: Option<DeleteCallback<'a>>,
    pub(crate) rename: Option<RenameCallback<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BrowserMode {
    #[default]
    Browse,
    Search,
    Rename,
    Detail,
    DetailSearch,
    ConfirmDelete,
    ConfirmFork,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DetailSearchState {
    pub(crate) query: String,
    pub(crate) match_lines: Vec<usize>,
    pub(crate) cursor: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Grouping {
    #[default]
    Flat,
    Project,
}

impl Grouping {
    const fn cycle(self) -> Self {
        match self {
            Self::Flat => Self::Project,
            Self::Project => Self::Flat,
        }
    }
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Project => "by project",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DisplayRow {
    GroupHeader {
        project: String,
        count: usize,
        collapsed: bool,
    },
    Session {
        session_index: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailAction {
    Continue,
    Resume,
    ContinueWith,
    Rename,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SessionBrowserResult {
    Resume(AgentSession),
    ContinueWith(AgentSession),
    Fork {
        detail: SessionDetail,
        message: usize,
        native: bool,
    },
    Jump(Surface),
    Reload,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BrowseOutcome {
    Continue,
    Quit,
    Action(Box<SessionBrowserResult>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SearchScope {
    #[default]
    Filter,
    Transcripts,
}

#[derive(Debug)]
pub(crate) struct InProgressSearch {
    pub(crate) query: String,
    pub(crate) hits: BTreeSet<usize>,
    pub(crate) snippets: BTreeMap<String, String>,
    pub(crate) errors: u32,
    pub(crate) cursor: usize,
    pub(crate) started: Instant,
}

pub(crate) struct StatusMessage {
    pub(crate) text: String,
    pub(crate) style: Style,
    pub(crate) is_error: bool,
}
impl StatusMessage {
    pub(crate) const fn success(text: String) -> Self {
        Self {
            text,
            style: fg(UI.success),
            is_error: false,
        }
    }
    pub(crate) const fn error(text: String) -> Self {
        Self {
            text,
            style: fg(UI.danger),
            is_error: true,
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionsApp {
    pub(crate) sessions: Vec<AgentSession>,
    pub(crate) filtered: Vec<usize>,
    pub(crate) active_targets: BTreeSet<String>,
    pub(crate) protected_targets: BTreeSet<String>,
    pub(crate) table_state: TableState,
    pub(crate) query: String,
    pub(crate) search_scope: SearchScope,
    pub(crate) show_help: bool,
    pub(crate) mode: BrowserMode,
    pub(crate) detail_theme: SessionDetailTheme,
    pub(crate) detail: Option<SessionDetail>,
    pub(crate) detail_scroll: usize,
    pub(crate) selected_message: Option<usize>,
    pub(crate) native_fork: bool,
    pub(crate) detail_max_scroll: usize,
    pub(crate) detail_primary_offsets: Vec<usize>,
    pub(crate) detail_layout: Option<DetailLayoutCache>,
    pub(crate) detail_status: Option<StatusMessage>,
    pub(crate) status: Option<StatusMessage>,
    pub(crate) message_search: Option<BTreeSet<usize>>,
    pub(crate) search_in_progress: Option<InProgressSearch>,
    pub(crate) search_snippets: BTreeMap<String, String>,
    pub(crate) since_days: u64,
    pub(crate) include_subagents: bool,
    pub(crate) limit: Option<usize>,
    listed_at: u64,
    pub(crate) grouping: Grouping,
    pub(crate) collapsed_projects: BTreeSet<String>,
    pub(crate) preview_scope: DetailScope,
    pub(crate) marked_targets: BTreeSet<String>,
    pub(crate) confirm_delete_targets: Vec<AgentSession>,
    pub(crate) detail_search: Option<DetailSearchState>,
    pub(crate) rename_draft: String,
    haystacks: Vec<String>,
    short_targets: Vec<String>,
    pub(crate) bg_search: Option<BackgroundSearch>,
}

impl SessionsApp {
    #[cfg(test)]
    pub(crate) fn new(sessions: Vec<AgentSession>, active_targets: BTreeSet<String>) -> Self {
        Self::new_with_detail_theme(
            sessions,
            active_targets.clone(),
            active_targets,
            SessionDetailTheme::default(),
        )
    }

    pub(crate) fn new_with_detail_theme(
        sessions: Vec<AgentSession>,
        active_targets: BTreeSet<String>,
        protected_targets: BTreeSet<String>,
        detail_theme: SessionDetailTheme,
    ) -> Self {
        let (haystacks, short_targets) = build_session_cache(&sessions);
        let mut app = Self {
            sessions,
            active_targets,
            protected_targets,
            detail_theme,
            listed_at: now_unix_secs(),
            haystacks,
            short_targets,
            ..Self::default()
        };
        app.recompute_filter();
        app
    }

    pub(crate) fn apply_args(&mut self, args: &crate::SessionsArgs) {
        self.since_days = args.since_days.unwrap_or(0);
        self.include_subagents = args.include_subagents;
        self.limit = args.limit.and_then(|n| usize::try_from(n).ok());
        self.recompute_filter();
    }

    pub(crate) fn refresh_catalog(
        &mut self,
        sessions: Vec<AgentSession>,
        protection: SessionProtection,
    ) {
        let selected = self.selected_session().map(AgentSession::target);
        let hits: Option<BTreeSet<String>> = self.message_search.as_ref().map(|h| {
            h.iter()
                .filter_map(|&i| self.sessions.get(i))
                .map(AgentSession::target)
                .collect()
        });
        (self.haystacks, self.short_targets) = build_session_cache(&sessions);
        self.sessions = sessions;
        self.active_targets = protection.exact_active_targets;
        self.protected_targets = protection.protected_targets;
        self.message_search = hits.map(|h| {
            self.sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| h.contains(&s.target()))
                .map(|(i, _)| i)
                .collect()
        });
        self.recompute_filter();
        if let Some(row) = selected.and_then(|t| {
            self.display_rows()
                .iter()
                .position(|r| matches!(r, DisplayRow::Session { session_index } if self.sessions[*session_index].target() == t))
        }) {
            self.table_state.select(Some(row));
        }
    }

    pub(crate) fn recompute_filter(&mut self) {
        let lower = self.query.to_ascii_lowercase();
        let terms: Vec<&str> = lower.split_whitespace().collect();
        let msg_hits = self.message_search.as_ref();
        let (since, listed) = (self.since_days, self.listed_at);
        self.filtered = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                (self.include_subagents || !s.is_subagent)
                    && (since == 0
                        || crate::session::updated_within_days(s.updated_at, since, listed))
                    && (terms.iter().all(|t| self.haystacks[*i].contains(t))
                        || msg_hits.is_some_and(|h| h.contains(i)))
            })
            .map(|(i, _)| i)
            .take(self.limit.unwrap_or(usize::MAX))
            .collect();
        self.clamp_selection();
    }

    pub(crate) fn toggle_subagents(&mut self) {
        self.include_subagents = !self.include_subagents;
        self.recompute_filter();
    }

    fn clamp_selection(&mut self) {
        let len = self.display_rows().len();
        let sel = self.table_state.selected().unwrap_or_default();
        self.table_state
            .select(len.checked_sub(1).map(|last| sel.min(last)));
    }

    pub(crate) fn display_rows(&self) -> Vec<DisplayRow> {
        if self.grouping == Grouping::Flat {
            return self
                .filtered
                .iter()
                .map(|&session_index| DisplayRow::Session { session_index })
                .collect();
        }
        let (mut p_idx, mut groups) = (BTreeMap::new(), Vec::<(String, Vec<usize>)>::new());
        for &si in &self.filtered {
            let key = session_project_label(&self.sessions[si]);
            let next = groups.len();
            let g = *p_idx.entry(key.clone()).or_insert(next);
            if g == next {
                groups.push((key, Vec::new()));
            }
            groups[g].1.push(si);
        }
        let mut rows = Vec::new();
        for (project, idxs) in groups {
            let collapsed = self.collapsed_projects.contains(&project);
            rows.push(DisplayRow::GroupHeader {
                project,
                count: idxs.len(),
                collapsed,
            });
            if !collapsed {
                rows.extend(
                    idxs.into_iter()
                        .map(|session_index| DisplayRow::Session { session_index }),
                );
            }
        }
        rows
    }

    pub(crate) fn selected_row(&self) -> Option<DisplayRow> {
        self.display_rows()
            .get(self.table_state.selected()?)
            .cloned()
    }
    pub(crate) fn selected_session(&self) -> Option<&AgentSession> {
        match self.selected_row()? {
            DisplayRow::Session { session_index } => self.sessions.get(session_index),
            DisplayRow::GroupHeader { .. } => None,
        }
    }
    pub(crate) fn toggle_project_collapse(&mut self, project: &str) {
        if !self.collapsed_projects.remove(project) {
            self.collapsed_projects.insert(project.to_owned());
        }
        self.clamp_selection();
    }
    pub(crate) fn append_search(&mut self, value: &str) {
        self.query.push_str(value);
        self.recompute_filter();
    }
    pub(crate) fn begin_transcript_search(&mut self) {
        (self.search_scope, self.status, self.mode) =
            (SearchScope::Transcripts, None, BrowserMode::Search);
    }
    pub(crate) fn begin_filter_search(&mut self) {
        (self.search_scope, self.status, self.mode) =
            (SearchScope::Filter, None, BrowserMode::Search);
    }

    pub(crate) fn cycle_grouping(&mut self) {
        let cur = match self.selected_row() {
            Some(DisplayRow::Session { session_index }) => Some(session_index),
            _ => None,
        };
        self.grouping = self.grouping.cycle();
        if self.grouping == Grouping::Project {
            self.collapsed_projects = self
                .filtered
                .iter()
                .map(|&i| session_project_label(&self.sessions[i]))
                .collect();
        }
        let rows = self.display_rows();
        if let Some(pos) = cur.and_then(|ti| {
            rows.iter().position(
                |r| matches!(r, DisplayRow::Session { session_index } if *session_index == ti),
            )
        }) {
            self.table_state.select(Some(pos));
        } else {
            self.clamp_selection();
        }
        self.status = Some(StatusMessage::success(
            if self.grouping == Grouping::Project {
                "Grouped by project — groups start collapsed, Enter expands a group".into()
            } else {
                "Grouped: flat list".into()
            },
        ));
    }

    pub(crate) fn cycle_age(&mut self) {
        self.since_days = match self.since_days {
            0 => 1,
            1 => 7,
            7 => 30,
            _ => 0,
        };
        self.recompute_filter();
        let lbl = if self.since_days == 0 {
            "all".into()
        } else {
            format!("{}d", self.since_days)
        };
        self.status = Some(StatusMessage::success(format!("Age: {lbl}")));
    }

    pub(crate) fn apply_message_search(&mut self, hits: BTreeSet<usize>) {
        self.message_search = Some(hits);
        self.recompute_filter();
    }
    pub(crate) fn clear_message_search(&mut self) {
        self.search_snippets.clear();
        if self.message_search.take().is_some() {
            self.recompute_filter();
        }
    }
    pub(crate) fn move_by(&mut self, amt: isize) {
        let len = self.display_rows().len();
        if len == 0 {
            return self.table_state.select(None);
        }
        let cur = self.table_state.selected().unwrap_or_default();
        self.table_state
            .select(Some(cur.saturating_add_signed(amt).min(len - 1)));
    }
    pub(crate) fn first(&mut self) {
        self.table_state
            .select((!self.display_rows().is_empty()).then_some(0));
    }
    pub(crate) fn last(&mut self) {
        self.table_state
            .select(self.display_rows().len().checked_sub(1));
    }

    pub(crate) fn open_detail(&mut self, detail: SessionDetail) {
        (
            self.detail,
            self.selected_message,
            self.detail_scroll,
            self.detail_max_scroll,
        ) = (Some(detail), None, 0, 0);
        (
            self.detail_layout,
            self.detail_status,
            self.preview_scope,
            self.mode,
        ) = (None, None, DetailScope::Conversation, BrowserMode::Detail);
        self.detail_primary_offsets.clear();
    }

    pub(crate) fn select_detail_message(&mut self, forward: bool) {
        let Some(detail) = &self.detail else {
            return;
        };
        let msgs: Vec<usize> = detail
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| self.preview_scope.keeps(m.kind))
            .map(|(i, _)| i)
            .collect();
        if msgs.is_empty() {
            return;
        }
        let pos = self
            .selected_message
            .and_then(|sel| msgs.iter().position(|&i| i == sel))
            .map_or_else(
                || if forward { 0 } else { msgs.len() - 1 },
                |c| {
                    if forward {
                        (c + 1).min(msgs.len() - 1)
                    } else {
                        c.saturating_sub(1)
                    }
                },
            );
        self.selected_message = Some(msgs[pos]);
        if let Some(l) = &self.detail_layout
            && let Some((_, line)) = l.message_starts.iter().find(|(i, _)| *i == msgs[pos])
        {
            self.detail_scroll = l.line_offsets[*line].min(self.detail_max_scroll);
        }
    }

    pub(crate) fn request_fork(&mut self, force_context: bool) {
        let Some(msg) = self
            .selected_message
            .and_then(|i| self.detail.as_ref()?.messages.get(i))
        else {
            self.detail_status = Some(StatusMessage::error(
                "Select a message with Tab / Shift+Tab first".into(),
            ));
            return;
        };
        (self.native_fork, self.mode) = (
            !force_context && msg.fork_point.is_some(),
            BrowserMode::ConfirmFork,
        );
    }

    pub(crate) fn set_preview_scope(&mut self, scope: DetailScope) {
        if self.preview_scope == scope {
            return;
        }
        self.preview_scope = scope;
        if self
            .selected_message
            .and_then(|i| self.detail.as_ref()?.messages.get(i))
            .is_some_and(|m| !scope.keeps(m.kind))
        {
            self.selected_message = None;
        }
        (
            self.detail_scroll,
            self.detail_max_scroll,
            self.detail_layout,
            self.detail_search,
        ) = (0, 0, None, None);
        self.detail_primary_offsets.clear();
    }

    pub(crate) fn close_detail(&mut self) {
        (self.detail, self.detail_scroll, self.detail_max_scroll) = (None, 0, 0);
        (
            self.detail_layout,
            self.detail_status,
            self.detail_search,
            self.mode,
        ) = (None, None, None, BrowserMode::Browse);
        self.detail_primary_offsets.clear();
    }

    pub(crate) fn begin_detail_search(&mut self) {
        (self.detail_search, self.mode) = (
            Some(DetailSearchState::default()),
            BrowserMode::DetailSearch,
        );
    }
    pub(crate) fn append_detail_search(&mut self, ch: char) {
        if let Some(s) = self.detail_search.as_mut() {
            s.query.push(ch);
            self.refresh_detail_matches();
        }
    }
    pub(crate) fn backspace_detail_search(&mut self) {
        if let Some(s) = self.detail_search.as_mut() {
            s.query.pop();
            self.refresh_detail_matches();
        }
    }
    pub(crate) fn commit_detail_search(&mut self) {
        if self
            .detail_search
            .as_ref()
            .is_none_or(|s| s.query.trim().is_empty())
        {
            self.detail_search = None;
        }
        if self.mode == BrowserMode::DetailSearch {
            self.mode = BrowserMode::Detail;
        }
    }
    pub(crate) fn cancel_detail_search(&mut self) {
        self.detail_search = None;
        if self.mode == BrowserMode::DetailSearch {
            self.mode = BrowserMode::Detail;
        }
    }
    pub(crate) fn step_detail_match(&mut self, forward: bool) {
        let Some(s) = self.detail_search.as_mut() else {
            return;
        };
        if s.match_lines.is_empty() {
            return;
        }
        let len = s.match_lines.len();
        s.cursor = if forward {
            (s.cursor + 1) % len
        } else {
            (s.cursor + len - 1) % len
        };
        if let Some(&line) = s.match_lines.get(s.cursor)
            && let Some(off) = self
                .detail_layout
                .as_ref()
                .and_then(|l| l.line_offsets.get(line).copied())
        {
            self.detail_scroll = off.min(self.detail_max_scroll);
        }
    }

    fn refresh_detail_matches(&mut self) {
        let q = self
            .detail_search
            .as_ref()
            .map(|s| s.query.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let hits = if q.is_empty() {
            Vec::new()
        } else {
            self.detail_layout
                .as_ref()
                .map(|l| {
                    l.lines
                        .iter()
                        .enumerate()
                        .filter(|(_, line)| {
                            line.spans
                                .iter()
                                .map(|s| s.content.as_ref())
                                .collect::<String>()
                                .to_ascii_lowercase()
                                .contains(&q)
                        })
                        .map(|(i, _)| i)
                        .collect()
                })
                .unwrap_or_default()
        };
        if let Some(s) = self.detail_search.as_mut() {
            (s.match_lines, s.cursor) = (hits, 0);
        }
        if let Some(&line) = self
            .detail_search
            .as_ref()
            .and_then(|s| s.match_lines.first())
            && let Some(off) = self
                .detail_layout
                .as_ref()
                .and_then(|l| l.line_offsets.get(line).copied())
        {
            self.detail_scroll = off.min(self.detail_max_scroll);
        }
    }

    pub(crate) fn scroll_detail(&mut self, amt: isize) {
        self.detail_scroll = self
            .detail_scroll
            .saturating_add_signed(amt)
            .min(self.detail_max_scroll);
    }
    pub(crate) fn jump_detail_primary(&mut self, forward: bool) {
        let t = if forward {
            self.detail_primary_offsets
                .iter()
                .copied()
                .find(|&o| o > self.detail_scroll)
        } else {
            self.detail_primary_offsets
                .iter()
                .copied()
                .rev()
                .find(|&o| o < self.detail_scroll)
        };
        if let Some(v) = t {
            self.detail_scroll = v;
        }
    }

    pub(crate) fn toggle_mark(&mut self) {
        if let Some(s) = self.selected_session() {
            let t = s.target();
            if !self.marked_targets.remove(&t) {
                self.marked_targets.insert(t);
            }
        }
    }
    pub(crate) fn marked_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|s| self.marked_targets.contains(&s.target()))
            .count()
    }

    pub(crate) fn request_delete(&mut self) {
        let mut targets: Vec<_> = self
            .sessions
            .iter()
            .filter(|s| self.marked_targets.contains(&s.target()))
            .cloned()
            .collect();
        if targets.is_empty()
            && let Some(s) = self.selected_session()
        {
            targets.push(s.clone());
        }
        if targets.is_empty() {
            return;
        }
        let (deletable, skipped): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|s| !self.protected_targets.contains(&s.target()));
        if deletable.is_empty() {
            self.status = Some(StatusMessage::error(format!(
                "Cannot delete {}: a running agent may own it and its exact session cannot be confirmed, so the whole provider stays protected until that agent exits",
                skipped[0].target()
            )));
            return;
        }
        if !skipped.is_empty() {
            self.status = Some(StatusMessage::success(if skipped.len() == 1 {
                "1 protected session skipped — still marked, not deletable while an agent may own it".into()
            } else {
                format!(
                    "{} protected sessions skipped — still marked, not deletable while an agent may own them",
                    skipped.len()
                )
            }));
        }
        (self.confirm_delete_targets, self.mode) = (deletable, BrowserMode::ConfirmDelete);
    }

    pub(crate) fn apply_deletion(&mut self, deleted: &AgentSession) {
        self.marked_targets.remove(&deleted.target());
        self.sessions
            .retain(|s| s.kind != deleted.kind || s.id != deleted.id);
        (self.haystacks, self.short_targets) = build_session_cache(&self.sessions);
        self.recompute_filter();
    }

    pub(crate) fn begin_rename(&mut self) {
        if let Some(s) = self.selected_session() {
            (self.rename_draft, self.status, self.mode) = (
                s.title.clone().unwrap_or_default(),
                None,
                BrowserMode::Rename,
            );
        }
    }
    pub(crate) fn cancel_rename(&mut self) {
        self.rename_draft.clear();
        self.mode = BrowserMode::Browse;
    }
    pub(crate) fn commit_rename(&mut self, rename: RenameCallback<'_>) {
        let Some(s) = self.selected_session().cloned() else {
            return self.cancel_rename();
        };
        match rename(&s, &self.rename_draft) {
            Ok(title) => {
                let restored = self.rename_draft.split_whitespace().next().is_none();
                self.apply_title(&s.target(), title.clone());
                self.rename_draft.clear();
                self.mode = BrowserMode::Browse;
                self.status = Some(StatusMessage::success(if restored {
                    title.as_ref().map_or_else(
                        || format!("Restored native title for {}", s.target()),
                        |t| format!("Restored native title for {}: {t}", s.target()),
                    )
                } else {
                    format!(
                        "Renamed {} to {}",
                        s.target(),
                        title.as_deref().unwrap_or("(untitled)")
                    )
                }));
            }
            Err(e) => self.status = Some(StatusMessage::error(format!("Rename failed: {e:#}"))),
        }
    }
    pub(crate) fn apply_title(&mut self, target: &str, title: Option<String>) {
        if let Some((i, s)) = self
            .sessions
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.target() == target)
        {
            s.title.clone_from(&title);
            self.haystacks[i] = session_haystack(s);
        }
        if let Some(d) = &mut self.detail
            && d.session.target() == target
        {
            d.session.title = title;
            self.detail_layout = None;
        }
        self.recompute_filter();
    }
}

fn build_session_cache(sessions: &[AgentSession]) -> (Vec<String>, Vec<String>) {
    sessions
        .iter()
        .map(|s| (session_haystack(s), s.short_target()))
        .unzip()
}
fn session_haystack(s: &AgentSession) -> String {
    format!(
        "{} {} {} {}",
        s.target(),
        s.kind,
        s.title.as_deref().unwrap_or_default(),
        s.project
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new(""))
            .display()
    )
    .to_lowercase()
}

pub(crate) struct SessionDetailContent {
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) primary_line_indices: Vec<usize>,
    pub(crate) message_starts: Vec<(usize, usize)>,
}
pub(crate) struct DetailLayoutCache {
    pub(crate) width: u16,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) line_offsets: Vec<usize>,
    pub(crate) primary_offsets: Vec<usize>,
    pub(crate) message_starts: Vec<(usize, usize)>,
}

impl DetailLayoutCache {
    pub(crate) fn new(
        detail: &SessionDetail,
        width: u16,
        theme: SessionDetailTheme,
        scope: DetailScope,
    ) -> Self {
        let width = width.max(1);
        let content = session_detail_content(detail, theme, scope);
        let (mut lines, mut pri_out, mut msg_starts) = (
            Vec::with_capacity(content.lines.len()),
            Vec::with_capacity(content.primary_line_indices.len()),
            Vec::new(),
        );
        let (mut pi, mut mi) = (
            content.primary_line_indices.into_iter().peekable(),
            content.message_starts.into_iter().peekable(),
        );
        for (i, line) in content.lines.into_iter().enumerate() {
            if let Some((m, _)) = mi.next_if(|(_, start)| *start == i) {
                msg_starts.push((m, lines.len()));
            }
            while pi.next_if(|&p| p == i).is_some() {
                pri_out.push(lines.len());
            }
            lines.extend(fragment_detail_line(line));
        }
        let mut line_offsets = Vec::with_capacity(lines.len() + 1);
        line_offsets.push(0usize);
        let max_w = usize::from(width);
        for line in &lines {
            let sw: usize = line.spans.iter().map(|s| s.content.width()).sum();
            let h = if sw <= max_w && line.spans.iter().all(|s| !s.content.contains('\n')) {
                1
            } else {
                Paragraph::new(Text::from(line.clone()))
                    .wrap(Wrap { trim: false })
                    .line_count(width)
                    .max(1)
            };
            line_offsets.push(
                line_offsets
                    .last()
                    .copied()
                    .unwrap_or_default()
                    .saturating_add(h),
            );
        }
        let primary_offsets = pri_out
            .into_iter()
            .filter_map(|i| line_offsets.get(i).copied())
            .collect();
        Self {
            width,
            lines,
            line_offsets,
            primary_offsets,
            message_starts: msg_starts,
        }
    }
    pub(crate) fn total_height(&self) -> usize {
        self.line_offsets.last().copied().unwrap_or_default()
    }
    pub(crate) fn visible_span(&self, scroll: usize, vh: usize) -> (usize, usize, u16) {
        if self.lines.is_empty() || scroll >= self.total_height() {
            return (0, 0, 0);
        }
        let start = self
            .line_offsets
            .partition_point(|&o| o <= scroll)
            .saturating_sub(1)
            .min(self.lines.len() - 1);
        let end = self
            .line_offsets
            .partition_point(|&o| o < scroll.saturating_add(vh.max(1)))
            .max(start + 1)
            .min(self.lines.len());
        (
            start,
            end,
            u16::try_from(scroll.saturating_sub(self.line_offsets[start])).unwrap_or(u16::MAX),
        )
    }
}

pub(crate) struct Column<T> {
    pub(crate) kind: T,
    pub(crate) label: &'static str,
    pub(crate) constraint: Constraint,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionColumn {
    Marked,
    Target,
    Active,
    Type,
    Agent,
    Project,
    Title,
    Updated,
}

pub(crate) fn copy_resume_command(session: &AgentSession) -> Result<String> {
    let spec = crate::session::native_resume_command(&session.kind, &session.id)?;
    let cmd = if spec.args.is_empty() {
        spec.program
    } else {
        format!("{} {}", spec.program, spec.args.join(" "))
    };
    crate::clipboard::copy_text(&cmd)?;
    Ok(cmd)
}

pub(crate) fn start_background_search(app: &mut SessionsApp) -> bool {
    let q = app.query.trim().to_ascii_lowercase();
    if q.is_empty() {
        app.clear_message_search();
        return false;
    }
    app.search_in_progress = Some(InProgressSearch {
        query: q.clone(),
        hits: BTreeSet::new(),
        snippets: BTreeMap::new(),
        errors: 0,
        cursor: 0,
        started: Instant::now(),
    });
    let entries = app
        .sessions
        .iter()
        .map(|s| (s.target(), s.path.clone()))
        .collect();
    app.bg_search = Some(crate::session::spawn_transcript_search(
        entries,
        q,
        usize::MAX,
    ));
    true
}

pub(crate) fn pump_background_search(app: &mut SessionsApp) -> bool {
    let Some(bg) = app.bg_search.as_ref() else {
        return false;
    };
    let mut done = false;
    loop {
        match bg.rx.try_recv() {
            Ok(SearchEvent::Hit(hit)) => {
                if let Some(p) = app.search_in_progress.as_mut() {
                    if let Some(i) = app.sessions.iter().position(|s| s.target() == hit.target) {
                        p.hits.insert(i);
                    }
                    p.snippets.insert(hit.target, hit.snippet);
                }
            }
            Ok(SearchEvent::Scanned { errors }) => {
                if let Some(p) = app.search_in_progress.as_mut() {
                    p.cursor = p.cursor.saturating_add(1);
                    p.errors = p.errors.saturating_add(errors);
                }
            }
            Ok(SearchEvent::Done) | Err(TryRecvError::Disconnected) => {
                done = true;
                break;
            }
            Err(TryRecvError::Empty) => break,
        }
    }
    if done {
        app.bg_search = None;
        if let Some(mut p) = app.search_in_progress.take() {
            for (i, s) in app.sessions.iter().enumerate() {
                if session_matches(s, &p.query) {
                    p.hits.insert(i);
                }
            }
            let matched = p.hits.len();
            app.search_snippets = p.snippets;
            app.apply_message_search(p.hits);
            let pl = if matched == 1 { "" } else { "es" };
            app.status = Some(if p.errors > 0 {
                StatusMessage::error(format!(
                    "Searched transcripts — {matched} match{pl}, {} failed",
                    p.errors
                ))
            } else {
                StatusMessage::success(format!("Searched transcripts — {matched} match{pl}"))
            });
        }
        return false;
    }
    true
}

pub(crate) fn process_detail_events(
    app: &mut SessionsApp,
    first: Event,
    cb: &mut SessionBrowserCallbacks<'_>,
) -> Result<Option<SessionBrowserResult>> {
    let mut raw = vec![first];
    while raw.len() < 1_024 && event::poll(Duration::ZERO)? {
        raw.push(event::read()?);
    }
    for input in coalesce_detail_events(raw) {
        if app.mode == BrowserMode::DetailSearch
            && let Event::Key(k) = &input
            && is_key_press(k)
        {
            match k.code {
                KeyCode::Enter => app.commit_detail_search(),
                KeyCode::Esc => app.cancel_detail_search(),
                KeyCode::Backspace => app.backspace_detail_search(),
                KeyCode::Char(c) if is_plain_key(*k) => app.append_detail_search(c),
                _ => {}
            }
            continue;
        }
        let act = match (cb.export.as_mut(), cb.copy.as_mut()) {
            (Some(e), Some(c)) => handle_detail_event(app, &input, Some(&mut **e), Some(&mut **c)),
            (Some(e), None) => handle_detail_event(app, &input, Some(&mut **e), None),
            (None, Some(c)) => handle_detail_event(app, &input, None, Some(&mut **c)),
            (None, None) => handle_detail_event(app, &input, None, None),
        };
        match act {
            DetailAction::Resume => {
                return Ok(app
                    .selected_session()
                    .cloned()
                    .map(SessionBrowserResult::Resume));
            }
            DetailAction::ContinueWith => {
                return Ok(app
                    .selected_session()
                    .cloned()
                    .map(SessionBrowserResult::ContinueWith));
            }
            DetailAction::Rename => {
                app.close_detail();
                app.begin_rename();
                break;
            }
            DetailAction::Continue => {}
        }
        if app.mode != BrowserMode::Detail {
            break;
        }
    }
    Ok(None)
}

pub(crate) fn process_browse_input(
    app: &mut SessionsApp,
    input: Event,
    cb: &mut SessionBrowserCallbacks<'_>,
) -> BrowseOutcome {
    if app.bg_search.is_some() {
        if let Event::Key(k) = &input
            && is_key_press(k)
            && k.code == KeyCode::Esc
        {
            if let Some(bg) = app.bg_search.take() {
                bg.cancel();
            }
            abort_message_search(app);
        }
        return BrowseOutcome::Continue;
    }
    match input {
        Event::Key(key) if is_key_press(&key) => {
            if app.show_help {
                app.show_help = false;
                return BrowseOutcome::Continue;
            }
            match app.mode {
                BrowserMode::Search if key.code == KeyCode::Enter => {
                    if app.search_scope == SearchScope::Transcripts && cb.load_detail.is_some() {
                        start_background_search(app);
                    }
                    app.mode = BrowserMode::Browse;
                    BrowseOutcome::Continue
                }
                BrowserMode::Search => {
                    handle_search_key(app, key);
                    BrowseOutcome::Continue
                }
                BrowserMode::ConfirmFork => handle_confirm_fork_key(app, key),
                BrowserMode::ConfirmDelete => {
                    handle_confirm_delete_key(app, key, &mut cb.delete);
                    BrowseOutcome::Continue
                }
                BrowserMode::Rename => {
                    handle_rename_key(app, key, &mut cb.rename);
                    BrowseOutcome::Continue
                }
                _ => handle_browse_key(app, key, cb),
            }
        }
        Event::Paste(v) if app.mode == BrowserMode::Search => {
            app.append_search(&v);
            BrowseOutcome::Continue
        }
        Event::Paste(v) if app.mode == BrowserMode::Rename => {
            app.rename_draft.push_str(&v);
            BrowseOutcome::Continue
        }
        Event::Mouse(m) if app.mode == BrowserMode::Browse => {
            match m.kind {
                MouseEventKind::ScrollUp => app.move_by(-3),
                MouseEventKind::ScrollDown => app.move_by(3),
                _ => {}
            }
            BrowseOutcome::Continue
        }
        _ => BrowseOutcome::Continue,
    }
}

fn handle_confirm_fork_key(app: &mut SessionsApp, key: KeyEvent) -> BrowseOutcome {
    match key.code {
        KeyCode::Char('y') => {
            if let Some((detail, message)) = app.detail.clone().zip(app.selected_message) {
                return BrowseOutcome::Action(Box::new(SessionBrowserResult::Fork {
                    detail,
                    message,
                    native: app.native_fork,
                }));
            }
        }
        KeyCode::Char('F') => app.native_fork = false,
        KeyCode::Char('n') | KeyCode::Esc => app.mode = BrowserMode::Detail,
        _ => {}
    }
    BrowseOutcome::Continue
}

fn handle_browse_key(
    app: &mut SessionsApp,
    key: KeyEvent,
    cb: &mut SessionBrowserCallbacks<'_>,
) -> BrowseOutcome {
    app.status = None;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match (key.code, ctrl) {
        (KeyCode::F(5), _) | (KeyCode::Char('r'), true) => {
            return BrowseOutcome::Action(Box::new(SessionBrowserResult::Reload));
        }
        (KeyCode::Esc, _) if app.marked_count() > 0 => app.marked_targets.clear(),
        (KeyCode::Char('q') | KeyCode::Esc, _) | (KeyCode::Char('c'), true) => {
            return BrowseOutcome::Quit;
        }
        (KeyCode::Up | KeyCode::Char('k'), _) => app.move_by(-1),
        (KeyCode::Down | KeyCode::Char('j'), _) => app.move_by(1),
        (KeyCode::PageUp, _) => app.move_by(-10),
        (KeyCode::PageDown, _) => app.move_by(10),
        (KeyCode::Home, _) => app.first(),
        (KeyCode::End, _) => app.last(),
        (KeyCode::Char(' '), _) => app.toggle_mark(),
        (KeyCode::Char('?'), _) => app.show_help = true,
        (KeyCode::Char('/'), _) => app.begin_filter_search(),
        (KeyCode::Char('m'), _) => app.begin_transcript_search(),
        (KeyCode::Char('g'), _) => app.cycle_grouping(),
        (KeyCode::Char('a'), _) => app.toggle_subagents(),
        (KeyCode::Char('d'), _) => app.request_delete(),
        (KeyCode::Char('f'), _) => app.cycle_age(),
        (KeyCode::Char('t'), _) => app.begin_rename(),
        (KeyCode::Char(d @ '1'..='4'), _) if is_plain_key(key) => {
            if let Some(s) = surface_for_digit(d).filter(|s| *s != Surface::Sessions) {
                return BrowseOutcome::Action(Box::new(SessionBrowserResult::Jump(s)));
            }
        }
        (KeyCode::Char('y'), _) => {
            if let Some(s) = app.selected_session() {
                app.status = Some(match copy_resume_command(s) {
                    Ok(cmd) => StatusMessage::success(format!("Copied resume command: {cmd}")),
                    Err(e) => StatusMessage::error(format!("Copy failed: {e:#}")),
                });
            }
        }
        (KeyCode::Char('r' | 'R'), false) => {
            if let Some(act) = session_action_for_key(app, key) {
                return BrowseOutcome::Action(Box::new(act));
            }
        }
        (KeyCode::Enter | KeyCode::Char('i'), _) => {
            if let Some(DisplayRow::GroupHeader { project, .. }) = app.selected_row() {
                app.toggle_project_collapse(&project);
            } else if let Some(s) = app.selected_session().cloned()
                && let Some(load) = cb.load_detail.as_deref_mut()
            {
                match load(&s) {
                    Ok(d) => app.open_detail(d),
                    Err(e) => {
                        app.status = Some(StatusMessage::error(format!(
                            "Failed to load session details: {e:#}"
                        )));
                    }
                }
            }
        }
        _ => {}
    }
    BrowseOutcome::Continue
}

pub(crate) fn session_action_for_key(
    app: &SessionsApp,
    key: KeyEvent,
) -> Option<SessionBrowserResult> {
    let s = app.selected_session()?.clone();
    match key.code {
        KeyCode::Char('r') => Some(SessionBrowserResult::Resume(s)),
        KeyCode::Char('R') => Some(SessionBrowserResult::ContinueWith(s)),
        _ => None,
    }
}

pub(crate) fn handle_confirm_delete_key(
    app: &mut SessionsApp,
    key: KeyEvent,
    delete: &mut Option<DeleteCallback<'_>>,
) {
    match key.code {
        KeyCode::Char('y') => {
            let Some(del) = delete.as_deref_mut() else {
                app.status = Some(StatusMessage::error("Delete is unavailable".into()));
                app.mode = BrowserMode::Browse;
                return;
            };
            let (targets, mut sum, mut removed) = (
                std::mem::take(&mut app.confirm_delete_targets),
                DeletionSummary::default(),
                0usize,
            );
            for s in &targets {
                match del(s) {
                    Ok(d) => {
                        sum.files += d.files;
                        sum.directories += d.directories;
                        sum.index_records += d.index_records;
                        app.apply_deletion(s);
                        removed += 1;
                    }
                    Err(e) => {
                        app.status = Some(StatusMessage::error(format!(
                            "Deleted {removed} of {} before failing: {e:#}",
                            targets.len()
                        )));
                        app.mode = BrowserMode::Browse;
                        return;
                    }
                }
            }
            let what = if removed == 1 {
                targets[0].target()
            } else {
                format!("{removed} sessions")
            };
            app.status = Some(StatusMessage::success(format!(
                "Moved {what} to trash: {} files, {} directories, {} index records",
                sum.files, sum.directories, sum.index_records
            )));
            app.mode = BrowserMode::Browse;
        }
        KeyCode::Char('n') | KeyCode::Esc => {
            app.confirm_delete_targets.clear();
            app.mode = BrowserMode::Browse;
        }
        _ => {}
    }
}

pub(crate) fn handle_search_key(app: &mut SessionsApp, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.query.clear();
            app.clear_message_search();
            app.mode = BrowserMode::Browse;
        }
        KeyCode::Backspace => {
            app.query.pop();
            app.clear_message_search();
            app.recompute_filter();
        }
        KeyCode::Char(c) if is_plain_key(key) => {
            app.query.push(c);
            app.recompute_filter();
        }
        _ => {}
    }
}

pub(crate) fn abort_message_search(app: &mut SessionsApp) {
    if app.search_in_progress.take().is_some() {
        app.status = Some(StatusMessage::error("Transcript search cancelled".into()));
    }
}

pub(crate) fn handle_rename_key(
    app: &mut SessionsApp,
    key: KeyEvent,
    rename: &mut Option<RenameCallback<'_>>,
) {
    match key.code {
        KeyCode::Esc => app.cancel_rename(),
        KeyCode::Enter => {
            if let Some(r) = rename.as_deref_mut() {
                app.commit_rename(r);
            } else {
                app.status = Some(StatusMessage::error("Rename is unavailable".into()));
                app.cancel_rename();
            }
        }
        KeyCode::Backspace => {
            app.status = None;
            app.rename_draft.pop();
        }
        KeyCode::Char(c) if is_plain_key(key) => {
            app.status = None;
            app.rename_draft.push(c);
        }
        _ => {}
    }
}

pub(crate) fn handle_detail_key(
    app: &mut SessionsApp,
    key: KeyEvent,
    export: Option<ExportCallback<'_>>,
    copy: Option<CopyCallback<'_>>,
) -> DetailAction {
    match key.code {
        KeyCode::Char('r') => return DetailAction::Resume,
        KeyCode::Char('R') => return DetailAction::ContinueWith,
        KeyCode::Char('t') => return DetailAction::Rename,
        KeyCode::Char('y') => {
            if let Some(d) = app.detail.as_ref() {
                app.detail_status = Some(match copy_resume_command(&d.session) {
                    Ok(cmd) => StatusMessage::success(format!("Copied resume command: {cmd}")),
                    Err(e) => StatusMessage::error(format!("Copy failed: {e:#}")),
                });
            }
        }
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Char('/') => app.begin_detail_search(),
        KeyCode::Char('n') if app.detail_search.is_some() => app.step_detail_match(true),
        KeyCode::Char('N') if app.detail_search.is_some() => app.step_detail_match(false),
        KeyCode::Esc if app.detail_search.is_some() => app.cancel_detail_search(),
        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('i' | 'q') => app.close_detail(),
        KeyCode::Char('c')
            if !key.modifiers.intersects(
                KeyModifiers::CONTROL
                    | KeyModifiers::ALT
                    | KeyModifiers::SUPER
                    | KeyModifiers::HYPER
                    | KeyModifiers::META,
            ) =>
        {
            let sc = app.preview_scope;
            if let Some(res) = app.detail.as_ref().zip(copy).map(|(d, f)| f(d, sc)) {
                app.detail_status = Some(match res {
                    Ok(()) => StatusMessage::success(format!("Copied {} to clipboard", sc.label())),
                    Err(e) => StatusMessage::error(format!("Copy failed: {e:#}")),
                });
            }
        }
        KeyCode::Char('x') => {
            let sc = app.preview_scope;
            if let Some(res) = app.detail.as_ref().zip(export).map(|(d, f)| f(d, sc)) {
                app.detail_status = Some(match res {
                    Ok(p) => {
                        StatusMessage::success(format!("Exported {}: {}", sc.label(), p.display()))
                    }
                    Err(e) => StatusMessage::error(format!("Export failed: {e:#}")),
                });
            }
        }
        KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.select_detail_message(false);
        }
        KeyCode::Tab => app.select_detail_message(true),
        KeyCode::BackTab => app.select_detail_message(false),
        KeyCode::Char('f') => app.request_fork(false),
        KeyCode::Char('F') => app.request_fork(true),
        KeyCode::Char('s') => app.set_preview_scope(DetailScope::Conversation),
        KeyCode::Char('S') => app.set_preview_scope(DetailScope::All),
        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.jump_detail_primary(false);
        }
        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.jump_detail_primary(true);
        }
        KeyCode::Up | KeyCode::Char('k') => app.scroll_detail(-1),
        KeyCode::Down | KeyCode::Char('j') => app.scroll_detail(1),
        KeyCode::PageUp => app.scroll_detail(-10),
        KeyCode::PageDown => app.scroll_detail(10),
        KeyCode::Home => app.detail_scroll = 0,
        KeyCode::End => app.detail_scroll = app.detail_max_scroll,
        _ => {}
    }
    DetailAction::Continue
}

pub(crate) fn handle_detail_event(
    app: &mut SessionsApp,
    input: &Event,
    export: Option<ExportCallback<'_>>,
    copy: Option<CopyCallback<'_>>,
) -> DetailAction {
    if app.show_help {
        if matches!(input, Event::Key(k) if is_key_press(k)) {
            app.show_help = false;
        }
        return DetailAction::Continue;
    }
    match input {
        Event::Key(k) if k.kind == KeyEventKind::Press => handle_detail_key(app, *k, export, copy),
        Event::Mouse(m) => {
            match m.kind {
                MouseEventKind::ScrollUp => app.scroll_detail(-3),
                MouseEventKind::ScrollDown => app.scroll_detail(3),
                _ => {}
            }
            DetailAction::Continue
        }
        _ => DetailAction::Continue,
    }
}

pub(crate) fn coalesce_detail_events(events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let mut out = Vec::new();
    for ev in events {
        let dir = detail_scroll_dir(&ev);
        if dir.is_some()
            && out
                .last()
                .is_some_and(|prev| detail_scroll_dir(prev) == dir)
        {
            continue;
        }
        out.push(ev);
    }
    out
}

const fn detail_scroll_dir(ev: &Event) -> Option<(u8, bool)> {
    match ev {
        Event::Mouse(m) if matches!(m.kind, MouseEventKind::ScrollUp) => Some((0, false)),
        Event::Mouse(m) if matches!(m.kind, MouseEventKind::ScrollDown) => Some((0, true)),
        Event::Key(k) if is_key_press(k) && k.modifiers.is_empty() => match k.code {
            KeyCode::Up => Some((1, false)),
            KeyCode::Down => Some((1, true)),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn session_matches(session: &AgentSession, query: &str) -> bool {
    let haystack = session_haystack(session);
    query.split_whitespace().all(|t| haystack.contains(t))
}

pub(crate) fn draw_sessions(frame: &mut Frame<'_>, app: &mut SessionsApp, _tick: usize) {
    let ctx = session_header_context(app);
    let areas = render_chrome(frame, 2, " Sessions ", "Sessions", ctx);
    render_session_table(frame, areas[1], app);
    render_session_footer(frame, areas[2], app);
    render_detail_popup(frame, app);
    render_delete_confirm(frame, app);
    render_fork_confirm(frame, app);
    if app.show_help {
        keymap_popup(
            frame,
            "Sessions",
            if app.detail.is_some() {
                "↑/↓ j/k:scroll the transcript|Tab/⇧Tab:select and highlight a message|Shift+↑/↓:jump between user/assistant messages|f / F:fork / force a context fork (y confirms)|s / S:conversation / complete transcript|/ · n/N:find text · next/previous match|c / x / y:copy scope / export / copy resume cmd|r / R:resume / continue with another agent|t:rename the session|Esc / q:return to the list"
            } else {
                "↑/↓ j/k:move through rows|Enter / i:open the selected session|/:filter target, provider, project, title|m:search every transcript (Enter starts)|g:flat or project-grouped rows|f:cycle age filter: all, 1d, 7d, 30d|a:show or hide subagent sessions|Space:toggle delete marks|d:move marked or selected sessions to trash|t:rename (mena-owned title)|y:copy native resume command|r / R:resume / continue with another agent|Ctrl+r / F5:reload sessions|2/3/4:switch to Skills / MCP / Memories|?:toggle this keymap|q / Esc:quit (Esc clears marks first)"
            },
        );
    }
}

fn session_header_context(app: &SessionsApp) -> Vec<Span<'static>> {
    if app.mode == BrowserMode::Rename {
        return vec![
            badge("Rename", UI.amber),
            sp("  Title: ", UI.muted),
            bsp(format!("{}▌", app.rename_draft), UI.amber),
        ];
    }
    let (sc, st) = if app.mode == BrowserMode::Search {
        (
            UI.amber,
            if app.search_scope == SearchScope::Transcripts {
                "Transcripts"
            } else {
                "Filter"
            },
        )
    } else {
        (UI.cyan, "All")
    };
    let q = if app.query.is_empty() {
        "All sessions"
    } else {
        &app.query
    };
    let qst = if app.mode == BrowserMode::Search {
        bold(UI.amber)
    } else if app.query.is_empty() {
        fg(UI.muted)
    } else {
        fg(UI.text)
    };
    let mut ctx = vec![
        badge(st, sc),
        sp("  Search: ", UI.muted),
        Span::styled(
            format!(
                "{q}{}",
                if app.mode == BrowserMode::Search {
                    "▌"
                } else {
                    ""
                }
            ),
            qst,
        ),
        sp(
            format!("  {}/{} visible", app.filtered.len(), app.sessions.len()),
            UI.muted,
        ),
    ];
    if app.since_days > 0 {
        ctx.push(badge(format!("Age {}d", app.since_days), UI.violet));
    }
    if app.grouping == Grouping::Project {
        ctx.push(badge("By project", UI.violet));
    }
    if app.marked_count() > 0 {
        ctx.push(badge(format!("{} marked", app.marked_count()), UI.amber));
    }
    ctx
}

fn render_session_table(frame: &mut Frame<'_>, area: Rect, app: &mut SessionsApp) {
    let columns = session_columns(area.width);
    let header = Row::new(columns.iter().map(|c| Cell::from(c.label)))
        .style(table_header_style())
        .bottom_margin(1);
    let display_rows = app.display_rows();
    let total = display_rows.len();
    let vp = usize::from(area.height.saturating_sub(4)).max(1);
    let sel = app.table_state.selected();
    let anchor = sel.unwrap_or(0).min(total.saturating_sub(1));
    let (win_start, win_end) = (anchor.saturating_sub(vp), (anchor + vp + 4).min(total));
    let rem_cols = u16::try_from(columns.len().saturating_sub(1)).unwrap_or(u16::MAX);
    let rows: Vec<Row<'_>> = display_rows[win_start..win_end]
        .iter()
        .map(|item| match item {
            DisplayRow::GroupHeader {
                project,
                count,
                collapsed,
            } => {
                let c_txt = if *count == 1 {
                    "(1 session)".into()
                } else {
                    format!("({count} sessions)")
                };
                let line = Line::from(vec![
                    bsp(if *collapsed { "▸" } else { "▾" }, UI.signal),
                    Span::raw(" "),
                    bsp(project.as_str(), UI.text),
                    Span::raw("  "),
                    sp(c_txt, UI.muted),
                ]);
                Row::new(vec![Cell::from(""), Cell::from(line).column_span(rem_cols)])
            }
            DisplayRow::Session { session_index } => {
                let s = &app.sessions[*session_index];
                Row::new(columns.iter().map(|c| {
                    session_cell_with_short(s, &app.short_targets[*session_index], c.kind, app)
                }))
            }
        })
        .collect();
    let table = Table::new(rows, columns.iter().map(|c| c.constraint))
        .header(header)
        .block(panel_block(
            panel_title(
                "Sessions",
                Some(format!(
                    "{} shown · {} saved · Group: {}",
                    app.filtered.len(),
                    app.sessions.len(),
                    app.grouping.label()
                )),
                true,
            ),
            true,
        ))
        .column_spacing(1)
        .row_highlight_style(selection_style())
        .highlight_symbol("▎ ");
    let mut win_state = TableState::default();
    win_state.select(
        sel.filter(|&s| s >= win_start && s < win_end)
            .map(|s| s - win_start),
    );
    *win_state.offset_mut() = app
        .table_state
        .offset()
        .saturating_sub(win_start)
        .min(win_end.saturating_sub(win_start).saturating_sub(1));
    frame.render_stateful_widget(table, area, &mut win_state);
    *app.table_state.offset_mut() = win_state.offset() + win_start;
}

pub(crate) fn session_project_label(session: &AgentSession) -> String {
    session
        .project
        .as_deref()
        .map_or_else(|| "(no project)".into(), |p| p.display().to_string())
}

fn render_detail_popup(frame: &mut Frame<'_>, app: &mut SessionsApp) {
    if !matches!(
        app.mode,
        BrowserMode::Detail | BrowserMode::DetailSearch | BrowserMode::ConfirmFork
    ) || app.detail.is_none()
    {
        return;
    }
    let popup = centered_rect(
        frame.area(),
        frame.area().width.saturating_sub(4).min(140),
        frame.area().height.saturating_sub(2),
    );
    let theme = app.detail_theme;
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(theme.border))
        .style(Style::new().bg(UI.panel).fg(UI.text))
        .title_style(fg(theme.popup_title));
    let inner = block.inner(popup);
    let st_h = app.detail_status.as_ref().map_or(0, |st| {
        u16::try_from(
            Paragraph::new(Text::from(st.text.as_str()))
                .wrap(Wrap { trim: false })
                .line_count(inner.width.max(1)),
        )
        .unwrap_or(u16::MAX)
        .min(inner.height.saturating_sub(2))
    });
    let areas = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(st_h),
        Constraint::Length(2),
    ])
    .split(inner);
    let cw = areas[0].width.max(1);
    if app.detail_layout.as_ref().is_none_or(|l| l.width != cw) {
        app.detail_layout = Some(DetailLayoutCache::new(
            app.detail.as_ref().expect("detail"),
            cw,
            theme,
            app.preview_scope,
        ));
    }
    let (ch, po) = {
        let l = app.detail_layout.as_ref().expect("layout");
        (l.total_height(), l.primary_offsets.clone())
    };
    app.detail_max_scroll = ch.saturating_sub(usize::from(areas[0].height));
    app.detail_scroll = app.detail_scroll.min(app.detail_max_scroll);
    app.detail_primary_offsets = po
        .into_iter()
        .map(|o| o.min(app.detail_max_scroll))
        .collect();
    app.detail_primary_offsets.dedup();
    let (text, local_scroll, sel_offs) = style_visible_detail_lines(app, areas[0].height);
    frame.render_widget(Clear, popup);
    let title = Line::styled(
        format!(
            " Session details  {} · line {}/{} ",
            scroll_meter(app.detail_scroll, app.detail_max_scroll, 6),
            app.detail_scroll + 1,
            ch
        ),
        bold(theme.popup_title),
    );
    frame.render_widget(block.title(title), popup);
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((local_scroll, 0)),
        areas[0],
    );
    if let Some(range) = sel_offs {
        let h = usize::from(areas[0].height);
        for row in u16::try_from(range.start.saturating_sub(app.detail_scroll).min(h))
            .unwrap_or(areas[0].height)
            ..u16::try_from(range.end.saturating_sub(app.detail_scroll).min(h))
                .unwrap_or(areas[0].height)
        {
            frame.render_widget(
                Paragraph::new("┃").style(bold(UI.signal)),
                Rect::new(popup.x, areas[0].y + row, 1, 1),
            );
        }
    }
    if let Some(st) = app.detail_status.as_ref() {
        frame.render_widget(
            Paragraph::new(sp(
                &st.text,
                if st.is_error {
                    theme.status_error
                } else {
                    theme.status_success
                },
            ))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false }),
            areas[1],
        );
    }
    render_detail_footer(frame, areas[2], app);
}

fn style_visible_detail_lines(
    app: &SessionsApp,
    vh: u16,
) -> (Text<'static>, u16, Option<std::ops::Range<usize>>) {
    let l = app.detail_layout.as_ref().expect("layout");
    let (start, end, ls) = l.visible_span(app.detail_scroll, usize::from(vh));
    if end <= start {
        return (Text::default(), ls, None);
    }
    let (ml, fl) = app.detail_search.as_ref().map_or((&[][..], None), |s| {
        (
            s.match_lines.as_slice(),
            s.match_lines.get(s.cursor).copied(),
        )
    });
    let sel_range = app.selected_message.and_then(|sel| {
        let p = l.message_starts.iter().position(|(m, _)| *m == sel)?;
        Some(
            l.message_starts[p].1
                ..l.message_starts
                    .get(p + 1)
                    .map_or(l.lines.len(), |(_, x)| *x),
        )
    });
    let lines: Vec<Line<'static>> = l.lines[start..end]
        .iter()
        .enumerate()
        .map(|(off, line)| {
            let g = start + off;
            let st = if fl == Some(g) {
                Style::new().bg(UI.amber).fg(UI.canvas)
            } else if ml.contains(&g) {
                Style::new().bg(UI.grid)
            } else if sel_range.as_ref().is_some_and(|r| r.contains(&g)) {
                bold(UI.text).bg(UI.message_selection)
            } else {
                return line.clone();
            };
            let mut cloned = line.clone().patch_style(st);
            if let Some(c) = st.fg {
                for s in &mut cloned.spans {
                    s.style = s.style.fg(c);
                }
            }
            cloned
        })
        .collect();
    (
        Text::from(lines),
        ls,
        sel_range.map(|r| l.line_offsets[r.start]..l.line_offsets[r.end]),
    )
}

fn render_detail_footer(frame: &mut Frame<'_>, area: Rect, app: &SessionsApp) {
    let t = app.detail_theme;
    if app.mode == BrowserMode::DetailSearch
        && let Some(s) = app.detail_search.as_ref()
    {
        let line = Line::from(vec![
            bsp("/", t.footer_key),
            sp(format!("{}▌", s.query), t.footer_text),
            sp(
                format!(
                    "  ·  {} match{}  ·  Enter keep · Esc cancel",
                    s.match_lines.len(),
                    if s.match_lines.len() == 1 { "" } else { "es" }
                ),
                UI.muted,
            ),
        ]);
        return frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), area);
    }
    if let Some(s) = app.detail_search.as_ref() {
        let pos = if s.match_lines.is_empty() {
            0
        } else {
            s.cursor + 1
        };
        let spec = if area.width >= 108 {
            "n/N:jump|s:chat|c:copy|Esc:clear"
        } else {
            "n/N:jump|Esc:clear"
        };
        let mut spans = themed_key_hints(
            &parse_pairs(spec),
            t.footer_key,
            t.footer_text,
            t.footer_separator,
        )
        .spans;
        spans.push(sp(
            format!(
                "  ·  /{} {pos}/{} · n/N jump · Esc clear",
                s.query,
                s.match_lines.len()
            ),
            UI.muted,
        ));
        return frame.render_widget(
            Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
            area,
        );
    }
    let h1 = hints_themed(
        area.width,
        "Shift+↑/↓:msg|s:chat|S:all|c:copy|x:export|r:resume|R:handoff|/:find|Esc:close",
        "s/S:scope|c:copy|x:export|r:resume|R:handoff|Esc:close",
        t.footer_key,
        t.footer_text,
        t.footer_separator,
    );
    let h2 = hints_themed(
        area.width,
        "Tab/Shift+Tab:select message|f:fork|F:context fork|y:copy cmd|?:keys",
        "Tab/⇧Tab:message|f:fork|F:context",
        t.footer_key,
        t.footer_text,
        t.footer_separator,
    );
    frame.render_widget(
        Paragraph::new(vec![h1, h2]).alignment(Alignment::Center),
        area,
    );
}

pub(crate) fn fragment_detail_line(line: Line<'static>) -> Vec<Line<'static>> {
    const MAX: usize = 8_192;
    if line
        .spans
        .iter()
        .map(|s| s.content.chars().count())
        .sum::<usize>()
        <= MAX
    {
        return vec![line];
    }
    let (style, alignment, mut out, mut spans, mut chars) = (
        line.style,
        line.alignment,
        Vec::new(),
        Vec::<Span<'static>>::new(),
        0usize,
    );
    for s in line.spans {
        for ch in s.content.chars() {
            if chars == MAX {
                out.push(Line {
                    style,
                    alignment,
                    spans: std::mem::take(&mut spans),
                });
                chars = 0;
            }
            if let Some(p) = spans.last_mut().filter(|p| p.style == s.style) {
                p.content.to_mut().push(ch);
            } else {
                spans.push(Span::styled(ch.to_string(), s.style));
            }
            chars += 1;
        }
    }
    out.push(Line {
        style,
        alignment,
        spans,
    });
    out
}

fn detail_metadata_lines(s: &AgentSession, theme: SessionDetailTheme) -> Vec<Line<'static>> {
    let kv = |k: &'static str, v: String| {
        Line::from(vec![
            sp(format!("{k:<10}: "), theme.metadata_key),
            sp(v, theme.metadata_value),
        ])
    };
    let resume = crate::session::native_resume_command(&s.kind, &s.id)
        .ok()
        .map_or_else(
            || "-".into(),
            |c| {
                if c.args.is_empty() {
                    c.program
                } else {
                    format!("{} {}", c.program, c.args.join(" "))
                }
            },
        );
    vec![
        kv("Target", s.target()),
        kv("Agent", s.kind.to_string()),
        kv("SubAgent", s.is_subagent.to_string()),
        kv(
            "Parent session",
            s.parent_session_id.as_deref().unwrap_or("-").into(),
        ),
        kv("Title", s.title.as_deref().unwrap_or("(untitled)").into()),
        kv(
            "Project",
            s.project
                .as_deref()
                .map_or_else(|| "-".into(), |p| p.display().to_string()),
        ),
        kv("Started", s.started_at.as_deref().unwrap_or("-").into()),
        kv(
            "Updated",
            format!(
                "{} ({})",
                format_unix_timestamp(s.updated_at),
                format_age(s.updated_at, now_unix_secs())
            ),
        ),
        kv(
            "Tokens",
            s.tokens.map_or_else(|| "-".into(), |v| v.to_string()),
        ),
        kv("Cost", format_cost(s.cost_usd)),
        kv("Log file", s.path.display().to_string()),
        kv("Resume", resume),
        Line::from(""),
    ]
}

pub(crate) fn session_detail_content(
    detail: &SessionDetail,
    theme: SessionDetailTheme,
    scope: DetailScope,
) -> SessionDetailContent {
    let mut lines = detail_metadata_lines(&detail.session, theme);
    let usage = detail.model_usage();
    if !usage.is_empty() {
        lines.push(Line::from(bsp(
            format!("Model usage ({} models)", usage.len()),
            theme.conversation_header,
        )));
        for u in &usage {
            lines.push(Line::from(sp(
                format_model_usage_summary(u),
                theme.metadata_value,
            )));
            if let Some(t) = format_token_breakdown(u.tokens) {
                lines.push(Line::from(sp(format!("Tokens: {t}"), theme.metadata_value)));
            }
        }
        lines.push(Line::from(""));
    }
    let visible: Vec<(usize, &SessionMessage)> = detail
        .messages
        .iter()
        .enumerate()
        .filter(|(_, m)| scope.keeps(m.kind))
        .collect();
    let hidden = detail.hidden_message_count(scope);
    let hdr = if hidden > 0 {
        format!(
            "Conversation — {} shown ({}, {hidden} tool/system hidden — press S)",
            visible.len(),
            scope.label()
        )
    } else {
        format!("Conversation — {} shown ({})", visible.len(), scope.label())
    };
    lines.extend([
        Line::from(bsp(hdr, theme.conversation_header)),
        Line::from(""),
    ]);
    let (mut primary, mut starts) = (Vec::new(), Vec::new());
    for (idx, m) in &visible {
        starts.push((*idx, lines.len()));
        if matches!(
            m.kind,
            SessionMessageKind::User | SessionMessageKind::Assistant
        ) {
            primary.push(lines.len());
        }
        append_message_lines(m, theme, &mut lines);
    }
    if detail.messages.is_empty() {
        lines.push(Line::from(sp(
            "No persisted chat messages were found for this session.",
            theme.empty_text,
        )));
    } else if visible.is_empty() {
        lines.push(Line::from(sp(
            "No user or assistant messages in this scope. Press S to show everything.",
            theme.empty_text,
        )));
    }
    SessionDetailContent {
        lines,
        primary_line_indices: primary,
        message_starts: starts,
    }
}

fn append_message_lines(
    m: &SessionMessage,
    theme: SessionDetailTheme,
    lines: &mut Vec<Line<'static>>,
) {
    let mh = format_message_header(m, true);
    let is_tool = matches!(
        m.kind,
        SessionMessageKind::Skill | SessionMessageKind::ToolCall
    );
    let body_st = fg(msg_color(m.kind, theme, false));
    lines.push(Line::from(bsp(mh, msg_color(m.kind, theme, true))));
    if let Some(r) = m.metrics.response.as_ref() {
        if let Some(t) = format_token_breakdown(r.tokens) {
            lines.push(Line::from(Span::styled(format!("Tokens: {t}"), body_st)));
        }
        if let Some(s) = format_response_summary(r) {
            lines.push(Line::from(Span::styled(format!("Response: {s}"), body_st)));
        }
        if let Some(e) = r.error.as_ref() {
            lines.push(Line::from(sp(
                format!("Error: {}", format_metric_error(e)),
                theme.error_content,
            )));
        }
    }
    if is_tool {
        if let Some(t) = m.metrics.tool.as_ref() {
            if let Some(sum) = format_tool_summary(t) {
                lines.push(Line::from(Span::styled(format!("Tool: {sum}"), body_st)));
            }
            if let Some(e) = t.error.as_ref() {
                lines.push(Line::from(sp(
                    format!("Error: {}", format_metric_error(e)),
                    theme.error_content,
                )));
            }
        }
        lines.push(Line::from(Span::styled(
            TOOL_TOKEN_ACCOUNTING_NOTE,
            body_st,
        )));
    }
    lines.extend(
        m.content
            .split('\n')
            .map(|l| Line::styled(l.strip_suffix('\r').unwrap_or(l).to_owned(), body_st)),
    );
    lines.push(Line::from(""));
}

const fn msg_color(k: SessionMessageKind, t: SessionDetailTheme, hdr: bool) -> Color {
    match (k, hdr) {
        (SessionMessageKind::User, true) => t.user_header,
        (SessionMessageKind::User, false) => t.user_content,
        (SessionMessageKind::Assistant, true) => t.assistant_header,
        (SessionMessageKind::Assistant, false) => t.assistant_content,
        (SessionMessageKind::Skill, true) => t.skill_header,
        (SessionMessageKind::Skill, false) => t.skill_content,
        (SessionMessageKind::ToolCall, true) => t.tool_call_header,
        (SessionMessageKind::ToolCall, false) => t.tool_call_content,
        (SessionMessageKind::ToolResult, true) => t.tool_result_header,
        (SessionMessageKind::ToolResult, false) => t.tool_result_content,
        (SessionMessageKind::System, true) => t.system_header,
        (SessionMessageKind::System, false) => t.system_content,
        (SessionMessageKind::Error, true) => t.error_header,
        (SessionMessageKind::Error, false) => t.error_content,
    }
}

fn session_footer_line(width: u16, app: &SessionsApp) -> Line<'static> {
    if let Some(p) = app.search_in_progress.as_ref() {
        return Line::from(thinking_orb_spans(
            (p.started.elapsed().as_millis() / 80) as usize,
            &search_progress_text(p, app.sessions.len()),
        ));
    }
    if let Some(st) = app.status.as_ref() {
        return Line::from(Span::styled(st.text.clone(), st.style));
    }
    if app.mode == BrowserMode::Rename {
        return hints_line(width, "Enter:save|Esc:cancel", "Enter:save|Esc:cancel");
    }
    if app.mode == BrowserMode::Search {
        let act = if app.search_scope == SearchScope::Transcripts {
            "scan transcripts"
        } else {
            "apply filter"
        };
        let s = format!("Enter:{act}|Esc:clear");
        return hints_line(width, &s, &s);
    }
    if app.marked_count() > 0 {
        return hints_line(
            width,
            "d:delete marked|Space:mark|Esc:clear marks|Enter:details|q:quit",
            "d:delete|Space:mark|Esc:clear",
        );
    }
    hints_line(
        width,
        "Space:mark|/:filter|m:text|Enter:details|r:resume|R:handoff|d:delete|?:keys|q:quit",
        "/:filter|Enter:details|r:resume|R:handoff|d:delete|?:keys|q:quit",
    )
}

fn render_session_footer(frame: &mut Frame<'_>, area: Rect, app: &SessionsApp) {
    let line = session_footer_line(area.width, app);
    let sub = if app.include_subagents {
        "SubAgents on"
    } else {
        "SubAgents off"
    };
    let toggle = if app.mode == BrowserMode::Browse && app.search_in_progress.is_none() {
        themed_key_hints(&[("a", sub)], UI.violet, UI.text_soft, UI.grid)
    } else {
        Line::styled(sub, fg(UI.muted))
    };
    frame.render_widget(
        Paragraph::new(vec![line, toggle]).alignment(Alignment::Center),
        area,
    );
}

pub(crate) fn search_progress_text(progress: &InProgressSearch, total: usize) -> String {
    format!(
        "Scanning transcripts — {}/{} scanned, {} match{} (Esc cancel)",
        progress.cursor.min(total),
        total,
        progress.hits.len(),
        if progress.hits.len() == 1 { "" } else { "es" }
    )
}

fn render_fork_confirm(frame: &mut Frame<'_>, app: &SessionsApp) {
    if app.mode != BrowserMode::ConfirmFork {
        return;
    }
    let Some((idx, msg)) = app
        .selected_message
        .and_then(|i| Some((i, app.detail.as_ref()?.messages.get(i)?)))
    else {
        return;
    };
    let area = centered_rect(frame.area(), 88, 12);
    frame.render_widget(Clear, area);
    let mode = if app.native_fork {
        "Native fork: preserve provider history"
    } else {
        "Context fork: prefix handoff into a fresh chat"
    };
    let preview: String = msg
        .content
        .chars()
        .take(100)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let scope_line = if app.native_fork {
        "Through the selected completed turn; later turns are excluded.".into()
    } else {
        format!(
            "Includes messages 1–{}; later messages are excluded.",
            idx + 1
        )
    };
    let lines = vec![
        Line::from(format!("Message {} · {}", idx + 1, msg.kind.label())),
        Line::styled(mode, fg(UI.violet)),
        Line::from(scope_line),
        Line::from("The original session and workspace files are unchanged."),
        Line::from(preview),
        Line::default(),
    ];
    let block = panel_block(panel_title("Fork from selected message", None, true), true);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), parts[0]);
    frame.render_widget(
        Paragraph::new(hints_line(
            parts[1].width,
            "y:fork|F:use context|n/Esc:back",
            "y:fork|F:context|Esc:back",
        )),
        parts[1],
    );
}

fn render_delete_confirm(frame: &mut Frame<'_>, app: &SessionsApp) {
    if app.mode != BrowserMode::ConfirmDelete || app.confirm_delete_targets.is_empty() {
        return;
    }
    let targets = &app.confirm_delete_targets;
    let (count, batch) = (targets.len(), targets.len() > 1);
    let mut lines = vec![
        Line::from(bsp(
            if batch {
                format!("MOVE {count} SESSIONS TO TRASH")
            } else {
                "MOVE THIS SESSION TO TRASH".into()
            },
            UI.danger,
        )),
        Line::from(""),
    ];
    for t in targets.iter().take(5) {
        lines.push(Line::from(sp(t.target(), UI.text)));
    }
    if count > 5 {
        lines.push(Line::from(sp(
            format!("… and {} more", count - 5),
            UI.muted,
        )));
    }
    if !batch && let Some(t) = targets[0].title.as_deref() {
        lines.push(Line::from(sp(t, UI.muted)));
    }
    let what = if batch {
        format!("all {count} sessions")
    } else {
        "this session".into()
    };
    lines.extend([
        Line::from(""),
        Line::from(sp(
            "Native session files move to the mena trash. Restore with `mena ss restore`.",
            UI.amber,
        )),
        Line::from(""),
        Line::from(vec![
            sp("Press ", UI.muted),
            bsp("y", UI.danger),
            sp(format!("  move {what} to trash"), UI.text),
        ]),
        Line::from(vec![
            sp("Press ", UI.muted),
            bsp("n", UI.success),
            sp(" or ", UI.muted),
            bsp("Esc", UI.success),
            sp("  keep everything, nothing is deleted", UI.text),
        ]),
    ]);
    render_modal(
        frame,
        72,
        u16::try_from(lines.len() + 4).unwrap_or(u16::MAX),
        panel_title(
            "Confirm deletion",
            Some("restore with mena ss restore".into()),
            true,
        ),
        UI.danger,
        lines,
        Alignment::Center,
    );
}

pub(crate) fn session_columns(width: u16) -> Vec<Column<SessionColumn>> {
    let col = |kind, label, constraint| Column {
        kind,
        label,
        constraint,
    };
    let mut cols = vec![
        col(SessionColumn::Marked, "", Constraint::Length(1)),
        col(SessionColumn::Target, "Target", Constraint::Length(20)),
        col(SessionColumn::Active, "", Constraint::Length(1)),
        col(SessionColumn::Type, "Type", Constraint::Length(10)),
    ];
    if width >= 120 {
        cols.extend([
            col(SessionColumn::Agent, "Agent", Constraint::Length(12)),
            col(SessionColumn::Project, "Project", Constraint::Length(14)),
            col(SessionColumn::Title, "Title / summary", Constraint::Min(18)),
            col(SessionColumn::Updated, "Updated", Constraint::Length(11)),
        ]);
    } else {
        cols.push(col(
            SessionColumn::Title,
            "Title / summary",
            Constraint::Min(if width >= 80 { 18 } else { 12 }),
        ));
    }
    cols
}

#[cfg(test)]
pub(crate) fn session_cell(
    session: &AgentSession,
    column: SessionColumn,
    app: &SessionsApp,
) -> Cell<'static> {
    session_cell_with_short(session, &session.short_target(), column, app)
}

fn session_cell_with_short(
    s: &AgentSession,
    short: &str,
    col: SessionColumn,
    app: &SessionsApp,
) -> Cell<'static> {
    match col {
        SessionColumn::Marked => Cell::from(if app.marked_targets.contains(&s.target()) {
            bsp("◆", UI.amber)
        } else {
            sp("·", UI.grid)
        }),
        SessionColumn::Active => {
            if app.active_targets.contains(&s.target()) {
                Cell::from(sp("●", UI.success))
            } else {
                Cell::from("")
            }
        }
        SessionColumn::Type => Cell::from(if s.is_subagent {
            bsp("[SubAgent]", UI.violet)
        } else {
            sp("-", UI.muted)
        }),
        SessionColumn::Agent => {
            let c = match s.kind {
                crate::process::AgentKind::ClaudeCode => UI.amber,
                crate::process::AgentKind::OhMyPi
                | crate::process::AgentKind::GeminiCli
                | crate::process::AgentKind::OpenCode => UI.cyan,
                crate::process::AgentKind::Pi => UI.violet,
                crate::process::AgentKind::Codex => UI.success,
                crate::process::AgentKind::Grok => UI.text_soft,
                crate::process::AgentKind::Antigravity => UI.signal,
                _ => UI.text,
            };
            Cell::from(sp(s.kind.to_string(), c))
        }
        SessionColumn::Updated => {
            let now = now_unix_secs();
            let age = now.saturating_sub(s.updated_at);
            let st = if age < 3600 {
                bold(UI.success)
            } else if age < 86400 {
                fg(UI.amber)
            } else if age < 7 * 86400 {
                fg(UI.text)
            } else {
                fg(UI.muted)
            };
            Cell::from(Span::styled(format_age(s.updated_at, now), st))
        }
        SessionColumn::Target => Cell::from(sp(short, UI.signal)),
        SessionColumn::Project => {
            let label = s
                .project
                .as_deref()
                .map_or_else(|| "-".to_owned(), view_project_label);
            Cell::from(sp(
                label.clone(),
                if label == "-" { UI.muted } else { UI.text_soft },
            ))
        }
        SessionColumn::Title => {
            let title = s.title.as_deref().unwrap_or("(untitled)").to_owned();
            let st = fg(if s.title.is_none() { UI.muted } else { UI.text });
            app.search_snippets.get(&s.target()).map_or_else(
                || Cell::from(Span::styled(title.clone(), st)),
                |snip| {
                    Cell::from(Text::from(vec![
                        Line::styled(title.clone(), st),
                        Line::styled(format!("↳ {snip}"), fg(UI.muted)),
                    ]))
                },
            )
        }
    }
}
