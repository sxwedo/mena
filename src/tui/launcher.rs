use std::collections::BTreeMap;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Clear, Paragraph, Row};

use super::widgets::{
    ManagedTerminal, TablePane, UI, badge, bold, bsp, centered_rect, fg, hints_line, is_key_press,
    panel_block, panel_title, render_canvas, render_chrome, render_header_frame, render_table_pane,
    row_style, sp,
};
use crate::AgentKind;
use crate::continuation::{ContinuationMethod, ContinuationTarget};
use crate::session::{AgentSession, NativeResumeCommand};
use crate::settings::CustomAgentSettings;

pub struct AgentLauncherItem {
    pub kind: AgentKind,
    pub installed: bool,
    pub session_count: usize,
    pub latest_session_id: Option<String>,
    pub latest_session_title: Option<String>,
}

enum LaunchChoice {
    Ready(NativeResumeCommand),
    Submenu(usize),
    OpenHomepage(String),
}
enum SelectorStep<T> {
    Continue,
    Done(Option<T>),
}

const fn agent_icon(kind: &AgentKind) -> (&'static str, Color) {
    match kind {
        AgentKind::ClaudeCode => ("✳", Color::Rgb(194, 141, 119)),
        AgentKind::Codex => ("❂", UI.success),
        AgentKind::GeminiCli => ("✦", UI.signal),
        AgentKind::OpenCode => ("▣", UI.cyan),
        AgentKind::Pi => ("π", UI.violet),
        AgentKind::OhMyPi => ("ϟ", UI.amber),
        AgentKind::Cursor => ("❯", Color::Rgb(139, 165, 196)),
        AgentKind::Grok => ("✶", Color::Rgb(168, 176, 196)),
        AgentKind::Goose => ("◈", UI.amber),
        AgentKind::Antigravity => ("▲", UI.cyan),
        AgentKind::Custom(_) => ("◇", UI.text_soft),
    }
}

pub fn select_continuation_target(
    source: &AgentSession,
    options: &[ContinuationTarget],
) -> Result<Option<ContinuationTarget>> {
    if options.is_empty() {
        return Ok(None);
    }
    run_selector(
        options.len(),
        |f, sel| draw_continuation_selector(f, source, options, sel),
        |sel, key| {
            Ok(if key == KeyCode::Enter {
                SelectorStep::Done(options.get(sel).cloned())
            } else {
                SelectorStep::Continue
            })
        },
    )
}

pub fn select_and_launch_agent(
    custom: &BTreeMap<String, CustomAgentSettings>,
    cwd_sessions: &[AgentSession],
) -> Result<Option<NativeResumeCommand>> {
    let mut items: Vec<_> = AgentKind::all_kinds(custom)
        .into_iter()
        .map(|kind| {
            let installed = kind.is_installed(custom);
            let matching: Vec<_> = cwd_sessions.iter().filter(|s| s.kind == kind).collect();
            let latest = matching.first();
            AgentLauncherItem {
                kind,
                installed,
                session_count: matching.len(),
                latest_session_id: latest.map(|s| s.id.clone()),
                latest_session_title: latest.and_then(|s| s.title.clone()),
            }
        })
        .collect();
    items.sort_by_key(|it| !it.installed);
    let picked = run_selector(
        items.len(),
        |f, sel| draw_agent_selector(f, &items, sel, 0),
        |sel, key| {
            let Some(it) = items.get(sel) else {
                return Ok(SelectorStep::Continue);
            };
            match key {
                KeyCode::Char('n') => Ok(SelectorStep::Done(Some(LaunchChoice::Ready(
                    crate::controller::fresh_launch_spec(&it.kind, custom)?,
                )))),
                KeyCode::Char('r') => Ok(SelectorStep::Done(Some(LaunchChoice::Ready(match &it
                    .latest_session_id
                {
                    Some(id) => crate::controller::resume_launch_spec(&it.kind, id, custom)?,
                    None => crate::controller::fresh_launch_spec(&it.kind, custom)?,
                })))),
                KeyCode::Enter if !it.installed => Ok(SelectorStep::Done(Some(
                    LaunchChoice::OpenHomepage(it.kind.homepage_url().to_owned()),
                ))),
                KeyCode::Enter => Ok(SelectorStep::Done(Some(LaunchChoice::Submenu(sel)))),
                _ => Ok(SelectorStep::Continue),
            }
        },
    )?;
    match picked {
        None => Ok(None),
        Some(LaunchChoice::Ready(cmd)) => Ok(Some(cmd)),
        Some(LaunchChoice::OpenHomepage(url)) => crate::controller::open_url(&url).map(|()| None),
        Some(LaunchChoice::Submenu(idx)) => {
            let kind = &items[idx].kind;
            let matching: Vec<_> = cwd_sessions.iter().filter(|s| s.kind == *kind).collect();
            if matching.is_empty() {
                crate::controller::fresh_launch_spec(kind, custom).map(Some)
            } else {
                select_launch_mode_for_agent(kind, custom, &matching)
            }
        }
    }
}

pub fn select_launch_mode_for_agent(
    kind: &AgentKind,
    custom: &BTreeMap<String, CustomAgentSettings>,
    matching: &[&AgentSession],
) -> Result<Option<NativeResumeCommand>> {
    let mut opts = vec![(None, "Start a new session".to_owned())];
    for s in matching {
        opts.push((
            Some(s.id.clone()),
            format!(
                "Resume {} · {}",
                s.id,
                s.title.as_deref().unwrap_or("Untitled session")
            ),
        ));
    }
    run_selector(
        opts.len(),
        |f, sel| draw_mode_selector(f, kind, &opts, sel, 0),
        |sel, key| {
            if key == KeyCode::Enter
                && let Some((id_opt, _)) = opts.get(sel)
            {
                let cmd = match id_opt {
                    None => crate::controller::fresh_launch_spec(kind, custom)?,
                    Some(id) => crate::controller::resume_launch_spec(kind, id, custom)?,
                };
                return Ok(SelectorStep::Done(Some(cmd)));
            }
            Ok(SelectorStep::Continue)
        },
    )
}

fn run_selector<T>(
    len: usize,
    mut draw: impl FnMut(&mut Frame<'_>, usize),
    mut on_key: impl FnMut(usize, KeyCode) -> Result<SelectorStep<T>>,
) -> Result<Option<T>> {
    let mut terminal = ManagedTerminal::enter_with_native_selection()?;
    let mut selected = 0usize;
    loop {
        terminal.terminal.draw(|f| draw(f, selected))?;
        let Event::Key(key) = event::read().context("failed to read terminal input")? else {
            continue;
        };
        if !is_key_press(&key) {
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if len > 0 => selected = (selected + 1).min(len - 1),
            KeyCode::Esc | KeyCode::Char('q') => return Ok(None),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            other => {
                if let SelectorStep::Done(res) = on_key(selected, other)? {
                    return Ok(res);
                }
            }
        }
    }
}

fn agent_selector_row(
    idx: usize,
    selected_index: usize,
    item: &AgentLauncherItem,
    compact: bool,
) -> Row<'static> {
    let sel = idx == selected_index;
    let (icon, icon_col) = agent_icon(&item.kind);
    let (st_txt, st_col) = if item.installed {
        ("Ready", UI.success)
    } else {
        ("Missing", UI.muted)
    };
    let name_c = if item.installed {
        UI.text
    } else if sel {
        UI.text_soft
    } else {
        UI.muted
    };
    let mut cells = vec![
        Cell::from(Line::from(vec![
            bsp(if sel { "> " } else { "  " }, icon_col),
            Span::styled(
                format!("{icon} {} ({})", item.kind.slug(), item.kind),
                if sel { bold(name_c) } else { fg(name_c) },
            ),
        ])),
        Cell::from(badge(st_txt, st_col)),
    ];
    if !compact {
        let info = if item.session_count > 0 {
            format!(
                "{} session(s) here · latest: {}",
                item.session_count,
                item.latest_session_title.as_deref().unwrap_or("Untitled")
            )
        } else {
            "No saved sessions in this directory".into()
        };
        cells.push(Cell::from(sp(
            info,
            if item.session_count > 0 {
                UI.text_soft
            } else {
                UI.muted
            },
        )));
    }
    Row::new(cells).style(row_style(sel))
}

pub(crate) fn draw_agent_selector(
    frame: &mut Frame<'_>,
    items: &[AgentLauncherItem],
    selected_index: usize,
    _tick: usize,
) {
    let installed = items.iter().filter(|i| i.installed).count();
    let chunks = render_chrome(
        frame,
        1,
        " Agent launcher ",
        "Agents",
        vec![
            badge("Local", UI.cyan),
            sp(
                format!("  {installed} of {} available", items.len()),
                UI.text_soft,
            ),
        ],
    );
    let compact = chunks[1].width < 88;
    let rows: Vec<Row> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| agent_selector_row(idx, selected_index, item, compact))
        .collect();
    let (widths, hdrs): (&[Constraint], &[&str]) = if compact {
        (
            &[Constraint::Min(24), Constraint::Length(10)],
            &["Agent", "Status"],
        )
    } else {
        (
            &[
                Constraint::Percentage(35),
                Constraint::Length(10),
                Constraint::Min(30),
            ],
            &["Agent", "Status", "Current directory / sessions"],
        )
    };
    render_table_pane(
        frame,
        chunks[1],
        TablePane {
            rows,
            widths,
            headers: hdrs,
            title: panel_title(
                "Available agents",
                Some(format!("{} total", items.len())),
                true,
            ),
            active: true,
            symbol: "",
            selected: None,
        },
    );
    let footer = if items.get(selected_index).is_none_or(|i| i.installed) {
        hints_line(
            chunks[2].width,
            "Enter:select|n:new|r:resume latest|↑/↓:navigate|q:quit",
            "Enter:select|n:new|r:resume|q:quit",
        )
    } else {
        let hp = items
            .get(selected_index)
            .map_or("", |i| i.kind.homepage_url());
        let short = if hp.len() > 40 {
            format!("{}...", &hp[..37])
        } else {
            hp.to_owned()
        };
        Line::from(vec![
            bsp("[Enter]", UI.signal),
            sp(format!(" homepage {short}"), UI.text_soft),
            sp("  │  ", UI.grid),
            bsp("[q]", UI.signal),
            sp(" quit", UI.text_soft),
        ])
    };
    frame.render_widget(Paragraph::new(footer), chunks[2]);
}

pub(crate) fn draw_mode_selector<T>(
    frame: &mut Frame<'_>,
    kind: &AgentKind,
    options: &[(T, String)],
    selected_index: usize,
    _tick: usize,
) {
    let (icon, ic) = agent_icon(kind);
    let hdr = Line::from(vec![
        bsp(format!(" {icon} "), ic),
        bsp(format!("Choose how to start {kind}"), UI.text),
    ]);
    let labels: Vec<String> = options.iter().map(|(_, l)| l.clone()).collect();
    draw_modal_list(
        frame,
        ModalListSpec {
            frame_title: &format!(" Launch {kind} "),
            card_title: "Launch mode",
            card_line: hdr,
            list_title: "Options",
            labels: &labels,
            selected_index,
            ok_verb: "confirm",
        },
    );
}

pub(crate) fn draw_continuation_selector(
    frame: &mut Frame<'_>,
    source: &AgentSession,
    options: &[ContinuationTarget],
    selected_index: usize,
) {
    let hdr = Line::from(bsp(format!("Continue {} with", source.target()), UI.text));
    let labels: Vec<String> = options
        .iter()
        .map(|o| {
            let m = match o.method {
                ContinuationMethod::NativeImport => "native import",
                ContinuationMethod::Handoff => "handoff to a new session",
            };
            format!("{} · {m}", o.kind)
        })
        .collect();
    draw_modal_list(
        frame,
        ModalListSpec {
            frame_title: " Continue with agent ",
            card_title: "Selected session",
            card_line: hdr,
            list_title: "Targets",
            labels: &labels,
            selected_index,
            ok_verb: "continue",
        },
    );
}

struct ModalListSpec<'a> {
    frame_title: &'a str,
    card_title: &'a str,
    card_line: Line<'a>,
    list_title: &'a str,
    labels: &'a [String],
    selected_index: usize,
    ok_verb: &'a str,
}

fn draw_modal_list(frame: &mut Frame<'_>, spec: ModalListSpec<'_>) {
    let area = frame.area();
    render_canvas(frame);
    let popup = centered_rect(
        area,
        u16::min(85, area.width.saturating_sub(4)),
        u16::min(
            u16::try_from(spec.labels.len() + 7).unwrap_or(20),
            area.height.saturating_sub(4),
        ),
    );
    frame.render_widget(Clear, popup);
    render_header_frame(frame, popup, spec.frame_title);
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .split(popup);
    frame.render_widget(
        Paragraph::new(spec.card_line)
            .block(panel_block(panel_title(spec.card_title, None, true), true)),
        chunks[0],
    );
    let rows: Vec<Row> = spec
        .labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            let sel = i == spec.selected_index;
            Row::new([Cell::from(Span::styled(
                format!("{}{label}", if sel { "> " } else { "  " }),
                if sel { bold(UI.text) } else { fg(UI.text_soft) },
            ))])
            .style(row_style(sel))
        })
        .collect();
    render_table_pane(
        frame,
        chunks[1],
        TablePane {
            rows,
            widths: &[Constraint::Percentage(100)],
            headers: &[],
            title: panel_title(
                spec.list_title,
                Some(format!("{} available", spec.labels.len())),
                false,
            ),
            active: false,
            symbol: "",
            selected: None,
        },
    );
    frame.render_widget(
        Paragraph::new(hints_line(
            chunks[2].width,
            &format!("Enter:{}|↑/↓:navigate|q/Esc:cancel", spec.ok_verb),
            &format!("Enter:{}|q:cancel", spec.ok_verb),
        )),
        chunks[2],
    );
}
