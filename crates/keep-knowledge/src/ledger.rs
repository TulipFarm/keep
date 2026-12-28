use std::collections::BTreeSet;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::model::{
    Chunk, Entity, Episode, ErasureEntry, Evidence, Fact, FactVersion, Job, JobCounts, JobQueue,
    JobState, Lane, NewJob, Source, Time,
};
use crate::operation::{DocumentResult, OperationPage, OperationRef, PageRequest, Recorded};
use crate::summary::{StoredSummary, SummaryClaim, SummarySaved, content_digest};

#[derive(Debug, thiserror::Error)]
pub enum KnowledgeError {
    #[error("not found")]
    NotFound,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("this operation is closed; start a new one for more documents")]
    OperationClosed,
    #[error("evidence allowance exhausted")]
    BudgetExhausted,
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("vector index error: {0}")]
    Vector(#[from] keep_store::StoreError),
    #[error("provider error: {0}")]
    Provider(#[from] keep_providers::ProviderError),
}

pub type Result<T, E = KnowledgeError> = std::result::Result<T, E>;

#[derive(Clone, Debug)]
pub struct IngestBatch {
    pub source: Source,
    pub episodes: Vec<Episode>,
    pub chunks: Vec<Chunk>,
    pub now: Time,
    pub replace: bool,
    pub lane: Lane,
    pub operation: Option<OperationRef>,
    pub summary_due: Option<Time>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestReport {
    pub source_created: bool,
    pub episodes_added: usize,
    pub episodes_unchanged: usize,
    pub chunks_added: usize,
    pub jobs_enqueued: usize,
    #[serde(default)]
    pub replaced: bool,
    #[serde(default)]
    pub episodes_removed: usize,
    #[serde(skip)]
    pub purged: Option<PurgeReport>,
    #[serde(skip)]
    pub document: Option<DocumentResult>,
}

impl IngestReport {
    pub(crate) fn changed_episodes(&self) -> bool {
        self.episodes_added > 0 || self.episodes_removed > 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityWrite {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasWrite {
    pub entity_id: String,
    pub alias: String,
    pub source_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VersionWrite {
    pub fact_id: String,
    pub expected_current: i32,
    pub version: FactVersion,
}

#[derive(Clone, Debug)]
pub struct ChangeSet {
    pub corpus: String,
    pub partition: String,
    pub episode_id: String,
    pub episodes: Vec<(String, String)>,
    pub now: Time,
    pub entities: Vec<EntityWrite>,
    pub aliases: Vec<AliasWrite>,
    pub new_facts: Vec<Fact>,
    pub evidence: Vec<Evidence>,
    pub versions: Vec<VersionWrite>,
    pub jobs: Vec<NewJob>,
}

impl ChangeSet {
    pub fn queued_in(mut self, lane: Lane) -> Self {
        for job in &mut self.jobs {
            job.lane = lane;
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
            && self.aliases.is_empty()
            && self.new_facts.is_empty()
            && self.evidence.is_empty()
            && self.versions.is_empty()
    }

    pub fn relied_on_facts(&self) -> BTreeSet<&str> {
        let mut ids: BTreeSet<&str> = self.evidence.iter().map(|e| e.fact_id.as_str()).collect();
        for v in &self.versions {
            ids.insert(&v.fact_id);
            ids.extend(v.version.cause.as_deref());
        }
        for f in &self.new_facts {
            ids.extend(f.versions.iter().filter_map(|v| v.cause.as_deref()));
        }
        for f in &self.new_facts {
            ids.remove(f.id.as_str());
        }
        ids
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    EpisodeGone,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceStat {
    pub id: String,
    pub title: String,
    pub collection: String,
    pub episodes: i64,
    pub facts: i64,
    pub first_at: Option<Time>,
    pub last_at: Option<Time>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntityStat {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub aliases: Vec<String>,
    pub facts: i64,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IndexInputs {
    pub generation: i64,
    pub sources: Vec<SourceStat>,
    pub entities: Vec<EntityStat>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GraphSlice {
    pub sources: Vec<Source>,
    pub facts: Vec<Fact>,
    pub entities: Vec<Entity>,
    pub truncated: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub partition: String,
    pub episodes: i64,
    pub chunks: i64,
    pub facts_deleted: i64,
    pub facts_kept: i64,
    pub point_ids: Vec<String>,
    pub kept_fact_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredVector {
    pub point_id: String,
    pub digest: String,
    pub vector: Vec<f32>,
}

pub const VECTOR_GRACE_SECONDS: i64 = 3600;

#[derive(Clone, Debug, PartialEq)]
pub struct Projection {
    pub partition: String,
    pub text: String,
    pub sources: Vec<String>,
}

#[async_trait]
pub trait Ledger: Send + Sync {
    fn backend(&self) -> &'static str;

    async fn ingest(&self, batch: IngestBatch) -> Result<IngestReport>;

    async fn source(&self, corpus: &str, id: &str) -> Result<Option<Source>>;
    async fn episode(&self, corpus: &str, id: &str) -> Result<Option<Episode>>;
    async fn source_episodes(&self, corpus: &str, source_id: &str) -> Result<Vec<Episode>>;
    async fn chunks(&self, corpus: &str, ids: &[String]) -> Result<Vec<Chunk>>;
    async fn facts(&self, corpus: &str, ids: &[String]) -> Result<Vec<Fact>>;
    async fn evidence(&self, corpus: &str, id: &str) -> Result<Option<Evidence>>;
    async fn entity(&self, corpus: &str, id: &str) -> Result<Option<Entity>>;

    async fn find_entity(
        &self,
        corpus: &str,
        partition: &str,
        normalized: &str,
    ) -> Result<Option<Entity>>;
    async fn entities_named(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &str,
        sources: Option<&[String]>,
    ) -> Result<Vec<Entity>>;
    async fn entities_among(
        &self,
        corpus: &str,
        partitions: &[String],
        normalized: &[String],
        sources: Option<&[String]>,
    ) -> Result<Vec<String>> {
        let mut ids = BTreeSet::new();
        for name in normalized {
            let named = self
                .entities_named(corpus, partitions, name, sources)
                .await?;
            ids.extend(named.into_iter().map(|e| e.id));
        }
        Ok(ids.into_iter().collect())
    }
    async fn aliases_from(
        &self,
        corpus: &str,
        entity_id: &str,
        sources: &[String],
    ) -> Result<BTreeSet<String>>;
    async fn current_facts(
        &self,
        corpus: &str,
        partition: &str,
        subject: &str,
        predicate: &str,
    ) -> Result<Vec<Fact>>;
    async fn facts_about(
        &self,
        corpus: &str,
        partitions: &[String],
        entity_id: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<Fact>>;

    async fn apply(&self, change: ChangeSet) -> Result<ApplyOutcome>;

    async fn lexical(
        &self,
        corpus: &str,
        partitions: &[String],
        query: &str,
        limit: usize,
        sources: Option<&[String]>,
    ) -> Result<Vec<keep_store::ScoredId>>;
    fn lexical_method(&self) -> String;

    async fn projection(&self, corpus: &str, point_id: &str) -> Result<Option<Projection>>;
    async fn projections(&self, corpus: &str, ids: &[String]) -> Result<Vec<Option<Projection>>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.projection(corpus, id).await?);
        }
        Ok(out)
    }
    async fn point_ids(&self, corpus: &str) -> Result<Vec<String>>;

    async fn enqueue(&self, corpus: &str, jobs: &[NewJob], now: Time) -> Result<()>;
    async fn claim_jobs(
        &self,
        corpus: &str,
        lane: Lane,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>>;
    async fn claim_source_jobs(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
        limit: usize,
    ) -> Result<Vec<Job>>;
    async fn release_jobs(&self, jobs: &[Job], now: Time) -> Result<()>;
    async fn complete_job(&self, job: &Job, now: Time) -> Result<bool>;
    async fn complete_jobs(&self, jobs: &[Job], now: Time) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(jobs.len());
        for job in jobs {
            out.push(self.complete_job(job, now).await?);
        }
        Ok(out)
    }
    async fn fail_job(
        &self,
        job: &Job,
        error: &str,
        retryable: bool,
        now: Time,
    ) -> Result<JobState>;
    async fn jobs(&self, corpus: &str) -> Result<Vec<Job>>;
    async fn job_counts(
        &self,
        corpus: &str,
        partition: &str,
        ns: &str,
        succeeded: bool,
    ) -> Result<JobCounts>;
    async fn has_pending_jobs(&self, corpus: &str, partition: &str, ns: &str) -> Result<bool>;
    async fn job_queue(&self, now: Time) -> Result<JobQueue>;
    async fn prune_jobs(&self, state: JobState, before: Time, limit: usize) -> Result<usize>;
    async fn drop_orphan_jobs(&self, corpus: &str) -> Result<usize>;
    async fn next_due_corpus(&self, lane: Lane, after: &str, now: Time) -> Result<Option<String>>;
    async fn probe(&self, now: Time) -> Result<()> {
        self.next_due_corpus(Lane::Interactive, "", now)
            .await
            .map(|_| ())
    }

    async fn partitions(&self, corpus: &str) -> Result<Vec<(String, i64)>>;
    async fn index_inputs(
        &self,
        corpus: &str,
        partition: &str,
        sources: Option<&[String]>,
    ) -> Result<IndexInputs>;
    async fn sources_in_collections(
        &self,
        corpus: &str,
        partitions: &[String],
        collections: &[String],
    ) -> Result<Vec<String>>;
    async fn graph(&self, corpus: &str, partitions: &[String], limit: usize) -> Result<GraphSlice>;
    async fn partition_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>>;
    async fn cached_index(&self, corpus: &str, partition: &str) -> Result<Option<(i64, String)>>;
    async fn store_index(
        &self,
        corpus: &str,
        partition: &str,
        generation: i64,
        body: &str,
    ) -> Result<bool>;

    async fn stored_vectors(
        &self,
        corpus: &str,
        keys: &[(String, String)],
    ) -> Result<Vec<Option<Vec<f32>>>>;
    async fn store_vectors(&self, corpus: &str, vectors: &[StoredVector], now: Time) -> Result<()>;
    async fn sweep_vectors(&self, removed_before: Time) -> Result<usize>;

    async fn purge_source(
        &self,
        corpus: &str,
        source_id: &str,
        now: Time,
    ) -> Result<Option<PurgeReport>>;
    async fn purge_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        source_ids: &[String],
        now: Time,
    ) -> Result<Vec<(String, PurgeReport)>>;

    async fn open_operation(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        create: bool,
        now: Time,
    ) -> Result<Option<bool>>;
    async fn recorded_documents(
        &self,
        corpus: &str,
        operation: &str,
        source_ids: &[String],
    ) -> Result<Vec<Recorded>>;
    async fn record_document(
        &self,
        corpus: &str,
        operation: &OperationRef,
        result: &DocumentResult,
    ) -> Result<()>;
    async fn close_operation(&self, corpus: &str, id: &str, now: Time) -> Result<()>;
    async fn operation_page(
        &self,
        corpus: &str,
        partition: &str,
        id: &str,
        page: PageRequest,
    ) -> Result<Option<OperationPage>>;
    async fn drop_operations(&self, corpus: &str, partition: Option<&str>) -> Result<()>;
    async fn prune_operations(&self, before: Time, limit: usize) -> Result<usize>;

    async fn summary(&self, corpus: &str, source_id: &str) -> Result<Option<StoredSummary>>;
    async fn source_digest(&self, corpus: &str, source_id: &str) -> Result<String> {
        Ok(content_digest(
            &self.source_episodes(corpus, source_id).await?,
        ))
    }
    async fn save_summary(
        &self,
        corpus: &str,
        source_id: &str,
        summary: &StoredSummary,
    ) -> Result<SummarySaved>;
    async fn claim_summary(
        &self,
        now: Time,
        lease: chrono::Duration,
    ) -> Result<Option<SummaryClaim>>;
    async fn postpone_summary(
        &self,
        claim: &SummaryClaim,
        until: Time,
        attempts: i32,
    ) -> Result<()>;
    async fn finish_summary(&self, claim: &SummaryClaim) -> Result<()>;

    async fn erasure_journal(&self) -> Result<Vec<ErasureEntry>>;
    async fn delete_corpus(&self, corpus: &str) -> Result<Vec<String>>;
}

pub fn normalize_name(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub const MAX_JOB_ATTEMPTS: i32 = 3;

pub fn retry_delay(attempts: i32) -> chrono::Duration {
    chrono::Duration::seconds(1i64 << attempts.clamp(1, 10))
}

pub(crate) fn same_source(a: &Source, b: &Source) -> bool {
    a.partition == b.partition
        && a.collection == b.collection
        && a.title == b.title
        && a.kind == b.kind
        && a.metadata == b.metadata
}

#[derive(Debug, Default)]
pub(crate) struct Revision {
    pub full: bool,
    pub removed: BTreeSet<String>,
    pub metadata: bool,
}

pub(crate) fn revision_plan(
    existing: &Source,
    batch: &IngestBatch,
    held: BTreeSet<(String, String)>,
) -> Result<Revision> {
    let src = &batch.source;
    let same_meta = same_source(existing, src);
    if !batch.replace {
        if !same_meta {
            return Err(KnowledgeError::Conflict(
                "source already exists with different metadata".into(),
            ));
        }
        return Ok(Revision::default());
    }
    if existing.partition != src.partition || existing.kind != src.kind {
        return Ok(Revision {
            full: true,
            ..Revision::default()
        });
    }
    let wanted = episode_set(&batch.episodes);
    Ok(Revision {
        full: false,
        removed: held
            .into_iter()
            .filter(|p| !wanted.contains(p))
            .map(|(id, _)| id)
            .collect(),
        metadata: !same_meta,
    })
}

pub(crate) fn episode_set(episodes: &[Episode]) -> std::collections::BTreeSet<(String, String)> {
    episodes
        .iter()
        .map(|e| (e.id.clone(), e.content_hash.clone()))
        .collect()
}
