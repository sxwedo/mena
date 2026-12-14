use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::AgentKind;
use anyhow::Result;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::widgets::Cell;

use super::launcher::{
    AgentLauncherItem, draw_agent_selector, draw_continuation_selector, draw_mode_selector,
};
use super::mcp::{
    McpAction, McpApp, McpFocus, draw_mcp, handle_event as handle_mcp_event,
    handle_key as handle_mcp_key,
};
use super::memory::MemoriesApp;
use super::session::*;
use super::skill::{SkillRow, SkillsApp, draw_skills};
use super::widgets::*;
use crate::continuation::{ContinuationMethod, ContinuationTarget};
use crate::mcp::{McpRegistration, McpSourceFormat, McpTimeouts, McpToolPolicy, McpTransport};
use crate::session::{
    AgentSession, DeletionSummary, DetailScope, ResponseMetrics, SessionDetail, SessionMessage,
    SessionMessageKind, SessionMessageMetrics, TokenUsage,
};
use crate::settings::{ConfigColor, SessionDetailColorSettings};

#[test]
fn mcp_browser_groups_clients_and_centers_action_hints() {
    let codex = fixture_mcp_registration("codegraph");
    let mut claude = fixture_mcp_registration("docs");
    claude.provider = "claude".to_owned();
    claude.selector = "claude:user:docs".to_owned();
    let mut app = McpApp::new(vec![claude, codex]);
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test terminal");

    terminal
        .draw(|frame| draw_mcp(frame, &mut app))
        .expect("draw MCP browser");

    let screen = buffer_text(terminal.backend().buffer(), 120, 24);
    assert!(screen.contains("mena · MCP"));
    assert!(screen.contains("codegraph"));
    assert!(screen.contains("claude · 1"));
    assert!(screen.contains("codex · 1"));
    assert!(screen.contains("Runtime metadata: not probed"));
    assert!(screen.contains("[p] probe"));
    assert!(screen.contains("[d] delete"));
    assert!(screen.contains("[Enter] focus"));
    assert!(screen.contains("[q] back"));
    let footer = screen.lines().last().expect("footer line");
    let left_padding = footer.len() - footer.trim_start().len();
    let right_padding = footer.len() - footer.trim_end().len();
    assert!(left_padding.abs_diff(right_padding) <= 1);
}

#[test]
fn mcp_browser_renders_explicit_delete_confirmation() {
    let mut app = McpApp::new(vec![fixture_mcp_registration("codegraph")]);
    app.begin_delete();
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).expect("test terminal");

    terminal
        .draw(|frame| draw_mcp(frame, &mut app))
        .expect("draw MCP delete confirmation");

    let screen = buffer_text(terminal.backend().buffer(), 110, 28);
    assert!(screen.contains("Delete registration"));
    assert!(screen.contains("codex:user:codegraph"));
    assert!(screen.contains("/Users/test/.codex/config.toml"));
    assert!(screen.contains("[y] delete permanently"));
    assert!(screen.contains("[n/Esc] cancel"));
}

#[test]
fn primary_tuis_share_the_calm_console_language() {
    let items = vec![AgentLauncherItem {
        kind: AgentKind::Codex,
        installed: true,
        session_count: 1,
        latest_session_id: Some("session-id".to_owned()),
        latest_session_title: Some("Calm console".to_owned()),
    }];
    let mut agent_terminal = Terminal::new(TestBackend::new(100, 18)).expect("agent terminal");
    agent_terminal
        .draw(|frame| draw_agent_selector(frame, &items, 0, 0))
        .expect("draw agent launcher");
    let agent_screen = buffer_text(agent_terminal.backend().buffer(), 100, 18);
    assert!(agent_screen.contains("mena · Agents"));
    assert!(agent_screen.contains("Available agents"));
    assert!(agent_screen.contains("Ready"));

    let options = [((), "Start a new session".to_owned())];
    agent_terminal
        .draw(|frame| draw_mode_selector(frame, &AgentKind::Codex, &options, 0, 0))
        .expect("draw mode selector");
    let mode_screen = buffer_text(agent_terminal.backend().buffer(), 100, 18);
    assert!(mode_screen.contains("Launch mode"));
    assert!(mode_screen.contains("Options"));

    let skill = crate::skill::AgentSkill {
        name: "calm-ui".to_owned(),
        provider: "test".to_owned(),
        scope: "workspace".to_owned(),
        path: PathBuf::from("/tmp/calm-ui/SKILL.md"),
        location: "workspace".to_owned(),
        is_symlink: false,
        description: Some("Shared terminal interface".to_owned()),
        triggers: vec!["ui".to_owned()],
        valid: true,
        children: Vec::new(),
    };
    let mut skills_app = SkillsApp::new(vec![skill.clone()]);
    skills_app.current_detail = Some(crate::skill::SkillDetail {
        skill,
        content: "# Calm UI\nComfort before decoration.".to_owned(),
        extra: BTreeMap::new(),
    });
    let mut skill_terminal = Terminal::new(TestBackend::new(100, 24)).expect("skill terminal");
    skill_terminal
        .draw(|frame| draw_skills(frame, &skills_app))
        .expect("draw skills");
    let skill_screen = buffer_text(skill_terminal.backend().buffer(), 100, 24);
    assert!(skill_screen.contains("mena · Skills"));
    assert!(skill_screen.contains("Skills"));
    assert!(skill_screen.contains("Preview"));

    let mut sessions_app = SessionsApp::new(vec![fixture_session()], BTreeSet::new());
    let mut session_terminal = Terminal::new(TestBackend::new(100, 18)).expect("session terminal");
    session_terminal
        .draw(|frame| draw_sessions(frame, &mut sessions_app, 0))
        .expect("draw sessions");
    let session_screen = buffer_text(session_terminal.backend().buffer(), 100, 18);
    assert!(session_screen.contains("mena · Sessions"));
    assert!(session_screen.contains("All sessions"));
}

#[test]
fn narrow_two_pane_browsers_stack_list_above_detail() {
    let mut mcp_app = McpApp::new(vec![fixture_mcp_registration("codegraph")]);
    let mut mcp_terminal = Terminal::new(TestBackend::new(80, 28)).expect("MCP terminal");
    mcp_terminal
        .draw(|frame| draw_mcp(frame, &mut mcp_app))
        .expect("draw narrow MCP browser");
    let mcp_buffer = mcp_terminal.backend().buffer();
    let list_y = find_text(mcp_buffer, 80, 28, "1 visible · 1 total")
        .expect("registration list")
        .1;
    let detail_y = find_text(mcp_buffer, 80, 28, "Details")
        .expect("registration details")
        .1;
    assert!(detail_y > list_y, "detail must stack below list");

    let skill = crate::skill::AgentSkill {
        name: "narrow".to_owned(),
        provider: "test".to_owned(),
        scope: "workspace".to_owned(),
        path: PathBuf::from("/tmp/narrow/SKILL.md"),
        location: "workspace".to_owned(),
        is_symlink: false,
        description: None,
        triggers: Vec::new(),
        valid: true,
        children: Vec::new(),
    };
    let skills_app = SkillsApp::new(vec![skill]);
    let mut skill_terminal = Terminal::new(TestBackend::new(80, 28)).expect("skill terminal");
    skill_terminal
        .draw(|frame| draw_skills(frame, &skills_app))
        .expect("draw narrow skill browser");
    let skill_buffer = skill_terminal.backend().buffer();
    let tree_y = find_text(skill_buffer, 80, 28, "1 items")
        .expect("skill list")
        .1;
    let source_y = find_text(skill_buffer, 80, 28, "Preview")
        .expect("skill preview")
        .1;
    assert!(source_y > tree_y, "source must stack below tree");
}

#[test]
fn session_layout_displays_titles_and_filters_by_them() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session], BTreeSet::default());
    app.query = "rendering".to_owned();
    app.recompute_filter();
    assert_eq!(app.filtered.len(), 1);

    let mut terminal = Terminal::new(TestBackend::new(100, 18)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw sessions");
    let screen = buffer_text(terminal.backend().buffer(), 100, 18);
    assert!(screen.contains("Fix terminal rendering"));
    assert!(screen.contains("[r] resume"));
    assert!(screen.contains("[R] handoff"));
    assert!(screen.contains("[d] delete"));
    assert!(screen.lines().all(|line| line.chars().count() == 100));
}

#[test]
fn session_target_is_first_and_visible_at_eighty_columns() {
    let mut session = fixture_session();
    session.id = "019fbd66-e95f-7dd2-b9b4-37a27a61c272".to_owned();
    let target = session.target();
    let short = session.short_target();
    let mut app = SessionsApp::new(vec![session], BTreeSet::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");

    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw sessions");

    let screen = buffer_text(terminal.backend().buffer(), 80, 24);
    // The list shows the short target; the full target is reserved for
    // details, exports, and JSON output.
    assert_eq!(short, "codex:019fbd66");
    assert!(screen.contains(&short));
    assert!(!screen.contains(&target));
    // Column 0 is the narrow mark column; Target remains the first labeled one.
    assert_eq!(
        session_columns(80).first().map(|column| column.label),
        Some("")
    );
    assert_eq!(
        session_columns(80).get(1).map(|column| column.label),
        Some("Target")
    );
}

#[test]
fn continuation_selector_distinguishes_native_import_from_handoff() {
    let source = fixture_session();
    let options = vec![
        ContinuationTarget {
            kind: AgentKind::OhMyPi,
            method: ContinuationMethod::NativeImport,
        },
        ContinuationTarget {
            kind: AgentKind::ClaudeCode,
            method: ContinuationMethod::Handoff,
        },
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");

    terminal
        .draw(|frame| draw_continuation_selector(frame, &source, &options, 0))
        .expect("draw continuation selector");

    let screen = buffer_text(terminal.backend().buffer(), 80, 24);
    assert!(screen.contains("Continue codex:session-id with"));
    assert!(screen.contains("Oh My Pi · native import"));
    assert!(screen.contains("Claude Code · handoff to a new session"));
}

#[test]
fn detail_navigation_scrolls_without_changing_the_selected_session() {
    let first = fixture_session();
    let mut second = first.clone();
    second.id = "second-session".to_owned();
    let mut app = SessionsApp::new(vec![first.clone(), second], BTreeSet::default());
    app.open_detail(SessionDetail {
        session: first,
        messages: vec![SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "line\n".repeat(40),
        }],
    });
    app.detail_max_scroll = 20;
    let selected = app.table_state.selected();

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        None,
        None,
    );

    assert_eq!(app.table_state.selected(), selected);
    assert_eq!(app.detail_scroll, 1);
    assert_eq!(app.mode, BrowserMode::Detail);
}

#[test]
fn detail_resume_requests_the_same_selected_session_as_the_outer_list() {
    let first = fixture_session();
    let mut second = first.clone();
    second.id = "second-session".to_owned();
    let mut app = SessionsApp::new(vec![first.clone(), second], BTreeSet::default());
    app.open_detail(SessionDetail {
        session: first.clone(),
        messages: Vec::new(),
    });

    let action = handle_detail_event(
        &mut app,
        &Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        None,
        None,
    );

    assert_eq!(action, DetailAction::Resume);
    assert_eq!(app.selected_session(), Some(&first));
}

#[test]
fn detail_continue_with_requests_the_same_selected_session_as_the_outer_list() {
    let first = fixture_session();
    let mut second = first.clone();
    second.id = "second-session".to_owned();
    let mut app = SessionsApp::new(vec![first.clone(), second], BTreeSet::default());
    app.open_detail(SessionDetail {
        session: first.clone(),
        messages: Vec::new(),
    });

    let action = handle_detail_event(
        &mut app,
        &Event::Key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT)),
        None,
        None,
    );

    assert_eq!(action, DetailAction::ContinueWith);
    assert_eq!(app.selected_session(), Some(&first));
}

#[test]
fn browse_continue_with_returns_the_selected_session() {
    let first = fixture_session();
    let mut second = first.clone();
    second.id = "second-session".to_owned();
    let app = SessionsApp::new(vec![first.clone(), second], BTreeSet::default());

    let action =
        session_action_for_key(&app, KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT));

    assert_eq!(action, Some(SessionBrowserResult::ContinueWith(first)));
}

#[test]
fn detail_mode_renders_complete_metadata_and_chat_in_a_popup() {
    let mut session = fixture_session();
    session.started_at = Some("2026-08-01T01:02:03Z".to_owned());
    session.cost_usd = Some(1.25);
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: vec![
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::User,
                timestamp: Some("2026-08-01T01:02:04Z".to_owned()),
                model: None,
                metrics: SessionMessageMetrics::default(),
                content: "complete first question".to_owned(),
            },
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::Assistant,
                timestamp: Some("2026-08-01T01:02:05Z".to_owned()),
                model: Some("gpt-5.5".to_owned()),
                metrics: SessionMessageMetrics::default(),
                content: "complete first answer".to_owned(),
            },
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::Assistant,
                timestamp: Some("2026-08-01T01:02:06Z".to_owned()),
                model: Some("gpt-5.6".to_owned()),
                metrics: SessionMessageMetrics {
                    response: Some(ResponseMetrics {
                        duration_ms: Some(125_450),
                        time_to_first_token_ms: Some(400),
                        cost_usd: Some(0.42),
                        finish_reason: Some("stop".to_owned()),
                        retry_count: Some(2),
                        tokens: TokenUsage {
                            total: Some(123_456),
                            input: Some(100_000),
                            output: Some(23_456),
                            cache_read: Some(80_000),
                            cache_write: Some(500),
                            cache_write_5m: Some(400),
                            cache_write_1h: Some(100),
                            reasoning: Some(456),
                            tool: Some(100),
                        },
                        ..ResponseMetrics::default()
                    }),
                    ..SessionMessageMetrics::default()
                },
                content: "complete second answer".to_owned(),
            },
        ],
    });
    let mut terminal = Terminal::new(TestBackend::new(140, 50)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    let screen = buffer_text(terminal.backend().buffer(), 140, 50);
    for expected in [
        "Session details",
        "Started",
        "2026-08-01T01:02:03Z",
        "Tokens",
        "125500000",
        "Cost",
        "$1.2500",
        // The metadata tail carries the copyable native resume command.
        "codex resume session-id",
        "Conversation — 3 shown (conversation only)",
        "Model usage (1 models)",
        "gpt-5.6 · 1 responses · duration 2m 05.5s · avg TTFT 400ms",
        "ASSISTANT · gpt-5.5",
        "ASSISTANT · gpt-5.6 · 2m 05.5s · 123,456 tokens · $0.4200",
        "input 100,000 · output 23,456 · cache read 80,000 · cache write 500 (5m 400 · 1h 100)",
        "Response: status completed · stop reason stop · TTFT 400ms · retries 2",
        "complete first question",
        "complete first answer",
        "complete second answer",
        "[Shift+↑/↓] msg",
        "[s] chat",
        "[S] all",
        "[c] copy",
        "[r] resume",
        "[R] handoff",
        "[x] export",
        "[Esc] close",
    ] {
        assert!(screen.contains(expected), "missing {expected:?}\n{screen}");
    }
    for redundant_hint in ["↑/↓ scroll", "PgUp/PgDn page", "Home/End jump"] {
        assert!(
            !screen.contains(redundant_hint),
            "redundant detail hint remained: {redundant_hint:?}\n{screen}"
        );
    }
}

#[test]
fn detail_preview_defaults_to_conversation_only_and_hides_tool_messages() {
    let session = fixture_session();
    let messages = vec![
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "visible user question".to_owned(),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::ToolCall,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "hidden tool call body".to_owned(),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::ToolResult,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "hidden tool result body".to_owned(),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::Assistant,
            timestamp: None,
            model: Some("gpt-5.5".to_owned()),
            metrics: SessionMessageMetrics::default(),
            content: "visible assistant answer".to_owned(),
        },
    ];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    assert_eq!(app.preview_scope, DetailScope::Conversation);

    let mut terminal = Terminal::new(TestBackend::new(80, 30)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw conversation-only details");

    let screen = buffer_text(terminal.backend().buffer(), 80, 30);
    assert!(screen.contains("visible user question"));
    assert!(screen.contains("visible assistant answer"));
    assert!(screen.contains("2 tool/system hidden"));
    assert!(
        !screen.contains("hidden tool call body"),
        "tool calls must be hidden in the default preview\n{screen}"
    );
    assert!(
        !screen.contains("hidden tool result body"),
        "tool results must be hidden in the default preview\n{screen}"
    );
}

#[test]
fn detail_search_finds_lines_and_navigates_with_n_and_n() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: vec![
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::User,
                timestamp: None,
                model: None,
                metrics: SessionMessageMetrics::default(),
                content: "alpha needle one".to_owned(),
            },
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::Assistant,
                timestamp: None,
                model: None,
                metrics: SessionMessageMetrics::default(),
                content: "beta plain".to_owned(),
            },
            SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::User,
                timestamp: None,
                model: None,
                metrics: SessionMessageMetrics::default(),
                content: "gamma needle two".to_owned(),
            },
        ],
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details so the layout exists");

    // `/` opens the search box and typing is incremental.
    app.begin_detail_search();
    assert_eq!(app.mode, BrowserMode::DetailSearch);
    for character in "needle".chars() {
        app.append_detail_search(character);
    }
    let search = app.detail_search.as_ref().expect("search state");
    assert_eq!(search.match_lines.len(), 2);
    let first = search.match_lines[0];
    let second = search.match_lines[1];
    assert_ne!(first, second);

    // The focused match is scrolled into view and `n`/`N` wrap around.
    let scroll_before = app.detail_scroll;
    app.step_detail_match(true);
    assert_eq!(app.detail_search.as_ref().expect("search").cursor, 1);
    app.step_detail_match(true);
    assert_eq!(app.detail_search.as_ref().expect("search").cursor, 0);
    app.step_detail_match(false);
    assert_eq!(
        app.detail_search.as_ref().expect("search").cursor,
        app.detail_search
            .as_ref()
            .expect("search")
            .match_lines
            .len()
            - 1
    );
    let _ = (scroll_before, first, second);

    // Enter commits (search stays, mode returns to Detail); Esc cancels.
    app.commit_detail_search();
    assert_eq!(app.mode, BrowserMode::Detail);
    assert!(app.detail_search.is_some());
    app.begin_detail_search();
    app.cancel_detail_search();
    assert_eq!(app.mode, BrowserMode::Detail);
    assert!(app.detail_search.is_none());
}

#[test]
fn detail_search_renders_query_and_match_count_in_the_footer() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: vec![SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "the needle in the haystack".to_owned(),
        }],
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");
    app.begin_detail_search();
    app.append_detail_search('e');
    app.append_detail_search('e');

    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw search footer");
    let screen = buffer_text(terminal.backend().buffer(), 120, 30);
    assert!(screen.contains("/ee▌"));
    assert!(screen.contains("1 match"));
    assert!(screen.contains("Enter keep"));
    assert!(screen.contains("Esc cancel"));
}

#[test]
fn shift_p_reveals_all_messages_and_p_returns_to_conversation_only() {
    let session = fixture_session();
    let messages = vec![
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "conv user content".to_owned(),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::ToolCall,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "full-only tool content".to_owned(),
        },
    ];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });

    // S (uppercase) switches to the complete preview.
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE),
        None,
        None,
    );
    assert_eq!(app.preview_scope, DetailScope::All);
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw complete details");
    let complete = buffer_text(terminal.backend().buffer(), 80, 30);
    assert!(
        complete.contains("full-only tool content"),
        "S must reveal tool messages\n{complete}"
    );
    assert!(complete.contains("(complete)"));

    // s returns to the conversation-only preview.
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        None,
        None,
    );
    assert_eq!(app.preview_scope, DetailScope::Conversation);
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw conversation details again");
    let conv = buffer_text(terminal.backend().buffer(), 80, 30);
    assert!(
        !conv.contains("full-only tool content"),
        "p must re-hide tool messages\n{conv}"
    );
}

#[test]
fn detail_messages_color_headers_and_bodies_by_primary_or_supporting_kind() {
    let session = fixture_session();
    let kinds = [
        (
            SessionMessageKind::User,
            Color::Rgb(0xd3, 0xaa, 0x6e),
            Color::Rgb(0xe1, 0xe6, 0xeb),
        ),
        (
            SessionMessageKind::Assistant,
            Color::Rgb(0x7c, 0xa7, 0xd9),
            Color::Rgb(0xe1, 0xe6, 0xeb),
        ),
        (
            SessionMessageKind::Skill,
            Color::Rgb(0xa9, 0x9b, 0xcb),
            Color::Rgb(0xa8, 0xb0, 0xba),
        ),
        (
            SessionMessageKind::ToolCall,
            Color::Rgb(0x79, 0xb8, 0xc7),
            Color::Rgb(0xa8, 0xb0, 0xba),
        ),
        (
            SessionMessageKind::ToolResult,
            Color::Rgb(0x79, 0xb8, 0xc7),
            Color::Rgb(0xa8, 0xb0, 0xba),
        ),
        (
            SessionMessageKind::System,
            Color::Rgb(0x73, 0x7d, 0x89),
            Color::Rgb(0x73, 0x7d, 0x89),
        ),
        (
            SessionMessageKind::Error,
            Color::Rgb(0xd9, 0x7b, 0x84),
            Color::Rgb(0xd9, 0x7b, 0x84),
        ),
    ];
    let messages = kinds
        .iter()
        .enumerate()
        .map(|(index, (kind, _, _))| SessionMessage {
            fork_point: None,
            kind: *kind,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: format!("plain-body-{index}"),
        })
        .collect();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    app.preview_scope = DetailScope::All;
    let mut terminal = Terminal::new(TestBackend::new(100, 45)).expect("test terminal");

    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    let buffer = terminal.backend().buffer();
    for (index, (kind, expected_header, expected_body)) in kinds.iter().enumerate() {
        let header_position = find_text(buffer, 100, 45, kind.label()).expect("message header");
        let header = buffer.cell(header_position).expect("header cell");
        assert_eq!(header.fg, *expected_header, "{} header color", kind.label());
        assert!(
            header.modifier.contains(Modifier::BOLD),
            "{} header should be bold",
            kind.label()
        );

        let body = format!("plain-body-{index}");
        let body_position = find_text(buffer, 100, 45, &body).expect("message body");
        let body_cell = buffer.cell(body_position).expect("body cell");
        assert_eq!(body_cell.fg, *expected_body, "{body} foreground");
        assert!(!body_cell.modifier.contains(Modifier::BOLD), "{body} bold");
    }
}

#[test]
fn detail_theme_can_customize_every_text_surface_independently() {
    let session = fixture_session();
    let colors = SessionDetailColorSettings {
        border: ConfigColor::Red,
        popup_title: ConfigColor::Blue,
        metadata_key: ConfigColor::Magenta,
        metadata_value: ConfigColor::Yellow,
        conversation_header: ConfigColor::LightBlue,
        status_success: ConfigColor::LightCyan,
        footer_key: ConfigColor::White,
        footer_text: ConfigColor::Gray,
        user_header: ConfigColor::Rgb(1, 2, 3),
        user_content: ConfigColor::Indexed(123),
        ..SessionDetailColorSettings::default()
    };
    let mut app = SessionsApp::new_with_detail_theme(
        vec![session.clone()],
        BTreeSet::default(),
        BTreeSet::default(),
        SessionDetailTheme::from(&colors),
    );
    app.open_detail(SessionDetail {
        session,
        messages: vec![SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "custom user content".to_owned(),
        }],
    });
    app.detail_status = Some(StatusMessage::success("custom status".to_owned()));
    let mut terminal = Terminal::new(TestBackend::new(140, 35)).expect("test terminal");

    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw custom details");

    let buffer = terminal.backend().buffer();
    for (text, expected) in [
        ("Session details", Color::Blue),
        ("Target", Color::Magenta),
        ("codex:session-id", Color::Yellow),
        (
            "Conversation — 1 shown (conversation only)",
            Color::LightBlue,
        ),
        ("USER", Color::Rgb(1, 2, 3)),
        ("custom user content", Color::Indexed(123)),
        ("custom status", Color::LightCyan),
        ("Shift+↑/↓", Color::White),
        ("copy", Color::Gray),
    ] {
        let position = find_text(buffer, 140, 35, text).expect("configured text");
        assert_eq!(buffer.cell(position).expect("configured cell").fg, expected);
    }
    assert_eq!(buffer.cell((2, 1)).expect("popup border").fg, Color::Red);
}

#[test]
fn detail_metadata_keys_use_calm_focus_blue() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");

    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    let buffer = terminal.backend().buffer();
    for key in ["Target", "Agent", "Title", "Project"] {
        let position = find_text(buffer, 100, 30, key).expect("metadata key");
        assert_eq!(
            buffer.cell(position).expect("metadata cell").fg,
            Color::Rgb(0x7c, 0xa7, 0xd9),
            "{key} color"
        );
    }
}

#[test]
fn detail_mode_can_scroll_to_the_last_chat_message() {
    let session = fixture_session();
    let messages = (0..40)
        .map(|index| SessionMessage {
            fork_point: None,
            kind: if index % 2 == 0 {
                SessionMessageKind::User
            } else {
                SessionMessageKind::Assistant
            },
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: format!("complete message number {index}"),
        })
        .collect();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    let selected = app.table_state.selected();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        None,
        None,
    );
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw scrolled details");

    let screen = buffer_text(terminal.backend().buffer(), 80, 24);
    assert!(screen.contains("complete message number 39"));
    assert_eq!(app.table_state.selected(), selected);
    assert!(app.detail_scroll > 0);
}

#[test]
fn detail_end_reaches_content_after_word_wrapped_lines() {
    let session = fixture_session();
    let wrapped = "aaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbb cccccccccccccccc\n".repeat(20);
    let messages = vec![SessionMessage {
        fork_point: None,
        kind: SessionMessageKind::Assistant,
        timestamp: None,
        model: Some("gpt-5.6".to_owned()),
        metrics: SessionMessageMetrics::default(),
        content: format!("{wrapped}FINAL DETAIL CONTENT"),
    }];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    let mut terminal = Terminal::new(TestBackend::new(36, 18)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        None,
        None,
    );
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw end of details");

    let screen = buffer_text(terminal.backend().buffer(), 36, 18);
    assert!(
        screen.contains("FINAL DETAIL CONTENT"),
        "End must expose the actual final detail content\n{screen}"
    );
}

#[test]
fn detail_reflows_and_keeps_the_end_reachable_after_terminal_resize() {
    let session = fixture_session();
    let wrapped = "aaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbb cccccccccccccccc\n".repeat(20);
    let messages = vec![SessionMessage {
        fork_point: None,
        kind: SessionMessageKind::Assistant,
        timestamp: None,
        model: Some("gpt-5.6".to_owned()),
        metrics: SessionMessageMetrics::default(),
        content: format!("{wrapped}FINAL CONTENT AFTER RESIZE"),
    }];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw wide details");
    let wide_max_scroll = app.detail_max_scroll;

    terminal.backend_mut().resize(36, 18);
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw narrow details");
    assert!(app.detail_max_scroll > wide_max_scroll);
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        None,
        None,
    );
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw resized detail end");

    let screen = buffer_text(terminal.backend().buffer(), 36, 18);
    assert!(screen.contains("FINAL CONTENT AFTER RESIZE"));
}

#[test]
fn detail_scrolling_reaches_content_beyond_u16_scroll_range() {
    let session = fixture_session();
    let mut content = "complete detail line\n".repeat(66_000);
    content.push_str("ABSOLUTE FINAL DETAIL LINE");
    let messages = vec![SessionMessage {
        fork_point: None,
        kind: SessionMessageKind::Assistant,
        timestamp: None,
        model: Some("gpt-5.6".to_owned()),
        metrics: SessionMessageMetrics::default(),
        content,
    }];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    for _ in 0..7_000 {
        handle_detail_key(
            &mut app,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            None,
            None,
        );
    }
    assert_eq!(app.detail_scroll, app.detail_max_scroll);
    assert!(app.detail_scroll > usize::from(u16::MAX));
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw end of details");

    let screen = buffer_text(terminal.backend().buffer(), 80, 24);
    assert!(
        screen.contains("ABSOLUTE FINAL DETAIL LINE"),
        "details beyond the u16 range must remain reachable"
    );
}

#[test]
fn shift_arrows_jump_between_user_and_assistant_messages_skipping_tools() {
    let session = fixture_session();
    let messages = vec![
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::User,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "first user message".to_owned(),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::ToolCall,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "tool detail\n".repeat(15),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::ToolResult,
            timestamp: None,
            model: None,
            metrics: SessionMessageMetrics::default(),
            content: "tool result\n".repeat(15),
        },
        SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::Assistant,
            timestamp: None,
            model: Some("gpt-5.5".to_owned()),
            metrics: SessionMessageMetrics::default(),
            content: "assistant answer".to_owned(),
        },
    ];
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail { session, messages });
    app.preview_scope = DetailScope::All;
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw details");

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
        None,
        None,
    );
    let first_user_scroll = app.detail_scroll;
    assert!(first_user_scroll > 1, "should jump past metadata");

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
        None,
        None,
    );
    let assistant_scroll = app.detail_scroll;
    assert!(
        assistant_scroll > first_user_scroll + 10,
        "should skip tool messages"
    );

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT),
        None,
        None,
    );
    assert_eq!(app.detail_scroll, first_user_scroll);
}

#[test]
fn detail_scroll_bursts_are_coalesced_and_key_repeats_do_not_keep_scrolling() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });
    app.detail_max_scroll = 200;
    let mut events = vec![Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ))];
    events.extend((0..100).map(|_| {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ))
    }));
    events.extend((0..100).map(|_| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    }));

    for event in coalesce_detail_events(events) {
        handle_detail_event(&mut app, &event, None, None);
    }

    assert_eq!(
        app.detail_scroll, 4,
        "one key press and one three-line wheel step should be applied"
    );
}

#[test]
fn alternate_scroll_arrow_bursts_are_coalesced() {
    let events = (0..64).map(|_| Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));

    let coalesced = coalesce_detail_events(events);

    assert_eq!(coalesced.len(), 1);
    assert!(matches!(
        coalesced.first(),
        Some(Event::Key(KeyEvent {
            code: KeyCode::Down,
            kind: KeyEventKind::Press,
            ..
        }))
    ));
}

#[test]
fn exporting_from_detail_keeps_selection_scroll_and_popup_open() {
    let first = fixture_session();
    let mut second = first.clone();
    second.id = "second-session".to_owned();
    let mut app = SessionsApp::new(vec![first.clone(), second], BTreeSet::default());
    app.open_detail(SessionDetail {
        session: first,
        messages: Vec::new(),
    });
    app.detail_max_scroll = 20;
    app.detail_scroll = 7;
    let selected = app.table_state.selected();
    let mut export =
        |_detail: &SessionDetail, _scope: DetailScope| Ok(PathBuf::from("/tmp/session-export.md"));

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        Some(&mut export),
        None,
    );

    assert_eq!(app.mode, BrowserMode::Detail);
    assert_eq!(app.table_state.selected(), selected);
    assert_eq!(app.detail_scroll, 7);
    assert!(app.detail.is_some());
    assert!(app.detail_status.as_ref().is_some_and(|status| {
        status.text == "Exported conversation only: /tmp/session-export.md"
            && status.style.fg == Some(UI.success)
    }));
}

#[test]
fn copying_from_detail_copies_the_complete_session_and_keeps_context() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: vec![SessionMessage {
            fork_point: None,
            kind: SessionMessageKind::Assistant,
            timestamp: None,
            model: Some("gpt-5.6".to_owned()),
            metrics: SessionMessageMetrics::default(),
            content: "complete clipboard tail".to_owned(),
        }],
    });
    app.detail_max_scroll = 20;
    app.detail_scroll = 7;
    let selected = app.table_state.selected();
    let mut copied_tail = None;
    let mut copy = |detail: &SessionDetail, _scope: DetailScope| {
        copied_tail = detail
            .messages
            .last()
            .map(|message| message.content.clone());
        Ok(())
    };

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        None,
        Some(&mut copy),
    );

    assert_eq!(copied_tail.as_deref(), Some("complete clipboard tail"));
    assert_eq!(app.mode, BrowserMode::Detail);
    assert_eq!(app.table_state.selected(), selected);
    assert_eq!(app.detail_scroll, 7);
    assert!(app.detail.is_some());
    assert!(app.detail_status.as_ref().is_some_and(|status| {
        status.text == "Copied conversation only to clipboard"
            && status.style.fg == Some(UI.success)
    }));
}

#[test]
fn command_c_is_left_to_the_terminal_native_selection() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });
    let mut copy_called = false;
    let mut copy = |_detail: &SessionDetail, _scope: DetailScope| {
        copy_called = true;
        Ok(())
    };

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER),
        None,
        Some(&mut copy),
    );

    assert!(!copy_called, "Command+C must remain a terminal shortcut");
    assert!(app.detail_status.is_none());
}

#[test]
fn failed_detail_copy_keeps_context_and_reports_a_red_error() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });
    app.detail_max_scroll = 20;
    app.detail_scroll = 7;
    let selected = app.table_state.selected();
    let mut copy = |_detail: &SessionDetail, _scope: DetailScope| -> Result<()> {
        anyhow::bail!("clipboard unavailable")
    };

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        None,
        Some(&mut copy),
    );

    assert_eq!(app.mode, BrowserMode::Detail);
    assert_eq!(app.table_state.selected(), selected);
    assert_eq!(app.detail_scroll, 7);
    assert!(app.detail.is_some());
    assert!(app.detail_status.as_ref().is_some_and(|status| {
        status.text.contains("Copy failed: clipboard unavailable")
            && status.style.fg == Some(UI.danger)
    }));
}

#[test]
fn failed_detail_export_keeps_context_and_reports_a_red_error() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });
    app.detail_max_scroll = 20;
    app.detail_scroll = 7;
    let selected = app.table_state.selected();
    let mut export = |_detail: &SessionDetail, _scope: DetailScope| -> Result<PathBuf> {
        anyhow::bail!("permission denied")
    };

    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        Some(&mut export),
        None,
    );

    assert_eq!(app.mode, BrowserMode::Detail);
    assert_eq!(app.table_state.selected(), selected);
    assert_eq!(app.detail_scroll, 7);
    assert!(app.detail.is_some());
    assert!(app.detail_status.as_ref().is_some_and(|status| {
        status.text.contains("Export failed: permission denied")
            && status.style.fg == Some(UI.danger)
    }));
}

#[test]
fn running_sessions_cannot_enter_delete_confirmation() {
    let session = fixture_session();
    let target = session.target();
    let mut app = SessionsApp::new(vec![session], BTreeSet::from([target]));

    app.request_delete();

    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|status| status.text.contains("running agent"))
    );
}

#[test]
fn space_marks_survive_filtering_and_drive_batch_confirmation() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let first_target = first.target();
    let mut app = SessionsApp::new(vec![first, second], BTreeSet::default());

    // Select the first row and mark it.
    app.first();
    app.toggle_mark();
    assert_eq!(app.marked_count(), 1);

    // Marks are keyed by target, so filtering to the other session keeps it.
    app.append_search("Second");
    assert_eq!(app.filtered.len(), 1);
    assert_eq!(app.marked_count(), 1);

    // `d` with any mark present confirms the marked batch, not the selection.
    app.clear_message_search();
    app.request_delete();
    assert_eq!(app.mode, BrowserMode::ConfirmDelete);
    assert_eq!(app.confirm_delete_targets.len(), 1);
    assert_eq!(app.confirm_delete_targets[0].target(), first_target);

    // Cancelling returns to browse with no pending targets.
    let mut unused: Option<DeleteCallback> = None;
    handle_confirm_delete_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut unused,
    );
    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(app.confirm_delete_targets.is_empty());
    // Marks persist after a cancelled confirmation.
    assert_eq!(app.marked_count(), 1);
}

#[test]
fn confirmed_batch_deletion_reports_aggregate_summary() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let mut app = SessionsApp::new(vec![first, second], BTreeSet::default());

    app.marked_targets.insert("codex:alpha".to_owned());
    app.marked_targets.insert("codex:beta".to_owned());
    app.request_delete();
    assert_eq!(app.mode, BrowserMode::ConfirmDelete);
    assert_eq!(app.confirm_delete_targets.len(), 2);

    let mut deleted: Vec<String> = Vec::new();
    let mut delete = |session: &AgentSession| -> Result<DeletionSummary> {
        deleted.push(session.id.clone());
        Ok(DeletionSummary {
            files: 1,
            directories: 1,
            index_records: 2,
        })
    };
    let mut callback: Option<DeleteCallback> = Some(&mut delete);
    handle_confirm_delete_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut callback,
    );

    assert_eq!(deleted, vec!["alpha".to_owned(), "beta".to_owned()]);
    assert!(app.sessions.is_empty());
    assert!(app.marked_targets.is_empty());
    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(app.status.as_ref().is_some_and(|status| {
        !status.is_error
            && status.text.contains("Moved 2 sessions to trash")
            && status
                .text
                .contains("2 files, 2 directories, 4 index records")
    }));
}

#[test]
fn batch_deletion_stops_at_first_failure() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let mut app = SessionsApp::new(vec![first, second], BTreeSet::default());

    app.marked_targets.insert("codex:alpha".to_owned());
    app.marked_targets.insert("codex:beta".to_owned());
    app.request_delete();

    let mut delete = |session: &AgentSession| -> Result<DeletionSummary> {
        if session.id == "beta" {
            anyhow::bail!("provider index is locked");
        }
        Ok(DeletionSummary {
            files: 1,
            directories: 0,
            index_records: 0,
        })
    };
    let mut callback: Option<DeleteCallback> = Some(&mut delete);
    handle_confirm_delete_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut callback,
    );

    // alpha was removed; beta survives and is still marked for a retry.
    assert_eq!(app.sessions.len(), 1);
    assert_eq!(app.sessions[0].id, "beta");
    assert_eq!(app.marked_count(), 1);
    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(app.status.as_ref().is_some_and(|status| {
        status.is_error && status.text.contains("Deleted 1 of 2 before failing")
    }));
}

#[test]
fn batch_delete_skips_protected_sessions_and_confirms_the_rest() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let second_target = second.target();
    let mut app = SessionsApp::new_with_detail_theme(
        vec![first, second],
        BTreeSet::default(),
        BTreeSet::from([second_target]),
        SessionDetailTheme::default(),
    );

    app.marked_targets.insert("codex:alpha".to_owned());
    app.marked_targets.insert("codex:beta".to_owned());
    app.request_delete();

    // The protected target is skipped; the deletable one still confirms.
    assert_eq!(app.mode, BrowserMode::ConfirmDelete);
    assert_eq!(app.confirm_delete_targets.len(), 1);
    assert_eq!(app.confirm_delete_targets[0].id, "alpha");
    assert!(app.status.as_ref().is_some_and(|status| {
        !status.is_error && status.text.contains("1 protected session skipped")
    }));
}

#[test]
fn batch_delete_explains_protection_when_nothing_is_deletable() {
    let session = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let target = session.target();
    let mut app = SessionsApp::new_with_detail_theme(
        vec![session],
        BTreeSet::default(),
        BTreeSet::from([target]),
        SessionDetailTheme::default(),
    );

    app.marked_targets.insert("codex:alpha".to_owned());
    app.request_delete();

    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(app.confirm_delete_targets.is_empty());
    assert!(app.status.as_ref().is_some_and(|status| {
        status.is_error && status.text.contains("whole provider stays protected")
    }));
}

#[test]
fn marked_sessions_keep_single_session_actions_unlocked() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let mut app = SessionsApp::new(vec![first, second], BTreeSet::default());

    // No marks: the regular footer advertises resume, details, grouping,
    // and the age filter alongside marking.
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw unmarked sessions");
    let plain = buffer_text(terminal.backend().buffer(), 120, 24);
    assert!(plain.contains("[r] resume"));
    assert!(plain.contains("[m] text"));
    assert!(plain.contains("[?] keys"));
    assert!(!plain.contains("[Space/a] mark"));

    // With a mark, the footer leads with delete guidance and the header
    // shows the mark count.
    app.first();
    app.toggle_mark();
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw marked sessions");
    let marked = buffer_text(terminal.backend().buffer(), 120, 24);
    assert!(marked.contains("[d] delete marked"));
    assert!(marked.contains("[Esc] clear marks"));
    assert!(marked.contains("[Enter] details"));
    assert!(!marked.contains("[r] resume"));
    assert!(marked.contains("1 marked"));

    // Marks no longer lock single-session actions: filtering still opens.
    app.begin_filter_search();
    assert_eq!(app.mode, BrowserMode::Search);
    assert_eq!(app.search_scope, SearchScope::Filter);
    app.mode = BrowserMode::Browse;

    // Transcript search opens with its own commit semantics.
    app.begin_transcript_search();
    assert_eq!(app.mode, BrowserMode::Search);
    assert_eq!(app.search_scope, SearchScope::Transcripts);
    app.mode = BrowserMode::Browse;

    // The `?` overlay covers the keymap, including actions that no longer
    // fit the footer; any key closes it.
    app.show_help = true;
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw help overlay");
    let help = buffer_text(terminal.backend().buffer(), 120, 24);
    assert!(help.contains("flat or project-grouped rows"));
    assert!(help.contains("cycle age filter"));
    assert!(help.contains("rename (mena-owned title)"));
    app.show_help = false;
}

#[test]
fn delete_confirmation_lists_targets_and_names_the_keys() {
    let first = transcript_session("alpha", "First", "/tmp/alpha.jsonl");
    let second = transcript_session("beta", "Second", "/tmp/beta.jsonl");
    let mut app = SessionsApp::new(vec![first, second], BTreeSet::default());

    app.marked_targets.insert("codex:alpha".to_owned());
    app.marked_targets.insert("codex:beta".to_owned());
    app.request_delete();
    assert_eq!(app.mode, BrowserMode::ConfirmDelete);

    let mut terminal = Terminal::new(TestBackend::new(110, 30)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw delete confirmation");

    let screen = buffer_text(terminal.backend().buffer(), 110, 30);
    assert!(screen.contains("MOVE 2 SESSIONS TO TRASH"));
    assert!(screen.contains("codex:alpha"));
    assert!(screen.contains("codex:beta"));
    // Imperative guidance names each key and its outcome.
    assert!(screen.contains("Press y"));
    assert!(screen.contains("move all 2 sessions to trash"));
    assert!(screen.contains("Press n or Esc"));
    assert!(screen.contains("keep everything, nothing is deleted"));
}

#[test]
fn confirmed_deletion_removes_all_duplicate_catalog_rows() {
    let session = fixture_session();
    let mut duplicate = session.clone();
    duplicate.path = PathBuf::from("/tmp/duplicate-session.jsonl");
    let mut app = SessionsApp::new(vec![session.clone(), duplicate], BTreeSet::new());

    app.apply_deletion(&session);

    assert!(app.sessions.is_empty());
    assert!(app.filtered.is_empty());
    assert!(app.marked_targets.is_empty());
}

#[test]
fn t_opens_rename_mode_with_the_current_title() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session], BTreeSet::default());
    app.begin_rename();

    assert_eq!(app.mode, BrowserMode::Rename);
    assert_eq!(app.rename_draft, "Fix terminal rendering");

    let mut terminal = Terminal::new(TestBackend::new(100, 16)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw rename");
    let screen = buffer_text(terminal.backend().buffer(), 100, 16);
    assert!(screen.contains("Rename"));
    assert!(screen.contains("Title:"));
    assert!(screen.contains("Fix terminal rendering"));
    assert!(screen.contains("[Enter] save"));
    assert!(screen.contains("[Esc] cancel"));
}

#[test]
fn rename_enter_saves_and_esc_cancels() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session], BTreeSet::default());
    app.begin_rename();
    app.rename_draft = "Custom name".to_owned();

    let mut rename = |session: &AgentSession, title: &str| -> Result<Option<String>> {
        assert_eq!(session.id, "session-id");
        assert_eq!(title, "Custom name");
        Ok(Some("Custom name".to_owned()))
    };
    let mut callback: Option<RenameCallback<'_>> = Some(&mut rename);
    handle_rename_key(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut callback,
    );

    assert_eq!(app.mode, BrowserMode::Browse);
    assert_eq!(app.sessions[0].title.as_deref(), Some("Custom name"));
    assert!(
        app.status
            .as_ref()
            .is_some_and(|status| status.text.contains("Renamed"))
    );

    app.begin_rename();
    app.rename_draft = "discarded".to_owned();
    handle_rename_key(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut callback,
    );
    assert_eq!(app.mode, BrowserMode::Browse);
    assert_eq!(
        app.sessions[0].title.as_deref(),
        Some("Custom name"),
        "cancel must keep the saved title"
    );
}

#[test]
fn empty_rename_restores_the_native_title() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session], BTreeSet::default());
    app.begin_rename();
    app.rename_draft.clear();

    let mut rename = |_session: &AgentSession, title: &str| -> Result<Option<String>> {
        assert!(title.is_empty());
        Ok(Some("Fix terminal rendering".to_owned()))
    };
    let mut callback: Option<RenameCallback<'_>> = Some(&mut rename);
    handle_rename_key(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut callback,
    );

    assert_eq!(app.mode, BrowserMode::Browse);
    assert_eq!(
        app.sessions[0].title.as_deref(),
        Some("Fix terminal rendering")
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|status| status.text.contains("Restored native title"))
    );
}

#[test]
fn detail_t_requests_rename_for_the_selected_session() {
    let session = fixture_session();
    let mut app = SessionsApp::new(vec![session.clone()], BTreeSet::default());
    app.open_detail(SessionDetail {
        session,
        messages: Vec::new(),
    });

    let action = handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
        None,
        None,
    );
    assert_eq!(action, DetailAction::Rename);
}

fn fixture_session() -> AgentSession {
    AgentSession {
        kind: AgentKind::Codex,
        id: "session-id".to_owned(),
        title: Some("Fix terminal rendering".to_owned()),
        project: Some(PathBuf::from("/work/project")),
        path: PathBuf::from("/tmp/session.jsonl"),
        started_at: None,
        updated_at: 1,
        tokens: Some(125_500_000),
        cost_usd: None,
        related_paths: BTreeSet::new(),
        is_subagent: false,
        parent_session_id: None,
    }
}

#[test]
fn subagent_visibility_toggles_without_losing_search_or_limits() {
    let mut child = fixture_session();
    child.id = "child".to_owned();
    child.title = Some("Child task".to_owned());
    child.is_subagent = true;
    child.parent_session_id = Some("session-id".to_owned());
    let mut app = SessionsApp::new(vec![child, fixture_session()], BTreeSet::new());
    assert_eq!(app.filtered, vec![1]);
    app.limit = Some(1);
    app.recompute_filter();
    assert_eq!(app.filtered, vec![1]);

    let mut terminal = Terminal::new(TestBackend::new(140, 20)).expect("terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw");
    let screen = buffer_text(terminal.backend().buffer(), 140, 20);
    assert!(screen.contains("SubAgents off"));
    assert!(
        screen
            .lines()
            .last()
            .expect("footer")
            .contains("[a] SubAgents off")
    );
    assert!(!screen.contains("Child task"));

    app.toggle_subagents();
    assert_eq!(app.filtered, vec![0]);
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw");
    let screen = buffer_text(terminal.backend().buffer(), 140, 20);
    assert!(screen.contains("SubAgents on"));
    assert!(screen.contains("[SubAgent]"));
    assert!(screen.contains("Child task"));
    for width in [60, 80, 120] {
        app.status = Some(StatusMessage::success("Display updated".to_owned()));
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).expect("terminal");
        terminal
            .draw(|frame| draw_sessions(frame, &mut app, 0))
            .expect("draw");
        let screen = buffer_text(terminal.backend().buffer(), width, 20);
        assert!(
            screen
                .lines()
                .last()
                .expect("footer")
                .contains("[a] SubAgents on")
        );
        assert!(screen.contains("Display updated"));
        let (_, marker_row) = find_text(terminal.backend().buffer(), width, 20, "[SubAgent]")
            .expect("visible subagent marker");
        assert!(
            (3..18).contains(&marker_row),
            "marker must be inside the table"
        );
        assert!(
            session_columns(width)
                .iter()
                .any(|column| column.kind == SessionColumn::Type)
        );
    }

    app.limit = None;
    app.query = "transcript-only-query".to_owned();
    app.message_search = Some(BTreeSet::from([0]));
    app.recompute_filter();
    assert_eq!(app.filtered, vec![0]);
    app.toggle_subagents();
    assert!(app.filtered.is_empty());
    assert!(app.selected_session().is_none());
    app.toggle_subagents();
    assert_eq!(app.filtered, vec![0]);
    app.cycle_grouping();
    assert!(matches!(
        app.display_rows().first(),
        Some(DisplayRow::GroupHeader { count: 1, .. })
    ));
}

/// Build a minimal session with the given id/title and a distinct transcript path,
/// so `load_detail` can return different message bodies per session.
fn transcript_session(id: &str, title: &str, path: &str) -> AgentSession {
    AgentSession {
        kind: AgentKind::Codex,
        id: id.to_owned(),
        title: Some(title.to_owned()),
        project: Some(PathBuf::from("/work/project")),
        path: PathBuf::from(path),
        started_at: None,
        updated_at: 1,
        tokens: None,
        cost_usd: None,
        related_paths: BTreeSet::new(),
        is_subagent: false,
        parent_session_id: None,
    }
}

#[test]
fn message_search_includes_sessions_whose_transcripts_match() {
    let temp = tempfile::tempdir().expect("tempdir");
    let a = temp.path().join("a.jsonl");
    let b = temp.path().join("b.jsonl");
    std::fs::write(&a, "we should rewrite the parser").expect("write a");
    std::fs::write(&b, "leave the parser as-is").expect("write b");
    let sessions = vec![
        transcript_session("a", "Alpha work", a.to_str().expect("utf8")),
        transcript_session("b", "Beta work", b.to_str().expect("utf8")),
    ];
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.query = "rewrite".to_owned();
    app.recompute_filter();
    assert!(app.filtered.is_empty());

    assert!(start_background_search(&mut app));
    while pump_background_search(&mut app) {
        std::thread::yield_now();
    }

    assert_eq!(app.filtered, [0]);
    assert_eq!(app.message_search.as_ref().map(BTreeSet::len), Some(1));
    assert!(app.search_in_progress.is_none());
    assert!(app.status.as_ref().is_some_and(|status| !status.is_error));
}

#[test]
fn editing_the_query_clears_committed_message_search() {
    let temp = tempfile::tempdir().expect("tempdir");
    let a = temp.path().join("a.jsonl");
    std::fs::write(&a, "rewrite the parser").expect("write a");
    let sessions = vec![transcript_session("a", "Alpha", a.to_str().expect("utf8"))];
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.query = "rewrite".to_owned();
    assert!(start_background_search(&mut app));
    while pump_background_search(&mut app) {
        std::thread::yield_now();
    }
    assert_eq!(app.filtered.len(), 1);

    app.query.push('!');
    app.clear_message_search();
    assert!(app.message_search.is_none());
    assert!(app.filtered.is_empty());
}

#[test]
fn message_search_without_load_detail_is_a_noop() {
    let sessions = vec![transcript_session("a", "Alpha", "/tmp/a.jsonl")];
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.query = "   ".to_owned();
    assert!(!start_background_search(&mut app));
    assert!(app.message_search.is_none());
    assert!(app.search_in_progress.is_none());
}

#[test]
fn search_progress_text_reports_scanned_and_hit_counts() {
    let progress = InProgressSearch {
        query: "rewrite".to_owned(),
        hits: [1usize, 4].into_iter().collect(),
        snippets: BTreeMap::new(),
        errors: 0,
        cursor: 3,
        started: std::time::Instant::now(),
    };
    let text = search_progress_text(&progress, 5);
    assert!(text.contains("3/5 scanned"));
    assert!(text.contains("2 matches"));
    assert!(text.contains("Esc cancel"));
}

#[test]
fn abort_message_search_discards_partial_results() {
    let temp = tempfile::tempdir().expect("tempdir");
    let a = temp.path().join("a.jsonl");
    let b = temp.path().join("b.jsonl");
    std::fs::write(&a, "rewrite the parser").expect("write a");
    std::fs::write(&b, "rewrite two").expect("write b");
    let sessions = vec![
        transcript_session("a", "Alpha", a.to_str().expect("utf8")),
        transcript_session("b", "Beta", b.to_str().expect("utf8")),
    ];
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.query = "rewrite".to_owned();
    assert!(start_background_search(&mut app));
    assert!(app.search_in_progress.is_some());
    if let Some(bg) = app.bg_search.take() {
        bg.cancel();
    }
    abort_message_search(&mut app);
    assert!(app.message_search.is_none());
    assert!(app.search_in_progress.is_none());
    assert!(app.status.as_ref().is_some_and(|status| status.is_error));
}

#[test]
fn cycle_grouping_toggles_between_flat_and_project() {
    let sessions = vec![
        transcript_session("a", "Alpha", "/tmp/a.jsonl"),
        transcript_session("b", "Beta", "/tmp/b.jsonl"),
    ];
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    assert_eq!(app.grouping, Grouping::Flat);

    app.cycle_grouping();
    assert_eq!(app.grouping, Grouping::Project);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|status| status.text.contains("by project"))
    );
    assert!(app.display_rows().iter().all(|row| matches!(
        row,
        DisplayRow::GroupHeader {
            collapsed: true,
            ..
        }
    )));

    app.cycle_grouping();
    assert_eq!(app.grouping, Grouping::Flat);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|status| status.text.contains("flat"))
    );
}

#[test]
fn project_grouping_renders_header_rows_and_allows_selectable_group_headers() {
    // Two projects (p1, p2) with two sessions each. With Project grouping on,
    // each project renders a header row; selecting a header row makes selected_session()
    // return None.
    let mut sessions = vec![
        transcript_session("a1", "Alpha one", "/tmp/p1/a1.jsonl"),
        transcript_session("a2", "Alpha two", "/tmp/p1/a2.jsonl"),
        transcript_session("b1", "Beta one", "/tmp/p2/b1.jsonl"),
        transcript_session("b2", "Beta two", "/tmp/p2/b2.jsonl"),
    ];
    // Distinct project paths so labels differ.
    sessions[0].project = Some(PathBuf::from("/work/p1"));
    sessions[1].project = Some(PathBuf::from("/work/p1"));
    sessions[2].project = Some(PathBuf::from("/work/p2"));
    sessions[3].project = Some(PathBuf::from("/work/p2"));
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.grouping = Grouping::Project;
    // Select the first group header (index 0).
    app.table_state.select(Some(0));

    let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw sessions");
    let screen = buffer_text(terminal.backend().buffer(), 120, 20);

    // Both project headers should appear with session count, showing the
    // full project path across the spanned columns.
    assert!(screen.contains("▾ /work/p1"));
    assert!(screen.contains("▾ /work/p2"));
    assert!(screen.contains("(2 sessions)"));
    // Since header (index 0) is selected, selected_session() is None.
    assert_eq!(app.selected_session(), None);
}

#[test]
fn project_grouping_allows_collapsing_and_expanding_groups() {
    let mut sessions = vec![
        transcript_session("a1", "Alpha one", "/tmp/p1/a1.jsonl"),
        transcript_session("a2", "Alpha two", "/tmp/p1/a2.jsonl"),
        transcript_session("b1", "Beta one", "/tmp/p2/b1.jsonl"),
    ];
    sessions[0].project = Some(PathBuf::from("/work/p1"));
    sessions[1].project = Some(PathBuf::from("/work/p1"));
    sessions[2].project = Some(PathBuf::from("/work/p2"));
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.grouping = Grouping::Project;

    // Initially: Header p1 (0), a1 (1), a2 (2), Header p2 (3), b1 (4)
    assert_eq!(app.display_rows().len(), 5);

    // Toggle collapse on /work/p1
    app.toggle_project_collapse("/work/p1");

    // Now: Header p1 (0), Header p2 (1), b1 (2)
    assert_eq!(app.display_rows().len(), 3);
    assert_eq!(
        app.display_rows()[0],
        DisplayRow::GroupHeader {
            project: "/work/p1".to_owned(),
            count: 2,
            collapsed: true
        }
    );

    let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw sessions");
    let screen = buffer_text(terminal.backend().buffer(), 120, 20);

    assert!(screen.contains("▸ /work/p1"));
    assert!(screen.contains("(2 sessions)"));
    assert!(!screen.contains("Alpha one"));
    // Toggle expand on /work/p1
    app.toggle_project_collapse("/work/p1");
    assert_eq!(app.display_rows().len(), 5);
}

#[test]
fn session_project_label_buckets_missing_projects() {
    let mut session = transcript_session("a", "Alpha", "/tmp/a.jsonl");
    session.project = None;
    assert_eq!(session_project_label(&session), "(no project)");
    session.project = Some(PathBuf::from("/work/x"));
    assert_eq!(session_project_label(&session), "/work/x");
}
#[test]
fn project_group_headers_span_columns_and_show_full_paths() {
    // A path wider than the TARGET column must still render in full: the
    // header cell spans every column after the mark column.
    let long_project = PathBuf::from("/Users/test/development/very-long-workspace/project-name");
    let mut sessions = vec![
        transcript_session("a1", "Alpha one", "/tmp/a1.jsonl"),
        transcript_session("a2", "Alpha two", "/tmp/a2.jsonl"),
    ];
    sessions[0].project = Some(long_project.clone());
    sessions[1].project = Some(long_project);
    let mut app = SessionsApp::new(sessions, BTreeSet::default());
    app.grouping = Grouping::Project;

    let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("test terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("draw sessions");
    let screen = buffer_text(terminal.backend().buffer(), 120, 20);

    assert!(screen.contains("▾ /Users/test/development/very-long-workspace/project-name"));
    assert!(screen.contains("(2 sessions)"));
}
#[test]
fn active_session_renders_green_active_indicator() {
    let session = transcript_session("a", "Alpha", "/tmp/a.jsonl");
    let mut active_targets = BTreeSet::new();
    active_targets.insert(session.target());
    let app = SessionsApp::new(vec![session.clone()], active_targets);

    let cell = session_cell(&session, SessionColumn::Active, &app);
    let inactive_cell = session_cell(&session, SessionColumn::Agent, &app);

    // Active indicator should not be empty
    assert_ne!(cell, Cell::from(""));
    assert_eq!(
        inactive_cell,
        Cell::from(ratatui::text::Span::styled(
            "Codex",
            ratatui::style::Style::default().fg(UI.success)
        ))
    );
}

#[test]
fn fail_closed_protection_does_not_claim_an_exact_active_session() {
    let session = transcript_session("a", "Alpha", "/tmp/a.jsonl");
    let protected_targets = BTreeSet::from([session.target()]);
    let mut app = SessionsApp::new_with_detail_theme(
        vec![session.clone()],
        BTreeSet::new(),
        protected_targets,
        SessionDetailTheme::default(),
    );

    assert_eq!(
        session_cell(&session, SessionColumn::Active, &app),
        Cell::from("")
    );
    app.request_delete();
    assert_eq!(app.mode, BrowserMode::Browse);
    assert!(app.status.as_ref().is_some_and(|status| status.is_error));
}

fn buffer_text(buffer: &ratatui::buffer::Buffer, width: u16, height: u16) -> String {
    let mut output = String::new();
    for y in 0..height {
        for x in 0..width {
            if let Some(cell) = buffer.cell((x, y)) {
                output.push_str(cell.symbol());
            }
        }
        output.push('\n');
    }
    output
}

fn fixture_mcp_registration(name: &str) -> McpRegistration {
    McpRegistration {
        selector: format!("codex:user:{name}"),
        name: name.to_owned(),
        provider: "codex".to_owned(),
        scope: "user".to_owned(),
        source: PathBuf::from("/Users/test/.codex/config.toml"),
        source_format: McpSourceFormat::Toml,
        transport: McpTransport::Stdio,
        enabled: true,
        valid: true,
        display_name: Some("CodeGraph".to_owned()),
        description: Some("Repository graph server".to_owned()),
        command: Some("codegraph-mcp".to_owned()),
        args: Vec::new(),
        url: None,
        cwd: None,
        timeouts: McpTimeouts::default(),
        authentication: Vec::new(),
        environment: Vec::new(),
        headers: Vec::new(),
        tool_policy: McpToolPolicy::default(),
        options: BTreeMap::new(),
        extra_fields: Vec::new(),
        warnings: Vec::new(),
    }
}

fn find_text(
    buffer: &ratatui::buffer::Buffer,
    width: u16,
    height: u16,
    needle: &str,
) -> Option<(u16, u16)> {
    for y in 0..height {
        let row = (0..width)
            .filter_map(|x| buffer.cell((x, y)))
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        if let Some(byte_index) = row.find(needle) {
            let x = row[..byte_index].chars().count();
            return u16::try_from(x).ok().map(|x| (x, y));
        }
    }
    None
}

fn fixture_skill(name: &str, dir: &std::path::Path) -> crate::skill::AgentSkill {
    crate::skill::AgentSkill {
        name: name.to_string(),
        provider: "test".to_string(),
        scope: "workspace".to_string(),
        path: dir.join("SKILL.md"),
        location: "~/.test/skills".to_string(),
        is_symlink: false,
        description: Some(format!("{name} skill description")),
        triggers: vec![name.to_string()],
        valid: true,
        children: fixture_skill_children(dir),
    }
}

fn fixture_skill_children(dir: &std::path::Path) -> Vec<crate::skill::SkillChildItem> {
    let mut children: Vec<_> = std::fs::read_dir(dir)
        .expect("read fixture skill directory")
        .map(|entry| {
            let path = entry.expect("fixture child").path();
            crate::skill::SkillChildItem {
                name: path
                    .file_name()
                    .expect("fixture child name")
                    .to_string_lossy()
                    .into_owned(),
                is_dir: path.is_dir(),
                path,
            }
        })
        .collect();
    children.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.cmp(&right.name))
    });
    children
}

#[test]
fn multi_level_tree_expands_nested_directories() {
    // Build: skill_dir/{references/guide.md, references/examples/demo.md, SKILL.md}
    let tmp = std::env::temp_dir().join(format!("mena-tree-test-{}", std::process::id()));
    let skill_dir = tmp.join("myskill");
    let references = skill_dir.join("references");
    let examples = references.join("examples");
    std::fs::create_dir_all(&examples).expect("create dirs");
    std::fs::write(skill_dir.join("SKILL.md"), "# My Skill\n").expect("write skill");
    std::fs::write(references.join("guide.md"), "# Guide\n").expect("write guide");
    std::fs::write(examples.join("demo.md"), "# Demo\n").expect("write demo");

    let skill = fixture_skill("myskill", &skill_dir);
    let mut app = SkillsApp::new(vec![skill]);

    // Top-level collapsed: only the skill row.
    assert_eq!(app.visible_rows.len(), 1);
    assert!(matches!(app.visible_rows[0], SkillRow::Skill { .. }));

    // Expand the skill: references/ + SKILL.md appear (dirs first).
    app.selected_index = 0;
    app.toggle_expand();
    let rows = &app.visible_rows;
    assert_eq!(rows.len(), 3);
    assert!(matches!(
        rows[1],
        SkillRow::Item {
            is_dir: true,
            depth: 1,
            ..
        }
    ));

    // Select references dir and expand: examples/ + guide.md appear (dirs first).
    app.selected_index = 1;
    app.cache_children(references.clone(), fixture_skill_children(&references));
    app.toggle_expand();
    let rows = &app.visible_rows;
    assert!(rows.iter().any(|r| matches!(
        r,
        SkillRow::Item { depth: 2, is_dir: true, name, .. } if name == "examples"
    )));
    assert!(rows.iter().any(|r| matches!(
        r,
        SkillRow::Item { depth: 2, is_dir: false, name, .. } if name == "guide.md"
    )));

    // Expand examples: demo.md at depth 3 appears.
    let examples_idx = rows
        .iter()
        .position(|r| matches!(r, SkillRow::Item { name, .. } if name == "examples"))
        .expect("examples row");
    app.selected_index = examples_idx;
    app.cache_children(examples.clone(), fixture_skill_children(&examples));
    app.toggle_expand();
    let rows = &app.visible_rows;
    assert!(rows.iter().any(|r| matches!(
        r,
        SkillRow::Item { depth: 3, is_dir: false, name, .. } if name == "demo.md"
    )));

    // Collapse references: its subtree disappears.
    let references_idx = rows
        .iter()
        .position(|r| matches!(r, SkillRow::Item { name, .. } if name == "references"))
        .expect("references row");
    app.selected_index = references_idx;
    app.collapse_current();
    let rows = &app.visible_rows;
    assert_eq!(rows.len(), 3);
    assert!(
        !rows
            .iter()
            .any(|r| matches!(r, SkillRow::Item { name, .. } if name == "demo.md"))
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn selected_open_path_returns_containing_directory() {
    let tmp = std::env::temp_dir().join(format!("mena-open-path-test-{}", std::process::id()));
    let skill_dir = tmp.join("myskill");
    let references = skill_dir.join("references");
    std::fs::create_dir_all(&references).expect("create dirs");
    std::fs::write(skill_dir.join("SKILL.md"), "# My Skill\n").expect("write skill");
    std::fs::write(references.join("guide.md"), "# Guide\n").expect("write guide");

    let skill = fixture_skill("myskill", &skill_dir);
    let mut app = SkillsApp::new(vec![skill]);

    // 1. Top-level Skill row (SKILL.md file): opens skill_dir
    assert_eq!(app.selected_open_path(), Some(skill_dir.clone()));

    // Expand tree
    app.toggle_expand();

    // 2. Select references directory item: opens references directory
    let ref_idx = app
        .visible_rows
        .iter()
        .position(|r| matches!(r, SkillRow::Item { name, .. } if name == "references"))
        .expect("references row");
    app.selected_index = ref_idx;
    assert_eq!(app.selected_open_path(), Some(references));

    // 3. Select SKILL.md file item: opens skill_dir
    let skill_md_idx = app
        .visible_rows
        .iter()
        .position(|r| matches!(r, SkillRow::Item { name, .. } if name == "SKILL.md"))
        .expect("SKILL.md row");
    app.selected_index = skill_md_idx;
    assert_eq!(app.selected_open_path(), Some(skill_dir));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn digit_keys_map_to_the_shared_surface_set() {
    use super::widgets::{Surface, surface_for_digit};

    assert_eq!(surface_for_digit('1'), Some(Surface::Sessions));
    assert_eq!(surface_for_digit('2'), Some(Surface::Skills));
    assert_eq!(surface_for_digit('3'), Some(Surface::Mcp));
    assert_eq!(surface_for_digit('4'), Some(Surface::Memories));
    assert_eq!(surface_for_digit('0'), None);
    assert_eq!(surface_for_digit('5'), None);
    assert_eq!(surface_for_digit('q'), None);
}

#[test]
fn regression_session_footer_keeps_help_and_quit_visible_at_compact_boundary() {
    for width in [96, 100] {
        let mut app = SessionsApp::new(vec![fixture_session()], BTreeSet::new());
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).expect("terminal");
        terminal
            .draw(|frame| draw_sessions(frame, &mut app, 0))
            .expect("draw");
        let screen = buffer_text(terminal.backend().buffer(), width, 24);
        assert!(
            screen.contains("[?] keys"),
            "help is clipped at width {width}"
        );
        assert!(
            screen.contains("[q] quit"),
            "quit is clipped at width {width}"
        );
    }
}

#[test]
fn regression_session_filter_accepts_the_displayed_target() {
    let session = fixture_session();
    let query = session.target();
    let mut app = SessionsApp::new(vec![session], BTreeSet::new());
    app.query = query;
    app.recompute_filter();
    assert_eq!(
        app.filtered.len(),
        1,
        "the full provider:session-id target should match its own row"
    );
}

#[test]
fn selected_messages_are_highlighted_and_fork_confirmation_names_the_method() {
    let session = fixture_session();
    let messages = [
        (SessionMessageKind::User, "FIRST-MESSAGE"),
        (SessionMessageKind::ToolResult, "HIDDEN-TOOL"),
        (SessionMessageKind::Assistant, "SELECTED-MESSAGE"),
        (SessionMessageKind::User, "LATER-MESSAGE"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (kind, content))| SessionMessage {
        fork_point: (index == 2).then(|| "completed-turn".to_owned()),
        kind,
        timestamp: None,
        model: None,
        metrics: SessionMessageMetrics::default(),
        content: content.to_owned(),
    })
    .collect();
    let detail = SessionDetail {
        session: session.clone(),
        messages,
    };
    let mut app = SessionsApp::new(vec![session], BTreeSet::new());
    app.open_detail(detail.clone());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("layout");
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        None,
        None,
    );
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        None,
        None,
    );
    assert_eq!(app.selected_message, Some(2));
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("highlight");
    let position =
        find_text(terminal.backend().buffer(), 100, 30, "SELECTED-MESSAGE").expect("selected text");
    assert_eq!(
        terminal.backend().buffer().cell(position).expect("cell").bg,
        UI.message_selection
    );
    assert_eq!(
        terminal.backend().buffer().cell(position).expect("cell").fg,
        UI.text
    );
    assert!(find_text(terminal.backend().buffer(), 100, 30, "┃").is_some());
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
        None,
        None,
    );
    assert_eq!(app.mode, BrowserMode::ConfirmFork);
    assert!(app.native_fork);
    terminal
        .draw(|frame| draw_sessions(frame, &mut app, 0))
        .expect("confirmation");
    let screen = buffer_text(terminal.backend().buffer(), 100, 30);
    assert!(screen.contains("Native fork"));
    assert!(screen.contains("later turns are excluded"));
    app.mode = BrowserMode::Detail;
    handle_detail_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('F'), KeyModifiers::NONE),
        None,
        None,
    );
    assert!(!app.native_fork);
    assert_eq!(app.detail.as_ref(), Some(&detail));
}

#[test]
fn returning_to_sessions_retains_state_and_rebinds_search_hits_by_target() {
    let first = transcript_session("first", "First", "/tmp/first.jsonl");
    let second = transcript_session("second", "Second", "/tmp/second.jsonl");
    let mut app = SessionsApp::new(vec![first.clone(), second.clone()], BTreeSet::new());
    app.query = "transcript-only-match".to_owned();
    app.message_search = Some(BTreeSet::from([1]));
    app.include_subagents = true;
    app.recompute_filter();
    assert_eq!(app.selected_session().expect("selected").id, "second");
    let added = transcript_session("added", "Added", "/tmp/added.jsonl");
    app.refresh_catalog(
        vec![added, first, second],
        crate::session::SessionProtection::default(),
    );
    assert_eq!(app.query, "transcript-only-match");
    assert!(app.include_subagents);
    assert_eq!(app.filtered, [2]);
    assert_eq!(app.selected_session().expect("same selection").id, "second");
}

mod mcp_and_memory_tests {
    use super::*;
    use crate::mcp::{McpDetail, McpProbe, McpProbeStatus};
    use crate::memory::MemoryFile;

    fn mcp_reg(name: &str, provider: &str, description: &str) -> McpRegistration {
        let mut r = fixture_mcp_registration(name);
        r.provider = provider.to_owned();
        r.selector = format!("{provider}:user:{name}");
        r.source_format = McpSourceFormat::Json;
        r.display_name = None;
        r.command = Some(format!("{name}-mcp"));
        r.description = Some(description.to_owned());
        r
    }

    fn mem_file(name: &str, provider: &str, scope: &str) -> MemoryFile {
        MemoryFile {
            name: name.to_owned(),
            provider: provider.to_owned(),
            scope: scope.to_owned(),
            path: PathBuf::from(format!("/{provider}/{scope}/{name}")),
            location: scope.to_owned(),
            size_bytes: 10,
        }
    }

    #[test]
    fn mcp_search_and_probe_bind_to_originating_registration() {
        let mut app = McpApp::new(vec![
            mcp_reg("docs", "codex", "documentation"),
            mcp_reg("codegraph", "claude", "repository graph"),
        ]);
        app.query = "graph".to_owned();
        app.recompute_filter();
        assert_eq!(app.visible, [1]);

        let first = mcp_reg("first", "codex", "first server");
        let second = mcp_reg("second", "claude", "second server");
        let mut papp = McpApp::new(vec![first.clone(), second]);
        let idx = papp.begin_probe(0).expect("probe");
        papp.select_next();
        papp.finish_probe(
            idx,
            Ok(McpDetail {
                registration: first,
                probe: Some(McpProbe {
                    status: McpProbeStatus::Success,
                    duration_ms: 7,
                    protocol_version: Some("2025-11-25".to_owned()),
                    ..McpProbe::default()
                }),
            }),
        );
        assert!(
            papp.selected_detail_text()
                .expect("second")
                .contains("Runtime metadata: not probed")
        );
        papp.select_previous();
        assert!(
            papp.selected_detail_text()
                .expect("first")
                .contains("Runtime metadata: success (7ms)")
        );
    }

    #[test]
    fn mcp_source_actions_delete_and_toggle_preserve_boundaries() {
        let orig = mcp_reg("docs", "codex", "old");
        let mut refreshed = orig.clone();
        refreshed.command = Some("new-server".to_owned());
        let mut app = McpApp::new(vec![orig]);
        app.finish_source_action(0, "edit", "edited", Ok(vec![refreshed.clone()]));
        assert_eq!(
            app.selected_registration()
                .and_then(|r| r.command.as_deref()),
            Some("new-server")
        );
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|n| !n.error && n.message.starts_with("edited "))
        );

        let action = handle_mcp_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
        );
        assert!(matches!(action, McpAction::Toggle { index: 0 }));

        let mut toggled = refreshed;
        toggled.enabled = false;
        app.finish_toggle(0, Ok((toggled.clone(), vec![toggled])));
        assert_eq!(app.selected_registration().map(|r| r.enabled), Some(false));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|n| !n.error && n.message.starts_with("disabled "))
        );

        let mut plugin = mcp_reg("docs", "claude", "docs");
        plugin.scope = "plugin".to_owned();
        let mut papp = McpApp::new(vec![plugin]);
        assert!(matches!(
            handle_mcp_key(
                &mut papp,
                KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)
            ),
            McpAction::Continue
        ));
        assert!(papp.notice.as_ref().is_some_and(|n| n.error));
        assert_eq!(papp.begin_external_edit(), None);

        let mut jsonc = mcp_reg("docs", "opencode", "docs");
        jsonc.source_format = McpSourceFormat::Jsonc;
        let mut japp = McpApp::new(vec![jsonc]);
        assert_eq!(japp.begin_external_edit(), Some(0));
        japp.begin_delete();
        assert_eq!(japp.pending_delete, None);
        assert!(japp.notice.as_ref().is_some_and(|n| n.error));

        let mut dapp = McpApp::new(vec![
            mcp_reg("first", "codex", "first"),
            mcp_reg("second", "codex", "second"),
        ]);
        dapp.select_next();
        dapp.begin_delete();
        dapp.finish_delete(1, Ok(vec![mcp_reg("first", "codex", "first")]));
        assert_eq!(dapp.registrations.len(), 1);
        assert_eq!(dapp.pending_delete, None);
    }

    #[test]
    fn mcp_keys_scroll_confirmations_and_detail_u16_bounds() {
        let mut app = McpApp::new(vec![
            fixture_mcp_registration("first"),
            fixture_mcp_registration("second"),
        ]);
        app.detail_max_scroll = usize::from(u16::MAX) + 25;
        handle_mcp_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        handle_mcp_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.focus, McpFocus::Detail);
        assert_eq!(app.detail_scroll, 1);
        app.scroll_detail(isize::MAX);
        assert_eq!(app.detail_scroll, usize::from(u16::MAX) + 25);

        let mut papp = McpApp::new(vec![
            fixture_mcp_registration("confirmed"),
            fixture_mcp_registration("other"),
        ]);
        handle_mcp_key(
            &mut papp,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        );
        handle_mcp_event(
            &mut papp,
            &Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert_eq!(papp.pending_probe, Some(0));
        papp.select_next();
        assert!(matches!(
            handle_mcp_key(
                &mut papp,
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)
            ),
            McpAction::Probe { index: 0 }
        ));
        assert!(matches!(
            handle_mcp_key(
                &mut papp,
                KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)
            ),
            McpAction::Continue
        ));

        let mut dapp = McpApp::new(vec![
            fixture_mcp_registration("a"),
            fixture_mcp_registration("b"),
        ]);
        dapp.select_next();
        assert!(matches!(
            handle_mcp_key(
                &mut dapp,
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)
            ),
            McpAction::Open { index: 1 }
        ));
        assert!(matches!(
            handle_mcp_key(
                &mut dapp,
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)
            ),
            McpAction::Edit { index: 1 }
        ));
        handle_mcp_key(
            &mut dapp,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert!(matches!(
            handle_mcp_key(
                &mut dapp,
                KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT)
            ),
            McpAction::Continue
        ));
        assert!(matches!(
            handle_mcp_key(
                &mut dapp,
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)
            ),
            McpAction::Delete { index: 1 }
        ));
    }

    #[test]
    fn memory_filter_delete_and_regression_scroll_preserve_target() {
        let mut memories = MemoriesApp::new(vec![
            mem_file("CLAUDE.md", "claude", "user"),
            mem_file("AGENTS.md", "codex", "user"),
            mem_file("CLAUDE.md", "claude", "project"),
        ]);
        memories.query = "codex".to_owned();
        memories.recompute_filter();
        assert_eq!(memories.selected_file().unwrap().provider, "codex");
        memories.query = "claude project".to_owned();
        memories.recompute_filter();
        assert_eq!(memories.selected_file().unwrap().scope, "project");

        memories.query.clear();
        memories.recompute_filter();
        memories.begin_delete();
        assert_eq!(memories.pending_delete, Some(0));
        memories.select_next();
        assert_eq!(memories.pending_delete, Some(0));
        let act = super::super::memory::handle_memory_key(
            &mut memories,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        );
        assert!(
            matches!(act, super::super::memory::MemoryAction::Delete { ref path, .. } if path.ends_with("CLAUDE.md"))
        );
        let first_path = memories.files[0].path.clone();
        memories.apply_deletion(&first_path);
        assert_eq!(memories.files.len(), 2);
    }

    #[test]
    fn session_detail_layout_cache_handles_short_and_wrapping_lines() {
        let mut s = fixture_session();
        s.id = "ses-cache".to_owned();
        let detail = SessionDetail {
            session: s,
            messages: vec![SessionMessage {
                fork_point: None,
                kind: SessionMessageKind::User,
                timestamp: Some("2025-01-01T00:00:00Z".into()),
                model: None,
                metrics: SessionMessageMetrics::default(),
                content: "short line\nthis is a much longer line intended to wrap cleanly when width is narrow".into(),
            }],
        };
        let cache = DetailLayoutCache::new(
            &detail,
            30,
            SessionDetailTheme::default(),
            DetailScope::Conversation,
        );
        assert!(cache.total_height() > cache.lines.len());
        let (start, end, _) = cache.visible_span(0, 5);
        assert!(end > start);
    }

    #[test]
    fn detail_y_key_attempts_resume_command_copy_or_reports_status() {
        let s = fixture_session();
        let mut app = SessionsApp::new(vec![s.clone()], BTreeSet::new());
        app.open_detail(SessionDetail {
            session: s,
            messages: Vec::new(),
        });
        handle_detail_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            None,
            None,
        );
        assert!(app.detail_status.as_ref().is_some_and(|st| {
            st.text.contains("Copied resume command:") || st.text.contains("Copy failed:")
        }));
    }
}
