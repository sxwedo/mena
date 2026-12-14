use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::fs::atomic_create_private;
use crate::session::{DetailScope, SessionDetail, SessionMessage, SessionMessageKind};
use crate::view::{
    TOOL_TOKEN_ACCOUNTING_NOTE, format_cost, format_message_header, format_metric_error,
    format_model_usage_summary, format_response_summary, format_token_breakdown,
    format_tool_summary, format_unix_timestamp,
};

/// Export a session detail document into `directory` as private Markdown.
///
/// # Errors
///
/// Returns an error when the destination directory cannot be resolved or
/// atomic file creation fails.
pub fn export_session_detail(
    detail: &SessionDetail,
    directory: &Path,
    scope: DetailScope,
) -> Result<PathBuf> {
    export_session_detail_at(detail, directory, SystemTime::now(), scope)
}

#[must_use]
pub fn render_session_detail_markdown(detail: &SessionDetail, scope: DetailScope) -> String {
    render_markdown(detail, SystemTime::now().into(), scope)
}

fn export_session_detail_at(
    detail: &SessionDetail,
    directory: &Path,
    exported_at: SystemTime,
    scope: DetailScope,
) -> Result<PathBuf> {
    let directory = directory
        .canonicalize()
        .with_context(|| format!("failed to resolve export directory {}", directory.display()))?;
    let dt: DateTime<Utc> = exported_at.into();
    let provider = sanitize_filename_component(detail.session.kind.slug(), "agent");
    let session_id = sanitize_filename_component(&detail.session.id, "session");
    let variant = match scope {
        DetailScope::All => "full",
        DetailScope::Conversation => "conv",
    };
    let stem = format!(
        "mena-session-{provider}-{session_id}-{}-{variant}",
        dt.format("%Y%m%d-%H%M%S")
    );
    let md = render_markdown(detail, dt, scope);

    for seq in 1_usize.. {
        let suffix = if seq == 1 {
            String::new()
        } else {
            format!("-{seq}")
        };
        let path = directory.join(format!("{stem}{suffix}.md"));
        if atomic_create_private(&path, md.as_bytes())? {
            return Ok(path);
        }
    }
    unreachable!("an unbounded sequence always has another candidate file name")
}

fn render_markdown(
    detail: &SessionDetail,
    exported_at: DateTime<Utc>,
    scope: DetailScope,
) -> String {
    let mut out = String::from("# Mena Session Export\n\n");
    let s = &detail.session;
    for (label, value) in [
        ("TARGET", s.target()),
        ("Agent", s.kind.to_string()),
        (
            "Title",
            s.title.as_deref().unwrap_or("(untitled)").to_owned(),
        ),
        (
            "Project",
            s.project
                .as_deref()
                .map_or_else(|| "-".to_owned(), |p| p.display().to_string()),
        ),
        ("Started", s.started_at.as_deref().unwrap_or("-").to_owned()),
        ("Updated", format_unix_timestamp(s.updated_at)),
        (
            "Tokens",
            s.tokens.map_or_else(|| "-".to_owned(), |v| v.to_string()),
        ),
        ("Cost", format_cost(s.cost_usd)),
        ("Log File", s.path.display().to_string()),
        ("Exported At", exported_at.to_rfc3339()),
    ] {
        let _ = writeln!(out, "- **{label}:** {}", one_line(&value));
    }

    let model_usage = detail.model_usage();
    if !model_usage.is_empty() {
        out.push_str("\n## Model Usage\n\n");
        for u in &model_usage {
            let _ = writeln!(out, "- {}", format_model_usage_summary(u));
            if let Some(tokens) = format_token_breakdown(u.tokens) {
                let _ = writeln!(out, "  - Token details: {tokens}");
            }
        }
    }

    let visible: Vec<&SessionMessage> = detail.messages_in(scope).collect();
    let _ = writeln!(out, "\n## Conversation ({})\n", scope.label());
    if detail.messages.is_empty() {
        out.push_str("_No persisted chat messages were found for this session._\n");
    } else if visible.is_empty() {
        out.push_str("_No user or assistant messages in this scope._\n");
    }
    let hidden = detail.hidden_message_count(scope);
    if hidden > 0 {
        let _ = writeln!(
            out,
            "_{hidden} tool/system message{} hidden by `{}` scope._\n",
            if hidden == 1 { "" } else { "s" },
            scope.label(),
        );
    }
    for m in visible {
        render_message(&mut out, m);
    }
    out
}

fn render_message(out: &mut String, m: &SessionMessage) {
    let _ = writeln!(out, "### {}\n", format_message_header(m, true));
    if let Some(r) = m.metrics.response.as_ref() {
        if let Some(t) = format_token_breakdown(r.tokens) {
            let _ = writeln!(out, "**Token details:** {t}\n");
        }
        if let Some(s) = format_response_summary(r) {
            let _ = writeln!(out, "**Response:** {s}\n");
        }
        if let Some(e) = r.error.as_ref() {
            let _ = writeln!(out, "**Error:** {}\n", one_line(&format_metric_error(e)));
        }
    }
    if matches!(
        m.kind,
        SessionMessageKind::Skill | SessionMessageKind::ToolCall
    ) {
        if let Some(t) = m.metrics.tool.as_ref() {
            if let Some(s) = format_tool_summary(t) {
                let _ = writeln!(out, "**Tool:** {s}\n");
            }
            if let Some(e) = t.error.as_ref() {
                let _ = writeln!(out, "**Error:** {}\n", one_line(&format_metric_error(e)));
            }
        }
        let _ = writeln!(out, "_{TOOL_TOKEN_ACCOUNTING_NOTE}_\n");
    }

    let fenced = matches!(
        m.kind,
        SessionMessageKind::Skill | SessionMessageKind::ToolCall | SessionMessageKind::ToolResult
    );
    let fence = fenced.then(|| {
        let lang = if serde_json::from_str::<serde_json::Value>(&m.content).is_ok() {
            "json"
        } else {
            ""
        };
        let tick = "`".repeat(longest_backtick_run(&m.content).saturating_add(1).max(3));
        (format!("{tick}{lang}"), tick)
    });
    if let Some((open, _)) = &fence {
        let _ = writeln!(out, "{open}");
    }
    out.push_str(&m.content);
    if !m.content.ends_with('\n') {
        out.push('\n');
    }
    if let Some((_, close)) = &fence {
        let _ = writeln!(out, "{close}");
    }
    out.push('\n');
}

fn longest_backtick_run(value: &str) -> usize {
    value.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

fn sanitize_filename_component(value: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut sep = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
            sep = false;
        } else if !sep {
            out.push('_');
            sep = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn one_line(value: &str) -> String {
    value.lines().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;
