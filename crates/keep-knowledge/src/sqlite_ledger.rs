use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use keep_sqlite::rusqlite::types::FromSqlError;
use keep_sqlite::rusqlite::{self, Connection, Row, params};
use keep_sqlite::{BACKEND, Db, Floats, Json, Micros, Migration, Query as _, Tx, list};
use keep_store::ScoredId;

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

pub const SQLITE_MIGRATIONS: &[Migration] = &[(
    "knowledge_0001_ledger",
    include_str!("../migrations/sqlite/knowledge_0001_ledger.sql"),
)];

const NEXT_DUE_CORPUS: &str = "SELECT corpus FROM knowledge_jobs
     WHERE state IN ('pending', 'retry_scheduled', 'running')
       AND lane = ?1 AND corpus > ?2 AND next_attempt_at <= ?3
     ORDER BY corpus LIMIT 1";

const JOB_QUEUE: &str = "SELECT lane, state, count(*) AS n,
       min(next_attempt_at) FILTER (WHERE next_attempt_at <= ?1) AS due
     FROM knowledge_jobs WHERE state IN ('pending', 'retry_scheduled', 'running') GROUP BY lane, state
     UNION ALL
     SELECT lane, 'failed', count(*), NULL FROM knowledge_jobs WHERE state = 'failed' GROUP BY lane";

const PRUNE_SUCCEEDED: &str = "DELETE FROM knowledge_jobs WHERE id IN (
       SELECT id FROM knowledge_jobs WHERE state = 'succeeded' AND next_attempt_at < ?1
       ORDER BY next_attempt_at LIMIT ?2)";
const PRUNE_FAILED: &str = "DELETE FROM knowledge_jobs WHERE id IN (
       SELECT id FROM knowledge_jobs WHERE state = 'failed' AND next_attempt_at < ?1
       ORDER BY next_attempt_at LIMIT ?2)";

const FAIL_DOCUMENTS: &str = "UPDATE knowledge_operation_documents SET state = 'failed', error = ?3
     WHERE corpus = ?1 AND state = 'stored' AND source_id IN (
       SELECT source_id FROM knowledge_episodes WHERE corpus = ?1 AND id = ?2
       UNION ALL
       SELECT source_id FROM knowledge_chunks WHERE corpus = ?1 AND id = ?2
       UNION ALL
       SELECT source_id FROM knowledge_evidence WHERE corpus = ?1 AND fact_id = ?2)";

const SETTLE_DOCUMENTS: &str = "WITH open AS MATERIALIZED (
       SELECT target FROM knowledge_jobs
       WHERE corpus = ?1 AND state IN ('pending', 'retry_scheduled', 'running'))
     UPDATE knowledge_operation_documents SET state = 'indexed'
     WHERE corpus = ?1 AND operation_id = ?2 AND state = 'stored' AND source_id NOT IN (
       SELECT e.source_id FROM open
       CROSS JOIN knowledge_episodes e ON e.corpus = ?1 AND e.id = open.target
       UNION
       SELECT c.source_id FROM open
       CROSS JOIN knowledge_chunks c ON c.corpus = ?1 AND c.id = open.target
       UNION
       SELECT v.source_id FROM open
       CROSS JOIN knowledge_evidence v ON v.corpus = ?1 AND v.fact_id = open.target)";

const DUE_JOBS: &str = "SELECT id FROM knowledge_jobs
     WHERE lane = ?1 AND corpus = ?2 AND state IN ('pending', 'retry_scheduled', 'running')
       AND next_attempt_at <= ?3
     ORDER BY id LIMIT ?4";

const DUE_SOURCE_JOBS: &str = "SELECT id FROM knowledge_jobs
     WHERE corpus = ?1 AND state IN ('pending', 'retry_scheduled', 'running')
       AND next_attempt_at <= ?3
       AND target IN (
         SELECT id FROM knowledge_episodes WHERE corpus = ?1 AND source_id = ?2
         UNION ALL
         SELECT id FROM knowledge_chunks WHERE corpus = ?1 AND source_id = ?2
         UNION ALL
         SELECT fact_id FROM knowledge_evidence WHERE corpus = ?1 AND source_id = ?2)
     ORDER BY id LIMIT ?4";

const WORD_HITS: &str = "SELECT coalesce(c.id, f.id) AS id, -bm25(knowledge_words) AS score
     FROM knowledge_words w
     LEFT JOIN knowledge_chunks c
       ON w.rowid % 2 = 0 AND c.rid = w.rowid / 2 AND c.corpus = ?1
       AND c.partition_label IN (SELECT value FROM json_each(?2))
       AND (?5 IS NULL OR c.source_id IN (SELECT value FROM json_each(?5)))
     LEFT JOIN knowledge_facts f
       ON w.rowid % 2 = 1 AND f.rid = w.rowid / 2 AND f.corpus = ?1
       AND f.partition_label IN (SELECT value FROM json_each(?2))
       AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                   WHERE v.corpus = f.corpus AND v.fact_id = f.id AND v.invalidated_at IS NULL)
       AND (?5 IS NULL OR EXISTS (
         SELECT 1 FROM knowledge_evidence e
         WHERE e.corpus = f.corpus AND e.fact_id = f.id
           AND e.source_id IN (SELECT value FROM json_each(?5))))
     WHERE knowledge_words MATCH ?3 AND coalesce(c.id, f.id) IS NOT NULL
     ORDER BY score DESC, id LIMIT ?4";

const STOPWORDS: &str = "i me my myself we our ours ourselves you your yours yourself yourselves he \
     him his himself she her hers herself it its itself they them their theirs themselves what \
     which who whom this that these those am is are was were be been being have has had having do \
     does did doing a an the and but if or because as until while of at by for with about against \
     between into through during before after above below to from up down in out on off over under \
     again further then once here there when where why how all any both each few more most other \
     some such no nor not only own same so than too very s t can will just don should now";

impl From<rusqlite::Error> for KnowledgeError {
    fn from(e: rusqlite::Error) -> Self {
        keep_sqlite::Error::from(e).into()
    }
}

impl From<keep_sqlite::Error> for KnowledgeError {
    fn from(e: keep_sqlite::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

fn storable<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<()> {
    if values.into_iter().any(|v| v.contains('\0')) {
        return Err(KnowledgeError::Invalid(
            "a value cannot be stored: it has a NUL character or is too long".into(),
        ));
    }
    Ok(())
}

fn storable_batch(batch: &IngestBatch) -> Result<()> {
    let s = &batch.source;
    storable([
        s.corpus.as_str(),
        &s.id,
        &s.partition,
        &s.collection,
        &s.title,
    ])?;
    storable(s.metadata.iter().flat_map(|(k, v)| [k.as_str(), v]))?;
    storable(
        batch
            .episodes
            .iter()
            .flat_map(|e| [e.id.as_str(), &e.speaker, &e.text]),
    )
}

fn storable_changes(cs: &ChangeSet) -> Result<()> {
    storable(
        cs.entities
            .iter()
            .flat_map(|e| [e.name.as_str(), &e.kind])
            .chain(cs.aliases.iter().map(|a| a.alias.as_str())),
    )?;
    storable(cs.new_facts.iter().flat_map(|f| {
        [
            f.subject.as_str(),
            &f.predicate,
            &f.object,
            &f.text,
            f.object_entity.as_deref().unwrap_or_default(),
        ]
    }))?;
    storable(
        cs.new_facts
            .iter()
            .flat_map(|f| &f.evidence)
            .chain(&cs.evidence)
            .flat_map(|e| [e.quote.as_str(), &e.extractor]),
    )
}

pub struct SqliteLedger {
    db: Db,
}

impl SqliteLedger {
    pub async fn new(db: Db) -> Result<Self> {
        db.write(|tx| {
            tx.run(
                "UPDATE knowledge_jobs SET next_attempt_at = ?1
                 WHERE state = 'running' AND next_attempt_at > ?1
                   AND state IN ('pending', 'retry_scheduled', 'running')",
                [Micros(chrono::Utc::now())],
            )
        })
        .await?;
        Ok(Self { db })
    }
}

fn time(r: &Row<'_>, column: &str) -> rusqlite::Result<Time> {
    Ok(r.get::<_, Micros>(column)?.0)
}

fn maybe_time(r: &Row<'_>, column: &str) -> rusqlite::Result<Option<Time>> {
    Ok(r.get::<_, Option<Micros>>(column)?.map(|t| t.0))
}

fn word(r: &Row<'_>, column: &str) -> rusqlite::Result<String> {
    r.get(column)
}

fn first<T: rusqlite::types::FromSql>(r: &Row<'_>) -> rusqlite::Result<T> {
    r.get(0)
}

fn pair<A: rusqlite::types::FromSql, B: rusqlite::types::FromSql>(
    r: &Row<'_>,
) -> rusqlite::Result<(A, B)> {
    Ok((r.get(0)?, r.get(1)?))
}

fn sorted(r: &Row<'_>, column: usize) -> rusqlite::Result<Vec<String>> {
    let Json(mut values) = r.get::<_, Json<Vec<String>>>(column)?;
    values.sort_unstable();
    Ok(values)
}

fn source_row(r: &Row<'_>) -> rusqlite::Result<Source> {
    Ok(Source {
        corpus: r.get("corpus")?,
        id: r.get("id")?,
        partition: r.get("partition_label")?,
        collection: r.get("collection")?,
        title: r.get("title")?,
        kind: SourceKind::parse(&word(r, "kind")?),
        created_at: time(r, "created_at")?,
        metadata: r.get::<_, Json<_>>("metadata")?.0,
    })
}

fn episode_row(r: &Row<'_>) -> rusqlite::Result<Episode> {
    Ok(Episode {
        corpus: r.get("corpus")?,
        id: r.get("id")?,
        source_id: r.get("source_id")?,
        partition: r.get("partition_label")?,
        ordinal: r.get("ordinal")?,
        speaker: r.get("speaker")?,
        occurred_at: maybe_time(r, "occurred_at")?,
        recorded_at: time(r, "recorded_at")?,
        text: r.get("text")?,
        content_hash: r.get("content_hash")?,
    })
}

fn chunk_row(r: &Row<'_>) -> rusqlite::Result<Chunk> {
    Ok(Chunk {
        corpus: r.get("corpus")?,
        id: r.get("id")?,
        episode_id: r.get("episode_id")?,
        source_id: r.get("source_id")?,
        partition: r.get("partition_label")?,
        ordinal: r.get("ordinal")?,
        char_start: r.get("char_start")?,
        char_end: r.get("char_end")?,
        speaker: r.get("speaker")?,
        text: r.get("text")?,
        occurred_at: maybe_time(r, "occurred_at")?,
        recorded_at: time(r, "recorded_at")?,
    })
}

fn fact_row(r: &Row<'_>) -> rusqlite::Result<Fact> {
    Ok(Fact {
        corpus: r.get("corpus")?,
        id: r.get("id")?,
        partition: r.get("partition_label")?,
        subject: r.get("subject")?,
        predicate: r.get("predicate")?,
        object: r.get("object")?,
        object_entity: r.get("object_entity")?,
        text: r.get("text")?,
        versions: vec![],
        evidence: vec![],
    })
}

fn version_row(r: &Row<'_>) -> rusqlite::Result<FactVersion> {
    Ok(FactVersion {
        version: r.get("version")?,
        valid_from: maybe_time(r, "valid_from")?,
        valid_to: maybe_time(r, "valid_to")?,
        valid_from_basis: TimeBasis::parse(&word(r, "valid_from_basis")?),
        status: FactStatus::parse(&word(r, "status")?),
        recorded_at: time(r, "recorded_at")?,
        invalidated_at: maybe_time(r, "invalidated_at")?,
        cause: r.get("cause")?,
    })
}

fn evidence_row(r: &Row<'_>) -> rusqlite::Result<Evidence> {
    Ok(Evidence {
        corpus: r.get("corpus")?,
        id: r.get("id")?,
        fact_id: r.get("fact_id")?,
        episode_id: r.get("episode_id")?,
        source_id: r.get("source_id")?,
        partition: r.get("partition_label")?,
        char_start: r.get("char_start")?,
        char_end: r.get("char_end")?,
        quote: r.get("quote")?,
        extractor: r.get("extractor")?,
        recorded_at: time(r, "recorded_at")?,
    })
}

fn job_row(r: &Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get("id")?,
        corpus: r.get("corpus")?,
        kind: JobKind::parse(&word(r, "kind")?),
        target: r.get("target")?,
        state: JobState::parse(&word(r, "state")?),
        attempts: r.get("attempts")?,
        max_attempts: r.get("max_attempts")?,
        next_attempt_at: time(r, "next_attempt_at")?,
        lease: r.get("lease")?,
        last_error: r.get("last_error")?,
        lane: Lane::parse(&word(r, "lane")?),
    })
}

fn document_row(r: &Row<'_>) -> rusqlite::Result<DocumentResult> {
    let state = word(r, "state")?;
    Ok(DocumentResult {
        source_id: r.get("source_id")?,
        state: DocumentState::parse(&state).ok_or_else(|| {
            FromSqlError::Other(format!("unknown document state {state:?}").into())
        })?,
        error: r.get::<_, Option<Json<_>>>("error")?.map(|e| e.0),
    })
}

fn load_facts(c: &Connection, corpus: &str, ids: &[String]) -> Result<Vec<Fact>> {
    let mut facts = Vec::with_capacity(ids.len());
    let mut seen = BTreeSet::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let Some(mut fact) = c.one(
            "SELECT * FROM knowledge_facts WHERE corpus = ?1 AND id = ?2",
            (corpus, id),
            fact_row,
        )?
        else {
            continue;
        };
        fact.versions = c.all(
            "SELECT * FROM knowledge_fact_versions WHERE corpus = ?1 AND fact_id = ?2
             ORDER BY version",
            (corpus, id),
            version_row,
        )?;
        fact.evidence = c.all(
            "SELECT * FROM knowledge_evidence WHERE corpus = ?1 AND fact_id = ?2
             ORDER BY recorded_at, id",
            (corpus, id),
            evidence_row,
        )?;
        facts.push(fact);
    }
    Ok(facts)
}

fn load_entity(
    c: &Connection,
    corpus: &str,
    id: &str,
    sources: Option<&str>,
) -> Result<Option<Entity>> {
    let found = c.one(
        "SELECT * FROM knowledge_entities WHERE corpus = ?1 AND id = ?2",
        (corpus, id),
        |r| {
            Ok(Entity {
                corpus: r.get("corpus")?,
                id: r.get("id")?,
                partition: r.get("partition_label")?,
                name: r.get("name")?,
                kind: r.get("kind")?,
                aliases: Default::default(),
            })
        },
    )?;
    let Some(mut entity) = found else {
        return Ok(None);
    };
    entity.aliases = c
        .all(
            "SELECT DISTINCT alias FROM knowledge_entity_aliases
             WHERE corpus = ?1 AND entity_id = ?2
               AND (?3 IS NULL OR source_id IN (SELECT value FROM json_each(?3)))",
            (corpus, id, sources),
            first,
        )?
        .into_iter()
        .collect();
    Ok(Some(entity))
}

fn entity_ids(
    c: &Connection,
    corpus: &str,
    partitions: &str,
    names: &str,
    sources: Option<&str>,
) -> Result<Vec<String>> {
    Ok(c.all(
        "SELECT id FROM knowledge_entities
         WHERE corpus = ?1 AND partition_label IN (SELECT value FROM json_each(?2))
           AND norm_name IN (SELECT value FROM json_each(?3))
         UNION
         SELECT en.id FROM knowledge_entity_aliases a
         JOIN knowledge_entities en ON en.corpus = a.corpus AND en.id = a.entity_id
         WHERE a.corpus = ?1 AND a.norm_alias IN (SELECT value FROM json_each(?3))
           AND en.partition_label IN (SELECT value FROM json_each(?2))
           AND (?4 IS NULL OR a.source_id IN (SELECT value FROM json_each(?4)))
         ORDER BY 1",
        (corpus, partitions, names, sources),
        first,
    )?)
}

fn turns(c: &Connection, corpus: &str, source_id: &str) -> Result<Vec<(String, String)>> {
    Ok(c.all(
        "SELECT id, content_hash FROM knowledge_episodes WHERE corpus = ?1 AND source_id = ?2",
        (corpus, source_id),
        pair,
    )?)
}

fn turns_digest(turns: &[(String, String)]) -> String {
    digest_of(
        turns
            .iter()
            .map(|(id, hash)| (id.as_str(), hash.as_str()))
            .collect(),
    )
}

fn bump(tx: &Tx<'_>, corpus: &str, partition: &str) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_partitions (corpus, partition_label, generation) VALUES (?1, ?2, 1)
         ON CONFLICT (corpus, partition_label) DO UPDATE SET generation = generation + 1",
        (corpus, partition),
    )?;
    Ok(())
}

fn hold_operation(tx: &Tx<'_>, corpus: &str, operation: &OperationRef) -> Result<()> {
    writable(tx.one(
        "SELECT closed FROM knowledge_operations WHERE corpus = ?1 AND id = ?2",
        (corpus, &operation.id),
        first,
    )?)
}

fn recorded(
    c: &Connection,
    corpus: &str,
    operation: &str,
    source_id: &str,
) -> Result<Option<Recorded>> {
    Ok(c.one(
        "SELECT source_id, digest, state, error FROM knowledge_operation_documents
         WHERE corpus = ?1 AND operation_id = ?2 AND source_id = ?3",
        (corpus, operation, source_id),
        |r| {
            Ok(Recorded {
                digest: r.get("digest")?,
                result: document_row(r)?,
            })
        },
    )?)
}

fn record(
    tx: &Tx<'_>,
    corpus: &str,
    operation: &OperationRef,
    result: &DocumentResult,
) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_operation_documents
           (corpus, operation_id, source_id, digest, state, error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (corpus, operation_id, source_id)
         DO UPDATE SET digest = excluded.digest, state = excluded.state, error = excluded.error",
        (
            corpus,
            &operation.id,
            &result.source_id,
            &operation.digest,
            result.state.as_str(),
            result.error.as_ref().map(Json),
        ),
    )?;
    Ok(())
}

fn unrecord(
    tx: &Tx<'_>,
    corpus: &str,
    partition: Option<&str>,
    source_ids: &[String],
) -> Result<()> {
    let dropped = tx.run(
        "DELETE FROM knowledge_operation_documents
         WHERE corpus = ?1 AND source_id IN (SELECT value FROM json_each(?2))
           AND (?3 IS NULL OR EXISTS (
             SELECT 1 FROM knowledge_operations o
             WHERE o.corpus = knowledge_operation_documents.corpus
               AND o.id = knowledge_operation_documents.operation_id
               AND o.partition_label = ?3))",
        (corpus, list(source_ids), partition),
    )?;
    if dropped > 0 {
        tx.erases();
    }
    Ok(())
}

fn add_jobs(tx: &Tx<'_>, corpus: &str, jobs: &[NewJob], now: Time) -> Result<()> {
    for job in jobs {
        tx.run(
            "INSERT INTO knowledge_jobs
               (corpus, kind, target, state, attempts, max_attempts, next_attempt_at, lane)
             VALUES (?1, ?2, ?3, 'pending', 0, ?4, ?5, ?6)",
            (
                corpus,
                job.kind.as_str(),
                &job.target,
                MAX_JOB_ATTEMPTS,
                Micros(now),
                job.lane.as_str(),
            ),
        )?;
    }
    Ok(())
}

fn lease_jobs(tx: &Tx<'_>, ids: &[i64], now: Time) -> Result<Vec<Job>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let lease_until = Micros(now + chrono::Duration::seconds(LEASE_SECONDS));
    let last: i64 = tx.query_row("SELECT last FROM knowledge_job_lease", [], first)?;
    tx.run(
        "UPDATE knowledge_job_lease SET last = ?1",
        [last + ids.len() as i64],
    )?;
    let mut jobs = Vec::with_capacity(ids.len());
    for (lease, id) in (last + 1..).zip(ids) {
        jobs.extend(tx.one(
            "UPDATE knowledge_jobs
             SET state = 'running', attempts = attempts + 1, lease = ?2, next_attempt_at = ?3
             WHERE id = ?1 RETURNING *",
            (id, lease, lease_until),
            job_row,
        )?);
    }
    Ok(jobs)
}

fn finish_job(tx: &Tx<'_>, job: &Job) -> Result<bool> {
    let n = tx.run(
        "UPDATE knowledge_jobs SET state = 'succeeded', lease = NULL
         WHERE id = ?1 AND lease = ?2 AND state = 'running'",
        (job.id, job.lease),
    )?;
    Ok(n == 1)
}

fn insert_version(tx: &Tx<'_>, corpus: &str, fact_id: &str, v: &FactVersion) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_fact_versions
         (corpus, fact_id, version, valid_from, valid_to, valid_from_basis, status, recorded_at,
          invalidated_at, cause)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        (
            corpus,
            fact_id,
            v.version,
            v.valid_from.map(Micros),
            v.valid_to.map(Micros),
            v.valid_from_basis.as_str(),
            v.status.as_str(),
            Micros(v.recorded_at),
            v.invalidated_at.map(Micros),
            &v.cause,
        ),
    )?;
    Ok(())
}

fn insert_evidence(tx: &Tx<'_>, e: &Evidence) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_evidence
         (corpus, id, fact_id, episode_id, source_id, partition_label, char_start, char_end, quote,
          extractor, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT DO NOTHING",
        (
            &e.corpus,
            &e.id,
            &e.fact_id,
            &e.episode_id,
            &e.source_id,
            &e.partition,
            e.char_start,
            e.char_end,
            &e.quote,
            &e.extractor,
            Micros(e.recorded_at),
        ),
    )?;
    Ok(())
}

fn insert_source(tx: &Tx<'_>, s: &Source) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_sources
         (corpus, id, partition_label, collection, title, kind, created_at, metadata)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        (
            &s.corpus,
            &s.id,
            &s.partition,
            &s.collection,
            &s.title,
            s.kind.as_str(),
            Micros(s.created_at),
            Json(&s.metadata),
        ),
    )?;
    Ok(())
}

fn insert_episode(tx: &Tx<'_>, corpus: &str, e: &Episode) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_episodes
         (corpus, id, source_id, partition_label, ordinal, speaker, occurred_at, recorded_at, text,
          content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        (
            corpus,
            &e.id,
            &e.source_id,
            &e.partition,
            e.ordinal,
            &e.speaker,
            e.occurred_at.map(Micros),
            Micros(e.recorded_at),
            &e.text,
            &e.content_hash,
        ),
    )?;
    Ok(())
}

fn insert_chunk(tx: &Tx<'_>, corpus: &str, c: &Chunk) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_chunks
         (corpus, id, episode_id, source_id, partition_label, ordinal, char_start, char_end,
          speaker, text, occurred_at, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        (
            corpus,
            &c.id,
            &c.episode_id,
            &c.source_id,
            &c.partition,
            c.ordinal,
            c.char_start,
            c.char_end,
            &c.speaker,
            &c.text,
            c.occurred_at.map(Micros),
            Micros(c.recorded_at),
        ),
    )?;
    tx.run(
        "UPDATE knowledge_vectors SET removed_at = NULL
         WHERE corpus = ?1 AND point_id = ?2 AND removed_at IS NOT NULL",
        (corpus, &c.id),
    )?;
    Ok(())
}

fn revise(
    tx: &Tx<'_>,
    prev: &Source,
    batch: &IngestBatch,
    report: &mut IngestReport,
) -> Result<Revision> {
    let src = &batch.source;
    let corpus = src.corpus.as_str();
    let held = if batch.replace {
        turns(tx, corpus, &src.id)?.into_iter().collect()
    } else {
        BTreeSet::new()
    };
    let plan = revision_plan(prev, batch, held)?;
    if plan.full {
        report.purged = Some(purge(tx, corpus, prev, None, false, batch.now)?);
    } else if !plan.removed.is_empty() {
        let only: Vec<String> = plan.removed.iter().cloned().collect();
        report.purged = Some(purge(tx, corpus, prev, Some(&only), false, batch.now)?);
    }
    report.episodes_removed = report.purged.as_ref().map_or(0, |p| p.episodes as usize);
    report.replaced = plan.full || !plan.removed.is_empty() || plan.metadata;
    if plan.metadata && !plan.full {
        tx.run(
            "UPDATE knowledge_sources SET collection = ?3, title = ?4, metadata = ?5
             WHERE corpus = ?1 AND id = ?2",
            (
                corpus,
                &src.id,
                &src.collection,
                &src.title,
                Json(&src.metadata),
            ),
        )?;
    }
    Ok(plan)
}

fn ingest(tx: &Tx<'_>, batch: &IngestBatch) -> Result<IngestReport> {
    let src = &batch.source;
    let corpus = src.corpus.as_str();
    let mut report = IngestReport::default();
    if let Some(operation) = &batch.operation {
        hold_operation(tx, corpus, operation)?;
        let known = recorded(tx, corpus, &operation.id, &src.id)?;
        if let Some(known) = known.filter(|r| r.answers(&operation.digest)) {
            report.document = Some(known.result);
            return Ok(report);
        }
    }
    let old = tx.one(
        "SELECT * FROM knowledge_sources WHERE corpus = ?1 AND id = ?2",
        (corpus, &src.id),
        source_row,
    )?;
    let plan = match &old {
        Some(prev) => revise(tx, prev, batch, &mut report)?,
        None => Revision::default(),
    };
    if old.is_none() || plan.full {
        insert_source(tx, src)?;
        report.source_created = !report.replaced;
    }
    let mut fresh: BTreeSet<&str> = BTreeSet::new();
    for e in &batch.episodes {
        if fresh.contains(e.id.as_str()) {
            continue;
        }
        let existing: Option<(String, String)> = tx.one(
            "SELECT content_hash, source_id FROM knowledge_episodes WHERE corpus = ?1 AND id = ?2",
            (corpus, &e.id),
            pair,
        )?;
        match existing {
            Some((hash, sid)) if hash == e.content_hash && sid == e.source_id => {
                report.episodes_unchanged += 1;
            }
            Some(_) => {
                return Err(KnowledgeError::Conflict(
                    "episode already exists with different content".into(),
                ));
            }
            None => {
                fresh.insert(&e.id);
            }
        }
    }
    let mut jobs = Vec::new();
    for e in batch.episodes.iter().filter(|e| fresh.contains(&*e.id)) {
        insert_episode(tx, corpus, e)?;
        report.episodes_added += 1;
        jobs.push(NewJob {
            kind: JobKind::Extract,
            target: e.id.clone(),
            lane: batch.lane,
        });
    }
    for c in batch
        .chunks
        .iter()
        .filter(|c| fresh.contains(&*c.episode_id))
    {
        insert_chunk(tx, corpus, c)?;
        report.chunks_added += 1;
        jobs.push(NewJob {
            kind: JobKind::Project,
            target: c.id.clone(),
            lane: batch.lane,
        });
    }
    report.jobs_enqueued = jobs.len();
    add_jobs(tx, corpus, &jobs, batch.now)?;
    if report.source_created || report.replaced || report.episodes_added > 0 {
        bump(tx, corpus, &src.partition)?;
    }
    if report.changed_episodes() {
        tx.run(
            "DELETE FROM knowledge_summaries WHERE corpus = ?1 AND source_id = ?2",
            (corpus, &src.id),
        )?;
        if let Some(due) = batch.summary_due {
            tx.run(
                "INSERT INTO knowledge_summary_queue (corpus, source_id, due_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (corpus, source_id)
                 DO UPDATE SET due_at = excluded.due_at, attempts = 0",
                (corpus, &src.id, Micros(due)),
            )?;
        }
    }
    if let Some(operation) = &batch.operation {
        let result = DocumentResult::of(&src.id, &report);
        record(tx, corpus, operation, &result)?;
        report.document = Some(result);
    }
    Ok(report)
}

fn apply(tx: &Tx<'_>, cs: &ChangeSet) -> Result<ApplyOutcome> {
    let corpus = cs.corpus.as_str();
    let hash = |id: &str| -> Result<Option<String>> {
        Ok(tx.one(
            "SELECT content_hash FROM knowledge_episodes WHERE corpus = ?1 AND id = ?2",
            (corpus, id),
            first,
        )?)
    };
    if hash(&cs.episode_id)?.is_none() {
        return Ok(ApplyOutcome::EpisodeGone);
    }
    for (id, wanted) in &cs.episodes {
        if hash(id)?.as_ref() != Some(wanted) {
            return Ok(ApplyOutcome::EpisodeGone);
        }
    }
    for id in cs.relied_on_facts() {
        let held = tx.one(
            "SELECT 1 FROM knowledge_facts WHERE corpus = ?1 AND id = ?2",
            (corpus, id),
            |_| Ok(()),
        )?;
        if held.is_none() {
            return Ok(ApplyOutcome::Conflict);
        }
    }
    for v in &cs.versions {
        let current: Option<i32> = tx.one(
            "SELECT version FROM knowledge_fact_versions
             WHERE corpus = ?1 AND fact_id = ?2 AND invalidated_at IS NULL",
            (corpus, &v.fact_id),
            first,
        )?;
        if current != Some(v.expected_current) {
            return Ok(ApplyOutcome::Conflict);
        }
    }
    for e in &cs.entities {
        tx.run(
            "INSERT INTO knowledge_entities (corpus, id, partition_label, name, norm_name, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
            (
                corpus,
                &e.id,
                &cs.partition,
                &e.name,
                normalize_name(&e.name),
                &e.kind,
            ),
        )?;
    }
    for a in &cs.aliases {
        tx.run(
            "INSERT INTO knowledge_entity_aliases (corpus, entity_id, alias, norm_alias, source_id)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
            (
                corpus,
                &a.entity_id,
                &a.alias,
                normalize_name(&a.alias),
                &a.source_id,
            ),
        )?;
    }
    for f in &cs.new_facts {
        let added = tx.run(
            "INSERT INTO knowledge_facts
             (corpus, id, partition_label, subject, predicate, object, object_entity, text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT DO NOTHING",
            (
                corpus,
                &f.id,
                &f.partition,
                &f.subject,
                &f.predicate,
                &f.object,
                &f.object_entity,
                &f.text,
            ),
        )?;
        if added == 0 {
            tx.abandon();
            return Ok(ApplyOutcome::Conflict);
        }
        for v in &f.versions {
            insert_version(tx, corpus, &f.id, v)?;
        }
        for e in &f.evidence {
            insert_evidence(tx, e)?;
        }
    }
    for e in &cs.evidence {
        insert_evidence(tx, e)?;
    }
    for v in &cs.versions {
        tx.run(
            "UPDATE knowledge_fact_versions SET invalidated_at = ?3
             WHERE corpus = ?1 AND fact_id = ?2 AND invalidated_at IS NULL",
            (corpus, &v.fact_id, Micros(v.version.recorded_at)),
        )?;
        insert_version(tx, corpus, &v.fact_id, &v.version)?;
    }
    add_jobs(tx, corpus, &cs.jobs, cs.now)?;
    if !cs.is_empty() {
        bump(tx, corpus, &cs.partition)?;
    }
    Ok(ApplyOutcome::Applied)
}

fn word_query(query: &str) -> String {
    let stopwords: BTreeSet<&str> = STOPWORDS.split_ascii_whitespace().collect();
    let mut seen = BTreeSet::new();
    keep_store::lexical::tokenize(query)
        .into_iter()
        .filter(|t| !stopwords.contains(t.as_str()) && seen.insert(t.clone()))
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn projection(c: &Connection, corpus: &str, id: &str) -> Result<Option<Projection>> {
    let chunk = c.one(
        "SELECT partition_label, text, source_id FROM knowledge_chunks
         WHERE corpus = ?1 AND id = ?2",
        (corpus, id),
        |r| {
            Ok(Projection {
                partition: r.get(0)?,
                text: r.get(1)?,
                sources: vec![r.get(2)?],
            })
        },
    )?;
    if chunk.is_some() {
        return Ok(chunk);
    }
    Ok(c.one(
        "SELECT partition_label, text,
           (SELECT json_group_array(DISTINCT e.source_id) FROM knowledge_evidence e
            WHERE e.corpus = f.corpus AND e.fact_id = f.id)
         FROM knowledge_facts f WHERE corpus = ?1 AND id = ?2",
        (corpus, id),
        |r| {
            Ok(Projection {
                partition: r.get(0)?,
                text: r.get(1)?,
                sources: sorted(r, 2)?,
            })
        },
    )?)
}

fn delete_unsupported_facts(
    tx: &Tx<'_>,
    corpus: &str,
    touched: &[String],
) -> Result<BTreeSet<String>> {
    let mut dead = BTreeSet::new();
    for id in touched {
        let n = tx.run(
            "DELETE FROM knowledge_facts WHERE corpus = ?1 AND id = ?2
               AND NOT EXISTS (SELECT 1 FROM knowledge_evidence WHERE corpus = ?1 AND fact_id = ?2)",
            (corpus, id),
        )?;
        if n > 0 {
            dead.insert(id.clone());
        }
    }
    Ok(dead)
}

fn splice_dead(tx: &Tx<'_>, corpus: &str, dead: &BTreeSet<String>) -> Result<()> {
    let mut affected: BTreeSet<String> = BTreeSet::new();
    for id in dead {
        affected.extend(tx.all(
            "SELECT DISTINCT fact_id FROM knowledge_fact_versions WHERE corpus = ?1 AND cause = ?2",
            (corpus, id),
            first::<String>,
        )?);
    }
    let affected: Vec<String> = affected.into_iter().collect();
    for mut f in load_facts(tx, corpus, &affected)? {
        splice_versions(&mut f, dead);
        tx.run(
            "DELETE FROM knowledge_fact_versions WHERE corpus = ?1 AND fact_id = ?2",
            (corpus, &f.id),
        )?;
        for v in &f.versions {
            insert_version(tx, corpus, &f.id, v)?;
        }
    }
    Ok(())
}

fn sweep_entities(tx: &Tx<'_>, corpus: &str) -> Result<()> {
    tx.run(
        "DELETE FROM knowledge_entities WHERE corpus = ?1
           AND NOT EXISTS (SELECT 1 FROM knowledge_facts f
                           WHERE f.corpus = ?1 AND f.subject = knowledge_entities.id)
           AND NOT EXISTS (SELECT 1 FROM knowledge_facts f
                           WHERE f.corpus = ?1 AND f.object_entity = knowledge_entities.id)",
        [corpus],
    )?;
    Ok(())
}

fn drop_open_jobs<'a>(
    tx: &Tx<'_>,
    corpus: &str,
    targets: impl IntoIterator<Item = &'a String>,
) -> Result<()> {
    for target in targets {
        tx.run(
            "DELETE FROM knowledge_jobs WHERE corpus = ?1 AND target = ?2
               AND state IN ('pending', 'retry_scheduled', 'running')",
            (corpus, target),
        )?;
    }
    Ok(())
}

fn partition_changed(tx: &Tx<'_>, corpus: &str, partition: &str) -> Result<()> {
    bump(tx, corpus, partition)?;
    tx.run(
        "DELETE FROM knowledge_index_cache WHERE corpus = ?1 AND partition_label = ?2",
        (corpus, partition),
    )?;
    Ok(())
}

fn journal(
    tx: &Tx<'_>,
    corpus: &str,
    source_id: &str,
    report: &PurgeReport,
    now: Time,
) -> Result<()> {
    tx.run(
        "INSERT INTO knowledge_erasure_journal
         (corpus_digest, target_kind, target_digest, erased_at, episodes, chunks, facts)
         VALUES (?1, 'source', ?2, ?3, ?4, ?5, ?6)",
        (
            digest_hex(&[corpus]),
            digest_hex(&[corpus, source_id]),
            Micros(now),
            report.episodes,
            report.chunks,
            report.facts_deleted,
        ),
    )?;
    Ok(())
}

struct Doomed {
    episodes: Vec<String>,
    chunks: Vec<String>,
    facts: Vec<String>,
}

fn doomed(tx: &Tx<'_>, corpus: &str, episodes: Vec<String>) -> Result<Doomed> {
    let mut chunks = Vec::new();
    let mut facts = BTreeSet::new();
    for id in &episodes {
        chunks.extend(tx.all(
            "SELECT id FROM knowledge_chunks WHERE corpus = ?1 AND episode_id = ?2",
            (corpus, id),
            first::<String>,
        )?);
        facts.extend(tx.all(
            "SELECT DISTINCT fact_id FROM knowledge_evidence WHERE corpus = ?1 AND episode_id = ?2",
            (corpus, id),
            first::<String>,
        )?);
    }
    chunks.sort_unstable();
    Ok(Doomed {
        episodes,
        chunks,
        facts: facts.into_iter().collect(),
    })
}

fn source_episode_ids(tx: &Tx<'_>, corpus: &str, source_id: &str) -> Result<Vec<String>> {
    Ok(tx.all(
        "SELECT id FROM knowledge_episodes WHERE corpus = ?1 AND source_id = ?2 ORDER BY id",
        (corpus, source_id),
        first,
    )?)
}

fn delete_source(tx: &Tx<'_>, corpus: &str, source_id: &str) -> Result<()> {
    for sql in [
        "DELETE FROM knowledge_sources WHERE corpus = ?1 AND id = ?2",
        "DELETE FROM knowledge_evidence WHERE corpus = ?1 AND source_id = ?2",
    ] {
        tx.run(sql, (corpus, source_id))?;
    }
    Ok(())
}

fn purge_sources(
    tx: &Tx<'_>,
    corpus: &str,
    order: &[String],
    partitions: &BTreeMap<String, String>,
    now: Time,
) -> Result<Vec<(String, PurgeReport)>> {
    let mut gone: Vec<Doomed> = Vec::with_capacity(order.len());
    for id in order {
        gone.push(doomed(tx, corpus, source_episode_ids(tx, corpus, id)?)?);
    }
    for id in order {
        delete_source(tx, corpus, id)?;
        tx.run(
            "DELETE FROM knowledge_vectors WHERE corpus = ?1 AND source_id = ?2",
            (corpus, id),
        )?;
        tx.run(
            "DELETE FROM knowledge_entity_aliases WHERE corpus = ?1 AND source_id = ?2",
            (corpus, id),
        )?;
    }
    let touched: BTreeSet<String> = gone.iter().flat_map(|g| &g.facts).cloned().collect();
    let touched: Vec<String> = touched.into_iter().collect();
    let dead = delete_unsupported_facts(tx, corpus, &touched)?;
    let mut deleted_by: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, g) in gone.iter().enumerate() {
        for fact in g.facts.iter().filter(|f| dead.contains(*f)) {
            deleted_by.insert(fact, i);
        }
    }
    let mut reports = Vec::with_capacity(order.len());
    for (i, (id, g)) in order.iter().zip(&gone).enumerate() {
        let mut report = PurgeReport {
            partition: partitions[id].clone(),
            episodes: g.episodes.len() as i64,
            chunks: g.chunks.len() as i64,
            point_ids: g.chunks.clone(),
            ..Default::default()
        };
        for fact in &g.facts {
            if deleted_by.get(fact.as_str()) == Some(&i) {
                report.facts_deleted += 1;
                report.point_ids.push(fact.clone());
            } else {
                report.facts_kept += 1;
                report.kept_fact_ids.push(fact.clone());
            }
        }
        reports.push((id.clone(), report));
    }
    splice_dead(tx, corpus, &dead)?;
    sweep_entities(tx, corpus)?;
    for g in &gone {
        drop_open_jobs(tx, corpus, g.episodes.iter().chain(&g.chunks))?;
    }
    let touched_partitions: BTreeSet<&String> = partitions.values().collect();
    for partition in touched_partitions {
        partition_changed(tx, corpus, partition)?;
    }
    for (id, report) in &reports {
        journal(tx, corpus, id, report, now)?;
    }
    tx.erases();
    Ok(reports)
}

fn purge(
    tx: &Tx<'_>,
    corpus: &str,
    src: &Source,
    only: Option<&[String]>,
    forget: bool,
    now: Time,
) -> Result<PurgeReport> {
    let mut episodes = source_episode_ids(tx, corpus, &src.id)?;
    if let Some(only) = only {
        let only: BTreeSet<&String> = only.iter().collect();
        episodes.retain(|id| only.contains(id));
    }
    let gone = doomed(tx, corpus, episodes)?;
    if only.is_some() {
        for id in &gone.episodes {
            tx.run(
                "DELETE FROM knowledge_episodes WHERE corpus = ?1 AND id = ?2",
                (corpus, id),
            )?;
        }
    } else {
        delete_source(tx, corpus, &src.id)?;
    }
    if forget {
        tx.run(
            "DELETE FROM knowledge_vectors WHERE corpus = ?1 AND source_id = ?2",
            (corpus, &src.id),
        )?;
    } else {
        for id in &gone.chunks {
            tx.run(
                "UPDATE knowledge_vectors SET removed_at = ?3 WHERE corpus = ?1 AND point_id = ?2",
                (corpus, id, Micros(now)),
            )?;
        }
    }
    let dead = delete_unsupported_facts(tx, corpus, &gone.facts)?;
    let kept: Vec<String> = gone
        .facts
        .iter()
        .filter(|id| !dead.contains(*id))
        .cloned()
        .collect();
    let report = PurgeReport {
        partition: src.partition.clone(),
        episodes: gone.episodes.len() as i64,
        chunks: gone.chunks.len() as i64,
        facts_deleted: dead.len() as i64,
        facts_kept: kept.len() as i64,
        point_ids: gone.chunks.iter().chain(&dead).cloned().collect(),
        kept_fact_ids: kept,
    };
    splice_dead(tx, corpus, &dead)?;
    tx.run(
        "DELETE FROM knowledge_entity_aliases WHERE corpus = ?1 AND source_id = ?2
           AND NOT EXISTS (SELECT 1 FROM knowledge_episodes WHERE corpus = ?1 AND source_id = ?2)",
        (corpus, &src.id),
    )?;
    sweep_entities(tx, corpus)?;
    drop_open_jobs(tx, corpus, gone.episodes.iter().chain(&gone.chunks))?;
    partition_changed(tx, corpus, &src.partition)?;
    journal(tx, corpus, &src.id, &report, now)?;
    tx.erases();
    Ok(report)
}

#[async_trait]
impl Ledger for SqliteLedger {
    fn backend(&self) -> &'static str {
        BACKEND
    }

    async fn ingest(&self, batch: IngestBatch) -> Result<IngestReport> {
        storable_batch(&batch)?;
        self.db.write(|tx| ingest(tx, &batch)).await
    }

    async fn source(&self, corpus: &str, id: &str) -> Result<Option<Source>> {
        self.db
            .read(|c| {
                Ok(c.one(
                    "SELECT * FROM knowledge_sources WHERE corpus = ?1 AND id = ?2",
                    (corpus, id),
                    source_row,
                )?)
            })
            .await
    }

    async fn episode(&self, corpus: &str, id: &str) -> Result<Option<Episode>> {
        self.db
            .read(|c| {
                Ok(c.one(
                    "SELECT * FROM knowledge_episodes WHERE corpus = ?1 AND id = ?2",
                    (corpus, id),
                    episode_row,
                )?)
            })
            .await
    }

    async fn source_episodes(&self, corpus: &str, source_id: &str) -> Result<Vec<Episode>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT * FROM knowledge_episodes WHERE corpus = ?1 AND source_id = ?2
                     ORDER BY ordinal",
                    (corpus, source_id),
                    episode_row,
                )?)
            })
            .await
    }

    async fn chunks(&self, corpus: &str, ids: &[String]) -> Result<Vec<Chunk>> {
        self.db
            .read(|c| {
                let mut seen = BTreeSet::new();
                let mut out = Vec::with_capacity(ids.len());
                for id in ids.iter().filter(|id| seen.insert(*id)) {
                    out.extend(c.one(
                        "SELECT * FROM knowledge_chunks WHERE corpus = ?1 AND id = ?2",
                        (corpus, id),
                        chunk_row,
                    )?);
                }
                Ok(out)
            })
            .await
    }

    async fn facts(&self, corpus: &str, ids: &[String]) -> Result<Vec<Fact>> {
        self.db.read(|c| load_facts(c, corpus, ids)).await
    }

    async fn evidence(&self, corpus: &str, id: &str) -> Result<Option<Evidence>> {
        self.db
            .read(|c| {
                Ok(c.one(
                    "SELECT * FROM knowledge_evidence WHERE corpus = ?1 AND id = ?2",
                    (corpus, id),
                    evidence_row,
                )?)
            })
            .await
    }

    async fn entity(&self, corpus: &str, id: &str) -> Result<Option<Entity>> {
        self.db.read(|c| load_entity(c, corpus, id, None)).await
    }

    async fn find_entity(
        &self,
        corpus: &str,
        partition: &str,
        normalized: &str,
    ) -> Result<Option<Entity>> {
        let (partition, name) = (list([partition]), list([normalized]));
        self.db
            .read(|c| {
                let found = entity_ids(c, corpus, &partition, &name, None)?;
                match found.first() {
                    Some(id) => load_entity(c, corpus, id, None),
                    None => Ok(None),
                }
            })
            .await
    }

    async fn entities_named(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &str,
        sources: Option<&[String]>,
    ) -> Result<Vec<Entity>> {
        let (partitions, name, sources) = (list(partitions), list([normalized]), sources.map(list));
        self.db
            .read(|c| {
                let mut out = Vec::new();
                for id in entity_ids(c, corpus, &partitions, &name, sources.as_deref())? {
                    out.extend(load_entity(c, corpus, &id, sources.as_deref())?);
                }
                Ok(out)
            })
            .await
    }

    async fn entities_among(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &[String],
        sources: Option<&[String]>,
    ) -> Result<Vec<String>> {
        let (partitions, names, sources) = (list(partitions), list(normalized), sources.map(list));
        self.db
            .read(|c| entity_ids(c, corpus, &partitions, &names, sources.as_deref()))
            .await
    }

    async fn aliases_from(
        &self,
        corpus: &str,
        entity_id: &str,
        sources: &[String],
    ) -> Result<BTreeSet<String>> {
        let sources = list(sources);
        self.db
            .read(|c| {
                let found = c.all(
                    "SELECT DISTINCT alias FROM knowledge_entity_aliases
                     WHERE corpus = ?1 AND entity_id = ?2
                       AND source_id IN (SELECT value FROM json_each(?3))",
                    (corpus, entity_id, sources),
                    first,
                )?;
                Ok(found.into_iter().collect())
            })
            .await
    }

    async fn current_facts(
        &self,
        corpus: &str,
        partition: &str,
        subject: &str,
        predicate: &str,
    ) -> Result<Vec<Fact>> {
        self.db
            .read(|c| {
                let ids: Vec<String> = c.all(
                    "SELECT f.id FROM knowledge_facts f
                     WHERE f.corpus = ?1 AND f.partition_label = ?2 AND f.subject = ?3
                       AND f.predicate = ?4
                       AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                                   WHERE v.corpus = f.corpus AND v.fact_id = f.id
                                     AND v.invalidated_at IS NULL)
                     ORDER BY f.id",
                    (corpus, partition, subject, predicate),
                    first,
                )?;
                load_facts(c, corpus, &ids)
            })
            .await
    }

    async fn facts_about(
        &self,
        corpus: &str,
        partitions: &[String],
        entity_id: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<Fact>> {
        let (partitions, sources) = (list(partitions), sources.map(list));
        self.db
            .read(|c| {
                let ids: Vec<String> = c.all(
                    "SELECT f.id FROM knowledge_facts f
                     WHERE f.corpus = ?1
                       AND f.partition_label IN (SELECT value FROM json_each(?2))
                       AND (f.subject = ?3 OR f.object_entity = ?3)
                       AND (?5 IS NULL OR EXISTS (
                         SELECT 1 FROM knowledge_evidence e
                         WHERE e.corpus = f.corpus AND e.fact_id = f.id
                           AND e.source_id IN (SELECT value FROM json_each(?5))))
                     ORDER BY max(
                       coalesce((SELECT max(v.recorded_at) FROM knowledge_fact_versions v
                                 WHERE v.corpus = f.corpus AND v.fact_id = f.id), 0),
                       coalesce((SELECT max(e.recorded_at) FROM knowledge_evidence e
                                 WHERE e.corpus = f.corpus AND e.fact_id = f.id), 0)
                     ) DESC, f.id
                     LIMIT ?4",
                    (corpus, partitions, entity_id, limit as i64, sources),
                    first,
                )?;
                load_facts(c, corpus, &ids)
            })
            .await
    }

    async fn apply(&self, cs: ChangeSet) -> Result<ApplyOutcome> {
        storable_changes(&cs)?;
        self.db.write(|tx| apply(tx, &cs)).await
    }

    async fn lexical(
        &self,
        corpus: &str,
        partitions: &[String],
        query: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<ScoredId>> {
        let words = word_query(query);
        if words.is_empty() {
            return Ok(vec![]);
        }
        let (partitions, sources) = (list(partitions), sources.map(list));
        self.db
            .read(|c| {
                Ok(c.all(
                    WORD_HITS,
                    (corpus, partitions, words, limit as i64, sources),
                    |r| {
                        Ok(ScoredId {
                            id: r.get(0)?,
                            score: r.get::<_, f64>(1)? as f32,
                        })
                    },
                )?)
            })
            .await
    }

    fn lexical_method(&self) -> String {
        "sqlite-fts5(porter,bm25)".into()
    }

    async fn projection(&self, corpus: &str, point_id: &str) -> Result<Option<Projection>> {
        self.db.read(|c| projection(c, corpus, point_id)).await
    }

    async fn projections(&self, corpus: &str, ids: &[String]) -> Result<Vec<Option<Projection>>> {
        self.db
            .read(|c| ids.iter().map(|id| projection(c, corpus, id)).collect())
            .await
    }

    async fn point_ids(&self, corpus: &str) -> Result<Vec<String>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT id FROM knowledge_chunks WHERE corpus = ?1
                     UNION ALL SELECT id FROM knowledge_facts WHERE corpus = ?1
                     ORDER BY 1",
                    [corpus],
                    first,
                )?)
            })
            .await
    }

    async fn enqueue(&self, corpus: &str, jobs: &[NewJob], now: Time) -> Result<()> {
        self.db.write(|tx| add_jobs(tx, corpus, jobs, now)).await
    }

    async fn claim_jobs(
        &self,
        corpus: &str,
        lane: Lane,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>> {
        self.db
            .write(|tx| {
                let due = tx.all(
                    DUE_JOBS,
                    (lane.as_str(), corpus, Micros(now), limit as i64),
                    first,
                )?;
                lease_jobs(tx, &due, now)
            })
            .await
    }

    async fn claim_source_jobs(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>> {
        self.db
            .write(|tx| {
                let due = tx.all(
                    DUE_SOURCE_JOBS,
                    (corpus, source_id, Micros(now), limit as i64),
                    first,
                )?;
                lease_jobs(tx, &due, now)
            })
            .await
    }

    async fn release_jobs(&self, jobs: &[Job], now: Time) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        self.db
            .write(|tx| {
                for job in jobs {
                    tx.run(
                        "UPDATE knowledge_jobs SET state = 'pending', lease = NULL,
                                attempts = max(attempts - 1, 0), next_attempt_at = ?3
                         WHERE id = ?1 AND lease = ?2 AND state = 'running'",
                        (job.id, job.lease, Micros(now)),
                    )?;
                }
                Ok(())
            })
            .await
    }

    async fn complete_job(&self, job: &Job, _now: Time) -> Result<bool> {
        self.db.write(|tx| finish_job(tx, job)).await
    }

    async fn complete_jobs(&self, jobs: &[Job], _now: Time) -> Result<Vec<bool>> {
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .write(|tx| jobs.iter().map(|job| finish_job(tx, job)).collect())
            .await
    }

    async fn fail_job(
        &self,
        job: &Job,
        error: &str,
        retryable: bool,
        now: Time,
    ) -> Result<JobState> {
        let message: String = error.chars().take(500).filter(|c| *c != '\0').collect();
        self.db
            .write(|tx| {
                let Some(cur) = tx.one(
                    "SELECT * FROM knowledge_jobs WHERE id = ?1",
                    [job.id],
                    job_row,
                )?
                else {
                    return Ok(JobState::Failed);
                };
                if cur.state != JobState::Running || cur.lease != job.lease {
                    return Ok(cur.state);
                }
                let (state, next) = if retryable && cur.attempts < cur.max_attempts {
                    (JobState::RetryScheduled, now + retry_delay(cur.attempts))
                } else {
                    (JobState::Failed, cur.next_attempt_at)
                };
                tx.run(
                    "UPDATE knowledge_jobs
                     SET state = ?2, next_attempt_at = ?3, lease = NULL, last_error = ?4
                     WHERE id = ?1",
                    (job.id, state.as_str(), Micros(next), &message),
                )?;
                if state == JobState::Failed {
                    tx.run(
                        FAIL_DOCUMENTS,
                        (&cur.corpus, &cur.target, Json(DocumentError::indexing())),
                    )?;
                }
                Ok(state)
            })
            .await
    }

    async fn job_counts(&self, corpus: &str, partition: &str, ns: &str) -> Result<JobCounts> {
        self.db
            .read(|c| {
                let rows: Vec<(String, i64)> = c.all(
                    "SELECT j.state, count(*) FROM knowledge_jobs j
                     WHERE j.corpus = ?1 AND CASE j.kind
                       WHEN 'extract' THEN EXISTS (SELECT 1 FROM knowledge_episodes e
                         WHERE e.corpus = j.corpus AND e.id = j.target AND e.partition_label = ?2)
                       WHEN 'project' THEN EXISTS (SELECT 1 FROM knowledge_chunks k
                         WHERE k.corpus = j.corpus AND k.id = j.target AND k.partition_label = ?2)
                         OR EXISTS (SELECT 1 FROM knowledge_facts f
                         WHERE f.corpus = j.corpus AND f.id = j.target AND f.partition_label = ?2)
                       WHEN 'unproject' THEN substr(j.target, 1, length(?3) + 1) = ?3 || char(31)
                       ELSE 0 END
                     GROUP BY j.state",
                    (corpus, partition, ns),
                    pair,
                )?;
                let mut counts = JobCounts::default();
                for (state, n) in rows {
                    counts.add(JobState::parse(&state), n);
                }
                Ok(counts)
            })
            .await
    }

    async fn has_jobs(
        &self,
        corpus: &str,
        partition: &str,
        ns: &str,
        states: &[JobState],
    ) -> Result<bool> {
        let states = list(states.iter().map(|s| s.as_str()));
        self.db
            .read(|c| {
                let found: Vec<bool> = c.all(
                    "SELECT EXISTS (SELECT 1 FROM knowledge_jobs j
                     WHERE j.corpus = ?1 AND j.state IN (SELECT value FROM json_each(?4)) AND CASE j.kind
                       WHEN 'extract' THEN EXISTS (SELECT 1 FROM knowledge_episodes e
                         WHERE e.corpus = j.corpus AND e.id = j.target AND e.partition_label = ?2)
                       WHEN 'project' THEN EXISTS (SELECT 1 FROM knowledge_chunks k
                         WHERE k.corpus = j.corpus AND k.id = j.target AND k.partition_label = ?2)
                         OR EXISTS (SELECT 1 FROM knowledge_facts f
                         WHERE f.corpus = j.corpus AND f.id = j.target AND f.partition_label = ?2)
                       WHEN 'unproject' THEN substr(j.target, 1, length(?3) + 1) = ?3 || char(31)
                       ELSE 0 END)",
                    (corpus, partition, ns, &states),
                    |r| r.get(0),
                )?;
                Ok(found == [true])
            })
            .await
    }

    async fn job_queue(&self, now: Time) -> Result<JobQueue> {
        self.db
            .read(|c| {
                let mut queue = JobQueue::default();
                c.all(JOB_QUEUE, [Micros(now)], |r| {
                    queue.add(
                        Lane::parse(&word(r, "lane")?),
                        JobState::parse(&word(r, "state")?),
                        r.get("n")?,
                        maybe_time(r, "due")?,
                    );
                    Ok(())
                })?;
                Ok(queue)
            })
            .await
    }

    async fn prune_jobs(&self, state: JobState, before: Time, limit: usize) -> Result<usize> {
        let sql = match state {
            JobState::Succeeded => PRUNE_SUCCEEDED,
            JobState::Failed => PRUNE_FAILED,
            _ => return Ok(0),
        };
        self.db
            .write(|tx| Ok(tx.run(sql, (Micros(before), limit as i64))?))
            .await
    }

    async fn drop_orphan_jobs(&self, corpus: &str) -> Result<usize> {
        self.db
            .write(|tx| {
                let dropped = tx.run(
                    "DELETE FROM knowledge_jobs WHERE corpus = ?1 AND kind <> 'unproject'
                       AND NOT EXISTS (SELECT 1 FROM knowledge_episodes e
                                       WHERE e.corpus = ?1 AND e.id = knowledge_jobs.target)
                       AND NOT EXISTS (SELECT 1 FROM knowledge_chunks c
                                       WHERE c.corpus = ?1 AND c.id = knowledge_jobs.target)
                       AND NOT EXISTS (SELECT 1 FROM knowledge_facts f
                                       WHERE f.corpus = ?1 AND f.id = knowledge_jobs.target)",
                    [corpus],
                )?;
                if dropped > 0 {
                    tx.erases();
                }
                Ok(dropped)
            })
            .await
    }

    async fn next_due_corpus(&self, lane: Lane, after: &str, now: Time) -> Result<Option<String>> {
        self.db
            .read(|c| Ok(c.one(NEXT_DUE_CORPUS, (lane.as_str(), after, Micros(now)), first)?))
            .await
    }

    async fn jobs(&self, corpus: &str) -> Result<Vec<Job>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT * FROM knowledge_jobs WHERE corpus = ?1 ORDER BY id",
                    [corpus],
                    job_row,
                )?)
            })
            .await
    }

    async fn partitions(&self, corpus: &str) -> Result<Vec<(String, i64)>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT partition_label, generation FROM knowledge_partitions
                     WHERE corpus = ?1 ORDER BY partition_label",
                    [corpus],
                    pair,
                )?)
            })
            .await
    }

    async fn index_inputs(
        &self,
        corpus: &str,
        partition: &str,
        sources: Option<&[String]>,
    ) -> Result<IndexInputs> {
        let only = sources.map(list);
        self.db
            .read(|c| {
                let generation: Option<i64> = c.one(
                    "SELECT generation FROM knowledge_partitions
                     WHERE corpus = ?1 AND partition_label = ?2",
                    (corpus, partition),
                    first,
                )?;
                let sources = c.all(
                    "SELECT s.id, s.title, s.collection,
                       (SELECT count(*) FROM knowledge_episodes e
                        WHERE e.corpus = s.corpus AND e.source_id = s.id),
                       (SELECT count(DISTINCT v.fact_id) FROM knowledge_evidence v
                        WHERE v.corpus = s.corpus AND v.source_id = s.id),
                       (SELECT min(e.occurred_at) FROM knowledge_episodes e
                        WHERE e.corpus = s.corpus AND e.source_id = s.id),
                       (SELECT max(e.occurred_at) FROM knowledge_episodes e
                        WHERE e.corpus = s.corpus AND e.source_id = s.id)
                     FROM knowledge_sources s WHERE s.corpus = ?1 AND s.partition_label = ?2
                       AND (?3 IS NULL OR s.id IN (SELECT value FROM json_each(?3)))",
                    (corpus, partition, &only),
                    |r| {
                        Ok(SourceStat {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            collection: r.get(2)?,
                            episodes: r.get(3)?,
                            facts: r.get(4)?,
                            first_at: r.get::<_, Option<Micros>>(5)?.map(|t| t.0),
                            last_at: r.get::<_, Option<Micros>>(6)?.map(|t| t.0),
                        })
                    },
                )?;
                let mut entities = c.all(
                    "SELECT en.id, en.name, en.kind,
                       (SELECT json_group_array(DISTINCT a.alias) FROM knowledge_entity_aliases a
                        WHERE a.corpus = en.corpus AND a.entity_id = en.id
                          AND (?3 IS NULL OR a.source_id IN (SELECT value FROM json_each(?3)))),
                       (SELECT count(*) FROM knowledge_facts f
                        WHERE f.corpus = en.corpus AND f.partition_label = en.partition_label
                          AND (f.subject = en.id OR f.object_entity = en.id)
                          AND (?3 IS NULL OR EXISTS (
                            SELECT 1 FROM knowledge_evidence v
                            WHERE v.corpus = f.corpus AND v.fact_id = f.id
                              AND v.source_id IN (SELECT value FROM json_each(?3))))),
                       (SELECT json_group_array(DISTINCT v.source_id)
                        FROM knowledge_facts f
                        CROSS JOIN knowledge_evidence v ON v.corpus = f.corpus AND v.fact_id = f.id
                        WHERE f.corpus = en.corpus AND f.partition_label = en.partition_label
                          AND (f.subject = en.id OR f.object_entity = en.id)
                          AND (?3 IS NULL OR v.source_id IN (SELECT value FROM json_each(?3))))
                     FROM knowledge_entities en WHERE en.corpus = ?1 AND en.partition_label = ?2",
                    (corpus, partition, &only),
                    |r| {
                        Ok(EntityStat {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            kind: r.get(2)?,
                            aliases: sorted(r, 3)?,
                            facts: r.get(4)?,
                            sources: sorted(r, 5)?,
                        })
                    },
                )?;
                entities.retain(|e| only.is_none() || e.facts > 0);
                Ok(IndexInputs {
                    generation: generation.unwrap_or(0),
                    sources,
                    entities,
                })
            })
            .await
    }

    async fn sources_in_collections(
        &self,
        corpus: &str,
        partitions: &[String],
        collections: &[String],
    ) -> Result<Vec<String>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT id FROM knowledge_sources
                     WHERE corpus = ?1
                       AND partition_label IN (SELECT value FROM json_each(?2))
                       AND collection IN (SELECT value FROM json_each(?3))
                     ORDER BY id",
                    (corpus, list(partitions), list(collections)),
                    first,
                )?)
            })
            .await
    }

    async fn graph(&self, corpus: &str, partitions: &[String], limit: usize) -> Result<GraphSlice> {
        let partitions = list(partitions);
        self.db
            .read(|c| {
                let sources = c.all(
                    "SELECT * FROM knowledge_sources
                     WHERE corpus = ?1 AND partition_label IN (SELECT value FROM json_each(?2))
                     ORDER BY id",
                    (corpus, &partitions),
                    source_row,
                )?;
                let mut ids: Vec<String> = c.all(
                    "SELECT f.id FROM knowledge_facts f
                     WHERE f.corpus = ?1
                       AND f.partition_label IN (SELECT value FROM json_each(?2))
                       AND EXISTS (SELECT 1 FROM knowledge_fact_versions v
                                   WHERE v.corpus = f.corpus AND v.fact_id = f.id
                                     AND v.invalidated_at IS NULL)
                     ORDER BY (SELECT max(recorded_at) FROM (
                         SELECT v.recorded_at FROM knowledge_fact_versions v
                         WHERE v.corpus = f.corpus AND v.fact_id = f.id
                         UNION ALL
                         SELECT e.recorded_at FROM knowledge_evidence e
                         WHERE e.corpus = f.corpus AND e.fact_id = f.id)) DESC, f.id
                     LIMIT ?3",
                    (corpus, &partitions, limit as i64 + 1),
                    first,
                )?;
                let truncated = ids.len() > limit;
                ids.truncate(limit);
                let facts = load_facts(c, corpus, &ids)?;
                let named: BTreeSet<&str> = facts
                    .iter()
                    .flat_map(|f| {
                        std::iter::once(f.subject.as_str()).chain(f.object_entity.as_deref())
                    })
                    .collect();
                let mut entities = Vec::with_capacity(named.len());
                for id in named {
                    entities.extend(load_entity(c, corpus, id, None)?);
                }
                Ok(GraphSlice {
                    sources,
                    facts,
                    entities,
                    truncated,
                })
            })
            .await
    }

    async fn partition_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT id FROM knowledge_sources
                     WHERE corpus = ?1 AND (?2 IS NULL OR partition_label = ?2)
                     ORDER BY id LIMIT ?3",
                    (corpus, partition, limit as i64),
                    first,
                )?)
            })
            .await
    }

    async fn cached_index(&self, corpus: &str, partition: &str) -> Result<Option<(i64, String)>> {
        self.db
            .read(|c| {
                Ok(c.one(
                    "SELECT generation, body FROM knowledge_index_cache
                     WHERE corpus = ?1 AND partition_label = ?2",
                    (corpus, partition),
                    pair,
                )?)
            })
            .await
    }

    async fn store_index(
        &self,
        corpus: &str,
        partition: &str,
        generation: i64,
        body: &str,
    ) -> Result<bool> {
        self.db
            .write(|tx| {
                let n = tx.run(
                    "INSERT INTO knowledge_index_cache (corpus, partition_label, generation, body)
                     SELECT ?1, ?2, ?3, ?4 FROM knowledge_partitions
                     WHERE corpus = ?1 AND partition_label = ?2 AND generation = ?3
                     ON CONFLICT (corpus, partition_label)
                     DO UPDATE SET generation = excluded.generation, body = excluded.body",
                    (corpus, partition, generation, body),
                )?;
                Ok(n == 1)
            })
            .await
    }

    async fn stored_vectors(
        &self,
        corpus: &str,
        keys: &[(String, String)],
    ) -> Result<Vec<Option<Vec<f32>>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .read(|c| {
                keys.iter()
                    .map(|(id, digest)| {
                        let found = c.one(
                            "SELECT vector FROM knowledge_vectors
                             WHERE corpus = ?1 AND point_id = ?2 AND digest = ?3",
                            (corpus, id, digest),
                            first::<Floats>,
                        )?;
                        Ok(found.map(|v| v.0))
                    })
                    .collect()
            })
            .await
    }

    async fn store_vectors(&self, corpus: &str, vectors: &[StoredVector], now: Time) -> Result<()> {
        if vectors.is_empty() {
            return Ok(());
        }
        let rows: Vec<Floats> = vectors.iter().map(|v| Floats(v.vector.clone())).collect();
        self.db
            .write(|tx| {
                for (v, vector) in vectors.iter().zip(&rows) {
                    tx.run(
                        "INSERT INTO knowledge_vectors
                           (corpus, point_id, source_id, digest, vector, stored_at)
                         SELECT corpus, id, source_id, ?3, ?4, ?5 FROM knowledge_chunks
                         WHERE corpus = ?1 AND id = ?2
                         ON CONFLICT (corpus, point_id) DO UPDATE
                         SET source_id = excluded.source_id, digest = excluded.digest,
                             vector = excluded.vector, stored_at = excluded.stored_at,
                             removed_at = NULL",
                        (corpus, &v.point_id, &v.digest, vector, Micros(now)),
                    )?;
                }
                Ok(())
            })
            .await
    }

    async fn sweep_vectors(&self, removed_before: Time) -> Result<usize> {
        self.db
            .write(|tx| {
                let swept = tx.run(
                    "DELETE FROM knowledge_vectors WHERE removed_at < ?1",
                    [Micros(removed_before)],
                )?;
                if swept > 0 {
                    tx.erases();
                }
                Ok(swept)
            })
            .await
    }

    async fn purge_source(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
    ) -> Result<Option<PurgeReport>> {
        self.db
            .write(|tx| {
                let Some(src) = tx.one(
                    "SELECT * FROM knowledge_sources WHERE corpus = ?1 AND id = ?2",
                    (corpus, source_id),
                    source_row,
                )?
                else {
                    return Ok(None);
                };
                let report = purge(tx, corpus, &src, None, true, now)?;
                unrecord(tx, corpus, Some(&src.partition), &[source_id.to_owned()])?;
                Ok(Some(report))
            })
            .await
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
        self.db
            .write(|tx| {
                let mut found: BTreeMap<String, String> = BTreeMap::new();
                for id in &requested {
                    found.extend(tx.one(
                        "SELECT id, partition_label FROM knowledge_sources
                         WHERE corpus = ?1 AND id = ?2 AND (?3 IS NULL OR partition_label = ?3)",
                        (corpus, id, partition),
                        pair::<String, String>,
                    )?);
                }
                let order: Vec<String> = requested
                    .iter()
                    .filter(|id| found.contains_key(*id))
                    .cloned()
                    .collect();
                let reports = if order.is_empty() {
                    vec![]
                } else {
                    purge_sources(tx, corpus, &order, &found, now)?
                };
                unrecord(tx, corpus, partition, &requested)?;
                Ok(reports)
            })
            .await
    }

    async fn open_operation(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        create: bool,
        now: Time,
    ) -> Result<Option<bool>> {
        self.db
            .write(|tx| {
                if create {
                    tx.run(
                        "INSERT INTO knowledge_operations (corpus, id, partition_label, updated_at)
                         VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                        (corpus, id, partition, Micros(now)),
                    )?;
                }
                Ok(tx.one(
                    "UPDATE knowledge_operations SET updated_at = ?4
                     WHERE corpus = ?1 AND id = ?2 AND partition_label = ?3 RETURNING closed",
                    (corpus, id, partition, Micros(now)),
                    first,
                )?)
            })
            .await
    }

    async fn recorded_documents(
        &self,
        corpus: &str,
        operation: &str,
        source_ids: &[String],
    ) -> Result<Vec<Recorded>> {
        self.db
            .read(|c| {
                let mut out = Vec::new();
                for id in source_ids.iter().collect::<BTreeSet<_>>() {
                    out.extend(recorded(c, corpus, operation, id)?);
                }
                Ok(out)
            })
            .await
    }

    async fn record_document(
        &self,
        corpus: &str,
        operation: &OperationRef,
        result: &DocumentResult,
    ) -> Result<()> {
        storable([result.source_id.as_str()])?;
        self.db
            .write(|tx| {
                hold_operation(tx, corpus, operation)?;
                record(tx, corpus, operation, result)
            })
            .await
    }

    async fn close_operation(&self, corpus: &str, id: &str, now: Time) -> Result<()> {
        self.db
            .write(|tx| {
                let closed = tx.run(
                    "UPDATE knowledge_operations SET closed = 1, updated_at = ?3
                     WHERE corpus = ?1 AND id = ?2",
                    (corpus, id, Micros(now)),
                )?;
                if closed == 0 {
                    return Err(KnowledgeError::NotFound);
                }
                Ok(())
            })
            .await
    }

    async fn operation_page(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        page: PageRequest,
    ) -> Result<Option<OperationPage>> {
        self.db
            .write(|tx| {
                let Some(closed) = tx.one(
                    "SELECT closed FROM knowledge_operations
                     WHERE corpus = ?1 AND id = ?2 AND partition_label = ?3",
                    (corpus, id, partition),
                    first,
                )?
                else {
                    return Ok(None);
                };
                tx.run(SETTLE_DOCUMENTS, (corpus, id))?;
                let mut counts = OperationCounts::default();
                let states: Vec<(String, i64)> = tx.all(
                    "SELECT state, count(*) FROM knowledge_operation_documents
                     WHERE corpus = ?1 AND operation_id = ?2 GROUP BY state",
                    (corpus, id),
                    pair,
                )?;
                for (state, n) in states {
                    if let Some(state) = DocumentState::parse(&state) {
                        counts.add(state, n);
                    }
                }
                let rows = tx.all(
                    "SELECT id, source_id, state, error FROM knowledge_operation_documents
                     WHERE corpus = ?1 AND operation_id = ?2 AND id > ?3
                       AND (?4 IS NULL OR state = ?4)
                     ORDER BY id LIMIT ?5",
                    (
                        corpus,
                        id,
                        page.after,
                        page.state.map(DocumentState::as_str),
                        page.limit as i64 + 1,
                    ),
                    |r| Ok((r.get("id")?, document_row(r)?)),
                )?;
                Ok(Some(OperationPage::new(closed, counts, rows, page.limit)))
            })
            .await
    }

    async fn drop_operations(&self, corpus: &str, partition: Option<&str>) -> Result<()> {
        self.db
            .write(|tx| {
                let dropped = tx.run(
                    "DELETE FROM knowledge_operations
                     WHERE corpus = ?1 AND (?2 IS NULL OR partition_label = ?2)",
                    (corpus, partition),
                )?;
                if dropped > 0 {
                    tx.erases();
                }
                Ok(())
            })
            .await
    }

    async fn prune_operations(&self, before: Time, limit: usize) -> Result<usize> {
        self.db
            .write(|tx| {
                Ok(tx.run(
                    "DELETE FROM knowledge_operations WHERE rowid IN (
                       SELECT rowid FROM knowledge_operations WHERE updated_at < ?1
                       ORDER BY updated_at LIMIT ?2)",
                    (Micros(before), limit as i64),
                )?)
            })
            .await
    }

    async fn summary(&self, corpus: &str, source_id: &str) -> Result<Option<StoredSummary>> {
        self.db
            .read(|c| {
                Ok(c.one(
                    "SELECT body, model, prompt_version, content_digest, created_at
                     FROM knowledge_summaries WHERE corpus = ?1 AND source_id = ?2",
                    (corpus, source_id),
                    |r| {
                        Ok(StoredSummary {
                            text: r.get(0)?,
                            model: r.get(1)?,
                            prompt_version: r.get(2)?,
                            digest: r.get(3)?,
                            created_at: time(r, "created_at")?,
                        })
                    },
                )?)
            })
            .await
    }

    async fn source_digest(&self, corpus: &str, source_id: &str) -> Result<String> {
        self.db
            .read(|c| Ok(turns_digest(&turns(c, corpus, source_id)?)))
            .await
    }

    async fn save_summary(
        &self,
        corpus: &str,
        source_id: &str,
        summary: &StoredSummary,
    ) -> Result<SummarySaved> {
        storable([summary.text.as_str(), &summary.model])?;
        self.db
            .write(|tx| {
                let source = tx.one(
                    "SELECT 1 FROM knowledge_sources WHERE corpus = ?1 AND id = ?2",
                    (corpus, source_id),
                    |_| Ok(()),
                )?;
                if source.is_none() {
                    return Ok(SummarySaved::SourceMissing);
                }
                if turns_digest(&turns(tx, corpus, source_id)?) != summary.digest {
                    return Ok(SummarySaved::Changed);
                }
                tx.run(
                    "INSERT INTO knowledge_summaries
                     (corpus, source_id, body, model, prompt_version, content_digest, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (corpus, source_id) DO UPDATE SET
                       body = excluded.body, model = excluded.model,
                       prompt_version = excluded.prompt_version,
                       content_digest = excluded.content_digest,
                       created_at = excluded.created_at",
                    (
                        corpus,
                        source_id,
                        &summary.text,
                        &summary.model,
                        &summary.prompt_version,
                        &summary.digest,
                        Micros(summary.created_at),
                    ),
                )?;
                Ok(SummarySaved::Saved)
            })
            .await
    }

    async fn claim_summary(
        &self,
        now: Time,
        lease: chrono::Duration,
    ) -> Result<Option<SummaryClaim>> {
        self.db
            .write(|tx| {
                Ok(tx.one(
                    "UPDATE knowledge_summary_queue SET due_at = ?2 WHERE rowid = (
                       SELECT rowid FROM knowledge_summary_queue
                       WHERE due_at <= ?1 ORDER BY due_at LIMIT 1)
                     RETURNING corpus, source_id, due_at, attempts",
                    (Micros(now), Micros(now + lease)),
                    |r| {
                        Ok(SummaryClaim {
                            corpus: r.get("corpus")?,
                            source_id: r.get("source_id")?,
                            due_at: time(r, "due_at")?,
                            attempts: r.get("attempts")?,
                        })
                    },
                )?)
            })
            .await
    }

    async fn postpone_summary(
        &self,
        claim: &SummaryClaim,
        until: Time,
        attempts: i32,
    ) -> Result<()> {
        self.db
            .write(|tx| {
                tx.run(
                    "UPDATE knowledge_summary_queue SET due_at = ?4, attempts = ?5
                     WHERE corpus = ?1 AND source_id = ?2 AND due_at = ?3",
                    (
                        &claim.corpus,
                        &claim.source_id,
                        Micros(claim.due_at),
                        Micros(until),
                        attempts,
                    ),
                )?;
                Ok(())
            })
            .await
    }

    async fn finish_summary(&self, claim: &SummaryClaim) -> Result<()> {
        self.db
            .write(|tx| {
                tx.run(
                    "DELETE FROM knowledge_summary_queue
                     WHERE corpus = ?1 AND source_id = ?2 AND due_at = ?3",
                    params![claim.corpus, claim.source_id, Micros(claim.due_at)],
                )?;
                Ok(())
            })
            .await
    }

    async fn erasure_journal(&self) -> Result<Vec<ErasureEntry>> {
        self.db
            .read(|c| {
                Ok(c.all(
                    "SELECT * FROM knowledge_erasure_journal ORDER BY seq",
                    [],
                    |r| {
                        Ok(ErasureEntry {
                            seq: r.get("seq")?,
                            corpus_digest: r.get("corpus_digest")?,
                            target_kind: r.get("target_kind")?,
                            target_digest: r.get("target_digest")?,
                            erased_at: time(r, "erased_at")?,
                            episodes: r.get("episodes")?,
                            chunks: r.get("chunks")?,
                            facts: r.get("facts")?,
                        })
                    },
                )?)
            })
            .await
    }

    async fn delete_corpus(&self, corpus: &str) -> Result<Vec<String>> {
        self.db
            .write(|tx| {
                let partitions = tx.all(
                    "DELETE FROM knowledge_partitions WHERE corpus = ?1 RETURNING partition_label",
                    [corpus],
                    first,
                )?;
                for table in [
                    "knowledge_operations",
                    "knowledge_facts",
                    "knowledge_entities",
                    "knowledge_sources",
                    "knowledge_jobs",
                    "knowledge_index_cache",
                    "knowledge_vectors",
                ] {
                    tx.run(&format!("DELETE FROM {table} WHERE corpus = ?1"), [corpus])?;
                }
                tx.erases();
                Ok(partitions)
            })
            .await
    }
}
