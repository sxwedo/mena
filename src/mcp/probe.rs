use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use http::{HeaderName, HeaderValue};
use rmcp::model::{
    ClientCapabilities, ClientInfo, Implementation, MetaObject, PaginatedRequestParams,
    ServerPeerInfo, Tool,
};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{Peer, RoleClient, ServiceExt};

use super::adapter::{McpConnection, bounded_text, env_ref_tuples, redact_url};
use super::{
    McpListCapability, McpProbe, McpProbeStatus, McpPromptArgument, McpRegistration,
    McpResourceCapability, McpRuntimePrompt, McpRuntimeResource, McpRuntimeResourceTemplate,
    McpRuntimeTool, McpServerCapabilities, McpServerIdentity, McpToolAnnotations,
};

const MAX_CATALOG_ITEMS: usize = 10_000;
const MAX_PAGES: usize = 1_000;
const MAX_SCHEMA_BYTES: usize = 1_024 * 1_024;
const MAX_ERROR_CHARS: usize = 4_096;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const SAFE_BASE_ENV: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USER",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

pub(super) fn run(conn: &McpConnection, reg: &McpRegistration, timeout: Duration) -> McpProbe {
    let started = Instant::now();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return failed(started, format!("could not start MCP probe runtime: {e}")),
    };
    match rt.block_on(async { tokio::time::timeout(timeout, run_async(conn, reg, started)).await })
    {
        Ok(Ok(probe)) => probe,
        Ok(Err(e)) => failed(started, sanitize_error(&e.to_string(), conn, reg)),
        Err(_) => {
            rt.block_on(tokio::task::yield_now());
            failed(
                started,
                format!("live MCP probe exceeded the {}s timeout", timeout.as_secs()),
            )
        }
    }
}

async fn run_async(
    conn: &McpConnection,
    reg: &McpRegistration,
    started: Instant,
) -> Result<McpProbe> {
    let info = ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("mena", env!("CARGO_PKG_VERSION"))
            .with_title("Mena MCP metadata probe")
            .with_description("Read-only MCP capability and catalog discovery"),
    );
    match conn {
        McpConnection::Stdio {
            command,
            args,
            environment,
            environment_sources,
            environment_templates,
            variables,
            unresolved_values,
            cwd,
        } => {
            reject_dynamic(unresolved_values)?;
            let resolved = resolve_exec(
                &resolve_val(command, variables, "command")?,
                cwd.as_deref(),
                variables,
            )?;
            let mut proc = tokio::process::Command::new(&resolved);
            proc.args(
                args.iter()
                    .map(|a| resolve_val(a, variables, "argument"))
                    .collect::<Result<Vec<_>>>()?,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();
            for name in SAFE_BASE_ENV {
                if let Some(v) = std::env::var_os(name) {
                    proc.env(name, v);
                }
            }
            proc.envs(environment);
            for (k, s) in environment_sources {
                proc.env(
                    k,
                    std::env::var_os(s).with_context(|| {
                        format!("required environment variable `{s}` for `{k}` is not set")
                    })?,
                );
            }
            for (k, (tpl, _)) in environment_templates {
                proc.env(k, resolve_val(tpl, variables, k)?);
            }
            if let Some(dir) = cwd {
                proc.current_dir(resolve_val(&dir.to_string_lossy(), variables, "cwd")?);
            }
            let (transport, _) = TokioChildProcess::builder(proc)
                .stderr(Stdio::null())
                .spawn()
                .with_context(|| format!("failed to start configured MCP command `{resolved}`"))?;
            serve_and_collect(info, transport, reg, started).await
        }
        McpConnection::Http {
            url,
            headers,
            environment_headers,
            environment_templates,
            variables,
            bearer_token_environment,
            unresolved_values,
        } => {
            reject_dynamic(unresolved_values)?;
            let mut hdrs = HashMap::new();
            for (k, v) in headers {
                hdrs.insert(hdr_name(k)?, hdr_val(k, v)?);
            }
            for (k, env) in environment_headers {
                let v = std::env::var(env).with_context(|| format!("required environment variable `{env}` for header `{k}` is not set or is not Unicode"))?;
                hdrs.insert(hdr_name(k)?, hdr_val(k, &v)?);
            }
            for (k, (tpl, _)) in environment_templates {
                hdrs.insert(hdr_name(k)?, hdr_val(k, &resolve_val(tpl, variables, k)?)?);
            }
            let mut cfg =
                StreamableHttpClientTransportConfig::with_uri(resolve_val(url, variables, "url")?)
                    .custom_headers(hdrs);
            if let Some(env) = bearer_token_environment {
                let tok = std::env::var(env).with_context(|| format!("required bearer-token environment variable `{env}` is not set or is not Unicode"))?;
                cfg = cfg.auth_header(tok);
            }
            serve_and_collect(
                info,
                StreamableHttpClientTransport::from_config(cfg),
                reg,
                started,
            )
            .await
        }
        McpConnection::Unsupported { reason } => bail!("{reason}"),
    }
}

async fn serve_and_collect<T, E, A>(
    info: ClientInfo,
    transport: T,
    reg: &McpRegistration,
    started: Instant,
) -> Result<McpProbe>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut client = info
        .serve(transport)
        .await
        .context("MCP initialization failed")?;
    let mut probe = collect(client.peer(), reg, started).await?;
    match client.close_with_timeout(SHUTDOWN_TIMEOUT).await {
        Ok(Some(_)) => {}
        Ok(None) => probe
            .warnings
            .push("MCP transport cleanup exceeded 250ms".into()),
        Err(e) => probe
            .warnings
            .push(format!("MCP transport cleanup task failed: {e}")),
    }
    if !probe.warnings.is_empty() {
        probe.status = McpProbeStatus::Partial;
    }
    Ok(probe)
}

fn reject_dynamic(unresolved: &[String]) -> Result<()> {
    if !unresolved.is_empty() {
        bail!(
            "dynamic value commands for {} are never executed; replace them with explicit environment references",
            unresolved.join(", ")
        );
    }
    Ok(())
}

async fn collect(
    peer: &Peer<RoleClient>,
    reg: &McpRegistration,
    started: Instant,
) -> Result<McpProbe> {
    let info = peer
        .peer_info()
        .context("MCP server completed initialization without peer metadata")?;
    let (mut warnings, mut tools, mut prompts, mut resources, mut resource_templates) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());

    macro_rules! fetch_section {
        ($kind:literal, $op:literal, $call:ident, $field:ident, $map:expr) => {
            match paginate($kind, $op, |c| async move {
                let r = peer
                    .$call(Some(PaginatedRequestParams::default().with_cursor(c)))
                    .await?;
                Ok((r.$field, r.next_cursor))
            })
            .await
            {
                Ok(items) => Ok($map(items)),
                Err(e) => {
                    warnings.push(concat!($op, " failed: ").to_owned() + &e.to_string());
                    Err(())
                }
            }
        };
    }

    if info.capabilities.tools.is_some()
        && let Ok(Ok(t)) = fetch_section!("tools", "tools/list", list_tools, tools, |items| {
            normalize_tools(items, reg)
        })
    {
        tools = t;
    }
    if info.capabilities.prompts.is_some()
        && let Ok(p) = fetch_section!(
            "prompts",
            "prompts/list",
            list_prompts,
            prompts,
            normalize_prompts
        )
    {
        prompts = p;
    }
    if info.capabilities.resources.is_some() {
        if let Ok(r) = fetch_section!(
            "resources",
            "resources/list",
            list_resources,
            resources,
            normalize_resources
        ) {
            resources = r;
        }
        if let Ok(t) = fetch_section!(
            "resource templates",
            "resources/templates/list",
            list_resource_templates,
            resource_templates,
            normalize_templates
        ) {
            resource_templates = t;
        }
    }

    tools.sort_by(|a, b| a.name.cmp(&b.name));
    prompts.sort_by(|a, b| a.name.cmp(&b.name));
    resources.sort_by(|a, b| a.uri.cmp(&b.uri));
    resource_templates.sort_by(|a, b| a.uri_template.cmp(&b.uri_template));

    Ok(McpProbe {
        status: if warnings.is_empty() {
            McpProbeStatus::Success
        } else {
            McpProbeStatus::Partial
        },
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        protocol_version: Some(info.protocol_version.as_str().to_owned()),
        server: info.server_info.as_ref().map(|s| McpServerIdentity {
            name: bounded_text(&s.name),
            version: bounded_text(&s.version),
            title: s.title.as_deref().map(bounded_text),
            description: s.description.as_deref().map(bounded_text),
            website_url: s.website_url.as_deref().map(public_uri),
        }),
        capabilities: Some(normalize_capabilities(&info)),
        instructions: info.instructions.as_deref().map(bounded_text),
        tools,
        prompts,
        resources,
        resource_templates,
        warnings,
        error: None,
    })
}

async fn paginate<I, F, Fut>(kind: &str, op: &str, mut fetch: F) -> Result<Vec<I>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = std::result::Result<(Vec<I>, Option<String>), rmcp::ServiceError>>,
{
    let (mut items, mut cursor, mut seen) = (Vec::new(), None, BTreeSet::new());
    for _ in 0..MAX_PAGES {
        let (batch, next) = fetch(cursor).await?;
        if items.len().saturating_add(batch.len()) > MAX_CATALOG_ITEMS {
            bail!("MCP server advertised more than {MAX_CATALOG_ITEMS} {kind}");
        }
        items.extend(batch);
        let Some(next) = next else {
            return Ok(items);
        };
        if !seen.insert(next.clone()) {
            bail!("{op} repeated cursor `{next}`");
        }
        cursor = Some(next);
    }
    bail!("{op} exceeded the {MAX_PAGES} page limit")
}

fn normalize_prompts(items: Vec<rmcp::model::Prompt>) -> Vec<McpRuntimePrompt> {
    items
        .into_iter()
        .map(|p| McpRuntimePrompt {
            name: bounded_text(&p.name),
            title: p.title.as_deref().map(bounded_text),
            description: p.description.as_deref().map(bounded_text),
            arguments: p
                .arguments
                .unwrap_or_default()
                .into_iter()
                .map(|a| McpPromptArgument {
                    name: bounded_text(&a.name),
                    title: a.title.as_deref().map(bounded_text),
                    description: a.description.as_deref().map(bounded_text),
                    required: a.required,
                })
                .collect(),
            meta_fields: meta_fields(p.meta.as_ref()),
        })
        .collect()
}

fn normalize_resources(items: Vec<rmcp::model::Resource>) -> Vec<McpRuntimeResource> {
    items
        .into_iter()
        .map(|r| McpRuntimeResource {
            uri: public_uri(&r.uri),
            name: bounded_text(&r.name),
            title: r.title.as_deref().map(bounded_text),
            description: r.description.as_deref().map(bounded_text),
            mime_type: r.mime_type.as_deref().map(bounded_text),
            size: r.size,
            meta_fields: meta_fields(r.meta.as_ref()),
        })
        .collect()
}

fn normalize_templates(
    items: Vec<rmcp::model::ResourceTemplate>,
) -> Vec<McpRuntimeResourceTemplate> {
    items
        .into_iter()
        .map(|t| McpRuntimeResourceTemplate {
            uri_template: bounded_text(&t.uri_template),
            name: bounded_text(&t.name),
            title: t.title.as_deref().map(bounded_text),
            description: t.description.as_deref().map(bounded_text),
            mime_type: t.mime_type.as_deref().map(bounded_text),
            meta_fields: meta_fields(t.meta.as_ref()),
        })
        .collect()
}

fn normalize_capabilities(info: &ServerPeerInfo) -> McpServerCapabilities {
    let caps = &info.capabilities;
    let mut extensions = caps
        .extensions
        .as_ref()
        .map(|e| e.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    extensions.sort();
    McpServerCapabilities {
        tools: caps.tools.as_ref().map(|c| McpListCapability {
            list_changed: c.list_changed,
        }),
        prompts: caps.prompts.as_ref().map(|c| McpListCapability {
            list_changed: c.list_changed,
        }),
        resources: caps.resources.as_ref().map(|c| McpResourceCapability {
            list_changed: c.list_changed,
            subscribe: c.subscribe,
        }),
        logging: caps.logging.is_some(),
        completions: caps.completions.is_some(),
        experimental: caps.experimental.is_some(),
        extensions,
    }
}

fn normalize_tools(items: Vec<Tool>, reg: &McpRegistration) -> Result<Vec<McpRuntimeTool>> {
    items
        .into_iter()
        .map(|t| {
            let n = t.name.as_ref();
            let enabled = (reg.tool_policy.include.is_empty()
                || reg.tool_policy.include.iter().any(|i| i == n))
                && !reg.tool_policy.exclude.iter().any(|e| e == n);
            Ok(McpRuntimeTool {
                name: bounded_text(n),
                title: t.title.as_deref().map(bounded_text),
                description: t.description.as_deref().map(bounded_text),
                input_schema: bounded_json(serde_json::to_value(t.input_schema.as_ref())?),
                output_schema: t
                    .output_schema
                    .as_deref()
                    .map(serde_json::to_value)
                    .transpose()?
                    .map(bounded_json),
                annotations: t.annotations.map(|a| McpToolAnnotations {
                    title: a.title.map(|s| bounded_text(&s)),
                    read_only: a.read_only_hint,
                    destructive: a.destructive_hint,
                    idempotent: a.idempotent_hint,
                    open_world: a.open_world_hint,
                }),
                enabled_by_registration: enabled,
                approval: reg
                    .tool_policy
                    .approval_overrides
                    .get(n)
                    .cloned()
                    .or_else(|| reg.tool_policy.default_approval.clone()),
                meta_fields: meta_fields(t.meta.as_ref()),
            })
        })
        .collect()
}

fn meta_fields(meta: Option<&MetaObject>) -> Vec<String> {
    let mut fields = meta
        .map(|m| m.0.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    fields.sort();
    fields
}

fn bounded_json(value: serde_json::Value) -> serde_json::Value {
    let bytes = serde_json::to_vec(&value).map_or(usize::MAX, |b| b.len());
    if bytes <= MAX_SCHEMA_BYTES {
        value
    } else {
        serde_json::json!({ "truncated": true, "original_bytes": bytes, "limit_bytes": MAX_SCHEMA_BYTES })
    }
}

fn public_uri(value: &str) -> String {
    match url::Url::parse(value) {
        Ok(p) if matches!(p.scheme(), "http" | "https") => redact_url(value),
        _ => bounded_text(value),
    }
}

fn hdr_name(name: &str) -> Result<HeaderName> {
    HeaderName::from_bytes(name.as_bytes())
        .with_context(|| format!("configured MCP header name `{name}` is invalid"))
}

fn hdr_val(name: &str, value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value)
        .with_context(|| format!("configured value for MCP header `{name}` is invalid"))
}

fn resolve_val(value: &str, vars: &BTreeMap<String, String>, target: &str) -> Result<String> {
    let mut out = value.to_owned();
    for (expr, env, def) in env_ref_tuples(value) {
        let rep = vars.get(&env).cloned().or_else(|| std::env::var(&env).ok()).or(def)
            .with_context(|| format!("required environment variable `{env}` for MCP {target} is not set or is not Unicode"))?;
        out = out.replace(&expr, &rep);
    }
    Ok(out)
}

fn resolve_exec(cmd: &str, cwd: Option<&Path>, vars: &BTreeMap<String, String>) -> Result<String> {
    let p = Path::new(cmd);
    if p.is_absolute() || p.components().count() == 1 {
        return Ok(cmd.to_owned());
    }
    let base = match cwd {
        Some(d) => std::path::PathBuf::from(resolve_val(&d.to_string_lossy(), vars, "cwd")?),
        None => std::env::current_dir()?,
    };
    Ok(base.join(p).display().to_string())
}

fn failed(started: Instant, error: String) -> McpProbe {
    McpProbe {
        status: McpProbeStatus::Failed,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        error: Some(error),
        ..Default::default()
    }
}

fn sanitize_error(error: &str, conn: &McpConnection, reg: &McpRegistration) -> String {
    let mut out = error.to_owned();
    let hide = |s: &mut String, sec: &str| {
        if !sec.is_empty() {
            *s = s.replace(sec, "<redacted>");
        }
    };
    let sub =
        |s: &mut String, raw: &str, vars: &BTreeMap<String, String>, pub_s: &str, kind: &str| {
            if let Ok(r) = resolve_val(raw, vars, kind) {
                *s = s.replace(&r, pub_s);
            }
            *s = s.replace(raw, pub_s);
        };
    match conn {
        McpConnection::Stdio {
            command,
            args,
            environment,
            environment_sources,
            environment_templates,
            variables,
            cwd,
            ..
        } => {
            for v in environment.values() {
                hide(&mut out, v);
            }
            for src in environment_sources.values() {
                if let Ok(v) = std::env::var(src) {
                    hide(&mut out, &v);
                }
            }
            for (tpl, _) in environment_templates.values() {
                if let Ok(v) = resolve_val(tpl, variables, "environment") {
                    hide(&mut out, &v);
                }
            }
            if let Some(p) = &reg.command {
                sub(&mut out, command, variables, p, "command");
            }
            for (r, p) in args.iter().zip(&reg.args) {
                sub(&mut out, r, variables, p, "argument");
            }
            if let (Some(r), Some(p)) = (cwd, &reg.cwd) {
                sub(
                    &mut out,
                    &r.to_string_lossy(),
                    variables,
                    &p.to_string_lossy(),
                    "cwd",
                );
            }
        }
        McpConnection::Http {
            url,
            headers,
            environment_headers,
            environment_templates,
            variables,
            bearer_token_environment,
            ..
        } => {
            if let Some(p) = &reg.url {
                sub(&mut out, url, variables, p, "url");
            }
            for v in headers.values() {
                hide(&mut out, v);
            }
            for src in environment_headers
                .values()
                .chain(bearer_token_environment.iter())
            {
                if let Ok(v) = std::env::var(src) {
                    hide(&mut out, &v);
                }
            }
            for (tpl, _) in environment_templates.values() {
                if let Ok(v) = resolve_val(tpl, variables, "header") {
                    hide(&mut out, &v);
                }
            }
        }
        McpConnection::Unsupported { .. } => {}
    }
    out.chars().take(MAX_ERROR_CHARS).collect()
}

#[cfg(test)]
mod tests;
