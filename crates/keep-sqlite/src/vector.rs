use async_trait::async_trait;
use keep_store::{Distance, ScoredId, StoreError, VectorCapabilities, VectorIndex, VectorPoint};
use rusqlite::Connection;

use crate::value::to_bytes;
use crate::{BACKEND, Db, Error, Migration, Query as _, list};

pub(crate) const MIGRATIONS: &[Migration] = &[(
    "vectors_0001_points",
    include_str!("../migrations/vectors_0001_points.sql"),
)];

const MAX_DIMENSIONS: usize = 16_000;
const LANES: usize = 8;

type Result<T, E = StoreError> = std::result::Result<T, E>;

struct Failed(StoreError);

impl From<rusqlite::Error> for Failed {
    fn from(e: rusqlite::Error) -> Self {
        Self(StoreError::Backend(Error::from(e).to_string()))
    }
}

impl From<StoreError> for Failed {
    fn from(e: StoreError) -> Self {
        Self(e)
    }
}

fn unit(v: &[f32]) -> Vec<f32> {
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if length == 0.0 {
        return v.to_vec();
    }
    v.iter().map(|x| x / length).collect()
}

fn dot(query: &[f32], stored: &[u8]) -> f32 {
    let mut sums = [0.0f32; LANES];
    let (stored, _) = stored.as_chunks::<4>();
    let (query_wide, query_rest) = query.as_chunks::<LANES>();
    let (stored_wide, stored_rest) = stored.as_chunks::<LANES>();
    for (q, s) in query_wide.iter().zip(stored_wide) {
        for i in 0..LANES {
            sums[i] += q[i] * f32::from_le_bytes(s[i]);
        }
    }
    let rest = query_rest.iter().zip(stored_rest);
    sums.iter().sum::<f32>() + rest.map(|(q, s)| q * f32::from_le_bytes(*s)).sum::<f32>()
}

fn dimensions(conn: &Connection, collection: &str) -> Result<usize, Failed> {
    let found = conn.one(
        "SELECT dimensions FROM keep_vector_collections WHERE name = ?1",
        [collection],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(found.ok_or_else(|| StoreError::UnknownCollection(collection.into()))? as usize)
}

fn fits(expected: usize, got: usize) -> Result<()> {
    if expected == got {
        return Ok(());
    }
    Err(StoreError::DimensionMismatch { expected, got })
}

fn space(conn: &Connection, collection: &str, namespace: &str) -> Result<Option<i64>, Failed> {
    Ok(conn.one(
        "SELECT id FROM keep_vector_spaces WHERE collection = ?1 AND namespace = ?2",
        [collection, namespace],
        |r| r.get(0),
    )?)
}

#[derive(Clone)]
pub struct SqliteVectorIndex {
    db: Db,
}

impl SqliteVectorIndex {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn nearest(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
        tags: Option<&[String]>,
    ) -> Result<Vec<ScoredId>> {
        let found = self.db.read(|conn| {
            fits(dimensions(conn, collection)?, query.len())?;
            let Some(space) = space(conn, collection, namespace)? else {
                return Ok(Vec::new());
            };
            if k == 0 {
                return Ok(Vec::new());
            }
            let query = unit(query);
            let score = |r: &rusqlite::Row<'_>| {
                let vector = r.get_ref(1)?.as_blob()?;
                Ok((dot(&query, vector), r.get::<_, i64>(0)?))
            };
            let mut scored: Vec<(f32, i64)> = match tags {
                None => conn.all(
                    "SELECT rid, vector FROM keep_vector_points WHERE space = ?1",
                    [space],
                    score,
                ),
                Some(tags) => conn.all(
                    "SELECT rid, vector FROM keep_vector_points WHERE space = ?1 AND rid IN (
                       SELECT rid FROM keep_vector_tags
                       WHERE tag IN (SELECT value FROM json_each(?2)))",
                    (space, list(tags)),
                    score,
                ),
            }?;
            if scored.len() > k {
                let (_, last, _) = scored.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
                let least = last.0;
                scored.retain(|(s, _)| *s >= least);
            }
            let mut hits = Vec::with_capacity(scored.len());
            for (score, rid) in scored {
                let id = conn.one(
                    "SELECT id FROM keep_vector_points WHERE rid = ?1",
                    [rid],
                    |r| r.get(0),
                )?;
                hits.extend(id.map(|id| ScoredId { id, score }));
            }
            Ok(keep_store::rank(hits, k))
        });
        found.await.map_err(|Failed(e)| e)
    }
}

#[async_trait]
impl VectorIndex for SqliteVectorIndex {
    fn capabilities(&self) -> VectorCapabilities {
        VectorCapabilities {
            backend: BACKEND.into(),
            distance: Distance::Cosine,
            max_dimensions: MAX_DIMENSIONS,
            read_your_writes: true,
            namespace_filter: true,
            exact_search: true,
        }
    }

    async fn probe(&self) -> Result<()> {
        let answered = self.db.read(|conn| {
            conn.one("SELECT 1 FROM keep_vector_collections", [], |_| Ok(()))?;
            Ok(())
        });
        answered.await.map_err(|Failed(e)| e)
    }

    async fn ensure_collection(&self, collection: &str, wanted: usize) -> Result<()> {
        if wanted == 0 || wanted > MAX_DIMENSIONS {
            return Err(StoreError::Capability(format!(
                "{wanted} dimensions; {BACKEND} stores 1 to {MAX_DIMENSIONS}"
            )));
        }
        let made = self.db.write(|tx| {
            tx.run(
                "INSERT INTO keep_vector_collections (name, dimensions) VALUES (?1, ?2)
                 ON CONFLICT (name) DO NOTHING",
                (collection, wanted as i64),
            )?;
            Ok(fits(dimensions(tx, collection)?, wanted)?)
        });
        made.await.map_err(|Failed(e)| e)
    }

    async fn upsert(
        &self,
        collection: &str,
        namespace: &str,
        points: &[VectorPoint],
    ) -> Result<()> {
        let rows: Vec<Vec<u8>> = points.iter().map(|p| to_bytes(&unit(&p.vector))).collect();
        let stored = self.db.write(|tx| {
            let expected = dimensions(tx, collection)?;
            for p in points {
                fits(expected, p.vector.len())?;
            }
            if points.is_empty() {
                return Ok(());
            }
            tx.run(
                "INSERT INTO keep_vector_spaces (collection, namespace) VALUES (?1, ?2)
                 ON CONFLICT DO NOTHING",
                [collection, namespace],
            )?;
            let space = space(tx, collection, namespace)?;
            for (p, vector) in points.iter().zip(&rows) {
                let rid: i64 = tx
                    .prepare_cached(
                        "INSERT INTO keep_vector_points (space, id, vector) VALUES (?1, ?2, ?3)
                         ON CONFLICT (space, id) DO UPDATE SET vector = excluded.vector
                         RETURNING rid",
                    )?
                    .query_row((space, &p.id, vector), |r| r.get(0))?;
                tx.run("DELETE FROM keep_vector_tags WHERE rid = ?1", [rid])?;
                for tag in &p.tags {
                    tx.run(
                        "INSERT INTO keep_vector_tags (tag, rid) VALUES (?1, ?2)
                         ON CONFLICT DO NOTHING",
                        (tag, rid),
                    )?;
                }
            }
            Ok(())
        });
        stored.await.map_err(|Failed(e)| e)
    }

    async fn search(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
    ) -> Result<Vec<ScoredId>> {
        self.nearest(collection, namespace, query, k, None).await
    }

    async fn search_tagged(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
        tags: &[String],
    ) -> Result<Vec<ScoredId>> {
        self.nearest(collection, namespace, query, k, Some(tags))
            .await
    }

    async fn delete_namespace(&self, collection: &str, namespace: &str) -> Result<()> {
        let deleted = self.db.write(|tx| {
            let n = tx.run(
                "DELETE FROM keep_vector_spaces WHERE collection = ?1 AND namespace = ?2",
                [collection, namespace],
            )?;
            if n > 0 {
                tx.erases();
            }
            Ok(())
        });
        deleted.await.map_err(|Failed(e)| e)
    }

    async fn delete_points(&self, collection: &str, namespace: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let deleted = self.db.write(|tx| {
            let Some(space) = space(tx, collection, namespace)? else {
                return Ok(());
            };
            let n = tx.run(
                "DELETE FROM keep_vector_points
                 WHERE space = ?1 AND id IN (SELECT value FROM json_each(?2))",
                (space, list(ids)),
            )?;
            if n > 0 {
                tx.erases();
            }
            Ok(())
        });
        deleted.await.map_err(|Failed(e)| e)
    }
}
