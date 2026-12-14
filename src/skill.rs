use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const SKILL_PROVIDERS: &[&str] = &[
    "agents", "claude", "codex", "cursor", "gemini", "omp", "opencode", "pi",
];
const SKILL_SCOPES: &[&str] = &["global", "workspace"];
const MAX_DIRECTORY_ENTRIES: usize = 10_000;
const MAX_SKILL_BYTES: u64 = 8 * 1_024 * 1_024;
const HEADER_PREFIX_BYTES: usize = 8 * 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DiscoveredProvider {
    Agents,
    Claude,
    Codex,
    Cursor,
    Gemini,
    OpenCode,
    Omp,
    Pi,
}

impl DiscoveredProvider {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
            Self::OpenCode => "opencode",
            Self::Omp => "omp",
            Self::Pi => "pi",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DiscoveredScope {
    Global,
    Workspace,
}

impl DiscoveredScope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
        }
    }
}

pub struct DiscoveredSkillFile {
    pub name: String,
    pub provider: DiscoveredProvider,
    pub scope: DiscoveredScope,
    pub path: PathBuf,
    pub root: PathBuf,
    pub location: String,
    pub is_symlink: bool,
    pub children: Vec<SkillChildItem>,
}

/// Frontmatter metadata extracted from a Markdown skill file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub triggers: Vec<String>,
    pub extra: BTreeMap<String, String>,
}

/// High-level representation of an Agent Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSkill {
    pub name: String,
    pub provider: String,
    pub scope: String,
    pub path: PathBuf,
    pub location: String,
    pub is_symlink: bool,
    pub description: Option<String>,
    pub triggers: Vec<String>,
    pub valid: bool,
    pub children: Vec<SkillChildItem>,
}

/// A non-SKILL.md item inside a skill directory (sub-file or sub-directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillChildItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Detailed inspection view of one Agent Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDetail {
    #[serde(flatten)]
    pub skill: AgentSkill,
    pub content: String,
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub detail: SkillDetail,
    pub children: Vec<SkillChildItem>,
}

const GLOBAL_TARGETS: &[(&str, DiscoveredProvider)] = &[
    (".claude/skills", DiscoveredProvider::Claude),
    (".agents/skills", DiscoveredProvider::Agents),
    (".config/opencode/skills", DiscoveredProvider::OpenCode),
    (".codex/skills", DiscoveredProvider::Codex),
    (".cursor/skills", DiscoveredProvider::Cursor),
    (".pi/agent/skills", DiscoveredProvider::Pi),
    (".omp/agent/skills", DiscoveredProvider::Omp),
    (".gemini/skills", DiscoveredProvider::Gemini),
];

const WORKSPACE_TARGETS: &[(&str, DiscoveredProvider)] = &[
    (".claude/skills", DiscoveredProvider::Claude),
    (".agents/skills", DiscoveredProvider::Agents),
    (".opencode/skills", DiscoveredProvider::OpenCode),
    (".codex/skills", DiscoveredProvider::Codex),
    (".cursor/skills", DiscoveredProvider::Cursor),
];

/// A catalog of discovered skills across all providers and scopes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkillCatalog {
    skills: Vec<AgentSkill>,
    roots: BTreeMap<PathBuf, PathBuf>,
}

impl SkillCatalog {
    /// Discover all skills in standard locations.
    ///
    /// # Errors
    ///
    /// Returns an error if cataloging fails.
    pub fn scan(home_dir: Option<&Path>, workspace_dir: Option<&Path>) -> Result<Self> {
        let mut files = Vec::new();
        for (base, targets, scope) in [
            (home_dir, GLOBAL_TARGETS, DiscoveredScope::Global),
            (workspace_dir, WORKSPACE_TARGETS, DiscoveredScope::Workspace),
        ] {
            if let Some(dir) = base {
                for &(rel, provider) in targets {
                    scan_skill_root(&dir.join(rel), provider, scope, home_dir, &mut files)?;
                }
            }
        }
        files.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.provider.cmp(&b.provider))
        });
        files.dedup_by(|l, r| l.provider == r.provider && l.scope == r.scope && l.path == r.path);

        let summaries = crate::fs::par_map(&files, 16, 8, |f| parse_skill_summary(&f.path));
        let (mut skills, mut roots) = (Vec::with_capacity(files.len()), BTreeMap::new());
        for (f, summary) in files.into_iter().zip(summaries) {
            let (description, triggers, valid) = summary.map_or_else(
                |_| (None, Vec::new(), false),
                |fm| (fm.description.or(fm.name), fm.triggers, true),
            );
            roots.insert(f.path.clone(), f.root);
            skills.push(AgentSkill {
                name: f.name,
                provider: f.provider.as_str().to_owned(),
                scope: f.scope.as_str().to_owned(),
                path: f.path,
                location: f.location,
                is_symlink: f.is_symlink,
                description,
                triggers,
                valid,
                children: f.children,
            });
        }
        Ok(Self { skills, roots })
    }

    #[must_use]
    pub fn skills(&self) -> &[AgentSkill] {
        &self.skills
    }

    /// Filter catalog by optional provider and scope strings.
    ///
    /// # Errors
    ///
    /// Returns an actionable error when either filter is unsupported.
    pub fn filter(&self, provider: Option<&str>, scope: Option<&str>) -> Result<Vec<AgentSkill>> {
        crate::ui::validate_filter("skill", "provider", provider, SKILL_PROVIDERS, true)?;
        crate::ui::validate_filter("skill", "scope", scope, SKILL_SCOPES, true)?;
        Ok(self.matching(provider, scope).cloned().collect())
    }

    /// Inspect one uniquely identified skill.
    ///
    /// # Errors
    ///
    /// Returns an actionable error when no skill matches, when the name is
    /// ambiguous across providers/scopes, or when its entrypoint cannot be read.
    pub fn inspect(
        &self,
        name: &str,
        provider: Option<&str>,
        scope: Option<&str>,
    ) -> Result<SkillDetail> {
        crate::ui::validate_filter("skill", "provider", provider, SKILL_PROVIDERS, true)?;
        crate::ui::validate_filter("skill", "scope", scope, SKILL_SCOPES, true)?;
        let matches: Vec<_> = self
            .matching(provider, scope)
            .filter(|s| s.name.eq_ignore_ascii_case(name))
            .collect();
        let skill = matches
            .first()
            .copied()
            .with_context(|| format!("skill `{name}` not found"))?;
        if matches.len() > 1 {
            let choices = matches
                .iter()
                .map(|s| format!("{}:{}:{}", s.provider, s.scope, s.name))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "skill `{name}` is ambiguous ({choices}); narrow it with --provider and/or --scope"
            );
        }
        Ok(self.entry(skill, &skill.path)?.detail)
    }

    /// Load an entry (`SKILL.md`, child file, or directory) from within this skill's canonical root.
    ///
    /// # Errors
    ///
    /// Fails closed if the entry escapes the canonical skill root or exceeds size/entry bounds.
    pub fn entry(&self, skill: &AgentSkill, path: &Path) -> Result<SkillEntry> {
        let catalog_skill = self
            .skills
            .iter()
            .find(|c| {
                c.path == skill.path && c.provider == skill.provider && c.scope == skill.scope
            })
            .context("refusing to read an entry for a skill outside this catalog")?;
        let root = self
            .roots
            .get(&catalog_skill.path)
            .context("skill catalog is missing its storage root")?;
        validate_entry_path(root, path)?;

        if path.is_dir() {
            let children = read_skill_children(path)?;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("skill directory")
                .to_owned();
            return Ok(SkillEntry {
                detail: child_detail(catalog_skill, path, name, "[ directory ]".to_owned(), true),
                children,
            });
        }
        let content = read_skill_text(path)?;
        if path == catalog_skill.path {
            let fm = parse_frontmatter(&content);
            return Ok(SkillEntry {
                detail: SkillDetail {
                    skill: catalog_skill.clone(),
                    content,
                    extra: fm.extra,
                },
                children: Vec::new(),
            });
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill file")
            .to_owned();
        Ok(SkillEntry {
            detail: child_detail(catalog_skill, path, name, content, false),
            children: Vec::new(),
        })
    }

    fn matching<'a>(
        &'a self,
        provider: Option<&'a str>,
        scope: Option<&'a str>,
    ) -> impl Iterator<Item = &'a AgentSkill> {
        self.skills.iter().filter(move |s| {
            provider.is_none_or(|v| s.provider.eq_ignore_ascii_case(v))
                && scope.is_none_or(|v| s.scope.eq_ignore_ascii_case(v))
        })
    }
}

pub fn scan_skill_root(
    root: &Path,
    provider: DiscoveredProvider,
    scope: DiscoveredScope,
    home_dir: Option<&Path>,
    out: &mut Vec<DiscoveredSkillFile>,
) -> Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound || !root.is_dir() => return Ok(()),
        Err(e) => {
            return Err(e).with_context(|| format!("failed to read skill root {}", root.display()));
        }
    };
    let location = home_dir
        .and_then(|h| {
            root.to_string_lossy()
                .strip_prefix(&*h.to_string_lossy())
                .map(|s| format!("~{s}"))
        })
        .unwrap_or_else(|| root.display().to_string());

    for (index, entry) in entries.enumerate() {
        if index == MAX_DIRECTORY_ENTRIES {
            bail!(
                "skill root {} exceeds the {MAX_DIRECTORY_ENTRIES} entry limit",
                root.display()
            );
        }
        let entry =
            entry.with_context(|| format!("failed to read an entry in {}", root.display()))?;
        let path = entry.path();
        let ft = entry.file_type();
        let is_symlink = ft.as_ref().is_ok_and(fs::FileType::is_symlink);
        let (is_file, is_dir) = match ft {
            Ok(t) if !t.is_symlink() => (t.is_file(), t.is_dir()),
            _ => fs::metadata(&path).map_or((false, false), |m| (m.is_file(), m.is_dir())),
        };
        if is_file {
            if path.extension().is_some_and(|e| e == "md")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                out.push(DiscoveredSkillFile {
                    name: stem.to_owned(),
                    provider,
                    scope,
                    root: path.clone(),
                    path,
                    location: location.clone(),
                    is_symlink,
                    children: Vec::new(),
                });
            }
        } else if is_dir
            && let Some(name) = path.file_name().and_then(|s| s.to_str())
            && let Some((skill_path, file_symlink)) = ["SKILL.md", "skill.md", "README.md"]
                .into_iter()
                .map(|n| path.join(n))
                .find_map(|cand| {
                    let meta = fs::symlink_metadata(&cand).ok()?;
                    let sl = meta.file_type().is_symlink();
                    let ok = if sl { cand.is_file() } else { meta.is_file() };
                    ok.then_some((cand, sl))
                })
        {
            out.push(DiscoveredSkillFile {
                name: name.to_owned(),
                provider,
                scope,
                path: skill_path,
                root: path.clone(),
                location: location.clone(),
                is_symlink: is_symlink || file_symlink,
                children: read_skill_children(&path)?,
            });
        }
    }
    Ok(())
}

fn read_skill_children(directory: &Path) -> Result<Vec<SkillChildItem>> {
    let entries = fs::read_dir(directory)
        .with_context(|| format!("failed to read skill directory {}", directory.display()))?;
    let mut children = Vec::new();
    for entry in entries {
        if children.len() == MAX_DIRECTORY_ENTRIES {
            bail!(
                "skill directory {} exceeds the {MAX_DIRECTORY_ENTRIES} entry limit",
                directory.display()
            );
        }
        let entry =
            entry.with_context(|| format!("failed to read an entry in {}", directory.display()))?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_dir = entry
            .file_type()
            .ok()
            .filter(|ft| !ft.is_symlink())
            .map_or_else(|| path.is_dir(), |ft| ft.is_dir());
        children.push(SkillChildItem {
            name: name.to_owned(),
            is_dir,
            path,
        });
    }
    children.sort_by(|l, r| r.is_dir.cmp(&l.is_dir).then_with(|| l.name.cmp(&r.name)));
    Ok(children)
}

fn parse_skill_summary(path: &Path) -> Result<SkillFrontmatter> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open skill file {}", path.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("failed to inspect skill file {}", path.display()))?
        .len();
    if len > MAX_SKILL_BYTES {
        bail!(
            "skill file {} exceeds the {} MiB preview limit",
            path.display(),
            MAX_SKILL_BYTES / 1_024 / 1_024
        );
    }
    if len <= HEADER_PREFIX_BYTES as u64 {
        return Ok(parse_frontmatter(&read_skill_text(path)?));
    }
    let mut buf = [0_u8; HEADER_PREFIX_BYTES];
    let mut read = 0;
    while read < buf.len() {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("failed to read skill file {}", path.display()));
            }
        }
    }
    while read > 0 && (buf[read - 1] & 0b1100_0000) == 0b1000_0000 {
        read -= 1;
    }
    if read > 0 && (buf[read - 1] & 0b1000_0000) != 0 {
        read -= 1;
    }
    let prefix = std::str::from_utf8(&buf[..read])
        .with_context(|| format!("skill file {} is not valid UTF-8", path.display()))?;
    let fm = parse_frontmatter(prefix);
    let mut lines = prefix.lines();
    let starts_fm = lines.next().is_some_and(|l| l.trim() == "---");
    let closed = starts_fm && lines.any(|l| l.trim() == "---");
    if (!starts_fm && fm.description.is_some()) || closed {
        return Ok(fm);
    }
    Ok(parse_frontmatter(&read_skill_text(path)?))
}

fn read_skill_text(path: &Path) -> Result<String> {
    let file = File::open(path)
        .with_context(|| format!("failed to open skill file {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_SKILL_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read skill file {}", path.display()))?;
    if bytes.len() as u64 > MAX_SKILL_BYTES {
        bail!(
            "skill file {} exceeds the {} MiB preview limit",
            path.display(),
            MAX_SKILL_BYTES / 1_024 / 1_024
        );
    }
    String::from_utf8(bytes)
        .with_context(|| format!("skill file {} is not valid UTF-8", path.display()))
}

/// Parse frontmatter key-value pairs bounded by `---` lines.
#[must_use]
pub fn parse_frontmatter(content: &str) -> SkillFrontmatter {
    let mut fm = SkillFrontmatter::default();
    let lines: Vec<&str> = content.lines().collect();
    let fm_end = lines
        .first()
        .is_some_and(|l| l.trim() == "---")
        .then(|| {
            lines
                .iter()
                .enumerate()
                .skip(1)
                .find_map(|(i, l)| (l.trim() == "---").then_some(i))
        })
        .flatten();
    if let Some(end) = fm_end {
        let mut cur_key: Option<String> = None;
        for line in &lines[1..end] {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let indent = line.starts_with("  ") || line.starts_with('\t');
            if !indent && let Some((k, v)) = line.split_once(':') {
                let k = k.trim().to_lowercase();
                let v = v
                    .trim()
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| {
                        v.trim()
                            .strip_prefix('\'')
                            .and_then(|s| s.strip_suffix('\''))
                    })
                    .unwrap_or_else(|| v.trim());
                cur_key = Some(k.clone());
                if !v.is_empty() && v != ">" && v != "|" {
                    assign_kv(&mut fm, &k, v, false);
                }
            } else if let Some(k) = &cur_key {
                assign_kv(&mut fm, k, t.strip_prefix("- ").unwrap_or(t), true);
            }
        }
    }
    if fm.description.is_none() {
        fm.description = lines[fm_end.map_or(0, |i| i + 1)..]
            .iter()
            .map(|l| l.trim())
            .find(|t| !t.is_empty() && !t.starts_with('#') && *t != "---")
            .map(str::to_owned);
    }
    fm
}

fn assign_kv(fm: &mut SkillFrontmatter, key: &str, value: &str, append: bool) {
    let push_space = |slot: &mut Option<String>, check_marker: bool| {
        if append
            && let Some(s) = slot
            && (!check_marker || (!s.is_empty() && s != ">" && s != "|"))
        {
            s.push(' ');
            s.push_str(value);
        } else {
            *slot = Some(value.to_owned());
        }
    };
    match key {
        "name" => push_space(&mut fm.name, false),
        "description" | "desc" => push_space(&mut fm.description, true),
        "trigger" | "triggers" => {
            let parts = value
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if append {
                fm.triggers.extend(parts);
            } else {
                fm.triggers = parts.collect();
            }
        }
        _ => {
            if append && let Some(s) = fm.extra.get_mut(key) {
                s.push(' ');
                s.push_str(value);
            } else {
                fm.extra.insert(key.to_owned(), value.to_owned());
            }
        }
    }
}

fn validate_entry_path(root: &Path, path: &Path) -> Result<()> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("failed to resolve skill root {}", root.display()))?;
    let canonical_path = path
        .canonicalize()
        .with_context(|| format!("failed to resolve skill entry {}", path.display()))?;
    if canonical_path != canonical_root && !canonical_path.starts_with(&canonical_root) {
        bail!(
            "refusing to read skill entry {} outside {}",
            path.display(),
            root.display()
        );
    }
    Ok(())
}

fn child_detail(
    skill: &AgentSkill,
    path: &Path,
    name: String,
    content: String,
    is_directory: bool,
) -> SkillDetail {
    SkillDetail {
        skill: AgentSkill {
            name,
            provider: skill.provider.clone(),
            scope: skill.scope.clone(),
            path: path.to_path_buf(),
            location: skill.location.clone(),
            is_symlink: path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink()),
            description: is_directory.then_some("Directory".to_owned()),
            triggers: Vec::new(),
            valid: true,
            children: Vec::new(),
        },
        content,
        extra: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests;
