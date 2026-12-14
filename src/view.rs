use std::fmt::Write as _;
use std::io::{IsTerminal, stdout};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anstyle::{AnsiColor, Color as Ansi, Style};
use chrono::DateTime;
use unicode_width::UnicodeWidthStr;

use crate::mcp::{McpDetail, McpProbe, McpRegistration, McpServerCapabilities};
use crate::memory::{MemoryDetail, MemoryFile};
use crate::process::{AgentKind, LiveAgent};
use crate::session::{
    AgentSession, DetailScope, MetricError, ModelUsageSummary, ResponseMetrics, SessionDetail,
    SessionMessage, SessionMessageKind, TokenUsage, ToolMetrics,
};
use crate::skill::{AgentSkill, SkillDetail};

pub const TOOL_TOKEN_ACCOUNTING_NOTE: &str =
    "Token accounting: provider response totals only; no per-call token value is persisted.";

pub struct DoctorReport<'a> {
    pub config_path: &'a Path,
    pub config_exists: bool,
    pub installed: &'a [(AgentKind, bool)],
    pub live_count: usize,
    pub sessions_by_provider: &'a [(&'a str, usize)],
    pub session_warnings: &'a [String],
    pub skill_count: usize,
    pub mcp_counts: (usize, usize, usize),
    pub memory_count: usize,
}

#[must_use]
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn ansi_enabled() -> bool {
    stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
}

fn paint(text: &str, color: AnsiColor, bold: bool, enabled: bool) -> String {
    if !enabled {
        return text.to_owned();
    }
    let mut style = Style::new().fg_color(Some(Ansi::Ansi(color)));
    if bold {
        style = style.bold();
    }
    format!("{style}{text}{style:#}")
}

fn paint_dim(text: &str, enabled: bool) -> String {
    if !enabled {
        return text.to_owned();
    }
    let style = Style::new().dimmed();
    format!("{style}{text}{style:#}")
}

fn paint_provider(provider: &str, color: bool) -> String {
    let tagged = format!("[{provider}]");
    match provider {
        "claude" => paint(&tagged, AnsiColor::Magenta, false, color),
        "codex" => paint(&tagged, AnsiColor::Yellow, false, color),
        "agy" => paint(&tagged, AnsiColor::Cyan, false, color),
        _ => tagged,
    }
}

fn paint_scope(scope: &str, primary: bool, color: bool) -> String {
    let c = if primary {
        AnsiColor::Cyan
    } else {
        AnsiColor::Green
    };
    paint(&format!("[{scope}]"), c, false, color)
}

#[must_use]
pub fn render_process_table(agents: &[LiveAgent], verbose: bool) -> String {
    if agents.is_empty() {
        return "No running developer-agent processes found.\n".to_owned();
    }
    let mut headers = vec!["KIND", "PID", "CWD", "RUNTIME", "STATUS"];
    if verbose {
        headers.push("COMMAND");
    }
    let rows: Vec<Vec<String>> = agents
        .iter()
        .map(|a| {
            let mut r = vec![
                a.kind.slug().to_owned(),
                a.process.pid.to_string(),
                a.process
                    .cwd
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |c| c.display().to_string()),
                format_duration(a.process.run_time),
                a.process.status.clone(),
            ];
            if verbose {
                r.push(a.process.command.join(" "));
            }
            r
        })
        .collect();
    strip_terminal_controls(&render_table(&headers, &rows))
}

#[must_use]
pub fn render_session_table(sessions: &[AgentSession]) -> String {
    if sessions.is_empty() {
        return "No saved developer-agent sessions found.\n".to_owned();
    }
    let now = now_unix_secs();
    let headers = ["TARGET", "AGENT", "PROJECT", "TITLE / SUMMARY", "UPDATED"];
    let rows: Vec<Vec<String>> = sessions
        .iter()
        .map(|s| {
            vec![
                s.short_target(),
                s.kind.to_string(),
                s.project
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), project_label),
                s.display_title(),
                format!("{} ago", format_age(s.updated_at, now)),
            ]
        })
        .collect();
    render_table(&headers, &rows)
}

#[must_use]
pub fn render_skill_table(skills: &[AgentSkill]) -> String {
    if skills.is_empty() {
        return "No skills discovered.\n".to_owned();
    }
    let color = ansi_enabled();
    let headers = [
        "NAME",
        "PROVIDER",
        "TYPE",
        "LOCATION",
        "SCOPE",
        "TRIGGERS",
        "DESCRIPTION",
    ];
    let rows: Vec<Vec<String>> = skills
        .iter()
        .map(|s| {
            let triggers = if s.triggers.is_empty() {
                "-".to_owned()
            } else {
                s.triggers.join(", ")
            };
            let desc = s
                .description
                .as_deref()
                .and_then(|d| d.split('\n').next())
                .unwrap_or("-")
                .to_owned();
            let kind = if s.is_symlink {
                paint("[symlink]", AnsiColor::Yellow, false, color)
            } else {
                "[file]".to_owned()
            };
            vec![
                paint(&s.name, AnsiColor::Cyan, true, color),
                paint_provider(&s.provider, color),
                kind,
                s.location.clone(),
                paint_scope(&s.scope, s.scope == "global", color),
                triggers,
                desc,
            ]
        })
        .collect();
    render_table(&headers, &rows)
}

#[must_use]
pub fn render_skill_detail(detail: &SkillDetail) -> String {
    let color = ansi_enabled();
    let s = &detail.skill;
    let valid = if s.valid {
        paint("✓ true", AnsiColor::Green, false, color)
    } else {
        paint("✗ false", AnsiColor::Red, false, color)
    };
    let mut fields = vec![
        ("Provider:", s.provider.clone()),
        ("Scope:", s.scope.clone()),
        ("Path:", paint_dim(&s.path.display().to_string(), color)),
        ("Valid:", valid),
    ];
    if !s.triggers.is_empty() {
        fields.push(("Triggers:", s.triggers.join(", ")));
    }
    if let Some(desc) = &s.description {
        fields.push(("Description:", desc.clone()));
    }
    let mut out = render_box("Skill Inspector:", &s.name, &fields, false, color);
    let _ = writeln!(
        out,
        "\n{}\n{}",
        paint_dim("--- Content Preview ---", color),
        detail.content
    );
    out
}

#[must_use]
pub fn render_memory_table(files: &[MemoryFile]) -> String {
    if files.is_empty() {
        return "No memory files discovered.\n".to_owned();
    }
    let color = ansi_enabled();
    let headers = ["NAME", "PROVIDER", "SCOPE", "SIZE", "LOCATION", "PATH"];
    let rows: Vec<Vec<String>> = files
        .iter()
        .map(|f| {
            vec![
                paint(&f.name, AnsiColor::Cyan, true, color),
                paint_provider(&f.provider, color),
                paint_scope(&f.scope, f.scope == "user", color),
                format_bytes(f.size_bytes),
                f.location.clone(),
                f.path.display().to_string(),
            ]
        })
        .collect();
    render_table(&headers, &rows)
}

#[must_use]
pub fn render_memory_detail(detail: &MemoryDetail) -> String {
    let color = ansi_enabled();
    let f = &detail.file;
    let fields = [
        ("Provider:", f.provider.clone()),
        ("Scope:", f.scope.clone()),
        ("Size:", format_bytes(f.size_bytes)),
        ("Path:", paint_dim(&f.path.display().to_string(), color)),
    ];
    let mut out = render_box("Memory File:", &f.name, &fields, true, color);
    out.push_str(&detail.content);
    if !detail.content.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn render_box(
    title: &str,
    name: &str,
    fields: &[(&str, String)],
    mid_close: bool,
    color: bool,
) -> String {
    const RULE: &str = "─────────────────────────────────────────────────────────────";
    let mut out = format!(
        "╭{RULE}\n│ {} {name}\n├{RULE}\n",
        paint(title, AnsiColor::Cyan, true, color)
    );
    for (label, value) in fields {
        let pad = 13usize.saturating_sub(label.len());
        let _ = writeln!(
            out,
            "│ {}{:pad$}{value}",
            paint(label, AnsiColor::Magenta, true, color),
            ""
        );
    }
    let _ = writeln!(out, "{}{RULE}", if mid_close { "├" } else { "╰" });
    out
}

#[must_use]
pub fn format_message_header(msg: &SessionMessage, include_metrics: bool) -> String {
    let ts = msg.timestamp.as_deref().unwrap_or("-");
    let mut header = format!("[{ts}] {}", msg.kind.label());
    if let Some(model) = msg
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        let _ = write!(header, " · {model}");
    }
    if include_metrics {
        if let Some(resp) = msg.metrics.response.as_ref() {
            for metric in format_response_header_metrics(resp) {
                let _ = write!(header, " · {metric}");
            }
        }
        if let Some(tool) = msg.metrics.tool.as_ref()
            && let Some(sum) = format_tool_summary(tool)
        {
            let _ = write!(header, " · {sum}");
        }
    }
    header
}

#[must_use]
pub fn render_session_detail_text(detail: &SessionDetail, scope: DetailScope) -> String {
    let mut out = String::new();
    let s = &detail.session;
    let now = now_unix_secs();
    for (k, v) in [
        ("Target:", s.target()),
        ("Agent:", s.kind.to_string()),
        (
            "Title:",
            s.title.as_deref().unwrap_or("(untitled)").to_owned(),
        ),
        (
            "Project:",
            s.project
                .as_deref()
                .map_or_else(|| "-".to_owned(), |p| p.display().to_string()),
        ),
        (
            "Started:",
            s.started_at.as_deref().unwrap_or("-").to_owned(),
        ),
        (
            "Updated:",
            format!(
                "{} ({} ago)",
                format_unix_timestamp(s.updated_at),
                format_age(s.updated_at, now)
            ),
        ),
        (
            "Tokens:",
            s.tokens.map_or_else(|| "-".to_owned(), format_count),
        ),
        ("Cost:", format_cost(s.cost_usd)),
        ("Log:", s.path.display().to_string()),
    ] {
        if k == "Title:" && s.is_subagent {
            let _ = writeln!(
                out,
                "SubAgent: true (parent: {})",
                s.parent_session_id.as_deref().unwrap_or("-")
            );
        }
        let _ = writeln!(out, "{k:<10}{v}");
    }
    for summary in &detail.model_usage() {
        let _ = writeln!(out, "Model:    {}", format_model_usage_summary(summary));
    }
    let _ = writeln!(out, "\n--- Conversation ({}) ---\n", scope.label());
    for msg in detail.messages_in(scope) {
        let _ = writeln!(out, "{}", format_message_header(msg, false));
        if let Some(resp) = msg.metrics.response.as_ref() {
            if let Some(tokens) = format_token_breakdown(resp.tokens) {
                let _ = writeln!(out, "  Tokens: {tokens}");
            }
            if let Some(summary) = format_response_summary(resp) {
                let _ = writeln!(out, "  Response: {summary}");
            }
        }
        if matches!(
            msg.kind,
            SessionMessageKind::Skill | SessionMessageKind::ToolCall
        ) && let Some(tool) = msg.metrics.tool.as_ref()
            && let Some(summary) = format_tool_summary(tool)
        {
            let _ = writeln!(out, "  Tool: {summary}");
        }
        let _ = writeln!(out, "{}\n", msg.content);
    }
    strip_terminal_controls(&out)
}

#[must_use]
pub fn render_mcp_table(registrations: &[&McpRegistration]) -> String {
    if registrations.is_empty() {
        return "No MCP registrations found.\n".to_owned();
    }
    let headers = [
        "SELECTOR",
        "STATE",
        "TRANSPORT",
        "TARGET",
        "TOOLS",
        "SOURCE",
    ];
    let rows: Vec<Vec<String>> = registrations
        .iter()
        .map(|r| {
            let target = r.command.as_deref().or(r.url.as_deref()).unwrap_or("-");
            let tools = if r.tool_policy.include.is_empty() {
                "runtime unknown".to_owned()
            } else {
                format!("configured: {}", r.tool_policy.include.len())
            };
            vec![
                r.selector.clone(),
                mcp_state(r).to_owned(),
                r.transport.as_str().to_owned(),
                target.to_owned(),
                tools,
                r.source.display().to_string(),
            ]
        })
        .collect();
    strip_terminal_controls(&render_table(&headers, &rows))
}

#[must_use]
pub fn render_mcp_detail(detail: &McpDetail) -> String {
    render_mcp_registration_detail(&detail.registration, detail.probe.as_ref())
}

#[must_use]
pub fn render_mcp_registration_detail(r: &McpRegistration, probe: Option<&McpProbe>) -> String {
    let mut out = format!("MCP {}\nStatic registration metadata\n", r.selector);
    for (k, v) in [
        ("Provider:", r.provider.clone()),
        ("Scope:", r.scope.clone()),
        ("Source:", r.source.display().to_string()),
        ("Format:", format!("{:?}", r.source_format)),
        ("State:", mcp_state(r).to_owned()),
        ("Transport:", r.transport.as_str().to_owned()),
    ] {
        let _ = writeln!(out, "  {k:<11}{v}");
    }
    for (k, opt) in [
        ("Display:", r.display_name.as_deref()),
        ("Description:", r.description.as_deref()),
        ("Command:", r.command.as_deref()),
        ("URL:", r.url.as_deref()),
    ] {
        if let Some(v) = opt {
            let _ = writeln!(out, "  {k:<11}{v}");
        }
    }
    if !r.args.is_empty() {
        let _ = writeln!(out, "  Args:      {}", r.args.join(" "));
    }
    if let Some(cwd) = &r.cwd {
        let _ = writeln!(out, "  CWD:       {}", cwd.display());
    }
    if !r.authentication.is_empty() {
        let auth = r
            .authentication
            .iter()
            .map(|a| {
                a.reference
                    .as_ref()
                    .map_or_else(|| a.kind.clone(), |rf| format!("{} ({rf})", a.kind))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "  Authentication: {auth}");
    }
    for (lbl, b) in [("Environment", &r.environment), ("Headers", &r.headers)] {
        if !b.is_empty() {
            let vals = b
                .iter()
                .map(|x| format!("{} ({:?})", x.name, x.source))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "  {lbl}: {vals}");
        }
    }
    let timeouts: Vec<String> = [
        ("startup", r.timeouts.startup_ms),
        ("catalog", r.timeouts.catalog_ms),
        ("tool", r.timeouts.tool_ms),
    ]
    .into_iter()
    .filter_map(|(n, v)| v.map(|ms| format!("{n}={ms}ms")))
    .collect();
    if !timeouts.is_empty() {
        let _ = writeln!(out, "  Timeouts:  {}", timeouts.join(", "));
    }
    for (lbl, list) in [
        ("Configured tools:", &r.tool_policy.include),
        ("Excluded tools:  ", &r.tool_policy.exclude),
        ("Unnormalized keys:", &r.extra_fields),
    ] {
        if !list.is_empty() {
            let _ = writeln!(out, "  {lbl} {}", list.join(", "));
        }
    }
    for w in &r.warnings {
        let _ = writeln!(out, "  Warning: {w}");
    }
    match probe {
        None => {
            let _ = writeln!(out, "Runtime metadata: not probed");
        }
        Some(p) => write_mcp_probe(&mut out, p),
    }
    strip_terminal_controls(&out)
}

fn write_mcp_probe(out: &mut String, p: &McpProbe) {
    let _ = writeln!(out, "Runtime metadata: {} ({}ms)", p.status, p.duration_ms);
    if let Some(proto) = &p.protocol_version {
        let _ = writeln!(out, "  Protocol: {proto}");
    }
    if let Some(srv) = &p.server {
        let id = srv.title.as_deref().unwrap_or(&srv.name);
        let _ = writeln!(out, "  Server:   {id} {}", srv.version);
        if let Some(d) = &srv.description {
            let _ = writeln!(out, "  Description: {d}");
        }
        if let Some(w) = &srv.website_url {
            let _ = writeln!(out, "  Website: {w}");
        }
    }
    if let Some(c) = &p.capabilities {
        write_mcp_capabilities(out, c);
    }
    if let Some(ins) = &p.instructions {
        let _ = writeln!(out, "  Instructions: {ins}");
    }
    if !p.tools.is_empty() {
        let _ = writeln!(out, "Runtime tools: {}", p.tools.len());
        for t in &p.tools {
            let st = if t.enabled_by_registration {
                "enabled"
            } else {
                "filtered"
            };
            let _ = writeln!(out, "  - {} [{st}]", t.name);
            if let Some(d) = &t.description {
                let _ = writeln!(out, "    {d}");
            }
        }
    }
    if !p.prompts.is_empty() {
        let _ = writeln!(out, "Runtime prompts: {}", p.prompts.len());
        for pr in &p.prompts {
            let _ = writeln!(out, "  - {}", pr.name);
            if let Some(d) = &pr.description {
                let _ = writeln!(out, "    {d}");
            }
        }
    }
    if !p.resources.is_empty() {
        let _ = writeln!(out, "Runtime resources: {}", p.resources.len());
        for r in &p.resources {
            let _ = writeln!(out, "  - {} ({})", r.name, r.uri);
        }
    }
    if !p.resource_templates.is_empty() {
        let _ = writeln!(
            out,
            "Runtime resource templates: {}",
            p.resource_templates.len()
        );
        for t in &p.resource_templates {
            let _ = writeln!(out, "  - {} ({})", t.name, t.uri_template);
        }
    }
    for w in &p.warnings {
        let _ = writeln!(out, "  Warning: {w}");
    }
    if let Some(e) = &p.error {
        let _ = writeln!(out, "  Error: {e}");
    }
}

fn write_mcp_capabilities(out: &mut String, caps: &McpServerCapabilities) {
    let mut names = Vec::new();
    for (cond, label) in [
        (caps.tools.is_some(), "tools"),
        (caps.prompts.is_some(), "prompts"),
        (caps.resources.is_some(), "resources"),
        (caps.logging, "logging"),
        (caps.completions, "completions"),
        (caps.experimental, "experimental"),
    ] {
        if cond {
            names.push(label);
        }
    }
    let _ = writeln!(
        out,
        "  Capabilities: {}",
        if names.is_empty() {
            "none advertised".to_owned()
        } else {
            names.join(", ")
        }
    );
    if !caps.extensions.is_empty() {
        let _ = writeln!(out, "  Extensions: {}", caps.extensions.join(", "));
    }
}

const fn mcp_state(r: &McpRegistration) -> &'static str {
    if !r.valid {
        "invalid"
    } else if r.enabled {
        "enabled"
    } else {
        "disabled"
    }
}

#[must_use]
pub fn strip_terminal_controls(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\t' || !c.is_control() {
                c
            } else {
                '\u{fffd}'
            }
        })
        .collect()
}

/// Visual column width excluding ANSI CSI (`\x1b[...m`) escape sequences.
#[must_use]
pub fn visible_width(value: &str) -> usize {
    if !value.as_bytes().contains(&0x1b) {
        return UnicodeWidthStr::width(value);
    }
    let (mut stripped, mut bytes) = (String::with_capacity(value.len()), value.as_bytes());
    while let Some(esc) = bytes.iter().position(|b| *b == 0x1b) {
        stripped.push_str(std::str::from_utf8(&bytes[..esc]).unwrap_or_default());
        bytes = &bytes[esc + 1..];
        if bytes.first() == Some(&b'[') {
            bytes = &bytes[1..];
            if let Some(end) = bytes.iter().position(|b| *b == b'm') {
                bytes = &bytes[end + 1..];
            } else {
                break;
            }
        }
    }
    stripped.push_str(std::str::from_utf8(bytes).unwrap_or_default());
    UnicodeWidthStr::width(stripped.as_str())
}

fn render_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| visible_width(h)).collect();
    for row in rows {
        for (i, v) in row.iter().enumerate() {
            widths[i] = widths[i].max(visible_width(v));
        }
    }
    let mut out = String::new();
    let write_row = |out: &mut String, cols: &[&str]| {
        for (i, col) in cols.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            out.push_str(col);
            let _ = write!(
                out,
                "{:width$}",
                "",
                width = widths[i].saturating_sub(visible_width(col))
            );
        }
        out.push('\n');
    };
    write_row(&mut out, headers);
    for row in rows {
        let refs: Vec<&str> = row.iter().map(String::as_str).collect();
        write_row(&mut out, &refs);
    }
    out
}

#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{}.{} KiB", bytes / KIB, (bytes % KIB) * 10 / KIB)
    } else {
        format!("{}.{} MiB", bytes / MIB, (bytes % MIB) * 10 / MIB)
    }
}

#[must_use]
pub fn project_label(path: &Path) -> String {
    path.file_name().filter(|n| !n.is_empty()).map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[must_use]
pub fn format_age(updated_at: u64, now: u64) -> String {
    format_duration(now.saturating_sub(updated_at))
}

#[must_use]
pub fn format_unix_timestamp(timestamp: u64) -> String {
    i64::try_from(timestamp)
        .ok()
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
        .map_or_else(|| timestamp.to_string(), |v| v.to_rfc3339())
}

#[must_use]
pub fn format_cost(cost: Option<f64>) -> String {
    cost.map_or_else(|| "n/a".to_owned(), |c| format!("${c:.4}"))
}

#[must_use]
pub fn format_duration(seconds: u64) -> String {
    let (d, h, m, s) = (
        seconds / 86_400,
        seconds % 86_400 / 3_600,
        seconds % 3_600 / 60,
        seconds % 60,
    );
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

#[must_use]
pub fn format_duration_millis(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        return format!("{milliseconds}ms");
    }
    let tenths = milliseconds.saturating_add(50) / 100;
    let (ts, frac) = (tenths / 10, tenths % 10);
    let (h, m, s) = (ts / 3_600, ts % 3_600 / 60, ts % 60);
    if h > 0 {
        format!("{h}h {m:02}m {s:02}.{frac}s")
    } else if m > 0 {
        format!("{m}m {s:02}.{frac}s")
    } else {
        format!("{s}.{frac}s")
    }
}

#[must_use]
pub fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[must_use]
pub fn format_token_breakdown(usage: TokenUsage) -> Option<String> {
    let mut parts = Vec::new();
    for (lbl, val) in [
        ("input", usage.input),
        ("output", usage.output),
        ("cache read", usage.cache_read),
    ] {
        if let Some(v) = val {
            parts.push(format!("{lbl} {}", format_count(v)));
        }
    }
    if let Some(cw) = usage.cache_write {
        let detail: Vec<_> = [("5m", usage.cache_write_5m), ("1h", usage.cache_write_1h)]
            .into_iter()
            .filter_map(|(l, v)| v.map(|n| format!("{l} {}", format_count(n))))
            .collect();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(" ({})", detail.join(" · "))
        };
        parts.push(format!("cache write {}{suffix}", format_count(cw)));
    }
    for (lbl, val) in [("reasoning", usage.reasoning), ("tool", usage.tool)] {
        if let Some(v) = val {
            parts.push(format!("{lbl} {}", format_count(v)));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[must_use]
pub fn format_response_header_metrics(r: &ResponseMetrics) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(ms) = r.duration_ms {
        parts.push(format_duration_millis(ms));
    }
    if let Some(t) = r.tokens.total {
        parts.push(format!("{} tokens", format_count(t)));
    }
    if let Some(c) = r.cost_usd {
        parts.push(format!("${c:.4}"));
    }
    parts
}

#[must_use]
pub fn format_response_summary(r: &ResponseMetrics) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(s) = response_status(r) {
        parts.push(format!("status {s}"));
    }
    if let Some(fr) = r.finish_reason.as_deref() {
        parts.push(format!("stop reason {fr}"));
    }
    if let Some(ttft) = r.time_to_first_token_ms {
        parts.push(format!("TTFT {}", format_duration_millis(ttft)));
    }
    if let Some(retries) = r.retry_count {
        parts.push(format!("retries {}", format_count(retries)));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[must_use]
pub fn format_tool_summary(t: &ToolMetrics) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(s) = t.status.as_deref() {
        parts.push(s.to_owned());
    }
    if let Some(ms) = t.duration_ms {
        parts.push(format_duration_millis(ms));
    }
    if let Some(ec) = t.exit_code {
        parts.push(format!("exit {ec}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[must_use]
pub fn format_metric_error(e: &MetricError) -> String {
    e.code
        .as_deref()
        .map_or_else(|| e.message.clone(), |c| format!("{c} · {}", e.message))
}

#[must_use]
pub fn format_model_usage_summary(s: &ModelUsageSummary) -> String {
    let mut parts = vec![
        s.model.clone(),
        format!("{} responses", format_count(s.responses)),
    ];
    if let Some(ms) = s.duration_ms {
        parts.push(format!("duration {}", format_duration_millis(ms)));
    }
    if let Some(ttft) = s.average_time_to_first_token_ms {
        parts.push(format!("avg TTFT {}", format_duration_millis(ttft)));
    }
    if let Some(t) = s.tokens.total {
        parts.push(format!("{} tokens", format_count(t)));
    }
    if let Some(c) = s.cost_usd {
        parts.push(format!("${c:.4}"));
    }
    if let Some(r) = s.retry_count {
        parts.push(format!("{} retries", format_count(r)));
    }
    if s.errors > 0 {
        parts.push(format!("{} errors", format_count(s.errors)));
    }
    parts.join(" · ")
}

fn response_status(r: &ResponseMetrics) -> Option<&'static str> {
    if r.error.is_some() {
        return Some("error");
    }
    match r.finish_reason.as_deref()?.to_ascii_lowercase().as_str() {
        "task_complete" | "complete" | "completed" | "stop" | "end_turn" | "success" => {
            Some("completed")
        }
        "tool_use" | "tool_calls" | "tool-calls" | "function_call" => Some("tool use"),
        "max_tokens" | "length" | "length_limit" => Some("length limit"),
        "turn_aborted" | "aborted" | "interrupt" | "interrupted" | "user_interrupt" => {
            Some("interrupted")
        }
        "error" | "failed" | "failure" => Some("error"),
        "cancelled" | "canceled" => Some("cancelled"),
        _ => None,
    }
}

#[must_use]
pub fn render_doctor_report(r: &DoctorReport<'_>) -> String {
    let mut out = String::from("mena doctor — local environment check\n\n");
    let _ = writeln!(
        out,
        "Config:   {} ({})",
        r.config_path.display(),
        if r.config_exists {
            "present"
        } else {
            "default (run `mena config init`)"
        }
    );
    let ready: Vec<&str> = r
        .installed
        .iter()
        .filter(|(_, ok)| *ok)
        .map(|(k, _)| k.slug())
        .collect();
    let missing: Vec<&str> = r
        .installed
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(k, _)| k.slug())
        .collect();
    let _ = writeln!(
        out,
        "Agents:   {} ready ({})",
        ready.len(),
        if ready.is_empty() {
            "none".to_owned()
        } else {
            ready.join(", ")
        }
    );
    if !missing.is_empty() {
        let _ = writeln!(out, "Missing:  {}", missing.join(", "));
    }
    let _ = writeln!(out, "Live:     {} running process(es)", r.live_count);
    let total_sessions: usize = r.sessions_by_provider.iter().map(|(_, c)| *c).sum();
    let breakdown: Vec<_> = r
        .sessions_by_provider
        .iter()
        .filter(|(_, c)| *c > 0)
        .map(|(p, c)| format!("{p}={c}"))
        .collect();
    let _ = writeln!(
        out,
        "Sessions: {total_sessions} ({})",
        if breakdown.is_empty() {
            "none".to_owned()
        } else {
            breakdown.join(", ")
        }
    );
    let _ = writeln!(out, "Skills:   {}", r.skill_count);
    let (en, dis, inv) = r.mcp_counts;
    let _ = writeln!(
        out,
        "MCP:      {} total (enabled {en}, disabled {dis}, invalid {inv})",
        en + dis + inv
    );
    let _ = writeln!(out, "Memories: {}", r.memory_count);
    if !r.session_warnings.is_empty() {
        let _ = writeln!(out, "\nWarnings ({}):", r.session_warnings.len());
        for w in r.session_warnings {
            let _ = writeln!(out, "  - {w}");
        }
    }
    out
}

#[cfg(test)]
mod tests;
