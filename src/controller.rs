use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use crate::continuation::{continuation_targets, prepare_continuation};
use crate::mcp::{McpCatalog, McpDetail, McpProbeStatus, McpRegistration};
use crate::memory::{MemoryCatalog, MemoryFile};
use crate::process::{AgentKind, LiveAgent, discover_live_agents, installed_agents};
use crate::session::{
    AgentSession, DeletionSummary, DetailScope, NativeResumeCommand, SessionCatalog, SessionDetail,
    SessionProtection, native_resume_command, session_provider_slugs,
};
use crate::settings::{CustomAgentSettings, Settings};
use crate::skill::{AgentSkill, SkillCatalog, SkillEntry};
use crate::tui::{
    BrowseState, SessionLoad, ShellOutcome, TuiHost, run_shell,
    widgets::{SessionDetailTheme, Surface},
};
pub use crate::ui;
use crate::view::{
    DoctorReport, render_doctor_report, render_mcp_detail, render_mcp_table, render_memory_detail,
    render_memory_table, render_process_table, render_session_detail_text, render_session_table,
    render_skill_detail, render_skill_table,
};
use crate::{
    AgentLaunchArgs, DoctorArgs, McpArgs, McpSubcommand, MemoriesArgs, MemorySubcommand, PsArgs,
    SessionSubcommand, SessionsArgs, SkillSubcommand, SkillsArgs, TrashCommand,
};

const PROTECTION_SNAPSHOT_WINDOW: Duration = Duration::from_millis(250);

fn is_tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn home_dir() -> Result<PathBuf> {
    dirs::home_dir().context("could not resolve the home directory")
}

fn print_json<T: Serialize + ?Sized>(val: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(val)?);
    Ok(())
}

struct LiveHost<'a> {
    settings: &'a Settings,
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    sessions_args: SessionsArgs,
    skills_args: SkillsArgs,
    mcp_args: McpArgs,
    memories_args: MemoriesArgs,
    session_catalog: Option<SessionCatalog>,
    skill_catalog: Option<SkillCatalog>,
    mcp_shared: Arc<RwLock<Option<Arc<McpCatalog>>>>,
    memory_catalog: Option<MemoryCatalog>,
    clipboard: RefCell<crate::clipboard::SessionClipboard>,
    protection_cache: RefCell<Option<(Instant, SessionProtection)>>,
}

impl<'a> LiveHost<'a> {
    fn new(settings: &'a Settings) -> Self {
        Self {
            settings,
            home: dirs::home_dir(),
            cwd: std::env::current_dir().ok(),
            sessions_args: SessionsArgs::default(),
            skills_args: SkillsArgs::default(),
            mcp_args: McpArgs::default(),
            memories_args: MemoriesArgs::default(),
            session_catalog: None,
            skill_catalog: None,
            mcp_shared: Arc::new(RwLock::new(None)),
            memory_catalog: None,
            clipboard: RefCell::new(crate::clipboard::SessionClipboard::default()),
            protection_cache: RefCell::new(None),
        }
    }

    fn current_mcp_catalog(&self) -> Result<Arc<McpCatalog>> {
        if let Some(cat) = self
            .mcp_shared
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            return Ok(Arc::clone(cat));
        }
        let cat = Arc::new(McpCatalog::scan(self.home.as_deref(), self.cwd.as_deref())?);
        *self
            .mcp_shared
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&cat));
        Ok(cat)
    }
}

impl TuiHost for LiveHost<'_> {
    fn load_sessions(&mut self) -> Result<SessionLoad> {
        let provider = parse_session_provider(self.sessions_args.provider.as_deref())?;
        let home = self
            .home
            .as_deref()
            .context("could not resolve the home directory for agent sessions")?;
        let catalog = SessionCatalog::scan_provider(
            home,
            provider.as_ref(),
            self.sessions_args.include_empty,
            self.sessions_args.include_archived,
        )?;
        let protection = session_protection(&catalog, self.settings)?;
        let sessions = catalog.sessions().to_vec();
        self.session_catalog = Some(catalog);
        *self.protection_cache.borrow_mut() = None;
        Ok(SessionLoad {
            sessions,
            protection,
            detail_theme: SessionDetailTheme::from(&self.settings.ui.session_detail.colors),
            args: self.sessions_args.clone(),
        })
    }

    fn load_session_detail(&self, session: &AgentSession) -> Result<SessionDetail> {
        self.session_catalog
            .as_ref()
            .context("session catalog not loaded")?
            .detail(session)
    }

    fn export_session(&self, detail: &SessionDetail, scope: DetailScope) -> Result<PathBuf> {
        let dir = self
            .cwd
            .as_deref()
            .context("failed to resolve the session export directory")?;
        crate::export::export_session_detail(detail, dir, scope)
    }

    fn copy_session(&self, detail: &SessionDetail, scope: DetailScope) -> Result<()> {
        self.clipboard.borrow_mut().copy_detail(detail, scope)
    }

    fn delete_session(&self, session: &AgentSession) -> Result<DeletionSummary> {
        let catalog = self
            .session_catalog
            .as_ref()
            .context("session catalog not loaded")?;
        let protected = {
            let mut cache = self.protection_cache.borrow_mut();
            if cache
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() >= PROTECTION_SNAPSHOT_WINDOW)
            {
                *cache = Some((Instant::now(), session_protection(catalog, self.settings)?));
            }
            cache
                .as_ref()
                .expect("protection snapshot")
                .1
                .protected_targets
                .contains(&session.target())
        };
        if protected {
            bail!("cannot delete a session that may be attached to a running agent");
        }
        catalog.delete_session(session)
    }

    fn rename_session(&self, session: &AgentSession, title: &str) -> Result<Option<String>> {
        self.session_catalog
            .as_ref()
            .context("session catalog not loaded")?
            .set_title(session, title)
    }

    fn load_skills(&mut self) -> Result<Vec<AgentSkill>> {
        let catalog = SkillCatalog::scan(self.home.as_deref(), self.cwd.as_deref())?;
        let filtered = catalog.filter(
            self.skills_args.provider.as_deref(),
            self.skills_args.scope.as_deref(),
        )?;
        self.skill_catalog = Some(catalog);
        Ok(filtered)
    }

    fn load_skill_entry(&mut self, skill: &AgentSkill, path: &Path) -> Result<SkillEntry> {
        self.skill_catalog
            .as_ref()
            .context("skill catalog not loaded")?
            .entry(skill, path)
    }

    fn load_mcp(&mut self) -> Result<Vec<McpRegistration>> {
        let catalog = Arc::new(McpCatalog::scan(self.home.as_deref(), self.cwd.as_deref())?);
        let regs = catalog
            .select(
                self.mcp_args.provider.as_deref(),
                self.mcp_args.scope.as_deref(),
                self.mcp_args.source.as_deref(),
            )?
            .into_iter()
            .cloned()
            .collect();
        *self
            .mcp_shared
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(catalog);
        Ok(regs)
    }

    fn mcp_prober(&self) -> Box<dyn FnMut(&McpRegistration) -> Result<McpDetail> + Send> {
        let (shared, home, cwd) = (
            Arc::clone(&self.mcp_shared),
            self.home.clone(),
            self.cwd.clone(),
        );
        Box::new(move |reg| {
            let existing = shared
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .map(Arc::clone);
            let cat = if let Some(c) = existing {
                c
            } else {
                let c = Arc::new(McpCatalog::scan(home.as_deref(), cwd.as_deref())?);
                *shared.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&c));
                c
            };
            cat.inspect_current_registration_with_probe(reg, 10)
        })
    }

    fn locate_mcp(&mut self, reg: &McpRegistration) -> Result<usize> {
        self.current_mcp_catalog()?.source_line(reg)
    }

    fn toggle_mcp(
        &mut self,
        reg: &McpRegistration,
    ) -> Result<(McpRegistration, Vec<McpRegistration>)> {
        let updated = self.current_mcp_catalog()?.toggle_enabled(reg)?;
        Ok((updated, self.load_mcp()?))
    }

    fn delete_mcp(&mut self, reg: &McpRegistration) -> Result<Vec<McpRegistration>> {
        self.current_mcp_catalog()?.delete_registration(reg)?;
        self.load_mcp()
    }

    fn load_memories(&mut self) -> Result<Vec<MemoryFile>> {
        let catalog = MemoryCatalog::scan(self.home.as_deref(), self.cwd.as_deref())?;
        let files = catalog.filter(
            self.memories_args.provider.as_deref(),
            self.memories_args.scope.as_deref(),
        )?;
        self.memory_catalog = Some(catalog);
        Ok(files)
    }

    fn read_memory(&mut self, path: &Path) -> Result<String> {
        self.memory_catalog
            .as_ref()
            .context("memory catalog not loaded")?
            .read(path)
    }

    fn delete_memory(&mut self, path: &Path) -> Result<PathBuf> {
        self.memory_catalog
            .as_ref()
            .context("memory catalog not loaded")?
            .delete(path)
    }
}

pub fn run_unified_tui(settings: &Settings) -> Result<()> {
    run_shell_host(Surface::Sessions, settings, |_| {})
}

fn run_shell_host(
    initial: Surface,
    settings: &Settings,
    configure: impl FnOnce(&mut LiveHost<'_>),
) -> Result<()> {
    let mut host = LiveHost::new(settings);
    configure(&mut host);
    let mut state = BrowseState::default();
    match run_shell(initial, &mut host, &mut state)? {
        ShellOutcome::Done => Ok(()),
        ShellOutcome::Resume(s) => resume_target(&s.target(), settings),
        ShellOutcome::ContinueWith(s) => {
            let cat = host
                .session_catalog
                .as_ref()
                .context("session catalog not loaded")?;
            continue_with_agent(cat, &s, settings)
        }
        ShellOutcome::Fork {
            detail,
            message,
            native,
        } => {
            let cat = host
                .session_catalog
                .as_ref()
                .context("session catalog not loaded")?;
            fork_from_message(cat, &detail, message, native, settings)
        }
    }
}

/// Execute `mena doctor` checks across local agents, live processes, and catalogs.
///
/// # Errors
///
/// Returns an error when JSON output fails to serialize.
struct DoctorScan {
    live_count: usize,
    session_counts: BTreeMap<String, usize>,
    skill_count: usize,
    mcp_counts: (usize, usize, usize),
    memory_count: usize,
    warnings: Vec<String>,
}

fn collect_doctor_scans(
    custom: &BTreeMap<String, CustomAgentSettings>,
    home: Option<&Path>,
    cwd: Option<&Path>,
) -> DoctorScan {
    let (live, sess, sk, mcp, mem) = std::thread::scope(|s| {
        let t_live = s.spawn(|| discover_live_agents(custom).map_or(0, |a| a.len()));
        let t_sess = s.spawn(|| home.map(|h| SessionCatalog::scan_provider(h, None, false, false)));
        let t_sk = s.spawn(|| SkillCatalog::scan(home, cwd));
        let t_mcp = s.spawn(|| McpCatalog::scan(home, cwd));
        let t_mem = s.spawn(|| MemoryCatalog::scan(home, cwd));
        (
            t_live.join().unwrap_or(0),
            t_sess.join().ok().flatten(),
            t_sk.join().ok(),
            t_mcp.join().ok(),
            t_mem.join().ok(),
        )
    });
    let (mut warnings, mut session_counts) = (Vec::new(), BTreeMap::<String, usize>::new());
    if let Some(res) = sess {
        match res {
            Ok(cat) => {
                for s in cat.sessions() {
                    *session_counts.entry(s.kind.slug().to_owned()).or_default() += 1;
                }
                warnings.extend(cat.warnings().iter().cloned());
            }
            Err(e) => warnings.push(format!("sessions: {e:#}")),
        }
    }
    let skill_count = match sk {
        Some(Ok(c)) => c.skills().len(),
        Some(Err(e)) => {
            warnings.push(format!("skills: {e:#}"));
            0
        }
        None => 0,
    };
    let mcp_counts = match mcp {
        Some(Ok(c)) => {
            let regs = c.registrations();
            let invalid = regs.iter().filter(|r| !r.valid).count();
            let enabled = regs.iter().filter(|r| r.valid && r.enabled).count();
            let disabled = regs.iter().filter(|r| r.valid && !r.enabled).count();
            warnings.extend(regs.iter().flat_map(|r| {
                r.warnings
                    .iter()
                    .map(|w| format!("mcp {}: {w}", r.selector))
            }));
            (enabled, disabled, invalid)
        }
        Some(Err(e)) => {
            warnings.push(format!("mcp: {e:#}"));
            (0, 0, 1)
        }
        None => (0, 0, 1),
    };
    let memory_count = match mem {
        Some(Ok(c)) => c.files().len(),
        Some(Err(e)) => {
            warnings.push(format!("memories: {e:#}"));
            0
        }
        None => 0,
    };
    DoctorScan {
        live_count: live,
        session_counts,
        skill_count,
        mcp_counts,
        memory_count,
        warnings,
    }
}

pub fn run_doctor(args: &DoctorArgs, settings: &Settings) -> Result<()> {
    let (config_path, home, cwd) = (
        crate::settings::config_path(),
        dirs::home_dir(),
        std::env::current_dir().ok(),
    );
    let config_exists = config_path.is_file();
    let installed_set = installed_agents(&settings.agent.custom);
    let installed: Vec<(AgentKind, bool)> = AgentKind::all_kinds(&settings.agent.custom)
        .into_iter()
        .map(|k| {
            let ok = installed_set.contains(&k);
            (k, ok)
        })
        .collect();
    let scan = collect_doctor_scans(&settings.agent.custom, home.as_deref(), cwd.as_deref());
    if args.json {
        return print_json(&serde_json::json!({
            "config": {"path": config_path, "exists": config_exists},
            "agents": installed.iter().map(|(k, ok)| serde_json::json!({"agent": k.slug(), "installed": ok})).collect::<Vec<_>>(),
            "live_processes": scan.live_count,
            "sessions": {"total": scan.session_counts.values().sum::<usize>(), "by_provider": scan.session_counts},
            "skills": scan.skill_count,
            "mcp": {"enabled": scan.mcp_counts.0, "disabled": scan.mcp_counts.1, "invalid": scan.mcp_counts.2},
            "memories": scan.memory_count,
            "warnings": scan.warnings,
        }));
    }
    let by_provider: Vec<(&str, usize)> = scan
        .session_counts
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    print!(
        "{}",
        render_doctor_report(&DoctorReport {
            config_path: &config_path,
            config_exists,
            installed: &installed,
            live_count: scan.live_count,
            sessions_by_provider: &by_provider,
            session_warnings: &scan.warnings,
            skill_count: scan.skill_count,
            mcp_counts: scan.mcp_counts,
            memory_count: scan.memory_count,
        })
    );
    Ok(())
}

/// Execute `mena mcp` without contacting any configured server unless an
/// inspect request includes `--probe` or the user explicitly presses `p` in
/// the interactive browser.
///
/// # Errors
///
/// Returns an error when a configuration is invalid, a selector is ambiguous,
/// or a requested live probe cannot be performed.
pub fn run_mcp(args: &McpArgs, settings: &Settings) -> Result<()> {
    let cwd = std::env::current_dir().context("could not resolve current directory")?;
    let catalog = McpCatalog::scan(dirs::home_dir().as_deref(), Some(&cwd))?;
    if let Some(cmd) = &args.command {
        return run_mcp_subcommand(cmd, args, &catalog);
    }
    let regs = catalog.select(
        args.provider.as_deref(),
        args.scope.as_deref(),
        args.source.as_deref(),
    )?;
    if args.json {
        print_json(&regs)
    } else if is_tty() && !args.list {
        run_shell_host(Surface::Mcp, settings, |h| h.mcp_args = args.clone())
    } else if regs.is_empty() {
        ui::info("no MCP registrations discovered");
        Ok(())
    } else {
        print!("{}", render_mcp_table(&regs));
        Ok(())
    }
}

fn run_mcp_subcommand(cmd: &McpSubcommand, args: &McpArgs, catalog: &McpCatalog) -> Result<()> {
    let (prov, scope, src) = (
        args.provider.as_deref(),
        args.scope.as_deref(),
        args.source.as_deref(),
    );
    match cmd {
        McpSubcommand::Inspect {
            name,
            probe,
            timeout,
            json,
        } => {
            let detail = if *probe {
                catalog.inspect_with_probe(name, prov, scope, src, *timeout)?
            } else {
                catalog.inspect(name, prov, scope, src)?
            };
            let fail = detail.probe.as_ref().and_then(|p| {
                (!matches!(p.status, McpProbeStatus::Success | McpProbeStatus::Partial))
                    .then(|| p.error.clone().unwrap_or_else(|| p.status.to_string()))
            });
            if *json || args.json {
                print_json(&detail)?;
            } else {
                print!("{}", render_mcp_detail(&detail));
            }
            if let Some(err) = fail {
                bail!("live MCP probe did not succeed: {err}");
            }
        }
        McpSubcommand::Open { name } => {
            if args.json {
                bail!("--json cannot be used with `mena mcp open`");
            }
            let detail = catalog.inspect(name, prov, scope, src)?;
            let line = catalog.source_line(&detail.registration)?;
            crate::editor::open_file_at_line(&detail.registration.source, line)?;
            ui::success(format!(
                "opened MCP config {}",
                detail.registration.source.display()
            ));
        }
        McpSubcommand::Toggle { name, json } => {
            let detail = catalog.inspect(name, prov, scope, src)?;
            let u = catalog.toggle_enabled(&detail.registration)?;
            if *json || args.json {
                print_json(&u)?;
            } else {
                ui::success(format!(
                    "{} -> {}",
                    u.selector,
                    if u.enabled { "enabled" } else { "disabled" }
                ));
            }
        }
    }
    Ok(())
}

/// Execute `mena memories` with purely static discovery and bounded reads.
///
/// # Errors
///
/// Returns an actionable error when a selector is ambiguous, a file cannot be
/// read within the size bound, or a deletion is refused by validation.
pub fn run_memories(args: &MemoriesArgs, settings: &Settings) -> Result<()> {
    let cwd = std::env::current_dir().context("could not resolve current directory")?;
    let catalog = MemoryCatalog::scan(dirs::home_dir().as_deref(), Some(&cwd))?;
    let (prov, scope) = (args.provider.as_deref(), args.scope.as_deref());
    match &args.command {
        Some(MemorySubcommand::Inspect { name, json }) => {
            let detail = catalog.inspect(name, prov, scope)?;
            if *json || args.json {
                print_json(&detail)?;
            } else {
                print!("{}", render_memory_detail(&detail));
            }
        }
        Some(MemorySubcommand::Open { name }) => {
            if args.json {
                bail!("--json cannot be used with `mena memories open`");
            }
            let file = catalog.resolve(name, prov, scope)?;
            crate::editor::edit_file_at_line(&file.path, 1)?;
            ui::success(format!("edited memory file {}", file.path.display()));
        }
        Some(MemorySubcommand::Delete { name }) => {
            if args.json {
                bail!("--json cannot be used with `mena memories delete`");
            }
            let file = catalog.resolve(name, prov, scope)?;
            print!("delete memory file {}? [y/N] ", file.path.display());
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if answer.trim() != "y" {
                bail!("aborted; memory file was not deleted");
            }
            let removed = catalog.delete(&file.path)?;
            ui::success(format!("deleted memory file {}", removed.display()));
        }
        None => {
            let filtered = catalog.filter(prov, scope)?;
            if args.json {
                print_json(&filtered)?;
            } else if is_tty() && !args.list {
                return run_shell_host(Surface::Memories, settings, |h| {
                    h.memories_args = args.clone();
                });
            } else if filtered.is_empty() {
                ui::info("no memory files discovered");
            } else {
                print!("{}", render_memory_table(&filtered));
            }
        }
    }
    Ok(())
}

pub fn run_agent(args: &AgentLaunchArgs, settings: &Settings) -> Result<()> {
    let cwd = std::env::current_dir().context("could not resolve current working directory")?;
    let custom = &settings.agent.custom;
    let kind = args
        .provider
        .as_deref()
        .map(|p| resolve_agent_kind(p, custom))
        .transpose()?;
    let catalog = if args.fresh {
        SessionCatalog::default()
    } else {
        scan_sessions(kind.as_ref(), false, false)?
    };
    let cwd_sessions: Vec<AgentSession> = catalog
        .sessions()
        .iter()
        .filter(|s| {
            !s.is_subagent
                && s.project
                    .as_deref()
                    .is_some_and(|p| crate::session::paths_equivalent(p, &cwd))
        })
        .cloned()
        .collect();
    if let Some(kind) = kind {
        launch_agent_with_options(&kind, args, &cwd_sessions, custom)?;
    } else if is_tty() {
        if let Some(spec) = crate::tui::select_and_launch_agent(custom, &cwd_sessions)? {
            execute_launch(&spec)?;
        }
    } else {
        print_agent_launch_help(custom, &cwd_sessions);
    }
    Ok(())
}

/// Print a one-shot, read-only snapshot of recognized agent processes.
///
/// # Errors
///
/// Returns an error when process discovery or JSON serialization fails.
pub fn run_ps(args: &PsArgs, settings: &Settings) -> Result<()> {
    let agents = discover_live_agents(&settings.agent.custom)?;
    if args.json {
        let values: Vec<_> = agents
            .iter()
            .map(|a| process_list_json(a, args.verbose))
            .collect();
        print_json(&values)?;
    } else {
        print!("{}", render_process_table(&agents, args.verbose));
    }
    Ok(())
}

fn resolve_agent_kind(
    slug: &str,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<AgentKind> {
    if let Some(kind) = AgentKind::from_slug(slug) {
        return Ok(kind);
    }
    if custom.contains_key(slug) {
        return Ok(AgentKind::Custom(slug.to_owned()));
    }
    let extra = if custom.is_empty() {
        String::new()
    } else {
        format!(
            ", {}",
            custom.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    };
    bail!(
        "unsupported agent provider `{slug}`; available providers: claude, codex, goose, gemini, grok, omp, opencode, pi, cursor, agy{extra}"
    )
}

pub fn fresh_launch_spec(
    kind: &AgentKind,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<NativeResumeCommand> {
    let program = kind
        .executable_name(custom)
        .with_context(|| format!("agent `{}` defines no executable", kind.slug()))?;
    Ok(NativeResumeCommand {
        program: program.to_owned(),
        args: Vec::new(),
    })
}

pub fn resume_launch_spec(
    kind: &AgentKind,
    session_id: &str,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<NativeResumeCommand> {
    match kind {
        AgentKind::Custom(name) => {
            let spec = custom
                .get(name)
                .with_context(|| format!("custom agent `{name}` not found in configuration"))?;
            custom_resume_spec(name, spec, session_id)
        }
        _ => native_resume_command(kind, session_id),
    }
}

fn launch_agent_with_options(
    kind: &AgentKind,
    args: &AgentLaunchArgs,
    cwd_sessions: &[AgentSession],
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<()> {
    let matching: Vec<&AgentSession> = cwd_sessions.iter().filter(|s| s.kind == *kind).collect();
    let spec = if args.fresh {
        fresh_launch_spec(kind, custom)?
    } else if let Some(ref id) = args.session {
        resume_launch_spec(kind, id, custom)?
    } else if args.resume {
        let latest = matching.first().with_context(|| {
            format!(
                "no saved session for `{}` found in current directory",
                kind.slug()
            )
        })?;
        resume_launch_spec(kind, &latest.id, custom)?
    } else if matching.is_empty() {
        fresh_launch_spec(kind, custom)?
    } else if is_tty() {
        let Some(chosen) = crate::tui::select_launch_mode_for_agent(kind, custom, &matching)?
        else {
            return Ok(());
        };
        chosen
    } else {
        resume_launch_spec(kind, &matching[0].id, custom)?
    };
    execute_launch(&spec)
}

pub fn execute_launch(spec: &NativeResumeCommand) -> Result<()> {
    ui::info(format!("launching `{}`", spec.program));
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        bail!("failed to exec `{}`: {err}", spec.program);
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status().with_context(|| {
            format!(
                "failed to start `{}`; install it or ensure it is available on PATH",
                spec.program
            )
        })?;
        if !status.success() {
            bail!("{} exited with status {status}", spec.program);
        }
        Ok(())
    }
}

pub fn open_url(url: &str) -> Result<()> {
    if url.is_empty() {
        bail!("no URL associated with this agent");
    }
    ui::info(format!("opening homepage: {url}"));
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/c", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = Command::new("xdg-open");
    let status = cmd
        .arg(url)
        .status()
        .with_context(|| format!("failed to open URL `{url}`"))?;
    if !status.success() {
        bail!("browser command exited with status {status}");
    }
    Ok(())
}

fn print_agent_launch_help(
    custom: &BTreeMap<String, CustomAgentSettings>,
    cwd_sessions: &[AgentSession],
) {
    println!("Available developer agents for current directory:\n");
    for kind in AgentKind::all_kinds(custom) {
        let status = if kind.is_installed(custom) {
            "[installed]"
        } else {
            "[not in PATH]"
        };
        let count = cwd_sessions.iter().filter(|s| s.kind == kind).count();
        let info = if count > 0 {
            format!("{count} session(s) in cwd")
        } else {
            "no saved sessions in cwd".to_owned()
        };
        println!("  {:<12} {status:<15} ({info})", kind.slug());
    }
    println!("\nRun `mena agent <provider>` to launch an agent directly.");
}

pub fn run_sessions(args: &SessionsArgs, settings: &Settings) -> Result<()> {
    let provider = parse_session_provider(args.provider.as_deref())?;
    if let Some(cmd) = &args.command {
        return run_session_subcommand(cmd, args, provider.as_ref(), settings);
    }
    if !args.json && !args.list && is_tty() {
        return run_shell_host(Surface::Sessions, settings, |h| {
            h.sessions_args = args.clone();
        });
    }
    let catalog = scan_sessions(provider.as_ref(), args.include_empty, args.include_archived)?;
    let sessions = listed_sessions(&catalog, args);
    if args.json {
        let values: Vec<_> = sessions.iter().map(session_list_json).collect();
        print_json(&values)
    } else {
        print!("{}", render_session_table(&sessions));
        Ok(())
    }
}

fn run_session_subcommand(
    cmd: &SessionSubcommand,
    args: &SessionsArgs,
    provider: Option<&AgentKind>,
    settings: &Settings,
) -> Result<()> {
    match cmd {
        SessionSubcommand::Rename { target, title } => {
            rename_session(args, settings, target, title)
        }
        SessionSubcommand::Restore { target }
        | SessionSubcommand::Trash {
            command: TrashCommand::Restore { target },
        } => {
            let restored = crate::session::restore_session(&home_dir()?, target)?;
            ui::success(format!("restored {restored}"));
            Ok(())
        }
        SessionSubcommand::Relocate { from, to, yes } => {
            relocate_claude_project(from, to, yes.as_deref())
        }
        SessionSubcommand::Search { query, limit, json } => {
            let cat = scan_sessions(provider, args.include_empty, args.include_archived)?;
            let hits = cat.search_transcripts(query, usize::from(*limit));
            if *json || args.json {
                print_json(&hits)?;
            } else if hits.is_empty() {
                ui::info("no transcript matches found");
            } else {
                for h in hits {
                    println!("{}\t{}", h.target, h.snippet);
                }
            }
            Ok(())
        }
        SessionSubcommand::Inspect { target, all, json } => {
            let detail = resolve_session_detail(target, args, settings)?;
            let scope = if *all {
                DetailScope::All
            } else {
                DetailScope::Conversation
            };
            if *json || args.json {
                let messages: Vec<_> = detail
                    .messages_in(scope)
                    .map(|m| {
                        serde_json::json!({
                            "kind": m.kind.label(),
                            "timestamp": m.timestamp,
                            "model": m.model,
                            "content": m.content,
                        })
                    })
                    .collect();
                print_json(&serde_json::json!({
                    "target": detail.session.target(),
                    "session": session_list_json(&detail.session),
                    "scope": scope.label(),
                    "messages": messages,
                }))?;
            } else {
                print!("{}", render_session_detail_text(&detail, scope));
            }
            Ok(())
        }
        SessionSubcommand::Resume { target } => resume_target(target, settings),
        SessionSubcommand::Export { target, out, all } => {
            let detail = resolve_session_detail(target, args, settings)?;
            let scope = if *all {
                DetailScope::All
            } else {
                DetailScope::Conversation
            };
            let path = if let Some(p) = out {
                crate::fs::atomic_write(
                    p,
                    crate::export::render_session_detail_markdown(&detail, scope).as_bytes(),
                )?;
                p.clone()
            } else {
                let dir = std::env::current_dir()
                    .context("failed to resolve the session export directory")?;
                crate::export::export_session_detail(&detail, &dir, scope)?
            };
            ui::success(format!("exported session to {}", path.display()));
            Ok(())
        }
        SessionSubcommand::Trash {
            command: TrashCommand::List { json },
        } => {
            let entries = crate::session::list_trashed_sessions(&home_dir()?)?;
            if *json || args.json {
                print_json(&entries)?;
            } else if entries.is_empty() {
                ui::info("trash is empty");
            } else {
                for e in entries {
                    println!("{:<36} {:>3} files  {}", e.target, e.files, e.entry);
                }
            }
            Ok(())
        }
    }
}

fn resolve_session_detail(
    target: &str,
    args: &SessionsArgs,
    settings: &Settings,
) -> Result<SessionDetail> {
    let (provider, session_id) = split_session_selector(target, &settings.agent.custom);
    if let Some(name) = provider.filter(|n| settings.agent.custom.contains_key(*n)) {
        bail!("custom agent `{name}` does not manage a local session catalog");
    }
    let kind = match provider {
        Some(p) => AgentKind::from_slug(p),
        None => parse_session_provider(args.provider.as_deref())?,
    };
    let cat = scan_sessions(kind.as_ref(), args.include_empty, args.include_archived)?;
    cat.detail(cat.resolve(provider, session_id)?)
}

fn fork_from_message(
    catalog: &SessionCatalog,
    detail: &SessionDetail,
    message: usize,
    native: bool,
    settings: &Settings,
) -> Result<()> {
    if native {
        let cmd = catalog.fork_native(detail, message)?;
        ui::success("created a native fork through the selected completed turn");
        return run_session_command(
            &cmd,
            detail.session.project.as_deref(),
            &format!(
                "{} with {}",
                detail.session.target(),
                detail.session.kind.slug()
            ),
            &format!(
                "continuing {} with {}",
                detail.session.target(),
                detail.session.kind.slug()
            ),
            &format!("continuing {}", detail.session.target()),
        );
    }
    let targets: Vec<_> = [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::OhMyPi]
        .into_iter()
        .filter(|k| k.is_installed(&settings.agent.custom))
        .map(|kind| crate::continuation::ContinuationTarget {
            kind,
            method: crate::continuation::ContinuationMethod::Handoff,
        })
        .collect();
    let target = if let Some(t) = targets
        .iter()
        .find(|t| t.kind == detail.session.kind)
        .cloned()
    {
        Some(t)
    } else if targets.is_empty() {
        bail!("install claude, codex, or omp to start a context fork")
    } else {
        crate::tui::select_continuation_target(&detail.session, &targets)?
    };
    if let Some(t) = target {
        let fork = crate::continuation::prepare_message_fork(detail, message, &t.kind)?;
        run_session_command(
            fork.command(),
            detail.session.project.as_deref(),
            &format!("{} with {}", detail.session.target(), t.kind.slug()),
            &format!(
                "continuing {} with {}",
                detail.session.target(),
                t.kind.slug()
            ),
            &format!("continuing {}", detail.session.target()),
        )?;
    }
    Ok(())
}

fn rename_session(
    args: &SessionsArgs,
    settings: &Settings,
    target: &str,
    title: &str,
) -> Result<()> {
    if args.json {
        bail!("--json cannot be used with `mena ss rename`");
    }
    let provider = parse_session_provider(args.provider.as_deref())?;
    let catalog = scan_sessions(provider.as_ref(), args.include_empty, args.include_archived)?;
    let (sel_prov, id) = split_session_selector(target, &settings.agent.custom);
    let session = catalog
        .resolve(provider.as_ref().map(AgentKind::slug).or(sel_prov), id)?
        .clone();
    match catalog.set_title(&session, title)? {
        Some(t) => ui::success(format!("renamed {} to {t}", session.target())),
        None => ui::success(format!(
            "restored the native title for {}",
            session.target()
        )),
    }
    Ok(())
}

fn continue_with_agent(
    catalog: &SessionCatalog,
    session: &AgentSession,
    settings: &Settings,
) -> Result<()> {
    let targets: Vec<_> = continuation_targets(&session.kind)
        .into_iter()
        .filter(|t| t.kind.is_installed(&settings.agent.custom))
        .collect();
    if targets.is_empty() {
        bail!("no supported continuation target is installed; install claude, codex, or omp");
    }
    let Some(target) = crate::tui::select_continuation_target(session, &targets)? else {
        return Ok(());
    };
    let prepared = prepare_continuation(session, &target, || catalog.detail(session))?;
    if target.kind == AgentKind::OhMyPi {
        ui::info(format!(
            "OMP will open its importer; select {}",
            session.target()
        ));
    }
    if let Some(p) = prepared.handoff_path() {
        ui::info(format!("created temporary private handoff {}", p.display()));
    }
    run_session_command(
        prepared.command(),
        session.project.as_deref(),
        &format!("{} with {}", session.target(), target.kind.slug()),
        &format!(
            "continuing {} with {}",
            session.target(),
            target.kind.slug()
        ),
        &format!("continuing {}", session.target()),
    )
}

fn run_session_command(
    spec: &NativeResumeCommand,
    project: Option<&Path>,
    missing_label: &str,
    info_msg: &str,
    exit_label: &str,
) -> Result<()> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    if let Some(proj) = project {
        if !proj.is_dir() {
            bail!(
                "cannot continue {missing_label} because its project directory no longer exists: {}",
                proj.display()
            );
        }
        cmd.current_dir(proj);
    }
    ui::info(info_msg);
    let status = cmd.status().with_context(|| {
        format!(
            "failed to start `{}`; install it or ensure it is available on PATH",
            spec.program
        )
    })?;
    if !status.success() {
        bail!(
            "{} exited without {exit_label} (status: {status})",
            spec.program
        );
    }
    Ok(())
}

/// Execute `mena skills` operations.
///
/// # Errors
///
/// Returns an error if scanning fails or a targeted skill is missing.
pub fn run_skills(args: &SkillsArgs, settings: &Settings) -> Result<()> {
    let catalog = SkillCatalog::scan(
        dirs::home_dir().as_deref(),
        std::env::current_dir().ok().as_deref(),
    )?;
    if let Some(SkillSubcommand::Inspect { name, json }) = &args.command {
        let detail = catalog.inspect(name, args.provider.as_deref(), args.scope.as_deref())?;
        return if *json || args.json {
            print_json(&detail)
        } else {
            print!("{}", render_skill_detail(&detail));
            Ok(())
        };
    }
    let filtered = catalog.filter(args.provider.as_deref(), args.scope.as_deref())?;
    if args.json {
        print_json(&filtered)
    } else if is_tty() && !args.list {
        run_shell_host(Surface::Skills, settings, |h| h.skills_args = args.clone())
    } else if filtered.is_empty() {
        ui::info("no skills discovered");
        Ok(())
    } else {
        print!("{}", render_skill_table(&filtered));
        Ok(())
    }
}

fn resume_target(target: &str, settings: &Settings) -> Result<()> {
    let (provider, session_id) = split_session_selector(target, &settings.agent.custom);
    if let Some(name) = provider.filter(|n| settings.agent.custom.contains_key(*n)) {
        let spec = custom_resume_spec(name, &settings.agent.custom[name], session_id)?;
        return run_resume_cmd(&spec, &AgentKind::Custom(name.to_owned()), session_id, None);
    }
    let catalog = scan_sessions(
        provider.and_then(AgentKind::from_slug).as_ref(),
        false,
        false,
    )?;
    let s = catalog.resolve(provider, session_id)?;
    let spec = native_resume_command(&s.kind, &s.id)?;
    run_resume_cmd(&spec, &s.kind, &s.id, s.project.as_deref())
}

fn run_resume_cmd(
    spec: &NativeResumeCommand,
    kind: &AgentKind,
    id: &str,
    project: Option<&Path>,
) -> Result<()> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    if let Some(proj) = project {
        if !proj.is_dir() {
            bail!(
                "cannot resume {}:{} because its project directory no longer exists: {}",
                kind.slug(),
                id,
                proj.display()
            );
        }
        cmd.current_dir(proj);
    }
    ui::info(format!("resuming {}:{}", kind.slug(), id));
    let status = cmd.status().with_context(|| {
        format!(
            "failed to start `{}`; install it or ensure it is available on PATH",
            spec.program
        )
    })?;
    if !status.success() {
        bail!(
            "{} exited without successfully resuming session {id} (status: {status})",
            spec.program
        );
    }
    Ok(())
}

fn custom_resume_spec(
    name: &str,
    settings: &CustomAgentSettings,
    id: &str,
) -> Result<NativeResumeCommand> {
    let (program, args) = settings
        .resume
        .split_first()
        .with_context(|| format!("custom agent `{name}` does not define a resume argv"))?;
    Ok(NativeResumeCommand {
        program: program.replace("{session}", id),
        args: args.iter().map(|p| p.replace("{session}", id)).collect(),
    })
}

fn parse_session_provider(provider: Option<&str>) -> Result<Option<AgentKind>> {
    provider
        .map(|p| {
            AgentKind::from_slug(p).with_context(|| {
                format!(
                    "unsupported session provider `{p}`; use {}",
                    session_provider_slugs().join(", ")
                )
            })
        })
        .transpose()
}

fn listed_sessions(catalog: &SessionCatalog, args: &SessionsArgs) -> Vec<AgentSession> {
    for w in catalog.warnings() {
        eprintln!("warning: {w}");
    }
    let count = args
        .limit
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or_else(|| catalog.sessions().len())
        .min(catalog.sessions().len());
    let now = crate::view::now_unix_secs();
    catalog
        .sessions()
        .iter()
        .filter(|s| {
            (args.include_subagents || !s.is_subagent)
                && args
                    .since_days
                    .is_none_or(|d| crate::session::updated_within_days(s.updated_at, d, now))
        })
        .take(count)
        .cloned()
        .collect()
}

fn relocate_claude_project(from: &Path, to: &Path, yes: Option<&str>) -> Result<()> {
    let home = home_dir()?;
    let preview = crate::session::preview_claude_relocation(&home, from, to)?;
    let Some(token) = yes else {
        println!(
            "from: {}\nto: {}\nstore: {}\ndestination: {}\nfiles: {}\nbytes: {}\nconfirm: {}",
            preview.from_project.display(),
            preview.to_project.display(),
            preview.source_dir.display(),
            preview.destination_dir.display(),
            preview.session_files,
            preview.bytes,
            preview.token
        );
        return Ok(());
    };
    let backup = crate::session::commit_claude_relocation(&home, from, to, token)?;
    ui::success(format!(
        "moved Claude project store; backup at {}",
        backup.display()
    ));
    Ok(())
}

fn scan_sessions(
    provider: Option<&AgentKind>,
    include_empty: bool,
    include_archived: bool,
) -> Result<SessionCatalog> {
    let home =
        dirs::home_dir().context("could not resolve the home directory for agent sessions")?;
    SessionCatalog::scan_provider(&home, provider, include_empty, include_archived)
}

fn session_protection(catalog: &SessionCatalog, settings: &Settings) -> Result<SessionProtection> {
    catalog.protection(&discover_live_agents(&settings.agent.custom)?)
}

fn split_session_selector<'a>(
    target: &'a str,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> (Option<&'a str>, &'a str) {
    target
        .split_once(':')
        .filter(|(n, _)| AgentKind::from_slug(n).is_some() || custom.contains_key(*n))
        .map_or((None, target), |(n, v)| (Some(n), v))
}

fn session_list_json(s: &AgentSession) -> Value {
    serde_json::json!({
        "target": s.target(),
        "agent": s.kind.slug(),
        "session_id": s.id,
        "is_subagent": s.is_subagent,
        "parent_session_id": s.parent_session_id,
        "title": s.title,
        "project": s.project,
        "log": s.path,
        "started_at": s.started_at,
        "updated_at_unix": s.updated_at,
    })
}

fn process_list_json(agent: &LiveAgent, verbose: bool) -> Value {
    let mut v = serde_json::json!({
        "kind": agent.kind.slug(),
        "pid": agent.process.pid,
        "cwd": agent.process.cwd,
        "run_time_seconds": agent.process.run_time,
        "status": agent.process.status,
    });
    if verbose {
        v["command"] = Value::String(agent.process.command.join(" "));
    }
    v
}

#[cfg(test)]
mod tests;
