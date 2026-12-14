use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use crate::process::{AgentKind, LiveAgent};

mod adapter;
mod cache;
mod relocate;
mod titles;
mod trash;

pub use adapter::NativeResumeCommand;
pub use relocate::{commit_claude_relocation, preview_claude_relocation};
pub use trash::{list_trashed_sessions, restore_session};

const MAX_SESSION_FILES: usize = 50_000;
const MAX_JSON_BYTES: u64 = 64 * 1_024 * 1_024;
const MAX_RECORD_BYTES: usize = 8 * 1_024 * 1_024;
const DISCOVERY_JSON_BYTES: u64 = 1_024 * 1_024;

type SubtreeResult = (
    Vec<PathBuf>,
    Vec<String>,
    Vec<(PathBuf, cache::CachedDirEntry)>,
);

#[must_use]
pub fn claude_project_key(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.is_empty() {
        return None;
    }
    let key: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    (!key.chars().all(|c| c == '-')).then_some(key)
}

#[must_use]
pub const fn updated_within_days(updated_at: u64, days: u64, now: u64) -> bool {
    days == 0 || updated_at >= now.saturating_sub(days.saturating_mul(86_400))
}

pub fn find_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let n = needle_lower.len();
    if n == 0 {
        return Some(0);
    }
    if n > haystack.len() {
        return None;
    }
    let (b0, b0_up) = (needle_lower[0], needle_lower[0].to_ascii_uppercase());
    haystack
        .windows(n)
        .position(|w| (w[0] == b0 || w[0] == b0_up) && w.eq_ignore_ascii_case(needle_lower))
}

fn match_carry_snippet(carry: &[u8], query_lower: &str) -> Option<String> {
    if query_lower.is_ascii() {
        let needle = query_lower.as_bytes();
        let at = find_ascii_case_insensitive(carry, needle)?;
        let ws = at.saturating_sub(240);
        let win = String::from_utf8_lossy(&carry[ws..(at + needle.len() + 240).min(carry.len())]);
        Some(transcript_snippet(&win, at - ws, needle.len()))
    } else {
        let text = String::from_utf8_lossy(carry);
        let at = text.to_lowercase().find(query_lower)?;
        Some(transcript_snippet(&text, at, query_lower.len()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TranscriptHit {
    pub target: String,
    pub snippet: String,
}

pub enum SearchEvent {
    Hit(TranscriptHit),
    Scanned { errors: u32 },
    Done,
}

pub struct BackgroundSearch {
    pub rx: mpsc::Receiver<SearchEvent>,
    cancel: Arc<AtomicBool>,
    _handle: Option<JoinHandle<()>>,
}

impl BackgroundSearch {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for BackgroundSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn spawn_transcript_search(
    entries: Vec<(String, PathBuf)>,
    query: String,
    limit: usize,
) -> BackgroundSearch {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = Arc::clone(&cancel);
    let handle = std::thread::spawn(move || {
        let q = query.to_ascii_lowercase();
        if q.is_empty() || limit == 0 || entries.is_empty() {
            let _ = tx.send(SearchEvent::Done);
            return;
        }
        let hc = AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
        std::thread::scope(|scope| {
            for slice in entries.chunks(entries.len().div_ceil(workers).max(1)) {
                let (tx, cancel, q, hc) = (tx.clone(), Arc::clone(&c2), &q, &hc);
                scope.spawn(move || {
                    let mut buf = vec![0_u8; 64 * 1024];
                    for (target, path) in slice {
                        if cancel.load(Ordering::Relaxed) || hc.load(Ordering::Relaxed) >= limit {
                            break;
                        }
                        if path.extension().and_then(|e| e.to_str()) == Some("vscdb") {
                            let _ = tx.send(SearchEvent::Scanned { errors: 0 });
                            continue;
                        }
                        match scan_file_for_snippet(path, q, &mut buf, &cancel) {
                            Ok(Some(snippet)) => {
                                if hc.fetch_add(1, Ordering::Relaxed) < limit {
                                    let _ = tx.send(SearchEvent::Hit(TranscriptHit {
                                        target: target.clone(),
                                        snippet,
                                    }));
                                }
                                let _ = tx.send(SearchEvent::Scanned { errors: 0 });
                            }
                            Ok(None) => {
                                let _ = tx.send(SearchEvent::Scanned { errors: 0 });
                            }
                            Err(_) => {
                                let _ = tx.send(SearchEvent::Scanned { errors: 1 });
                            }
                        }
                    }
                });
            }
        });
        let _ = tx.send(SearchEvent::Done);
    });
    BackgroundSearch {
        rx,
        cancel,
        _handle: Some(handle),
    }
}

fn scan_file_for_snippet(
    path: &Path,
    query_lower: &str,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> Result<Option<String>> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let keep = query_lower.len().saturating_add(240).max(256);
    let (mut carry, mut scanned) = (Vec::with_capacity(keep + buf.len()), 0_u64);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = match file.read(buf) {
            Ok(0) => return Ok(None),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        scanned += n as u64;
        if scanned > MAX_JSON_BYTES {
            return Ok(None);
        }
        carry.extend_from_slice(&buf[..n]);
        if let Some(snippet) = match_carry_snippet(&carry, query_lower) {
            return Ok(Some(snippet));
        }
        if carry.len() > keep {
            carry.drain(..carry.len() - keep);
        }
    }
}

fn transcript_snippet(text: &str, at: usize, needle: usize) -> String {
    let start = text
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= at.saturating_sub(36))
        .last()
        .unwrap_or(0);
    let end = text
        .char_indices()
        .map(|(i, _)| i)
        .find(|i| *i >= (at + needle + 36).min(text.len()))
        .unwrap_or(text.len());
    let body = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let prefix = &text[..at];
    let role = if prefix.contains("\"role\":\"user\"") || prefix.contains("\"type\":\"user\"") {
        "USER"
    } else if prefix.contains("\"role\":\"assistant\"") || prefix.contains("\"type\":\"assistant\"")
    {
        "ASSISTANT"
    } else {
        return body;
    };
    format!("{role}: {body}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSession {
    pub kind: AgentKind,
    pub id: String,
    pub title: Option<String>,
    pub project: Option<PathBuf>,
    pub path: PathBuf,
    pub related_paths: BTreeSet<PathBuf>,
    pub is_subagent: bool,
    pub parent_session_id: Option<String>,
    pub started_at: Option<String>,
    pub updated_at: u64,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

impl AgentSession {
    pub fn display_title(&self) -> String {
        let t = self.title.as_deref().unwrap_or("(untitled)");
        if self.is_subagent {
            format!("[SubAgent] {t}")
        } else {
            t.to_owned()
        }
    }
    pub fn target(&self) -> String {
        format!("{}:{}", self.kind.slug(), self.id)
    }
    pub fn short_target(&self) -> String {
        format!(
            "{}:{}",
            self.kind.slug(),
            self.id.chars().take(8).collect::<String>()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssociationEvidence {
    NativeRuntime,
    OpenSessionFile,
    ResumeArgument,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum AssociationDecision<'a> {
    Exact {
        session: &'a AgentSession,
        evidence: AssociationEvidence,
    },
    ProtectProvider,
    Unsupported,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionProtection {
    pub exact_active_targets: BTreeSet<String>,
    pub protected_targets: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMessageKind {
    User,
    Assistant,
    Skill,
    ToolCall,
    ToolResult,
    System,
    Error,
}
impl SessionMessageKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Assistant => "ASSISTANT",
            Self::Skill => "SKILL",
            Self::ToolCall => "TOOL CALL",
            Self::ToolResult => "TOOL RESULT",
            Self::System => "SYSTEM / META",
            Self::Error => "ERROR",
        }
    }
    fn from_provider_role(role: &str) -> Self {
        match role.to_ascii_lowercase().as_str() {
            "user" | "human" => Self::User,
            "assistant" | "gemini" | "model" => Self::Assistant,
            "skill" => Self::Skill,
            "tool_call" | "toolcall" | "tool_use" | "function_call" => Self::ToolCall,
            "tool_result" | "toolresult" | "function_call_output" => Self::ToolResult,
            "error" => Self::Error,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionMessage {
    pub fork_point: Option<String>,
    pub kind: SessionMessageKind,
    pub timestamp: Option<String>,
    pub model: Option<String>,
    pub metrics: SessionMessageMetrics,
    pub content: String,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMessageMetrics {
    pub response: Option<ResponseMetrics>,
    pub tool: Option<ToolMetrics>,
}
impl SessionMessageMetrics {
    pub fn response_mut(&mut self) -> &mut ResponseMetrics {
        self.response.get_or_insert_default()
    }
    pub fn tool_mut(&mut self) -> &mut ToolMetrics {
        self.tool.get_or_insert_default()
    }
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResponseMetrics {
    pub duration_ms: Option<u64>,
    pub time_to_first_token_ms: Option<u64>,
    pub cost_usd: Option<f64>,
    pub finish_reason: Option<String>,
    pub retry_count: Option<u64>,
    pub error: Option<MetricError>,
    pub tokens: TokenUsage,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricError {
    pub code: Option<String>,
    pub message: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolMetrics {
    pub status: Option<String>,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i64>,
    pub error: Option<MetricError>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub total: Option<u64>,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub reasoning: Option<u64>,
    pub tool: Option<u64>,
}

impl TokenUsage {
    fn add(&mut self, o: Self) {
        for (s, v) in [
            (&mut self.total, o.total),
            (&mut self.input, o.input),
            (&mut self.output, o.output),
            (&mut self.cache_read, o.cache_read),
            (&mut self.cache_write, o.cache_write),
            (&mut self.cache_write_5m, o.cache_write_5m),
            (&mut self.cache_write_1h, o.cache_write_1h),
            (&mut self.reasoning, o.reasoning),
            (&mut self.tool, o.tool),
        ] {
            add_opt(s, v);
        }
    }
}
fn add_opt(t: &mut Option<u64>, v: Option<u64>) {
    if let Some(x) = v {
        *t = Some(t.unwrap_or(0).saturating_add(x));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionDetail {
    pub session: AgentSession,
    pub messages: Vec<SessionMessage>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailScope {
    All,
    #[default]
    Conversation,
}
impl DetailScope {
    #[must_use]
    pub const fn keeps(self, k: SessionMessageKind) -> bool {
        matches!(self, Self::All)
            || matches!(k, SessionMessageKind::User | SessionMessageKind::Assistant)
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "complete",
            Self::Conversation => "conversation only",
        }
    }
}

impl SessionDetail {
    pub fn messages_in(&self, scope: DetailScope) -> impl Iterator<Item = &SessionMessage> {
        self.messages.iter().filter(move |m| scope.keeps(m.kind))
    }
    #[must_use]
    pub fn hidden_message_count(&self, scope: DetailScope) -> usize {
        self.messages
            .iter()
            .filter(|m| !scope.keeps(m.kind))
            .count()
    }
    #[must_use]
    pub fn model_usage(&self) -> Vec<ModelUsageSummary> {
        let (mut map, mut ttft_cnt) = (
            BTreeMap::<String, ModelUsageSummary>::new(),
            BTreeMap::<String, u64>::new(),
        );
        for m in &self.messages {
            let Some(resp) = m.metrics.response.as_ref() else {
                continue;
            };
            let Some(model) = m.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let acc = map
                .entry(model.to_owned())
                .or_insert_with(|| ModelUsageSummary {
                    model: model.to_owned(),
                    responses: 0,
                    duration_ms: None,
                    average_time_to_first_token_ms: None,
                    cost_usd: None,
                    retry_count: None,
                    errors: 0,
                    tokens: TokenUsage::default(),
                });
            acc.responses += 1;
            add_opt(&mut acc.duration_ms, resp.duration_ms);
            if let Some(ttft) = resp.time_to_first_token_ms {
                *ttft_cnt.entry(acc.model.clone()).or_default() += 1;
                add_opt(&mut acc.average_time_to_first_token_ms, Some(ttft));
            }
            if let Some(c) = resp.cost_usd {
                acc.cost_usd = Some(acc.cost_usd.unwrap_or_default() + c);
            }
            add_opt(&mut acc.retry_count, resp.retry_count);
            acc.errors += u64::from(resp.error.is_some());
            acc.tokens.add(resp.tokens);
        }
        for (m, acc) in &mut map {
            if let Some(t) = acc.average_time_to_first_token_ms {
                acc.average_time_to_first_token_ms =
                    Some(t / ttft_cnt.get(m).copied().unwrap_or(1).max(1));
            }
        }
        map.into_values().collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelUsageSummary {
    pub model: String,
    pub responses: u64,
    pub duration_ms: Option<u64>,
    pub average_time_to_first_token_ms: Option<u64>,
    pub cost_usd: Option<f64>,
    pub retry_count: Option<u64>,
    pub errors: u64,
    pub tokens: TokenUsage,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeletionSummary {
    pub files: usize,
    pub directories: usize,
    pub index_records: usize,
}

pub fn session_provider_slugs() -> Vec<String> {
    adapter::ProviderAdapter::SESSION_CATALOG
        .iter()
        .map(|a| a.kind().slug().to_owned())
        .collect()
}

#[derive(Debug, Default)]
pub struct SessionCatalog {
    home: PathBuf,
    overlay_path: PathBuf,
    sessions: Vec<AgentSession>,
    native_titles: BTreeMap<String, Option<String>>,
    warnings: Vec<String>,
}

impl SessionCatalog {
    #[cfg(test)]
    pub fn scan(home: &Path) -> Result<Self> {
        Self::scan_provider(home, None, false, false)
    }
    pub fn scan_provider(
        home: &Path,
        provider: Option<&AgentKind>,
        include_empty: bool,
        include_archived: bool,
    ) -> Result<Self> {
        Self::scan_provider_with_options(home, provider, include_empty, include_archived, None)
    }

    pub fn scan_provider_with_options(
        home: &Path,
        provider: Option<&AgentKind>,
        include_empty: bool,
        include_archived: bool,
        since_cutoff: Option<u64>,
    ) -> Result<Self> {
        let overlay_path = titles::path_for(home);
        let cache_path = cache::cache_path_for(home);
        let mut cache = cache_path
            .as_deref()
            .map(cache::SessionCache::load)
            .unwrap_or_default();
        #[cfg(test)]
        let grok_override = test_grok_home();
        #[cfg(not(test))]
        let grok_override: Option<PathBuf> = None;
        let ctx = adapter::ScanCtx {
            home,
            grok_override: grok_override.as_deref(),
            include_empty,
            include_archived,
            since_cutoff,
        };
        let adapters: Vec<_> = adapter::ProviderAdapter::SESSION_CATALOG
            .iter()
            .copied()
            .filter(|a| provider.is_none_or(|k| a.matches(k)))
            .collect();
        let results = crate::fs::par_map(&adapters, 2, 8, |&a| -> Result<_> {
            let (mut s, mut w, mut d) = (Vec::new(), Vec::new(), cache::CacheDelta::default());
            a.discover(&ctx, &cache, &mut d, &mut s, &mut w)?;
            Ok((s, w, d))
        });
        let (mut sessions, mut warnings) = (Vec::new(), Vec::new());
        for res in results {
            let (s, w, d) = res?;
            sessions.extend(s);
            warnings.extend(w);
            cache.apply_delta(d);
        }
        if let Some(p) = cache_path {
            cache.save_if_dirty(&p);
        }

        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.id.cmp(&b.id))
        });
        let (mut primary, mut merged) = (
            BTreeMap::<(AgentKind, String), usize>::new(),
            Vec::<AgentSession>::with_capacity(sessions.len()),
        );
        for s in sessions {
            if let Some(&pos) = primary.get(&(s.kind.clone(), s.id.clone())) {
                merged[pos].is_subagent |= s.is_subagent;
                if merged[pos].parent_session_id.is_none() {
                    merged[pos].parent_session_id = s.parent_session_id;
                }
                if s.path != merged[pos].path {
                    merged[pos].related_paths.insert(s.path);
                }
            } else {
                primary.insert((s.kind.clone(), s.id.clone()), merged.len());
                merged.push(s);
            }
        }
        if let Some(cut) = since_cutoff {
            merged.retain(|s| s.updated_at >= cut);
        }
        let native_titles = merged
            .iter()
            .map(|s| (s.target(), s.title.clone()))
            .collect();
        titles::apply(&mut merged, &titles::load(&overlay_path)?);
        Ok(Self {
            home: home.to_path_buf(),
            overlay_path,
            sessions: merged,
            native_titles,
            warnings,
        })
    }

    pub fn sessions(&self) -> &[AgentSession] {
        &self.sessions
    }
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    #[must_use]
    pub fn search_transcripts(&self, query: &str, limit: usize) -> Vec<TranscriptHit> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() || limit == 0 || self.sessions.is_empty() {
            return Vec::new();
        }
        let entries: Vec<_> = self
            .sessions
            .iter()
            .filter(|s| s.kind != AgentKind::Cursor)
            .map(|s| (s.target(), s.path.clone()))
            .collect();
        let bg = spawn_transcript_search(entries, q, usize::MAX);
        let mut by_target = BTreeMap::new();
        for ev in &bg.rx {
            match ev {
                SearchEvent::Hit(h) => {
                    by_target.insert(h.target.clone(), h);
                }
                SearchEvent::Done => break,
                SearchEvent::Scanned { .. } => {}
            }
        }
        self.sessions
            .iter()
            .filter_map(|s| by_target.remove(&s.target()))
            .take(limit)
            .collect()
    }

    pub fn resolve(&self, provider: Option<&str>, session_id: &str) -> Result<&AgentSession> {
        let mut matches = self.sessions.iter().filter(|s| {
            provider.is_none_or(|n| s.kind.slug() == n)
                && (s.id == session_id || s.id.starts_with(session_id))
        });
        let first = matches.next().with_context(|| {
            format!(
                "agent session not found: {}{session_id}",
                provider.map_or_else(String::new, |n| format!("{n}:"))
            )
        })?;
        if matches.any(|c| c.kind != first.kind || c.id != first.id) {
            bail!(
                "agent session selector is ambiguous: {session_id}; use provider:full-session-id"
            );
        }
        Ok(first)
    }

    pub fn protection(&self, agents: &[LiveAgent]) -> Result<SessionProtection> {
        let mut p = SessionProtection::default();
        for agent in agents {
            match self.association_for_process(agent)? {
                AssociationDecision::Exact { session, evidence } => {
                    debug_assert_ne!(evidence, AssociationEvidence::ResumeArgument);
                    let t = session.target();
                    p.exact_active_targets.insert(t.clone());
                    p.protected_targets.insert(t);
                }
                AssociationDecision::ProtectProvider => p.protected_targets.extend(
                    self.sessions
                        .iter()
                        .filter(|s| s.kind == agent.kind)
                        .map(AgentSession::target),
                ),
                AssociationDecision::Unsupported => {}
            }
        }
        Ok(p)
    }

    fn association_for_process<'a>(&'a self, agent: &LiveAgent) -> Result<AssociationDecision<'a>> {
        let Some(adapter) = adapter::ProviderAdapter::from_kind(&agent.kind) else {
            return Ok(AssociationDecision::Unsupported);
        };
        let mut cands = BTreeMap::<String, (&AgentSession, AssociationEvidence)>::new();
        for item in adapter.process_evidence(&self.home, &agent.process)? {
            for s in self.sessions.iter().filter(|s| {
                s.kind == agent.kind
                    && item.matches(s)
                    && association_project_consistent(s, agent.process.cwd.as_deref())
            }) {
                cands
                    .entry(s.target())
                    .and_modify(|(sel, src)| {
                        if s.updated_at > sel.updated_at {
                            *sel = s;
                        }
                        *src = item.source;
                    })
                    .or_insert((s, item.source));
            }
        }
        Ok(if cands.len() == 1 {
            let (_, (session, evidence)) = cands.into_iter().next().expect("one");
            if evidence == AssociationEvidence::ResumeArgument {
                AssociationDecision::ProtectProvider
            } else {
                AssociationDecision::Exact { session, evidence }
            }
        } else {
            AssociationDecision::ProtectProvider
        })
    }

    pub fn detail(&self, selected: &AgentSession) -> Result<SessionDetail> {
        adapter::ProviderAdapter::from_kind(&selected.kind).map_or_else(
            || {
                Ok(SessionDetail {
                    session: selected.clone(),
                    messages: Vec::new(),
                })
            },
            |a| a.load(&self.home, selected),
        )
    }

    pub fn delete_session(&self, selected: &AgentSession) -> Result<DeletionSummary> {
        if !self
            .sessions
            .iter()
            .any(|s| s.kind == selected.kind && s.id == selected.id && s.path == selected.path)
        {
            bail!("refusing to delete a session that is not in the current catalog");
        }
        let files: BTreeSet<PathBuf> = self
            .sessions
            .iter()
            .filter(|s| s.kind == selected.kind && s.id == selected.id)
            .flat_map(|s| std::iter::once(s.path.clone()).chain(s.related_paths.iter().cloned()))
            .collect();
        let target = selected.target();
        let summary = adapter::ProviderAdapter::from_kind(&selected.kind)
            .with_context(|| format!("{} sessions do not support local deletion", selected.kind))?
            .delete(&self.home, selected, files)?;
        titles::put(&self.overlay_path, &target, None).with_context(|| {
            format!(
                "deleted native session files but failed to clear the title overlay for {target}"
            )
        })?;
        Ok(summary)
    }

    pub fn fork_native(
        &self,
        detail: &SessionDetail,
        message: usize,
    ) -> Result<NativeResumeCommand> {
        let current = self.resolve(Some(detail.session.kind.slug()), &detail.session.id)?;
        let point = detail
            .messages
            .get(message)
            .and_then(|m| m.fork_point.as_deref())
            .context("selected message has no native fork boundary")?;
        if self
            .detail(current)?
            .messages
            .get(message)
            .and_then(|m| m.fork_point.as_deref())
            != Some(point)
        {
            bail!("session changed; reopen details before forking");
        }
        adapter::ProviderAdapter::from_kind(&current.kind)
            .context("provider does not support native forks")?
            .fork_native(&current.id, point)
    }

    pub fn set_title(&self, selected: &AgentSession, title: &str) -> Result<Option<String>> {
        if !self
            .sessions
            .iter()
            .any(|s| s.kind == selected.kind && s.id == selected.id && s.path == selected.path)
        {
            bail!("refusing to rename a session that is not in the current catalog");
        }
        let norm = titles::normalize(title)?;
        let target = selected.target();
        titles::put(&self.overlay_path, &target, norm.clone())?;
        Ok(norm.or_else(|| self.native_titles.get(&target).cloned().flatten()))
    }
}

fn association_project_consistent(s: &AgentSession, pcwd: Option<&Path>) -> bool {
    match (
        s.project.as_deref().filter(|p| p.parent().is_some()),
        pcwd.filter(|p| p.parent().is_some()),
    ) {
        (Some(sp), Some(pp)) => paths_equivalent(sp, pp),
        _ => true,
    }
}

pub fn paths_equivalent(l: &Path, r: &Path) -> bool {
    l == r
        || fs::canonicalize(l)
            .ok()
            .zip(fs::canonicalize(r).ok())
            .is_some_and(|(a, b)| a == b)
}

#[cfg(test)]
thread_local! { static TEST_GROK_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn test_grok_home() -> Option<PathBuf> {
    TEST_GROK_HOME.with(|s| s.borrow().clone())
}
#[cfg(test)]
fn set_test_grok_home(path: Option<PathBuf>) {
    TEST_GROK_HOME.with(|s| *s.borrow_mut() = path);
}
#[cfg(test)]
struct TestGrokHomeGuard;
#[cfg(test)]
impl Drop for TestGrokHomeGuard {
    fn drop(&mut self) {
        set_test_grok_home(None);
    }
}

pub fn native_resume_command(kind: &AgentKind, id: &str) -> Result<NativeResumeCommand> {
    adapter::ProviderAdapter::from_kind(kind)
        .with_context(|| format!("custom agent {kind} does not define a resume command"))
        .map(|a| a.resume_command(id))
}

fn validate_deletion_targets(
    roots: &[PathBuf],
    files: &BTreeSet<PathBuf>,
    dirs: &BTreeSet<PathBuf>,
) -> Result<()> {
    for target in files.iter().chain(dirs) {
        let Some(root) = roots.iter().find(|r| target.starts_with(r)) else {
            bail!(
                "refusing to delete session artifact outside its provider store: {}",
                target.display()
            );
        };
        let meta = match fs::symlink_metadata(target) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let canonical_root = fs::canonicalize(root)?;
        let resolved = fs::canonicalize(if meta.file_type().is_symlink() {
            target.parent().unwrap_or(root)
        } else {
            target
        })?;
        if !resolved.starts_with(&canonical_root) {
            bail!(
                "refusing to delete session artifact through a path outside its provider store: {}",
                target.display()
            );
        }
    }
    Ok(())
}

fn validate_storage_identifier(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        bail!("refusing to use unsafe {label} in a deletion path: {value:?}");
    }
    Ok(())
}

fn remove_path_if_present(
    path: &Path,
    summary: &mut DeletionSummary,
    trash: &mut trash::TrashBatch,
) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        trash.keep_file(path)?;
        summary.files += 1;
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        remove_path_if_present(&entry?.path(), summary, trash)?;
    }
    fs::remove_dir(path)?;
    summary.directories += 1;
    Ok(())
}

fn remove_jsonl_records(path: &Path, pointer: &str, expected: &str) -> Result<usize> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    if meta.len() > MAX_JSON_BYTES {
        bail!(
            "refusing to rewrite oversized session index {} ({} bytes)",
            path.display(),
            meta.len()
        );
    }
    let input = fs::read(path)?;
    let (mut output, mut removed) = (Vec::with_capacity(input.len()), 0_usize);
    for line in input.split_inclusive(|b| *b == b'\n') {
        let rec = line.strip_suffix(b"\n").unwrap_or(line);
        let rec = rec.strip_suffix(b"\r").unwrap_or(rec);
        if serde_json::from_slice::<Value>(rec)
            .is_ok_and(|v| v.pointer(pointer).and_then(Value::as_str) == Some(expected))
        {
            removed += 1;
        } else {
            output.extend_from_slice(line);
        }
    }
    if removed > 0 {
        crate::fs::atomic_write(path, &output)?;
    }
    Ok(removed)
}

fn content_preview(value: &Value) -> Option<String> {
    fn collect(v: &Value, parts: &mut Vec<String>) {
        match v {
            Value::String(s) => parts.push(s.clone()),
            Value::Array(vs) => vs.iter().for_each(|x| collect(x, parts)),
            Value::Object(o) => {
                if let Some(x) = o.get("text").or_else(|| o.get("content")) {
                    collect(x, parts);
                }
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    collect(value, &mut parts);
    normalize_preview(&parts.join(" "))
}

fn content_text_full(value: &Value) -> Option<String> {
    match value {
        Value::String(t) => (!t.is_empty()).then(|| t.clone()),
        Value::Array(vs) => {
            let parts: Vec<_> = vs.iter().filter_map(content_text_full).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(o) => {
            if (matches!(
                o.get("type").and_then(Value::as_str),
                Some("text" | "input_text" | "output_text")
            ) || o.len() == 1)
                && let Some(inner) = o.get("text").or_else(|| o.get("content"))
            {
                return content_text_full(inner);
            }
            serde_json::to_string_pretty(value).ok()
        }
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::Null => None,
    }
}

fn normalize_preview(value: &str) -> Option<String> {
    const MAX: usize = 120;
    let norm = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return None;
    }
    let mut chars = norm.chars();
    let preview: String = chars.by_ref().take(MAX).collect();
    Some(if chars.next().is_some() {
        format!("{}…", preview.chars().take(MAX - 1).collect::<String>())
    } else {
        preview
    })
}

#[allow(clippy::too_many_arguments)]
fn session(
    kind: AgentKind,
    id: String,
    title: Option<String>,
    project: Option<PathBuf>,
    path: PathBuf,
    started_at: Option<String>,
    tokens: Option<u64>,
    cost_usd: Option<f64>,
) -> AgentSession {
    let updated_at = fs::metadata(&path)
        .and_then(|m| m.modified())
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    AgentSession {
        kind,
        id,
        title,
        project,
        updated_at,
        path,
        related_paths: BTreeSet::new(),
        is_subagent: false,
        parent_session_id: None,
        started_at,
        tokens,
        cost_usd,
    }
}

fn read_dir_leaves(
    root: &Path,
    dir: &Path,
    ext: &str,
    skip_dir: Option<&str>,
    strict: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<(Vec<PathBuf>, Vec<PathBuf>)>> {
    let fail = |w: &mut Vec<String>, note: String, e: io::Error| -> Result<()> {
        if strict {
            Err(e.into())
        } else {
            w.push(note);
            Ok(())
        }
    };
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            fail(
                warnings,
                format!(
                    "skipped unreadable session directory {}: {e}",
                    dir.display()
                ),
                e,
            )?;
            return Ok(None);
        }
    };
    let (mut subdirs, mut files) = (Vec::new(), Vec::new());
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                fail(
                    warnings,
                    format!("skipped unreadable entry in {}: {e}", dir.display()),
                    e,
                )?;
                continue;
            }
        };
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) => {
                fail(
                    warnings,
                    format!("skipped path {}: {e}", entry.path().display()),
                    e,
                )?;
                continue;
            }
        };
        if ft.is_dir() {
            if skip_dir.is_none_or(|s| entry.file_name() != s) {
                subdirs.push(PathBuf::from(entry.file_name()));
            }
        } else if ft.is_file()
            && Path::new(&entry.file_name())
                .extension()
                .and_then(|s| s.to_str())
                == Some(ext)
        {
            files.push(PathBuf::from(entry.file_name()));
        }
    }
    if files.len() > MAX_SESSION_FILES {
        bail!(
            "agent session scan exceeded {MAX_SESSION_FILES} files under {}",
            root.display()
        );
    }
    Ok(Some((subdirs, files)))
}

fn walk_subtree_cached(
    root: &Path,
    start_dirs: Vec<PathBuf>,
    ext: &str,
    skip_dir: Option<&str>,
    cache: &cache::SessionCache,
) -> Result<SubtreeResult> {
    let (mut files, mut warnings, mut new_dirs, mut pending) =
        (Vec::new(), Vec::new(), Vec::new(), start_dirs);
    while let Some(dir) = pending.pop() {
        let Ok(meta) = fs::metadata(&dir) else {
            continue;
        };
        let mns = cache::mtime_ns(&meta);
        if let Some(hit) = cache.dirs.get(&dir)
            && hit.mtime_ns == mns
        {
            pending.extend(hit.subdirs.iter().map(|s| dir.join(s)));
            files.extend(hit.files.iter().map(|f| dir.join(f)));
        } else if let Some((subdirs, dir_files)) =
            read_dir_leaves(root, &dir, ext, skip_dir, false, &mut warnings)?
        {
            pending.extend(subdirs.iter().map(|s| dir.join(s)));
            files.extend(dir_files.iter().map(|f| dir.join(f)));
            new_dirs.push((
                dir,
                cache::CachedDirEntry {
                    mtime_ns: mns,
                    subdirs,
                    files: dir_files,
                },
            ));
        }
        if files.len() > MAX_SESSION_FILES {
            bail!(
                "agent session scan exceeded {MAX_SESSION_FILES} files under {}",
                root.display()
            );
        }
    }
    Ok((files, warnings, new_dirs))
}

fn session_files_cached(
    root: &Path,
    ext: &str,
    skip_dir: Option<&str>,
    cache: &cache::SessionCache,
    delta: &mut cache::CacheDelta,
    warnings: &mut Vec<String>,
) -> Result<Vec<PathBuf>> {
    let root_meta = match fs::metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            warnings.push(format!(
                "skipped unreadable session directory {}: {e}",
                root.display()
            ));
            return Ok(Vec::new());
        }
        Ok(m) if !m.is_dir() => {
            warnings.push(format!(
                "skipped session path that is not a directory: {}",
                root.display()
            ));
            return Ok(Vec::new());
        }
        Ok(m) => m,
    };
    let mns = cache::mtime_ns(&root_meta);
    let (sd_leaves, df_leaves) = if let Some(hit) = cache.dirs.get(root)
        && hit.mtime_ns == mns
    {
        (hit.subdirs.clone(), hit.files.clone())
    } else {
        let Some((sd, df)) = read_dir_leaves(root, root, ext, skip_dir, false, warnings)? else {
            return Ok(Vec::new());
        };
        delta.dirs.push((
            root.to_path_buf(),
            cache::CachedDirEntry {
                mtime_ns: mns,
                subdirs: sd.clone(),
                files: df.clone(),
            },
        ));
        (sd, df)
    };
    let subdirs: Vec<PathBuf> = sd_leaves.into_iter().map(|s| root.join(s)).collect();
    let mut files: Vec<PathBuf> = df_leaves.into_iter().map(|f| root.join(f)).collect();
    let results = if subdirs.len() < 16 {
        vec![walk_subtree_cached(root, subdirs, ext, skip_dir, cache)]
    } else {
        crate::fs::par_map(&subdirs, 16, 4, |d| {
            walk_subtree_cached(root, vec![d.clone()], ext, skip_dir, cache)
        })
    };
    for res in results {
        let (sf, sw, nd) = res?;
        files.extend(sf);
        warnings.extend(sw);
        delta.dirs.extend(nd);
        if files.len() > MAX_SESSION_FILES {
            bail!(
                "agent session scan exceeded {MAX_SESSION_FILES} files under {}",
                root.display()
            );
        }
    }
    Ok(files)
}

fn files_with_extension(root: &Path, ext: &str) -> Result<Vec<PathBuf>> {
    match fs::metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.is_dir() => bail!("not a directory: {}", root.display()),
        Ok(_) => {}
    }
    let (mut files, mut pending, mut w) = (Vec::new(), vec![root.to_path_buf()], Vec::new());
    while let Some(dir) = pending.pop() {
        if let Some((sd, df)) = read_dir_leaves(root, &dir, ext, None, true, &mut w)? {
            pending.extend(sd.into_iter().map(|s| dir.join(s)));
            files.extend(df.into_iter().map(|f| dir.join(f)));
            if files.len() > MAX_SESSION_FILES {
                bail!(
                    "agent session scan exceeded {MAX_SESSION_FILES} files under {}",
                    root.display()
                );
            }
        }
    }
    files.sort();
    Ok(files)
}

fn read_json_file(path: &Path) -> Result<Option<Value>> {
    if fs::metadata(path)
        .with_context(|| format!("failed to inspect agent session {}", path.display()))?
        .len()
        > MAX_JSON_BYTES
    {
        return Ok(None);
    }
    Ok(serde_json::from_slice(
        &fs::read(path)
            .with_context(|| format!("failed to read agent session {}", path.display()))?,
    )
    .ok())
}

fn read_discovery_json(path: &Path) -> Result<Option<Value>> {
    let meta = fs::metadata(path)?;
    let mut file = File::open(path)?;
    let mut bytes =
        vec![0; usize::try_from(meta.len().min(DISCOVERY_JSON_BYTES)).unwrap_or(usize::MAX)];
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    bytes.truncate(filled);
    if meta.len() <= DISCOVERY_JSON_BYTES {
        return Ok(serde_json::from_slice(&bytes).ok());
    }
    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
        return Ok(Some(val));
    }
    let text = String::from_utf8_lossy(&bytes);
    let Some(id) = json_string_field(&text, "sessionId") else {
        return Ok(None);
    };
    let mut map = serde_json::Map::new();
    map.insert("sessionId".into(), Value::String(id));
    if let Some(start) = json_string_field(&text, "startTime") {
        map.insert("startTime".into(), Value::String(start));
    }
    Ok(Some(Value::Object(map)))
}

fn json_string_field(text: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\"");
    let rest = text[text.find(&needle)? + needle.len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let (mut out, mut chars) = (String::new(), rest.chars());
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => out.push(match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                e @ ('"' | '\\' | '/') => e,
                _ => return None,
            }),
            o => out.push(o),
        }
    }
    None
}

fn visit_bounded_lines(path: &Path, mut visitor: impl FnMut(&[u8])) -> Result<bool> {
    visit_bounded_lines_limit(path, None, |l| {
        visitor(l);
        true
    })
}

fn visit_bounded_lines_limit(
    path: &Path,
    limit: Option<usize>,
    mut visitor: impl FnMut(&[u8]) -> bool,
) -> Result<bool> {
    let mut reader = BufReader::with_capacity(
        16 * 1024,
        File::open(path)
            .with_context(|| format!("failed to read agent session {}", path.display()))?,
    );
    let (mut line, mut overflow, mut skipped, mut visited) = (Vec::new(), false, false, 0_usize);
    loop {
        let avail = reader
            .fill_buf()
            .with_context(|| format!("failed to read agent session {}", path.display()))?;
        if avail.is_empty() {
            if !line.is_empty() && !overflow {
                visitor(line.strip_suffix(b"\r").unwrap_or(&line));
            }
            return Ok(skipped);
        }
        let nl = avail.iter().position(|b| *b == b'\n');
        let (len, clen) = (nl.map_or(avail.len(), |i| i + 1), nl.unwrap_or(avail.len()));
        if !overflow {
            if line.len().saturating_add(clen) <= MAX_RECORD_BYTES {
                line.extend_from_slice(&avail[..clen]);
            } else {
                overflow = true;
                skipped = true;
                line.clear();
            }
        }
        reader.consume(len);
        if nl.is_some() {
            if !overflow {
                if !visitor(line.strip_suffix(b"\r").unwrap_or(&line)) {
                    return Ok(skipped);
                }
                visited += 1;
            }
            line.clear();
            overflow = false;
            if limit.is_some_and(|l| visited >= l) {
                return Ok(skipped);
            }
        }
    }
}

fn hex_value(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!("invalid hex digit"),
    }
}
fn string_at(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr).and_then(Value::as_str).map(str::to_owned)
}
fn file_stem(p: &Path) -> Option<String> {
    p.file_stem().and_then(|v| v.to_str()).map(str::to_owned)
}

#[cfg(test)]
mod tests;
