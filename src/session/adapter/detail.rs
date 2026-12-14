//! Native transcript decoders that normalize provider records into session messages.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::Value;

use super::super::{
    MAX_JSON_BYTES, MAX_RECORD_BYTES, MetricError, ResponseMetrics, SessionMessage,
    SessionMessageKind, SessionMessageMetrics, TokenUsage, ToolMetrics, content_text_full,
    file_stem, files_with_extension, read_json_file, string_at, visit_bounded_lines,
};
use super::storage::{CursorDb, extract_cursor_text};
use crate::AgentKind;

#[derive(Default)]
pub(super) struct LoadedSession {
    pub(super) tokens: Option<u64>,
    pub(super) cost_usd: Option<f64>,
    pub(super) messages: Vec<SessionMessage>,
}

const fn msg(
    kind: SessionMessageKind,
    timestamp: Option<String>,
    model: Option<String>,
    content: String,
) -> SessionMessage {
    SessionMessage {
        fork_point: None,
        kind,
        timestamp,
        model,
        metrics: SessionMessageMetrics {
            response: None,
            tool: None,
        },
        content,
    }
}

fn ensure_complete(path: &Path, skipped: bool) -> Result<()> {
    if skipped {
        bail!(
            "cannot show the complete transcript because {} contains a record larger than {MAX_RECORD_BYTES} bytes",
            path.display()
        );
    }
    Ok(())
}

fn response_target(messages: &[SessionMessage], allow_tool: bool) -> Option<usize> {
    messages
        .iter()
        .rposition(|m| m.kind == SessionMessageKind::Assistant)
        .or_else(|| {
            allow_tool
                .then(|| {
                    messages.iter().rposition(|m| {
                        matches!(
                            m.kind,
                            SessionMessageKind::ToolCall | SessionMessageKind::Skill
                        )
                    })
                })
                .flatten()
        })
}

#[derive(Default)]
struct UsageAcc {
    codex_tokens: Option<u64>,
    anon_tokens: u64,
    by_id: BTreeMap<String, u64>,
    tokens: u64,
    has_tokens: bool,
    cost_usd: f64,
    has_cost: bool,
}

impl UsageAcc {
    fn finish(self, kind: Option<&AgentKind>) -> (Option<u64>, Option<f64>) {
        match kind {
            Some(AgentKind::Codex) => (self.codex_tokens, None),
            Some(AgentKind::ClaudeCode) => (
                self.has_tokens.then_some(
                    self.by_id
                        .into_values()
                        .fold(self.anon_tokens, u64::saturating_add),
                ),
                None,
            ),
            _ => (
                self.has_tokens.then_some(self.tokens),
                self.has_cost.then_some(self.cost_usd),
            ),
        }
    }
}

#[derive(Default)]
struct CodexState {
    usage: UsageAcc,
    messages: Vec<SessionMessage>,
    cur_model: Option<String>,
    cur_turn: Option<String>,
    pending: Option<usize>,
    turn_last: Option<usize>,
    tool_targets: BTreeMap<String, usize>,
}

pub(super) fn codex_detail(path: &Path) -> Result<LoadedSession> {
    let mut st = CodexState::default();
    let skipped = visit_bounded_lines(path, |line| {
        if let Ok(rec) = serde_json::from_slice::<Value>(line) {
            step_codex_record(&mut st, &rec);
        }
    })?;
    ensure_complete(path, skipped)?;
    let (tokens, cost_usd) = st.usage.finish(Some(&AgentKind::Codex));
    Ok(LoadedSession {
        tokens,
        cost_usd,
        messages: st.messages,
    })
}

fn step_codex_record(st: &mut CodexState, rec: &Value) {
    if rec.pointer("/payload/type").and_then(Value::as_str) == Some("token_count")
        && let Some(total) = rec
            .pointer("/payload/info/total_token_usage/total_tokens")
            .and_then(Value::as_u64)
    {
        st.usage.codex_tokens = Some(total);
    }
    let Some(payload) = rec.get("payload") else {
        return;
    };
    if rec.get("type").and_then(Value::as_str) == Some("turn_context") {
        st.cur_model = model_id(payload);
        st.cur_turn = string_at(payload, "/turn_id");
        return;
    }
    let Some(ptype) = payload.get("type").and_then(Value::as_str) else {
        return;
    };
    handle_codex_event(st, ptype, payload);
    let ts = string_at(rec, "/timestamp").or_else(|| string_at(rec, "/payload/timestamp"));
    let parsed = if ptype == "message" {
        let role = payload
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("system");
        payload
            .get("content")
            .map(|c| {
                let kind = SessionMessageKind::from_provider_role(role);
                let model = (kind == SessionMessageKind::Assistant)
                    .then(|| model_id(payload).or_else(|| st.cur_model.clone()))
                    .flatten();
                messages_from_content(kind, ts, model, c)
            })
            .unwrap_or_default()
    } else {
        let kind = match ptype {
            "error" => SessionMessageKind::Error,
            _ if ptype.contains("call_output") || ptype.ends_with("_result") => {
                SessionMessageKind::ToolResult
            }
            _ if ptype.ends_with("_call") => tool_call_kind(payload),
            _ => SessionMessageKind::System,
        };
        content_text_full(payload)
            .map(|c| vec![msg(kind, ts, None, c)])
            .unwrap_or_default()
    };
    let start = st.messages.len();
    st.messages.extend(parsed);
    if matches!(ptype, "function_call" | "custom_tool_call")
        && let Some(cid) = string_at(payload, "/call_id")
        && let Some(rel) = st.messages[start..].iter().position(|m| {
            matches!(
                m.kind,
                SessionMessageKind::ToolCall | SessionMessageKind::Skill
            )
        })
    {
        st.tool_targets.insert(cid, start + rel);
    }
    if st.messages[start..]
        .iter()
        .any(|m| m.kind == SessionMessageKind::User)
    {
        (st.pending, st.turn_last) = (None, None);
    }
    if let Some(rel) = st.messages[start..]
        .iter()
        .rposition(|m| m.kind == SessionMessageKind::Assistant)
    {
        (st.pending, st.turn_last) = (Some(start + rel), Some(start + rel));
    }
}

fn handle_codex_event(st: &mut CodexState, ptype: &str, payload: &Value) {
    match ptype {
        "task_started" => {
            st.cur_turn = string_at(payload, "/turn_id").or_else(|| st.cur_turn.take());
            (st.pending, st.turn_last) = (None, None);
        }
        "token_count" => {
            if let Some(i) = st.pending.take()
                && let Some(u) = payload.pointer("/info/last_token_usage")
            {
                st.messages[i].metrics.response_mut().tokens = token_usage(u);
            }
        }
        "task_complete" | "turn_aborted" => {
            if let Some(i) = st.turn_last {
                if ptype == "task_complete" {
                    st.messages[i].fork_point =
                        string_at(payload, "/turn_id").or_else(|| st.cur_turn.clone());
                }
                let r = st.messages[i].metrics.response_mut();
                r.duration_ms = payload.get("duration_ms").and_then(number_as_ms);
                r.time_to_first_token_ms =
                    payload.get("time_to_first_token_ms").and_then(number_as_ms);
                r.finish_reason = string_at(payload, "/reason")
                    .or_else(|| string_at(payload, "/status"))
                    .or_else(|| Some(ptype.to_owned()));
            }
        }
        "mcp_tool_call_end" | "patch_apply_end" => {
            if let Some(cid) = string_at(payload, "/call_id")
                && let Some(i) = st.tool_targets.get(&cid).copied()
            {
                let t = st.messages[i].metrics.tool_mut();
                t.duration_ms = payload
                    .get("duration_ms")
                    .and_then(number_as_ms)
                    .or_else(|| {
                        let d = payload.get("duration")?;
                        Some(
                            d.get("secs")?.as_u64()?.saturating_mul(1_000)
                                + d.get("nanos").and_then(Value::as_u64).unwrap_or(0) / 1_000_000,
                        )
                    });
                t.status = string_at(payload, "/status")
                    .or_else(|| {
                        payload
                            .get("success")
                            .and_then(Value::as_bool)
                            .map(|b| if b { "completed" } else { "error" }.into())
                    })
                    .or_else(|| {
                        payload.get("result").and_then(|r| {
                            r.get("Ok")
                                .map(|_| "completed".into())
                                .or_else(|| r.get("Err").map(|_| "error".into()))
                        })
                    });
                t.exit_code = payload.get("exit_code").and_then(Value::as_i64);
                t.error = metric_error(payload)
                    .or_else(|| {
                        string_at(payload, "/stderr")
                            .filter(|s| !s.trim().is_empty())
                            .map(|message| MetricError {
                                code: None,
                                message,
                            })
                    })
                    .or_else(|| {
                        Some(MetricError {
                            code: None,
                            message: content_text_full(payload.pointer("/result/Err")?)?,
                        })
                    });
            }
        }
        _ => {}
    }
}

pub(super) fn nested_jsonl_detail(path: &Path, kind: &AgentKind) -> Result<LoadedSession> {
    let (mut usage, mut messages) = (UsageAcc::default(), Vec::<SessionMessage>::new());
    let (mut metric_targets, mut tool_targets) = (BTreeMap::new(), BTreeMap::new());
    let skipped = visit_bounded_lines(path, |line| {
        if let Ok(rec) = serde_json::from_slice::<Value>(line) {
            record_nested_usage(&rec, kind, &mut usage);
            step_nested_message(&rec, &mut messages, &mut metric_targets, &mut tool_targets);
        }
    })?;
    ensure_complete(path, skipped)?;
    let (tokens, cost_usd) = usage.finish(Some(kind));
    Ok(LoadedSession {
        tokens,
        cost_usd,
        messages,
    })
}

fn record_nested_usage(rec: &Value, kind: &AgentKind, usage: &mut UsageAcc) {
    let Some(u) = rec.pointer("/message/usage") else {
        return;
    };
    match kind {
        AgentKind::ClaudeCode => {
            if let Some(t) = token_usage_with_component_total(u).total {
                usage.has_tokens = true;
                if let Some(id) = string_at(rec, "/message/id") {
                    usage.by_id.insert(id, t);
                } else {
                    usage.anon_tokens = usage.anon_tokens.saturating_add(t);
                }
            }
        }
        AgentKind::Pi | AgentKind::OhMyPi => {
            if let Some(t) = u.get("totalTokens").and_then(Value::as_u64) {
                usage.has_tokens = true;
                usage.tokens = usage.tokens.saturating_add(t);
            }
            if let Some(c) = u.pointer("/cost/total").and_then(Value::as_f64) {
                usage.has_cost = true;
                usage.cost_usd += c;
            }
        }
        _ => {}
    }
}

fn step_nested_message(
    rec: &Value,
    messages: &mut Vec<SessionMessage>,
    metric_targets: &mut BTreeMap<String, usize>,
    tool_targets: &mut BTreeMap<String, (usize, Option<u64>)>,
) {
    let Some((role, content)) = rec
        .pointer("/message/role")
        .and_then(Value::as_str)
        .zip(rec.pointer("/message/content"))
    else {
        return;
    };
    let ts = string_at(rec, "/timestamp").or_else(|| string_at(rec, "/message/timestamp"));
    let model = rec.pointer("/message").and_then(model_id);
    let pkind = SessionMessageKind::from_provider_role(role);
    let mut parsed = parsed_messages_from_content(pkind, ts.clone(), model.clone(), content);
    if let Some(tid) =
        string_at(rec, "/message/toolCallId").or_else(|| string_at(rec, "/message/tool_use_id"))
    {
        for p in &mut parsed {
            if p.message.kind == SessionMessageKind::ToolResult && p.tool_call_id.is_none() {
                p.tool_call_id = Some(tid.clone());
            }
        }
    }
    let start = messages.len();
    let events: Vec<_> = parsed
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            Some((
                p.message.kind,
                p.tool_call_id.clone()?,
                start + i,
                p.tool_status.clone(),
                p.tool_error.clone(),
            ))
        })
        .collect();
    messages.extend(parsed.into_iter().map(|p| p.message));
    if pkind == SessionMessageKind::Assistant
        && let Some(rel) = response_target(&messages[start..], true)
    {
        let idx = start + rel;
        messages[idx].model = model;
        if let Some(mid) = string_at(rec, "/message/id")
            && let Some(prev) = metric_targets.insert(mid, idx)
        {
            messages[prev].metrics = SessionMessageMetrics::default();
        }
        let native = rec.pointer("/message").unwrap_or(rec);
        messages[idx].metrics.response = Some(ResponseMetrics {
            duration_ms: rec.pointer("/message/duration").and_then(number_as_ms),
            time_to_first_token_ms: rec.pointer("/message/ttft").and_then(number_as_ms),
            cost_usd: rec
                .pointer("/message/usage/cost/total")
                .and_then(Value::as_f64),
            finish_reason: string_at(rec, "/message/stopReason")
                .or_else(|| string_at(rec, "/message/stop_reason")),
            retry_count: u64_at(native, &["/retryCount", "/retry_count", "/retries"]),
            error: metric_error(native),
            tokens: rec
                .pointer("/message/usage")
                .map_or_else(TokenUsage::default, token_usage_with_component_total),
        });
    }
    let ts_ms = ts.as_deref().and_then(|v| {
        v.parse().ok().or_else(|| {
            chrono::DateTime::parse_from_rfc3339(v)
                .ok()
                .and_then(|t| t.timestamp_millis().try_into().ok())
        })
    });
    for (ekind, eid, target, status, err) in events {
        if matches!(
            ekind,
            SessionMessageKind::ToolCall | SessionMessageKind::Skill
        ) {
            tool_targets.insert(eid, (target, ts_ms));
            continue;
        }
        let Some((call_target, started_at)) = tool_targets.get(&eid).copied() else {
            continue;
        };
        let is_err = rec.pointer("/message/isError").and_then(Value::as_bool);
        let t = messages[call_target].metrics.tool_mut();
        t.status = status.or_else(|| is_err.map(|e| if e { "error" } else { "completed" }.into()));
        t.duration_ms = rec
            .pointer("/message/details/wallTimeMs")
            .and_then(number_as_ms)
            .or_else(|| ts_ms.zip(started_at).map(|(e, s)| e.saturating_sub(s)));
        t.exit_code = rec
            .pointer("/message/details/exitCode")
            .and_then(Value::as_i64);
        t.error = err.or_else(|| metric_error(rec.pointer("/message").unwrap_or(rec)));
    }
}

pub(super) fn gemini_detail(path: &Path) -> Result<LoadedSession> {
    let Some(session) = read_json_file(path)? else {
        return Ok(LoadedSession::default());
    };
    let (mut total, mut has_tokens, mut messages) = (0_u64, false, Vec::new());
    for m in session
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(t) = m.pointer("/tokens/total").and_then(Value::as_u64) {
            has_tokens = true;
            total = total.saturating_add(t);
        }
        let Some((role, content)) = m
            .get("type")
            .or_else(|| m.get("role"))
            .and_then(Value::as_str)
            .zip(m.get("content"))
        else {
            continue;
        };
        let mut parsed = messages_from_content(
            SessionMessageKind::from_provider_role(role),
            string_at(m, "/timestamp"),
            model_id(m),
            content,
        );
        for call in m
            .get("toolCalls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut obj = call.clone();
            if let Some(o) = obj.as_object_mut() {
                o.remove("result");
            }
            let cts = string_at(call, "/timestamp").or_else(|| string_at(m, "/timestamp"));
            if let Some(c) = content_text_full(&obj) {
                let mut mc = msg(tool_call_kind(call), cts.clone(), None, c);
                mc.metrics.tool = tool_metrics(call);
                parsed.push(mc);
            }
            if let Some(res) = call.get("result")
                && let Some(c) = content_text_full(res)
            {
                parsed.push(msg(SessionMessageKind::ToolResult, cts, None, c));
            }
        }
        if SessionMessageKind::from_provider_role(role) == SessionMessageKind::Assistant
            && let Some(idx) = response_target(&parsed, true)
        {
            parsed[idx].model = model_id(m);
            parsed[idx].metrics.response = Some(ResponseMetrics {
                duration_ms: m
                    .get("durationMs")
                    .and_then(number_as_ms)
                    .or_else(|| m.pointer("/metrics/durationMs").and_then(number_as_ms)),
                finish_reason: string_at(m, "/finishReason")
                    .or_else(|| string_at(m, "/stopReason")),
                retry_count: u64_at(m, &["/retryCount", "/retry_count", "/retries"]),
                error: metric_error(m),
                tokens: m
                    .get("tokens")
                    .or_else(|| m.get("usage"))
                    .map_or_else(TokenUsage::default, token_usage_with_component_total),
                ..ResponseMetrics::default()
            });
        }
        messages.extend(parsed);
    }
    Ok(LoadedSession {
        tokens: has_tokens.then_some(total),
        cost_usd: None,
        messages,
    })
}

pub(super) fn opencode_detail(home: &Path, session_id: &str) -> Result<LoadedSession> {
    let storage = home.join(".local/share/opencode/storage");
    let (mut usage, mut rows) = (UsageAcc::default(), Vec::new());
    for mpath in files_with_extension(&storage.join("message").join(session_id), "json")? {
        let Some(m) = read_json_file(&mpath)? else {
            continue;
        };
        if let Some(u) = m.get("tokens") {
            usage.has_tokens = true;
            for ptr in [
                "/input",
                "/output",
                "/reasoning",
                "/cache/read",
                "/cache/write",
            ] {
                usage.tokens = usage
                    .tokens
                    .saturating_add(u.pointer(ptr).and_then(Value::as_u64).unwrap_or(0));
            }
        }
        if let Some(c) = m.get("cost").and_then(Value::as_f64) {
            usage.has_cost = true;
            usage.cost_usd += c;
        }
        let Some(role) = m.get("role").and_then(Value::as_str) else {
            continue;
        };
        let Some(mid) = string_at(&m, "/id").or_else(|| file_stem(&mpath)) else {
            continue;
        };
        let created = m.pointer("/time/created").and_then(Value::as_u64);
        let ts = m
            .pointer("/time/created")
            .map(Value::to_string)
            .or_else(|| string_at(&m, "/timestamp"));
        let (pkind, model, mut parsed, mut first_start) = (
            SessionMessageKind::from_provider_role(role),
            model_id(&m),
            Vec::new(),
            None::<u64>,
        );
        for ppath in files_with_extension(&storage.join("part").join(&mid), "json")? {
            if let Some(part) = read_json_file(&ppath)? {
                if let Some(s) = part.pointer("/time/start").and_then(Value::as_u64) {
                    first_start = Some(first_start.map_or(s, |v| v.min(s)));
                }
                parse_opencode_part(&part, pkind, ts.as_deref(), model.as_deref(), &mut parsed);
            }
        }
        if parsed.is_empty()
            && let Some(c) = m.get("content")
        {
            parsed.extend(messages_from_content(pkind, ts, model, c));
        }
        if let Some(idx) = response_target(&parsed, false) {
            parsed[idx].metrics.response = Some(ResponseMetrics {
                duration_ms: m
                    .pointer("/time/completed")
                    .and_then(Value::as_u64)
                    .zip(created)
                    .map(|(c, s)| c.saturating_sub(s)),
                time_to_first_token_ms: first_start.zip(created).map(|(s, c)| s.saturating_sub(c)),
                cost_usd: m.get("cost").and_then(Value::as_f64),
                finish_reason: string_at(&m, "/finish"),
                retry_count: u64_at(&m, &["/retryCount", "/retry_count", "/retries"]),
                error: metric_error(&m),
                tokens: m
                    .get("tokens")
                    .map_or_else(TokenUsage::default, token_usage_with_component_total),
            });
        }
        for (pi, sm) in parsed.into_iter().enumerate() {
            rows.push((created.unwrap_or(0), mpath.clone(), pi, sm));
        }
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let (tokens, cost_usd) = usage.finish(None);
    Ok(LoadedSession {
        tokens,
        cost_usd,
        messages: rows.into_iter().map(|r| r.3).collect(),
    })
}

fn parse_opencode_part(
    part: &Value,
    pkind: SessionMessageKind,
    ts: Option<&str>,
    model: Option<&str>,
    parsed: &mut Vec<SessionMessage>,
) {
    if part.get("type").and_then(Value::as_str) == Some("tool") {
        let start_len = parsed.len();
        for (ptr, k) in [
            ("/state/input", tool_call_kind(part)),
            ("/state/output", SessionMessageKind::ToolResult),
            ("/state/error", SessionMessageKind::Error),
        ] {
            if let Some(val) = part.pointer(ptr) {
                let mut obj = serde_json::Map::new();
                if let Some(t) = part.get("tool").or_else(|| part.get("name")) {
                    obj.insert("tool".into(), t.clone());
                }
                obj.insert(
                    ptr.rsplit('/').next().unwrap_or("value").into(),
                    val.clone(),
                );
                if let Some(c) = content_text_full(&Value::Object(obj)) {
                    let mut sm = msg(k, ts.map(str::to_owned), None, c);
                    if ptr == "/state/input" {
                        sm.metrics.tool = tool_metrics(part);
                    }
                    parsed.push(sm);
                }
            }
        }
        if parsed.len() == start_len
            && let Some(c) = content_text_full(part)
        {
            parsed.push(msg(tool_call_kind(part), ts.map(str::to_owned), None, c));
        }
    } else {
        parsed.extend(messages_from_content(
            pkind,
            ts.map(str::to_owned),
            model.map(str::to_owned),
            part,
        ));
    }
}

#[derive(Default)]
struct GrokState {
    messages: Vec<SessionMessage>,
    pending: Option<(SessionMessageKind, usize)>,
    last_assistant: Option<usize>,
    tool_targets: BTreeMap<String, usize>,
    tokens: u64,
    has_tokens: bool,
}

pub(super) fn grok_detail(path: &Path) -> Result<LoadedSession> {
    let mut st = GrokState::default();
    let skipped = visit_bounded_lines(path, |line| {
        let Ok(rec) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(up) = rec.pointer("/params/update") else {
            return;
        };
        let Some(kind) = up.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };
        let ts = rec
            .get("timestamp")
            .and_then(Value::as_i64)
            .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
            .map(|t| t.to_rfc3339())
            .or_else(|| string_at(&rec, "/timestamp"));
        let model = string_at(up, "/_meta/modelId");
        let chunk = match kind {
            "user_message_chunk" => Some((SessionMessageKind::User, None)),
            "agent_message_chunk" => Some((SessionMessageKind::Assistant, model)),
            "agent_thought_chunk" => Some((SessionMessageKind::System, model)),
            _ => None,
        };
        if let Some((ckind, cmodel)) = chunk {
            if let Some(text) = up
                .get("content")
                .and_then(content_text_full)
                .filter(|s| !s.is_empty())
            {
                if let Some((pk, idx)) = st.pending
                    && pk == ckind
                {
                    st.messages[idx].content.push_str(&text);
                } else {
                    let idx = st.messages.len();
                    st.messages.push(msg(ckind, ts, cmodel, text));
                    st.pending = Some((ckind, idx));
                }
                if ckind == SessionMessageKind::Assistant {
                    st.last_assistant = st.pending.map(|(_, i)| i);
                }
            }
            return;
        }
        st.pending = None;
        step_grok_event(&mut st, kind, up, ts);
    })?;
    ensure_complete(path, skipped)?;
    Ok(LoadedSession {
        tokens: st.has_tokens.then_some(st.tokens),
        cost_usd: None,
        messages: st.messages,
    })
}

fn step_grok_event(st: &mut GrokState, kind: &str, up: &Value, ts: Option<String>) {
    match kind {
        "tool_call" => {
            let title = string_at(up, "/title");
            let mut obj = serde_json::Map::new();
            if let Some(t) = title.clone() {
                obj.insert("tool".into(), Value::String(t));
            }
            if let Some(i) = up.get("rawInput") {
                obj.insert("input".into(), i.clone());
            }
            if let Some(c) = content_text_full(&Value::Object(obj)).or(title) {
                let idx = st.messages.len();
                st.messages.push(msg(tool_call_kind(up), ts, None, c));
                if let Some(tid) = string_at(up, "/toolCallId") {
                    st.tool_targets.insert(tid, idx);
                }
            }
        }
        "tool_call_update" => {
            if let Some(tid) = string_at(up, "/toolCallId")
                && let Some(idx) = st.tool_targets.get(&tid).copied()
            {
                let t = st.messages[idx].metrics.tool_mut();
                t.status = string_at(up, "/status").or_else(|| t.status.take());
                t.error = metric_error(up).or_else(|| t.error.take());
            }
            if let Some(c) = up.get("content").and_then(content_text_full) {
                st.messages
                    .push(msg(SessionMessageKind::ToolResult, ts, None, c));
            }
        }
        "turn_completed" if up.get("usage").is_some() => {
            let u = up.get("usage").expect("checked");
            let parsed = TokenUsage {
                total: u.get("totalTokens").and_then(Value::as_u64),
                input: u.get("inputTokens").and_then(Value::as_u64),
                output: u.get("outputTokens").and_then(Value::as_u64),
                cache_read: u.get("cachedReadTokens").and_then(Value::as_u64),
                cache_write: u.get("cacheCreationTokens").and_then(Value::as_u64),
                reasoning: u.get("reasoningTokens").and_then(Value::as_u64),
                ..TokenUsage::default()
            };
            if let Some(t) = parsed
                .total
                .or_else(|| optional_sum([parsed.input, parsed.output, parsed.reasoning]))
            {
                st.has_tokens = true;
                st.tokens = st.tokens.saturating_add(t);
            }
            if let Some(idx) = st.last_assistant {
                let r = st.messages[idx].metrics.response_mut();
                r.tokens = parsed;
                r.duration_ms = up.get("elapsed_ms").and_then(number_as_ms);
                r.finish_reason = string_at(up, "/stop_reason");
                if let Some(m) = u
                    .get("modelUsage")
                    .and_then(Value::as_object)
                    .and_then(|ms| ms.keys().next().cloned())
                {
                    st.messages[idx].model.get_or_insert(m);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn agy_detail(path: &Path) -> Result<LoadedSession> {
    if path.extension().and_then(|e| e.to_str()) == Some("db") {
        return Ok(LoadedSession::default());
    }
    let full = path.with_file_name("transcript_full.jsonl");
    let source = if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl")
        && std::fs::metadata(&full).is_ok_and(|m| m.is_file() && m.len() <= MAX_JSON_BYTES)
    {
        full
    } else {
        path.to_path_buf()
    };
    let (mut messages, mut tokens, mut has_tokens) = (Vec::new(), 0_u64, false);
    let skipped = visit_bounded_lines(&source, |line| {
        let Ok(rec) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        step_agy_record(&rec, &mut messages, &mut tokens, &mut has_tokens);
    })?;
    ensure_complete(&source, skipped)?;
    Ok(LoadedSession {
        tokens: has_tokens.then_some(tokens),
        cost_usd: None,
        messages,
    })
}

fn step_agy_record(
    rec: &Value,
    messages: &mut Vec<SessionMessage>,
    tokens: &mut u64,
    has_tokens: &mut bool,
) {
    let ts = string_at(rec, "/created_at");
    match rec.get("type").and_then(Value::as_str).unwrap_or_default() {
        "USER_INPUT" => {
            if let Some(raw) = rec.get("content").and_then(content_text_full) {
                let text = extract_agy_user_request(&raw);
                if !text.is_empty() {
                    messages.push(msg(SessionMessageKind::User, ts, None, text));
                }
            }
        }
        "PLANNER_RESPONSE" => {
            let model = string_at(rec, "/model");
            let usage = token_usage_with_component_total(rec);
            if let Some(t) = usage.total {
                *has_tokens = true;
                *tokens = tokens.saturating_add(t);
            }
            let start = messages.len();
            if let Some(text) = rec
                .get("content")
                .and_then(content_text_full)
                .filter(|s| !s.is_empty())
            {
                messages.push(msg(
                    SessionMessageKind::Assistant,
                    ts.clone(),
                    model.clone(),
                    text,
                ));
            }
            for call in rec
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(text) = content_text_full(call).or_else(|| string_at(call, "/name")) {
                    messages.push(msg(tool_call_kind(call), ts.clone(), None, text));
                }
            }
            let err = metric_error(rec);
            if let Some(rel) = response_target(&messages[start..], true) {
                let idx = start + rel;
                if messages[idx].model.is_none() {
                    messages[idx].model = model;
                }
                messages[idx].metrics.response = Some(ResponseMetrics {
                    tokens: usage,
                    error: err,
                    ..ResponseMetrics::default()
                });
            } else if let Some(e) = err {
                messages.push(msg(SessionMessageKind::Error, ts, model, e.message));
            }
        }
        "ERROR_MESSAGE" => {
            if let Some(text) = rec
                .get("error")
                .or_else(|| rec.get("content"))
                .and_then(content_text_full)
                .filter(|s| !s.is_empty())
            {
                messages.push(msg(SessionMessageKind::Error, ts, None, text));
            }
        }
        "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" | "CHECKPOINT" | "CONVERSATION_HISTORY" => {
            if let Some(text) = rec
                .get("content")
                .and_then(content_text_full)
                .filter(|s| !s.is_empty())
            {
                messages.push(msg(SessionMessageKind::System, ts, None, text));
            }
        }
        _ => {
            if let Some(text) = rec
                .get("content")
                .and_then(content_text_full)
                .filter(|s| !s.is_empty())
            {
                messages.push(msg(SessionMessageKind::ToolResult, ts, None, text));
            }
        }
    }
}

fn extract_agy_user_request(content: &str) -> String {
    if let Some(start) = content.find("<USER_REQUEST>") {
        let rest = &content[start + "<USER_REQUEST>".len()..];
        if let Some(end) = rest.find("</USER_REQUEST>") {
            return rest[..end].trim().to_owned();
        }
    }
    content.trim().to_owned()
}

#[allow(clippy::unnecessary_wraps)]
pub(super) fn cursor_detail(db_path: &Path, session_id: &str) -> Result<LoadedSession> {
    let mut messages = Vec::new();
    let Some(db) = CursorDb::open_readonly(db_path) else {
        return Ok(LoadedSession::default());
    };
    let Some(val) = db.kv_json(&format!("composerData:{session_id}")) else {
        return Ok(LoadedSession::default());
    };
    let push = |messages: &mut Vec<SessionMessage>, item: &Value, ts: Option<String>| {
        let role = if item.get("type").and_then(Value::as_u64) == Some(1) {
            "user"
        } else {
            "assistant"
        };
        let content = extract_cursor_text(item);
        if !content.trim().is_empty() {
            messages.push(msg(
                SessionMessageKind::from_provider_role(role),
                ts,
                string_at(item, "/model"),
                content,
            ));
        }
    };
    for item in val
        .get("conversation")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push(&mut messages, item, string_at(item, "/createdAt"));
    }
    if messages.is_empty() {
        for head in val
            .get("fullConversationHeadersOnly")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(bid) = string_at(head, "/bubbleId")
                && let Some(bval) = db.kv_json(&format!("bubbleId:{session_id}:{bid}"))
            {
                push(&mut messages, &bval, string_at(head, "/createdAt"));
            }
        }
    }
    Ok(LoadedSession {
        tokens: None,
        cost_usd: None,
        messages,
    })
}

struct ParsedMessage {
    message: SessionMessage,
    tool_call_id: Option<String>,
    tool_status: Option<String>,
    tool_error: Option<MetricError>,
}

fn messages_from_content(
    pkind: SessionMessageKind,
    ts: Option<String>,
    model: Option<String>,
    content: &Value,
) -> Vec<SessionMessage> {
    parsed_messages_from_content(pkind, ts, model, content)
        .into_iter()
        .map(|p| p.message)
        .collect()
}

fn parsed_messages_from_content(
    pkind: SessionMessageKind,
    ts: Option<String>,
    model: Option<String>,
    content: &Value,
) -> Vec<ParsedMessage> {
    if let Value::Array(parts) = content {
        return parts
            .iter()
            .flat_map(|p| parsed_messages_from_content(pkind, ts.clone(), model.clone(), p))
            .collect();
    }
    let kind = content
        .get("type")
        .and_then(Value::as_str)
        .map_or(pkind, |v| match v.to_ascii_lowercase().as_str() {
            "text" | "input_text" | "output_text" => pkind,
            "tool_use" | "tool_call" | "toolcall" | "function_call" => tool_call_kind(content),
            "tool_result" | "toolresult" | "function_call_output" => SessionMessageKind::ToolResult,
            "error" => SessionMessageKind::Error,
            _ => SessionMessageKind::System,
        });
    let ptrs: &[&str] = match kind {
        SessionMessageKind::ToolCall | SessionMessageKind::Skill => {
            &["/id", "/call_id", "/callId", "/toolCallId"]
        }
        SessionMessageKind::ToolResult => &["/tool_use_id", "/toolCallId", "/call_id", "/callId"],
        _ => &[],
    };
    let tool_err = (kind == SessionMessageKind::ToolResult)
        .then(|| content.get("is_error").and_then(Value::as_bool))
        .flatten();
    content_text_full(content)
        .map(|rendered| {
            vec![ParsedMessage {
                tool_call_id: ptrs.iter().find_map(|p| string_at(content, p)),
                tool_status: tool_err.map(|e| if e { "error" } else { "completed" }.into()),
                tool_error: tool_err.filter(|e| *e).map(|_| MetricError {
                    code: None,
                    message: content
                        .get("content")
                        .and_then(Value::as_str)
                        .map_or_else(|| rendered.clone(), str::to_owned),
                }),
                message: msg(
                    kind,
                    ts,
                    (kind == SessionMessageKind::Assistant)
                        .then_some(model)
                        .flatten(),
                    rendered,
                ),
            }]
        })
        .unwrap_or_default()
}

fn tool_call_kind(v: &Value) -> SessionMessageKind {
    if v.get("name")
        .or_else(|| v.get("tool"))
        .or_else(|| v.pointer("/function/name"))
        .and_then(Value::as_str)
        .is_some_and(|n| n.to_ascii_lowercase().contains("skill"))
    {
        SessionMessageKind::Skill
    } else {
        SessionMessageKind::ToolCall
    }
}
fn model_id(v: &Value) -> Option<String> {
    [
        "/model",
        "/modelId",
        "/modelID",
        "/model/id",
        "/model/modelId",
        "/model/modelID",
    ]
    .into_iter()
    .find_map(|p| string_at(v, p))
}
fn metric_error(v: &Value) -> Option<MetricError> {
    let message = ["/errorMessage", "/error/message", "/result/error/message"]
        .into_iter()
        .find_map(|p| string_at(v, p))
        .or_else(|| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| {
            v.pointer("/result/error")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })?;
    let code = [
        "/errorId",
        "/error/code",
        "/error/type",
        "/error/name",
        "/result/error/code",
    ]
    .into_iter()
    .find_map(|p| string_at(v, p));
    Some(MetricError { code, message })
}
fn tool_metrics(v: &Value) -> Option<ToolMetrics> {
    let s = v.get("state").unwrap_or(v);
    let m = ToolMetrics {
        status: string_at(s, "/status"),
        duration_ms: s
            .pointer("/time/end")
            .and_then(Value::as_u64)
            .zip(s.pointer("/time/start").and_then(Value::as_u64))
            .map(|(e, b)| e.saturating_sub(b))
            .or_else(|| s.get("durationMs").and_then(number_as_ms))
            .or_else(|| s.get("wallTimeMs").and_then(number_as_ms)),
        exit_code: ["/exitCode", "/exit_code", "/metadata/exitCode"]
            .into_iter()
            .find_map(|p| s.pointer(p).and_then(Value::as_i64)),
        error: metric_error(s),
    };
    (m != ToolMetrics::default()).then_some(m)
}
fn token_usage(u: &Value) -> TokenUsage {
    let (w5, w1) = (
        u64_at(u, &["/cache_creation/ephemeral_5m_input_tokens"]),
        u64_at(u, &["/cache_creation/ephemeral_1h_input_tokens"]),
    );
    TokenUsage {
        total: u64_at(u, &["/total_tokens", "/totalTokens", "/total"]),
        input: u64_at(u, &["/input_tokens", "/input"]),
        output: u64_at(u, &["/output_tokens", "/output"]),
        cache_read: u64_at(
            u,
            &[
                "/cached_input_tokens",
                "/cache_read_input_tokens",
                "/cache/read",
                "/cacheRead",
                "/cached",
                "/cache_read_tokens",
            ],
        ),
        cache_write: u64_at(
            u,
            &[
                "/cache_creation_input_tokens",
                "/cache/write",
                "/cacheWrite",
            ],
        )
        .or_else(|| optional_sum([w5, w1])),
        cache_write_5m: w5,
        cache_write_1h: w1,
        reasoning: u64_at(
            u,
            &[
                "/reasoning_output_tokens",
                "/reasoning",
                "/reasoningTokens",
                "/thoughts",
            ],
        ),
        tool: u64_at(u, &["/tool", "/toolUsePromptTokenCount"]),
    }
}
fn optional_sum<const N: usize>(vals: [Option<u64>; N]) -> Option<u64> {
    vals.iter()
        .any(Option::is_some)
        .then(|| vals.into_iter().flatten().fold(0, u64::saturating_add))
}
fn token_usage_with_component_total(usage: &Value) -> TokenUsage {
    let mut u = token_usage(usage);
    if u.total.is_none() {
        u.total = optional_sum([
            u.input,
            u.output,
            u.cache_read,
            u.cache_write,
            u.reasoning,
            u.tool,
        ]);
    }
    u
}
fn u64_at(val: &Value, ptrs: &[&str]) -> Option<u64> {
    ptrs.iter()
        .find_map(|p| val.pointer(p).and_then(Value::as_u64))
}
fn number_as_ms(val: &Value) -> Option<u64> {
    val.as_u64().or_else(|| {
        val.as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .and_then(|v| format!("{v:.0}").parse().ok())
    })
}
