use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use crossterm::event::{self, Event};

use super::BrowseState;
use super::mcp::{McpAction, McpApp, draw_mcp, handle_event as handle_mcp_event};
use super::memory::{
    MemoriesApp, MemoryAction, draw_memories, ensure_memory_preview, handle_memory_input,
};
use super::session::{
    BrowseOutcome, BrowserMode, SessionBrowserCallbacks, SessionBrowserResult, SessionsApp,
    draw_sessions, process_browse_input, process_detail_events, pump_background_search,
};
use super::skill::{SkillAction, SkillsApp, draw_skills, ensure_skill_preview, handle_skill_input};
use super::widgets::{ManagedTerminal, SessionDetailTheme, Surface};
use crate::mcp::{McpDetail, McpRegistration};
use crate::memory::MemoryFile;
use crate::session::{
    AgentSession, DeletionSummary, DetailScope, SessionDetail, SessionProtection,
};
use crate::skill::{AgentSkill, SkillEntry};

pub(crate) type McpProber = Box<dyn FnMut(&McpRegistration) -> Result<McpDetail> + Send>;

pub(crate) enum ShellOutcome {
    Done,
    Resume(AgentSession),
    ContinueWith(AgentSession),
    Fork {
        detail: SessionDetail,
        message: usize,
        native: bool,
    },
}

pub(crate) struct SessionLoad {
    pub sessions: Vec<AgentSession>,
    pub protection: SessionProtection,
    pub detail_theme: SessionDetailTheme,
    pub args: crate::SessionsArgs,
}

pub(crate) trait TuiHost {
    fn load_sessions(&mut self) -> Result<SessionLoad>;
    fn load_session_detail(&self, session: &AgentSession) -> Result<SessionDetail>;
    fn export_session(&self, detail: &SessionDetail, scope: DetailScope) -> Result<PathBuf>;
    fn copy_session(&self, detail: &SessionDetail, scope: DetailScope) -> Result<()>;
    fn delete_session(&self, session: &AgentSession) -> Result<DeletionSummary>;
    fn rename_session(&self, session: &AgentSession, title: &str) -> Result<Option<String>>;
    fn load_skills(&mut self) -> Result<Vec<AgentSkill>>;
    fn load_skill_entry(&mut self, skill: &AgentSkill, path: &Path) -> Result<SkillEntry>;
    fn load_mcp(&mut self) -> Result<Vec<McpRegistration>>;
    fn mcp_prober(&self) -> McpProber;
    fn locate_mcp(&mut self, registration: &McpRegistration) -> Result<usize>;
    fn toggle_mcp(
        &mut self,
        reg: &McpRegistration,
    ) -> Result<(McpRegistration, Vec<McpRegistration>)>;
    fn delete_mcp(&mut self, registration: &McpRegistration) -> Result<Vec<McpRegistration>>;
    fn load_memories(&mut self) -> Result<Vec<MemoryFile>>;
    fn read_memory(&mut self, path: &Path) -> Result<String>;
    fn delete_memory(&mut self, path: &Path) -> Result<PathBuf>;
}

pub(crate) fn run_shell(
    initial: Surface,
    host: &mut dyn TuiHost,
    state: &mut BrowseState,
) -> Result<ShellOutcome> {
    let mut active = initial;
    ensure_surface(active, host, state, false)?;
    let mut prober = host.mcp_prober();
    let (probe_req_tx, probe_req_rx) = mpsc::sync_channel::<(usize, McpRegistration)>(1);
    let (probe_res_tx, probe_res_rx) = mpsc::channel();
    let mut probe_worker = Some(
        thread::Builder::new()
            .name("mena-mcp-probe".into())
            .spawn(move || {
                while let Ok((idx, reg)) = probe_req_rx.recv() {
                    if probe_res_tx.send((idx, prober(&reg))).is_err() {
                        break;
                    }
                }
            })
            .context("failed to start MCP probe worker")?,
    );

    let mut terminal = Some(ManagedTerminal::enter_with_native_selection()?);
    let mut tick = 0usize;
    let outcome = (|| -> Result<ShellOutcome> {
        loop {
            pump_surface_work(active, host, state, &probe_res_rx, &mut probe_worker);
            terminal
                .as_mut()
                .expect("active")
                .terminal
                .draw(|frame| match active {
                    Surface::Sessions => {
                        draw_sessions(frame, state.sessions.as_mut().expect("sessions"), tick);
                    }
                    Surface::Skills => draw_skills(frame, state.skills.as_ref().expect("skills")),
                    Surface::Mcp => draw_mcp(frame, state.mcp.as_mut().expect("mcp")),
                    Surface::Memories => {
                        draw_memories(frame, state.memories.as_mut().expect("memories"));
                    }
                })?;
            tick = tick.wrapping_add(1);

            let bg_active = state
                .sessions
                .as_ref()
                .is_some_and(|s| s.bg_search.is_some())
                || state
                    .mcp
                    .as_ref()
                    .is_some_and(|m| m.probe_in_progress.is_some());
            if bg_active && !event::poll(Duration::from_millis(50))? {
                continue;
            }
            let input = event::read().context("failed to read terminal input")?;
            if let Some(out) = dispatch_surface(
                &mut active,
                host,
                state,
                &mut terminal,
                &probe_req_tx,
                input,
            )? {
                return Ok(out);
            }
        }
    })();

    drop(terminal.take());
    drop(probe_req_tx);
    if let Some(w) = probe_worker.take() {
        let _ = w.join();
    }
    outcome
}

fn pump_surface_work(
    active: Surface,
    host: &mut dyn TuiHost,
    state: &mut BrowseState,
    probe_res_rx: &mpsc::Receiver<(usize, Result<McpDetail>)>,
    probe_worker: &mut Option<thread::JoinHandle<()>>,
) {
    if let Some(mcp_app) = state.mcp.as_mut() {
        while let Ok((i, res)) = probe_res_rx.try_recv() {
            mcp_app.finish_probe(i, res);
        }
        if let Some(i) = mcp_app.probe_in_progress
            && probe_worker
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished)
        {
            let _ = probe_worker.take().expect("worker").join();
            mcp_app.finish_probe(i, Err(anyhow!("MCP probe worker stopped unexpectedly")));
        }
    }
    if let Some(app) = state.sessions.as_mut()
        && app.bg_search.is_some()
    {
        pump_background_search(app);
    }
    if active == Surface::Skills
        && let Some(app) = state.skills.as_mut()
    {
        ensure_skill_preview(app, &mut |s, p| host.load_skill_entry(s, p));
    }
    if active == Surface::Memories
        && let Some(app) = state.memories.as_mut()
    {
        ensure_memory_preview(app, &mut |p| host.read_memory(p));
    }
}

fn with_term<R>(term: &mut Option<ManagedTerminal>, f: impl FnOnce() -> Result<R>) -> Result<R> {
    drop(term.take());
    let res = f();
    *term = Some(ManagedTerminal::enter_with_native_selection()?);
    res
}

fn dispatch_surface(
    active: &mut Surface,
    host: &mut dyn TuiHost,
    state: &mut BrowseState,
    term: &mut Option<ManagedTerminal>,
    probe_tx: &mpsc::SyncSender<(usize, McpRegistration)>,
    input: Event,
) -> Result<Option<ShellOutcome>> {
    match *active {
        Surface::Sessions => {
            match step_sessions(host, state.sessions.as_mut().expect("sessions"), input)? {
                BrowseOutcome::Continue => {}
                BrowseOutcome::Quit => return Ok(Some(ShellOutcome::Done)),
                BrowseOutcome::Action(act) => match *act {
                    SessionBrowserResult::Jump(next) => {
                        *active = next;
                        ensure_surface(*active, host, state, false)?;
                    }
                    SessionBrowserResult::Reload => ensure_surface(*active, host, state, true)?,
                    SessionBrowserResult::Resume(s) => return Ok(Some(ShellOutcome::Resume(s))),
                    SessionBrowserResult::ContinueWith(s) => {
                        return Ok(Some(ShellOutcome::ContinueWith(s)));
                    }
                    SessionBrowserResult::Fork {
                        detail,
                        message,
                        native,
                    } => {
                        return Ok(Some(ShellOutcome::Fork {
                            detail,
                            message,
                            native,
                        }));
                    }
                },
            }
        }
        Surface::Skills => match handle_skill_input(state.skills.as_mut().expect("skills"), &input)
        {
            SkillAction::None => {}
            SkillAction::Quit => return Ok(Some(ShellOutcome::Done)),
            SkillAction::Jump(next) => {
                *active = next;
                ensure_surface(*active, host, state, false)?;
            }
            SkillAction::Reload => ensure_surface(*active, host, state, true)?,
            SkillAction::Open(p) => {
                let app = state.skills.as_mut().expect("skills");
                let res = with_term(term, || crate::editor::open_directory(&p));
                app.status = res.err().map(|e| format!("Open failed: {e:#}"));
                (app.current_detail, app.preview_path) = (None, None);
            }
        },
        Surface::Mcp => {
            let app = state.mcp.as_mut().expect("mcp");
            let action = handle_mcp_event(app, &input);
            match action {
                McpAction::Continue => {}
                McpAction::Quit => return Ok(Some(ShellOutcome::Done)),
                McpAction::Jump(next) => {
                    *active = next;
                    ensure_surface(*active, host, state, false)?;
                }
                McpAction::Reload => ensure_surface(*active, host, state, true)?,
                McpAction::Probe { index } => {
                    if let Err(e) = probe_tx.send((index, app.registrations[index].clone())) {
                        app.finish_probe(index, Err(anyhow!("could not queue MCP probe: {e}")));
                    }
                }
                McpAction::Open { index } | McpAction::Edit { index } => {
                    let is_edit = matches!(action, McpAction::Edit { .. });
                    let reg = app.registrations[index].clone();
                    let res = host.locate_mcp(&reg).and_then(|line| {
                        with_term(term, || {
                            if is_edit {
                                crate::editor::edit_file_at_line(&reg.source, line)
                            } else {
                                crate::editor::open_file_at_line(&reg.source, line)
                            }
                        })?;
                        host.load_mcp()
                    });
                    let (a, d) = if is_edit {
                        ("edit", "edited")
                    } else {
                        ("open", "opened")
                    };
                    app.finish_source_action(index, a, d, res);
                }
                McpAction::Toggle { index } => {
                    let reg = app.registrations[index].clone();
                    app.finish_toggle(index, host.toggle_mcp(&reg));
                }
                McpAction::Delete { index } => {
                    let reg = app.registrations[index].clone();
                    app.finish_delete(index, host.delete_mcp(&reg));
                }
            }
        }
        Surface::Memories => {
            match handle_memory_input(state.memories.as_mut().expect("memories"), &input) {
                MemoryAction::None => {}
                MemoryAction::Quit => return Ok(Some(ShellOutcome::Done)),
                MemoryAction::Jump(next) => {
                    *active = next;
                    ensure_surface(*active, host, state, false)?;
                }
                MemoryAction::Reload => ensure_surface(*active, host, state, true)?,
                MemoryAction::Edit(p) => {
                    let app = state.memories.as_mut().expect("memories");
                    let res = with_term(term, || crate::editor::edit_file_at_line(&p, 1));
                    let lbl = p.file_name().and_then(|n| n.to_str()).unwrap_or("memory");
                    app.status = Some(match res {
                        Ok(()) => (format!("edited {lbl}"), false),
                        Err(e) => (format!("{e:#}"), true),
                    });
                    app.preview = None;
                }
                MemoryAction::Delete { path } => {
                    let app = state.memories.as_mut().expect("memories");
                    app.status = Some(match host.delete_memory(&path) {
                        Ok(r) => {
                            app.apply_deletion(&r);
                            (format!("deleted {}", r.display()), false)
                        }
                        Err(e) => {
                            app.pending_delete = None;
                            (format!("{e:#}"), true)
                        }
                    });
                }
            }
        }
    }
    Ok(None)
}

fn step_sessions(host: &dyn TuiHost, app: &mut SessionsApp, input: Event) -> Result<BrowseOutcome> {
    let mut load = |s: &AgentSession| host.load_session_detail(s);
    let mut exp = |d: &SessionDetail, sc: DetailScope| host.export_session(d, sc);
    let mut cpy = |d: &SessionDetail, sc: DetailScope| host.copy_session(d, sc);
    let mut del = |s: &AgentSession| host.delete_session(s);
    let mut ren = |s: &AgentSession, t: &str| host.rename_session(s, t);
    let mut cbs = SessionBrowserCallbacks {
        load_detail: Some(&mut load),
        export: Some(&mut exp),
        copy: Some(&mut cpy),
        delete: Some(&mut del),
        rename: Some(&mut ren),
    };
    if matches!(app.mode, BrowserMode::Detail | BrowserMode::DetailSearch) {
        return Ok(process_detail_events(app, input, &mut cbs)?
            .map_or(BrowseOutcome::Continue, |r| {
                BrowseOutcome::Action(Box::new(r))
            }));
    }
    Ok(process_browse_input(app, input, &mut cbs))
}

fn ensure_surface(
    surface: Surface,
    host: &mut dyn TuiHost,
    state: &mut BrowseState,
    reload: bool,
) -> Result<()> {
    match surface {
        Surface::Sessions if reload || state.sessions.is_none() => {
            let l = host.load_sessions()?;
            if let Some(app) = state.sessions.as_mut() {
                app.refresh_catalog(l.sessions, l.protection);
            } else {
                let mut app = SessionsApp::new_with_detail_theme(
                    l.sessions,
                    l.protection.exact_active_targets,
                    l.protection.protected_targets,
                    l.detail_theme,
                );
                app.apply_args(&l.args);
                state.sessions = Some(app);
            }
        }
        Surface::Skills if reload || state.skills.is_none() => {
            let skills = host.load_skills()?;
            if let Some(app) = state.skills.as_mut() {
                app.refresh_catalog(skills);
            } else {
                state.skills = Some(SkillsApp::new(skills));
            }
        }
        Surface::Mcp if reload || state.mcp.is_none() => {
            let regs = host.load_mcp()?;
            if let Some(app) = state.mcp.as_mut() {
                let i = app.selected_catalog_index().unwrap_or_default();
                app.replace_registrations(regs, i);
            } else {
                state.mcp = Some(McpApp::new(regs));
            }
        }
        Surface::Memories if reload || state.memories.is_none() => {
            let files = host.load_memories()?;
            if let Some(app) = state.memories.as_mut() {
                app.replace_files(files);
            } else {
                state.memories = Some(MemoriesApp::new(files));
            }
        }
        _ => {}
    }
    Ok(())
}
