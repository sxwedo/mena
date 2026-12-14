use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

use crate::settings::CustomAgentSettings;

/// A developer-agent implementation recognized by mena.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Goose,
    GeminiCli,
    OpenCode,
    Pi,
    OhMyPi,
    Cursor,
    Grok,
    Antigravity,
    Custom(String),
}

struct BuiltinMeta {
    kind: AgentKind,
    slug: &'static str,
    label: &'static str,
    executable: &'static str,
    homepage: &'static str,
}

const BUILTINS: &[BuiltinMeta] = &[
    BuiltinMeta {
        kind: AgentKind::ClaudeCode,
        slug: "claude",
        label: "Claude Code",
        executable: "claude",
        homepage: "https://docs.anthropic.com/en/docs/agents-and-tools/claude-code",
    },
    BuiltinMeta {
        kind: AgentKind::Codex,
        slug: "codex",
        label: "Codex",
        executable: "codex",
        homepage: "https://github.com/openai/codex",
    },
    BuiltinMeta {
        kind: AgentKind::OhMyPi,
        slug: "omp",
        label: "Oh My Pi",
        executable: "omp",
        homepage: "https://github.com/sxwedo/oh-my-pi",
    },
    BuiltinMeta {
        kind: AgentKind::OpenCode,
        slug: "opencode",
        label: "OpenCode",
        executable: "opencode",
        homepage: "https://opencode.ai",
    },
    BuiltinMeta {
        kind: AgentKind::Pi,
        slug: "pi",
        label: "Pi",
        executable: "pi",
        homepage: "https://github.com/pi-agent",
    },
    BuiltinMeta {
        kind: AgentKind::Cursor,
        slug: "cursor",
        label: "Cursor",
        executable: "cursor-agent",
        homepage: "https://cursor.com",
    },
    BuiltinMeta {
        kind: AgentKind::Grok,
        slug: "grok",
        label: "Grok",
        executable: "grok",
        homepage: "https://docs.x.ai/build/cli/reference",
    },
    BuiltinMeta {
        kind: AgentKind::Goose,
        slug: "goose",
        label: "Goose",
        executable: "goose",
        homepage: "https://block.github.io/goose/",
    },
    BuiltinMeta {
        kind: AgentKind::GeminiCli,
        slug: "gemini",
        label: "Gemini CLI",
        executable: "gemini",
        homepage: "https://github.com/google-gemini/gemini-cli",
    },
    BuiltinMeta {
        kind: AgentKind::Antigravity,
        slug: "agy",
        label: "Antigravity",
        executable: "agy",
        homepage: "https://antigravity.google",
    },
];

impl AgentKind {
    const fn meta(&self) -> Option<&'static BuiltinMeta> {
        match self {
            Self::ClaudeCode => Some(&BUILTINS[0]),
            Self::Codex => Some(&BUILTINS[1]),
            Self::OhMyPi => Some(&BUILTINS[2]),
            Self::OpenCode => Some(&BUILTINS[3]),
            Self::Pi => Some(&BUILTINS[4]),
            Self::Cursor => Some(&BUILTINS[5]),
            Self::Grok => Some(&BUILTINS[6]),
            Self::Goose => Some(&BUILTINS[7]),
            Self::GeminiCli => Some(&BUILTINS[8]),
            Self::Antigravity => Some(&BUILTINS[9]),
            Self::Custom(_) => None,
        }
    }

    #[must_use]
    pub fn slug(&self) -> &str {
        match self {
            Self::Custom(name) => name.as_str(),
            _ => self.meta().map_or("", |m| m.slug),
        }
    }

    #[must_use]
    pub fn from_slug(value: &str) -> Option<Self> {
        BUILTINS
            .iter()
            .find(|m| m.slug == value)
            .map(|m| m.kind.clone())
    }

    #[must_use]
    pub const fn homepage_url(&self) -> &'static str {
        match self.meta() {
            Some(m) => m.homepage,
            None => "",
        }
    }

    #[must_use]
    pub fn executable_name<'a>(
        &'a self,
        custom: &'a BTreeMap<String, CustomAgentSettings>,
    ) -> Option<&'a str> {
        match self {
            Self::Custom(name) => custom
                .get(name)
                .and_then(|s| s.executables.first().map(String::as_str)),
            _ => self.meta().map(|m| m.executable),
        }
    }

    #[must_use]
    pub fn is_installed(&self, custom: &BTreeMap<String, CustomAgentSettings>) -> bool {
        let in_path = |prog: &str| {
            if prog.contains('/') || prog.contains('\\') {
                is_executable_file(Path::new(prog))
            } else {
                !find_executables_in_path(&[prog]).is_empty()
            }
        };
        match self {
            Self::Cursor => in_path("cursor-agent") || in_path("cursor"),
            Self::Grok => in_path("grok") || grok_managed_binary().is_some(),
            Self::Custom(name) => custom
                .get(name)
                .is_some_and(|s| s.executables.iter().any(|e| in_path(e))),
            _ => self.meta().is_some_and(|m| in_path(m.executable)),
        }
    }

    #[must_use]
    pub fn all_kinds(custom: &BTreeMap<String, CustomAgentSettings>) -> Vec<Self> {
        BUILTINS
            .iter()
            .map(|m| m.kind.clone())
            .chain(custom.keys().cloned().map(Self::Custom))
            .collect()
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Custom(name) => f.write_str(name),
            _ => f.write_str(self.meta().map_or("", |m| m.label)),
        }
    }
}

/// Process information captured at one instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub executable: PathBuf,
    pub command: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub started_at: u64,
    pub run_time: u64,
    pub status: String,
}

/// A recognized live developer-agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAgent {
    pub kind: AgentKind,
    pub process: ProcessSnapshot,
}

/// Compute the set of installed agents with a single `PATH` scan.
#[must_use]
pub fn installed_agents(custom: &BTreeMap<String, CustomAgentSettings>) -> BTreeSet<AgentKind> {
    let mut wanted: Vec<&str> = BUILTINS.iter().map(|m| m.executable).collect();
    wanted.push("cursor");
    for s in custom.values() {
        wanted.extend(
            s.executables
                .iter()
                .filter(|e| !e.contains('/') && !e.contains('\\'))
                .map(String::as_str),
        );
    }
    let found = find_executables_in_path(&wanted);
    let mut out = BTreeSet::new();
    for m in BUILTINS {
        let ok = match m.kind {
            AgentKind::Cursor => found.contains("cursor-agent") || found.contains("cursor"),
            AgentKind::Grok => found.contains("grok") || grok_managed_binary().is_some(),
            _ => found.contains(m.executable),
        };
        if ok {
            out.insert(m.kind.clone());
        }
    }
    for (name, s) in custom {
        let ok = s.executables.iter().any(|e| {
            if e.contains('/') || e.contains('\\') {
                is_executable_file(Path::new(e))
            } else {
                found.contains(e.as_str())
            }
        });
        if ok {
            out.insert(AgentKind::Custom(name.clone()));
        }
    }
    out
}

/// Returns absolute files currently held open by a process when the host
/// exposes that information. Missing permissions or a process exit produce no
/// evidence; callers must never turn absence into a guessed association.
#[must_use]
pub fn open_file_paths(pid: u32) -> Vec<PathBuf> {
    open_file_paths_platform(pid)
}

#[cfg(target_os = "linux")]
fn open_file_paths_platform(pid: u32) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter(|p| p.is_absolute())
        .collect()
}

/// Direct `libproc` fd queries avoid `lsof`, which can stall on sockets.
#[cfg(target_os = "macos")]
mod fd_paths {
    use std::mem::size_of;
    use std::path::PathBuf;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFdListFd {
        fd: i32,
        fd_type: u8,
    }
    const _: () = assert!(size_of::<ProcFdListFd>() == 8);

    #[repr(C, align(8))]
    struct VnodeFdInfoWithPath {
        prefix: [u8; 176],
        path: [u8; 1024],
    }
    const _: () = assert!(size_of::<VnodeFdInfoWithPath>() == 1200);

    #[link(name = "proc")]
    unsafe extern "C" {
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut u8, buffersize: i32) -> i32;
        fn proc_pidfdinfo(pid: i32, fd: i32, flavor: i32, buffer: *mut u8, buffersize: i32) -> i32;
    }

    pub(super) fn open_paths(pid: u32) -> Vec<PathBuf> {
        let Ok(pid) = i32::try_from(pid) else {
            return Vec::new();
        };
        let mut listing = vec![ProcFdListFd { fd: 0, fd_type: 0 }; 512];
        let Some(written) = list_fds(pid, &mut listing).and_then(|b| usize::try_from(b).ok())
        else {
            return Vec::new();
        };
        let actual = if written > listing.len() * size_of::<ProcFdListFd>() {
            listing.resize(
                written / size_of::<ProcFdListFd>(),
                ProcFdListFd { fd: 0, fd_type: 0 },
            );
            let Some(b) = list_fds(pid, &mut listing).and_then(|b| usize::try_from(b).ok()) else {
                return Vec::new();
            };
            b
        } else {
            written
        };
        let count = (actual / size_of::<ProcFdListFd>()).min(50_000);
        let Ok(info_size) = i32::try_from(size_of::<VnodeFdInfoWithPath>()) else {
            return Vec::new();
        };
        let mut info = VnodeFdInfoWithPath {
            prefix: [0; 176],
            path: [0; 1024],
        };
        let mut paths = Vec::new();
        for entry in &listing[..count] {
            if entry.fd_type != 1 {
                continue;
            }
            // SAFETY: `info` matches `vnode_fdinfowithpath` (`info_size` == 1200).
            let got =
                unsafe { proc_pidfdinfo(pid, entry.fd, 2, (&raw mut info).cast(), info_size) };
            if got == info_size
                && let Some(end) = info.path.iter().position(|b| *b == 0)
                && end > 0
                && let Ok(text) = std::str::from_utf8(&info.path[..end])
                && let path = PathBuf::from(text)
                && path.is_absolute()
            {
                paths.push(path);
            }
        }
        paths
    }

    fn list_fds(pid: i32, listing: &mut [ProcFdListFd]) -> Option<i32> {
        let len = i32::try_from(std::mem::size_of_val(listing)).ok()?;
        // SAFETY: `listing` covers `len` bytes.
        let bytes = unsafe { proc_pidinfo(pid, 1, 0, listing.as_mut_ptr().cast(), len) };
        (bytes > 0).then_some(bytes)
    }
}

#[cfg(target_os = "macos")]
fn open_file_paths_platform(pid: u32) -> Vec<PathBuf> {
    fd_paths::open_paths(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const fn open_file_paths_platform(_pid: u32) -> Vec<PathBuf> {
    Vec::new()
}

#[must_use]
pub fn recognize_agent(process: &ProcessSnapshot) -> Option<AgentKind> {
    let executable = process
        .executable
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let exe = executable.strip_suffix(".exe").unwrap_or(&executable);

    // OMP worker daemons and extension hosts outlive interactive sessions and hold no transcript.
    if process.command.iter().skip(1).any(|a| {
        a.starts_with("__omp_worker_")
            || (exe == "omp" && (a == "--extension" || a.starts_with("--extension=")))
    }) {
        return None;
    }
    if let Some(m) = BUILTINS.iter().find(|m| m.executable == exe) {
        return Some(m.kind.clone());
    }
    if !matches!(exe, "node" | "bun") {
        return None;
    }
    let command = process
        .command
        .iter()
        .filter(|a| !is_environment_assignment(a))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    [
        ("@anthropic-ai/claude-code", AgentKind::ClaudeCode),
        ("@openai/codex", AgentKind::Codex),
        ("@google/gemini-cli", AgentKind::GeminiCli),
        ("opencode-ai", AgentKind::OpenCode),
        ("/opencode/", AgentKind::OpenCode),
        ("@oh-my-pi/pi-coding-agent", AgentKind::OhMyPi),
        ("pi-coding-agent", AgentKind::Pi),
    ]
    .into_iter()
    .find_map(|(marker, kind)| command.contains(marker).then_some(kind))
}

fn is_environment_assignment(arg: &str) -> bool {
    arg.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Discover running developer-agent processes via a fast two-phase scan.
///
/// # Errors
///
/// Returns an error if custom agent configuration is invalid or matches
/// multiple agents ambiguously.
pub fn discover_live_agents(
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<Vec<LiveAgent>> {
    validate_custom_agents(custom)?;
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let candidates: Vec<Pid> = sys
        .processes()
        .iter()
        .filter(|(_, p)| is_candidate_process_name(&p.name().to_string_lossy(), custom))
        .map(|(pid, _)| *pid)
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&candidates),
        false,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet)
            .without_tasks(),
    );
    recognize_live_agents(
        candidates
            .iter()
            .filter_map(|pid| sys.process(*pid).map(|p| snapshot(*pid, p))),
        custom,
    )
}

fn is_candidate_process_name(
    raw_name: &str,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> bool {
    let name = raw_name.to_ascii_lowercase();
    name.is_empty()
        || matches!(
            name.as_str(),
            "node"
                | "node.exe"
                | "bun"
                | "bun.exe"
                | "pi"
                | "omp"
                | "grok"
                | "goose"
                | "codex"
                | "agy"
        )
        || [
            "claude", "codex", "gemini", "opencode", "cursor", "grok", "goose", "omp",
        ]
        .iter()
        .any(|m| name.contains(m))
        || custom.values().any(|spec| {
            spec.executables.iter().any(|exe| {
                let cand = Path::new(exe)
                    .file_name()
                    .and_then(|b| b.to_str())
                    .unwrap_or(exe)
                    .to_ascii_lowercase();
                name == cand || (name.len() >= 15 && cand.starts_with(&name))
            })
        })
}

fn recognize_live_agents(
    snapshots: impl IntoIterator<Item = ProcessSnapshot>,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<Vec<LiveAgent>> {
    let mut agents: Vec<_> = snapshots
        .into_iter()
        .filter_map(|process| {
            recognize_agent_with_custom(&process, custom)
                .map(|k| k.map(|kind| LiveAgent { kind, process }))
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    agents.sort_by_key(|a| a.process.pid);
    Ok(agents)
}

fn recognize_agent_with_custom(
    process: &ProcessSnapshot,
    custom: &BTreeMap<String, CustomAgentSettings>,
) -> Result<Option<AgentKind>> {
    if let Some(kind) = recognize_agent(process) {
        return Ok(Some(kind));
    }
    let exe = process
        .executable
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let cmd = process.command.join("\u{0}");
    let matches: Vec<&str> = custom
        .iter()
        .filter(|(_, s)| {
            s.executables.iter().any(|c| c.eq_ignore_ascii_case(exe))
                && s.command_contains.iter().all(|m| cmd.contains(m))
        })
        .map(|(n, _)| n.as_str())
        .collect();
    match matches.as_slice() {
        [] => Ok(None),
        [name] => Ok(Some(AgentKind::Custom((*name).to_owned()))),
        _ => bail!(
            "process {} matches multiple custom agents: {}; make their matchers more specific",
            process.pid,
            matches.join(", ")
        ),
    }
}

/// Validate custom agent configurations.
///
/// # Errors
///
/// Returns an error if a custom agent name or matcher is invalid or collides
/// with a built-in agent slug.
pub fn validate_custom_agents(custom: &BTreeMap<String, CustomAgentSettings>) -> Result<()> {
    for (name, s) in custom {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            bail!(
                "invalid custom agent name `{name}`; use letters, digits, hyphens, or underscores"
            );
        }
        if AgentKind::from_slug(name).is_some() {
            bail!("custom agent name `{name}` collides with a built-in agent");
        }
        if s.executables.is_empty() || s.executables.iter().any(String::is_empty) {
            bail!("custom agent `{name}` must define at least one non-empty executable");
        }
        if s.command_contains.iter().any(String::is_empty) {
            bail!("custom agent `{name}` contains an empty command matcher");
        }
        if !s.resume.is_empty() {
            if s.resume[0].is_empty() {
                bail!("custom agent `{name}` has an empty resume executable");
            }
            if !s.resume.iter().any(|p| p.contains("{session}")) {
                bail!("custom agent `{name}` resume argv must contain `{{session}}`");
            }
        }
    }
    Ok(())
}

fn snapshot(pid: Pid, p: &sysinfo::Process) -> ProcessSnapshot {
    let status = match p.status() {
        ProcessStatus::Run | ProcessStatus::Waking => "running",
        ProcessStatus::Idle => "idle",
        ProcessStatus::Sleep
        | ProcessStatus::Wakekill
        | ProcessStatus::Parked
        | ProcessStatus::LockBlocked
        | ProcessStatus::UninterruptibleDiskSleep => "sleeping",
        ProcessStatus::Stop | ProcessStatus::Tracing | ProcessStatus::Suspended => "stopped",
        ProcessStatus::Zombie | ProcessStatus::Dead => "exited",
        ProcessStatus::Unknown(_) => "unknown",
    };
    ProcessSnapshot {
        pid: pid.as_u32(),
        parent_pid: p.parent().map(Pid::as_u32),
        executable: p
            .exe()
            .map_or_else(|| PathBuf::from(p.name()), Path::to_path_buf),
        command: p
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .filter(|a| !is_environment_assignment(a))
            .collect(),
        cwd: p.cwd().map(Path::to_path_buf),
        started_at: p.start_time(),
        run_time: p.run_time(),
        status: status.to_owned(),
    }
}

fn grok_managed_binary() -> Option<PathBuf> {
    let home = match std::env::var_os("GROK_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => dirs::home_dir()?.join(".grok"),
    };
    let candidate = home.join("bin/grok");
    candidate.is_file().then_some(candidate)
}

fn find_executables_in_path<'a>(programs: &[&'a str]) -> HashSet<&'a str> {
    let (mut missing, mut found) = (programs.to_vec(), HashSet::new());
    let Some(path_var) = std::env::var_os("PATH") else {
        return found;
    };
    for dir in std::env::split_paths(&path_var) {
        if missing.is_empty() {
            break;
        }
        missing.retain(|&prog| {
            let hit = is_executable_file(&dir.join(prog))
                || (cfg!(target_os = "windows")
                    && is_executable_file(&dir.join(format!("{prog}.exe"))));
            if hit {
                found.insert(prog);
            }
            !hit
        });
    }
    found
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests;
