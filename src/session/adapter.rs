use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::cache::{CacheDelta, SessionCache};
use super::{
    AgentSession, AssociationEvidence, DeletionSummary, SessionDetail, paths_equivalent,
    remove_path_if_present, validate_deletion_targets, validate_storage_identifier,
};
use crate::process::open_file_paths;
use crate::{AgentKind, ProcessSnapshot};

mod detail;
mod fork;
mod storage;

pub(super) use storage::ScanCtx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProcessEvidence {
    selector: ProcessSelector,
    pub(super) source: AssociationEvidence,
}

impl ProcessEvidence {
    pub(super) fn matches(&self, session: &AgentSession) -> bool {
        match &self.selector {
            ProcessSelector::Id(id) => session.id == *id,
            ProcessSelector::Path(path) => {
                paths_equivalent(&session.path, path)
                    || session
                        .related_paths
                        .iter()
                        .any(|r| paths_equivalent(r, path))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcessSelector {
    Id(String),
    Path(PathBuf),
}

/// Built-in provider adapter selected statically via closed enum (no `dyn Trait`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderAdapter {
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
}

impl ProviderAdapter {
    pub(super) const SESSION_CATALOG: [Self; 10] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::Goose,
        Self::GeminiCli,
        Self::OpenCode,
        Self::Pi,
        Self::OhMyPi,
        Self::Cursor,
        Self::Grok,
        Self::Antigravity,
    ];

    pub(super) const fn from_kind(kind: &AgentKind) -> Option<Self> {
        Some(match kind {
            AgentKind::ClaudeCode => Self::ClaudeCode,
            AgentKind::Codex => Self::Codex,
            AgentKind::Goose => Self::Goose,
            AgentKind::GeminiCli => Self::GeminiCli,
            AgentKind::OpenCode => Self::OpenCode,
            AgentKind::Pi => Self::Pi,
            AgentKind::OhMyPi => Self::OhMyPi,
            AgentKind::Cursor => Self::Cursor,
            AgentKind::Grok => Self::Grok,
            AgentKind::Antigravity => Self::Antigravity,
            AgentKind::Custom(_) => return None,
        })
    }

    pub(super) const fn kind(self) -> AgentKind {
        match self {
            Self::ClaudeCode => AgentKind::ClaudeCode,
            Self::Codex => AgentKind::Codex,
            Self::Goose => AgentKind::Goose,
            Self::GeminiCli => AgentKind::GeminiCli,
            Self::OpenCode => AgentKind::OpenCode,
            Self::Pi => AgentKind::Pi,
            Self::OhMyPi => AgentKind::OhMyPi,
            Self::Cursor => AgentKind::Cursor,
            Self::Grok => AgentKind::Grok,
            Self::Antigravity => AgentKind::Antigravity,
        }
    }

    pub(super) fn matches(self, kind: &AgentKind) -> bool {
        Self::from_kind(kind) == Some(self)
    }

    pub(super) fn process_evidence(
        self,
        home: &Path,
        process: &ProcessSnapshot,
    ) -> Result<Vec<ProcessEvidence>> {
        if self == Self::Grok {
            return grok_process_evidence(home, process, self);
        }
        if self == Self::Antigravity {
            return Ok(agy_process_evidence(home, process, self));
        }
        let (selectors, source) = match self {
            Self::ClaudeCode => (
                storage::runtime_claude_session_ids(home, process)?
                    .into_iter()
                    .map(ProcessSelector::Id)
                    .collect(),
                AssociationEvidence::NativeRuntime,
            ),
            Self::Pi | Self::OhMyPi => {
                let root = home.join(if self == Self::Pi {
                    ".pi/agent/sessions"
                } else {
                    ".omp/agent/sessions"
                });
                let resolved = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
                let paths = open_file_paths(process.pid)
                    .into_iter()
                    .filter(|p| p.starts_with(&root) || p.starts_with(&resolved))
                    .map(ProcessSelector::Path)
                    .collect();
                (paths, AssociationEvidence::OpenSessionFile)
            }
            _ => (Vec::new(), AssociationEvidence::NativeRuntime),
        };
        let to_ev = |selector, source| ProcessEvidence { selector, source };
        Ok(if selectors.is_empty() {
            self.resume_selectors(process)
                .into_iter()
                .map(|id| to_ev(ProcessSelector::Id(id), AssociationEvidence::ResumeArgument))
                .collect()
        } else {
            selectors.into_iter().map(|s| to_ev(s, source)).collect()
        })
    }

    pub(super) fn discover(
        self,
        ctx: &ScanCtx<'_>,
        cache: &SessionCache,
        delta: &mut CacheDelta,
        sessions: &mut Vec<AgentSession>,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        match self {
            Self::Codex => storage::scan_jsonl(
                ctx,
                ".codex/sessions",
                None,
                &AgentKind::Codex,
                cache,
                delta,
                sessions,
                warnings,
            ),
            Self::ClaudeCode => storage::scan_jsonl(
                ctx,
                ".claude/projects",
                Some("subagents"),
                &AgentKind::ClaudeCode,
                cache,
                delta,
                sessions,
                warnings,
            ),
            Self::Pi => storage::scan_jsonl(
                ctx,
                ".pi/agent/sessions",
                None,
                &AgentKind::Pi,
                cache,
                delta,
                sessions,
                warnings,
            ),
            Self::OhMyPi => storage::scan_jsonl(
                ctx,
                ".omp/agent/sessions",
                None,
                &AgentKind::OhMyPi,
                cache,
                delta,
                sessions,
                warnings,
            ),
            Self::Goose => Ok(()),
            Self::GeminiCli => storage::scan_gemini(ctx, cache, delta, sessions, warnings),
            Self::OpenCode => storage::scan_opencode(ctx, cache, delta, sessions, warnings),
            Self::Cursor => storage::scan_cursor(ctx, cache, delta, sessions),
            Self::Grok => storage::scan_grok(ctx, sessions, warnings),
            Self::Antigravity => storage::scan_agy(ctx, cache, delta, sessions),
        }
    }

    pub(super) fn load(self, home: &Path, selected: &AgentSession) -> Result<SessionDetail> {
        let loaded = match self {
            Self::Codex => detail::codex_detail(&selected.path)?,
            Self::ClaudeCode | Self::Pi | Self::OhMyPi => {
                detail::nested_jsonl_detail(&selected.path, &self.kind())?
            }
            Self::GeminiCli => detail::gemini_detail(&selected.path)?,
            Self::OpenCode => detail::opencode_detail(home, &selected.id)?,
            Self::Cursor => detail::cursor_detail(&selected.path, &selected.id)?,
            Self::Grok => detail::grok_detail(&selected.path)?,
            Self::Antigravity => detail::agy_detail(&selected.path)?,
            Self::Goose => bail!("Goose session detail loading is not implemented"),
        };
        let mut session = selected.clone();
        (session.tokens, session.cost_usd) = (loaded.tokens, loaded.cost_usd);
        Ok(SessionDetail {
            session,
            messages: loaded.messages,
        })
    }

    pub(super) fn delete(
        self,
        home: &Path,
        selected: &AgentSession,
        mut files: BTreeSet<PathBuf>,
    ) -> Result<DeletionSummary> {
        validate_storage_identifier(&selected.id, "session ID")?;
        let mut dirs = BTreeSet::new();
        match self {
            Self::Codex => storage::collect_codex_artifacts(home, selected, &mut files)?,
            Self::ClaudeCode => {
                storage::collect_claude_artifacts(home, selected, &mut files, &mut dirs)?;
            }
            Self::OpenCode => {
                storage::collect_opencode_artifacts(home, selected, &mut files, &mut dirs)?;
            }
            Self::Cursor => {
                files.remove(&selected.path);
            }
            Self::Grok => {
                if let Some(p) = selected.path.parent() {
                    dirs.insert(p.to_path_buf());
                }
            }
            Self::Antigravity => {
                storage::collect_agy_artifacts(home, selected, &mut files, &mut dirs);
            }
            Self::GeminiCli | Self::Pi | Self::OhMyPi | Self::Goose => {}
        }
        validate_deletion_targets(&self.storage_roots(home), &files, &dirs)?;
        let mut trash = super::trash::TrashBatch::create(home, selected.kind.slug(), &selected.id)?;
        let index_records = match self {
            Self::Codex => storage::delete_codex_index_records(home, &selected.id)?,
            Self::ClaudeCode => storage::delete_claude_index_records(home, &selected.id)?,
            Self::Cursor => storage::delete_cursor_index_records(home, &selected.id, &mut trash)?,
            Self::Antigravity => storage::delete_agy_index_records(home, &selected.id, &mut trash)?,
            _ => 0,
        };
        let mut summary = DeletionSummary {
            index_records,
            ..DeletionSummary::default()
        };
        for f in files {
            remove_path_if_present(&f, &mut summary, &mut trash)?;
        }
        let mut sorted_dirs: Vec<_> = dirs.into_iter().collect();
        sorted_dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in sorted_dirs {
            remove_path_if_present(&d, &mut summary, &mut trash)?;
        }
        super::trash::finish(trash)?;
        Ok(summary)
    }

    fn storage_roots(self, home: &Path) -> Vec<PathBuf> {
        match self {
            Self::Codex => vec![
                home.join(".codex/sessions"),
                home.join(".codex/shell_snapshots"),
            ],
            Self::ClaudeCode => vec![home.join(".claude")],
            Self::Goose => vec![home.join(".goose")],
            Self::GeminiCli => vec![home.join(".gemini/tmp")],
            Self::OpenCode => vec![home.join(".local/share/opencode/storage")],
            Self::Pi => vec![home.join(".pi/agent/sessions")],
            Self::OhMyPi => vec![home.join(".omp/agent/sessions")],
            Self::Cursor => storage::cursor_global_storage_dirs(home),
            Self::Grok => vec![storage::grok_sessions_root(home, None)],
            Self::Antigravity => {
                let root = storage::agy_root(home);
                vec![
                    root.join("conversations"),
                    root.join("brain"),
                    root.join("presence"),
                ]
            }
        }
    }

    pub(super) fn fork_native(self, id: &str, point: &str) -> Result<NativeResumeCommand> {
        if self == Self::Codex {
            fork::codex(id, point)
        } else {
            bail!(
                "{} has no native message-level fork route",
                self.kind().slug()
            )
        }
    }

    pub(super) fn resume_command(self, id: &str) -> NativeResumeCommand {
        let (prog, args): (&str, Vec<&str>) = match self {
            Self::ClaudeCode => ("claude", vec!["--resume", id]),
            Self::Codex => ("codex", vec!["resume", id]),
            Self::Goose => ("goose", vec!["session", "resume", id]),
            Self::GeminiCli => ("gemini", vec!["--resume", id]),
            Self::OpenCode => ("opencode", vec!["--session", id]),
            Self::Pi => ("pi", vec!["--session", id]),
            Self::OhMyPi => ("omp", vec!["--resume", id]),
            Self::Cursor => ("cursor-agent", vec!["--resume", id]),
            Self::Grok => ("grok", vec!["--resume", id]),
            Self::Antigravity => ("agy", vec!["--conversation", id]),
        };
        NativeResumeCommand {
            program: prog.to_owned(),
            args: args.into_iter().map(str::to_owned).collect(),
        }
    }

    fn resume_selectors(self, process: &ProcessSnapshot) -> Vec<String> {
        let exe = process
            .executable
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let args = process
            .command
            .get(usize::from(matches!(exe, "node" | "node.exe" | "bun" | "bun.exe")) + 1..)
            .unwrap_or_default();
        let mut selectors = match self {
            Self::Codex => args
                .strip_prefix(["resume".to_owned()].as_slice())
                .and_then(|r| r.first())
                .filter(|s| !s.starts_with('-'))
                .cloned()
                .into_iter()
                .collect(),
            Self::ClaudeCode | Self::GeminiCli | Self::OhMyPi | Self::Cursor | Self::Goose => {
                flag_values(args, "--resume")
            }
            Self::Grok => [flag_values(args, "--resume"), flag_values(args, "-r")].concat(),
            Self::Antigravity => [
                flag_values(args, "--conversation"),
                flag_values(args, "--resume"),
                flag_values(args, "-r"),
            ]
            .concat(),
            Self::OpenCode | Self::Pi => flag_values(args, "--session"),
        };
        selectors.sort();
        selectors.dedup();
        selectors
    }
}

fn grok_process_evidence(
    home: &Path,
    process: &ProcessSnapshot,
    adapter: ProviderAdapter,
) -> Result<Vec<ProcessEvidence>> {
    let to_ev = |id, source| ProcessEvidence {
        selector: ProcessSelector::Id(id),
        source,
    };
    let runtime_ids = storage::runtime_grok_session_ids(home, process)?;
    if !runtime_ids.is_empty() {
        return Ok(runtime_ids
            .into_iter()
            .map(|id| to_ev(id, AssociationEvidence::NativeRuntime))
            .collect());
    }
    let root = storage::grok_sessions_root(home, None);
    let resolved = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut open_ids: Vec<_> = open_file_paths(process.pid)
        .into_iter()
        .filter_map(|p| {
            let rel = p
                .strip_prefix(&root)
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| {
                    std::fs::canonicalize(&p)
                        .ok()
                        .and_then(|c| c.strip_prefix(&resolved).ok().map(Path::to_path_buf))
                })?;
            rel.components()
                .nth(1)?
                .as_os_str()
                .to_str()
                .map(str::to_owned)
        })
        .collect();
    open_ids.sort();
    open_ids.dedup();
    let (ids, source) = if open_ids.is_empty() {
        (
            adapter.resume_selectors(process),
            AssociationEvidence::ResumeArgument,
        )
    } else {
        (open_ids, AssociationEvidence::OpenSessionFile)
    };
    Ok(ids.into_iter().map(|id| to_ev(id, source)).collect())
}

fn agy_process_evidence(
    home: &Path,
    process: &ProcessSnapshot,
    adapter: ProviderAdapter,
) -> Vec<ProcessEvidence> {
    let root = storage::agy_root(home);
    let resolved = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut open_ids: Vec<_> = open_file_paths(process.pid)
        .into_iter()
        .filter_map(|p| {
            let rel = p
                .strip_prefix(&root)
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| {
                    std::fs::canonicalize(&p)
                        .ok()
                        .and_then(|c| c.strip_prefix(&resolved).ok().map(Path::to_path_buf))
                })?;
            let mut comps = rel.components();
            let first = comps.next()?.as_os_str().to_str()?;
            let second = comps.next()?.as_os_str().to_str()?;
            match first {
                "presence" => second.strip_suffix(".lock").map(str::to_owned),
                "brain" => (!second.is_empty()).then(|| second.to_owned()),
                "conversations" => second.strip_suffix(".db").map(str::to_owned),
                _ => None,
            }
        })
        .collect();
    open_ids.sort();
    open_ids.dedup();
    let (ids, source) = if open_ids.is_empty() {
        (
            adapter.resume_selectors(process),
            AssociationEvidence::ResumeArgument,
        )
    } else {
        (open_ids, AssociationEvidence::OpenSessionFile)
    };
    ids.into_iter()
        .map(|id| ProcessEvidence {
            selector: ProcessSelector::Id(id),
            source,
        })
        .collect()
}

fn flag_values(args: &[String], flag: &str) -> Vec<String> {
    let eq = format!("{flag}=");
    let mut values = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        if arg == flag {
            if let Some(v) = args.get(i + 1).filter(|v| !v.starts_with('-')) {
                values.push(v.clone());
            }
        } else if let Some(v) = arg.strip_prefix(&eq)
            && !v.is_empty()
        {
            values.push(v.to_owned());
        }
    }
    values
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeResumeCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[cfg(test)]
mod tests;
