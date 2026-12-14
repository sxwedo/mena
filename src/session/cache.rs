//! Zero-dependency binary metadata and directory-mtime cache for sessions.

use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAGIC: &[u8; 5] = b"MENA\x03";
const MAX_CACHE_BYTES: u64 = 64 * 1_024 * 1_024;
const MAX_ENTRIES: usize = 500_000;
const MAX_STR_BYTES: usize = 1_024 * 1_024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedSessionFields {
    pub id: String,
    pub title: Option<String>,
    pub project: Option<PathBuf>,
    pub started_at: Option<String>,
    pub updated_at: u64,
    pub is_subagent: bool,
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFileEntry {
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
    pub size: u64,
    pub session: Option<CachedSessionFields>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedDirEntry {
    pub mtime_ns: u128,
    pub subdirs: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SqliteFingerprint {
    pub path: PathBuf,
    pub db_mtime_ns: u128,
    pub db_size: u64,
    pub wal_mtime_ns: u128,
    pub wal_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CursorCacheKey {
    pub fp: SqliteFingerprint,
    pub include_empty: bool,
    pub include_archived: bool,
}

#[derive(Debug, Default)]
pub struct CacheDelta {
    pub files: Vec<(PathBuf, CachedFileEntry)>,
    pub dirs: Vec<(PathBuf, CachedDirEntry)>,
    pub cursor_dbs: Vec<(CursorCacheKey, Vec<CachedSessionFields>)>,
    pub codex_titles: Vec<(SqliteFingerprint, Vec<(String, String)>)>,
}

#[derive(Debug, Default)]
pub struct SessionCache {
    pub files: HashMap<PathBuf, CachedFileEntry>,
    pub dirs: HashMap<PathBuf, CachedDirEntry>,
    pub cursor_dbs: HashMap<CursorCacheKey, Vec<CachedSessionFields>>,
    pub codex_titles: HashMap<SqliteFingerprint, Vec<(String, String)>>,
    pub dirty: bool,
}

macro_rules! dec_opt {
    ($c:expr, $f:expr) => {
        match take($c, 1)?[0] {
            0 => None,
            1 => Some($f($c)?),
            _ => return None,
        }
    };
}

impl SessionCache {
    pub fn load(path: &Path) -> Self {
        let Ok(meta) = fs::metadata(path) else {
            return Self::default();
        };
        if meta.len() > MAX_CACHE_BYTES {
            return Self::default();
        }
        fs::read(path)
            .ok()
            .and_then(|b| Self::decode(&b))
            .unwrap_or_default()
    }

    pub fn save_if_dirty(&self, path: &Path) {
        if !self.dirty {
            return;
        }
        if let Some(p) = path.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = crate::fs::atomic_write(path, &self.encode());
    }

    pub fn apply_delta(&mut self, delta: CacheDelta) {
        if delta.files.is_empty()
            && delta.dirs.is_empty()
            && delta.cursor_dbs.is_empty()
            && delta.codex_titles.is_empty()
        {
            return;
        }
        self.dirty = true;
        self.files.extend(delta.files);
        self.dirs.extend(delta.dirs);
        for (key, ss) in delta.cursor_dbs {
            self.cursor_dbs.retain(|k, _| {
                !(k.fp.path == key.fp.path
                    && k.include_empty == key.include_empty
                    && k.include_archived == key.include_archived)
            });
            self.cursor_dbs.insert(key, ss);
        }
        for (fp, ps) in delta.codex_titles {
            self.codex_titles.retain(|k, _| k.path != fp.path);
            self.codex_titles.insert(fp, ps);
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(self.files.len() * 112 + 256);
        o.extend_from_slice(MAGIC);
        put_len(&mut o, self.files.len());
        for (p, e) in &self.files {
            put_path(&mut o, p);
            o.extend_from_slice(&e.mtime_secs.to_le_bytes());
            o.extend_from_slice(&e.mtime_nanos.to_le_bytes());
            o.extend_from_slice(&e.size.to_le_bytes());
            put_opt(&mut o, e.session.as_ref(), put_fields);
        }
        put_len(&mut o, self.dirs.len());
        for (p, d) in &self.dirs {
            put_path(&mut o, p);
            o.extend_from_slice(&d.mtime_ns.to_le_bytes());
            put_vec(&mut o, &d.subdirs, |o, p| put_path(o, p));
            put_vec(&mut o, &d.files, |o, p| put_path(o, p));
        }
        put_len(&mut o, self.cursor_dbs.len());
        for (k, ss) in &self.cursor_dbs {
            put_fp(&mut o, &k.fp);
            o.extend_from_slice(&[u8::from(k.include_empty), u8::from(k.include_archived)]);
            put_vec(&mut o, ss, put_fields);
        }
        put_len(&mut o, self.codex_titles.len());
        for (fp, ps) in &self.codex_titles {
            put_fp(&mut o, fp);
            put_vec(&mut o, ps, |o, (id, t)| {
                put_b(o, id.as_bytes());
                put_b(o, t.as_bytes());
            });
        }
        o
    }

    fn decode(mut c: &[u8]) -> Option<Self> {
        if take(&mut c, MAGIC.len())? != MAGIC {
            return None;
        }
        let nf = get_len(&mut c)?;
        let mut files = HashMap::with_capacity(nf.min(65_536));
        for _ in 0..nf {
            files.insert(
                get_path(&mut c)?,
                CachedFileEntry {
                    mtime_secs: get_u64(&mut c)?,
                    mtime_nanos: u32::from_le_bytes(take(&mut c, 4)?.try_into().ok()?),
                    size: get_u64(&mut c)?,
                    session: dec_opt!(&mut c, get_fields),
                },
            );
        }
        let nd = get_len(&mut c)?;
        let mut dirs = HashMap::with_capacity(nd.min(65_536));
        for _ in 0..nd {
            dirs.insert(
                get_path(&mut c)?,
                CachedDirEntry {
                    mtime_ns: get_u128(&mut c)?,
                    subdirs: get_vec(&mut c, get_path)?,
                    files: get_vec(&mut c, get_path)?,
                },
            );
        }
        let cursor_dbs = get_vec(&mut c, |c| {
            Some((
                CursorCacheKey {
                    fp: get_fp(c)?,
                    include_empty: take(c, 1)?[0] != 0,
                    include_archived: take(c, 1)?[0] != 0,
                },
                get_vec(c, get_fields)?,
            ))
        })?
        .into_iter()
        .collect();
        let codex_titles = get_vec(&mut c, |c| {
            Some((
                get_fp(c)?,
                get_vec(c, |c| Some((get_str(c)?, get_str(c)?)))?,
            ))
        })?
        .into_iter()
        .collect();
        Some(Self {
            files,
            dirs,
            cursor_dbs,
            codex_titles,
            dirty: false,
        })
    }
}

pub fn cache_path_for(home: &Path) -> Option<PathBuf> {
    super::paths_equivalent(&dirs::home_dir()?, home)
        .then(|| dirs::cache_dir().map(|d| d.join("mena/sessions-v3.bin")))
        .flatten()
}

pub fn file_mtime_parts(m: &Metadata) -> (u64, u32, u64) {
    let d = m
        .modified()
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs(), d.subsec_nanos(), m.len())
}

pub fn mtime_ns(m: &Metadata) -> u128 {
    let (s, ns, _) = file_mtime_parts(m);
    u128::from(s) * 1_000_000_000 + u128::from(ns)
}

pub fn sqlite_fingerprint(db: &Path) -> Option<SqliteFingerprint> {
    let m = fs::metadata(db).ok().filter(Metadata::is_file)?;
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    let (wal_mtime_ns, wal_size) =
        fs::metadata(Path::new(&wal)).map_or((0, 0), |wm| (mtime_ns(&wm), wm.len()));
    Some(SqliteFingerprint {
        path: db.to_path_buf(),
        db_mtime_ns: mtime_ns(&m),
        db_size: m.len(),
        wal_mtime_ns,
        wal_size,
    })
}

fn put_len(o: &mut Vec<u8>, n: usize) {
    o.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}
fn put_b(o: &mut Vec<u8>, b: &[u8]) {
    put_len(o, b.len());
    o.extend_from_slice(b);
}
fn put_vec<T>(o: &mut Vec<u8>, s: &[T], mut f: impl FnMut(&mut Vec<u8>, &T)) {
    put_len(o, s.len());
    for x in s {
        f(o, x);
    }
}
fn put_opt<T>(o: &mut Vec<u8>, v: Option<T>, f: impl FnOnce(&mut Vec<u8>, T)) {
    match v {
        None => o.push(0),
        Some(x) => {
            o.push(1);
            f(o, x);
        }
    }
}
fn put_path(o: &mut Vec<u8>, p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        put_b(o, p.as_os_str().as_bytes());
    }
    #[cfg(not(unix))]
    put_b(o, p.to_string_lossy().as_bytes());
}
fn put_fields(o: &mut Vec<u8>, f: &CachedSessionFields) {
    put_b(o, f.id.as_bytes());
    put_opt(o, f.title.as_deref(), |o, s| put_b(o, s.as_bytes()));
    put_opt(o, f.project.as_deref(), put_path);
    put_opt(o, f.started_at.as_deref(), |o, s| put_b(o, s.as_bytes()));
    o.extend_from_slice(&f.updated_at.to_le_bytes());
    o.push(u8::from(f.is_subagent));
    put_opt(o, f.parent_session_id.as_deref(), |o, s| {
        put_b(o, s.as_bytes());
    });
}
fn put_fp(o: &mut Vec<u8>, fp: &SqliteFingerprint) {
    put_path(o, &fp.path);
    o.extend_from_slice(&fp.db_mtime_ns.to_le_bytes());
    o.extend_from_slice(&fp.db_size.to_le_bytes());
    o.extend_from_slice(&fp.wal_mtime_ns.to_le_bytes());
    o.extend_from_slice(&fp.wal_size.to_le_bytes());
}
fn take<'a>(c: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (h, t) = c.split_at_checked(n)?;
    *c = t;
    Some(h)
}
fn get_u64(c: &mut &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(take(c, 8)?.try_into().ok()?))
}
fn get_u128(c: &mut &[u8]) -> Option<u128> {
    Some(u128::from_le_bytes(take(c, 16)?.try_into().ok()?))
}
fn get_len(c: &mut &[u8]) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(take(c, 4)?.try_into().ok()?))
        .ok()
        .filter(|n| *n <= MAX_ENTRIES)
}
fn get_b<'a>(c: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = usize::try_from(u32::from_le_bytes(take(c, 4)?.try_into().ok()?))
        .ok()
        .filter(|n| *n <= MAX_STR_BYTES)?;
    take(c, n)
}
fn get_str(c: &mut &[u8]) -> Option<String> {
    std::str::from_utf8(get_b(c)?).ok().map(str::to_owned)
}
fn get_vec<T>(c: &mut &[u8], mut f: impl FnMut(&mut &[u8]) -> Option<T>) -> Option<Vec<T>> {
    let n = get_len(c)?;
    (0..n).map(|_| f(c)).collect()
}
fn get_path(c: &mut &[u8]) -> Option<PathBuf> {
    let b = get_b(c)?;
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        Some(PathBuf::from(OsStr::from_bytes(b)))
    }
    #[cfg(not(unix))]
    std::str::from_utf8(b).ok().map(PathBuf::from)
}
fn get_fields(c: &mut &[u8]) -> Option<CachedSessionFields> {
    Some(CachedSessionFields {
        id: get_str(c)?,
        title: dec_opt!(c, get_str),
        project: dec_opt!(c, get_path),
        started_at: dec_opt!(c, get_str),
        updated_at: get_u64(c)?,
        is_subagent: take(c, 1)?[0] != 0,
        parent_session_id: dec_opt!(c, get_str),
    })
}
fn get_fp(c: &mut &[u8]) -> Option<SqliteFingerprint> {
    Some(SqliteFingerprint {
        path: get_path(c)?,
        db_mtime_ns: get_u128(c)?,
        db_size: get_u64(c)?,
        wal_mtime_ns: get_u128(c)?,
        wal_size: get_u64(c)?,
    })
}
