use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use keep_store::ScoredId;
use tokio::sync::Mutex;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, GenericClient, Row, Transaction};

use crate::engine::namespace;
use crate::ledger::{
    ApplyOutcome, ChangeSet, EntityStat, GraphSlice, IndexInputs, IngestBatch, IngestReport,
    KnowledgeError, Ledger, MAX_JOB_ATTEMPTS, Projection, PurgeReport, Result, Revision,
    SourceStat, StoredVector, normalize_name, retry_delay, revision_plan,
};
use crate::memory_ledger::{LEASE_SECONDS, splice_versions};
use crate::model::{
    Chunk, Entity, Episode, ErasureEntry, Evidence, Fact, FactStatus, FactVersion, Job, JobCounts,
    JobKind, JobQueue, JobState, Lane, NewJob, Source, SourceKind, Time, TimeBasis, digest_hex,
};
use crate::operation::{
    DocumentError, DocumentResult, DocumentState, OperationCounts, OperationPage, OperationRef,
    PageRequest, Recorded, writable,
};
use crate::summary::{StoredSummary, SummaryClaim, SummarySaved, digest_of};

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "knowledge_0001_ledger",
        include_str!("../migrations/knowledge_0001_ledger.sql"),
    ),
    (
        "knowledge_0002_source_metadata",
        include_str!("../migrations/knowledge_0002_source_metadata.sql"),
    ),
    (
        "knowledge_0003_episode_cascade_indexes",
        include_str!("../migrations/knowledge_0003_episode_cascade_indexes.sql"),
    ),
    (
        "knowledge_0004_stored_vectors",
        include_str!("../migrations/knowledge_0004_stored_vectors.sql"),
    ),
    (
        "knowledge_0005_job_indexes",
        include_str!("../migrations/knowledge_0005_job_indexes.sql"),
    ),
    (ORPHAN_FACTS, ""),
    (
        "knowledge_0007_job_lanes",
        include_str!("../migrations/knowledge_0007_job_lanes.sql"),
    ),
    (
        "knowledge_0008_ingest_operations",
        include_str!("../migrations/knowledge_0008_ingest_operations.sql"),
    ),
    (
        "knowledge_0009_summaries",
        include_str!("../migrations/knowledge_0009_summaries.sql"),
    ),
];

const ORPHAN_FACTS: &str = "knowledge_0006_orphan_facts";

const NEXT_DUE_CORPUS: &str = "SELECT corpus FROM knowledge_jobs
     WHERE state IN ('pending', 'retry_scheduled', 'running')
       AND lane = $1 AND corpus > $2 AND next_attempt_at <= $3
     ORDER BY corpus LIMIT 1";

const JOB_QUEUE: &str = "SELECT lane, state, count(*) AS n,
       min(next_attempt_at) FILTER (WHERE next_attempt_at <= $1) AS due
     FROM knowledge_jobs WHERE state IN ('pending', 'retry_scheduled', 'running') GROUP BY lane, state
     UNION ALL
     SELECT lane, 'failed', count(*), NULL FROM knowledge_jobs WHERE state = 'failed' GROUP BY lane";

const PRUNE_SUCCEEDED: &str = "DELETE FROM knowledge_jobs WHERE id = ANY(ARRAY(
       SELECT id FROM knowledge_jobs WHERE state = 'succeeded' AND next_attempt_at < $1
       ORDER BY next_attempt_at LIMIT $2))";
const PRUNE_FAILED: &str = "DELETE FROM knowledge_jobs WHERE id = ANY(ARRAY(
       SELECT id FROM knowledge_jobs WHERE state = 'failed' AND next_attempt_at < $1
       ORDER BY next_attempt_at LIMIT $2))";

const FAIL_DOCUMENTS: &str = "UPDATE knowledge_operation_documents d
     SET state = 'failed', error = $3
     FROM (SELECT id FROM knowledge_operation_documents
           WHERE corpus = $1 AND state = 'stored' AND source_id IN (
             SELECT source_id FROM knowledge_episodes WHERE corpus = $1 AND id = $2
             UNION ALL
             SELECT source_id FROM knowledge_chunks WHERE corpus = $1 AND id = $2
             UNION ALL
             SELECT source_id FROM knowledge_evidence WHERE corpus = $1 AND fact_id = $2)
           ORDER BY id FOR UPDATE) AS hit
     WHERE d.corpus = $1 AND d.id = hit.id";

const SETTLE_DOCUMENTS: &str = "WITH open AS MATERIALIZED (
       SELECT target FROM knowledge_jobs
       WHERE corpus = $1 AND state IN ('pending', 'retry_scheduled', 'running')),
     busy AS MATERIALIZED (
       SELECT e.source_id FROM open JOIN knowledge_episodes e ON e.corpus = $1 AND e.id = open.target
       UNION
       SELECT c.source_id FROM open JOIN knowledge_chunks c ON c.corpus = $1 AND c.id = open.target
       UNION
       SELECT v.source_id FROM open JOIN knowledge_evidence v ON v.corpus = $1 AND v.fact_id = open.target),
     idle AS (
       SELECT id FROM knowledge_operation_documents
       WHERE corpus = $1 AND operation_id = $2 AND state = 'stored'
         AND source_id NOT IN (SELECT source_id FROM busy)
       ORDER BY id FOR UPDATE SKIP LOCKED)
     UPDATE knowledge_operation_documents d SET state = 'indexed'
     FROM idle WHERE d.corpus = $1 AND d.operation_id = $2 AND d.id = idle.id";

pub struct PgLedger {
    url: String,
    pool: keep_postgres::PgPool,
    probe: Mutex<Option<Client>>,
}

const DEADLOCK: &str = "deadlock detected";
const RACED: &str = "another call stored the same record first";
const UNSTORABLE: [SqlState; 3] = [
    SqlState::CHARACTER_NOT_IN_REPERTOIRE,
    SqlState::UNTRANSLATABLE_CHARACTER,
    SqlState::PROGRAM_LIMIT_EXCEEDED,
];
const DEADLOCK_ATTEMPTS: usize = 5;

fn db(e: impl std::error::Error + 'static) -> KnowledgeError {
    let any: &(dyn std::error::Error + 'static) = &e;
    let code = any
        .downcast_ref::<tokio_postgres::Error>()
        .and_then(|e| e.code());
    if code == Some(&SqlState::T_R_DEADLOCK_DETECTED) {
        return KnowledgeError::Storage(DEADLOCK.into());
    }
    if code == Some(&SqlState::UNIQUE_VIOLATION) {
        return KnowledgeError::Storage(RACED.into());
    }
    if code.is_some_and(|c| UNSTORABLE.contains(c)) {
        return KnowledgeError::Invalid(
            "a value cannot be stored: it has a NUL character or is too long".into(),
        );
    }
    KnowledgeError::Storage(e.to_string())
}

fn raced<T>(r: &Result<T>) -> bool {
    deadlocked(r) || matches!(r, Err(KnowledgeError::Storage(m)) if m == RACED)
}

fn deadlocked<T>(r: &Result<T>) -> bool {
    matches!(r, Err(KnowledgeError::Storage(m)) if m == DEADLOCK)
}

impl PgLedger {
    pub async fn connect(url: &str) -> Result<Self> {
        let mut client = open(url).await?;
        migrate(&mut client).await?;
        let pool = keep_postgres::PgPool::with_initial(
            url,
            None,
            keep_postgres::component_pool_size(),
            client,
        );
        Ok(Self {
            url: url.into(),
            pool,
            probe: Mutex::new(None),
        })
    }

    async fn client(&self) -> Result<keep_postgres::PooledClient> {
        self.pool.get().await.map_err(db)
    }
}

async fn open(url: &str) -> Result<Client> {
    keep_postgres::connect(url).await.map_err(db)
}

async fn migrate(client: &mut Client) -> Result<()> {
    let tx = client.transaction().await.map_err(db)?;
    tx.batch_execute(
        "SELECT pg_advisory_xact_lock(hashtext('keep_knowledge_migrations'));
         CREATE TABLE IF NOT EXISTS knowledge_schema_migrations (
             version text PRIMARY KEY,
             applied_at timestamptz NOT NULL DEFAULT now()
         );",
    )
    .await
    .map_err(db)?;
    for (version, sql) in MIGRATIONS {
        let done = tx
            .query_opt(
                "SELECT 1 FROM knowledge_schema_migrations WHERE version = $1",
                &[version],
            )
            .await
            .map_err(db)?
            .is_some();
        if !done {
            if *version == ORPHAN_FACTS {
                erase_orphan_facts(&tx).await?;
            } else {
                tx.batch_execute(sql).await.map_err(db)?;
            }
            tx.execute(
                "INSERT INTO knowledge_schema_migrations (version) VALUES ($1)",
                &[version],
            )
            .await
            .map_err(db)?;
        }
    }
    tx.commit().await.map_err(db)
}

fn source_row(r: &Row) -> Source {
    Source {
        corpus: r.get("corpus"),
        id: r.get("id"),
        partition: r.get("partition_label"),
        collection: r.get("collection"),
        title: r.get("title"),
        kind: SourceKind::parse(r.get("kind")),
        created_at: r.get("created_at"),
        metadata: serde_json::from_value(r.get("metadata")).unwrap_or_default(),
    }
}

fn episode_row(r: &Row) -> Episode {
    Episode {
        corpus: r.get("corpus"),
        id: r.get("id"),
        source_id: r.get("source_id"),
        partition: r.get("partition_label"),
        ordinal: r.get("ordinal"),
        speaker: r.get("speaker"),
        occurred_at: r.get("occurred_at"),
        recorded_at: r.get("recorded_at"),
        text: r.get("text"),
        content_hash: r.get("content_hash"),
    }
}

fn chunk_row(r: &Row) -> Chunk {
    Chunk {
        corpus: r.get("corpus"),
        id: r.get("id"),
        episode_id: r.get("episode_id"),
        source_id: r.get("source_id"),
        partition: r.get("partition_label"),
        ordinal: r.get("ordinal"),
        char_start: r.get("char_start"),
        char_end: r.get("char_end"),
        speaker: r.get("speaker"),
        text: r.get("text"),
        occurred_at: r.get("occurred_at"),
        recorded_at: r.get("recorded_at"),
    }
}

fn version_row(r: &Row) -> FactVersion {
    FactVersion {
        version: r.get("version"),
        valid_from: r.get("valid_from"),
        valid_to: r.get("valid_to"),
        valid_from_basis: TimeBasis::parse(r.get("valid_from_basis")),
        status: FactStatus::parse(r.get("status")),
        recorded_at: r.get("recorded_at"),
        invalidated_at: r.get("invalidated_at"),
        cause: r.get("cause"),
    }
}

fn evidence_row(r: &Row) -> Evidence {
    Evidence {
        corpus: r.get("corpus"),
        id: r.get("id"),
        fact_id: r.get("fact_id"),
        episode_id: r.get("episode_id"),
        source_id: r.get("source_id"),
        partition: r.get("partition_label"),
        char_start: r.get("char_start"),
        char_end: r.get("char_end"),
        quote: r.get("quote"),
        extractor: r.get("extractor"),
        recorded_at: r.get("recorded_at"),
    }
}

fn job_row(r: &Row) -> Job {
    Job {
        id: r.get("id"),
        corpus: r.get("corpus"),
        kind: JobKind::parse(r.get("kind")),
        target: r.get("target"),
        state: JobState::parse(r.get("state")),
        attempts: r.get("attempts"),
        max_attempts: r.get("max_attempts"),
        next_attempt_at: r.get("next_attempt_at"),
        lease: r.get("lease"),
        last_error: r.get("last_error"),
        lane: Lane::parse(r.get("lane")),
    }
}

async fn load_facts<C: GenericClient>(c: &C, corpus: &str, ids: &[String]) -> Result<Vec<Fact>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = c
        .query(
            "SELECT * FROM knowledge_facts WHERE corpus = $1 AND id = ANY($2)",
            &[&corpus, &ids],
        )
        .await
        .map_err(db)?;
    let mut facts: BTreeMap<String, Fact> = rows
        .iter()
        .map(|r| {
            let f = Fact {
                corpus: r.get("corpus"),
                id: r.get("id"),
                partition: r.get("partition_label"),
                subject: r.get("subject"),
                predicate: r.get("predicate"),
                object: r.get("object"),
                object_entity: r.get("object_entity"),
                text: r.get("text"),
                versions: vec![],
                evidence: vec![],
            };
            (f.id.clone(), f)
        })
        .collect();
    for r in c
        .query(
            "SELECT * FROM knowledge_fact_versions WHERE corpus = $1 AND fact_id = ANY($2)
             ORDER BY fact_id, version",
            &[&corpus, &ids],
        )
        .await
        .map_err(db)?
    {
        if let Some(f) = facts.get_mut(r.get::<_, &str>("fact_id")) {
            f.versions.push(version_row(&r));
        }
    }
    for r in c
        .query(
            "SELECT * FROM knowledge_evidence WHERE corpus = $1 AND fact_id = ANY($2)
             ORDER BY fact_id, recorded_at, id",
            &[&corpus, &ids],
        )
        .await
        .map_err(db)?
    {
        if let Some(f) = facts.get_mut(r.get::<_, &str>("fact_id")) {
            f.evidence.push(evidence_row(&r));
        }
    }
    Ok(ids.iter().filter_map(|id| facts.remove(id)).collect())
}

async fn load_entity<C: GenericClient>(
    c: &C,
    corpus: &str,
    id: &str,
    sources: Option<&[String]>,
) -> Result<Option<Entity>> {
    let Some(r) = c
        .query_opt(
            "SELECT * FROM knowledge_entities WHERE corpus = $1 AND id = $2",
            &[&corpus, &id],
        )
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let aliases = c
        .query(
            "SELECT DISTINCT alias FROM knowledge_entity_aliases
             WHERE corpus = $1 AND entity_id = $2 AND ($3::text[] IS NULL OR source_id = ANY($3))",
            &[&corpus, &id, &sources],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect();
    Ok(Some(Entity {
        corpus: r.get("corpus"),
        id: r.get("id"),
        partition: r.get("partition_label"),
        name: r.get("name"),
        kind: r.get("kind"),
        aliases,
    }))
}

async fn bump(tx: &Transaction<'_>, corpus: &str, partition: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO knowledge_partitions (corpus, partition_label, generation) VALUES ($1, $2, 1)
         ON CONFLICT (corpus, partition_label)
         DO UPDATE SET generation = knowledge_partitions.generation + 1",
        &[&corpus, &partition],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn hold_operation(
    tx: &Transaction<'_>,
    corpus: &str,
    operation: &OperationRef,
) -> Result<()> {
    let held = tx
        .query_opt(
            "SELECT closed FROM knowledge_operations WHERE corpus = $1 AND id = $2 FOR SHARE",
            &[&corpus, &operation.id],
        )
        .await
        .map_err(db)?;
    writable(held.map(|r| r.get(0)))
}

fn document_row(r: &Row) -> Result<DocumentResult> {
    let error: Option<serde_json::Value> = r.get("error");
    let state: &str = r.get("state");
    Ok(DocumentResult {
        source_id: r.get("source_id"),
        state: DocumentState::parse(state)
            .ok_or_else(|| KnowledgeError::Storage(format!("unknown document state {state:?}")))?,
        error: error.map(serde_json::from_value).transpose().map_err(db)?,
    })
}

async fn recorded<C: GenericClient>(
    c: &C,
    corpus: &str,
    operation: &str,
    source_ids: &[String],
) -> Result<Vec<Recorded>> {
    c.query(
        "SELECT source_id, digest, state, error FROM knowledge_operation_documents
         WHERE corpus = $1 AND operation_id = $2 AND source_id = ANY($3)",
        &[&corpus, &operation, &source_ids],
    )
    .await
    .map_err(db)?
    .iter()
    .map(|r| {
        Ok(Recorded {
            digest: r.get("digest"),
            result: document_row(r)?,
        })
    })
    .collect()
}

async fn record(
    tx: &Transaction<'_>,
    corpus: &str,
    operation: &OperationRef,
    result: &DocumentResult,
) -> Result<()> {
    let error = result.error.as_ref().map(serde_json::to_value);
    tx.execute(
        "INSERT INTO knowledge_operation_documents
           (corpus, operation_id, source_id, digest, state, error)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (corpus, operation_id, source_id)
         DO UPDATE SET digest = excluded.digest, state = excluded.state, error = excluded.error",
        &[
            &corpus,
            &operation.id,
            &result.source_id,
            &operation.digest,
            &result.state.as_str(),
            &error.transpose().map_err(db)?,
        ],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn unrecord(
    tx: &Transaction<'_>,
    corpus: &str,
    partition: Option<&str>,
    source_ids: &[String],
) -> Result<()> {
    tx.execute(
        "DELETE FROM knowledge_operation_documents d USING knowledge_operations o
         WHERE d.corpus = $1 AND d.source_id = ANY($2)
           AND o.corpus = d.corpus AND o.id = d.operation_id
           AND ($3::text IS NULL OR o.partition_label = $3)",
        &[&corpus, &source_ids, &partition],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn enqueue_tx<C: GenericClient>(
    c: &C,
    corpus: &str,
    jobs: &[NewJob],
    now: Time,
) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let kinds: Vec<&str> = jobs.iter().map(|j| j.kind.as_str()).collect();
    let targets: Vec<&str> = jobs.iter().map(|j| j.target.as_str()).collect();
    let lanes: Vec<&str> = jobs.iter().map(|j| j.lane.as_str()).collect();
    c.execute(
        "INSERT INTO knowledge_jobs (corpus, kind, target, state, attempts, max_attempts, next_attempt_at, lane)
         SELECT $1, j.kind, j.target, 'pending', 0, $4, $5, j.lane
         FROM unnest($2::text[], $3::text[], $6::text[])
           WITH ORDINALITY AS j(kind, target, lane, n)
         ORDER BY j.n",
        &[
            &corpus,
            &kinds,
            &targets,
            &MAX_JOB_ATTEMPTS,
            &now,
            &lanes,
        ],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn insert_version<C: GenericClient>(
    c: &C,
    corpus: &str,
    fact_id: &str,
    v: &FactVersion,
) -> Result<()> {
    c.execute(
        "INSERT INTO knowledge_fact_versions
         (corpus, fact_id, version, valid_from, valid_to, valid_from_basis, status, recorded_at, invalidated_at, cause)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        &[
            &corpus,
            &fact_id,
            &v.version,
            &v.valid_from,
            &v.valid_to,
            &v.valid_from_basis.as_str(),
            &v.status.as_str(),
            &v.recorded_at,
            &v.invalidated_at,
            &v.cause,
        ],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn insert_evidence<C: GenericClient>(c: &C, e: &Evidence) -> Result<()> {
    c.execute(
        "INSERT INTO knowledge_evidence
         (corpus, id, fact_id, episode_id, source_id, partition_label, char_start, char_end, quote, extractor, recorded_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT DO NOTHING",
        &[
            &e.corpus,
            &e.id,
            &e.fact_id,
            &e.episode_id,
            &e.source_id,
            &e.partition,
            &e.char_start,
            &e.char_end,
            &e.quote,
            &e.extractor,
            &e.recorded_at,
        ],
    )
    .await
    .map_err(db)?;
    Ok(())
}

fn tsquery(query: &str) -> String {
    let mut seen = BTreeSet::new();
    keep_store::lexical::tokenize(query)
        .into_iter()
        .map(|t| {
            t.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|t| !t.is_empty() && seen.insert(t.clone()))
        .collect::<Vec<_>>()
        .join(" | ")
}

impl PgLedger {
    async fn ingest_once(&self, batch: &IngestBatch) -> Result<IngestReport> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let src = &batch.source;
        let corpus = src.corpus.as_str();
        let mut report = IngestReport::default();
        if let Some(operation) = &batch.operation {
            hold_operation(&tx, corpus, operation).await?;
        }
        let old = tx
            .query_opt(
                "SELECT * FROM knowledge_sources WHERE corpus = $1 AND id = $2 FOR UPDATE",
                &[&corpus, &src.id],
            )
            .await
            .map_err(db)?
            .map(|r| source_row(&r));
        if let Some(operation) = &batch.operation {
            let ids = std::slice::from_ref(&src.id);
            let known = recorded(&tx, corpus, &operation.id, ids).await?.pop();
            if let Some(known) = known.filter(|r| r.answers(&operation.digest)) {
                report.document = Some(known.result);
                return Ok(report);
            }
        }
        let mut plan = Revision::default();
        if let Some(prev) = &old {
            let held: BTreeSet<(String, String)> = if batch.replace {
                tx.query(
                    "SELECT id, content_hash FROM knowledge_episodes WHERE corpus = $1 AND source_id = $2",
                    &[&corpus, &src.id],
                )
                .await
                .map_err(db)?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect()
            } else {
                BTreeSet::new()
            };
            plan = revision_plan(prev, batch, held)?;
            if plan.full {
                report.purged = Some(purge_tx(&tx, corpus, prev, None, false, batch.now).await?);
            } else if !plan.removed.is_empty() {
                let only: Vec<String> = plan.removed.iter().cloned().collect();
                report.purged =
                    Some(purge_tx(&tx, corpus, prev, Some(&only), false, batch.now).await?);
            }
            report.episodes_removed = report.purged.as_ref().map_or(0, |p| p.episodes as usize);
            report.replaced = plan.full || !plan.removed.is_empty() || plan.metadata;
            if plan.metadata && !plan.full {
                tx.execute(
                    "UPDATE knowledge_sources SET collection = $3, title = $4, metadata = $5
                     WHERE corpus = $1 AND id = $2",
                    &[
                        &corpus,
                        &src.id,
                        &src.collection,
                        &src.title,
                        &serde_json::to_value(&src.metadata).map_err(db)?,
                    ],
                )
                .await
                .map_err(db)?;
            }
        }
        if old.is_none() || plan.full {
            tx.execute(
                "INSERT INTO knowledge_sources (corpus, id, partition_label, collection, title, kind, created_at, metadata)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &corpus,
                    &src.id,
                    &src.partition,
                    &src.collection,
                    &src.title,
                    &src.kind.as_str(),
                    &src.created_at,
                    &serde_json::to_value(&src.metadata).map_err(db)?,
                ],
            )
            .await
            .map_err(db)?;
            report.source_created = !report.replaced;
        }
        let ids: Vec<String> = batch.episodes.iter().map(|e| e.id.clone()).collect();
        let existing: BTreeMap<String, (String, String)> = tx
            .query(
                "SELECT id, content_hash, source_id FROM knowledge_episodes WHERE corpus = $1 AND id = ANY($2)",
                &[&corpus, &ids],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), (r.get(1), r.get(2))))
            .collect();
        let mut fresh = BTreeSet::new();
        for e in &batch.episodes {
            match existing.get(&e.id) {
                Some((hash, sid)) if *hash == e.content_hash && *sid == e.source_id => {
                    report.episodes_unchanged += 1
                }
                Some(_) => {
                    return Err(KnowledgeError::Conflict(
                        "episode already exists with different content".into(),
                    ));
                }
                None => {
                    fresh.insert(e.id.clone());
                }
            }
        }
        let eps: Vec<&Episode> = batch
            .episodes
            .iter()
            .filter(|e| fresh.contains(&e.id))
            .collect();
        let chs: Vec<&Chunk> = batch
            .chunks
            .iter()
            .filter(|c| fresh.contains(&c.episode_id))
            .collect();
        if !eps.is_empty() {
            tx.execute(
                "INSERT INTO knowledge_episodes
                 (corpus, id, source_id, partition_label, ordinal, speaker, occurred_at, recorded_at, text, content_hash)
                 SELECT $1, e.* FROM unnest($2::text[], $3::text[], $4::text[], $5::int4[], $6::text[],
                                            $7::timestamptz[], $8::timestamptz[], $9::text[], $10::text[]) AS e",
                &[
                    &corpus,
                    &eps.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.source_id.as_str()).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.partition.as_str()).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.ordinal).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.speaker.as_str()).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.occurred_at).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.recorded_at).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
                    &eps.iter().map(|e| e.content_hash.as_str()).collect::<Vec<_>>(),
                ],
            )
            .await
            .map_err(db)?;
        }
        if !chs.is_empty() {
            tx.execute(
                "INSERT INTO knowledge_chunks
                 (corpus, id, episode_id, source_id, partition_label, ordinal, char_start, char_end, speaker, text, occurred_at, recorded_at)
                 SELECT $1, c.* FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::int4[], $7::int4[],
                                            $8::int4[], $9::text[], $10::text[], $11::timestamptz[], $12::timestamptz[]) AS c",
                &[
                    &corpus,
                    &chs.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.episode_id.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.source_id.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.partition.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.ordinal).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.char_start).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.char_end).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.speaker.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.occurred_at).collect::<Vec<_>>(),
                    &chs.iter().map(|c| c.recorded_at).collect::<Vec<_>>(),
                ],
            )
            .await
            .map_err(db)?;
        }
        if !chs.is_empty() {
            tx.execute(
                "UPDATE knowledge_vectors SET removed_at = NULL
                 WHERE corpus = $1 AND point_id = ANY($2) AND removed_at IS NOT NULL",
                &[
                    &corpus,
                    &chs.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                ],
            )
            .await
            .map_err(db)?;
        }
        report.episodes_added = eps.len();
        report.chunks_added = chs.len();
        let jobs: Vec<NewJob> = eps
            .iter()
            .map(|e| NewJob {
                kind: JobKind::Extract,
                target: e.id.clone(),
                lane: batch.lane,
            })
            .chain(chs.iter().map(|c| NewJob {
                kind: JobKind::Project,
                target: c.id.clone(),
                lane: batch.lane,
            }))
            .collect();
        report.jobs_enqueued = jobs.len();
        enqueue_tx(&tx, corpus, &jobs, batch.now).await?;
        if report.source_created || report.replaced || report.episodes_added > 0 {
            bump(&tx, corpus, &src.partition).await?;
        }
        if report.changed_episodes() {
            if old.is_some() {
                tx.execute(
                    "DELETE FROM knowledge_summaries WHERE corpus = $1 AND source_id = $2",
                    &[&corpus, &src.id],
                )
                .await
                .map_err(db)?;
            }
            if let Some(due) = batch.summary_due {
                tx.execute(
                    "INSERT INTO knowledge_summary_queue (corpus, source_id, due_at)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (corpus, source_id)
                     DO UPDATE SET due_at = excluded.due_at, attempts = 0",
                    &[&corpus, &src.id, &due],
                )
                .await
                .map_err(db)?;
            }
        }
        if let Some(operation) = &batch.operation {
            let result = DocumentResult::of(&src.id, &report);
            record(&tx, corpus, operation, &result).await?;
            report.document = Some(result);
        }
        tx.commit().await.map_err(db)?;
        Ok(report)
    }

    async fn fail_job_once(
        &self,
        job: &Job,
        error: &str,
        retryable: bool,
        now: Time,
    ) -> Result<JobState> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let Some(r) = tx
            .query_opt(
                "SELECT * FROM knowledge_jobs WHERE id = $1 FOR UPDATE",
                &[&job.id],
            )
            .await
            .map_err(db)?
        else {
            return Ok(JobState::Failed);
        };
        let cur = job_row(&r);
        if cur.state != JobState::Running || cur.lease != job.lease {
            return Ok(cur.state);
        }
        let (state, next) = if retryable && cur.attempts < cur.max_attempts {
            (JobState::RetryScheduled, now + retry_delay(cur.attempts))
        } else {
            (JobState::Failed, cur.next_attempt_at)
        };
        let msg: String = error.chars().take(500).collect();
        tx.execute(
            "UPDATE knowledge_jobs SET state = $2, next_attempt_at = $3, lease = NULL, last_error = $4
             WHERE id = $1",
            &[&job.id, &state.as_str(), &next, &msg],
        )
        .await
        .map_err(db)?;
        if state == JobState::Failed {
            let error = serde_json::to_value(DocumentError::indexing()).map_err(db)?;
            tx.execute(FAIL_DOCUMENTS, &[&cur.corpus, &cur.target, &error])
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(state)
    }

    async fn purge_source_once(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
    ) -> Result<Option<PurgeReport>> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let Some(src) = tx
            .query_opt(
                "SELECT * FROM knowledge_sources WHERE corpus = $1 AND id = $2 FOR UPDATE",
                &[&corpus, &source_id],
            )
            .await
            .map_err(db)?
            .map(|r| source_row(&r))
        else {
            return Ok(None);
        };
        let report = purge_tx(&tx, corpus, &src, None, true, now).await?;
        let ids = [source_id.to_owned()];
        unrecord(&tx, corpus, Some(&src.partition), &ids).await?;
        tx.commit().await.map_err(db)?;
        Ok(Some(report))
    }

    async fn purge_sources_once(
        &self,
        corpus: &str,
        partition: Option<&str>,
        requested: &[String],
        now: Time,
    ) -> Result<Vec<(String, PurgeReport)>> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let found: BTreeMap<String, String> = tx
            .query(
                "SELECT id, partition_label FROM knowledge_sources
                 WHERE corpus = $1 AND id = ANY($2) AND ($3::text IS NULL OR partition_label = $3)
                 ORDER BY id FOR UPDATE",
                &[&corpus, &requested, &partition],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let order: Vec<String> = requested
            .iter()
            .filter(|id| found.contains_key(*id))
            .cloned()
            .collect();
        let report = if order.is_empty() {
            vec![]
        } else {
            purge_sources_tx(&tx, corpus, &order, &found, now).await?
        };
        unrecord(&tx, corpus, partition, requested).await?;
        tx.commit().await.map_err(db)?;
        Ok(report)
    }
}

#[async_trait]
impl Ledger for PgLedger {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    async fn ingest(&self, batch: IngestBatch) -> Result<IngestReport> {
        let mut out = self.ingest_once(&batch).await;
        for _ in 1..DEADLOCK_ATTEMPTS {
            if !raced(&out) {
                break;
            }
            out = self.ingest_once(&batch).await;
        }
        out
    }

    async fn source(&self, corpus: &str, id: &str) -> Result<Option<Source>> {
        let c = self.client().await?;
        Ok(c.query_opt(
            "SELECT * FROM knowledge_sources WHERE corpus = $1 AND id = $2",
            &[&corpus, &id],
        )
        .await
        .map_err(db)?
        .map(|r| source_row(&r)))
    }

    async fn episode(&self, corpus: &str, id: &str) -> Result<Option<Episode>> {
        let c = self.client().await?;
        Ok(c.query_opt(
            "SELECT * FROM knowledge_episodes WHERE corpus = $1 AND id = $2",
            &[&corpus, &id],
        )
        .await
        .map_err(db)?
        .map(|r| episode_row(&r)))
    }

    async fn source_episodes(&self, corpus: &str, source_id: &str) -> Result<Vec<Episode>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT * FROM knowledge_episodes WHERE corpus = $1 AND source_id = $2 \
             ORDER BY ordinal",
            &[&corpus, &source_id],
        )
        .await
        .map_err(db)?
        .iter()
        .map(episode_row)
        .collect())
    }

    async fn chunks(&self, corpus: &str, ids: &[String]) -> Result<Vec<Chunk>> {
        let c = self.client().await?;
        let mut by_id: BTreeMap<String, Chunk> = c
            .query(
                "SELECT * FROM knowledge_chunks WHERE corpus = $1 AND id = ANY($2)",
                &[&corpus, &ids],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                let ch = chunk_row(r);
                (ch.id.clone(), ch)
            })
            .collect();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    async fn facts(&self, corpus: &str, ids: &[String]) -> Result<Vec<Fact>> {
        let c = self.client().await?;
        load_facts(&*c, corpus, ids).await
    }

    async fn evidence(&self, corpus: &str, id: &str) -> Result<Option<Evidence>> {
        let c = self.client().await?;
        Ok(c.query_opt(
            "SELECT * FROM knowledge_evidence WHERE corpus = $1 AND id = $2",
            &[&corpus, &id],
        )
        .await
        .map_err(db)?
        .map(|r| evidence_row(&r)))
    }

    async fn entity(&self, corpus: &str, id: &str) -> Result<Option<Entity>> {
        let c = self.client().await?;
        load_entity(&*c, corpus, id, None).await
    }

    async fn find_entity(
        &self,
        corpus: &str,
        partition: &str,
        normalized: &str,
    ) -> Result<Option<Entity>> {
        let c = self.client().await?;
        let id: Option<String> = c
            .query_opt(
                "SELECT id FROM (
                     SELECT id FROM knowledge_entities
                     WHERE corpus = $1 AND partition_label = $2 AND norm_name = $3
                     UNION
                     SELECT en.id FROM knowledge_entity_aliases a
                     JOIN knowledge_entities en ON en.corpus = a.corpus AND en.id = a.entity_id
                     WHERE a.corpus = $1 AND a.norm_alias = $3 AND en.partition_label = $2
                 ) named
                 ORDER BY id LIMIT 1",
                &[&corpus, &partition, &normalized],
            )
            .await
            .map_err(db)?
            .map(|r| r.get(0));
        match id {
            Some(id) => load_entity(&*c, corpus, &id, None).await,
            None => Ok(None),
        }
    }

    async fn entities_named(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &str,
        sources: Option<&[String]>,
    ) -> Result<Vec<Entity>> {
        let c = self.client().await?;
        let ids: Vec<String> = c
            .query(
                "SELECT id FROM (
                     SELECT id FROM knowledge_entities
                     WHERE corpus = $1 AND partition_label = ANY($2) AND norm_name = $3
                     UNION
                     SELECT en.id FROM knowledge_entity_aliases a
                     JOIN knowledge_entities en ON en.corpus = a.corpus AND en.id = a.entity_id
                     WHERE a.corpus = $1 AND a.norm_alias = $3 AND en.partition_label = ANY($2)
                       AND ($4::text[] IS NULL OR a.source_id = ANY($4))
                 ) named
                 ORDER BY id",
                &[&corpus, &partitions, &normalized, &sources],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let mut out = Vec::new();
        for id in ids {
            if let Some(e) = load_entity(&*c, corpus, &id, sources).await? {
                out.push(e);
            }
        }
        Ok(out)
    }

    async fn entities_among(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &[String],
        sources: Option<&[String]>,
    ) -> Result<Vec<String>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT id FROM (
                 SELECT id FROM knowledge_entities
                 WHERE corpus = $1 AND partition_label = ANY($2) AND norm_name = ANY($3)
                 UNION
                 SELECT en.id FROM knowledge_entity_aliases a
                 JOIN knowledge_entities en ON en.corpus = a.corpus AND en.id = a.entity_id
                 WHERE a.corpus = $1 AND a.norm_alias = ANY($3) AND en.partition_label = ANY($2)
                   AND ($4::text[] IS NULL OR a.source_id = ANY($4))
             ) named
             ORDER BY id",
            &[&corpus, &partitions, &normalized, &sources],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
    }

    async fn aliases_from(
        &self,
        corpus: &str,
        entity_id: &str,
        sources: &[String],
    ) -> Result<BTreeSet<String>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT DISTINCT alias FROM knowledge_entity_aliases
             WHERE corpus = $1 AND entity_id = $2 AND source_id = ANY($3)",
            &[&corpus, &entity_id, &sources],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
    }

    async fn current_facts(
        &self,
        corpus: &str,
        partition: &str,
        subject: &str,
        predicate: &str,
    ) -> Result<Vec<Fact>> {
        let c = self.client().await?;
        let ids: Vec<String> = c
            .query(
                "SELECT f.id FROM knowledge_facts f
                 WHERE f.corpus = $1 AND f.partition_label = $2 AND f.subject = $3 AND f.predicate = $4
                   AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                               WHERE v.corpus = f.corpus AND v.fact_id = f.id AND v.invalidated_at IS NULL)
                 ORDER BY f.id",
                &[&corpus, &partition, &subject, &predicate],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        load_facts(&*c, corpus, &ids).await
    }

    async fn facts_about(
        &self,
        corpus: &str,
        partitions: &[String],
        entity_id: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<Fact>> {
        let c = self.client().await?;
        let ids: Vec<String> = c
            .query(
                "SELECT f.id FROM knowledge_facts f
                 WHERE f.corpus = $1 AND f.partition_label = ANY($2)
                   AND (f.subject = $3 OR f.object_entity = $3)
                   AND ($5::text[] IS NULL OR EXISTS (SELECT 1 FROM knowledge_evidence ev WHERE ev.corpus = f.corpus AND ev.fact_id = f.id AND ev.source_id = ANY($5)))
                 ORDER BY GREATEST(
                   (SELECT max(recorded_at) FROM knowledge_fact_versions v WHERE v.corpus = f.corpus AND v.fact_id = f.id),
                   (SELECT max(recorded_at) FROM knowledge_evidence e WHERE e.corpus = f.corpus AND e.fact_id = f.id)
                 ) DESC NULLS LAST, f.id
                 LIMIT $4",
                &[&corpus, &partitions, &entity_id, &(limit as i64), &sources],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        load_facts(&*c, corpus, &ids).await
    }

    async fn apply(&self, cs: ChangeSet) -> Result<ApplyOutcome> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let corpus = cs.corpus.as_str();
        let mut ids: Vec<&str> = vec![cs.episode_id.as_str()];
        ids.extend(cs.episodes.iter().map(|(id, _)| id.as_str()));
        let found: BTreeMap<String, String> = tx
            .query(
                "SELECT id, content_hash FROM knowledge_episodes
                 WHERE corpus = $1 AND id = ANY($2) ORDER BY id FOR SHARE",
                &[&corpus, &ids],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        if !found.contains_key(&cs.episode_id)
            || !cs
                .episodes
                .iter()
                .all(|(id, hash)| found.get(id) == Some(hash))
        {
            return Ok(ApplyOutcome::EpisodeGone);
        }
        let relied_on: Vec<&str> = cs.relied_on_facts().into_iter().collect();
        let held = tx
            .query(
                "SELECT id FROM knowledge_facts
                 WHERE corpus = $1 AND id = ANY($2) ORDER BY id FOR KEY SHARE",
                &[&corpus, &relied_on],
            )
            .await
            .map_err(db)?;
        if held.len() != relied_on.len() {
            return Ok(ApplyOutcome::Conflict);
        }
        for v in &cs.versions {
            let cur: Option<i32> = tx
                .query_opt(
                    "SELECT version FROM knowledge_fact_versions
                     WHERE corpus = $1 AND fact_id = $2 AND invalidated_at IS NULL FOR UPDATE",
                    &[&corpus, &v.fact_id],
                )
                .await
                .map_err(db)?
                .map(|r| r.get(0));
            if cur != Some(v.expected_current) {
                return Ok(ApplyOutcome::Conflict);
            }
        }
        for e in &cs.entities {
            tx.execute(
                "INSERT INTO knowledge_entities (corpus, id, partition_label, name, norm_name, kind)
                 VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
                &[&corpus, &e.id, &cs.partition, &e.name, &normalize_name(&e.name), &e.kind],
            )
            .await
            .map_err(db)?;
        }
        for a in &cs.aliases {
            tx.execute(
                "INSERT INTO knowledge_entity_aliases (corpus, entity_id, alias, norm_alias, source_id)
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
                &[&corpus, &a.entity_id, &a.alias, &normalize_name(&a.alias), &a.source_id],
            )
            .await
            .map_err(db)?;
        }
        for f in &cs.new_facts {
            let n = tx
                .execute(
                    "INSERT INTO knowledge_facts (corpus, id, partition_label, subject, predicate, object, object_entity, text)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
                    &[
                        &corpus,
                        &f.id,
                        &f.partition,
                        &f.subject,
                        &f.predicate,
                        &f.object,
                        &f.object_entity,
                        &f.text,
                    ],
                )
                .await
                .map_err(db)?;
            if n == 0 {
                return Ok(ApplyOutcome::Conflict);
            }
            for v in &f.versions {
                insert_version(&tx, corpus, &f.id, v).await?;
            }
            for e in &f.evidence {
                insert_evidence(&tx, e).await?;
            }
        }
        for e in &cs.evidence {
            insert_evidence(&tx, e).await?;
        }
        for v in &cs.versions {
            tx.execute(
                "UPDATE knowledge_fact_versions SET invalidated_at = $3
                 WHERE corpus = $1 AND fact_id = $2 AND invalidated_at IS NULL",
                &[&corpus, &v.fact_id, &v.version.recorded_at],
            )
            .await
            .map_err(db)?;
            insert_version(&tx, corpus, &v.fact_id, &v.version).await?;
        }
        enqueue_tx(&tx, corpus, &cs.jobs, cs.now).await?;
        if !cs.is_empty() {
            bump(&tx, corpus, &cs.partition).await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(ApplyOutcome::Applied)
    }

    async fn lexical(
        &self,
        corpus: &str,
        partitions: &[String],
        query: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<ScoredId>> {
        let q = tsquery(query);
        if q.is_empty() {
            return Ok(vec![]);
        }
        let c = self.client().await?;
        let rows = c
            .query(
                "WITH q AS (SELECT to_tsquery('english', $3) AS q)
                 SELECT id, score FROM (
                   SELECT ch.id, ts_rank_cd(ch.tsv, q.q)::real AS score
                   FROM knowledge_chunks ch, q
                   WHERE ch.corpus = $1 AND ch.partition_label = ANY($2) AND ch.tsv @@ q.q
                     AND ($5::text[] IS NULL OR ch.source_id = ANY($5))
                   UNION ALL
                   SELECT f.id, ts_rank_cd(f.tsv, q.q)::real AS score
                   FROM knowledge_facts f, q
                   WHERE f.corpus = $1 AND f.partition_label = ANY($2) AND f.tsv @@ q.q
                     AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                                 WHERE v.corpus = f.corpus AND v.fact_id = f.id AND v.invalidated_at IS NULL)
                     AND ($5::text[] IS NULL OR EXISTS (SELECT 1 FROM knowledge_evidence ev WHERE ev.corpus = f.corpus AND ev.fact_id = f.id AND ev.source_id = ANY($5)))
                 ) hits
                 ORDER BY score DESC, id
                 LIMIT $4",
                &[&corpus, &partitions, &q, &(limit as i64), &sources],
            )
            .await
            .map_err(db)?;
        Ok(rows
            .iter()
            .map(|r| ScoredId {
                id: r.get(0),
                score: r.get(1),
            })
            .collect())
    }

    fn lexical_method(&self) -> String {
        "postgres-fts(english,ts_rank_cd)".into()
    }

    async fn projection(&self, corpus: &str, point_id: &str) -> Result<Option<Projection>> {
        let c = self.client().await?;
        let row = c
            .query_opt(
                "SELECT partition_label, text, ARRAY[source_id] FROM knowledge_chunks WHERE corpus = $1 AND id = $2
                 UNION ALL
                 SELECT partition_label, text, COALESCE((SELECT array_agg(DISTINCT ev.source_id ORDER BY ev.source_id) FROM knowledge_evidence ev WHERE ev.corpus = f.corpus AND ev.fact_id = f.id), '{}'::text[]) FROM knowledge_facts f WHERE corpus = $1 AND id = $2
                 LIMIT 1",
                &[&corpus, &point_id],
            )
            .await
            .map_err(db)?;
        Ok(row.map(|r| Projection {
            partition: r.get(0),
            text: r.get(1),
            sources: r.get(2),
        }))
    }

    async fn projections(&self, corpus: &str, ids: &[String]) -> Result<Vec<Option<Projection>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let c = self.client().await?;
        let mut found: BTreeMap<String, Projection> = BTreeMap::new();
        for r in c
            .query(
                "SELECT id, partition_label, text, 0 AS pick, ARRAY[source_id] FROM knowledge_chunks WHERE corpus = $1 AND id = ANY($2)
                 UNION ALL
                 SELECT id, partition_label, text, 1 AS pick, COALESCE((SELECT array_agg(DISTINCT ev.source_id ORDER BY ev.source_id) FROM knowledge_evidence ev WHERE ev.corpus = f.corpus AND ev.fact_id = f.id), '{}'::text[]) FROM knowledge_facts f WHERE corpus = $1 AND id = ANY($2)
                 ORDER BY pick DESC",
                &[&corpus, &ids],
            )
            .await
            .map_err(db)?
        {
            found.insert(
                r.get(0),
                Projection {
                    partition: r.get(1),
                    text: r.get(2),
                    sources: r.get(4),
                },
            );
        }
        Ok(ids.iter().map(|id| found.get(id).cloned()).collect())
    }

    async fn point_ids(&self, corpus: &str) -> Result<Vec<String>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT id FROM knowledge_chunks WHERE corpus = $1
             UNION ALL SELECT id FROM knowledge_facts WHERE corpus = $1
             ORDER BY 1",
            &[&corpus],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
    }

    async fn enqueue(&self, corpus: &str, jobs: &[NewJob], now: Time) -> Result<()> {
        let c = self.client().await?;
        enqueue_tx(&*c, corpus, jobs, now).await
    }

    async fn claim_jobs(
        &self,
        corpus: &str,
        lane: Lane,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>> {
        let c = self.client().await?;
        let lease_until = now + chrono::Duration::seconds(LEASE_SECONDS);
        let mut jobs: Vec<Job> = c
            .query(
                "WITH next AS MATERIALIZED (
                   SELECT id FROM knowledge_jobs
                   WHERE lane = $5 AND corpus = $1
                     AND state IN ('pending', 'retry_scheduled', 'running')
                     AND next_attempt_at <= $2
                   ORDER BY id LIMIT $4
                   FOR UPDATE SKIP LOCKED)
                 UPDATE knowledge_jobs j SET state = 'running', attempts = j.attempts + 1,
                        lease = nextval('knowledge_job_lease_seq'), next_attempt_at = $3
                 FROM next WHERE j.id = next.id
                 RETURNING j.*",
                &[&corpus, &now, &lease_until, &(limit as i64), &lane.as_str()],
            )
            .await
            .map_err(db)?
            .iter()
            .map(job_row)
            .collect();
        jobs.sort_by_key(|j| j.id);
        Ok(jobs)
    }

    async fn claim_source_jobs(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>> {
        let c = self.client().await?;
        let lease_until = now + chrono::Duration::seconds(LEASE_SECONDS);
        let mut jobs: Vec<Job> = c
            .query(
                "WITH next AS MATERIALIZED (
                   SELECT j.id FROM knowledge_jobs j
                   WHERE j.corpus = $1 AND j.state IN ('pending', 'retry_scheduled', 'running')
                     AND j.next_attempt_at <= $3
                     AND j.target IN (
                       SELECT id FROM knowledge_episodes WHERE corpus = $1 AND source_id = $2
                       UNION ALL
                       SELECT id FROM knowledge_chunks WHERE corpus = $1 AND source_id = $2
                       UNION ALL
                       SELECT fact_id FROM knowledge_evidence WHERE corpus = $1 AND source_id = $2)
                   ORDER BY j.id LIMIT $5
                   FOR UPDATE OF j SKIP LOCKED)
                 UPDATE knowledge_jobs j SET state = 'running', attempts = j.attempts + 1,
                        lease = nextval('knowledge_job_lease_seq'), next_attempt_at = $4
                 FROM next WHERE j.id = next.id
                 RETURNING j.*",
                &[&corpus, &source_id, &now, &lease_until, &(limit as i64)],
            )
            .await
            .map_err(db)?
            .iter()
            .map(job_row)
            .collect();
        jobs.sort_by_key(|j| j.id);
        Ok(jobs)
    }

    async fn release_jobs(&self, jobs: &[Job], now: Time) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        let c = self.client().await?;
        let ids: Vec<i64> = jobs.iter().map(|j| j.id).collect();
        let leases: Vec<Option<i64>> = jobs.iter().map(|j| j.lease).collect();
        c.execute(
            "UPDATE knowledge_jobs AS k SET state = 'pending', lease = NULL,
                    attempts = GREATEST(k.attempts - 1, 0), next_attempt_at = $3
             FROM unnest($1::int8[], $2::int8[]) AS j(id, lease)
             WHERE k.id = j.id AND k.lease = j.lease AND k.state = 'running'",
            &[&ids, &leases, &now],
        )
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn complete_job(&self, job: &Job, _now: Time) -> Result<bool> {
        let c = self.client().await?;
        let n = c
            .execute(
                "UPDATE knowledge_jobs SET state = 'succeeded', lease = NULL
                 WHERE id = $1 AND lease = $2 AND state = 'running'",
                &[&job.id, &job.lease],
            )
            .await
            .map_err(db)?;
        Ok(n == 1)
    }

    async fn complete_jobs(&self, jobs: &[Job], _now: Time) -> Result<Vec<bool>> {
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let c = self.client().await?;
        let ids: Vec<i64> = jobs.iter().map(|j| j.id).collect();
        let leases: Vec<Option<i64>> = jobs.iter().map(|j| j.lease).collect();
        let done: BTreeSet<i64> = c
            .query(
                "UPDATE knowledge_jobs AS k SET state = 'succeeded', lease = NULL
                 FROM unnest($1::int8[], $2::int8[]) AS j(id, lease)
                 WHERE k.id = j.id AND k.lease = j.lease AND k.state = 'running'
                 RETURNING k.id",
                &[&ids, &leases],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        Ok(ids.iter().map(|id| done.contains(id)).collect())
    }

    async fn fail_job(
        &self,
        job: &Job,
        error: &str,
        retryable: bool,
        now: Time,
    ) -> Result<JobState> {
        let mut out = self.fail_job_once(job, error, retryable, now).await;
        for _ in 1..DEADLOCK_ATTEMPTS {
            if !deadlocked(&out) {
                break;
            }
            out = self.fail_job_once(job, error, retryable, now).await;
        }
        out
    }

    async fn job_counts(
        &self,
        corpus: &str,
        partition: &str,
        ns: &str,
        succeeded: bool,
    ) -> Result<JobCounts> {
        let c = self.client().await?;
        let states: &[&str] = if succeeded {
            &[
                "pending",
                "running",
                "retry_scheduled",
                "succeeded",
                "failed",
            ]
        } else {
            &["pending", "running", "retry_scheduled", "failed"]
        };
        let mut counts = JobCounts::default();
        for r in c
            .query(
                "SELECT j.state, count(*) AS n FROM knowledge_jobs j
                 WHERE j.corpus = $1 AND j.state = ANY($4) AND CASE j.kind
                   WHEN 'extract' THEN EXISTS (SELECT 1 FROM knowledge_episodes e
                     WHERE e.corpus = j.corpus AND e.id = j.target AND e.partition_label = $2)
                   WHEN 'project' THEN EXISTS (SELECT 1 FROM knowledge_chunks k
                     WHERE k.corpus = j.corpus AND k.id = j.target AND k.partition_label = $2)
                     OR EXISTS (SELECT 1 FROM knowledge_facts f
                     WHERE f.corpus = j.corpus AND f.id = j.target AND f.partition_label = $2)
                   WHEN 'unproject' THEN split_part(j.target, chr(31), 1) = $3
                   ELSE false END
                 GROUP BY j.state",
                &[&corpus, &partition, &ns, &states],
            )
            .await
            .map_err(db)?
        {
            counts.add(JobState::parse(r.get("state")), r.get("n"));
        }
        Ok(counts)
    }

    async fn probe(&self, now: Time) -> Result<()> {
        let mut slot = self.probe.lock().await;
        let c = match slot.take() {
            Some(c) if !c.is_closed() => c,
            _ => open(&self.url).await?,
        };
        let answered = c
            .query(NEXT_DUE_CORPUS, &[&Lane::Interactive.as_str(), &"", &now])
            .await;
        *slot = Some(c);
        answered.map(|_| ()).map_err(db)
    }

    async fn has_pending_jobs(&self, corpus: &str, partition: &str, ns: &str) -> Result<bool> {
        let c = self.client().await?;
        Ok(c.query_one(
            "SELECT EXISTS (SELECT 1 FROM knowledge_jobs j
                 WHERE j.corpus = $1 AND j.state = 'pending' AND CASE j.kind
                   WHEN 'extract' THEN EXISTS (SELECT 1 FROM knowledge_episodes e
                     WHERE e.corpus = j.corpus AND e.id = j.target AND e.partition_label = $2)
                   WHEN 'project' THEN EXISTS (SELECT 1 FROM knowledge_chunks k
                     WHERE k.corpus = j.corpus AND k.id = j.target AND k.partition_label = $2)
                     OR EXISTS (SELECT 1 FROM knowledge_facts f
                     WHERE f.corpus = j.corpus AND f.id = j.target AND f.partition_label = $2)
                   WHEN 'unproject' THEN split_part(j.target, chr(31), 1) = $3
                   ELSE false END)",
            &[&corpus, &partition, &ns],
        )
        .await
        .map_err(db)?
        .get(0))
    }

    async fn job_queue(&self, now: Time) -> Result<JobQueue> {
        let c = self.client().await?;
        let mut queue = JobQueue::default();
        for r in c.query(JOB_QUEUE, &[&now]).await.map_err(db)? {
            queue.add(
                Lane::parse(r.get("lane")),
                JobState::parse(r.get("state")),
                r.get("n"),
                r.get("due"),
            );
        }
        Ok(queue)
    }

    async fn prune_jobs(&self, state: JobState, before: Time, limit: usize) -> Result<usize> {
        let sql = match state {
            JobState::Succeeded => PRUNE_SUCCEEDED,
            JobState::Failed => PRUNE_FAILED,
            _ => return Ok(0),
        };
        let c = self.client().await?;
        let n = c
            .execute(sql, &[&before, &(limit as i64)])
            .await
            .map_err(db)?;
        Ok(n as usize)
    }

    async fn drop_orphan_jobs(&self, corpus: &str) -> Result<usize> {
        let c = self.client().await?;
        let n = c
            .execute(
                "DELETE FROM knowledge_jobs j WHERE j.corpus = $1 AND j.kind <> 'unproject'
                   AND NOT EXISTS (SELECT 1 FROM knowledge_episodes e
                                   WHERE e.corpus = j.corpus AND e.id = j.target)
                   AND NOT EXISTS (SELECT 1 FROM knowledge_chunks c
                                   WHERE c.corpus = j.corpus AND c.id = j.target)
                   AND NOT EXISTS (SELECT 1 FROM knowledge_facts f
                                   WHERE f.corpus = j.corpus AND f.id = j.target)",
                &[&corpus],
            )
            .await
            .map_err(db)?;
        Ok(n as usize)
    }

    async fn next_due_corpus(&self, lane: Lane, after: &str, now: Time) -> Result<Option<String>> {
        let c = self.client().await?;
        let row = c
            .query_opt(NEXT_DUE_CORPUS, &[&lane.as_str(), &after, &now])
            .await
            .map_err(db)?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn jobs(&self, corpus: &str) -> Result<Vec<Job>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT * FROM knowledge_jobs WHERE corpus = $1 ORDER BY id",
            &[&corpus],
        )
        .await
        .map_err(db)?
        .iter()
        .map(job_row)
        .collect())
    }

    async fn partitions(&self, corpus: &str) -> Result<Vec<(String, i64)>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT partition_label, generation FROM knowledge_partitions WHERE corpus = $1
             ORDER BY partition_label",
            &[&corpus],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
    }

    async fn index_inputs(
        &self,
        corpus: &str,
        partition: &str,
        sources: Option<&[String]>,
    ) -> Result<IndexInputs> {
        let mut c = self.client().await?;
        let tx = c
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(db)?;
        let generation: i64 = tx
            .query_opt(
                "SELECT generation FROM knowledge_partitions WHERE corpus = $1 AND partition_label = $2",
                &[&corpus, &partition],
            )
            .await
            .map_err(db)?
            .map_or(0, |r| r.get(0));
        let filter = sources;
        let sources = tx
            .query(
                "SELECT s.id, s.title, s.collection,
                   (SELECT count(*) FROM knowledge_episodes e WHERE e.corpus = s.corpus AND e.source_id = s.id),
                   (SELECT count(DISTINCT v.fact_id) FROM knowledge_evidence v WHERE v.corpus = s.corpus AND v.source_id = s.id),
                   (SELECT min(e.occurred_at) FROM knowledge_episodes e WHERE e.corpus = s.corpus AND e.source_id = s.id),
                   (SELECT max(e.occurred_at) FROM knowledge_episodes e WHERE e.corpus = s.corpus AND e.source_id = s.id)
                 FROM knowledge_sources s WHERE s.corpus = $1 AND s.partition_label = $2
                   AND ($3::text[] IS NULL OR s.id = ANY($3))",
                &[&corpus, &partition, &filter],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| SourceStat {
                id: r.get(0),
                title: r.get(1),
                collection: r.get(2),
                episodes: r.get(3),
                facts: r.get(4),
                first_at: r.get(5),
                last_at: r.get(6),
            })
            .collect();
        let entities = tx
            .query(
                "SELECT en.id, en.name, en.kind,
                   COALESCE((SELECT array_agg(DISTINCT a.alias) FROM knowledge_entity_aliases a
                             WHERE a.corpus = en.corpus AND a.entity_id = en.id
                               AND ($3::text[] IS NULL OR a.source_id = ANY($3))), '{}'::text[]),
                   (SELECT count(*) FROM knowledge_facts f
                    WHERE f.corpus = en.corpus AND f.partition_label = en.partition_label
                      AND (f.subject = en.id OR f.object_entity = en.id)
                      AND ($3::text[] IS NULL OR EXISTS (SELECT 1 FROM knowledge_evidence ev WHERE ev.corpus = f.corpus AND ev.fact_id = f.id AND ev.source_id = ANY($3)))),
                   COALESCE((SELECT array_agg(DISTINCT v.source_id) FROM knowledge_evidence v
                             JOIN knowledge_facts f ON f.corpus = v.corpus AND f.id = v.fact_id
                             WHERE f.corpus = en.corpus AND f.partition_label = en.partition_label
                               AND (f.subject = en.id OR f.object_entity = en.id)
                               AND ($3::text[] IS NULL OR v.source_id = ANY($3))), '{}'::text[])
                 FROM knowledge_entities en WHERE en.corpus = $1 AND en.partition_label = $2",
                &[&corpus, &partition, &filter],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| EntityStat {
                id: r.get(0),
                name: r.get(1),
                kind: r.get(2),
                aliases: r.get(3),
                facts: r.get(4),
                sources: r.get(5),
            })
            .filter(|e: &EntityStat| filter.is_none() || e.facts > 0)
            .collect();
        tx.commit().await.map_err(db)?;
        Ok(IndexInputs {
            generation,
            sources,
            entities,
        })
    }

    async fn sources_in_collections(
        &self,
        corpus: &str,
        partitions: &[String],
        collections: &[String],
    ) -> Result<Vec<String>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT id FROM knowledge_sources
             WHERE corpus = $1 AND partition_label = ANY($2) AND collection = ANY($3)
             ORDER BY id",
            &[&corpus, &partitions, &collections],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
    }

    async fn graph(&self, corpus: &str, partitions: &[String], limit: usize) -> Result<GraphSlice> {
        let mut c = self.client().await?;
        let tx = c
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(db)?;
        let sources = tx
            .query(
                "SELECT * FROM knowledge_sources
                 WHERE corpus = $1 AND partition_label = ANY($2) ORDER BY id",
                &[&corpus, &partitions],
            )
            .await
            .map_err(db)?
            .iter()
            .map(source_row)
            .collect();
        let mut ids: Vec<String> = tx
            .query(
                "SELECT f.id FROM knowledge_facts f
                 WHERE f.corpus = $1 AND f.partition_label = ANY($2)
                   AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                               WHERE v.corpus = f.corpus AND v.fact_id = f.id AND v.invalidated_at IS NULL)
                 ORDER BY GREATEST(
                   (SELECT max(recorded_at) FROM knowledge_fact_versions v WHERE v.corpus = f.corpus AND v.fact_id = f.id),
                   (SELECT max(recorded_at) FROM knowledge_evidence e WHERE e.corpus = f.corpus AND e.fact_id = f.id)
                 ) DESC NULLS LAST, f.id
                 LIMIT $3",
                &[&corpus, &partitions, &(limit as i64 + 1)],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let truncated = ids.len() > limit;
        ids.truncate(limit);
        let mut facts = load_facts(&tx, corpus, &ids).await?;
        let order: BTreeMap<&str, usize> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        facts.sort_by_key(|f| order.get(f.id.as_str()).copied());
        let named: Vec<String> = facts
            .iter()
            .flat_map(|f| std::iter::once(f.subject.clone()).chain(f.object_entity.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for r in tx
            .query(
                "SELECT DISTINCT entity_id, alias FROM knowledge_entity_aliases
                 WHERE corpus = $1 AND entity_id = ANY($2)",
                &[&corpus, &named],
            )
            .await
            .map_err(db)?
        {
            aliases.entry(r.get(0)).or_default().insert(r.get(1));
        }
        let entities = tx
            .query(
                "SELECT * FROM knowledge_entities WHERE corpus = $1 AND id = ANY($2) ORDER BY id",
                &[&corpus, &named],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                let id: String = r.get("id");
                Entity {
                    corpus: r.get("corpus"),
                    partition: r.get("partition_label"),
                    name: r.get("name"),
                    kind: r.get("kind"),
                    aliases: aliases.remove(&id).unwrap_or_default(),
                    id,
                }
            })
            .collect();
        tx.commit().await.map_err(db)?;
        Ok(GraphSlice {
            sources,
            facts,
            entities,
            truncated,
        })
    }

    async fn partition_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        let c = self.client().await?;
        Ok(c.query(
            "SELECT id FROM knowledge_sources
             WHERE corpus = $1 AND ($2::text IS NULL OR partition_label = $2)
             ORDER BY id COLLATE \"C\" LIMIT $3",
            &[&corpus, &partition, &(limit as i64)],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
    }

    async fn cached_index(&self, corpus: &str, partition: &str) -> Result<Option<(i64, String)>> {
        let c = self.client().await?;
        Ok(c.query_opt(
            "SELECT generation, body FROM knowledge_index_cache WHERE corpus = $1 AND partition_label = $2",
            &[&corpus, &partition],
        )
        .await
        .map_err(db)?
        .map(|r| (r.get(0), r.get(1))))
    }

    async fn store_index(
        &self,
        corpus: &str,
        partition: &str,
        generation: i64,
        body: &str,
    ) -> Result<bool> {
        let c = self.client().await?;
        let n = c
            .execute(
                "INSERT INTO knowledge_index_cache (corpus, partition_label, generation, body)
                 SELECT $1, $2, $3, $4 FROM knowledge_partitions
                 WHERE corpus = $1 AND partition_label = $2 AND generation = $3
                 ON CONFLICT (corpus, partition_label)
                 DO UPDATE SET generation = EXCLUDED.generation, body = EXCLUDED.body",
                &[&corpus, &partition, &generation, &body],
            )
            .await
            .map_err(db)?;
        Ok(n == 1)
    }

    async fn stored_vectors(
        &self,
        corpus: &str,
        keys: &[(String, String)],
    ) -> Result<Vec<Option<Vec<f32>>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let c = self.client().await?;
        let ids: Vec<&str> = keys.iter().map(|(id, _)| id.as_str()).collect();
        let digests: Vec<&str> = keys.iter().map(|(_, d)| d.as_str()).collect();
        let mut found: BTreeMap<String, Vec<f32>> = c
            .query(
                "SELECT v.point_id, v.vector FROM knowledge_vectors v
                 JOIN unnest($2::text[], $3::text[]) AS k(id, digest)
                   ON v.point_id = k.id AND v.digest = k.digest
                 WHERE v.corpus = $1",
                &[&corpus, &ids, &digests],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        Ok(keys.iter().map(|(id, _)| found.remove(id)).collect())
    }

    async fn store_vectors(&self, corpus: &str, vectors: &[StoredVector], now: Time) -> Result<()> {
        if vectors.is_empty() {
            return Ok(());
        }
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let live: BTreeMap<String, String> = tx
            .query(
                "SELECT id, source_id FROM knowledge_chunks WHERE corpus = $1 AND id = ANY($2)
                 FOR SHARE",
                &[
                    &corpus,
                    &vectors
                        .iter()
                        .map(|v| v.point_id.as_str())
                        .collect::<Vec<_>>(),
                ],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let rows: Vec<(&StoredVector, &String)> = vectors
            .iter()
            .filter_map(|v| live.get(&v.point_id).map(|s| (v, s)))
            .collect();
        for part in rows.chunks(256) {
            let mut sql = String::from(
                "INSERT INTO knowledge_vectors (corpus, point_id, source_id, digest, vector, stored_at) VALUES ",
            );
            let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&corpus, &now];
            for (i, (v, source_id)) in part.iter().enumerate() {
                let n = 3 + i * 4;
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(&format!(
                    "($1, ${n}, ${}, ${}, ${}, $2)",
                    n + 1,
                    n + 2,
                    n + 3
                ));
                params.extend([
                    &v.point_id as &(dyn tokio_postgres::types::ToSql + Sync),
                    *source_id,
                    &v.digest,
                    &v.vector,
                ]);
            }
            sql.push_str(
                " ON CONFLICT (corpus, point_id) DO UPDATE
                 SET source_id = EXCLUDED.source_id, digest = EXCLUDED.digest,
                     vector = EXCLUDED.vector, stored_at = EXCLUDED.stored_at, removed_at = NULL",
            );
            tx.execute(sql.as_str(), &params).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }

    async fn sweep_vectors(&self, removed_before: Time) -> Result<usize> {
        let c = self.client().await?;
        let n = c
            .execute(
                "DELETE FROM knowledge_vectors WHERE removed_at < $1",
                &[&removed_before],
            )
            .await
            .map_err(db)?;
        Ok(n as usize)
    }

    async fn purge_source(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
    ) -> Result<Option<PurgeReport>> {
        let mut out = self.purge_source_once(corpus, source_id, now).await;
        for _ in 1..DEADLOCK_ATTEMPTS {
            if !deadlocked(&out) {
                break;
            }
            out = self.purge_source_once(corpus, source_id, now).await;
        }
        out
    }

    async fn purge_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        source_ids: &[String],
        now: Time,
    ) -> Result<Vec<(String, PurgeReport)>> {
        let mut seen = BTreeSet::new();
        let requested: Vec<String> = source_ids
            .iter()
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect();
        if requested.is_empty() {
            return Ok(vec![]);
        }
        let mut out = self
            .purge_sources_once(corpus, partition, &requested, now)
            .await;
        for _ in 1..DEADLOCK_ATTEMPTS {
            if !deadlocked(&out) {
                break;
            }
            out = self
                .purge_sources_once(corpus, partition, &requested, now)
                .await;
        }
        out
    }

    async fn open_operation(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        create: bool,
        now: Time,
    ) -> Result<Option<bool>> {
        let c = self.client().await?;
        if create {
            c.execute(
                "INSERT INTO knowledge_operations (corpus, id, partition_label, updated_at)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                &[&corpus, &id, &partition, &now],
            )
            .await
            .map_err(db)?;
        }
        let held = c
            .query_opt(
                "UPDATE knowledge_operations SET updated_at = $4
                 WHERE corpus = $1 AND id = $2 AND partition_label = $3 RETURNING closed",
                &[&corpus, &id, &partition, &now],
            )
            .await
            .map_err(db)?;
        Ok(held.map(|r| r.get(0)))
    }

    async fn recorded_documents(
        &self,
        corpus: &str,
        operation: &str,
        source_ids: &[String],
    ) -> Result<Vec<Recorded>> {
        let c = self.client().await?;
        recorded(&*c, corpus, operation, source_ids).await
    }

    async fn record_document(
        &self,
        corpus: &str,
        operation: &OperationRef,
        result: &DocumentResult,
    ) -> Result<()> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        hold_operation(&tx, corpus, operation).await?;
        record(&tx, corpus, operation, result).await?;
        tx.commit().await.map_err(db)
    }

    async fn close_operation(&self, corpus: &str, id: &str, now: Time) -> Result<()> {
        let c = self.client().await?;
        let closed = c
            .execute(
                "UPDATE knowledge_operations SET closed = true, updated_at = $3
                 WHERE corpus = $1 AND id = $2",
                &[&corpus, &id, &now],
            )
            .await
            .map_err(db)?;
        if closed == 0 {
            return Err(KnowledgeError::NotFound);
        }
        Ok(())
    }

    async fn operation_page(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        page: PageRequest,
    ) -> Result<Option<OperationPage>> {
        let c = self.client().await?;
        let held = c
            .query_opt(
                "SELECT closed FROM knowledge_operations
                 WHERE corpus = $1 AND id = $2 AND partition_label = $3",
                &[&corpus, &id, &partition],
            )
            .await
            .map_err(db)?;
        let Some(closed) = held.map(|r| r.get(0)) else {
            return Ok(None);
        };
        c.execute(SETTLE_DOCUMENTS, &[&corpus, &id])
            .await
            .map_err(db)?;
        let mut counts = OperationCounts::default();
        for r in c
            .query(
                "SELECT state, count(*) FROM knowledge_operation_documents
                 WHERE corpus = $1 AND operation_id = $2 GROUP BY state",
                &[&corpus, &id],
            )
            .await
            .map_err(db)?
        {
            if let Some(state) = DocumentState::parse(r.get(0)) {
                counts.add(state, r.get(1));
            }
        }
        let rows = c
            .query(
                "SELECT id, source_id, state, error FROM knowledge_operation_documents
                 WHERE corpus = $1 AND operation_id = $2 AND id > $3
                   AND ($4::text IS NULL OR state = $4)
                 ORDER BY id LIMIT $5",
                &[
                    &corpus,
                    &id,
                    &page.after,
                    &page.state.map(DocumentState::as_str),
                    &(page.limit as i64 + 1),
                ],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| Ok((r.get("id"), document_row(r)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(OperationPage::new(closed, counts, rows, page.limit)))
    }

    async fn drop_operations(&self, corpus: &str, partition: Option<&str>) -> Result<()> {
        let c = self.client().await?;
        c.execute(
            "DELETE FROM knowledge_operations
             WHERE corpus = $1 AND ($2::text IS NULL OR partition_label = $2)",
            &[&corpus, &partition],
        )
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn prune_operations(&self, before: Time, limit: usize) -> Result<usize> {
        let c = self.client().await?;
        let n = c
            .execute(
                "WITH old AS MATERIALIZED (
                   SELECT corpus, id FROM knowledge_operations WHERE updated_at < $1
                   ORDER BY updated_at LIMIT $2 FOR UPDATE SKIP LOCKED)
                 DELETE FROM knowledge_operations o USING old
                 WHERE o.corpus = old.corpus AND o.id = old.id",
                &[&before, &(limit as i64)],
            )
            .await
            .map_err(db)?;
        Ok(n as usize)
    }

    async fn summary(&self, corpus: &str, source_id: &str) -> Result<Option<StoredSummary>> {
        let c = self.client().await?;
        let row = c
            .query_opt(
                "SELECT body, model, prompt_version, content_digest, created_at
                 FROM knowledge_summaries WHERE corpus = $1 AND source_id = $2",
                &[&corpus, &source_id],
            )
            .await
            .map_err(db)?;
        Ok(row.map(|r| StoredSummary {
            text: r.get(0),
            model: r.get(1),
            prompt_version: r.get(2),
            digest: r.get(3),
            created_at: r.get(4),
        }))
    }

    async fn source_digest(&self, corpus: &str, source_id: &str) -> Result<String> {
        let c = self.client().await?;
        let held = c
            .query(
                "SELECT id, content_hash FROM knowledge_episodes WHERE corpus = $1 AND source_id = $2",
                &[&corpus, &source_id],
            )
            .await
            .map_err(db)?;
        Ok(digest_of(
            held.iter().map(|r| (r.get(0), r.get(1))).collect(),
        ))
    }

    async fn save_summary(
        &self,
        corpus: &str,
        source_id: &str,
        summary: &StoredSummary,
    ) -> Result<SummarySaved> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let source = tx
            .query_opt(
                "SELECT 1 FROM knowledge_sources WHERE corpus = $1 AND id = $2 FOR UPDATE",
                &[&corpus, &source_id],
            )
            .await
            .map_err(db)?;
        if source.is_none() {
            return Ok(SummarySaved::SourceMissing);
        }
        let held = tx
            .query(
                "SELECT id, content_hash FROM knowledge_episodes WHERE corpus = $1 AND source_id = $2",
                &[&corpus, &source_id],
            )
            .await
            .map_err(db)?;
        if digest_of(held.iter().map(|r| (r.get(0), r.get(1))).collect()) != summary.digest {
            return Ok(SummarySaved::Changed);
        }
        tx.execute(
            "INSERT INTO knowledge_summaries
             (corpus, source_id, body, model, prompt_version, content_digest, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (corpus, source_id) DO UPDATE SET
               body = excluded.body, model = excluded.model,
               prompt_version = excluded.prompt_version,
               content_digest = excluded.content_digest, created_at = excluded.created_at",
            &[
                &corpus,
                &source_id,
                &summary.text,
                &summary.model,
                &summary.prompt_version,
                &summary.digest,
                &summary.created_at,
            ],
        )
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(SummarySaved::Saved)
    }

    async fn claim_summary(
        &self,
        now: Time,
        lease: chrono::Duration,
    ) -> Result<Option<SummaryClaim>> {
        let c = self.client().await?;
        let row = c
            .query_opt(
                "WITH next AS MATERIALIZED (
                   SELECT corpus, source_id FROM knowledge_summary_queue
                   WHERE due_at <= $1 ORDER BY due_at LIMIT 1 FOR UPDATE SKIP LOCKED)
                 UPDATE knowledge_summary_queue q SET due_at = $2 FROM next
                 WHERE q.corpus = next.corpus AND q.source_id = next.source_id
                 RETURNING q.corpus, q.source_id, q.due_at, q.attempts",
                &[&now, &(now + lease)],
            )
            .await
            .map_err(db)?;
        Ok(row.map(|r| SummaryClaim {
            corpus: r.get(0),
            source_id: r.get(1),
            due_at: r.get(2),
            attempts: r.get(3),
        }))
    }

    async fn postpone_summary(
        &self,
        claim: &SummaryClaim,
        until: Time,
        attempts: i32,
    ) -> Result<()> {
        let c = self.client().await?;
        c.execute(
            "UPDATE knowledge_summary_queue SET due_at = $4, attempts = $5
             WHERE corpus = $1 AND source_id = $2 AND due_at = $3",
            &[
                &claim.corpus,
                &claim.source_id,
                &claim.due_at,
                &until,
                &attempts,
            ],
        )
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn finish_summary(&self, claim: &SummaryClaim) -> Result<()> {
        let c = self.client().await?;
        c.execute(
            "DELETE FROM knowledge_summary_queue
             WHERE corpus = $1 AND source_id = $2 AND due_at = $3",
            &[&claim.corpus, &claim.source_id, &claim.due_at],
        )
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn erasure_journal(&self) -> Result<Vec<ErasureEntry>> {
        let c = self.client().await?;
        Ok(
            c.query("SELECT * FROM knowledge_erasure_journal ORDER BY seq", &[])
                .await
                .map_err(db)?
                .iter()
                .map(|r| ErasureEntry {
                    seq: r.get("seq"),
                    corpus_digest: r.get("corpus_digest"),
                    target_kind: r.get("target_kind"),
                    target_digest: r.get("target_digest"),
                    erased_at: r.get("erased_at"),
                    episodes: r.get("episodes"),
                    chunks: r.get("chunks"),
                    facts: r.get("facts"),
                })
                .collect(),
        )
    }

    async fn delete_corpus(&self, corpus: &str) -> Result<Vec<String>> {
        let mut c = self.client().await?;
        let tx = c.transaction().await.map_err(db)?;
        let parts: Vec<String> = tx
            .query(
                "DELETE FROM knowledge_partitions WHERE corpus = $1 RETURNING partition_label",
                &[&corpus],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        tx.batch_execute("SET LOCAL lock_timeout = '30s'")
            .await
            .map_err(db)?;
        for table in [
            "knowledge_operations",
            "knowledge_facts",
            "knowledge_entities",
            "knowledge_sources",
            "knowledge_jobs",
            "knowledge_index_cache",
            "knowledge_vectors",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE corpus = $1"),
                &[&corpus],
            )
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(parts)
    }
}

async fn lock_facts(tx: &Transaction<'_>, corpus: &str, touched: &[String]) -> Result<()> {
    tx.execute(
        "SELECT id FROM knowledge_facts WHERE corpus = $1 AND id = ANY(ARRAY(
           SELECT unnest($2::text[])
           UNION
           SELECT fact_id FROM knowledge_fact_versions WHERE corpus = $1 AND cause = ANY($2)))
         ORDER BY id FOR UPDATE",
        &[&corpus, &touched],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn delete_unsupported_facts(
    tx: &Transaction<'_>,
    corpus: &str,
    ids: &[String],
) -> Result<BTreeSet<String>> {
    Ok(tx
        .query(
            "DELETE FROM knowledge_facts f WHERE f.corpus = $1 AND f.id = ANY($2)
               AND NOT EXISTS (SELECT 1 FROM knowledge_evidence e
                               WHERE e.corpus = f.corpus AND e.fact_id = f.id)
             RETURNING f.id",
            &[&corpus, &ids],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

async fn erase_orphan_facts(tx: &Transaction<'_>) -> Result<()> {
    let mut orphans: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for r in tx
        .query(
            "SELECT corpus, id, partition_label FROM knowledge_facts f
             WHERE NOT EXISTS (SELECT 1 FROM knowledge_evidence e
                               WHERE e.corpus = f.corpus AND e.fact_id = f.id)",
            &[],
        )
        .await
        .map_err(db)?
    {
        orphans
            .entry(r.get(0))
            .or_default()
            .insert(r.get(1), r.get(2));
    }
    let now: Time = tx.query_one("SELECT now()", &[]).await.map_err(db)?.get(0);
    for (corpus, facts) in &orphans {
        let ids: Vec<String> = facts.keys().cloned().collect();
        lock_facts(tx, corpus, &ids).await?;
        let dead = delete_unsupported_facts(tx, corpus, &ids).await?;
        splice_dead(tx, corpus, &dead).await?;
        sweep_entities(tx, corpus).await?;
        let targets: Vec<String> = dead
            .iter()
            .map(|id| format!("{}\u{1f}{id}", namespace(corpus, &facts[id])))
            .collect();
        tx.execute(
            "INSERT INTO knowledge_jobs
               (corpus, kind, target, state, attempts, max_attempts, next_attempt_at)
             SELECT $1, 'unproject', target, 'pending', 0, $3, $4 FROM unnest($2::text[]) AS target",
            &[&corpus, &targets, &MAX_JOB_ATTEMPTS, &now],
        )
        .await
        .map_err(db)?;
        let partitions: BTreeSet<&String> = dead.iter().map(|id| &facts[id]).collect();
        for partition in partitions {
            bump(tx, corpus, partition).await?;
            tx.execute(
                "DELETE FROM knowledge_index_cache WHERE corpus = $1 AND partition_label = $2",
                &[&corpus, partition],
            )
            .await
            .map_err(db)?;
        }
    }
    Ok(())
}

async fn splice_dead(tx: &Transaction<'_>, corpus: &str, dead: &BTreeSet<String>) -> Result<()> {
    let dead_vec: Vec<String> = dead.iter().cloned().collect();
    let affected: Vec<String> = tx
        .query(
            "SELECT DISTINCT fact_id FROM knowledge_fact_versions WHERE corpus = $1 AND cause = ANY($2)",
            &[&corpus, &dead_vec],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    for mut f in load_facts(tx, corpus, &affected).await? {
        splice_versions(&mut f, dead);
        tx.execute(
            "DELETE FROM knowledge_fact_versions WHERE corpus = $1 AND fact_id = $2",
            &[&corpus, &f.id],
        )
        .await
        .map_err(db)?;
        for v in &f.versions {
            insert_version(tx, corpus, &f.id, v).await?;
        }
    }
    Ok(())
}

async fn sweep_entities(tx: &Transaction<'_>, corpus: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM knowledge_entities en WHERE en.corpus = $1 AND NOT EXISTS (
           SELECT 1 FROM knowledge_facts f
           WHERE f.corpus = en.corpus AND (f.subject = en.id OR f.object_entity = en.id))",
        &[&corpus],
    )
    .await
    .map_err(db)?;
    Ok(())
}

async fn purge_sources_tx(
    tx: &Transaction<'_>,
    corpus: &str,
    order: &[String],
    partitions: &BTreeMap<String, String>,
    now: Time,
) -> Result<Vec<(String, PurgeReport)>> {
    let mut reports: BTreeMap<&str, PurgeReport> = order
        .iter()
        .map(|id| {
            (
                id.as_str(),
                PurgeReport {
                    partition: partitions[id].clone(),
                    ..Default::default()
                },
            )
        })
        .collect();
    let episode_source: BTreeMap<String, String> = tx
        .query(
            "SELECT id, source_id FROM knowledge_episodes
             WHERE corpus = $1 AND source_id = ANY($2) ORDER BY id FOR UPDATE",
            &[&corpus, &order],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let episode_ids: Vec<String> = episode_source.keys().cloned().collect();
    for source in episode_source.values() {
        if let Some(r) = reports.get_mut(source.as_str()) {
            r.episodes += 1;
        }
    }
    let chunks: Vec<(String, String)> = tx
        .query(
            "SELECT id, episode_id FROM knowledge_chunks WHERE corpus = $1 AND episode_id = ANY($2) ORDER BY id",
            &[&corpus, &episode_ids],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    for (id, episode) in &chunks {
        if let Some(r) = reports.get_mut(episode_source[episode].as_str()) {
            r.chunks += 1;
            r.point_ids.push(id.clone());
        }
    }
    let mut touched: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for r in tx
        .query(
            "SELECT DISTINCT fact_id, episode_id FROM knowledge_evidence WHERE corpus = $1 AND episode_id = ANY($2)",
            &[&corpus, &episode_ids],
        )
        .await
        .map_err(db)?
    {
        let episode: String = r.get(1);
        touched
            .entry(episode_source[&episode].as_str())
            .or_default()
            .insert(r.get(0));
    }
    let all_touched: Vec<String> = touched
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    lock_facts(tx, corpus, &all_touched).await?;
    tx.execute(
        "DELETE FROM knowledge_sources WHERE corpus = $1 AND id = ANY($2)",
        &[&corpus, &order],
    )
    .await
    .map_err(db)?;
    tx.execute(
        "DELETE FROM knowledge_evidence WHERE corpus = $1 AND source_id = ANY($2)",
        &[&corpus, &order],
    )
    .await
    .map_err(db)?;
    tx.execute(
        "DELETE FROM knowledge_vectors WHERE corpus = $1 AND source_id = ANY($2)",
        &[&corpus, &order],
    )
    .await
    .map_err(db)?;
    let dead = delete_unsupported_facts(tx, corpus, &all_touched).await?;
    let mut deleted_by: BTreeMap<&str, &str> = BTreeMap::new();
    for id in order {
        for fact in touched.get(id.as_str()).into_iter().flatten() {
            if dead.contains(fact) {
                deleted_by.insert(fact.as_str(), id.as_str());
            }
        }
    }
    for id in order {
        let r = reports.get_mut(id.as_str()).expect("a report per source");
        for fact in touched.get(id.as_str()).into_iter().flatten() {
            if deleted_by.get(fact.as_str()) == Some(&id.as_str()) {
                r.facts_deleted += 1;
                r.point_ids.push(fact.clone());
            } else {
                r.facts_kept += 1;
                r.kept_fact_ids.push(fact.clone());
            }
        }
    }
    splice_dead(tx, corpus, &dead).await?;
    tx.execute(
        "DELETE FROM knowledge_entity_aliases WHERE corpus = $1 AND source_id = ANY($2)",
        &[&corpus, &order],
    )
    .await
    .map_err(db)?;
    sweep_entities(tx, corpus).await?;
    let targets: Vec<String> = episode_ids
        .iter()
        .cloned()
        .chain(chunks.into_iter().map(|(id, _)| id))
        .collect();
    tx.execute(
        "DELETE FROM knowledge_jobs WHERE corpus = $1 AND target = ANY($2)
           AND state NOT IN ('succeeded', 'failed')",
        &[&corpus, &targets],
    )
    .await
    .map_err(db)?;
    let touched_partitions: BTreeSet<&String> = partitions.values().collect();
    for partition in touched_partitions {
        bump(tx, corpus, partition).await?;
        tx.execute(
            "DELETE FROM knowledge_index_cache WHERE corpus = $1 AND partition_label = $2",
            &[&corpus, partition],
        )
        .await
        .map_err(db)?;
    }
    let digests: Vec<String> = order.iter().map(|id| digest_hex(&[corpus, id])).collect();
    let episodes: Vec<i64> = order
        .iter()
        .map(|id| reports[id.as_str()].episodes)
        .collect();
    let chunk_counts: Vec<i64> = order.iter().map(|id| reports[id.as_str()].chunks).collect();
    let facts: Vec<i64> = order
        .iter()
        .map(|id| reports[id.as_str()].facts_deleted)
        .collect();
    tx.execute(
        "INSERT INTO knowledge_erasure_journal
         (corpus_digest, target_kind, target_digest, erased_at, episodes, chunks, facts)
         SELECT $1, 'source', t.digest, $3, t.episodes, t.chunks, t.facts
         FROM unnest($2::text[], $4::bigint[], $5::bigint[], $6::bigint[])
              WITH ORDINALITY AS t(digest, episodes, chunks, facts, n)
         ORDER BY t.n",
        &[
            &digest_hex(&[corpus]),
            &digests,
            &now,
            &episodes,
            &chunk_counts,
            &facts,
        ],
    )
    .await
    .map_err(db)?;
    Ok(order
        .iter()
        .map(|id| {
            (
                id.clone(),
                reports.remove(id.as_str()).expect("a report per source"),
            )
        })
        .collect())
}

async fn purge_tx(
    tx: &Transaction<'_>,
    corpus: &str,
    src: &Source,
    only: Option<&[String]>,
    forget: bool,
    now: Time,
) -> Result<PurgeReport> {
    let mut report = PurgeReport {
        partition: src.partition.clone(),
        ..Default::default()
    };
    let episode_ids: Vec<String> = match only {
        Some(ids) => tx
            .query(
                "SELECT id FROM knowledge_episodes
                 WHERE corpus = $1 AND source_id = $2 AND id = ANY($3) ORDER BY id FOR UPDATE",
                &[&corpus, &src.id, &ids],
            )
            .await
            .map_err(db)?,
        None => tx
            .query(
                "SELECT id FROM knowledge_episodes
                 WHERE corpus = $1 AND source_id = $2 ORDER BY id FOR UPDATE",
                &[&corpus, &src.id],
            )
            .await
            .map_err(db)?,
    }
    .iter()
    .map(|r| r.get(0))
    .collect();
    let chunk_ids: Vec<String> = tx
        .query(
            "SELECT id FROM knowledge_chunks WHERE corpus = $1 AND episode_id = ANY($2) ORDER BY id",
            &[&corpus, &episode_ids],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let touched: Vec<String> = tx
        .query(
            "SELECT DISTINCT fact_id FROM knowledge_evidence WHERE corpus = $1 AND episode_id = ANY($2)",
            &[&corpus, &episode_ids],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    lock_facts(tx, corpus, &touched).await?;
    if only.is_some() {
        tx.execute(
            "DELETE FROM knowledge_episodes WHERE corpus = $1 AND id = ANY($2)",
            &[&corpus, &episode_ids],
        )
        .await
        .map_err(db)?;
    } else {
        tx.execute(
            "DELETE FROM knowledge_sources WHERE corpus = $1 AND id = $2",
            &[&corpus, &src.id],
        )
        .await
        .map_err(db)?;
        tx.execute(
            "DELETE FROM knowledge_evidence WHERE corpus = $1 AND source_id = $2",
            &[&corpus, &src.id],
        )
        .await
        .map_err(db)?;
    }
    if forget {
        tx.execute(
            "DELETE FROM knowledge_vectors WHERE corpus = $1 AND source_id = $2",
            &[&corpus, &src.id],
        )
        .await
        .map_err(db)?;
    } else {
        tx.execute(
            "UPDATE knowledge_vectors SET removed_at = $3 WHERE corpus = $1 AND point_id = ANY($2)",
            &[&corpus, &chunk_ids, &now],
        )
        .await
        .map_err(db)?;
    }
    let dead = delete_unsupported_facts(tx, corpus, &touched).await?;
    report.episodes = episode_ids.len() as i64;
    report.chunks = chunk_ids.len() as i64;
    report.facts_deleted = dead.len() as i64;
    report.facts_kept = (touched.len() - dead.len()) as i64;
    report.kept_fact_ids = touched
        .iter()
        .filter(|id| !dead.contains(*id))
        .cloned()
        .collect();
    report.point_ids.extend(chunk_ids.iter().cloned());
    report.point_ids.extend(dead.iter().cloned());

    splice_dead(tx, corpus, &dead).await?;
    tx.execute(
        "DELETE FROM knowledge_entity_aliases WHERE corpus = $1 AND source_id = $2
           AND NOT EXISTS (SELECT 1 FROM knowledge_episodes
                           WHERE corpus = $1 AND source_id = $2)",
        &[&corpus, &src.id],
    )
    .await
    .map_err(db)?;
    sweep_entities(tx, corpus).await?;
    let targets: Vec<String> = episode_ids.iter().chain(&chunk_ids).cloned().collect();
    tx.execute(
        "DELETE FROM knowledge_jobs WHERE corpus = $1 AND target = ANY($2)
           AND state NOT IN ('succeeded', 'failed')",
        &[&corpus, &targets],
    )
    .await
    .map_err(db)?;
    bump(tx, corpus, &src.partition).await?;
    tx.execute(
        "DELETE FROM knowledge_index_cache WHERE corpus = $1 AND partition_label = $2",
        &[&corpus, &src.partition],
    )
    .await
    .map_err(db)?;
    tx.execute(
        "INSERT INTO knowledge_erasure_journal
         (corpus_digest, target_kind, target_digest, erased_at, episodes, chunks, facts)
         VALUES ($1, 'source', $2, $3, $4, $5, $6)",
        &[
            &digest_hex(&[corpus]),
            &digest_hex(&[corpus, &src.id]),
            &now,
            &report.episodes,
            &report.chunks,
            &report.facts_deleted,
        ],
    )
    .await
    .map_err(db)?;
    Ok(report)
}
