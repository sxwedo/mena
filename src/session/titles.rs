//! Mena-owned display-title overlays for cataloged sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::AgentSession;

const OVERLAY_FILE: &str = "session-titles.toml";
const MAX_TITLE_CHARS: usize = 120;

#[derive(Debug, Default, Serialize, Deserialize)]
struct TitleFile {
    #[serde(default)]
    titles: BTreeMap<String, String>,
}

pub(super) fn path_for(home: &Path) -> PathBuf {
    if dirs::home_dir().is_some_and(|h| super::paths_equivalent(&h, home)) {
        crate::settings::config_dir().join(OVERLAY_FILE)
    } else {
        home.join(".config/mena").join(OVERLAY_FILE)
    }
}

pub(super) fn load(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = match fs::read_to_string(path) {
        Ok(c) if c.trim().is_empty() => return Ok(BTreeMap::new()),
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    };
    let parsed: TitleFile =
        toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(parsed
        .titles
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .collect())
}

pub(super) fn apply(sessions: &mut [AgentSession], overlay: &BTreeMap<String, String>) {
    if overlay.is_empty() {
        return;
    }
    for s in sessions {
        if let Some(t) = overlay.get(&s.target()) {
            s.title = Some(t.clone());
        }
    }
}

pub(super) fn normalize(title: &str) -> Result<Option<String>> {
    let norm = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return Ok(None);
    }
    if norm.chars().count() > MAX_TITLE_CHARS {
        bail!("session title must be at most {MAX_TITLE_CHARS} characters");
    }
    Ok(Some(norm))
}

pub(super) fn put(path: &Path, target: &str, title: Option<String>) -> Result<()> {
    let mut titles = load(path)?;
    match title {
        Some(t) => {
            titles.insert(target.to_owned(), t);
        }
        None => {
            titles.remove(target);
        }
    }
    persist(path, &titles)
}

fn persist(path: &Path, titles: &BTreeMap<String, String>) -> Result<()> {
    if titles.is_empty() {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        };
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let rendered = toml::to_string_pretty(&TitleFile {
        titles: titles.clone(),
    })?;
    if path.exists() || !crate::fs::atomic_create_private(path, rendered.as_bytes())? {
        crate::fs::atomic_write(path, rendered.as_bytes())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
