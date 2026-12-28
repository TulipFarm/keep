use async_trait::async_trait;
use keep_memory::model::{
    ChangeKind, Entry, ErasureRecord, FileRecord, Receipt, Revision, TreeRecord,
};
use keep_memory::{EntryKind, ErasureJournal, LedgerTx, MemoryError, MemoryLedger, Result};
use keep_sqlite::rusqlite::types::FromSqlError;
use keep_sqlite::rusqlite::{self, Connection, Row};
use keep_sqlite::{Db, Json, Micros, Migration, OpenTx, Query as _};

pub const SQLITE_MIGRATIONS: &[Migration] = &[(
    "memory_0001_ledger",
    include_str!("../migrations/sqlite/memory_0001_ledger.sql"),
)];

fn db(e: impl Into<keep_sqlite::Error>) -> MemoryError {
    MemoryError::Storage(e.into().to_string())
}

fn whole<T: serde::de::DeserializeOwned>(r: &Row<'_>) -> rusqlite::Result<T> {
    r.get::<_, Json<T>>(0).map(|v| v.0)
}

fn append(conn: &Connection, record: &ErasureRecord) -> rusqlite::Result<u64> {
    conn.run(
        "INSERT INTO memory_erasure_journal (tree_id, record) VALUES (?1, ?2)",
        (&record.tree_id, Json(record)),
    )?;
    Ok(conn.last_insert_rowid() as u64)
}

#[derive(Clone)]
pub struct SqliteMemoryLedger {
    db: Db,
}

impl SqliteMemoryLedger {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MemoryLedger for SqliteMemoryLedger {
    async fn begin(&self) -> Result<Box<dyn LedgerTx + '_>> {
        Ok(Box::new(SqliteTx(self.db.begin().await.map_err(db)?)))
    }
}

struct SqliteTx(OpenTx);

const REVISION_COLUMNS: &str = "revision_id, memory_id, tree_id, seq, parents, change, actor, harness, created_at, version, meta";

fn change(r: &Row<'_>, column: usize) -> rusqlite::Result<ChangeKind> {
    let name: String = r.get(column)?;
    ChangeKind::parse(&name)
        .ok_or_else(|| FromSqlError::Other(format!("unknown change {name:?}").into()).into())
}

fn revision(r: &Row<'_>) -> rusqlite::Result<Revision> {
    Ok(Revision {
        revision_id: r.get(0)?,
        memory_id: r.get(1)?,
        tree_id: r.get(2)?,
        seq: r.get::<_, i64>(3)? as u64,
        parents: r.get::<_, Json<_>>(4)?.0,
        change: change(r, 5)?,
        actor: r.get(6)?,
        harness: r.get(7)?,
        created_at: r.get::<_, Micros>(8)?.0,
        version: r.get(9)?,
        meta: r.get::<_, Json<_>>(10)?.0,
        entries: Vec::new(),
    })
}

fn entry(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        entry_id: r.get(0)?,
        kind: r.get::<_, Json<EntryKind>>(1)?.0,
        text: r.get(2)?,
        created_at: r.get::<_, Micros>(3)?.0,
        updated_at: r.get::<_, Micros>(4)?.0,
        lineage: r.get::<_, Json<_>>(5)?.0,
        annotation: r.get::<_, Json<_>>(6)?.0,
    })
}

impl SqliteTx {
    fn conn(&self) -> &Connection {
        self.0.conn()
    }

    fn load_revisions(&self, which: &str, id: &str) -> rusqlite::Result<Vec<Revision>> {
        let sql = format!("SELECT {REVISION_COLUMNS} FROM memory_revisions WHERE {which}");
        let mut found = self.conn().all(&sql, [id], revision)?;
        for revision in &mut found {
            revision.entries = self.conn().all(
                "SELECT entry_id, kind, body, created_at, updated_at, lineage, annotation
                 FROM memory_entries WHERE revision_id = ?1 ORDER BY ord",
                [&revision.revision_id],
                entry,
            )?;
        }
        Ok(found)
    }

    fn store_revision(&self, rev: &Revision, seq: i64) -> rusqlite::Result<()> {
        self.conn().run(
            &format!(
                "INSERT INTO memory_revisions ({REVISION_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (revision_id) DO UPDATE SET
                    memory_id = excluded.memory_id, tree_id = excluded.tree_id,
                    seq = excluded.seq, parents = excluded.parents, change = excluded.change,
                    actor = excluded.actor, harness = excluded.harness,
                    created_at = excluded.created_at, version = excluded.version,
                    meta = excluded.meta"
            ),
            (
                &rev.revision_id,
                &rev.memory_id,
                &rev.tree_id,
                seq,
                Json(&rev.parents),
                rev.change.as_str(),
                &rev.actor,
                &rev.harness,
                Micros(rev.created_at),
                &rev.version,
                Json(&rev.meta),
            ),
        )?;
        self.conn().run(
            "DELETE FROM memory_entries WHERE revision_id = ?1",
            [&rev.revision_id],
        )?;
        for (ord, e) in rev.entries.iter().enumerate() {
            self.conn().run(
                "INSERT INTO memory_entries
                    (revision_id, ord, entry_id, kind, body, created_at, updated_at, lineage,
                     annotation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (
                    &rev.revision_id,
                    ord as i64,
                    &e.entry_id,
                    Json(e.kind),
                    &e.text,
                    Micros(e.created_at),
                    Micros(e.updated_at),
                    Json(&e.lineage),
                    Json(&e.annotation),
                ),
            )?;
        }
        Ok(())
    }
}

#[async_trait]
impl LedgerTx for SqliteTx {
    async fn tree(&mut self, tree_id: &str) -> Result<Option<TreeRecord>> {
        self.conn()
            .one(
                "SELECT record FROM memory_trees WHERE tree_id = ?1",
                [tree_id],
                whole,
            )
            .map_err(db)
    }

    async fn put_tree(&mut self, tree: &TreeRecord) -> Result<()> {
        self.conn()
            .run(
                "INSERT INTO memory_trees (tree_id, record) VALUES (?1, ?2)
                 ON CONFLICT (tree_id) DO UPDATE SET record = excluded.record",
                (&tree.tree_id, Json(tree)),
            )
            .map_err(db)?;
        Ok(())
    }

    async fn tree_ids(&mut self, prefix: &str) -> Result<Vec<String>> {
        self.conn()
            .all(
                "SELECT tree_id FROM memory_trees WHERE substr(tree_id, 1, length(?1)) = ?1
                 ORDER BY tree_id",
                [prefix],
                |r| r.get(0),
            )
            .map_err(db)
    }

    async fn files(&mut self, tree_id: &str, include_trashed: bool) -> Result<Vec<FileRecord>> {
        self.conn()
            .all(
                "SELECT record FROM memory_files
                 WHERE tree_id = ?1 AND (?2 OR deleted_at IS NULL)
                 ORDER BY path, memory_id",
                (tree_id, include_trashed),
                whole,
            )
            .map_err(db)
    }

    async fn file(&mut self, memory_id: &str) -> Result<Option<FileRecord>> {
        self.conn()
            .one(
                "SELECT record FROM memory_files WHERE memory_id = ?1",
                [memory_id],
                whole,
            )
            .map_err(db)
    }

    async fn put_file(&mut self, file: &FileRecord) -> Result<()> {
        self.conn()
            .run(
                "INSERT INTO memory_files (memory_id, tree_id, path, deleted_at, record)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (memory_id) DO UPDATE SET
                    tree_id = excluded.tree_id, path = excluded.path,
                    deleted_at = excluded.deleted_at, record = excluded.record",
                (
                    &file.memory_id,
                    &file.tree_id,
                    &file.meta.path,
                    file.deleted_at.map(Micros),
                    Json(file),
                ),
            )
            .map_err(db)?;
        Ok(())
    }

    async fn purge_file(&mut self, memory_id: &str) -> Result<()> {
        self.0.erases();
        for table in ["memory_revisions", "memory_files"] {
            self.conn()
                .run(
                    &format!("DELETE FROM {table} WHERE memory_id = ?1"),
                    [memory_id],
                )
                .map_err(db)?;
        }
        Ok(())
    }

    async fn put_revision(&mut self, rev: &Revision) -> Result<()> {
        let seq = i64::try_from(rev.seq)
            .map_err(|_| MemoryError::Storage("revision sequence overflow".into()))?;
        self.store_revision(rev, seq).map_err(db)
    }

    async fn revision(&mut self, revision_id: &str) -> Result<Option<Revision>> {
        let found = self.load_revisions("revision_id = ?1", revision_id);
        Ok(found.map_err(db)?.into_iter().next())
    }

    async fn revisions(&mut self, memory_id: &str) -> Result<Vec<Revision>> {
        self.load_revisions("memory_id = ?1 ORDER BY seq", memory_id)
            .map_err(db)
    }

    async fn delete_revision(&mut self, revision_id: &str) -> Result<()> {
        self.conn()
            .run(
                "DELETE FROM memory_revisions WHERE revision_id = ?1",
                [revision_id],
            )
            .map_err(db)?;
        Ok(())
    }

    async fn receipt(
        &mut self,
        tree_id: &str,
        principal: &str,
        key: &str,
    ) -> Result<Option<Receipt>> {
        self.conn()
            .one(
                "SELECT record FROM memory_receipts
                 WHERE tree_id = ?1 AND principal = ?2 AND key = ?3",
                [tree_id, principal, key],
                whole,
            )
            .map_err(db)
    }

    async fn put_receipt(&mut self, receipt: &Receipt) -> Result<()> {
        self.conn()
            .run(
                "INSERT INTO memory_receipts (tree_id, principal, key, memory_id, record)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (tree_id, principal, key) DO UPDATE SET
                    memory_id = excluded.memory_id, record = excluded.record",
                (
                    &receipt.tree_id,
                    &receipt.principal,
                    &receipt.key,
                    &receipt.memory_id,
                    Json(receipt),
                ),
            )
            .map_err(db)?;
        Ok(())
    }

    async fn receipts_for_file(&mut self, memory_id: &str) -> Result<Vec<Receipt>> {
        self.conn()
            .all(
                "SELECT record FROM memory_receipts WHERE memory_id = ?1
                 ORDER BY tree_id, principal, key",
                [memory_id],
                whole,
            )
            .map_err(db)
    }

    async fn journal(&mut self, record: &ErasureRecord) -> Result<Option<u64>> {
        self.0.erases();
        append(self.conn(), record).map(Some).map_err(db)
    }

    async fn commit(self: Box<Self>) -> Result<()> {
        self.0.commit().await.map_err(db)
    }
}

#[derive(Clone)]
pub struct SqliteErasureJournal {
    db: Db,
}

impl SqliteErasureJournal {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ErasureJournal for SqliteErasureJournal {
    async fn append(&self, record: ErasureRecord) -> Result<u64> {
        self.db.write(|tx| append(tx, &record)).await.map_err(db)
    }

    async fn records(&self, tree_id: &str) -> Result<Vec<ErasureRecord>> {
        self.db
            .read(|conn| {
                conn.all(
                    "SELECT record, seq FROM memory_erasure_journal
                     WHERE tree_id = ?1 ORDER BY seq",
                    [tree_id],
                    |r| {
                        let mut record: ErasureRecord = whole(r)?;
                        record.seq = r.get::<_, i64>(1)? as u64;
                        Ok(record)
                    },
                )
            })
            .await
            .map_err(db)
    }

    fn independent(&self) -> bool {
        false
    }
}
