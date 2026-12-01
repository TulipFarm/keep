use std::sync::Arc;

use keep_postgres::PgVectorIndex;
use keep_qdrant::QdrantIndex;
use keep_store::InMemoryVectorIndex;

use crate::engine::Knowledge;
use crate::ledger::Result;
use crate::memory_ledger::MemoryLedger;
use crate::pg_ledger::PgLedger;

pub fn in_memory() -> Knowledge {
    Knowledge::new(
        Arc::new(MemoryLedger::new()),
        Some((Arc::new(InMemoryVectorIndex::new()), "memory".into())),
    )
}

pub async fn postgres_vector(postgres_url: &str) -> Result<Knowledge> {
    let ledger = PgLedger::connect(postgres_url).await?;
    let index = PgVectorIndex::connect(postgres_url).await?;
    Ok(Knowledge::new(
        Arc::new(ledger),
        Some((Arc::new(index), "pgvector".into())),
    ))
}

pub async fn postgres_qdrant(
    postgres_url: &str,
    qdrant_url: &str,
    qdrant_api_key: Option<String>,
) -> Result<Knowledge> {
    postgres_qdrant_with_ca(postgres_url, qdrant_url, qdrant_api_key, None).await
}

pub async fn postgres_qdrant_with_ca(
    postgres_url: &str,
    qdrant_url: &str,
    qdrant_api_key: Option<String>,
    qdrant_ca: Option<&[u8]>,
) -> Result<Knowledge> {
    let index = QdrantIndex::connect(qdrant_url, qdrant_api_key, qdrant_ca)?;
    let ledger = PgLedger::connect(postgres_url).await?;
    Ok(Knowledge::new(
        Arc::new(ledger),
        Some((Arc::new(index), "qdrant".into())),
    ))
}
