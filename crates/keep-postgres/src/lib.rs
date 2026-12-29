use async_trait::async_trait;
use keep_store::{Distance, ScoredId, StoreError, VectorCapabilities, VectorIndex, VectorPoint};
use pgvector::Vector;

use tokio_postgres::{Client, types::ToSql};

pub mod connect;
pub mod pool;
mod upkeep;
pub use connect::{ConnectError, connect};
pub use pool::{
    DEFAULT_MAX_CONNECTIONS, JOURNAL_MAX_CONNECTIONS, PgPool, PooledClient, component_pool_size,
    max_connections_from_env,
};

pub struct PgVectorIndex {
    url: String,
    pool: PgPool,
}

fn backend(e: impl std::fmt::Display) -> StoreError {
    StoreError::Backend(e.to_string())
}

fn table_for(collection: &str) -> Result<String, StoreError> {
    let ok = !collection.is_empty()
        && collection.len() <= 48
        && collection
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(format!("keep_vectors_{collection}"))
    } else {
        Err(StoreError::Capability(format!(
            "collection name {collection:?} must be 1-48 chars of [a-z0-9_]"
        )))
    }
}

const HNSW_MAX_DIMENSIONS: usize = 2000;
const HNSW_EF_SEARCH_DEFAULT: usize = 40;
const HNSW_EF_SEARCH_MAX: usize = 1000;
const EXACT_SEARCH_MAX_ITEMS: usize = 10_000;
const INDEXED_TAGS_MAX: usize = 64;
const TAG_SAMPLE_ITEMS: i64 = 256;
const UPSERT_BATCH_SIZE: usize = 128;

fn collection_ddl(table: &str, dimensions: usize) -> String {
    let mut sql = format!(
        "CREATE TABLE IF NOT EXISTS {table} (
             namespace text NOT NULL,
             id text NOT NULL,
             embedding vector({dimensions}) NOT NULL,
             tags text[] NOT NULL DEFAULT '{{}}',
             PRIMARY KEY (namespace, id)
         );
         ALTER TABLE {table} ADD COLUMN IF NOT EXISTS tags text[] NOT NULL DEFAULT '{{}}';
         CREATE INDEX IF NOT EXISTS {table}_tags ON {table} USING gin (tags);"
    );
    if dimensions <= HNSW_MAX_DIMENSIONS {
        sql.push_str(&format!(
            "\nCREATE INDEX IF NOT EXISTS {table}_embedding_hnsw ON {table} USING hnsw (embedding vector_cosine_ops);"
        ));
    }
    sql
}

fn build_upsert_sql(table: &str, count: usize) -> String {
    let mut sql = format!("INSERT INTO {table} (namespace, id, embedding, tags) VALUES ");
    for i in 0..count {
        if i > 0 {
            sql.push_str(", ");
        }
        let base = 2 + i * 3;
        sql.push_str(&format!("($1, ${}, ${}, ${})", base, base + 1, base + 2));
    }
    sql.push_str(
        " ON CONFLICT (namespace, id) DO UPDATE SET embedding = EXCLUDED.embedding, tags = EXCLUDED.tags",
    );
    sql
}

fn tag_filter(tags: Option<&[String]>, param: &str) -> String {
    match tags {
        None => format!("{param}::text[] IS NULL"),
        Some(t) if t.len() <= INDEXED_TAGS_MAX => format!("tags && {param}::text[]"),
        Some(_) => {
            format!("EXISTS (SELECT 1 FROM unnest(tags) tag WHERE tag = ANY({param}::text[]))")
        }
    }
}

async fn ddl(client: &Client, sql: &str) -> Result<(), tokio_postgres::Error> {
    match client.batch_execute(sql).await {
        Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => Ok(()),
        other => other,
    }
}

async fn collection_is_ready(
    client: &Client,
    table: &str,
    dimensions: usize,
) -> Result<bool, StoreError> {
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_attribute
                            WHERE attrelid = to_regclass($1) AND attname = 'tags')
                AND to_regclass($1 || '_tags') IS NOT NULL
                AND ($2 OR to_regclass($1 || '_embedding_hnsw') IS NOT NULL)",
            &[&table, &(dimensions > HNSW_MAX_DIMENSIONS)],
        )
        .await
        .map_err(backend)?;
    Ok(row.get(0))
}

pub async fn ensure_vector_extension(client: &Client) -> Result<(), tokio_postgres::Error> {
    ddl(client, "CREATE EXTENSION IF NOT EXISTS vector").await
}

async fn open(url: &str) -> Result<Client, StoreError> {
    let client = connect(url).await.map_err(backend)?;
    ensure_vector_extension(&client).await.map_err(backend)?;
    ddl(
        &client,
        "CREATE TABLE IF NOT EXISTS keep_vector_collections (
             name text PRIMARY KEY,
             dimensions integer NOT NULL CHECK (dimensions > 0)
         )",
    )
    .await
    .map_err(backend)?;
    Ok(client)
}

impl PgVectorIndex {
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        let initial = open(url).await?;
        let pool = PgPool::with_initial(url, None, component_pool_size(), initial);
        Ok(Self {
            url: url.to_owned(),
            pool,
        })
    }

    async fn client(&self) -> Result<PooledClient, StoreError> {
        self.pool.get().await.map_err(backend)
    }

    async fn nearest(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
        tags: Option<&[String]>,
    ) -> Result<Vec<ScoredId>, StoreError> {
        let table = table_for(collection)?;
        let dims = self.dimensions(collection).await?;
        if query.len() != dims {
            return Err(StoreError::DimensionMismatch {
                expected: dims,
                got: query.len(),
            });
        }
        let q = Vector::from(query.to_vec());
        let limit = i64::try_from(k).map_err(backend)?;
        let params: [&(dyn ToSql + Sync); 4] = [&q, &namespace, &limit, &tags];
        let wanted = tag_filter(tags, "$4");
        let mut client = self.client().await?;
        client.cancel_if_dropped();
        let mut rows = Vec::new();
        let mut complete = false;
        if dims <= HNSW_MAX_DIMENSIONS
            && k <= EXACT_SEARCH_MAX_ITEMS
            && Self::matches_exceed_exact_limit(&client, &table, namespace, tags).await?
        {
            let tx = client.transaction().await.map_err(backend)?;
            tx.batch_execute(&format!(
                "SET LOCAL hnsw.ef_search = {};
                 SET LOCAL hnsw.iterative_scan = strict_order",
                k.clamp(HNSW_EF_SEARCH_DEFAULT, HNSW_EF_SEARCH_MAX)
            ))
            .await
            .map_err(backend)?;
            rows = tx
                .query(
                    &format!(
                        "SELECT id, (1 - (embedding <=> $1))::real AS score FROM {table}
                         WHERE namespace = $2 AND {wanted}
                         ORDER BY embedding <=> $1, id
                         LIMIT $3"
                    ),
                    &params,
                )
                .await
                .map_err(backend)?;
            tx.commit().await.map_err(backend)?;
            complete = rows.len() >= k;
        }
        if !complete {
            rows = client
                .query(
                    &format!(
                        "WITH scored AS MATERIALIZED (
                             SELECT id, embedding <=> $1 AS distance FROM {table}
                             WHERE namespace = $2 AND {wanted}
                         )
                         SELECT id, (1 - distance)::real AS score FROM scored
                         ORDER BY distance, id
                         LIMIT $3"
                    ),
                    &params,
                )
                .await
                .map_err(backend)?;
        }
        client.finished();
        let hits = rows
            .iter()
            .map(|r| ScoredId {
                id: r.get(0),
                score: r.get::<_, Option<f32>>(1).unwrap_or(0.0),
            })
            .collect();
        Ok(keep_store::rank(hits, k))
    }

    async fn matches_exceed_exact_limit(
        client: &Client,
        table: &str,
        namespace: &str,
        tags: Option<&[String]>,
    ) -> Result<bool, StoreError> {
        if tags.is_none_or(|t| t.len() > INDEXED_TAGS_MAX)
            && let Some(items) = upkeep::estimated_items(client, table, namespace).await?
        {
            let share = match tags {
                Some(t) => Self::sampled_share(client, table, namespace, t).await?,
                None => 1.0,
            };
            return Ok(items * share > EXACT_SEARCH_MAX_ITEMS as f64);
        }
        let wanted = tag_filter(tags, "$2");
        let row = client
            .query_one(
                &format!(
                    "SELECT count(*) FROM (
                         SELECT 1 FROM {table}
                         WHERE namespace = $1 AND {wanted}
                         LIMIT {}
                     ) matches",
                    EXACT_SEARCH_MAX_ITEMS + 1
                ),
                &[&namespace, &tags],
            )
            .await
            .map_err(backend)?;
        Ok(row.get::<_, i64>(0) > EXACT_SEARCH_MAX_ITEMS as i64)
    }

    async fn sampled_share(
        client: &Client,
        table: &str,
        namespace: &str,
        tags: &[String],
    ) -> Result<f64, StoreError> {
        let wanted = tag_filter(Some(tags), "$2");
        let row = client
            .query_one(
                &format!(
                    "SELECT coalesce(avg(({wanted})::int), 0)::float8 FROM (
                         SELECT tags FROM {table} WHERE namespace = $1
                         ORDER BY id LIMIT {TAG_SAMPLE_ITEMS}
                     ) sample"
                ),
                &[&namespace, &tags],
            )
            .await
            .map_err(backend)?;
        Ok(row.get(0))
    }

    async fn dimensions(&self, collection: &str) -> Result<usize, StoreError> {
        let row = self
            .client()
            .await?
            .query_opt(
                "SELECT dimensions FROM keep_vector_collections WHERE name = $1",
                &[&collection],
            )
            .await
            .map_err(backend)?
            .ok_or_else(|| StoreError::UnknownCollection(collection.into()))?;
        Ok(row.get::<_, i32>(0) as usize)
    }
}

#[async_trait]
impl VectorIndex for PgVectorIndex {
    fn capabilities(&self) -> VectorCapabilities {
        VectorCapabilities {
            backend: "postgres-pgvector".into(),
            distance: Distance::Cosine,
            max_dimensions: 16_000,
            read_your_writes: true,
            namespace_filter: true,
            exact_search: false,
        }
    }

    async fn probe(&self) -> Result<(), StoreError> {
        let client = self.client().await?;
        match client.simple_query("SELECT 1").await {
            Ok(_) => Ok(()),
            Err(e) => {
                client.discard();
                Err(backend(e))
            }
        }
    }

    async fn ensure_collection(
        &self,
        collection: &str,
        dimensions: usize,
    ) -> Result<(), StoreError> {
        let table = table_for(collection)?;
        let dims = i32::try_from(dimensions).map_err(backend)?;
        self.client()
            .await?
            .execute(
                "INSERT INTO keep_vector_collections (name, dimensions) VALUES ($1, $2)
                 ON CONFLICT (name) DO NOTHING",
                &[&collection, &dims],
            )
            .await
            .map_err(backend)?;
        let existing = self.dimensions(collection).await?;
        if existing != dimensions {
            return Err(StoreError::DimensionMismatch {
                expected: existing,
                got: dimensions,
            });
        }
        let client = self.client().await?;
        if collection_is_ready(&client, &table, dimensions).await? {
            return Ok(());
        }
        ddl(&client, &collection_ddl(&table, dimensions))
            .await
            .map_err(backend)
    }

    async fn maintain(&self, collection: &str) -> Result<(), StoreError> {
        let table = table_for(collection)?;
        let dimensions = self.dimensions(collection).await?;
        let client = connect(&self.url).await.map_err(backend)?;
        upkeep::run(&client, &table, dimensions).await
    }

    async fn upsert(
        &self,
        collection: &str,
        namespace: &str,
        points: &[VectorPoint],
    ) -> Result<(), StoreError> {
        let table = table_for(collection)?;
        let dims = self.dimensions(collection).await?;
        if let Some(p) = points.iter().find(|p| p.vector.len() != dims) {
            return Err(StoreError::DimensionMismatch {
                expected: dims,
                got: p.vector.len(),
            });
        }
        if points.is_empty() {
            return Ok(());
        }
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(backend)?;
        for chunk in points.chunks(UPSERT_BATCH_SIZE) {
            let sql = build_upsert_sql(&table, chunk.len());
            let vectors: Vec<Vector> = chunk
                .iter()
                .map(|p| Vector::from(p.vector.clone()))
                .collect();
            let mut params: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(1 + chunk.len() * 3);
            params.push(&namespace);
            for (p, v) in chunk.iter().zip(&vectors) {
                params.push(&p.id);
                params.push(v);
                params.push(&p.tags);
            }
            tx.execute(&sql, &params).await.map_err(backend)?;
        }
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn search(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
    ) -> Result<Vec<ScoredId>, StoreError> {
        self.nearest(collection, namespace, query, k, None).await
    }

    async fn search_tagged(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
        tags: &[String],
    ) -> Result<Vec<ScoredId>, StoreError> {
        if tags.is_empty() {
            return Ok(Vec::new());
        }
        self.nearest(collection, namespace, query, k, Some(tags))
            .await
    }

    async fn delete_namespace(&self, collection: &str, namespace: &str) -> Result<(), StoreError> {
        let table = table_for(collection)?;
        self.client()
            .await?
            .execute(
                &format!("DELETE FROM {table} WHERE namespace = $1"),
                &[&namespace],
            )
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn delete_points(
        &self,
        collection: &str,
        namespace: &str,
        ids: &[String],
    ) -> Result<(), StoreError> {
        let table = table_for(collection)?;
        if ids.is_empty() || self.dimensions(collection).await.is_err() {
            return Ok(());
        }
        self.client()
            .await?
            .execute(
                &format!("DELETE FROM {table} WHERE namespace = $1 AND id = ANY($2)"),
                &[&namespace, &ids],
            )
            .await
            .map_err(backend)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_names_cannot_inject_sql() {
        assert_eq!(table_for("bench_dev").unwrap(), "keep_vectors_bench_dev");
        assert!(table_for("x; DROP TABLE y").is_err());
        assert!(table_for("Upper").is_err());
        assert!(table_for("").is_err());
    }

    #[test]
    fn collection_ddl_adds_hnsw_up_to_pgvector_limit() {
        let small = collection_ddl("keep_vectors_k", 384);
        assert!(small.contains("USING hnsw (embedding vector_cosine_ops)"));
        let edge = collection_ddl("keep_vectors_k", 2000);
        assert!(edge.contains("USING hnsw (embedding vector_cosine_ops)"));
        let large = collection_ddl("keep_vectors_k", 3072);
        assert!(!large.contains("USING hnsw"));
    }

    #[test]
    fn build_upsert_sql_batches_placeholders() {
        let sql = build_upsert_sql("keep_vectors_k", 2);
        assert!(sql.contains("VALUES ($1, $2, $3, $4), ($1, $5, $6, $7)"));
        assert!(sql.contains("ON CONFLICT (namespace, id) DO UPDATE"));
    }
}
