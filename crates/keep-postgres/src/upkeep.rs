use keep_store::StoreError;
use tokio_postgres::Client;

use crate::{EXACT_SEARCH_MAX_ITEMS, HNSW_MAX_DIMENSIONS, backend};

const OWN_INDEX_MAX_SHARE: f64 = 0.5;
const OWN_INDEX_DROP_SHARE: f64 = 0.7;
const OWN_INDEX_DROP_ITEMS: f64 = EXACT_SEARCH_MAX_ITEMS as f64 / 2.0;
const OWN_INDEX_LIMIT: usize = 64;

const NAMESPACE_SIZES: &str = "
    SELECT f.namespace, c.reltuples::float8 * f.share::float8 AS items, f.share::float8 AS share
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    JOIN pg_stats s ON s.schemaname = n.nspname AND s.tablename = c.relname
                   AND s.attname = 'namespace'
    CROSS JOIN LATERAL unnest(s.most_common_vals::text::text[], s.most_common_freqs)
        AS f(namespace, share)
    WHERE c.oid = to_regclass($1) AND c.reltuples > 0";

pub(crate) async fn estimated_items(
    client: &Client,
    table: &str,
    namespace: &str,
) -> Result<Option<f64>, StoreError> {
    Ok(client
        .query_opt(
            &format!("SELECT items FROM ({NAMESPACE_SIZES}) sizes WHERE namespace = $2"),
            &[&table, &namespace],
        )
        .await
        .map_err(backend)?
        .map(|r| r.get(0)))
}

struct Namespace {
    name: String,
    index: String,
    items: f64,
    share: f64,
}

struct OwnIndex {
    name: String,
    qualified: String,
    valid: bool,
}

async fn namespaces(client: &Client, table: &str) -> Result<Vec<Namespace>, StoreError> {
    Ok(client
        .query(
            &format!(
                "SELECT namespace, 'keep_hnsw_' || md5($1 || '/' || namespace), items, share
                 FROM ({NAMESPACE_SIZES}) sizes ORDER BY items DESC"
            ),
            &[&table],
        )
        .await
        .map_err(backend)?
        .iter()
        .map(|r| Namespace {
            name: r.get(0),
            index: r.get(1),
            items: r.get(2),
            share: r.get(3),
        })
        .collect())
}

async fn own_indexes(client: &Client, table: &str) -> Result<Vec<OwnIndex>, StoreError> {
    Ok(client
        .query(
            "SELECT c.relname::text, format('%I.%I', n.nspname, c.relname), i.indisvalid
             FROM pg_index i
             JOIN pg_class c ON c.oid = i.indexrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE i.indrelid = to_regclass($1) AND starts_with(c.relname::text, 'keep_hnsw_')",
            &[&table],
        )
        .await
        .map_err(backend)?
        .iter()
        .map(|r| OwnIndex {
            name: r.get(0),
            qualified: r.get(1),
            valid: r.get(2),
        })
        .collect())
}

pub(crate) async fn run(client: &Client, table: &str, dimensions: usize) -> Result<(), StoreError> {
    if dimensions > HNSW_MAX_DIMENSIONS {
        return Ok(());
    }
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended('keep_own_vector_indexes', 0))",
            &[],
        )
        .await
        .map_err(backend)?
        .get(0);
    if !locked {
        return Ok(());
    }
    let namespaces = namespaces(client, table).await?;
    let mut kept = Vec::new();
    for index in own_indexes(client, table).await? {
        let useful = namespaces.iter().any(|n| {
            n.index == index.name
                && n.items >= OWN_INDEX_DROP_ITEMS
                && n.share <= OWN_INDEX_DROP_SHARE
        });
        if index.valid && useful {
            kept.push(index.name);
        } else {
            client
                .batch_execute(&format!(
                    "DROP INDEX CONCURRENTLY IF EXISTS {}",
                    index.qualified
                ))
                .await
                .map_err(backend)?;
        }
    }
    client
        .batch_execute("SET max_parallel_maintenance_workers = 0")
        .await
        .map_err(backend)?;
    let missing = namespaces.iter().filter(|n| {
        n.items > EXACT_SEARCH_MAX_ITEMS as f64
            && n.share < OWN_INDEX_MAX_SHARE
            && !kept.contains(&n.index)
    });
    for n in missing.take(OWN_INDEX_LIMIT.saturating_sub(kept.len())) {
        let literal: String = client
            .query_one("SELECT quote_literal($1::text)", &[&n.name])
            .await
            .map_err(backend)?
            .get(0);
        client
            .batch_execute(&format!(
                "CREATE INDEX CONCURRENTLY {} ON {table}
                 USING hnsw (embedding vector_cosine_ops) WHERE namespace = {literal}",
                n.index
            ))
            .await
            .map_err(backend)?;
    }
    Ok(())
}
