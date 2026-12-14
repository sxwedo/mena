//! Move provider session files aside so `mena ss restore` can put them back.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::titles;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrashedSession {
    pub entry: String,
    pub target: String,
    pub provider: String,
    pub id: String,
    pub files: usize,
    pub cursor_rows: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    target: String,
    provider: String,
    id: String,
    moved: Vec<Moved>,
    #[serde(default)]
    cursor_rows: Vec<CursorRow>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Moved {
    from: PathBuf,
    stored: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CursorRow {
    pub database: PathBuf,
    pub table: String,
    pub key: String,
    #[serde(default)]
    pub columns: BTreeMap<String, SqliteValue>,
}

pub(super) struct TrashBatch {
    dir: PathBuf,
    provider: String,
    id: String,
    moved: Vec<Moved>,
    cursor_rows: Vec<CursorRow>,
    next: usize,
    written: bool,
}

impl TrashBatch {
    pub(super) fn create(home: &Path, provider: &str, id: &str) -> Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let dir = state_dir(home)
            .join("trash/sessions")
            .join(format!("{stamp}-{provider}-{id}"));
        if dir.exists() {
            bail!("trash entry already exists: {}", dir.display());
        }
        fs::create_dir_all(dir.join("files"))
            .with_context(|| format!("failed to create trash directory {}", dir.display()))?;
        Ok(Self {
            dir,
            provider: provider.to_owned(),
            id: id.to_owned(),
            moved: Vec::new(),
            cursor_rows: Vec::new(),
            next: 0,
            written: false,
        })
    }

    pub(super) fn keep_file(&mut self, path: &Path) -> Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("failed to inspect session artifact {}", path.display())
                });
            }
        };
        if meta.is_dir() && !meta.file_type().is_symlink() {
            bail!(
                "refusing to trash directory {} as a single file",
                path.display()
            );
        }
        let stored = format!("files/{:04}", self.next);
        self.next += 1;
        let dest = self.dir.join(&stored);
        match fs::rename(path, &dest) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                if meta.file_type().is_symlink() {
                    #[cfg(unix)]
                    {
                        std::os::unix::fs::symlink(fs::read_link(path)?, &dest)?;
                        fs::remove_file(path)?;
                    }
                    #[cfg(not(unix))]
                    return Err(e).with_context(|| {
                        format!(
                            "failed to move {} into trash {}",
                            path.display(),
                            dest.display()
                        )
                    });
                } else {
                    fs::copy(path, &dest)?;
                    fs::remove_file(path)?;
                }
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "failed to move {} into trash {}",
                        path.display(),
                        dest.display()
                    )
                });
            }
        }
        self.moved.push(Moved {
            from: path.to_path_buf(),
            stored,
        });
        Ok(())
    }

    pub(super) fn push_cursor_row(&mut self, row: CursorRow) {
        self.cursor_rows.push(row);
    }

    fn write_manifest(&mut self) -> Result<()> {
        if self.written {
            return Ok(());
        }
        let manifest = Manifest {
            target: format!("{}:{}", self.provider, self.id),
            provider: self.provider.clone(),
            id: self.id.clone(),
            moved: self.moved.clone(),
            cursor_rows: self.cursor_rows.clone(),
        };
        let path = self.dir.join("session.json");
        if !crate::fs::atomic_create_private(&path, &serde_json::to_vec_pretty(&manifest)?)? {
            bail!("trash manifest already exists: {}", path.display());
        }
        self.written = true;
        Ok(())
    }
}

impl Drop for TrashBatch {
    fn drop(&mut self) {
        if self.written {
            return;
        }
        if self.moved.is_empty() && self.cursor_rows.is_empty() {
            let _ = fs::remove_dir_all(&self.dir);
        } else {
            let _ = self.write_manifest();
        }
    }
}

pub(super) fn finish(mut batch: TrashBatch) -> Result<()> {
    if batch.moved.is_empty() && batch.cursor_rows.is_empty() {
        let _ = fs::remove_dir_all(&batch.dir);
        batch.written = true;
        return Ok(());
    }
    batch.write_manifest()
}

pub fn list_trashed_sessions(home: &Path) -> Result<Vec<TrashedSession>> {
    let mut list: Vec<_> = trash_entries(home)?
        .into_iter()
        .map(|(entry, _, m)| TrashedSession {
            entry,
            target: m.target,
            provider: m.provider,
            id: m.id,
            files: m.moved.len(),
            cursor_rows: m.cursor_rows.len(),
        })
        .collect();
    list.sort_by(|a, b| b.entry.cmp(&a.entry));
    Ok(list)
}

pub fn restore_session(home: &Path, target: &str) -> Result<String> {
    let mut matches: Vec<_> = trash_entries(home)?
        .into_iter()
        .filter(|(n, _, m)| n == target || m.target == target || m.id == target)
        .collect();
    let (_, entry, manifest) = match matches.len() {
        0 => bail!("no trashed session matches {target}"),
        1 => matches.remove(0),
        _ => bail!("trashed session `{target}` is ambiguous; pass the trash directory name"),
    };
    for m in &manifest.moved {
        if m.from.exists() {
            bail!(
                "refusing to restore {} over existing {}",
                manifest.target,
                m.from.display()
            );
        }
    }
    for m in &manifest.moved {
        if let Some(p) = m.from.parent() {
            fs::create_dir_all(p).with_context(|| format!("failed to recreate {}", p.display()))?;
        }
        fs::rename(entry.join(&m.stored), &m.from)?;
    }
    restore_cursor_rows(&manifest.cursor_rows)?;
    fs::remove_dir_all(&entry)?;
    Ok(manifest.target)
}

pub(super) fn state_dir(home: &Path) -> PathBuf {
    titles::path_for(home)
        .parent()
        .unwrap_or(home)
        .to_path_buf()
}

fn trash_entries(home: &Path) -> Result<Vec<(String, PathBuf, Manifest)>> {
    let root = state_dir(home).join("trash/sessions");
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in entries {
        let e = e?;
        let p = e.path();
        if p.is_dir()
            && let Ok(text) = fs::read_to_string(p.join("session.json"))
            && let Ok(m) = serde_json::from_str::<Manifest>(&text)
        {
            out.push((e.file_name().to_string_lossy().into_owned(), p, m));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum SqliteValue {
    Null,
    Integer(i64),
    Real(u64),
    Text(String),
    Blob(String),
}

impl SqliteValue {
    pub(super) fn capture(value: rusqlite::types::ValueRef<'_>) -> Result<Self> {
        use rusqlite::types::ValueRef;
        Ok(match value {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(v) => Self::Integer(v),
            ValueRef::Real(v) => Self::Real(v.to_bits()),
            ValueRef::Text(v) => Self::Text(std::str::from_utf8(v)?.to_owned()),
            ValueRef::Blob(v) => Self::Blob(encode_hex(v)),
        })
    }
    fn restore(&self) -> Result<rusqlite::types::Value> {
        use rusqlite::types::Value;
        Ok(match self {
            Self::Null => Value::Null,
            Self::Integer(v) => Value::Integer(*v),
            Self::Real(v) => Value::Real(f64::from_bits(*v)),
            Self::Text(v) => Value::Text(v.clone()),
            Self::Blob(v) => {
                if !v.len().is_multiple_of(2) {
                    bail!("odd hex");
                }
                Value::Blob(
                    v.as_bytes()
                        .chunks_exact(2)
                        .map(|p| Ok((super::hex_value(p[0])? << 4) | super::hex_value(p[1])?))
                        .collect::<Result<_>>()?,
                )
            }
        })
    }
}

fn restore_cursor_rows(rows: &[CursorRow]) -> Result<()> {
    let mut dbs = BTreeMap::<&Path, Vec<&CursorRow>>::new();
    for r in rows {
        dbs.entry(&r.database).or_default().push(r);
    }
    for (db, rows) in dbs {
        let mut conn = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let tx = conn.transaction()?;
        for row in rows {
            if !matches!(
                row.table.as_str(),
                "composerHeaders"
                    | "cursorDiskKV"
                    | "ItemTable"
                    | "conversation_summaries"
                    | "conversation_parents"
            ) {
                bail!("refusing to restore unknown Cursor table {}", row.table);
            }
            if row.columns.is_empty() {
                bail!("trash row {}:{} has no column snapshot", row.table, row.key);
            }
            let cols = row
                .columns
                .iter()
                .map(|(k, v)| Ok((k.clone(), v.restore()?)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            let names = cols
                .keys()
                .map(|n| format!("\"{}\"", n.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ");
            let placeholders = vec!["?"; cols.len()].join(", ");
            tx.execute(
                &format!(
                    "INSERT INTO {} ({names}) VALUES ({placeholders})",
                    row.table
                ),
                rusqlite::params_from_iter(cols.values()),
            )
            .with_context(|| {
                format!(
                    "cannot restore {}:{}; an existing row is never overwritten",
                    row.table, row.key
                )
            })?;
        }
        tx.commit()?;
    }
    Ok(())
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
