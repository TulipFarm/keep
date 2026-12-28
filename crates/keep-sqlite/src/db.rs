use std::cell::Cell;
use std::fs::File;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension as _, Params, Row};
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, SemaphorePermit};

use crate::file::{self, Migration};
use crate::{Error, Result, vector};

const READERS: u32 = 4;

pub trait Query {
    fn all<T>(
        &self,
        sql: &str,
        params: impl Params,
        row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>>;

    fn one<T>(
        &self,
        sql: &str,
        params: impl Params,
        row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Option<T>>;

    fn run(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize>;
}

impl Query for Connection {
    fn all<T>(
        &self,
        sql: &str,
        params: impl Params,
        row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        self.prepare_cached(sql)?.query_map(params, row)?.collect()
    }

    fn one<T>(
        &self,
        sql: &str,
        params: impl Params,
        row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Option<T>> {
        self.prepare_cached(sql)?.query_row(params, row).optional()
    }

    fn run(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }
}

pub struct Tx<'a> {
    conn: &'a Connection,
    erases: Cell<bool>,
    abandoned: Cell<bool>,
}

impl Tx<'_> {
    pub fn erases(&self) {
        self.erases.set(true);
    }

    pub fn abandon(&self) {
        self.abandoned.set(true);
    }
}

impl Deref for Tx<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn
    }
}

struct Shared {
    path: PathBuf,
    writer: Arc<Mutex<Connection>>,
    readers: std::sync::Mutex<Vec<Connection>>,
    turns: Semaphore,
    erased_text_in_log: AtomicBool,
    _lock: File,
}

#[derive(Clone)]
pub struct Db {
    shared: Arc<Shared>,
}

fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

impl Db {
    pub fn open(path: &Path, migrations: &[Migration]) -> Result<Self> {
        let owned = file::own(path)?;
        let mut writer = file::writer(&owned.path)?;
        let all: Vec<Migration> = vector::MIGRATIONS
            .iter()
            .chain(migrations)
            .copied()
            .collect();
        file::migrate(&mut writer, &owned.path, &all)?;
        let clean = truncate_log(&writer)?;
        let readers = (0..READERS)
            .map(|_| file::reader(&owned.path))
            .collect::<Result<_>>()?;
        Ok(Self {
            shared: Arc::new(Shared {
                path: owned.path,
                writer: Arc::new(Mutex::new(writer)),
                readers: std::sync::Mutex::new(readers),
                turns: Semaphore::new(READERS as usize),
                erased_text_in_log: AtomicBool::new(!clean),
                _lock: owned.lock,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.shared.path
    }

    pub async fn write<T: Send, E: From<rusqlite::Error> + Send>(
        &self,
        work: impl FnOnce(&Tx<'_>) -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let conn = self.shared.writer.lock().await;
        let out = blocking(|| {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let _open = Rollback(&conn);
            let tx = Tx {
                conn: &conn,
                erases: Cell::new(false),
                abandoned: Cell::new(false),
            };
            let out = work(&tx)?;
            if !tx.abandoned.get() {
                conn.execute_batch("COMMIT")?;
                self.committed(tx.erases.get());
            }
            Ok(out)
        });
        if let Some(_turns) = self.no_readers_if_erased().await {
            self.clean_log(&conn);
        }
        out
    }

    pub async fn read<T: Send, E: From<rusqlite::Error> + Send>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let _turn = self.shared.turns.acquire().await.expect("never closed");
        blocking(|| {
            let conn = self.take_reader()?;
            let out = conn.execute_batch("BEGIN").map_err(E::from).and_then(|()| {
                let _open = Rollback(&conn);
                work(&conn)
            });
            self.readers().push(conn);
            out
        })
    }

    pub async fn begin(&self) -> Result<OpenTx> {
        let conn = self.shared.writer.clone().lock_owned().await;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(OpenTx {
            db: self.clone(),
            conn,
            erases: false,
        })
    }

    fn readers(&self) -> std::sync::MutexGuard<'_, Vec<Connection>> {
        self.shared
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn take_reader(&self) -> rusqlite::Result<Connection> {
        if let Some(conn) = self.readers().pop() {
            return Ok(conn);
        }
        file::reader(&self.shared.path).map_err(|e| match e {
            Error::Sqlite(e) => e,
            other => rusqlite::Error::ToSqlConversionFailure(other.into()),
        })
    }

    fn committed(&self, erased: bool) {
        if erased {
            self.shared.erased_text_in_log.store(true, Ordering::SeqCst);
        }
    }

    async fn no_readers_if_erased(&self) -> Option<SemaphorePermit<'_>> {
        if !self.shared.erased_text_in_log.load(Ordering::SeqCst) {
            return None;
        }
        self.shared.turns.acquire_many(READERS).await.ok()
    }

    fn clean_log(&self, writer: &Connection) {
        if let Ok(true) = blocking(|| truncate_log(writer)) {
            self.shared
                .erased_text_in_log
                .store(false, Ordering::SeqCst);
        }
    }
}

fn truncate_log(writer: &Connection) -> Result<bool> {
    writer.busy_timeout(Duration::ZERO)?;
    let busy = writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0)
    });
    file::wait_when_busy(writer)?;
    Ok(busy? == 0)
}

struct Rollback<'a>(&'a Connection);

impl Drop for Rollback<'_> {
    fn drop(&mut self) {
        if !self.0.is_autocommit() {
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
}

pub struct OpenTx {
    db: Db,
    conn: OwnedMutexGuard<Connection>,
    erases: bool,
}

impl OpenTx {
    pub fn erases(&mut self) {
        self.erases = true;
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub async fn commit(self) -> Result<()> {
        blocking(|| self.conn.execute_batch("COMMIT"))?;
        self.db.committed(self.erases);
        if let Some(_turns) = self.db.no_readers_if_erased().await {
            self.db.clean_log(&self.conn);
        }
        Ok(())
    }
}

impl Drop for OpenTx {
    fn drop(&mut self) {
        drop(Rollback(&self.conn));
    }
}
