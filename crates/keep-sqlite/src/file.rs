use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::{Error, Result};

pub const BACKEND: &str = "sqlite";

pub type Migration = (&'static str, &'static str);

const HEADER: &[u8] = b"SQLite format 3\0";
const APPLICATION_ID: i32 = 0x4B45_4550;
const APPLICATION_ID_AT: usize = 68;
const WAL_VERSIONS_AT: usize = 18;
const USED: &str = "This file shows that Keep has used the database beside it.\n";
const BUSY: Duration = Duration::from_secs(5);

pub(crate) struct Owned {
    pub path: PathBuf,
    pub lock: File,
}

fn failed(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::File {
        path: path.display().to_string(),
        why: why.to_string(),
    }
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

#[cfg(unix)]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(not(unix))]
fn private(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn resolve(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| failed(path, "this is not a file name"))?;
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    create_dir(dir).map_err(|e| failed(dir, e))?;
    match path.canonicalize() {
        Ok(real) => Ok(real),
        Err(e) if e.kind() == ErrorKind::NotFound && !path.is_symlink() => {
            Ok(dir.canonicalize().map_err(|e| failed(dir, e))?.join(name))
        }
        Err(e) => Err(failed(path, e)),
    }
}

fn header(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut header = Vec::new();
    match File::open(path) {
        Ok(file) => file.take(100).read_to_end(&mut header),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => Err(e),
    }
    .map_err(|e| failed(path, e))?;
    Ok((!header.is_empty()).then_some(header))
}

fn is_keep(path: &Path) -> Result<Option<bool>> {
    Ok(header(path)?.map(|h| {
        let id = h.get(APPLICATION_ID_AT..APPLICATION_ID_AT + 4);
        h.starts_with(HEADER) && id == Some(&APPLICATION_ID.to_be_bytes())
    }))
}

fn is_backup(path: &Path) -> Result<bool> {
    let header = header(path)?.unwrap_or_default();
    Ok(header.get(WAL_VERSIONS_AT..WAL_VERSIONS_AT + 2) == Some(&[1, 1]))
}

fn remove_logs(path: &Path) -> Result<()> {
    for old in ["-wal", "-shm"] {
        let file = beside(path, old);
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(failed(&file, e)),
            _ => {}
        }
    }
    Ok(())
}

fn use_wal(conn: &Connection, path: &Path) -> Result<()> {
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    if mode != "wal" {
        return Err(failed(path, "SQLite cannot keep a write-ahead log here"));
    }
    Ok(())
}

fn adopt_backup(path: &Path) -> Result<()> {
    remove_logs(path)?;
    let conn = connect(path)?;
    durable(&conn)?;
    use_wal(&conn, path)
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| failed(dir, e))?;
    }
    Ok(())
}

fn has_been_used(path: &Path) -> bool {
    std::fs::metadata(beside(path, ".lock")).is_ok_and(|m| m.len() > 0)
}

pub fn is_missing(path: &Path) -> bool {
    has_been_used(path) && !path.exists()
}

pub fn allow_empty(path: &Path) -> std::io::Result<()> {
    private(&beside(path, ".lock"))?.set_len(0)
}

fn create(path: &Path) -> Result<()> {
    let new = beside(path, ".new");
    for leftover in ["", "-journal", "-wal", "-shm"] {
        let _ = std::fs::remove_file(beside(&new, leftover));
    }
    private(&new).map_err(|e| failed(&new, e))?;
    let conn = Connection::open(&new)?;
    durable(&conn)?;
    conn.pragma_update(None, "application_id", APPLICATION_ID)?;
    use_wal(&conn, &new)?;
    conn.close().map_err(|(_, e)| e)?;
    remove_logs(path)?;
    std::fs::rename(&new, path).map_err(|e| failed(path, e))?;
    sync_dir(path)
}

pub(crate) fn own(path: &Path) -> Result<Owned> {
    let path = resolve(path)?;
    if is_keep(&path)? == Some(false) {
        return Err(Error::NotKeep(path.display().to_string()));
    }
    let lock_path = beside(&path, ".lock");
    let mut lock = private(&lock_path).map_err(|e| failed(&lock_path, e))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(Error::InUse(path.display().to_string())),
        Err(TryLockError::Error(e)) => return Err(failed(&lock_path, e)),
    }
    let used = has_been_used(&path);
    if is_keep(&path)?.is_none() {
        if used {
            return Err(Error::Missing(path.display().to_string()));
        }
        create(&path)?;
    } else if is_backup(&path)? {
        private(&path).map_err(|e| failed(&path, e))?;
        adopt_backup(&path)?;
    }
    if !used {
        lock.write_all(USED.as_bytes())
            .and_then(|()| lock.sync_all())
            .map_err(|e| failed(&lock_path, e))?;
    }
    for suffix in ["", "-wal", "-shm"] {
        let file = beside(&path, suffix);
        if file.exists() {
            private(&file).map_err(|e| failed(&file, e))?;
        }
    }
    Ok(Owned { path, lock })
}

pub fn backup(from: &Path, to: &Path) -> Result<u64> {
    match is_keep(from)? {
        Some(true) => {}
        Some(false) => return Err(Error::NotKeep(from.display().to_string())),
        None if has_been_used(from) => return Err(Error::Missing(from.display().to_string())),
        None => return Err(failed(from, "there is no Keep database here to back up")),
    }
    let unused = || match to.symlink_metadata() {
        Ok(_) => Err(failed(to, "this file already exists. Choose another name")),
        Err(_) => Ok(()),
    };
    unused()?;
    match own(from) {
        Ok(_) | Err(Error::InUse(_)) => {}
        Err(e) => return Err(e),
    }
    let part = beside(to, &format!(".{}.part", std::process::id()));
    let made = copy(from, &part).and_then(|size| {
        unused()?;
        std::fs::rename(&part, to).map_err(|e| failed(to, e))?;
        sync_dir(to)?;
        Ok(size)
    });
    if made.is_err() {
        for leftover in ["", "-journal"] {
            let _ = std::fs::remove_file(beside(&part, leftover));
        }
    }
    made
}

fn copy(from: &Path, part: &Path) -> Result<u64> {
    let file = private(part).map_err(|e| failed(part, e))?;
    let name = part
        .to_str()
        .ok_or_else(|| failed(part, "the name is not valid UTF-8"))?;
    let source = connect(from)?;
    wait_when_busy(&source)?;
    source.execute("VACUUM INTO ?1", [name])?;
    let made = Connection::open_with_flags(part, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let found: String = made.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    if found != "ok" {
        return Err(failed(
            from,
            format!("the copy is damaged, so it was removed: {found}"),
        ));
    }
    file.sync_all().map_err(|e| failed(part, e))?;
    Ok(file.metadata().map_err(|e| failed(part, e))?.len())
}

pub(crate) fn wait_when_busy(conn: &Connection) -> Result<()> {
    Ok(conn.busy_timeout(BUSY)?)
}

fn durable(conn: &Connection) -> Result<()> {
    wait_when_busy(conn)?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "fullfsync", true)?;
    conn.pragma_update(None, "checkpoint_fullfsync", true)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(())
}

fn connect(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

pub(crate) fn writer(path: &Path) -> Result<Connection> {
    let conn = connect(path)?;
    durable(&conn)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update_and_check(None, "secure_delete", true, |_| Ok(()))?;
    conn.set_prepared_statement_cache_capacity(256);
    Ok(conn)
}

pub(crate) fn reader(path: &Path) -> Result<Connection> {
    let conn = connect(path)?;
    wait_when_busy(&conn)?;
    conn.pragma_update(None, "query_only", true)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.set_prepared_statement_cache_capacity(128);
    Ok(conn)
}

pub(crate) fn migrate(conn: &mut Connection, path: &Path, migrations: &[Migration]) -> Result<()> {
    let started: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name = 'keep_migrations'",
        [],
        |r| r.get(0),
    )?;
    let mut done: Vec<String> = Vec::new();
    if started > 0 {
        done = conn
            .prepare("SELECT name FROM keep_migrations ORDER BY name")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    if let Some(later) = done
        .iter()
        .find(|d| !migrations.iter().any(|(name, _)| name == d))
    {
        return Err(Error::Newer {
            path: path.display().to_string(),
            migration: later.clone(),
        });
    }
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS keep_migrations (
             name TEXT PRIMARY KEY,
             applied_at INTEGER NOT NULL
         ) STRICT",
    )?;
    for (name, sql) in migrations {
        if done.iter().any(|d| d == name) {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO keep_migrations (name, applied_at) VALUES (?1, ?2)",
            (name, chrono::Utc::now().timestamp_micros()),
        )?;
    }
    tx.commit()?;
    Ok(())
}
