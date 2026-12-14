use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use super::{
    McpAuthentication, McpRegistration, McpSourceFormat, McpTimeouts, McpToolPolicy, McpTransport,
    McpValueBinding, McpValueSource,
};

pub(super) const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
const MAX_SERVERS: usize = 10_000;
const MAX_DIRS: usize = 1_000;
const MAX_TEXT: usize = 4_096;
const KNOWN_KEYS: &str = "type transport command cmd args url httpUrl http_url sseUrl sse_url uri cwd workingDirectory working_directory env envs environment env_vars env_keys headers http_headers env_http_headers enabled disabled required timeout startup_timeout_sec startup_timeout_ms tool_timeout_sec trust trusted bundled includeTools excludeTools enabled_tools disabled_tools available_tools default_tools_approval_mode tools bearer_token_env_var auth scopes oauth_resource oauth experimental_environment description name displayName";

pub(super) struct DiscoveredMcp {
    pub registration: McpRegistration,
    pub connection: McpConnection,
}

#[derive(Clone)]
pub(super) enum McpConnection {
    Stdio {
        command: String,
        args: Vec<String>,
        environment: BTreeMap<String, String>,
        environment_sources: BTreeMap<String, String>,
        environment_templates: BTreeMap<String, (String, Vec<String>)>,
        variables: BTreeMap<String, String>,
        unresolved_values: Vec<String>,
        cwd: Option<PathBuf>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        environment_headers: BTreeMap<String, String>,
        environment_templates: BTreeMap<String, (String, Vec<String>)>,
        variables: BTreeMap<String, String>,
        bearer_token_environment: Option<String>,
        unresolved_values: Vec<String>,
    },
    Unsupported {
        reason: String,
    },
}

enum RawValue {
    Literal(String),
    EnvRef(String),
    EnvTemplate { raw: String, vars: Vec<String> },
    DynamicCommand,
}

#[derive(Clone, Copy)]
enum Flavor {
    Json,
    Codex,
    Goose,
    Plugin,
}

struct MapCtx<'a> {
    path: &'a Path,
    prov: &'a str,
    scope: &'a str,
    fmt: McpSourceFormat,
    flavor: Flavor,
    root: Option<&'a Value>,
    plugin_root: Option<&'a Path>,
    plugin_id: Option<&'a str>,
}

impl<'a> MapCtx<'a> {
    const fn basic(path: &'a Path, prov: &'a str, scope: &'a str, fmt: McpSourceFormat) -> Self {
        Self {
            path,
            prov,
            scope,
            fmt,
            flavor: Flavor::Json,
            root: None,
            plugin_root: None,
            plugin_id: None,
        }
    }
}

struct Collector {
    out: Vec<DiscoveredMcp>,
    warnings: Vec<String>,
}

impl Collector {
    fn read_json(&mut self, path: &Path, fmt: McpSourceFormat) -> Option<Value> {
        let s = read_optional_config(path)
            .map_err(|e| self.warnings.push(e.to_string()))
            .ok()??;
        let parsed = match fmt {
            McpSourceFormat::Json => serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()),
            McpSourceFormat::Jsonc => json5::from_str::<Value>(&s).map_err(|e| e.to_string()),
            _ => return None,
        };
        parsed
            .map_err(|e| {
                self.warnings
                    .push(format!("failed to parse {}: {e}", path.display()));
            })
            .ok()
    }

    fn json_file(&mut self, path: &Path, prov: &str, scope: &str, fmt: McpSourceFormat) {
        let Some(root) = self.read_json(path, fmt) else {
            return;
        };
        let ctx = MapCtx {
            root: Some(&root),
            ..MapCtx::basic(path, prov, scope, fmt)
        };
        if prov == "opencode" {
            if let Some(mcp) = root.get("mcp").and_then(Value::as_object) {
                self.collect_map(
                    mcp.get("servers").and_then(Value::as_object).unwrap_or(mcp),
                    &ctx,
                );
            }
            return;
        }
        for key in ["mcpServers", "mcp_servers"] {
            if let Some(m) = root.get(key).and_then(Value::as_object) {
                self.collect_map(m, &ctx);
            }
        }
    }

    fn codex_str(&mut self, s: &str, path: &Path, scope: &str) {
        let val: toml::Value = match toml::from_str(s) {
            Ok(v) => v,
            Err(e) => {
                return self
                    .warnings
                    .push(format!("failed to parse {}: {e}", path.display()));
            }
        };
        let Some(m) = toml_to_json(&val)
            .get("mcp_servers")
            .and_then(Value::as_object)
            .cloned()
        else {
            return;
        };
        self.collect_map(
            &m,
            &MapCtx {
                flavor: Flavor::Codex,
                ..MapCtx::basic(path, "codex", scope, McpSourceFormat::Toml)
            },
        );
    }

    fn goose_file(&mut self, path: &Path) {
        let Some(s) = read_optional_config(path)
            .map_err(|e| self.warnings.push(e.to_string()))
            .ok()
            .flatten()
        else {
            return;
        };
        let val: serde_yaml_ng::Value = match serde_yaml_ng::from_str(&s) {
            Ok(v) => v,
            Err(e) => {
                return self
                    .warnings
                    .push(format!("failed to parse {}: {e}", path.display()));
            }
        };
        let Some(m) = yaml_to_json(&val)
            .get("extensions")
            .and_then(Value::as_object)
            .cloned()
        else {
            return;
        };
        self.collect_map(
            &m,
            &MapCtx {
                flavor: Flavor::Goose,
                ..MapCtx::basic(path, "goose", "user", McpSourceFormat::Yaml)
            },
        );
    }

    fn collect_map(&mut self, servers: &Map<String, Value>, ctx: &MapCtx<'_>) {
        if servers.len() > MAX_SERVERS {
            return self.warnings.push(format!(
                "MCP config {} exceeds the {MAX_SERVERS} server limit",
                ctx.path.display()
            ));
        }
        for (name, val) in servers {
            if let Some(obj) = val.as_object() {
                self.out.push(build_entry(name, obj, ctx));
            }
        }
    }
}

pub(super) fn discover_mcp_servers(
    home: Option<&Path>,
    workspace: Option<&Path>,
) -> Result<Vec<DiscoveredMcp>> {
    let codex_toml = home
        .map(|h| read_optional_config(&h.join(".codex/config.toml")))
        .transpose()?
        .flatten();
    let home_canon = home.and_then(|h| h.canonicalize().ok().or_else(|| Some(h.to_path_buf())));
    let mut c = Collector {
        out: Vec::new(),
        warnings: Vec::new(),
    };
    if let Some(h) = home {
        discover_home_configs(&mut c, h, workspace, codex_toml.as_deref());
    }
    for path in claude_managed_mcp_paths() {
        c.json_file(&path, "claude", "managed", McpSourceFormat::Json);
    }
    if let Some(ws) = workspace {
        discover_workspace_configs(&mut c, ws, home_canon.as_deref());
    }
    if pi_enabled(&mut c, home, workspace, home_canon.as_deref()) {
        if let Some(h) = home {
            c.json_file(
                &h.join(".pi/agent/mcp.json"),
                "pi",
                "user",
                McpSourceFormat::Json,
            );
            c.json_file(
                &h.join(".config/mcp/mcp.json"),
                "pi",
                "shared",
                McpSourceFormat::Json,
            );
        }
        if let Some(ws) = workspace
            && let Some(p) = find_nearest(ws, home_canon.as_deref(), ".pi/mcp.json")
        {
            c.json_file(&p, "pi", "project", McpSourceFormat::Json);
        }
    }
    if let Some(h) = home {
        discover_claude_plugins(&mut c, h);
        if let Some(s) = codex_toml.as_deref() {
            discover_codex_plugins(&mut c, s);
        }
    }
    if !c.warnings.is_empty()
        && let Some(first) = c.out.first_mut()
    {
        first.registration.warnings.extend(c.warnings);
    }
    c.out.sort_by(|a, b| {
        a.registration
            .selector
            .cmp(&b.registration.selector)
            .then_with(|| a.registration.source.cmp(&b.registration.source))
    });
    Ok(c.out)
}

fn discover_home_configs(
    c: &mut Collector,
    h: &Path,
    workspace: Option<&Path>,
    codex_toml: Option<&str>,
) {
    if let Some(s) = codex_toml {
        c.codex_str(s, &h.join(".codex/config.toml"), "user");
    }
    let claude = h.join(".claude.json");
    if let Some(root) = c.read_json(&claude, McpSourceFormat::Json) {
        if let Some(m) = root.get("mcpServers").and_then(Value::as_object) {
            c.collect_map(
                m,
                &MapCtx::basic(&claude, "claude", "user", McpSourceFormat::Json),
            );
        }
        if let Some(ws) = workspace
            && let Some(k) = nearest_claude_project(&root, ws)
            && let Some(m) = root
                .get("projects")
                .and_then(|p| p.get(&k))
                .and_then(|p| p.get("mcpServers"))
                .and_then(Value::as_object)
        {
            c.collect_map(
                m,
                &MapCtx::basic(&claude, "claude", "local", McpSourceFormat::Json),
            );
        }
    }
    for (rel, prov, fmt) in [
        (".cursor/mcp.json", "cursor", McpSourceFormat::Json),
        (".gemini/settings.json", "gemini", McpSourceFormat::Json),
        (
            ".config/opencode/opencode.json",
            "opencode",
            McpSourceFormat::Json,
        ),
        (
            ".config/opencode/opencode.jsonc",
            "opencode",
            McpSourceFormat::Jsonc,
        ),
        (".omp/agent/mcp.json", "omp", McpSourceFormat::Json),
    ] {
        c.json_file(&h.join(rel), prov, "user", fmt);
    }
    c.goose_file(&h.join(".config/goose/config.yaml"));
    for dir in child_directories(&h.join(".omp/agent/profiles"), &mut c.warnings) {
        c.json_file(
            &dir.join("mcp.json"),
            "omp",
            "profile",
            McpSourceFormat::Json,
        );
    }
}

fn discover_workspace_configs(c: &mut Collector, ws: &Path, home_canon: Option<&Path>) {
    for (rel, prov, fmt) in [
        (".mcp.json", "claude", McpSourceFormat::Json),
        (".cursor/mcp.json", "cursor", McpSourceFormat::Json),
        (".gemini/settings.json", "gemini", McpSourceFormat::Json),
        (".omp/mcp.json", "omp", McpSourceFormat::Json),
        ("opencode.json", "opencode", McpSourceFormat::Json),
        ("opencode.jsonc", "opencode", McpSourceFormat::Jsonc),
    ] {
        if let Some(p) = find_nearest(ws, home_canon, rel) {
            c.json_file(&p, prov, "project", fmt);
        }
    }
    if let Some(p) = find_nearest(ws, home_canon, ".codex/config.toml")
        && let Ok(Some(s)) = read_optional_config(&p).map_err(|e| c.warnings.push(e.to_string()))
    {
        c.codex_str(&s, &p, "project");
    }
}

struct ParsedEntry {
    enabled: bool,
    transport: McpTransport,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    cwd: Option<PathBuf>,
    timeouts: McpTimeouts,
    env: BTreeMap<String, RawValue>,
    forwarded: Vec<(String, McpValueSource)>,
    headers: BTreeMap<String, RawValue>,
    auth: Vec<McpAuthentication>,
    tool_policy: McpToolPolicy,
    options: BTreeMap<String, Value>,
    unsupported_reason: Option<String>,
}

fn build_entry(name: &str, obj: &Map<String, Value>, ctx: &MapCtx<'_>) -> DiscoveredMcp {
    let mut e = parse_entry_fields(name, obj, ctx);
    let mut extra_fields: Vec<String> = obj
        .keys()
        .filter(|k| !KNOWN_KEYS.split(' ').any(|known| known == *k))
        .cloned()
        .collect();
    extra_fields.sort();
    let (env_bindings, header_bindings, mut warnings, connection) =
        build_bindings_and_connection(&mut e);

    let valid = match e.transport {
        McpTransport::Stdio => e.command.as_deref().is_some_and(|c| !c.trim().is_empty()),
        McpTransport::StreamableHttp | McpTransport::Sse => {
            e.url.as_deref().is_some_and(|u| !u.trim().is_empty())
        }
        McpTransport::Builtin
        | McpTransport::Platform
        | McpTransport::Frontend
        | McpTransport::InlinePython => true,
        McpTransport::Unknown => false,
    };
    if !valid {
        warnings.push(format!(
            "{} registration has incomplete transport configuration",
            ctx.prov
        ));
    }
    warnings.sort();
    warnings.dedup();
    DiscoveredMcp {
        registration: McpRegistration {
            selector: format!("{}:{}:{name}", ctx.prov, ctx.scope),
            name: name.into(),
            provider: ctx.prov.into(),
            scope: ctx.scope.into(),
            source: ctx.path.to_path_buf(),
            source_format: ctx.fmt,
            transport: e.transport,
            enabled: e.enabled,
            valid,
            display_name: str_any(obj, &["displayName", "name"])
                .as_deref()
                .map(bounded_text),
            description: str_any(obj, &["description"]).as_deref().map(bounded_text),
            command: e.command.as_deref().map(redact_text_or_url),
            args: redact_args(&e.args),
            url: e.url.as_deref().map(redact_url),
            cwd: e.cwd,
            timeouts: e.timeouts,
            authentication: e.auth,
            environment: env_bindings,
            headers: header_bindings,
            tool_policy: e.tool_policy,
            options: e.options,
            extra_fields,
            warnings,
        },
        connection,
    }
}

fn extend_raw_map(dst: &mut BTreeMap<String, RawValue>, obj: &Map<String, Value>, keys: &[&str]) {
    for &k in keys {
        if let Some(m) = obj.get(k).and_then(Value::as_object) {
            dst.extend(m.iter().map(|(mk, mv)| (mk.clone(), json_raw_value(mv))));
        }
    }
}

fn parse_entry_fields(name: &str, obj: &Map<String, Value>, ctx: &MapCtx<'_>) -> ParsedEntry {
    let mut enabled = obj
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            !obj.get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
    let (mut command, mut args) = (None, Vec::new());
    if let Some(cmd) = obj.get("command").or_else(|| obj.get("cmd")) {
        if let Some(arr) = cmd.as_array() {
            let mut it = arr.iter().filter_map(Value::as_str).map(str::to_owned);
            command = it.next();
            args = it.collect();
        } else if let Some(s) = cmd.as_str() {
            command = Some(s.to_owned());
        }
    }
    args.extend(str_list(obj, "args"));
    let sse = str_any(obj, &["sseUrl", "sse_url"]);
    let url = str_any(obj, &["httpUrl", "http_url", "url", "uri"]).or_else(|| sse.clone());
    let transport = resolve_transport(
        str_any(obj, &["type", "transport"]).as_deref(),
        command.as_deref(),
        url.as_deref(),
        sse.is_some(),
    );
    let mut e = ParsedEntry {
        enabled,
        transport,
        command,
        args,
        url,
        cwd: str_any(obj, &["cwd", "workingDirectory", "working_directory"]).map(PathBuf::from),
        timeouts: McpTimeouts::default(),
        env: BTreeMap::new(),
        forwarded: Vec::new(),
        headers: BTreeMap::new(),
        auth: Vec::new(),
        tool_policy: McpToolPolicy {
            include: str_list(obj, "includeTools"),
            exclude: str_list(obj, "excludeTools"),
            ..Default::default()
        },
        options: BTreeMap::new(),
        unsupported_reason: None,
    };
    extend_raw_map(&mut e.env, obj, &["env", "envs", "environment"]);
    extend_raw_map(&mut e.headers, obj, &["headers", "http_headers"]);
    if let Some(t) = obj
        .get("trust")
        .or_else(|| obj.get("trusted"))
        .and_then(Value::as_bool)
    {
        e.options.insert("trusted".into(), Value::Bool(t));
    }
    match ctx.flavor {
        Flavor::Goose => {
            e.timeouts.catalog_ms = obj
                .get("timeout")
                .and_then(Value::as_u64)
                .map(|s| s.saturating_mul(1000));
            e.tool_policy
                .include
                .extend(str_list(obj, "available_tools"));
            e.forwarded.extend(
                str_list(obj, "env_keys")
                    .into_iter()
                    .map(|v| (v, McpValueSource::Forwarded)),
            );
            if let Some(b) = obj.get("bundled").and_then(Value::as_bool) {
                e.options.insert("bundled".into(), Value::Bool(b));
            }
        }
        Flavor::Codex => apply_codex_fields(obj, &mut e),
        Flavor::Json | Flavor::Plugin => {
            e.timeouts.catalog_ms = obj.get("timeout").and_then(Value::as_u64);
            if matches!(ctx.flavor, Flavor::Plugin)
                && let Some(root) = ctx.plugin_root
            {
                apply_plugin_fields(obj, root, ctx.plugin_id, &mut e);
            }
        }
    }
    if let Some(r) = ctx.root {
        apply_root_policy(r, ctx.prov, name, &mut enabled);
        e.enabled = enabled;
    }
    e.tool_policy.include.sort();
    e.tool_policy.include.dedup();
    e.tool_policy.exclude.sort();
    e.tool_policy.exclude.dedup();
    e
}

struct ConnResolved {
    env: BTreeMap<String, String>,
    env_src: BTreeMap<String, String>,
    env_tpl: BTreeMap<String, (String, Vec<String>)>,
    hdr: BTreeMap<String, String>,
    hdr_src: BTreeMap<String, String>,
    hdr_tpl: BTreeMap<String, (String, Vec<String>)>,
    unresolved: Vec<String>,
}

fn resolve_connection(e: &mut ParsedEntry, mut c: ConnResolved) -> McpConnection {
    c.unresolved.sort();
    c.unresolved.dedup();
    e.unsupported_reason.take().map_or_else(
        || match e.transport {
            McpTransport::Stdio => e.command.as_ref().map_or_else(
                || McpConnection::Unsupported {
                    reason: "MCP server has no configured stdio command".into(),
                },
                |cmd| McpConnection::Stdio {
                    command: cmd.clone(),
                    args: e.args.clone(),
                    environment: c.env,
                    environment_sources: c.env_src,
                    environment_templates: c.env_tpl,
                    variables: BTreeMap::new(),
                    unresolved_values: c.unresolved,
                    cwd: e.cwd.clone(),
                },
            ),
            McpTransport::StreamableHttp => e.url.as_ref().map_or_else(
                || McpConnection::Unsupported {
                    reason: "MCP server has no configured HTTP URL".into(),
                },
                |u| McpConnection::Http {
                    url: u.clone(),
                    headers: c.hdr,
                    environment_headers: c.hdr_src,
                    environment_templates: c.hdr_tpl,
                    variables: BTreeMap::new(),
                    bearer_token_environment: e.auth.iter().find_map(|a| {
                        (a.kind == "bearer_env")
                            .then(|| a.reference.clone())
                            .flatten()
                    }),
                    unresolved_values: c.unresolved,
                },
            ),
            McpTransport::Sse => McpConnection::Unsupported {
                reason: "SSE transport is not supported by the Streamable HTTP probe".into(),
            },
            other => McpConnection::Unsupported {
                reason: format!(
                    "{} transport is host-managed and cannot be probed",
                    other.as_str()
                ),
            },
        },
        |reason| McpConnection::Unsupported { reason },
    )
}

fn build_bindings_and_connection(
    e: &mut ParsedEntry,
) -> (
    Vec<McpValueBinding>,
    Vec<McpValueBinding>,
    Vec<String>,
    McpConnection,
) {
    let mut warnings = Vec::new();
    let mut env_map = BTreeMap::new();
    let mut c = ConnResolved {
        env: BTreeMap::new(),
        env_src: BTreeMap::new(),
        env_tpl: BTreeMap::new(),
        hdr: BTreeMap::new(),
        hdr_src: BTreeMap::new(),
        hdr_tpl: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    for (k, src) in &e.forwarded {
        env_map.insert(
            k.clone(),
            McpValueBinding {
                name: k.clone(),
                source: *src,
                sensitive: is_sensitive_name(k),
            },
        );
        if *src == McpValueSource::Forwarded {
            c.env_src.insert(k.clone(), k.clone());
        }
    }
    for (k, raw) in &e.env {
        let source = push_binding(
            k,
            raw,
            "environment variable",
            &mut c.env,
            &mut c.env_src,
            &mut c.env_tpl,
            &mut c.unresolved,
            &mut warnings,
        );
        env_map.insert(
            k.clone(),
            McpValueBinding {
                name: k.clone(),
                source,
                sensitive: is_sensitive_name(k)
                    || matches!(raw, RawValue::Literal(v) if looks_like_secret(v)),
            },
        );
    }
    let mut hdr_bindings = Vec::new();
    for (k, raw) in &e.headers {
        let source = push_binding(
            k,
            raw,
            "header",
            &mut c.hdr,
            &mut c.hdr_src,
            &mut c.hdr_tpl,
            &mut c.unresolved,
            &mut warnings,
        );
        hdr_bindings.push(McpValueBinding {
            name: k.clone(),
            source,
            sensitive: true,
        });
    }
    let conn = resolve_connection(e, c);
    (
        env_map.into_values().collect(),
        hdr_bindings,
        warnings,
        conn,
    )
}

fn apply_codex_fields(obj: &Map<String, Value>, e: &mut ParsedEntry) {
    e.timeouts.startup_ms = obj
        .get("startup_timeout_ms")
        .and_then(Value::as_u64)
        .or_else(|| obj.get("startup_timeout_sec").and_then(val_secs_to_ms));
    e.timeouts.tool_ms = obj.get("tool_timeout_sec").and_then(val_secs_to_ms);
    e.tool_policy.include.extend(str_list(obj, "enabled_tools"));
    e.tool_policy
        .exclude
        .extend(str_list(obj, "disabled_tools"));
    e.tool_policy.default_approval = str_any(obj, &["default_tools_approval_mode"]);
    if let Some(tools) = obj.get("tools").and_then(Value::as_object) {
        for (tn, tc) in tools {
            if let Some(m) = tc.get("approval_mode").and_then(Value::as_str) {
                e.tool_policy
                    .approval_overrides
                    .insert(tn.clone(), m.into());
            }
        }
    }
    for item in obj
        .get("env_vars")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(v) = item.as_str() {
            e.forwarded.push((v.into(), McpValueSource::Forwarded));
        } else if let Some(v) = item.get("name").and_then(Value::as_str) {
            let src = if item.get("source").and_then(Value::as_str) == Some("remote") {
                McpValueSource::RemoteEnvironment
            } else {
                McpValueSource::Forwarded
            };
            e.forwarded.push((v.into(), src));
        }
    }
    if let Some(map) = obj.get("env_http_headers").and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(var) = v.as_str() {
                e.headers.insert(k.clone(), RawValue::EnvRef(var.into()));
            }
        }
    }
    if let Some(var) = str_any(obj, &["bearer_token_env_var"]) {
        e.auth.push(McpAuthentication {
            kind: "bearer_env".into(),
            reference: Some(var),
        });
    }
    let has_scopes = obj
        .get("scopes")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            e.options.insert(
                "oauth_scopes".into(),
                Value::Array(
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| Value::String(s.into()))
                        .collect(),
                ),
            );
            true
        });
    let has_res = str_any(obj, &["oauth_resource"]).is_some_and(|res| {
        e.options
            .insert("oauth_resource".into(), Value::String(redact_url(&res)));
        true
    });
    if has_scopes || has_res {
        e.auth.push(McpAuthentication {
            kind: "oauth".into(),
            reference: None,
        });
    }
    if let Some(req) = obj.get("required").and_then(Value::as_bool) {
        e.options.insert("required".into(), Value::Bool(req));
    }
    if let Some(ee) = str_any(obj, &["experimental_environment"]) {
        e.options
            .insert("execution_environment".into(), Value::String(ee.clone()));
        if ee == "remote" {
            e.unsupported_reason = Some(
                "Codex MCP servers configured for the remote executor cannot be probed locally"
                    .into(),
            );
        }
    }
}

fn apply_plugin_fields(
    obj: &Map<String, Value>,
    root: &Path,
    plugin_id: Option<&str>,
    e: &mut ParsedEntry,
) {
    let rs = root.to_string_lossy();
    e.forwarded.extend(
        str_list(obj, "env_vars")
            .into_iter()
            .map(|v| (v, McpValueSource::Forwarded)),
    );
    if let Some(c) = e.command.as_mut() {
        let exp = c.replace("${CLAUDE_PLUGIN_ROOT}", &rs);
        let p = Path::new(&exp);
        *c = if p.is_relative() {
            clean_join(root, p).to_string_lossy().into_owned()
        } else {
            exp
        };
    }
    for a in &mut e.args {
        *a = a.replace("${CLAUDE_PLUGIN_ROOT}", &rs);
    }
    if let Some(dir) = e.cwd.take() {
        let p = PathBuf::from(dir.to_string_lossy().replace("${CLAUDE_PLUGIN_ROOT}", &rs));
        e.cwd = Some(if p.is_relative() {
            clean_join(root, &p)
        } else {
            p
        });
    }
    for rv in e.env.values_mut() {
        if let RawValue::Literal(s) = rv
            && s.contains("${CLAUDE_PLUGIN_ROOT}")
        {
            *s = s.replace("${CLAUDE_PLUGIN_ROOT}", &rs);
        }
    }
    if let Some(id) = plugin_id {
        e.options
            .insert("plugin_id".into(), Value::String(id.into()));
    }
}

fn apply_root_policy(r: &Value, prov: &str, name: &str, enabled: &mut bool) {
    let (allow, deny) = if prov == "gemini" {
        let m = r.get("mcp");
        (
            m.and_then(|x| x.get("allowed")).and_then(Value::as_array),
            m.and_then(|x| x.get("excluded")).and_then(Value::as_array),
        )
    } else if prov == "omp" {
        (
            r.get("enabledServers").and_then(Value::as_array),
            r.get("disabledServers").and_then(Value::as_array),
        )
    } else {
        return;
    };
    if let Some(a) = allow
        && !a.is_empty()
        && !a.iter().any(|v| v.as_str() == Some(name))
    {
        *enabled = false;
    }
    if deny.is_some_and(|e| e.iter().any(|v| v.as_str() == Some(name))) {
        *enabled = false;
    }
}

pub(super) fn read_optional_config(path: &Path) -> Result<Option<String>> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to inspect {}", path.display())),
    };
    if !meta.is_file() {
        return Ok(None);
    }
    check_config_size(path, usize::try_from(meta.len()).unwrap_or(usize::MAX))?;
    let s =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    check_config_size(path, s.len())?;
    Ok(Some(s))
}

pub(super) fn check_config_size(path: &Path, len: usize) -> Result<()> {
    if len > MAX_CONFIG_BYTES {
        bail!(
            "MCP config {} exceeds the {MAX_CONFIG_BYTES} byte limit",
            path.display()
        );
    }
    Ok(())
}

pub(super) fn nearest_claude_project(root: &Value, workspace: &Path) -> Option<String> {
    let projects = root.get("projects")?.as_object()?;
    let ws_canon = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    projects
        .keys()
        .filter_map(|key| {
            let p = Path::new(key);
            let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            (ws_canon.starts_with(&canon) || workspace.starts_with(p))
                .then_some((canon.components().count(), key.clone()))
        })
        .max_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

fn find_nearest(start: &Path, home_canon: Option<&Path>, rel: &str) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if let Some(h) = home_canon
            && dir.canonicalize().ok().as_deref() == Some(h)
        {
            break;
        }
        let cand = dir.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn child_directories(root: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            warnings.push(format!("failed to list {}: {e}", root.display()));
            return Vec::new();
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .take(MAX_DIRS)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

fn pi_enabled(
    c: &mut Collector,
    home: Option<&Path>,
    workspace: Option<&Path>,
    home_canon: Option<&Path>,
) -> bool {
    let ws_path = workspace.and_then(|ws| find_nearest(ws, home_canon, ".pi/settings.json"));
    home.map(|h| h.join(".pi/agent/settings.json"))
        .into_iter()
        .chain(ws_path)
        .any(|p| {
            c.read_json(&p, McpSourceFormat::Json)
                .and_then(|v| v.get("packages")?.as_array().cloned())
                .is_some_and(|pkgs| {
                    pkgs.iter().any(|it| {
                        it.as_str()
                            .or_else(|| it.get("source")?.as_str())
                            .is_some_and(|s| s.contains("pi-mcp-adapter"))
                    })
                })
        })
}

fn discover_claude_plugins(c: &mut Collector, home: &Path) {
    let (Some(settings), Some(installed)) = (
        c.read_json(&home.join(".claude/settings.json"), McpSourceFormat::Json),
        c.read_json(
            &home.join(".claude/plugins/installed_plugins.json"),
            McpSourceFormat::Json,
        ),
    ) else {
        return;
    };
    let enabled: BTreeSet<&str> = settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| (v.as_bool() == Some(true)).then_some(k.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let Some(plugins) = installed.get("plugins").and_then(Value::as_object) else {
        return;
    };
    for (id, entries) in plugins.iter().take(MAX_DIRS) {
        if enabled.contains(id.as_str())
            && let Some(root) = entries
                .as_array()
                .and_then(|a| a.first()?.get("installPath")?.as_str())
                .and_then(|p| Path::new(p).canonicalize().ok())
        {
            collect_plugin_root(c, &root, ".claude-plugin/plugin.json", "claude", id);
        }
    }
}

fn discover_codex_plugins(c: &mut Collector, toml_str: &str) {
    let Ok(doc) = toml::from_str::<toml::Value>(toml_str) else {
        return;
    };
    let (Some(markets), Some(plugins)) = (
        doc.get("marketplaces").and_then(toml::Value::as_table),
        doc.get("plugins").and_then(toml::Value::as_table),
    ) else {
        return;
    };
    for (id, cfg) in plugins.iter().take(MAX_DIRS) {
        if cfg.as_table().and_then(|t| t.get("enabled")?.as_bool()) == Some(true)
            && let Some((pn, mn)) = id.split_once('@')
            && let Some(mr) = markets
                .get(mn)
                .and_then(|m| m.get("source")?.as_str())
                .and_then(|p| Path::new(p).canonicalize().ok())
            && let Some(root) = contained_path(&mr, &Path::new("plugins").join(pn), false)
        {
            collect_plugin_root(c, &root, ".codex-plugin/plugin.json", "codex", id);
        }
    }
}

fn collect_plugin_root(c: &mut Collector, root: &Path, manifest_rel: &str, prov: &str, id: &str) {
    let mp = root.join(manifest_rel);
    if let Some(m) = c.read_json(&mp, McpSourceFormat::Json)
        && let Some(v) = m.get("mcpServers")
    {
        if let Some(rel) = v.as_str() {
            collect_plugin_doc(c, root, Path::new(rel), prov, id);
        } else if let Some(map) = v.as_object() {
            c.collect_map(
                map,
                &MapCtx {
                    flavor: Flavor::Plugin,
                    plugin_root: Some(root),
                    plugin_id: Some(id),
                    ..MapCtx::basic(&mp, prov, "plugin", McpSourceFormat::Json)
                },
            );
        }
        return;
    }
    collect_plugin_doc(c, root, Path::new(".mcp.json"), prov, id);
}

fn collect_plugin_doc(c: &mut Collector, root: &Path, rel: &Path, prov: &str, id: &str) {
    if let Some(t) = contained_path(root, rel, true)
        && let Some(doc) = c.read_json(&t, McpSourceFormat::Json)
    {
        let map = doc
            .as_object()
            .and_then(|o| o.get("mcpServers")?.as_object())
            .or_else(|| doc.as_object());
        if let Some(map) = map {
            c.collect_map(
                map,
                &MapCtx {
                    flavor: Flavor::Plugin,
                    plugin_root: Some(root),
                    plugin_id: Some(id),
                    ..MapCtx::basic(&t, prov, "plugin", McpSourceFormat::Json)
                },
            );
        }
    }
}

fn contained_path(root: &Path, rel: &Path, want_file: bool) -> Option<PathBuf> {
    if rel.is_absolute() {
        return None;
    }
    let canon = root.join(rel).canonicalize().ok()?;
    (canon.starts_with(root)
        && if want_file {
            canon.is_file()
        } else {
            canon.is_dir()
        })
    .then_some(canon)
}

fn clean_join(root: &Path, rel: &Path) -> PathBuf {
    let mut joined = root.to_path_buf();
    for c in rel.components() {
        match c {
            Component::Normal(p) => joined.push(p),
            Component::ParentDir if joined != root => {
                joined.pop();
            }
            _ => {}
        }
    }
    joined
}

fn toml_to_json(v: &toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::Number((*i).into()),
        toml::Value::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
        }
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.clone(), toml_to_json(v)))
                .collect(),
        ),
    }
}

fn yaml_to_json(v: &serde_yaml_ng::Value) -> Value {
    match v {
        serde_yaml_ng::Value::Null => Value::Null,
        serde_yaml_ng::Value::Bool(b) => Value::Bool(*b),
        serde_yaml_ng::Value::Number(n) => serde_json::to_value(n).unwrap_or(Value::Null),
        serde_yaml_ng::Value::String(s) => Value::String(s.clone()),
        serde_yaml_ng::Value::Sequence(s) => Value::Array(s.iter().map(yaml_to_json).collect()),
        serde_yaml_ng::Value::Mapping(m) => Value::Object(
            m.iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_owned(), yaml_to_json(v))))
                .collect(),
        ),
        serde_yaml_ng::Value::Tagged(t) => yaml_to_json(&t.value),
    }
}

fn str_any(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k)?.as_str().map(str::to_owned))
}
fn str_list(obj: &Map<String, Value>, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
fn val_secs_to_ms(v: &Value) -> Option<u64> {
    v.as_u64().map(|s| s.saturating_mul(1_000)).or_else(|| {
        v.as_f64()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .and_then(|s| format!("{:.0}", s * 1_000.0).parse().ok())
    })
}

fn resolve_transport(
    explicit: Option<&str>,
    cmd: Option<&str>,
    url: Option<&str>,
    has_sse: bool,
) -> McpTransport {
    match explicit.map(str::to_ascii_lowercase).as_deref() {
        Some("stdio" | "local") => McpTransport::Stdio,
        Some("http" | "streamable_http" | "streamable-http" | "streamablehttp" | "remote") => {
            McpTransport::StreamableHttp
        }
        Some("sse") => McpTransport::Sse,
        Some("builtin") => McpTransport::Builtin,
        Some("platform") => McpTransport::Platform,
        Some("frontend") => McpTransport::Frontend,
        Some("inline_python") => McpTransport::InlinePython,
        None if has_sse => McpTransport::Sse,
        None if url.is_some() => McpTransport::StreamableHttp,
        None if cmd.is_some() => McpTransport::Stdio,
        Some(_) | None => McpTransport::Unknown,
    }
}

fn json_raw_value(v: &Value) -> RawValue {
    match v {
        Value::String(s) => classify_value(s),
        other => RawValue::Literal(other.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_binding(
    k: &str,
    raw: &RawValue,
    kind: &str,
    lits: &mut BTreeMap<String, String>,
    srcs: &mut BTreeMap<String, String>,
    tpls: &mut BTreeMap<String, (String, Vec<String>)>,
    unresolved: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> McpValueSource {
    match raw {
        RawValue::Literal(v) => {
            lits.insert(k.to_owned(), v.clone());
            McpValueSource::Literal
        }
        RawValue::EnvRef(var) => {
            srcs.insert(k.to_owned(), var.clone());
            McpValueSource::Environment
        }
        RawValue::EnvTemplate { raw, vars } => {
            tpls.insert(k.to_owned(), (raw.clone(), vars.clone()));
            McpValueSource::Environment
        }
        RawValue::DynamicCommand => {
            unresolved.push(format!("{kind} `{k}`"));
            warnings.push(format!(
                "dynamic value command for {kind} `{k}` is never executed during static discovery"
            ));
            McpValueSource::DynamicCommand
        }
    }
}

fn classify_value(value: &str) -> RawValue {
    if value.starts_with('!') {
        return RawValue::DynamicCommand;
    }
    let refs = env_ref_tuples(value);
    if refs.is_empty() {
        return RawValue::Literal(value.to_owned());
    }
    if refs.len() == 1 && refs[0].2.is_none() && refs[0].0 == value {
        return RawValue::EnvRef(refs[0].1.clone());
    }
    RawValue::EnvTemplate {
        raw: value.to_owned(),
        vars: refs.into_iter().map(|(_, n, _)| n).collect(),
    }
}

pub(super) fn env_ref_tuples(value: &str) -> Vec<(String, String, Option<String>)> {
    let (mut out, bytes, mut i) = (Vec::new(), value.as_bytes(), 0);
    while i < bytes.len() {
        if value[i..].starts_with("{env:")
            && let Some(rel) = value[i + 5..].find('}')
        {
            let end = i + 5 + rel;
            if valid_env_name(&value[i + 5..end]) {
                out.push((
                    value[i..=end].to_owned(),
                    value[i + 5..end].to_owned(),
                    None,
                ));
            }
            i = end + 1;
        } else if bytes[i] == b'$' && i + 1 < bytes.len() {
            let start = i;
            i += 1;
            if bytes[i] == b'{' {
                let Some(rel) = value[i + 1..].find('}') else {
                    break;
                };
                let end = i + 1 + rel;
                let (name, def) = value[i + 1..end]
                    .split_once(":-")
                    .map_or((&value[i + 1..end], None), |(n, d)| (n, Some(d.to_owned())));
                if valid_env_name(name) {
                    out.push((value[start..=end].to_owned(), name.to_owned(), def));
                }
                i = end + 1;
            } else {
                let ns = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if valid_env_name(&value[ns..i]) {
                    out.push((value[start..i].to_owned(), value[ns..i].to_owned(), None));
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn valid_env_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

pub(super) fn bounded_text(value: &str) -> String {
    value.chars().take(MAX_TEXT).collect()
}

pub(super) fn redact_url(raw: &str) -> String {
    let Ok(mut p) = url::Url::parse(raw) else {
        return bounded_text(raw);
    };
    let keys: Vec<String> = p.query_pairs().map(|(k, _)| k.into_owned()).collect();
    let _ = p.set_username("");
    let _ = p.set_password(None);
    p.set_fragment(None);
    p.set_query(None);
    let mut s = p.to_string();
    if !keys.is_empty() {
        s.push('?');
        for (i, k) in keys.iter().enumerate() {
            if i > 0 {
                s.push('&');
            }
            s.push_str(k);
            s.push_str("=<redacted>");
        }
    }
    bounded_text(&s)
}

fn redact_text_or_url(value: &str) -> String {
    if value.contains("://") && url::Url::parse(value).is_ok() {
        redact_url(value)
    } else if looks_like_secret(value) {
        "<redacted>".into()
    } else {
        bounded_text(value)
    }
}

fn redact_args(args: &[String]) -> Vec<String> {
    let (mut out, mut redact_next) = (Vec::with_capacity(args.len()), false);
    for arg in args {
        if redact_next {
            out.push("<redacted>".into());
            redact_next = false;
            continue;
        }
        if arg.contains("://") && url::Url::parse(arg).is_ok() {
            out.push(redact_url(arg));
            continue;
        }
        if let Some((flag, val)) = arg.split_once('=')
            && flag.starts_with('-')
        {
            let trimmed = flag.trim_start_matches('-');
            if is_sensitive_flag(trimmed) || trimmed == "H" {
                out.push(format!("{flag}=<redacted>"));
            } else if val.starts_with("http://") || val.starts_with("https://") {
                out.push(format!("{flag}={}", redact_url(val)));
            } else {
                out.push(bounded_text(arg));
            }
            continue;
        }
        let flag = arg.trim_start_matches('-');
        if arg.starts_with('-') && (is_sensitive_flag(flag) || arg == "-H") {
            out.push(arg.clone());
            redact_next = true;
            continue;
        }
        out.push(redact_text_or_url(arg));
    }
    out
}

fn is_sensitive_flag(flag: &str) -> bool {
    let lower = flag.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "header" | "cookie" | "bearer" | "auth" | "passwd" | "pwd"
    ) || is_sensitive_name(&lower)
}

fn is_sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "key",
        "auth",
        "cookie",
        "credential",
        "private",
        "session",
        "bearer",
    ]
    .iter()
    .any(|n| lower.contains(n))
}

fn looks_like_secret(value: &str) -> bool {
    let t = value.trim();
    if env_ref_tuples(t)
        .first()
        .is_some_and(|(span, _, _)| span == t)
    {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || lower.starts_with("authorization:")
        || ["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-", "eyJ"]
            .iter()
            .any(|p| t.starts_with(p))
}

fn claude_managed_mcp_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Library/Application Support/ClaudeCode/managed-mcp.json",
        )]
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        vec![PathBuf::from("/etc/claude-code/managed-mcp.json")]
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("ProgramFiles")
            .map(|r| PathBuf::from(r).join("ClaudeCode/managed-mcp.json"))
            .into_iter()
            .collect()
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    )))]
    {
        Vec::new()
    }
}
