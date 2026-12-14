//! Provider-neutral discovery and safe handling of agent memory files.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MEMORY_PROVIDERS: &[&str] = &["claude", "codex", "cursor", "gemini", "goose", "omp", "pi"];
const MEMORY_SCOPES: &[&str] = &["user", "project"];
pub const MAX_MEMORY_BYTES: u64 = 1024 * 1024;

const USER_FILES: &[(&str, &str, &str)] = &[
    ("claude", "CLAUDE.md", ".claude/CLAUDE.md"),
    ("codex", "AGENTS.md", ".codex/AGENTS.md"),
    ("codex", "AGENTS.override.md", ".codex/AGENTS.override.md"),
    ("pi", "AGENTS.md", ".pi/agent/AGENTS.md"),
    ("omp", "AGENTS.md", ".omp/agent/AGENTS.md"),
    ("goose", ".goosehints", ".config/goose/.goosehints"),
    ("gemini", "GEMINI.md", ".gemini/GEMINI.md"),
];

const PROJECT_FILES: &[(&str, &str, &str)] = &[
    ("claude", "CLAUDE.md", "CLAUDE.md"),
    ("claude", "CLAUDE.local.md", "CLAUDE.local.md"),
    ("codex", "AGENTS.md", "AGENTS.md"),
    ("codex", "AGENTS.override.md", "AGENTS.override.md"),
    ("goose", ".goosehints", ".goosehints"),
];

/// One discovered agent memory file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFile {
    pub name: String,
    pub provider: String,
    pub scope: String,
    pub path: PathBuf,
    pub location: String,
    pub size_bytes: u64,
}

/// Detailed view of one memory file, including its bounded content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDetail {
    #[serde(flatten)]
    pub file: MemoryFile,
    pub content: String,
}

/// A catalog of discovered agent memory files across providers and scopes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MemoryCatalog {
    files: Vec<MemoryFile>,
    roots: Vec<PathBuf>,
}

impl MemoryCatalog {
    /// Discover memory files in standard provider locations.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace directory cannot be resolved.
    pub fn scan(home_dir: Option<&Path>, workspace_dir: Option<&Path>) -> Result<Self> {
        let mut cat = Self::default();
        if let Some(home) = home_dir {
            for &(p, n, rel) in USER_FILES {
                cat.push_file(p, "user", n, &home.join(rel));
            }
            cat.push_directory(
                "codex",
                "user",
                "memories",
                &home.join(".codex/memories"),
                "md",
            );
            if let Some(ws) = workspace_dir
                && !ws.to_string_lossy().contains('-')
            {
                let enc = ws.to_string_lossy().replace('/', "-");
                cat.push_directory(
                    "claude",
                    "project",
                    "memory",
                    &home.join(".claude/projects").join(enc).join("memory"),
                    "md",
                );
            }
        }
        if let Some(ws) = workspace_dir {
            for &(p, n, rel) in PROJECT_FILES {
                cat.push_file(p, "project", n, &ws.join(rel));
            }
            cat.push_directory(
                "cursor",
                "project",
                "rules",
                &ws.join(".cursor/rules"),
                "mdc",
            );
        }
        Ok(cat)
    }

    #[must_use]
    pub fn files(&self) -> &[MemoryFile] {
        &self.files
    }

    /// Filter the catalog by optional provider and scope strings.
    ///
    /// # Errors
    ///
    /// Returns an actionable error when either filter is unsupported.
    pub fn filter(&self, provider: Option<&str>, scope: Option<&str>) -> Result<Vec<MemoryFile>> {
        crate::ui::validate_filter("memory", "provider", provider, MEMORY_PROVIDERS, true)?;
        crate::ui::validate_filter("memory", "scope", scope, MEMORY_SCOPES, true)?;
        Ok(self.matching(provider, scope).cloned().collect())
    }

    /// Inspect one uniquely identified memory file (`name` or `provider:scope:name`).
    ///
    /// # Errors
    ///
    /// Returns an error when missing, ambiguous, or unreadable within bounds.
    pub fn inspect(
        &self,
        name: &str,
        provider: Option<&str>,
        scope: Option<&str>,
    ) -> Result<MemoryDetail> {
        let file = self.resolve(name, provider, scope)?;
        let content = self.read(&file.path)?;
        Ok(MemoryDetail { file, content })
    }

    /// Resolve one uniquely identified memory file without reading it.
    ///
    /// # Errors
    ///
    /// Returns an error when missing or ambiguous across providers/scopes.
    pub fn resolve(
        &self,
        name: &str,
        provider: Option<&str>,
        scope: Option<&str>,
    ) -> Result<MemoryFile> {
        crate::ui::validate_filter("memory", "provider", provider, MEMORY_PROVIDERS, true)?;
        crate::ui::validate_filter("memory", "scope", scope, MEMORY_SCOPES, true)?;
        let mut parts = name.splitn(4, ':');
        let (name, np, ns) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(p), Some(s), Some(n), None) => (n, Some(p), Some(s)),
            _ => (name, None, None),
        };
        let matches: Vec<_> = self
            .matching(np.or(provider), ns.or(scope))
            .filter(|f| f.name.eq_ignore_ascii_case(name))
            .collect();
        let file = matches
            .first()
            .copied()
            .with_context(|| format!("memory file `{name}` not found"))?;
        if matches.len() > 1 {
            let choices = matches
                .iter()
                .map(|f| format!("{}:{}:{}", f.provider, f.scope, f.name))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "memory file `{name}` is ambiguous ({choices}); narrow it with --provider and/or --scope"
            );
        }
        Ok(file.clone())
    }

    /// Read one cataloged file after re-validating root containment.
    ///
    /// # Errors
    ///
    /// Fails closed when escaping provider roots, symlinked, or oversized.
    pub fn read(&self, path: &Path) -> Result<String> {
        self.validate(path)?;
        let meta = fs::symlink_metadata(path)
            .with_context(|| format!("failed to inspect {}", path.display()))?;
        if meta.file_type().is_symlink() {
            bail!("refusing to read symlinked memory file {}", path.display());
        }
        if !meta.is_file() {
            bail!("memory entry {} is not a regular file", path.display());
        }
        if meta.len() > MAX_MEMORY_BYTES {
            bail!(
                "memory file {} is {} bytes; mena refuses to read files over {} bytes",
                path.display(),
                meta.len(),
                MAX_MEMORY_BYTES
            );
        }
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))
    }

    /// Delete one cataloged file after re-validating root containment.
    ///
    /// # Errors
    ///
    /// Fails closed when escaping provider roots or not a regular file.
    pub fn delete(&self, path: &Path) -> Result<PathBuf> {
        let canonical = self.validate(path)?;
        let meta = fs::symlink_metadata(&canonical)
            .with_context(|| format!("failed to inspect {}", canonical.display()))?;
        if !meta.is_file() {
            bail!(
                "refusing to delete {}: not a regular file",
                canonical.display()
            );
        }
        fs::remove_file(&canonical)
            .with_context(|| format!("failed to delete {}", canonical.display()))?;
        Ok(canonical)
    }

    fn validate(&self, path: &Path) -> Result<PathBuf> {
        let canonical = path
            .canonicalize()
            .with_context(|| format!("failed to resolve memory file {}", path.display()))?;
        let contained = self
            .roots
            .iter()
            .any(|r| r.canonicalize().is_ok_and(|cr| canonical.starts_with(cr)));
        if !contained {
            bail!(
                "refusing to touch memory file {} outside provider-owned roots",
                path.display()
            );
        }
        Ok(canonical)
    }

    fn push_file(&mut self, provider: &str, scope: &str, name: &str, path: &Path) {
        if let Ok(meta) = fs::metadata(path)
            && meta.is_file()
        {
            self.push_entry(provider, scope, name, path, meta.len());
        }
    }

    fn push_entry(
        &mut self,
        provider: &str,
        scope: &str,
        name: &str,
        path: &Path,
        size_bytes: u64,
    ) {
        let root = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        if !self.roots.contains(&root) {
            self.roots.push(root);
        }
        let location = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or(".")
            .to_owned();
        self.files.push(MemoryFile {
            name: name.to_owned(),
            provider: provider.to_owned(),
            scope: scope.to_owned(),
            path: path.to_path_buf(),
            location,
            size_bytes,
        });
    }

    fn push_directory(&mut self, provider: &str, scope: &str, label: &str, dir: &Path, ext: &str) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut files: Vec<_> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                let is_file = match e.file_type() {
                    Ok(ft) if !ft.is_symlink() => ft.is_file(),
                    _ => p.is_file(),
                };
                (is_file
                    && p.extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case(ext)))
                .then_some(p)
            })
            .collect();
        files.sort();
        for p in files {
            if let Some(n) = p.file_name().and_then(|s| s.to_str()) {
                let sz = fs::metadata(&p).map_or(0, |m| m.len());
                self.push_entry(provider, scope, &format!("{label}/{n}"), &p, sz);
            }
        }
    }

    fn matching<'a>(
        &'a self,
        provider: Option<&'a str>,
        scope: Option<&'a str>,
    ) -> impl Iterator<Item = &'a MemoryFile> {
        self.files.iter().filter(move |f| {
            provider.is_none_or(|v| f.provider.eq_ignore_ascii_case(v))
                && scope.is_none_or(|v| f.scope.eq_ignore_ascii_case(v))
        })
    }
}

#[cfg(test)]
mod tests;
