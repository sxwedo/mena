use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::ui::validate_filter;
use adapter::{McpConnection, discover_mcp_servers};

mod adapter;
mod edit;
mod probe;

const MAX_PROBE_TIMEOUT_SECS: u64 = 30;
const MCP_PROVIDERS: &[&str] = &[
    "claude", "codex", "cursor", "gemini", "goose", "omp", "opencode", "pi",
];
const MCP_SCOPES: &[&str] = &[
    "user", "local", "project", "profile", "shared", "plugin", "managed",
];

macro_rules! serde_enum {
    ($(#[$m:meta])* pub enum $n:ident { $($(#[$vm:meta])* $v:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $n { $($(#[$vm])* $v,)+ }
        impl $n {
            #[must_use]
            pub const fn as_str(self) -> &'static str { match self { $(Self::$v => $s,)+ } }
        }
    };
}

macro_rules! mcp_opt_structs {
    ($($(#[$sm:meta])* pub struct $n:ident {
        $(pub $r:ident : $rt:ty,)* -- $(pub $o:ident : $ot:ty,)* $(pub [$vt:ty] $vec:ident,)*
    })+) => {$(
        $(#[$sm])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct $n {
            $(pub $r: $rt,)*
            $(#[serde(skip_serializing_if = "Option::is_none")] pub $o: Option<$ot>,)*
            $(#[serde(default, skip_serializing_if = "Vec::is_empty")] pub $vec: Vec<$vt>,)*
        }
    )+};
}

pub fn ensure_source_editable(registration: &McpRegistration) -> Result<()> {
    edit::ensure_source_editable(registration)
}

pub fn ensure_config_deletable(registration: &McpRegistration) -> Result<()> {
    edit::ensure_config_deletable(registration)
}

serde_enum! {
    /// Transport or host mechanism used to expose an MCP server.
    pub enum McpTransport {
        Stdio => "stdio", StreamableHttp => "streamable_http", Sse => "sse",
        Builtin => "builtin", Platform => "platform", Frontend => "frontend",
        InlinePython => "inline_python", Unknown => "unknown",
    }
}

serde_enum! {
    /// Closed outcome set for an explicit live MCP metadata probe.
    #[derive(Default)]
    pub enum McpProbeStatus {
        Success => "success", Partial => "partial", #[default] Failed => "failed",
        Refused => "refused", Unsupported => "unsupported",
    }
}

impl fmt::Display for McpProbeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSourceFormat {
    Toml,
    Json,
    Jsonc,
    Yaml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpValueSource {
    Literal,
    Environment,
    Forwarded,
    RemoteEnvironment,
    DynamicCommand,
    ProviderCredentialStore,
    Unknown,
}

mcp_opt_structs! {
    #[derive(Default)]
    pub struct McpTimeouts { -- pub startup_ms: u64, pub catalog_ms: u64, pub tool_ms: u64, }
    pub struct McpAuthentication { pub kind: String, -- pub reference: String, }
    pub struct McpServerIdentity { pub name: String, pub version: String, -- pub title: String, pub description: String, pub website_url: String, }
    pub struct McpListCapability { -- pub list_changed: bool, }
    pub struct McpResourceCapability { -- pub list_changed: bool, pub subscribe: bool, }
    pub struct McpPromptArgument { pub name: String, -- pub title: String, pub description: String, pub required: bool, }
    pub struct McpRuntimePrompt { pub name: String, -- pub title: String, pub description: String, pub [McpPromptArgument] arguments, pub [String] meta_fields, }
    pub struct McpRuntimeResource { pub uri: String, pub name: String, -- pub title: String, pub description: String, pub mime_type: String, pub size: u64, pub [String] meta_fields, }
    pub struct McpRuntimeResourceTemplate { pub uri_template: String, pub name: String, -- pub title: String, pub description: String, pub mime_type: String, pub [String] meta_fields, }
    #[derive(Default)]
    pub struct McpToolAnnotations { -- pub title: String, pub read_only: bool, pub destructive: bool, pub idempotent: bool, pub open_world: bool, }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpValueBinding {
    pub name: String,
    pub source: McpValueSource,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_approval: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approval_overrides: BTreeMap<String, String>,
}

/// One MCP registration from one client and configuration scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRegistration {
    pub selector: String,
    pub name: String,
    pub provider: String,
    pub scope: String,
    pub source: PathBuf,
    pub source_format: McpSourceFormat,
    pub transport: McpTransport,
    pub enabled: bool,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    pub timeouts: McpTimeouts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authentication: Vec<McpAuthentication>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<McpValueBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<McpValueBinding>,
    pub tool_policy: McpToolPolicy,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, serde_json::Value>,
    /// Configuration keys without normalized semantics; values are never serialized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<McpListCapability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<McpListCapability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<McpResourceCapability>,
    pub logging: bool,
    pub completions: bool,
    pub experimental: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRuntimeTool {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
    pub enabled_by_registration: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meta_fields: Vec<String>,
}

/// Runtime metadata is absent until the user explicitly requests a probe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProbe {
    pub status: McpProbeStatus,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<McpServerIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<McpServerCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpRuntimeTool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<McpRuntimePrompt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<McpRuntimeResource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_templates: Vec<McpRuntimeResourceTemplate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Full inspection result for one registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpDetail {
    #[serde(flatten)]
    pub registration: McpRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<McpProbe>,
}

/// Catalog of static MCP registrations with explicit live probing.
pub struct McpCatalog {
    home: Option<PathBuf>,
    workspace: Option<PathBuf>,
    registrations: Vec<McpRegistration>,
    connections: Vec<McpConnection>,
}

impl fmt::Debug for McpCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpCatalog")
            .field("registrations", &self.registrations)
            .finish_non_exhaustive()
    }
}

impl McpCatalog {
    /// Discover static MCP registrations across user, local, project, and plugin configs.
    ///
    /// # Errors
    ///
    /// Returns an error if reading or parsing a configuration file fails fatally.
    pub fn scan(home: Option<&Path>, workspace: Option<&Path>) -> Result<Self> {
        let items = discover_mcp_servers(home, workspace)?;
        let (mut registrations, mut connections) = (
            Vec::with_capacity(items.len()),
            Vec::with_capacity(items.len()),
        );
        for item in items {
            registrations.push(item.registration);
            connections.push(item.connection);
        }
        Ok(Self {
            home: home.map(Path::to_path_buf),
            workspace: workspace.map(Path::to_path_buf),
            registrations,
            connections,
        })
    }

    #[must_use]
    pub fn registrations(&self) -> &[McpRegistration] {
        &self.registrations
    }

    /// Resolve the one-based line number of `reg` inside its native configuration file.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration file cannot be read or exceeds bounds.
    pub fn source_line(&self, reg: &McpRegistration) -> Result<usize> {
        edit::source_line(reg, self.workspace.as_deref())
    }

    /// Toggle an editable MCP registration's enabled state in place and return the reloaded entry.
    ///
    /// # Errors
    ///
    /// Fails closed on plugin/managed/JSONC/YAML sources or if the entry disappeared.
    pub fn toggle_enabled(&self, reg: &McpRegistration) -> Result<McpRegistration> {
        let cur = Self::scan(self.home.as_deref(), self.workspace.as_deref())?;
        let target = &cur.registrations[cur.identity_index(reg)?];
        edit::toggle_enabled(target, self.workspace.as_deref())?;
        let next = Self::scan(self.home.as_deref(), self.workspace.as_deref())?;
        let idx = next.identity_index(target)?;
        Ok(next.registrations[idx].clone())
    }

    /// Permanently delete a writable MCP registration from its native configuration file.
    ///
    /// # Errors
    ///
    /// Fails closed on plugin/managed/JSONC/YAML sources or if the entry disappeared.
    pub fn delete_registration(&self, reg: &McpRegistration) -> Result<()> {
        let cur = Self::scan(self.home.as_deref(), self.workspace.as_deref())?;
        let idx = cur.identity_index(reg)?;
        edit::delete_config(&cur.registrations[idx], self.workspace.as_deref())
    }

    /// Rescan disk and return registrations matching the requested filters.
    ///
    /// # Errors
    ///
    /// Returns an error if rescanning fails or either filter is invalid.
    pub fn refresh_selection(
        &self,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<McpRegistration>> {
        let cat = Self::scan(self.home.as_deref(), self.workspace.as_deref())?;
        Ok(cat
            .select(provider, scope, source)?
            .into_iter()
            .cloned()
            .collect())
    }

    /// Filter discovered registrations by provider, scope, and source path or suffix.
    ///
    /// # Errors
    ///
    /// Returns an error when provider or scope names an unsupported value.
    pub fn select(
        &self,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<&McpRegistration>> {
        validate_filters(provider, scope)?;
        Ok(self
            .registrations
            .iter()
            .filter(|r| matches_filters(r, provider, scope, source))
            .collect())
    }

    /// Inspect static metadata for one uniquely identified registration.
    ///
    /// # Errors
    ///
    /// Returns an error if filters are invalid or the target is missing or ambiguous.
    pub fn inspect(
        &self,
        target: &str,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
    ) -> Result<McpDetail> {
        self.inspect_with(target, provider, scope, source, None)
    }

    /// Inspect one registration and execute a bounded live metadata probe.
    ///
    /// # Errors
    ///
    /// Returns an error if filters are invalid or the target is missing or ambiguous.
    pub fn inspect_with_probe(
        &self,
        target: &str,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
        timeout_secs: u64,
    ) -> Result<McpDetail> {
        self.inspect_with(target, provider, scope, source, Some(timeout_secs))
    }

    fn inspect_with(
        &self,
        target: &str,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
        timeout_secs: Option<u64>,
    ) -> Result<McpDetail> {
        let idx = self.resolve_index(target, provider, scope, source)?;
        Ok(McpDetail {
            registration: self.registrations[idx].clone(),
            probe: timeout_secs.map(|s| self.probe_at(idx, s)),
        })
    }

    /// Re-scans local configs, re-identifies `reg`, and runs a bounded probe.
    ///
    /// # Errors
    /// Returns an error if re-scanning fails or `reg` no longer uniquely exists.
    pub fn inspect_current_registration_with_probe(
        &self,
        reg: &McpRegistration,
        timeout_secs: u64,
    ) -> Result<McpDetail> {
        let cur = Self::scan(self.home.as_deref(), self.workspace.as_deref())?;
        let idx = cur.identity_index(reg)?;
        Ok(McpDetail {
            registration: cur.registrations[idx].clone(),
            probe: Some(cur.probe_at(idx, timeout_secs)),
        })
    }

    fn probe_at(&self, index: usize, timeout_secs: u64) -> McpProbe {
        let reg = &self.registrations[index];
        let refused = |msg: String| McpProbe {
            status: McpProbeStatus::Refused,
            error: Some(msg),
            ..Default::default()
        };
        if !reg.valid {
            return refused(
                "registration does not have complete valid transport configuration".into(),
            );
        }
        if !reg.enabled {
            return refused(format!("MCP registration `{}` is disabled", reg.selector));
        }
        match &self.connections[index] {
            McpConnection::Unsupported { reason } => McpProbe {
                status: McpProbeStatus::Unsupported,
                error: Some(reason.clone()),
                ..Default::default()
            },
            conn => probe::run(
                conn,
                reg,
                Duration::from_secs(timeout_secs.clamp(1, MAX_PROBE_TIMEOUT_SECS)),
            ),
        }
    }

    fn resolve_index(
        &self,
        target: &str,
        provider: Option<&str>,
        scope: Option<&str>,
        source: Option<&str>,
    ) -> Result<usize> {
        validate_filters(provider, scope)?;
        let scoped: Vec<usize> = self
            .registrations
            .iter()
            .enumerate()
            .filter(|(_, r)| matches_filters(r, provider, scope, source))
            .map(|(i, _)| i)
            .collect();
        let exact: Vec<usize> = scoped
            .iter()
            .copied()
            .filter(|&i| self.registrations[i].selector == target)
            .collect();
        let hits = if exact.is_empty() {
            scoped
                .into_iter()
                .filter(|&i| self.registrations[i].name == target)
                .collect()
        } else {
            exact
        };
        match hits.as_slice() {
            [only] => Ok(*only),
            [] => bail!("unknown MCP registration `{target}`"),
            many => {
                let list: Vec<&str> = many
                    .iter()
                    .map(|&i| self.registrations[i].selector.as_str())
                    .collect();
                bail!(
                    "ambiguous MCP registration `{target}`; specify one of: {}",
                    list.join(", ")
                )
            }
        }
    }

    fn identity_index(&self, target: &McpRegistration) -> Result<usize> {
        let pos = self
            .registrations
            .iter()
            .position(|r| r.selector == target.selector && r.source == target.source)
            .or_else(|| {
                let canon = target.source.canonicalize().ok()?;
                self.registrations.iter().position(|r| {
                    r.selector == target.selector
                        && r.source.canonicalize().ok().as_ref() == Some(&canon)
                })
            });
        pos.ok_or_else(|| {
            anyhow::anyhow!(
                "MCP registration `{}` no longer exists in {}",
                target.selector,
                target.source.display()
            )
        })
    }
}

fn validate_filters(provider: Option<&str>, scope: Option<&str>) -> Result<()> {
    validate_filter("MCP", "provider", provider, MCP_PROVIDERS, false)?;
    validate_filter("MCP", "scope", scope, MCP_SCOPES, false)
}

fn matches_filters(
    r: &McpRegistration,
    provider: Option<&str>,
    scope: Option<&str>,
    source: Option<&str>,
) -> bool {
    provider.is_none_or(|p| r.provider == p)
        && scope.is_none_or(|s| r.scope == s)
        && source.is_none_or(|pat| {
            let s = r.source.to_string_lossy();
            s == pat || s.ends_with(pat)
        })
}

#[cfg(test)]
mod tests;
