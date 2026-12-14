//! Move a Claude Code project store when its directory was renamed.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use super::claude_project_key;
use super::trash::state_dir;

const RECENT_WRITE: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocatePreview {
    pub from_project: PathBuf,
    pub to_project: PathBuf,
    pub source_dir: PathBuf,
    pub destination_dir: PathBuf,
    pub session_files: usize,
    pub bytes: u64,
    pub token: String,
}

pub fn preview_claude_relocation(home: &Path, from: &Path, to: &Path) -> Result<RelocatePreview> {
    let (source_dir, destination_dir, files, bytes, token) = plan(home, from, to)?;
    Ok(RelocatePreview {
        from_project: from.to_path_buf(),
        to_project: to.to_path_buf(),
        source_dir,
        destination_dir,
        session_files: files.len(),
        bytes,
        token,
    })
}

pub fn commit_claude_relocation(
    home: &Path,
    from: &Path,
    to: &Path,
    token: &str,
) -> Result<PathBuf> {
    let (source, dest, files, _, plan_token) = plan(home, from, to)?;
    if plan_token != token {
        bail!("relocation confirmation does not match the current source; preview again");
    }
    let backup = state_dir(home).join("relocations").join(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
            .to_string(),
    );
    copy_tree(&source, &backup.join("original"))?;
    if dest.exists() {
        bail!(
            "Claude project store appeared during relocation: {}",
            dest.display()
        );
    }
    fs::rename(&source, &dest)
        .with_context(|| format!("failed to move {} to {}", source.display(), dest.display()))?;
    for rel in &files {
        rewrite_cwd(&dest.join(rel), from, to)?;
    }
    Ok(backup)
}

fn plan(
    home: &Path,
    from: &Path,
    to: &Path,
) -> Result<(PathBuf, PathBuf, Vec<PathBuf>, u64, String)> {
    if !from.is_absolute() || !to.is_absolute() {
        bail!("Claude relocation paths must be absolute");
    }
    let from_key = claude_project_key(from)
        .with_context(|| format!("cannot encode Claude project path {}", from.display()))?;
    let to_key = claude_project_key(to)
        .with_context(|| format!("cannot encode Claude project path {}", to.display()))?;
    if from_key == to_key {
        bail!(
            "these paths encode to the same Claude project directory `{from_key}`; mena will not guess which project owns it"
        );
    }
    if !to.is_dir() {
        bail!(
            "relocation target is not an existing directory: {}",
            to.display()
        );
    }
    let projects = home.join(".claude/projects");
    let (source, dest) = (projects.join(&from_key), projects.join(&to_key));
    if !source.is_dir() {
        bail!(
            "no Claude project store at {} (encoded from {})",
            source.display(),
            from.display()
        );
    }
    if dest.exists() {
        bail!("Claude project store already exists at {}", dest.display());
    }
    if fs::symlink_metadata(&source)?.file_type().is_symlink() {
        bail!(
            "refusing to relocate symlinked Claude store {}",
            source.display()
        );
    }
    let (files, bytes, newest) = walk_store(&source)?;
    let newest_secs = newest.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let token = format!(
        "{}\n{}\n{}\n{bytes}\n{newest_secs}",
        from.display(),
        to.display(),
        files.len()
    );
    Ok((source, dest, files, bytes, token))
}

fn walk_store(root: &Path) -> Result<(Vec<PathBuf>, u64, SystemTime)> {
    let (mut pending, mut files, mut bytes, mut newest) =
        (vec![root.to_path_buf()], Vec::new(), 0_u64, UNIX_EPOCH);
    let now = SystemTime::now();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                bail!("refusing to relocate symlinked path {}", path.display());
            }
            if meta.is_dir() {
                pending.push(path);
                continue;
            }
            if !meta.is_file() {
                bail!("refusing to relocate non-file {}", path.display());
            }
            let modified = meta.modified()?;
            if now.duration_since(modified).unwrap_or(Duration::ZERO) < RECENT_WRITE {
                bail!(
                    "refusing to relocate {}; it was written in the last minute",
                    path.display()
                );
            }
            bytes = bytes.saturating_add(meta.len());
            newest = newest.max(modified);
            files.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    files.sort();
    Ok((files, bytes, newest))
}

fn rewrite_cwd(path: &Path, from: &Path, to: &Path) -> Result<()> {
    if path.extension().and_then(|e| e.to_str()) != Some("jsonl")
        && path.file_name().and_then(|n| n.to_str()) != Some("sessions-index.json")
    {
        return Ok(());
    }
    let mut reader = BufReader::new(File::open(path)?);
    let (mut out, mut changed, mut line) = (Vec::new(), false, Vec::new());
    let (from_str, to_str) = (from.to_str().unwrap_or_default(), to.display().to_string());
    while {
        line.clear();
        reader.read_until(b'\n', &mut line)? != 0
    } {
        let had_nl = line.last() == Some(&b'\n');
        let slice = if had_nl {
            &line[..line.len() - 1]
        } else {
            &line[..]
        };
        if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(slice)
            && let Some(obj) = val.as_object_mut()
            && ["cwd", "projectPath"].into_iter().fold(false, |acc, k| {
                if obj.get(k).and_then(serde_json::Value::as_str) == Some(from_str)
                    && let Some(slot) = obj.get_mut(k)
                {
                    *slot = serde_json::Value::String(to_str.clone());
                    true
                } else {
                    acc
                }
            })
        {
            changed = true;
            serde_json::to_writer(&mut out, &val)?;
            if had_nl {
                out.push(b'\n');
            }
        } else {
            out.extend_from_slice(&line);
        }
    }
    if changed {
        crate::fs::atomic_write(path, &out)?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!("refusing to back up symlinked path {}", path.display());
        }
        let dest = to.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(&path, &dest)?;
        } else {
            fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
