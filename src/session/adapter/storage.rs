//! Provider-owned storage layouts, parallel discovery, and index cleanup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use super::super::cache::{
    CacheDelta, CachedFileEntry, CachedSessionFields, CursorCacheKey, SessionCache,
    file_mtime_parts, sqlite_fingerprint,
};
use super::super::{
    AgentSession, content_preview, file_stem, files_with_extension, normalize_preview,
    paths_equivalent, read_discovery_json, read_json_file, remove_jsonl_records, session,
    session_files_cached, string_at, validate_storage_identifier, visit_bounded_lines_limit,
};
use crate::{AgentKind, ProcessSnapshot};

const PROCESS_START_TOLERANCE_SECONDS: u64 = 5;
const MAX_GROK_SESSION_DIRS: usize = 50_000;

pub(in super::super) struct ScanCtx<'a> {
    pub(in super::super) home: &'a Path,
    pub(in super::super) grok_override: Option<&'a Path>,
    pub(in super::super) include_empty: bool,
    pub(in super::super) include_archived: bool,
    pub(in super::super) since_cutoff: Option<u64>,
}

fn parse_jsonl_header(
    kind: &AgentKind,
    path: &Path,
    updated_at: u64,
) -> Result<Option<CachedSessionFields>> {
    let (mut id, mut title, mut project, mut started_at) = (None, None, None, None);
    let (mut is_subagent, mut parent) = (false, None);
    let limit = if matches!(kind, AgentKind::Codex) {
        128
    } else {
        64
    };
    visit_bounded_lines_limit(path, Some(limit), |line| {
        let Ok(rec) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        match kind {
            AgentKind::Codex => {
                if id.is_none() && rec.get("type").and_then(Value::as_str) == Some("session_meta") {
                    id = string_at(&rec, "/payload/id");
                    project = string_at(&rec, "/payload/cwd").map(PathBuf::from);
                    started_at = string_at(&rec, "/payload/timestamp")
                        .or_else(|| string_at(&rec, "/timestamp"));
                    let src = rec.pointer("/payload/source");
                    is_subagent = src.is_some_and(|s| {
                        s.get("subagent").is_some() || s.as_str() == Some("subagent")
                    });
                    parent = string_at(
                        &rec,
                        "/payload/source/subagent/thread_spawn/parent_thread_id",
                    )
                    .or_else(|| string_at(&rec, "/payload/forked_from_id"));
                }
                if title.is_none()
                    && rec.pointer("/payload/type").and_then(Value::as_str) == Some("message")
                    && rec.pointer("/payload/role").and_then(Value::as_str) == Some("user")
                {
                    title = rec.pointer("/payload/content").and_then(content_preview);
                }
            }
            AgentKind::ClaudeCode => {
                id = id.take().or_else(|| string_at(&rec, "/sessionId"));
                project = project
                    .take()
                    .or_else(|| string_at(&rec, "/cwd").map(PathBuf::from));
                started_at = started_at.take().or_else(|| string_at(&rec, "/timestamp"));
                if title.is_none()
                    && rec.pointer("/message/role").and_then(Value::as_str) == Some("user")
                    && rec.get("isMeta").and_then(Value::as_bool) != Some(true)
                {
                    title = rec.pointer("/message/content").and_then(content_preview);
                }
            }
            AgentKind::Pi | AgentKind::OhMyPi => {
                if rec.get("type").and_then(Value::as_str) == Some("session") {
                    id = string_at(&rec, "/id");
                    project = string_at(&rec, "/cwd").map(PathBuf::from);
                    started_at = string_at(&rec, "/timestamp");
                }
                if title.is_none() && rec.get("type").and_then(Value::as_str) == Some("title") {
                    title = string_at(&rec, "/title").and_then(|t| normalize_preview(&t));
                }
                if title.is_none()
                    && rec.pointer("/message/role").and_then(Value::as_str) == Some("user")
                {
                    title = rec.pointer("/message/content").and_then(content_preview);
                }
            }
            _ => {}
        }
        !(id.is_some() && project.is_some() && started_at.is_some() && title.is_some())
    })?;
    if matches!(kind, AgentKind::ClaudeCode) {
        id = id.or_else(|| file_stem(path));
    }
    Ok(id.map(|id| CachedSessionFields {
        id,
        title,
        project,
        started_at,
        updated_at,
        is_subagent,
        parent_session_id: parent,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_jsonl(
    ctx: &ScanCtx<'_>,
    rel: &str,
    skip_dir: Option<&str>,
    kind: &AgentKind,
    cache: &SessionCache,
    delta: &mut CacheDelta,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let codex_titles =
        matches!(kind, AgentKind::Codex).then(|| load_codex_titles(ctx.home, cache, delta));
    let paths = session_files_cached(
        &ctx.home.join(rel),
        "jsonl",
        skip_dir,
        cache,
        delta,
        warnings,
    )?;
    if paths.is_empty() {
        return Ok(());
    }
    let stats: Vec<_> = crate::fs::par_map(&paths, 64, 8, |p| {
        let (s, ns, sz) = file_mtime_parts(&fs::metadata(p).ok()?);
        Some((p.clone(), s, ns, sz))
    })
    .into_iter()
    .flatten()
    .collect();

    let emit = |path: PathBuf, f: &CachedSessionFields, out: &mut Vec<AgentSession>| {
        out.push(AgentSession {
            kind: kind.clone(),
            id: f.id.clone(),
            title: codex_titles
                .as_ref()
                .and_then(|m| m.get(&f.id).cloned())
                .or_else(|| f.title.clone()),
            project: f.project.clone(),
            path,
            related_paths: BTreeSet::new(),
            is_subagent: f.is_subagent,
            parent_session_id: f.parent_session_id.clone(),
            started_at: f.started_at.clone(),
            updated_at: f.updated_at,
            tokens: None,
            cost_usd: None,
        });
    };

    let mut misses = Vec::new();
    for (path, secs, nanos, size) in stats {
        if let Some(e) = cache.files.get(&path)
            && (e.mtime_secs, e.mtime_nanos, e.size) == (secs, nanos, size)
        {
            if let Some(f) = &e.session
                && ctx.since_cutoff.is_none_or(|c| f.updated_at >= c)
            {
                emit(path, f, sessions);
            }
        } else if ctx.since_cutoff.is_none_or(|c| secs >= c) {
            misses.push((path, secs, nanos, size));
        }
    }
    if misses.is_empty() {
        return Ok(());
    }
    for res in crate::fs::par_map(&misses, 8, 8, |(p, s, ns, sz)| {
        Ok::<_, anyhow::Error>((p.clone(), *s, *ns, *sz, parse_jsonl_header(kind, p, *s)?))
    }) {
        let (path, mtime_secs, mtime_nanos, size, session_opt) = res?;
        if let Some(f) = &session_opt {
            emit(path.clone(), f, sessions);
        }
        delta.files.push((
            path,
            CachedFileEntry {
                mtime_secs,
                mtime_nanos,
                size,
                session: session_opt,
            },
        ));
    }
    Ok(())
}

pub(super) fn scan_gemini(
    ctx: &ScanCtx<'_>,
    cache: &SessionCache,
    delta: &mut CacheDelta,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    for path in session_files_cached(
        &ctx.home.join(".gemini/tmp"),
        "json",
        None,
        cache,
        delta,
        warnings,
    )? {
        if path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            != Some("chats")
        {
            continue;
        }
        let secs = fs::metadata(&path)
            .ok()
            .map_or(0, |m| file_mtime_parts(&m).0);
        if ctx.since_cutoff.is_some_and(|c| secs < c) {
            continue;
        }
        let Some(v) = read_discovery_json(&path)? else {
            continue;
        };
        let Some(id) = string_at(&v, "/sessionId") else {
            continue;
        };
        let project = path
            .parent()
            .and_then(Path::parent)
            .and_then(|d| fs::read_to_string(d.join(".project_root")).ok())
            .map(|s| PathBuf::from(s.trim()));
        let title = v.get("messages").and_then(Value::as_array).and_then(|ms| {
            ms.iter().find_map(|m| {
                (m.get("type").and_then(Value::as_str) == Some("user"))
                    .then(|| m.get("content").and_then(content_preview))
                    .flatten()
            })
        });
        sessions.push(session(
            AgentKind::GeminiCli,
            id,
            title,
            project,
            path,
            string_at(&v, "/startTime"),
            None,
            None,
        ));
    }
    Ok(())
}

pub(super) fn scan_opencode(
    ctx: &ScanCtx<'_>,
    cache: &SessionCache,
    delta: &mut CacheDelta,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    for path in session_files_cached(
        &ctx.home.join(".local/share/opencode/storage/session"),
        "json",
        None,
        cache,
        delta,
        warnings,
    )? {
        let secs = fs::metadata(&path)
            .ok()
            .map_or(0, |m| file_mtime_parts(&m).0);
        if ctx.since_cutoff.is_some_and(|c| secs < c) {
            continue;
        }
        let Some(v) = read_json_file(&path)? else {
            continue;
        };
        let Some(id) = string_at(&v, "/id") else {
            continue;
        };
        let mut s = session(
            AgentKind::OpenCode,
            id,
            string_at(&v, "/title").and_then(|t| normalize_preview(&t)),
            string_at(&v, "/directory").map(PathBuf::from),
            path,
            v.pointer("/time/created")
                .and_then(Value::as_u64)
                .map(|t| t.to_string()),
            None,
            None,
        );
        s.parent_session_id = string_at(&v, "/parentID").filter(|p| !p.trim().is_empty());
        s.is_subagent = s.parent_session_id.is_some();
        sessions.push(s);
    }
    Ok(())
}

pub(super) fn grok_home(os_home: &Path, override_home: Option<&Path>) -> PathBuf {
    #[cfg(test)]
    if let Some(h) = override_home
        .map(Path::to_path_buf)
        .or_else(super::super::test_grok_home)
    {
        return h;
    }
    #[cfg(not(test))]
    let _ = override_home;
    match std::env::var_os("GROK_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => os_home.join(".grok"),
    }
}

pub(super) fn grok_sessions_root(os_home: &Path, override_home: Option<&Path>) -> PathBuf {
    grok_home(os_home, override_home).join("sessions")
}

fn readable_dirs(path: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let entries = match fs::read_dir(path) {
        Ok(e) => e,
        Err(e) => {
            warnings.push(format!(
                "skipped unreadable session directory {}: {e}",
                path.display()
            ));
            return Vec::new();
        }
    };
    let mut dirs = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => match e.file_type() {
                Ok(ft) if ft.is_dir() => dirs.push(e.path()),
                Ok(_) => {}
                Err(err) => warnings.push(format!(
                    "skipped session path {}: {err}",
                    e.path().display()
                )),
            },
            Err(e) => warnings.push(format!(
                "skipped an unreadable session entry in {}: {e}",
                path.display()
            )),
        }
    }
    dirs
}

pub(super) fn scan_grok(
    ctx: &ScanCtx<'_>,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let root = grok_sessions_root(ctx.home, ctx.grok_override);
    if !root.exists() {
        return Ok(());
    }
    let mut discovered = 0_usize;
    for group in readable_dirs(&root, warnings) {
        let group_project = fs::read_to_string(group.join(".cwd"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                group
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| n.contains('%'))
                    .and_then(percent_decode_path)
            });
        for sdir in readable_dirs(&group, warnings) {
            discovered += 1;
            if discovered > MAX_GROK_SESSION_DIRS {
                anyhow::bail!(
                    "agent session scan exceeded {MAX_GROK_SESSION_DIRS} files under {}",
                    root.display()
                );
            }
            let Some(id) = sdir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            let (updates, summary_path) = (sdir.join("updates.jsonl"), sdir.join("summary.json"));
            let path = if updates.is_file() {
                updates.clone()
            } else if ctx.include_empty && summary_path.is_file() {
                summary_path.clone()
            } else {
                continue;
            };
            let summary = read_json_file(&summary_path)?.unwrap_or(Value::Null);
            let project = string_at(&summary, "/info/cwd")
                .map(PathBuf::from)
                .or_else(|| group_project.clone());
            let mut title = string_at(&summary, "/generated_title")
                .or_else(|| string_at(&summary, "/session_summary"))
                .and_then(|t| normalize_preview(&t));
            if title.is_none() && updates.is_file() {
                let _ = visit_bounded_lines_limit(&updates, Some(64), |line| {
                    if let Ok(r) = serde_json::from_slice::<Value>(line)
                        && r.pointer("/params/update/sessionUpdate")
                            .and_then(Value::as_str)
                            == Some("user_message_chunk")
                    {
                        title = r
                            .pointer("/params/update/content")
                            .and_then(content_preview);
                    }
                    title.is_none()
                });
            }
            let mut rec = session(
                AgentKind::Grok,
                id,
                title,
                project,
                path,
                string_at(&summary, "/created_at"),
                None,
                None,
            );
            if let Some(upd) = string_at(&summary, "/updated_at").as_deref().and_then(|s| {
                chrono::DateTime::parse_from_rfc3339(s)
                    .ok()
                    .and_then(|t| u64::try_from(t.timestamp()).ok())
            }) {
                rec.updated_at = upd;
            }
            sessions.push(rec);
        }
    }
    Ok(())
}

fn percent_decode_path(encoded: &str) -> Option<PathBuf> {
    let bytes = encoded.as_bytes();
    let (mut decoded, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            decoded.push(
                (super::super::hex_value(*bytes.get(i + 1)?).ok()? << 4)
                    | super::super::hex_value(*bytes.get(i + 2)?).ok()?,
            );
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?;
    (!path.is_empty()).then(|| PathBuf::from(path))
}

pub(super) fn runtime_grok_session_ids(
    home: &Path,
    process: &ProcessSnapshot,
) -> Result<Vec<String>> {
    let path = grok_home(home, None).join("active_sessions.json");
    let Some(entries) = path
        .exists()
        .then(|| read_json_file(&path))
        .transpose()?
        .flatten()
        .and_then(|v| v.as_array().cloned())
    else {
        return Ok(Vec::new());
    };
    Ok(entries
        .iter()
        .filter(|e| {
            e.get("pid").and_then(Value::as_u64) == Some(u64::from(process.pid))
                && string_at(e, "/cwd").map(PathBuf::from).is_none_or(|c| {
                    process
                        .cwd
                        .as_deref()
                        .is_some_and(|p| paths_equivalent(p, &c))
                })
        })
        .filter_map(|e| string_at(e, "/session_id"))
        .collect())
}

pub(super) fn runtime_claude_session_ids(
    home: &Path,
    process: &ProcessSnapshot,
) -> Result<Vec<String>> {
    let path = home
        .join(".claude/sessions")
        .join(format!("{}.json", process.pid));
    let Some(rec) = path
        .exists()
        .then(|| read_json_file(&path))
        .transpose()?
        .flatten()
    else {
        return Ok(Vec::new());
    };
    let ok = rec.get("pid").and_then(Value::as_u64) == Some(u64::from(process.pid))
        && rec
            .get("startedAt")
            .and_then(Value::as_u64)
            .is_some_and(|ms| {
                (ms / 1_000).abs_diff(process.started_at) <= PROCESS_START_TOLERANCE_SECONDS
            })
        && string_at(&rec, "/cwd")
            .map(PathBuf::from)
            .is_some_and(|rc| {
                process
                    .cwd
                    .as_deref()
                    .is_some_and(|pc| paths_equivalent(pc, &rc))
            });
    Ok(if ok {
        string_at(&rec, "/sessionId").into_iter().collect()
    } else {
        Vec::new()
    })
}

pub(super) fn collect_codex_artifacts(
    home: &Path,
    s: &AgentSession,
    files: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let root = home.join(".codex/shell_snapshots");
    if !root.exists() {
        return Ok(());
    }
    let prefix = format!("{}.", s.id);
    for e in fs::read_dir(&root)? {
        let e = e?;
        if e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix))
        {
            files.insert(e.path());
        }
    }
    Ok(())
}

pub(super) fn collect_claude_artifacts(
    home: &Path,
    s: &AgentSession,
    files: &mut BTreeSet<PathBuf>,
    dirs: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    if let Some(p) = s.path.parent() {
        dirs.insert(p.join(&s.id));
    }
    for r in ["session-env", "file-history"] {
        dirs.insert(home.join(".claude").join(r).join(&s.id));
    }
    let prefix: String = s.id.chars().take(8).collect();
    let team = home.join(".claude/teams").join(format!("session-{prefix}"));
    if team.join("config.json").exists()
        && read_json_file(&team.join("config.json"))?.is_some_and(|v| {
            v.pointer("/leadSessionId").and_then(Value::as_str) == Some(s.id.as_str())
        })
    {
        let tasks = home.join(".claude/tasks").join(format!("session-{prefix}"));
        if tasks.exists() {
            for e in fs::read_dir(&tasks)? {
                if let Some(aid) = file_stem(&e?.path()) {
                    validate_storage_identifier(&aid, "Claude task agent ID")?;
                    files.insert(home.join(".claude/debug").join(format!("{aid}.txt")));
                }
            }
        }
        dirs.insert(tasks);
        dirs.insert(team);
    }
    for (root, ptr, exp) in [
        (home.join(".claude/sessions"), "/sessionId", s.id.as_str()),
        (
            home.join(".claude/plugins/claude-hud/transcript-cache"),
            "/transcriptPath",
            s.path.to_string_lossy().as_ref(),
        ),
    ] {
        for p in files_with_extension(&root, "json")? {
            if read_json_file(&p)?
                .is_some_and(|v| v.pointer(ptr).and_then(Value::as_str) == Some(exp))
            {
                files.insert(p);
            }
        }
    }
    Ok(())
}

pub(super) fn collect_opencode_artifacts(
    home: &Path,
    s: &AgentSession,
    files: &mut BTreeSet<PathBuf>,
    dirs: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let storage = home.join(".local/share/opencode/storage");
    let mdir = storage.join("message").join(&s.id);
    if mdir.exists() {
        for e in fs::read_dir(&mdir)? {
            let e = e?;
            if e.file_type().is_ok_and(|ft| ft.is_file())
                && let Some(mid) = file_stem(&e.path())
            {
                validate_storage_identifier(&mid, "OpenCode message ID")?;
                dirs.insert(storage.join("part").join(mid));
            }
        }
    }
    dirs.insert(mdir);
    files.insert(storage.join("session_diff").join(format!("{}.json", s.id)));
    files.insert(storage.join("todo").join(format!("{}.json", s.id)));
    Ok(())
}

pub(super) fn delete_codex_index_records(home: &Path, session_id: &str) -> Result<usize> {
    const TABLE_STMTS: &[(&str, &[(&str, &str)])] = &[
        (
            "state_",
            &[
                (
                    "thread_dynamic_tools",
                    "DELETE FROM thread_dynamic_tools WHERE thread_id = ?1",
                ),
                (
                    "thread_spawn_edges",
                    "DELETE FROM thread_spawn_edges WHERE parent_thread_id = ?1 OR child_thread_id = ?1",
                ),
                ("threads", "DELETE FROM threads WHERE id = ?1"),
            ],
        ),
        (
            "goals_",
            &[
                (
                    "thread_goal_continuation_deferrals",
                    "DELETE FROM thread_goal_continuation_deferrals WHERE thread_id = ?1",
                ),
                (
                    "thread_goals",
                    "DELETE FROM thread_goals WHERE thread_id = ?1",
                ),
            ],
        ),
        (
            "logs_",
            &[("logs", "DELETE FROM logs WHERE thread_id = ?1")],
        ),
        (
            "memories_",
            &[
                (
                    "stage1_outputs",
                    "DELETE FROM stage1_outputs WHERE thread_id = ?1",
                ),
                ("jobs", "DELETE FROM jobs WHERE job_key = ?1"),
            ],
        ),
    ];
    let codex_root = home.join(".codex");
    let mut removed = 0_usize;
    if codex_root.exists() {
        for e in fs::read_dir(&codex_root)? {
            let db = e?.path();
            let Some(stmts) = db
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| n.ends_with(".sqlite"))
                .and_then(|n| {
                    TABLE_STMTS
                        .iter()
                        .find(|(p, _)| n.starts_with(p))
                        .map(|(_, s)| *s)
                })
            else {
                continue;
            };
            let mut conn = Connection::open_with_flags(
                &db,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .with_context(|| format!("failed to open {}", db.display()))?;
            conn.busy_timeout(Duration::from_secs(2))?;
            let tx = conn.transaction()?;
            for (table, sql) in stmts {
                if sqlite_table_exists(&tx, table)? {
                    removed += tx.execute(sql, params![session_id])?;
                }
            }
            tx.commit()?;
        }
    }
    Ok(
        removed
            + remove_jsonl_records(&home.join(".codex/session_index.jsonl"), "/id", session_id)?,
    )
}

pub(super) fn delete_claude_index_records(home: &Path, session_id: &str) -> Result<usize> {
    remove_jsonl_records(
        &home.join(".claude/history.jsonl"),
        "/sessionId",
        session_id,
    )
}

fn load_codex_titles(
    home: &Path,
    cache: &SessionCache,
    delta: &mut CacheDelta,
) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    let Ok(entries) = fs::read_dir(home.join(".codex")) else {
        return titles;
    };
    let mut dbs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("state_") && n.ends_with(".sqlite"))
        })
        .collect();
    dbs.sort();
    for db in dbs {
        let Some(fp) = sqlite_fingerprint(&db) else {
            continue;
        };
        if let Some(pairs) = cache.codex_titles.get(&fp) {
            for (id, t) in pairs {
                titles.insert(id.clone(), t.clone());
            }
            continue;
        }
        let Ok(conn) = Connection::open_with_flags(
            &db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            continue;
        };
        let Ok(mut stmt) = conn.prepare("SELECT id, title FROM threads") else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        else {
            continue;
        };
        let mut pairs = Vec::new();
        for (id, raw) in rows.flatten() {
            if let Some(t) = normalize_preview(&raw) {
                titles.insert(id.clone(), t.clone());
                pairs.push((id, t));
            }
        }
        delta.codex_titles.push((fp, pairs));
    }
    titles
}

fn sqlite_table_exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table],
        |r| r.get(0),
    )?)
}

pub(super) fn cursor_global_storage_dirs(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join("Library/Application Support/Cursor/User/globalStorage"),
        home.join(".config/Cursor/User/globalStorage"),
        home.join("AppData/Roaming/Cursor/User/globalStorage"),
    ]
}

pub(super) struct CursorDb {
    pub(super) conn: Connection,
    pub(super) has_headers: bool,
    pub(super) has_disk_kv: bool,
    pub(super) has_item_table: bool,
}

impl CursorDb {
    pub(super) fn open_readonly(db_path: &Path) -> Option<Self> {
        if !db_path.is_file() {
            return None;
        }
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let (mut has_headers, mut has_disk_kv, mut has_item_table) = (false, false, false);
        if let Ok(mut stmt) = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('composerHeaders', 'cursorDiskKV', 'ItemTable')")
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for n in rows.flatten() {
                match n.as_str() {
                    "composerHeaders" => has_headers = true,
                    "cursorDiskKV" => has_disk_kv = true,
                    "ItemTable" => has_item_table = true,
                    _ => {}
                }
            }
        }
        Some(Self {
            conn,
            has_headers,
            has_disk_kv,
            has_item_table,
        })
    }

    pub(super) fn kv_text(&self, key: &str) -> Option<String> {
        let q = |t: &str| {
            self.conn
                .prepare(&format!(
                    "SELECT CAST(value AS TEXT) FROM {t} WHERE key = ?1"
                ))
                .ok()?
                .query_row(params![key], |r| r.get::<_, String>(0))
                .ok()
        };
        self.has_disk_kv
            .then(|| q("cursorDiskKV"))
            .flatten()
            .or_else(|| self.has_item_table.then(|| q("ItemTable")).flatten())
    }

    pub(super) fn kv_json(&self, key: &str) -> Option<Value> {
        self.kv_text(key)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    }
}

pub(super) fn extract_cursor_text(item: &Value) -> String {
    fn lex(v: &Value, out: &mut String) {
        if let Some(t) = v.get("text").and_then(Value::as_str) {
            out.push_str(t);
        }
        for c in v
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lex(c, out);
        }
    }
    if let Some(t) = item.get("text").and_then(Value::as_str)
        && !t.is_empty()
    {
        return t.to_owned();
    }
    if let Some(r) = item.get("richText").and_then(Value::as_str)
        && let Ok(v) = serde_json::from_str::<Value>(r)
    {
        let mut out = String::new();
        lex(&v, &mut out);
        if !out.is_empty() {
            return out;
        }
    }
    String::new()
}

pub(super) fn scan_cursor(
    ctx: &ScanCtx<'_>,
    cache: &SessionCache,
    delta: &mut CacheDelta,
    sessions: &mut Vec<AgentSession>,
) -> Result<()> {
    for dir in cursor_global_storage_dirs(ctx.home) {
        let db_path = dir.join("state.vscdb");
        let Some(fp) = sqlite_fingerprint(&db_path) else {
            continue;
        };
        let key = CursorCacheKey {
            fp,
            include_empty: ctx.include_empty,
            include_archived: ctx.include_archived,
        };
        let cached = if let Some(hit) = cache.cursor_dbs.get(&key) {
            hit.clone()
        } else {
            let Some(found) = read_cursor_db(ctx, &db_path)? else {
                continue;
            };
            delta.cursor_dbs.push((key, found.clone()));
            found
        };
        for f in cached {
            sessions.push(AgentSession {
                kind: AgentKind::Cursor,
                id: f.id,
                title: f.title,
                project: f.project,
                path: db_path.clone(),
                related_paths: BTreeSet::new(),
                is_subagent: f.is_subagent,
                parent_session_id: f.parent_session_id,
                started_at: f.started_at,
                updated_at: f.updated_at,
                tokens: None,
                cost_usd: None,
            });
        }
    }
    Ok(())
}

fn read_cursor_db(ctx: &ScanCtx<'_>, db_path: &Path) -> Result<Option<Vec<CachedSessionFields>>> {
    let Some(db) = CursorDb::open_readonly(db_path) else {
        return Ok(None);
    };
    let db_secs = file_mtime_parts(&fs::metadata(db_path)?).0;
    let (mut found, mut parsed) = (Vec::new(), false);
    let mut push = |id: String, h: &Value, upd: Option<u64>, cr: Option<u64>, sub: bool| {
        let title = string_at(h, "/name")
            .or_else(|| string_at(h, "/text"))
            .or_else(|| string_at(h, "/subtitle"))
            .or_else(|| cursor_first_user_preview(&db, &id));
        if title.is_none() && !ctx.include_empty {
            return;
        }
        let updated_at = upd
            .or_else(|| h.get("lastUpdatedAt").and_then(Value::as_u64))
            .or_else(|| h.get("createdAt").and_then(Value::as_u64))
            .or(cr)
            .map_or(db_secs, |ms| ms / 1000);
        let project = h
            .pointer("/workspaceIdentifier/uri/fsPath")
            .or_else(|| h.pointer("/workspaceIdentifier/uri/path"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let is_subagent = sub
            || h.get("isSubagent")
                .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64().is_some_and(|n| n != 0));
        found.push(CachedSessionFields {
            id,
            title,
            project,
            started_at: None,
            updated_at,
            is_subagent,
            parent_session_id: None,
        });
    };
    if db.has_headers
        && let Ok(mut stmt) = db
            .conn
            .prepare("SELECT composerId, createdAt, lastUpdatedAt, isArchived, value, isSubagent FROM composerHeaders")
            .or_else(|_| db.conn.prepare("SELECT composerId, createdAt, lastUpdatedAt, isArchived, value, NULL FROM composerHeaders"))
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1).ok().flatten().and_then(|v| u64::try_from(v).ok()),
                r.get::<_, Option<i64>>(2).ok().flatten().and_then(|v| u64::try_from(v).ok()),
                r.get::<_, Option<i64>>(3).ok().flatten(),
                r.get::<_, Option<String>>(4).ok().flatten(),
                r.get::<_, i64>(5).is_ok_and(|v| v != 0),
            ))
        })
    {
        for (id, cr, upd, arch, val_str, sub) in rows.flatten() {
            if arch.unwrap_or(0) != 0 && !ctx.include_archived {
                continue;
            }
            let h = val_str.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
            push(id, &h, upd, cr, sub);
            parsed = true;
        }
    }
    if !parsed
        && db.has_item_table
        && let Some(composers) = db
            .kv_json("composer.composerHeaders")
            .and_then(|v| v.get("allComposers").and_then(Value::as_array).cloned())
    {
        for c in composers {
            let Some(id) = string_at(&c, "/composerId") else {
                continue;
            };
            let archived = c
                .get("isArchived")
                .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64().is_some_and(|n| n != 0));
            if !archived || ctx.include_archived {
                push(id, &c, None, None, false);
            }
        }
    }
    Ok(Some(found))
}

fn cursor_first_user_preview(db: &CursorDb, session_id: &str) -> Option<String> {
    let val = db.kv_json(&format!("composerData:{session_id}"))?;
    if let Some(t) = val
        .get("text")
        .and_then(Value::as_str)
        .and_then(normalize_preview)
    {
        return Some(t);
    }
    for i in val
        .get("conversation")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|i| i.get("type").and_then(Value::as_u64) == Some(1))
    {
        if let Some(p) = normalize_preview(&extract_cursor_text(i)) {
            return Some(p);
        }
    }
    for h in val
        .get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|h| h.get("type").and_then(Value::as_u64) == Some(1))
    {
        if let Some(bid) = string_at(h, "/bubbleId")
            && let Some(b) = db.kv_json(&format!("bubbleId:{session_id}:{bid}"))
            && let Some(p) = normalize_preview(&extract_cursor_text(&b))
        {
            return Some(p);
        }
    }
    None
}

fn snapshot_and_delete_rows(
    tx: &rusqlite::Transaction<'_>,
    db_path: &Path,
    table: &str,
    key_col: &str,
    match_val: &str,
    pat: Option<&str>,
    trash: &mut super::super::trash::TrashBatch,
) -> Result<usize> {
    if !sqlite_table_exists(tx, table).unwrap_or(false) {
        return Ok(0);
    }
    let where_sql = if pat.is_some() {
        format!("{key_col} = ?1 OR {key_col} LIKE ?2")
    } else {
        format!("{key_col} = ?1")
    };
    let mut stmt = tx.prepare(&format!("SELECT * FROM {table} WHERE {where_sql}"))?;
    let names: Vec<_> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(
        std::iter::once(match_val).chain(pat),
    ))?;
    while let Some(row) = rows.next()? {
        let columns = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                Ok((
                    n.clone(),
                    super::super::trash::SqliteValue::capture(row.get_ref(i)?)?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        trash.push_cursor_row(super::super::trash::CursorRow {
            database: db_path.to_path_buf(),
            table: table.to_owned(),
            key: row.get(key_col)?,
            columns,
        });
    }
    drop(rows);
    drop(stmt);
    let del_sql = format!("DELETE FROM {table} WHERE {where_sql}");
    let res = pat.map_or_else(
        || tx.execute(&del_sql, params![match_val]),
        |p| tx.execute(&del_sql, params![match_val, p]),
    );
    Ok(res.unwrap_or(0))
}

pub(super) fn delete_cursor_index_records(
    home: &Path,
    session_id: &str,
    trash: &mut super::super::trash::TrashBatch,
) -> Result<usize> {
    let mut removed = 0_usize;
    let (composer_key, bubble_pat) = (
        format!("composerData:{session_id}"),
        format!("bubbleId:{session_id}:%"),
    );
    for dir in cursor_global_storage_dirs(home) {
        let db_path = dir.join("state.vscdb");
        if !db_path.is_file() {
            continue;
        }
        let Ok(mut conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            continue;
        };
        let Ok(tx) = conn.transaction() else { continue };
        for (table, key_col, match_val, pat) in [
            ("composerHeaders", "composerId", session_id, None),
            (
                "cursorDiskKV",
                "key",
                composer_key.as_str(),
                Some(bubble_pat.as_str()),
            ),
            (
                "ItemTable",
                "key",
                composer_key.as_str(),
                Some(bubble_pat.as_str()),
            ),
        ] {
            removed +=
                snapshot_and_delete_rows(&tx, &db_path, table, key_col, match_val, pat, trash)?;
        }
        tx.commit()
            .context("failed to commit Cursor session deletion")?;
    }
    Ok(removed)
}

pub(super) fn agy_root(home: &Path) -> PathBuf {
    home.join(".gemini/antigravity-cli")
}

fn open_sqlite_readonly(db_path: &Path) -> Option<Connection> {
    if !db_path.is_file() {
        return None;
    }
    if let Ok(c) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        return Some(c);
    }
    let raw = db_path.to_string_lossy().replace('\\', "/");
    let mut enc = String::with_capacity(raw.len() + 24);
    enc.push_str(if raw.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for b in raw.bytes() {
        match b {
            b'%' => enc.push_str("%25"),
            b'?' => enc.push_str("%3F"),
            b'#' => enc.push_str("%23"),
            _ => enc.push(b as char),
        }
    }
    enc.push_str("?mode=ro&immutable=1");
    Connection::open_with_flags(
        enc,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()
}

fn parse_agy_timestamp(raw: &str) -> Option<u64> {
    let norm = raw.trim().replacen(' ', "T", 1);
    chrono::DateTime::parse_from_rfc3339(&norm)
        .map(|t| t.timestamp())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(&norm, "%Y-%m-%dT%H:%M:%S%.f")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(&norm, "%Y-%m-%dT%H:%M:%S"))
                .map(|t| t.and_utc().timestamp())
        })
        .ok()
        .and_then(|s| u64::try_from(s).ok())
}

fn decode_agy_workspace(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let first = if t.starts_with('[') {
        serde_json::from_str::<Vec<String>>(t)
            .ok()?
            .into_iter()
            .find(|s| !s.trim().is_empty())?
    } else {
        t.to_owned()
    };
    let s = first.strip_prefix("file://").unwrap_or(&first);
    let bs = s.as_bytes();
    let trimmed = if bs.first() == Some(&b'/')
        && bs.get(1).is_some_and(u8::is_ascii_alphabetic)
        && bs.get(2) == Some(&b':')
    {
        &s[1..]
    } else {
        s
    };
    percent_decode_path(trimmed)
}

pub(super) fn scan_agy(
    ctx: &ScanCtx<'_>,
    cache: &SessionCache,
    delta: &mut CacheDelta,
    sessions: &mut Vec<AgentSession>,
) -> Result<()> {
    let root = agy_root(ctx.home);
    let db_path = root.join("conversation_summaries.db");
    let Some(fp) = sqlite_fingerprint(&db_path) else {
        return Ok(());
    };
    let key = CursorCacheKey {
        fp,
        include_empty: ctx.include_empty,
        include_archived: false,
    };
    let cached = if let Some(hit) = cache.cursor_dbs.get(&key) {
        hit.clone()
    } else {
        let Some(found) = read_agy_db(ctx, &db_path)? else {
            return Ok(());
        };
        delta.cursor_dbs.push((key, found.clone()));
        found
    };
    for f in cached {
        if ctx.since_cutoff.is_some_and(|c| f.updated_at < c) {
            continue;
        }
        let transcript = root
            .join("brain")
            .join(&f.id)
            .join(".system_generated/logs/transcript.jsonl");
        let conv_db = root.join("conversations").join(format!("{}.db", f.id));
        let mut related_paths = BTreeSet::new();
        let path = if transcript.is_file() {
            if conv_db.exists() {
                related_paths.insert(conv_db);
            }
            transcript
        } else {
            conv_db
        };
        sessions.push(AgentSession {
            kind: AgentKind::Antigravity,
            id: f.id,
            title: f.title,
            project: f.project,
            path,
            related_paths,
            is_subagent: f.is_subagent,
            parent_session_id: f.parent_session_id,
            started_at: f.started_at,
            updated_at: f.updated_at,
            tokens: None,
            cost_usd: None,
        });
    }
    Ok(())
}

fn read_agy_db(ctx: &ScanCtx<'_>, db_path: &Path) -> Result<Option<Vec<CachedSessionFields>>> {
    let Some(conn) = open_sqlite_readonly(db_path) else {
        return Ok(None);
    };
    if !sqlite_table_exists(&conn, "conversation_summaries").unwrap_or(false) {
        return Ok(None);
    }
    let db_secs = file_mtime_parts(&fs::metadata(db_path)?).0;
    let Ok(mut stmt) = conn
        .prepare("SELECT conversation_id, title, preview, step_count, last_modified_time, workspace_uris, parent_conversation_id, nesting_depth, app_data_dir FROM conversation_summaries")
        .or_else(|_| conn.prepare("SELECT conversation_id, title, preview, step_count, last_modified_time, workspace_uris, parent_conversation_id, nesting_depth, '' FROM conversation_summaries"))
    else {
        return Ok(None);
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
            r.get::<_, i64>(3).unwrap_or_default(),
            r.get::<_, String>(4).unwrap_or_default(),
            r.get::<_, String>(5).unwrap_or_default(),
            r.get::<_, String>(6).unwrap_or_default(),
            r.get::<_, i64>(7).unwrap_or_default(),
            r.get::<_, String>(8).unwrap_or_default(),
        ))
    }) else {
        return Ok(None);
    };
    let mut found = Vec::new();
    for (id, title, preview, steps, modified, workspaces, parent_id, depth, app_dir) in
        rows.flatten()
    {
        if id.trim().is_empty() || (!app_dir.is_empty() && app_dir != "antigravity-cli") {
            continue;
        }
        if steps <= 0 && !ctx.include_empty {
            continue;
        }
        let parent_session_id = (!parent_id.trim().is_empty()).then_some(parent_id);
        found.push(CachedSessionFields {
            id,
            title: normalize_preview(&title).or_else(|| normalize_preview(&preview)),
            project: decode_agy_workspace(&workspaces),
            started_at: None,
            updated_at: parse_agy_timestamp(&modified).unwrap_or(db_secs),
            is_subagent: parent_session_id.is_some() || depth > 0,
            parent_session_id,
        });
    }
    Ok(Some(found))
}

pub(super) fn collect_agy_artifacts(
    home: &Path,
    s: &AgentSession,
    files: &mut BTreeSet<PathBuf>,
    dirs: &mut BTreeSet<PathBuf>,
) {
    let root = agy_root(home);
    let brain_dir = root.join("brain").join(&s.id);
    if s.path.starts_with(&brain_dir)
        && !fs::symlink_metadata(&brain_dir).is_ok_and(|m| m.file_type().is_symlink())
    {
        files.remove(&s.path);
    }
    for suffix in ["db", "db-wal", "db-shm"] {
        files.insert(
            root.join("conversations")
                .join(format!("{}.{suffix}", s.id)),
        );
    }
    files.insert(root.join("presence").join(format!("{}.lock", s.id)));
    dirs.insert(brain_dir);
}

pub(super) fn delete_agy_index_records(
    home: &Path,
    session_id: &str,
    trash: &mut super::super::trash::TrashBatch,
) -> Result<usize> {
    let db_path = agy_root(home).join("conversation_summaries.db");
    if !db_path.is_file() {
        return Ok(0);
    }
    let Ok(mut conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Ok(0);
    };
    let Ok(tx) = conn.transaction() else {
        return Ok(0);
    };
    let mut removed = 0_usize;
    for table in ["conversation_summaries", "conversation_parents"] {
        removed += snapshot_and_delete_rows(
            &tx,
            &db_path,
            table,
            "conversation_id",
            session_id,
            None,
            trash,
        )?;
    }
    let _ = tx.execute(
        "DELETE FROM conversations_fts WHERE conversation_id = ?1",
        params![session_id],
    );
    tx.commit()
        .context("failed to commit Antigravity session deletion")?;
    Ok(removed)
}
