use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, Key};

use super::adapter::{check_config_size, nearest_claude_project};
use crate::mcp::{McpRegistration, McpSourceFormat};

pub(super) fn toggle_enabled(reg: &McpRegistration, workspace: Option<&Path>) -> Result<()> {
    ensure_writable(reg, "toggle")?;
    let target = !reg.enabled;
    edit_config_file(reg, |_, content| {
        match (reg.provider.as_str(), reg.source_format) {
            ("codex", McpSourceFormat::Toml) => toggle_codex_toml(content, &reg.name, target),
            (_, McpSourceFormat::Json) => toggle_json(content, reg, workspace, target),
            _ => unreachable!("checked by ensure_writable"),
        }
    })
}

pub(super) fn delete_config(reg: &McpRegistration, workspace: Option<&Path>) -> Result<()> {
    ensure_config_deletable(reg)?;
    edit_config_file(reg, |path, content| {
        match (reg.provider.as_str(), reg.source_format) {
            ("codex", McpSourceFormat::Toml) => {
                let mut doc = content
                    .parse::<DocumentMut>()
                    .with_context(|| format!("failed to parse {}", path.display()))?;
                if doc
                    .get_mut("mcp_servers")
                    .and_then(Item::as_table_like_mut)
                    .and_then(|t| t.remove(&reg.name))
                    .is_none()
                {
                    bail!(
                        "MCP registration `{}` no longer exists in {}",
                        reg.selector,
                        path.display()
                    );
                }
                Ok(doc.to_string())
            }
            (_, McpSourceFormat::Json) => delete_json(content, reg, workspace),
            _ => unreachable!("checked by ensure_config_deletable"),
        }
    })
}

pub(super) fn source_line(reg: &McpRegistration, workspace: Option<&Path>) -> Result<usize> {
    let (_, content) = read_editable(reg)?;
    let offset = match reg.source_format {
        McpSourceFormat::Toml => toml_offset(&content, &reg.name),
        McpSourceFormat::Json | McpSourceFormat::Jsonc => {
            let root = if reg.source_format == McpSourceFormat::Json {
                serde_json::from_str::<Value>(&content).ok()
            } else {
                json5::from_str::<Value>(&content).ok()
            };
            root.and_then(|r| json_path(&r, reg, workspace))
                .and_then(|p| find_json_key_path(&content, &p))
        }
        McpSourceFormat::Yaml => yaml_offset(&content, &reg.name),
    };
    Ok(offset.map_or(1, |pos| {
        content[..pos].bytes().filter(|&b| b == b'\n').count() + 1
    }))
}

pub(super) fn ensure_source_editable(reg: &McpRegistration) -> Result<()> {
    if matches!(reg.scope.as_str(), "plugin" | "managed") {
        bail!(
            "{} MCP registrations are read-only; modify the owning {} source instead",
            reg.scope,
            reg.scope
        );
    }
    Ok(())
}

pub(super) fn ensure_config_deletable(reg: &McpRegistration) -> Result<()> {
    ensure_writable(reg, "delete")
}

fn ensure_writable(reg: &McpRegistration, action: &str) -> Result<()> {
    ensure_source_editable(reg)?;
    if matches!(
        (reg.provider.as_str(), reg.source_format),
        ("codex", McpSourceFormat::Toml) | (_, McpSourceFormat::Json)
    ) {
        return Ok(());
    }
    let fmt = match reg.source_format {
        McpSourceFormat::Toml => "TOML",
        McpSourceFormat::Json => "JSON",
        McpSourceFormat::Jsonc => "JSONC",
        McpSourceFormat::Yaml => "YAML",
    };
    bail!(
        "cannot safely {action} {fmt} {} in place without stripping comments; press `o` to edit in your external editor",
        reg.selector
    )
}

fn edit_config_file(
    reg: &McpRegistration,
    f: impl FnOnce(&Path, &str) -> Result<String>,
) -> Result<()> {
    let (path, content) = read_editable(reg)?;
    let output = f(&path, &content)?;
    check_config_size(&path, output.len())?;
    crate::fs::atomic_write(&path, output.as_bytes())
}

fn read_editable(reg: &McpRegistration) -> Result<(PathBuf, String)> {
    let path = reg
        .source
        .canonicalize()
        .with_context(|| format!("failed to resolve MCP config {}", reg.source.display()))?;
    if !path.is_file() {
        bail!("MCP config is not a regular file: {}", path.display());
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("failed to read MCP config {}", path.display()))?;
    check_config_size(&path, content.len())?;
    Ok((path, content))
}

fn toggle_codex_toml(content: &str, name: &str, enabled: bool) -> Result<String> {
    let mut doc = content
        .parse::<DocumentMut>()
        .context("failed to parse Codex TOML configuration")?;
    let srv = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .and_then(|t| t.get_mut(name))
        .and_then(Item::as_table_like_mut)
        .with_context(|| format!("Codex MCP server `{name}` was not found in configuration"))?;
    let mut item = toml_edit::value(enabled);
    if let Some(prev) = srv.get("enabled").and_then(Item::as_value)
        && let Some(rep) = item.as_value_mut()
    {
        *rep.decor_mut() = prev.decor().clone();
    }
    srv.insert("enabled", item);
    Ok(doc.to_string())
}

fn toggle_json(
    content: &str,
    reg: &McpRegistration,
    workspace: Option<&Path>,
    enabled: bool,
) -> Result<String> {
    let mut root: Value =
        serde_json::from_str(content).context("failed to parse JSON MCP configuration")?;
    let path = json_path(&root, reg, workspace)
        .filter(|p| {
            walk_map_mut(&mut root, &p[..p.len() - 1])
                .and_then(|m| m.get(&reg.name))
                .is_some_and(Value::is_object)
        })
        .with_context(|| {
            format!(
                "MCP registration `{}` was not found in {}",
                reg.selector,
                reg.source.display()
            )
        })?;
    let name = &reg.name;
    match reg.provider.as_str() {
        "gemini" => {
            let root_obj = root
                .as_object_mut()
                .context("JSON root must be an object")?;
            if (!enabled || root_obj.contains_key("mcp"))
                && let Some(mcp) = root_obj
                    .entry("mcp")
                    .or_insert_with(|| Value::Object(Map::default()))
                    .as_object_mut()
            {
                update_policy_lists(mcp, "allowed", "excluded", name, enabled);
            }
            if let Some(srv) = walk_map_mut(&mut root, &path) {
                for (k, v) in [("enabled", enabled), ("disabled", !enabled)] {
                    if srv.contains_key(k) {
                        srv.insert(k.into(), Value::Bool(v));
                    }
                }
            }
        }
        "omp"
            if matches!(reg.scope.as_str(), "user" | "profile")
                || root.get("enabledServers").is_some()
                || root.get("disabledServers").is_some() =>
        {
            let root_obj = root
                .as_object_mut()
                .context("JSON root must be an object")?;
            if enabled {
                update_policy_lists(root_obj, "enabledServers", "disabledServers", name, true);
            } else {
                edit_list(root_obj, "enabledServers", name, false);
                edit_list(root_obj, "disabledServers", name, true);
            }
        }
        prov => {
            let uses_servers = prov == "opencode"
                && root
                    .get("mcp")
                    .and_then(|m| m.get("servers"))
                    .is_some_and(Value::is_object);
            let srv = walk_map_mut(&mut root, &path).context("MCP registration vanished")?;
            if (uses_servers || srv.contains_key("disabled")) && !srv.contains_key("enabled") {
                srv.insert("disabled".into(), Value::Bool(!enabled));
            } else {
                srv.insert("enabled".into(), Value::Bool(enabled));
                if srv.contains_key("disabled") {
                    srv.insert("disabled".into(), Value::Bool(!enabled));
                }
            }
        }
    }
    let mut out = serde_json::to_string_pretty(&root)?;
    out.push('\n');
    Ok(out)
}

fn update_policy_lists(
    obj: &mut Map<String, Value>,
    allow: &str,
    deny: &str,
    name: &str,
    enabled: bool,
) {
    if enabled {
        edit_list(obj, deny, name, false);
        if let Some(a) = obj.get_mut(allow).and_then(Value::as_array_mut)
            && !a.is_empty()
            && !a.iter().any(|v| v.as_str() == Some(name))
        {
            a.push(Value::String(name.to_owned()));
        }
    } else {
        edit_list(obj, deny, name, true);
    }
}

fn delete_json(content: &str, reg: &McpRegistration, workspace: Option<&Path>) -> Result<String> {
    let mut root: Value =
        serde_json::from_str(content).context("failed to parse JSON MCP configuration")?;
    let deleted = json_path(&root, reg, workspace).is_some_and(|p| {
        walk_map_mut(&mut root, &p[..p.len() - 1]).is_some_and(|m| m.remove(&reg.name).is_some())
    });
    if !deleted {
        bail!(
            "MCP registration `{}` no longer exists in {}",
            reg.selector,
            reg.source.display()
        );
    }
    let root_obj = root
        .as_object_mut()
        .context("JSON root must be an object")?;
    if reg.provider == "gemini"
        && let Some(mcp) = root_obj.get_mut("mcp").and_then(Value::as_object_mut)
    {
        edit_list(mcp, "allowed", &reg.name, false);
        edit_list(mcp, "excluded", &reg.name, false);
    } else if reg.provider == "omp" {
        edit_list(root_obj, "enabledServers", &reg.name, false);
        edit_list(root_obj, "disabledServers", &reg.name, false);
    }
    let mut out = serde_json::to_string_pretty(&root)?;
    out.push('\n');
    Ok(out)
}

fn walk_map_mut<'a>(mut val: &'a mut Value, path: &[String]) -> Option<&'a mut Map<String, Value>> {
    for seg in path {
        val = val.get_mut(seg)?;
    }
    val.as_object_mut()
}

fn json_path(root: &Value, reg: &McpRegistration, workspace: Option<&Path>) -> Option<Vec<String>> {
    let n = reg.name.clone();
    if reg.provider == "claude" && reg.scope == "local" {
        return Some(vec![
            "projects".into(),
            nearest_claude_project(root, workspace?)?,
            "mcpServers".into(),
            n,
        ]);
    }
    if reg.provider == "opencode" {
        return Some(
            if root
                .get("mcp")
                .and_then(|m| m.get("servers"))
                .is_some_and(Value::is_object)
            {
                vec!["mcp".into(), "servers".into(), n]
            } else {
                vec!["mcp".into(), n]
            },
        );
    }
    ["mcpServers", "mcp_servers"]
        .into_iter()
        .find(|k| root.get(*k).is_some())
        .map(|k| vec![k.to_owned(), n])
}

fn edit_list(obj: &mut Map<String, Value>, key: &str, name: &str, add: bool) {
    if add {
        if let Some(arr) = obj
            .entry(key)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            && !arr.iter().any(|v| v.as_str() == Some(name))
        {
            arr.push(Value::String(name.to_owned()));
        }
    } else if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
        arr.retain(|v| v.as_str() != Some(name));
    }
}

fn toml_offset(content: &str, name: &str) -> Option<usize> {
    content.parse::<DocumentMut>().ok()?;
    let mut off = 0;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let b = trimmed.as_bytes();
        if b.first() == Some(&b'[') && b.get(1) != Some(&b'[') {
            let (mut q, mut esc) = (None, false);
            for (i, &ch) in b.iter().enumerate().skip(1) {
                if let Some(qt) = q {
                    if qt == b'"' && ch == b'\\' && !esc {
                        esc = true;
                        continue;
                    }
                    if ch == qt && !esc {
                        q = None;
                    }
                    esc = false;
                } else if ch == b'"' || ch == b'\'' {
                    q = Some(ch);
                } else if ch == b']' {
                    if let Ok(keys) = Key::parse(&trimmed[1..i])
                        && keys.len() == 2
                        && keys[0] == "mcp_servers"
                        && keys[1] == name
                    {
                        return Some(off + line.len() - trimmed.len());
                    }
                    break;
                }
            }
        }
        off += line.len();
    }
    None
}

fn find_json_key_path(content: &str, expected: &[String]) -> Option<usize> {
    struct Frame {
        is_obj: bool,
        path: Vec<String>,
        pending: Option<String>,
    }
    let bytes = content.as_bytes();
    let (mut stack, mut i) = (Vec::<Frame>::new(), 0);
    let check = |stack: &mut [Frame], key: String, end: usize, start: usize| -> Option<usize> {
        let f = stack.last_mut()?;
        if f.is_obj && bytes.get(skip_trivia(bytes, end)) == Some(&b':') {
            if f.path.len() + 1 == expected.len()
                && f.path == expected[..expected.len() - 1]
                && key == expected[expected.len() - 1]
            {
                return Some(start);
            }
            f.pending = Some(key);
        }
        None
    };
    while i < bytes.len() {
        i = skip_trivia(bytes, i);
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'{' | b'[' => {
                let path = stack.last_mut().map_or_else(Vec::new, |p| {
                    let mut out = p.path.clone();
                    if p.is_obj
                        && let Some(k) = p.pending.take()
                    {
                        out.push(k);
                    }
                    out
                });
                stack.push(Frame {
                    is_obj: bytes[i] == b'{',
                    path,
                    pending: None,
                });
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                i += 1;
            }
            b',' => {
                if let Some(f) = stack.last_mut() {
                    f.pending = None;
                }
                i += 1;
            }
            b'"' | b'\'' => {
                let start = i;
                i = quoted_end(bytes, start)?;
                let key = if bytes[start] == b'"' {
                    serde_json::from_str::<String>(&content[start..i]).ok()?
                } else {
                    json5::from_str::<String>(&content[start..i]).ok()?
                };
                if let Some(pos) = check(&mut stack, key, i, start) {
                    return Some(pos);
                }
            }
            b if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') => {
                let start = i;
                i += 1;
                while bytes
                    .get(i)
                    .copied()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'-'))
                {
                    i += 1;
                }
                if let Some(pos) = check(&mut stack, content[start..i].to_owned(), i, start) {
                    return Some(pos);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_trivia(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if bytes.get(i..i + 2) == Some(b"//".as_slice()) {
            i += 2;
            while bytes.get(i).is_some_and(|&b| b != b'\n') {
                i += 1;
            }
        } else if bytes.get(i..i + 2) == Some(b"/*".as_slice()) {
            i += 2;
            while i + 1 < bytes.len() && bytes[i..i + 2] != *b"*/" {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            return i;
        }
    }
}

fn quoted_end(bytes: &[u8], start: usize) -> Option<usize> {
    let q = *bytes.get(start)?;
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = i.saturating_add(2),
            b if b == q => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn yaml_offset(content: &str, expected: &str) -> Option<usize> {
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(content).ok()?;
    let (mut off, mut ext_indent, mut entry_indent) = (0, None, None);
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            off += line.len();
            continue;
        }
        let indent = line.len() - trimmed.len();
        let key = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(trimmed)
            .ok()
            .and_then(|v| v.as_mapping()?.keys().next()?.as_str().map(str::to_owned));
        if let Some(ri) = ext_indent {
            if indent <= ri {
                break;
            }
            if indent == *entry_indent.get_or_insert(indent) && key.as_deref() == Some(expected) {
                return Some(off + indent);
            }
        } else if indent == 0 && key.as_deref() == Some("extensions") {
            ext_indent = Some(indent);
            if trimmed
                .split_once(':')
                .is_some_and(|(_, v)| !v.trim().is_empty())
            {
                return Some(off);
            }
        }
        off += line.len();
    }
    None
}
