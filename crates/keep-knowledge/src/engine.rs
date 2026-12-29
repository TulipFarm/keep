use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use keep_providers::lane::Turns;
use keep_providers::{ApproxTokenizer, Embedder, HashEmbedder, Reranker, Tokenizer, timing};
use keep_store::{Bm25Index, Bm25Params, LexicalIndex, ScoredId, VectorIndex, VectorPoint};
use serde::{Deserialize, Serialize};

use crate::budget::EvidenceAllowance;
use crate::chunking::{DEFAULT_CHUNK_CHARS, chunk_text};
use crate::extract::{
    ALIAS, CheckedClaim, Claim, FactExtractor, RuleExtractor, is_single_valued, validate,
};
use crate::fusion::{DEFAULT_RRF_K, rrf};
use crate::index::{IndexRequest, IndexView, normalize, render};
use crate::ledger::{
    AliasWrite, ApplyOutcome, ChangeSet, EntityWrite, IndexInputs, IngestBatch, IngestReport,
    KnowledgeError, Ledger, Projection, PurgeReport, Result, StoredVector, VECTOR_GRACE_SECONDS,
    VersionWrite, normalize_name,
};
use crate::model::{
    Access, Chunk, Entity, Episode, Evidence, Fact, FactStatus, FactVersion, ItemRef, Job,
    JobCounts, JobKind, JobQueue, JobState, Lane, NewJob, Source, SourceKind, Time, TimeBasis,
    digest_hex, digest_id,
};
use crate::operation::OperationRef;
use crate::resolve::{Incoming, Rival, plan};
use crate::session_extract::{SessionExtractor, claims_for, episode_sessions_with_context};
use crate::snapshot::{Snapshot, Snapshots};
use crate::temporal::{AsOf, FactAsOf, ValidMatch, chunk_visible, fact_as_of};

pub mod context;

type JobOutcome = std::result::Result<(), (String, bool)>;

pub trait Clock: Send + Sync {
    fn now(&self) -> Time;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Time {
        Utc::now()
    }
}

pub struct ManualClock(Mutex<Time>);

impl ManualClock {
    pub fn new(t: Time) -> Self {
        Self(Mutex::new(t))
    }
    pub fn set(&self, t: Time) {
        *self.0.lock().expect("clock lock") = t;
    }
    pub fn advance(&self, d: chrono::Duration) {
        *self.0.lock().expect("clock lock") += d;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Time {
        *self.0.lock().expect("clock lock")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeConfig {
    pub collection: String,
    pub chunk_chars: usize,
    pub rrf_k: f32,

    pub candidate_pool: usize,
    pub max_traverse_nodes: usize,

    #[serde(default, skip_serializing_if = "LexicalMode::is_ledger")]
    pub lexical: LexicalMode,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temporal_boost: bool,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub graph_expand: bool,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub semantic_entity_resolution: bool,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub query_decompose: bool,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verbatim_first: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LexicalMode {
    #[default]
    Ledger,

    Bm25(Bm25Params),
}

impl LexicalMode {
    pub fn is_ledger(&self) -> bool {
        matches!(self, LexicalMode::Ledger)
    }
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            collection: "knowledge".into(),
            chunk_chars: DEFAULT_CHUNK_CHARS,
            rrf_k: DEFAULT_RRF_K,
            candidate_pool: 50,
            max_traverse_nodes: 100,
            lexical: LexicalMode::Ledger,
            temporal_boost: false,
            graph_expand: false,
            semantic_entity_resolution: false,
            query_decompose: false,
            verbatim_first: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceInput {
    pub id: String,

    pub partition: String,
    pub collection: String,
    pub title: String,
    pub kind: SourceKind,

    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

pub use keep_core::metadata::{
    MAX_METADATA_KEY_BYTES, MAX_METADATA_KEYS, MAX_METADATA_VALUE_BYTES,
};

pub fn validate_metadata(m: &BTreeMap<String, String>) -> Result<()> {
    keep_core::metadata::check_metadata("metadata", m).map_err(KnowledgeError::Invalid)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpisodeInput {
    pub id: String,
    pub speaker: String,
    pub occurred_at: Option<Time>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Citation {
    pub reference: String,
    pub source_id: String,
    pub source_title: String,
    pub episode_id: String,
    pub speaker: String,
    pub occurred_at: Option<Time>,
    pub char_start: i32,
    pub char_end: i32,
    pub quote: String,

    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FactSummary {
    pub status: FactStatus,
    pub valid_from: Option<Time>,
    pub valid_to: Option<Time>,
    pub valid_from_basis: TimeBasis,
    pub valid_match: Option<ValidMatch>,
    pub version: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub item: ItemRef,
    pub rank: usize,
    pub score: f32,
    pub text: String,
    pub tokens: usize,
    pub source_id: String,
    pub occurred_at: Option<Time>,
    pub fact: Option<FactSummary>,
    pub citation: Citation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub corpus: String,
    pub access: Access,
    pub query: String,
    pub as_of: AsOf,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub used_tokens: usize,

    pub omitted: usize,

    pub degraded: Vec<String>,
    pub method: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Fetched {
    Chunk {
        chunk: Chunk,
        citation: Citation,
    },
    Fact {
        fact: Fact,
        summary: FactSummary,
        citations: Vec<Citation>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FetchResult {
    pub item: Fetched,
    pub text: String,
    pub tokens: usize,

    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub fact_id: String,
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub object_entity: Option<String>,
    pub summary: FactSummary,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Neighbourhood {
    pub nodes: Vec<Entity>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRun {
    pub succeeded: usize,
    pub retried: usize,
    pub failed: usize,

    #[serde(default)]
    pub deferred: usize,

    #[serde(default)]
    pub pruned: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobRetention {
    pub succeeded: Option<chrono::Duration>,
    pub failed: Option<chrono::Duration>,
    pub operations: Option<chrono::Duration>,
}

impl Default for JobRetention {
    fn default() -> Self {
        Self {
            succeeded: Some(chrono::Duration::days(7)),
            failed: Some(chrono::Duration::days(30)),
            operations: Some(chrono::Duration::days(30)),
        }
    }
}

pub const PRUNE_JOB_BATCH: usize = 1000;

pub const PRUNE_OPERATION_BATCH: usize = 10;

pub const PRUNE_JOB_ROUNDS: usize = 20;

pub const SOURCE_JOB_BATCH: usize = 16;

pub const BACKGROUND_JOB_BATCH: usize = 16;

pub const BULK_JOB_BATCH: usize = 8;

pub const PROJECT_GROUP: usize = 8;

pub const FORGET_SOURCE_BATCH: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetReport {
    pub episodes: i64,
    pub chunks: i64,
    pub facts_deleted: i64,
    pub facts_kept: i64,
    pub vectors_deleted: usize,

    pub vectors_deferred: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionReport {
    pub sources: usize,
    pub episodes: i64,
    pub chunks: i64,
    pub facts_deleted: i64,
    pub vectors_deleted: usize,

    pub vectors_deferred: usize,
}

pub struct Knowledge {
    ledger: Arc<dyn Ledger>,
    vectors: Option<(Arc<dyn VectorIndex>, String)>,
    embedder: Arc<dyn Embedder>,
    extractor: Arc<dyn FactExtractor>,

    session_extractor: Option<Arc<SessionExtractor>>,

    extract_concurrency: usize,
    tokenizer: Arc<dyn Tokenizer>,
    clock: Arc<dyn Clock>,
    config: KnowledgeConfig,
    collection_ready: tokio::sync::OnceCell<()>,

    reranker: Option<(Arc<dyn Reranker>, usize)>,
    snapshots: Arc<Snapshots>,
    entity_vectors: EntityVectorCache,

    job_pause: Duration,
    job_retention: JobRetention,
    summary_quiet: Option<chrono::Duration>,
    relevance_cutoff: Option<f32>,
    worker: Arc<tokio::sync::Mutex<Worker>>,
}

#[derive(Default)]
struct Worker {
    turns: Turns,
    last: [String; 2],
}

type EntityVectorCache = Arc<Mutex<HashMap<(String, String, String), Vec<f32>>>>;

#[derive(Clone, Debug, PartialEq)]
pub struct ExternalClaim {
    pub claim: Claim,

    pub text: Option<String>,

    pub single_valued: bool,

    pub episodes: Vec<String>,
}

struct Span {
    episode_id: String,

    content_hash: String,
    source_id: String,
    start: i32,
    end: i32,
    quote: String,
}

struct Planned<'a> {
    claim: &'a Claim,
    spans: Vec<Span>,
    single_valued: bool,
    text: Option<String>,
    extractor: &'a str,
}

pub fn namespace(corpus: &str, partition: &str) -> String {
    digest_hex(&["ns", corpus, partition])[..32].to_string()
}

type Label = (String, BTreeMap<String, String>);

struct Ranked {
    snap: Arc<Snapshot>,
    order: Vec<(u32, f32)>,
    similarity: Option<f32>,
    rerank: Option<f32>,
    degraded: Vec<String>,
}

fn best_score(scores: impl Iterator<Item = f32>) -> Option<f32> {
    scores.reduce(f32::max)
}

struct LedgerRanked {
    order: Vec<(ItemRef, f32)>,
    chunks: HashMap<String, Chunk>,
    facts: HashMap<String, Fact>,
    near: HashMap<String, f32>,
    degraded: Vec<String>,
}

struct ReadScope {
    parts: Vec<String>,
    sources: Option<BTreeSet<String>>,
    list: Option<Vec<String>>,
    tags: Option<Vec<String>>,
}

impl ReadScope {
    fn is_empty(&self) -> bool {
        self.parts.is_empty() || self.sources.as_ref().is_some_and(BTreeSet::is_empty)
    }

    fn allows_source(&self, id: &str) -> bool {
        self.sources.as_ref().is_none_or(|s| s.contains(id))
    }

    fn restrict<'a>(&self, f: &'a Fact) -> Option<std::borrow::Cow<'a, Fact>> {
        let Some(allowed) = &self.sources else {
            return Some(std::borrow::Cow::Borrowed(f));
        };
        if f.evidence.iter().all(|e| allowed.contains(&e.source_id)) {
            return Some(std::borrow::Cow::Borrowed(f));
        }
        let mut f = f.clone();
        f.evidence.retain(|e| allowed.contains(&e.source_id));
        (!f.evidence.is_empty()).then_some(std::borrow::Cow::Owned(f))
    }
}

pub fn source_tag(corpus: &str, source_id: &str) -> String {
    digest_hex(&["src", corpus, source_id])[..32].to_string()
}

fn render_date(t: Option<Time>) -> String {
    t.map_or_else(|| "undated".into(), |t| t.date_naive().to_string())
}

fn summary_of(v: &FactVersion, m: Option<ValidMatch>) -> FactSummary {
    FactSummary {
        status: v.status,
        valid_from: v.valid_from,
        valid_to: v.valid_to,
        valid_from_basis: v.valid_from_basis,
        valid_match: m,
        version: v.version,
    }
}

fn render_fact(text: &str, s: &FactSummary) -> String {
    let from = match s.valid_from_basis {
        TimeBasis::Unknown => "unknown".to_string(),
        _ => render_date(s.valid_from),
    };
    let window = match s.valid_to {
        Some(to) => format!("{from} to {}", render_date(Some(to))),
        None => format!("since {from}"),
    };
    format!("Fact: {text} ({window}; {})", s.status.as_str())
}

pub(crate) fn render_chunk(c: &Chunk) -> String {
    format!("[{}] {}: {}", render_date(c.occurred_at), c.speaker, c.text)
}

fn rerank_text(snap: &Snapshot, i: u32, as_of: AsOf) -> String {
    match snap.chunks.get(i as usize) {
        Some(c) => render_chunk(c),
        None => rerank_fact_text(&snap.facts[i as usize - snap.chunks.len()], as_of),
    }
}

fn rerank_fact_text(f: &Fact, as_of: AsOf) -> String {
    match fact_as_of(f, as_of) {
        Some(view) => render_fact(&f.text, &summary_of(&view.version, view.valid)),
        None => f.text.clone(),
    }
}

fn charge(out: &mut SearchResult, allowance: &mut EvidenceAllowance, hit: Hit) {
    if allowance.try_charge(hit.tokens) {
        out.used_tokens += hit.tokens;
        out.hits.push(Hit {
            rank: out.hits.len() + 1,
            ..hit
        });
    } else {
        out.omitted += 1;
    }
}

impl Knowledge {
    pub fn new(ledger: Arc<dyn Ledger>, vectors: Option<(Arc<dyn VectorIndex>, String)>) -> Self {
        Self {
            ledger,
            vectors,
            embedder: Arc::new(HashEmbedder::new(256)),
            extractor: Arc::new(RuleExtractor),
            session_extractor: None,
            extract_concurrency: 1,
            tokenizer: Arc::new(ApproxTokenizer),
            clock: Arc::new(SystemClock),
            config: KnowledgeConfig::default(),
            collection_ready: tokio::sync::OnceCell::new(),
            reranker: None,
            snapshots: Arc::default(),
            entity_vectors: Arc::default(),
            job_pause: Duration::ZERO,
            job_retention: JobRetention::default(),
            summary_quiet: None,
            relevance_cutoff: None,
            worker: Arc::default(),
        }
    }
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }
    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = embedder;
        self
    }
    pub fn with_extractor(mut self, extractor: Arc<dyn FactExtractor>) -> Self {
        self.extractor = extractor;
        self
    }

    pub fn with_session_extractor(
        mut self,
        extractor: Arc<SessionExtractor>,
        concurrency: usize,
    ) -> Self {
        self.session_extractor = Some(extractor);
        self.extract_concurrency = concurrency.max(1);
        self
    }
    pub fn with_tokenizer(mut self, tokenizer: Arc<dyn Tokenizer>) -> Self {
        self.tokenizer = tokenizer;
        self
    }
    pub fn with_config(mut self, config: KnowledgeConfig) -> Self {
        self.config = config;
        self
    }

    pub fn with_reranker(mut self, reranker: Arc<dyn Reranker>, top_n: usize) -> Self {
        self.reranker = Some((reranker, top_n));
        self
    }

    pub fn with_job_pause(mut self, pause: Duration) -> Self {
        self.job_pause = pause;
        self
    }

    pub fn with_job_retention(mut self, retention: JobRetention) -> Self {
        self.job_retention = retention;
        self
    }

    pub fn with_summaries_after(mut self, quiet: chrono::Duration) -> Self {
        self.summary_quiet = Some(quiet);
        self
    }

    pub fn sharing_storage(&self, clock: Arc<dyn Clock>) -> Self {
        Self {
            ledger: self.ledger.clone(),
            vectors: self.vectors.clone(),
            embedder: self.embedder.clone(),
            extractor: self.extractor.clone(),
            session_extractor: self.session_extractor.clone(),
            extract_concurrency: self.extract_concurrency,
            tokenizer: self.tokenizer.clone(),
            clock,
            config: self.config.clone(),
            collection_ready: tokio::sync::OnceCell::new(),
            reranker: self.reranker.clone(),
            snapshots: self.snapshots.clone(),
            entity_vectors: self.entity_vectors.clone(),
            job_pause: self.job_pause,
            job_retention: self.job_retention,
            summary_quiet: self.summary_quiet,
            relevance_cutoff: self.relevance_cutoff,
            worker: self.worker.clone(),
        }
    }

    pub fn ledger(&self) -> &Arc<dyn Ledger> {
        &self.ledger
    }
    pub fn vectors(&self) -> Option<&Arc<dyn VectorIndex>> {
        self.vectors.as_ref().map(|v| &v.0)
    }
    pub fn config(&self) -> &KnowledgeConfig {
        &self.config
    }
    pub fn now(&self) -> Time {
        self.clock.now()
    }

    pub fn method(&self) -> String {
        let vec = match &self.vectors {
            Some((_, backend)) => format!("{backend}:{}", self.embedder.descriptor().model),
            None => "none".into(),
        };
        match self.config.lexical {
            LexicalMode::Ledger => format!(
                "hybrid(lexical={}, vector={vec}, fusion=rrf(k={}))",
                self.ledger.lexical_method(),
                self.config.rrf_k
            ),
            LexicalMode::Bm25(params) => {
                let lexical = Bm25Index::build(params, []).method();
                let rerank = match &self.reranker {
                    Some((r, n)) => {
                        let d = r.descriptor();
                        format!(
                            ", rerank={}:{}@{}(top={n})",
                            d.provider, d.model, d.revision
                        )
                    }
                    None => String::new(),
                };
                format!(
                    "hybrid(lexical={lexical};visible-first, vector={vec};visible-first, fusion=rrf(k={}), pool={}{rerank})",
                    self.config.rrf_k, self.config.candidate_pool
                )
            }
        }
    }

    pub async fn ingest(
        &self,
        corpus: &str,
        source: SourceInput,
        episodes: Vec<EpisodeInput>,
    ) -> Result<IngestReport> {
        self.ingest_in(Lane::Interactive, corpus, source, episodes, false)
            .await
    }

    pub async fn ingest_revision(
        &self,
        corpus: &str,
        source: SourceInput,
        episodes: Vec<EpisodeInput>,
    ) -> Result<IngestReport> {
        self.ingest_in(Lane::Interactive, corpus, source, episodes, true)
            .await
    }

    pub async fn ingest_in(
        &self,
        lane: Lane,
        corpus: &str,
        source: SourceInput,
        episodes: Vec<EpisodeInput>,
        replace: bool,
    ) -> Result<IngestReport> {
        self.ingest_for(None, lane, corpus, source, episodes, replace)
            .await
    }

    pub async fn ingest_for(
        &self,
        operation: Option<OperationRef>,
        lane: Lane,
        corpus: &str,
        source: SourceInput,
        episodes: Vec<EpisodeInput>,
        replace: bool,
    ) -> Result<IngestReport> {
        validate_metadata(&source.metadata)?;
        for (what, v) in [
            ("corpus", corpus),
            ("source id", &source.id),
            ("partition", &source.partition),
        ] {
            if v.trim().is_empty() {
                return Err(KnowledgeError::Invalid(format!("{what} is empty")));
            }
        }
        let now = self.clock.now();
        let chunking = timing::span("knowledge.chunk").items(episodes.len());
        let mut eps = Vec::new();
        let mut chunks = Vec::new();
        let mut seen = BTreeSet::new();
        for (i, e) in episodes.into_iter().enumerate() {
            if e.id.trim().is_empty() || !seen.insert(e.id.clone()) {
                return Err(KnowledgeError::Invalid(
                    "episode ids must be non-empty and unique".into(),
                ));
            }
            let when = e.occurred_at.map(|t| t.to_rfc3339()).unwrap_or_default();
            let hash = digest_hex(&[&e.speaker, &when, &e.text]);
            for (j, span) in chunk_text(&e.text, self.config.chunk_chars)
                .into_iter()
                .enumerate()
            {
                chunks.push(Chunk {
                    corpus: corpus.into(),
                    id: digest_id("chunk", &[corpus, &e.id, &j.to_string()]),
                    episode_id: e.id.clone(),
                    source_id: source.id.clone(),
                    partition: source.partition.clone(),
                    ordinal: j as i32,
                    char_start: span.start as i32,
                    char_end: span.end as i32,
                    speaker: e.speaker.clone(),
                    text: span.text,
                    occurred_at: e.occurred_at,
                    recorded_at: now,
                });
            }
            eps.push(Episode {
                corpus: corpus.into(),
                id: e.id,
                source_id: source.id.clone(),
                partition: source.partition.clone(),
                ordinal: i as i32,
                speaker: e.speaker,
                occurred_at: e.occurred_at,
                recorded_at: now,
                text: e.text,
                content_hash: hash,
            });
        }
        drop(chunking);
        let _t = timing::span("knowledge.ledger_ingest").items(chunks.len());
        let new_points: BTreeSet<String> = chunks.iter().map(|c| c.id.clone()).collect();
        let summary_due = self
            .summary_quiet
            .filter(|_| source.kind == SourceKind::Conversation)
            .map(|quiet| now + quiet);
        let report = self
            .ledger
            .ingest(IngestBatch {
                source: Source {
                    corpus: corpus.into(),
                    id: source.id,
                    partition: source.partition,
                    collection: source.collection,
                    title: source.title,
                    kind: source.kind,
                    created_at: now,
                    metadata: source.metadata,
                },
                episodes: eps,
                chunks,
                now,
                replace,
                lane,
                operation,
                summary_due,
            })
            .await?;
        if let Some(purged) = &report.purged {
            self.snapshots.forget(corpus);
            self.forget_entity_vectors(corpus);
            let stale: Vec<String> = purged
                .point_ids
                .iter()
                .filter(|id| !new_points.contains(*id))
                .cloned()
                .collect();
            self.clean_projection(corpus, purged, &stale, now).await?;
        }
        Ok(report)
    }

    async fn clean_projection(
        &self,
        corpus: &str,
        purged: &PurgeReport,
        stale: &[String],
        now: Time,
    ) -> Result<(usize, usize)> {
        let mut counts = (0, 0);
        let Some((index, _)) = &self.vectors else {
            return Ok(counts);
        };
        if !stale.is_empty() {
            let ns = namespace(corpus, &purged.partition);
            match index
                .delete_points(&self.config.collection, &ns, stale)
                .await
            {
                Ok(()) => counts.0 = stale.len(),
                Err(_) => {
                    let jobs: Vec<NewJob> = stale
                        .iter()
                        .map(|id| NewJob {
                            kind: JobKind::Unproject,
                            target: format!("{ns}\u{1f}{id}"),
                            lane: Lane::Interactive,
                        })
                        .collect();
                    self.ledger.enqueue(corpus, &jobs, now).await?;
                    counts.1 = jobs.len();
                }
            }
        }
        if !purged.kept_fact_ids.is_empty() {
            let jobs: Vec<NewJob> = purged
                .kept_fact_ids
                .iter()
                .map(|id| NewJob {
                    kind: JobKind::Project,
                    target: id.clone(),
                    lane: Lane::Interactive,
                })
                .collect();
            self.ledger.enqueue(corpus, &jobs, now).await?;
        }
        Ok(counts)
    }

    pub async fn run_jobs(&self, corpus: &str, max_rounds: usize) -> Result<JobRun> {
        self.run_jobs_with_budget(corpus, max_rounds, 64, None)
            .await
    }

    pub async fn run_jobs_with_budget(
        &self,
        corpus: &str,
        max_rounds: usize,
        batch_size: usize,
        budget: Option<std::time::Duration>,
    ) -> Result<JobRun> {
        let mut run = JobRun::default();
        let batch_size = batch_size.max(1);
        let started = Instant::now();
        for round in 0..max_rounds {
            if round > 0 && budget.is_some_and(|b| started.elapsed() >= b) {
                break;
            }
            let mut lane = Lane::Interactive;
            let mut jobs = self.claim(corpus, lane, batch_size).await?;
            if jobs.is_empty() {
                lane = Lane::Bulk;
                jobs = self.claim(corpus, lane, batch_size).await?;
            }
            if jobs.is_empty() {
                break;
            }
            let batch = self.run_batch(corpus, jobs, None, Duration::ZERO, &mut run);
            lane.scope(batch).await?;
        }
        Ok(run)
    }

    pub async fn run_source_jobs(
        &self,
        corpus: &str,
        source_id: &str,
        deadline: Instant,
    ) -> Result<JobRun> {
        let mut run = JobRun::default();
        while Instant::now() < deadline {
            let t = timing::span("knowledge.jobs_claim");
            let jobs = self
                .ledger
                .claim_source_jobs(corpus, source_id, self.clock.now(), SOURCE_JOB_BATCH)
                .await?;
            drop(t.items(jobs.len()));
            if jobs.is_empty() {
                break;
            }
            self.run_batch(corpus, jobs, Some(deadline), Duration::ZERO, &mut run)
                .await?;
        }
        Ok(run)
    }

    async fn run_batch(
        &self,
        corpus: &str,
        jobs: Vec<Job>,
        deadline: Option<Instant>,
        pause: Duration,
        run: &mut JobRun,
    ) -> Result<()> {
        let past = move || deadline.is_some_and(|d| Instant::now() >= d);
        let (project, other): (Vec<Job>, Vec<Job>) =
            jobs.into_iter().partition(|j| j.kind == JobKind::Project);
        let mut released = Vec::new();
        let ran: Vec<(Job, Option<JobOutcome>)> = stream::iter(other)
            .map(|job| async move {
                if past() {
                    return (job, None);
                }
                let _t = timing::span(match job.kind {
                    JobKind::Extract => "knowledge.extract_episode",
                    _ => "knowledge.unproject",
                })
                .items(1);
                let r = match job.kind {
                    JobKind::Extract => self.extract_episode(corpus, &job.target, job.lane).await,
                    _ => self.unproject(&job.target).await,
                };
                (job, Some(r.map_err(|e| (e.to_string(), retryable(&e)))))
            })
            .buffered(self.extract_concurrency)
            .collect()
            .await;
        let mut outcomes: Vec<(Job, JobOutcome)> = Vec::new();
        for (job, r) in ran {
            match r {
                Some(r) => outcomes.push((job, r)),
                None => released.push(job),
            }
        }
        let groups: Vec<&[Job]> = project.chunks(PROJECT_GROUP).collect();
        for (i, group) in groups.iter().enumerate() {
            if past() {
                released.extend(group.iter().cloned());
                continue;
            }
            match self.project(corpus, group).await {
                Ok(()) => outcomes.extend(group.iter().map(|j| (j.clone(), Ok(())))),
                Err(e) => {
                    let msg = (e.to_string(), retryable(&e));
                    outcomes.extend(group.iter().map(|j| (j.clone(), Err(msg.clone()))));
                }
            }
            if !pause.is_zero() && i + 1 < groups.len() {
                tokio::time::sleep(pause).await;
            }
        }
        let _t = timing::span("knowledge.jobs_finish").items(outcomes.len());
        let mut done = Vec::new();
        for (job, r) in outcomes {
            match r {
                Ok(()) => done.push(job),
                Err((msg, retry)) => {
                    let now = self.clock.now();
                    match self.ledger.fail_job(&job, &msg, retry, now).await? {
                        JobState::RetryScheduled => run.retried += 1,
                        _ => run.failed += 1,
                    }
                }
            }
        }
        let completed = self.ledger.complete_jobs(&done, self.clock.now()).await?;
        run.succeeded += completed.into_iter().filter(|&ok| ok).count();
        if !released.is_empty() {
            self.ledger
                .release_jobs(&released, self.clock.now())
                .await?;
            run.deferred += released.len();
        }
        if !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
        Ok(())
    }

    pub async fn job_counts(&self, corpus: &str, partition: &str) -> Result<JobCounts> {
        self.ledger
            .job_counts(corpus, partition, &namespace(corpus, partition))
            .await
    }

    pub async fn has_jobs(
        &self,
        corpus: &str,
        partition: &str,
        states: &[JobState],
    ) -> Result<bool> {
        self.ledger
            .has_jobs(corpus, partition, &namespace(corpus, partition), states)
            .await
    }

    pub async fn job_queue(&self) -> Result<(JobQueue, Time)> {
        let now = self.clock.now();
        Ok((self.ledger.job_queue(now).await?, now))
    }

    pub async fn probe_ledger(&self) -> Result<()> {
        self.ledger.probe(self.clock.now()).await
    }

    pub async fn probe_vectors(&self) -> Option<Result<()>> {
        let (index, _) = self.vectors.as_ref()?;
        Some(index.probe().await.map_err(KnowledgeError::from))
    }

    pub async fn run_due_jobs(&self, max_batches: usize) -> Result<JobRun> {
        let now = self.clock.now();
        self.ledger
            .sweep_vectors(now - chrono::Duration::seconds(VECTOR_GRACE_SECONDS))
            .await?;
        let mut run = JobRun {
            pruned: self.prune_jobs(now).await?,
            ..JobRun::default()
        };
        for _ in 0..max_batches {
            let mut worker = self.worker.lock().await;
            let interactive = self.next_due(&worker, Lane::Interactive).await?;
            let bulk = self.next_due(&worker, Lane::Bulk).await?;
            let Some(lane) = worker.turns.next(interactive.is_some(), bulk.is_some()) else {
                break;
            };
            worker.turns.took(lane, bulk.is_some());
            let (next, size) = match lane {
                Lane::Interactive => (interactive, BACKGROUND_JOB_BATCH),
                Lane::Bulk => (bulk, BULK_JOB_BATCH),
            };
            let corpus = next.unwrap_or_default();
            worker.last[lane as usize].clone_from(&corpus);
            let jobs = self.claim(&corpus, lane, size).await?;
            drop(worker);
            let batch = self.run_batch(&corpus, jobs, None, self.job_pause, &mut run);
            lane.scope(batch).await?;
        }
        Ok(run)
    }

    async fn next_due(&self, worker: &Worker, lane: Lane) -> Result<Option<String>> {
        let now = self.clock.now();
        let last = worker.last[lane as usize].as_str();
        let next = self.ledger.next_due_corpus(lane, last, now).await?;
        if next.is_some() || last.is_empty() {
            return Ok(next);
        }
        self.ledger.next_due_corpus(lane, "", now).await
    }

    async fn claim(&self, corpus: &str, lane: Lane, limit: usize) -> Result<Vec<Job>> {
        let t = timing::span("knowledge.jobs_claim");
        let jobs = self
            .ledger
            .claim_jobs(corpus, lane, self.clock.now(), limit)
            .await?;
        drop(t.items(jobs.len()));
        Ok(jobs)
    }

    async fn prune_jobs(&self, now: Time) -> Result<usize> {
        let mut pruned = 0;
        for (state, keep) in [
            (JobState::Succeeded, self.job_retention.succeeded),
            (JobState::Failed, self.job_retention.failed),
        ] {
            let Some(keep) = keep else { continue };
            for _ in 0..PRUNE_JOB_ROUNDS {
                let n = self
                    .ledger
                    .prune_jobs(state, now - keep, PRUNE_JOB_BATCH)
                    .await?;
                pruned += n;
                if n < PRUNE_JOB_BATCH {
                    break;
                }
            }
        }
        if let Some(keep) = self.job_retention.operations {
            self.ledger
                .prune_operations(now - keep, PRUNE_OPERATION_BATCH)
                .await?;
        }
        Ok(pruned)
    }

    async fn ensure_collection(&self) -> Result<()> {
        let Some((index, _)) = &self.vectors else {
            return Ok(());
        };
        self.collection_ready
            .get_or_try_init(|| async {
                index
                    .ensure_collection(&self.config.collection, self.embedder.dimensions())
                    .await
                    .map_err(KnowledgeError::from)
            })
            .await?;
        Ok(())
    }

    pub async fn maintain_vectors(&self) -> Result<()> {
        if let Some((index, _)) = &self.vectors {
            self.ensure_collection().await?;
            index.maintain(&self.config.collection).await?;
        }
        Ok(())
    }

    async fn project(&self, corpus: &str, jobs: &[Job]) -> Result<()> {
        let Some((index, _)) = &self.vectors else {
            return Ok(());
        };
        let t = timing::span("knowledge.projection_read").items(jobs.len());
        let distinct: BTreeSet<String> = jobs.iter().map(|j| j.target.clone()).collect();
        let targets: Vec<String> = distinct.into_iter().collect();
        let mut items: Vec<(String, Projection)> = targets
            .iter()
            .cloned()
            .zip(self.ledger.projections(corpus, &targets).await?)
            .filter_map(|(id, p)| p.map(|p| (id, p)))
            .collect();
        drop(t);
        for _ in 0..3 {
            if items.is_empty() {
                return Ok(());
            }
            self.ensure_collection().await?;
            let vectors = self.vectors_for(corpus, &items).await?;
            let mut by_ns: BTreeMap<String, Vec<VectorPoint>> = BTreeMap::new();
            for ((id, p), vector) in items.iter().zip(vectors) {
                by_ns
                    .entry(namespace(corpus, &p.partition))
                    .or_default()
                    .push(VectorPoint {
                        id: id.clone(),
                        vector,
                        tags: p.sources.iter().map(|x| source_tag(corpus, x)).collect(),
                    });
            }
            for (ns, points) in &by_ns {
                let _t = timing::span("knowledge.vector_upsert").items(points.len());
                index.upsert(&self.config.collection, ns, points).await?;
            }

            let _t = timing::span("knowledge.projection_recheck").items(items.len());
            let ids: Vec<String> = items.iter().map(|(id, _)| id.clone()).collect();
            let still = self.ledger.projections(corpus, &ids).await?;
            let mut changed = Vec::new();
            for ((id, p), now) in items.iter().zip(still) {
                match now {
                    None => {
                        index
                            .delete_points(
                                &self.config.collection,
                                &namespace(corpus, &p.partition),
                                std::slice::from_ref(id),
                            )
                            .await?;
                    }
                    Some(now) if now != *p => changed.push((id.clone(), now)),
                    Some(_) => {}
                }
            }
            items = changed;
        }
        if items.is_empty() {
            return Ok(());
        }
        Err(KnowledgeError::Conflict(
            "items kept changing while projecting".into(),
        ))
    }

    fn vector_digest(&self, text: &str) -> String {
        let d = self.embedder.descriptor();
        digest_hex(&[
            "vector",
            &d.provider,
            &d.model,
            &d.revision,
            &self.embedder.dimensions().to_string(),
            text,
        ])
    }

    async fn vectors_for(
        &self,
        corpus: &str,
        items: &[(String, Projection)],
    ) -> Result<Vec<Vec<f32>>> {
        let keys: Vec<(String, String)> = items
            .iter()
            .map(|(id, p)| (id.clone(), self.vector_digest(&p.text)))
            .collect();
        let t = timing::span("knowledge.vectors_read").items(keys.len());
        let mut found = self.ledger.stored_vectors(corpus, &keys).await?;
        drop(t);
        let mut texts: Vec<String> = Vec::new();
        let mut slot: HashMap<&str, usize> = HashMap::new();
        for ((_, p), v) in items.iter().zip(&found) {
            if v.is_none() && !slot.contains_key(p.text.as_str()) {
                slot.insert(&p.text, texts.len());
                texts.push(p.text.clone());
            }
        }
        if texts.is_empty() {
            return Ok(found.into_iter().map(Option::unwrap_or_default).collect());
        }
        let t = timing::span("knowledge.embed").items(texts.len());
        let embedded = self.embedder.embed(&texts).await?.vectors;
        drop(t);
        if embedded.len() != texts.len() {
            return Err(KnowledgeError::Provider(
                keep_providers::ProviderError::Malformed {
                    message: format!(
                        "embedder returned {} vectors for {} texts",
                        embedded.len(),
                        texts.len()
                    ),
                },
            ));
        }
        let mut fresh = Vec::new();
        for (((id, p), (_, digest)), v) in items.iter().zip(&keys).zip(found.iter_mut()) {
            if v.is_none() {
                let vector = embedded[slot[p.text.as_str()]].clone();
                fresh.push(StoredVector {
                    point_id: id.clone(),
                    digest: digest.clone(),
                    vector: vector.clone(),
                });
                *v = Some(vector);
            }
        }
        let _t = timing::span("knowledge.vectors_store").items(fresh.len());
        self.ledger
            .store_vectors(corpus, &fresh, self.clock.now())
            .await?;
        Ok(found.into_iter().map(Option::unwrap_or_default).collect())
    }

    async fn unproject(&self, target: &str) -> Result<()> {
        let Some((index, _)) = &self.vectors else {
            return Ok(());
        };
        let (ns, id) = target
            .split_once('\u{1f}')
            .ok_or_else(|| KnowledgeError::Invalid("malformed unproject target".into()))?;
        index
            .delete_points(&self.config.collection, ns, &[id.to_string()])
            .await?;
        Ok(())
    }

    async fn extract_episode(&self, corpus: &str, episode_id: &str, lane: Lane) -> Result<()> {
        let Some(ep) = self.ledger.episode(corpus, episode_id).await? else {
            return Ok(());
        };
        if let Some(sx) = &self.session_extractor {
            let _t = timing::span("knowledge.extract_model").items(1);
            let source_eps = self.ledger.source_episodes(corpus, &ep.source_id).await?;
            let prior: &[Episode] = match source_eps.iter().position(|e| e.id == ep.id) {
                Some(pos) => &source_eps[..pos],
                None => &[],
            };
            let mut facts = Vec::new();
            for session in episode_sessions_with_context(&ep, prior) {
                facts.extend(sx.extract(&session).await?.facts);
            }

            facts.retain(|f| f.turns.iter().any(|t| t == &ep.id));
            let claims = claims_for(&facts);
            if !claims.is_empty() {
                let mut seen = HashMap::from([(ep.id.clone(), ep.content_hash.clone())]);
                for p in prior {
                    seen.insert(p.id.clone(), p.content_hash.clone());
                }
                self.apply_claims_seen(corpus, &sx.evidence_label(), &claims, &seen, lane)
                    .await?;
            }
            return Ok(());
        }
        let t = timing::span("knowledge.extract_rules").items(1);
        let claims = validate(&ep, self.extractor.extract(&ep).await?);
        drop(t);
        if claims.is_empty() {
            return Ok(());
        }
        for _ in 0..3 {
            let t = timing::span("knowledge.plan_changes").items(claims.len());
            let change = self.plan_changes(&ep, &claims).await?.queued_in(lane);
            drop(t);
            if change.is_empty() {
                return Ok(());
            }
            let _t = timing::span("knowledge.ledger_apply").items(change.new_facts.len());
            match self.ledger.apply(change).await? {
                ApplyOutcome::Applied | ApplyOutcome::EpisodeGone => return Ok(()),
                ApplyOutcome::Conflict => continue,
            }
        }
        Err(KnowledgeError::Conflict(
            "facts kept changing while extracting".into(),
        ))
    }

    async fn plan_changes(&self, ep: &Episode, claims: &[CheckedClaim]) -> Result<ChangeSet> {
        let planned: Vec<Planned> = claims
            .iter()
            .map(|c| Planned {
                claim: &c.claim,
                spans: vec![Span {
                    episode_id: ep.id.clone(),
                    content_hash: ep.content_hash.clone(),
                    source_id: ep.source_id.clone(),
                    start: c.start as i32,
                    end: c.end as i32,
                    quote: c.claim.quote.clone(),
                }],
                single_valued: is_single_valued(&c.claim.predicate),
                text: None,
                extractor: self.extractor.id(),
            })
            .collect();
        self.plan_planned(ep, &planned).await
    }

    pub async fn apply_claims(
        &self,
        corpus: &str,
        extractor: &str,
        claims: &[ExternalClaim],
    ) -> Result<usize> {
        self.apply_claims_seen(
            corpus,
            extractor,
            claims,
            &HashMap::new(),
            Lane::Interactive,
        )
        .await
    }

    async fn apply_claims_seen(
        &self,
        corpus: &str,
        extractor: &str,
        claims: &[ExternalClaim],
        seen: &HashMap<String, String>,
        lane: Lane,
    ) -> Result<usize> {
        let mut episodes: HashMap<String, Option<Episode>> = HashMap::new();
        let mut changed: BTreeSet<String> = BTreeSet::new();
        for c in claims {
            for id in &c.episodes {
                if !episodes.contains_key(id) {
                    let ep = self.ledger.episode(corpus, id).await?;
                    if let (Some(e), Some(h)) = (&ep, seen.get(id))
                        && e.content_hash != *h
                    {
                        changed.insert(id.clone());
                    }
                    episodes.insert(id.clone(), ep);
                }
            }
        }

        let mut groups: Vec<(Episode, Vec<Planned>)> = Vec::new();
        for c in claims {
            if c.episodes.iter().any(|id| changed.contains(id)) {
                continue;
            }
            let found: Vec<&Episode> = c
                .episodes
                .iter()
                .filter_map(|id| episodes[id].as_ref())
                .collect();
            let Some(anchor) = found.first() else {
                continue;
            };
            let spans = found
                .iter()
                .map(|ep| Span {
                    episode_id: ep.id.clone(),
                    content_hash: ep.content_hash.clone(),
                    source_id: ep.source_id.clone(),
                    start: 0,
                    end: ep.text.chars().count() as i32,
                    quote: ep.text.clone(),
                })
                .collect();
            let planned = Planned {
                claim: &c.claim,
                spans,
                single_valued: c.single_valued,
                text: c.text.clone(),
                extractor,
            };
            match groups.iter_mut().find(|(ep, _)| ep.id == anchor.id) {
                Some((_, g)) => g.push(planned),
                None => groups.push(((*anchor).clone(), vec![planned])),
            }
        }
        let mut applied = 0;
        for (ep, planned) in &groups {
            let mut done = false;
            for _ in 0..3 {
                let change = self.plan_planned(ep, planned).await?.queued_in(lane);
                if change.is_empty() {
                    done = true;
                    break;
                }
                match self.ledger.apply(change).await? {
                    ApplyOutcome::Applied | ApplyOutcome::EpisodeGone => {
                        done = true;
                        break;
                    }
                    ApplyOutcome::Conflict => continue,
                }
            }
            if !done {
                return Err(KnowledgeError::Conflict(
                    "facts kept changing while applying claims".into(),
                ));
            }
            applied += planned.len();
        }
        Ok(applied)
    }

    async fn plan_planned(&self, ep: &Episode, claims: &[Planned<'_>]) -> Result<ChangeSet> {
        let corpus = ep.corpus.as_str();
        let part = ep.partition.as_str();
        let now = self.clock.now();
        let mut cs = ChangeSet {
            corpus: corpus.into(),
            partition: part.into(),
            episode_id: ep.id.clone(),
            episodes: vec![(ep.id.clone(), ep.content_hash.clone())],
            now,
            entities: vec![],
            aliases: vec![],
            new_facts: vec![],
            evidence: vec![],
            versions: vec![],
            jobs: vec![],
        };
        for sp in claims.iter().flat_map(|c| &c.spans) {
            if !cs.episodes.iter().any(|(id, _)| *id == sp.episode_id) {
                cs.episodes
                    .push((sp.episode_id.clone(), sp.content_hash.clone()));
            }
        }

        let mut resolve_state = EntityResolveState::default();

        let mut touched: HashMap<String, Fact> = HashMap::new();

        for c in claims {
            let claim = c.claim;
            let (subject, subject_name) = self
                .resolve_entity(
                    &mut cs,
                    &mut resolve_state,
                    part,
                    &ep.source_id,
                    &claim.subject,
                    &claim.subject_kind,
                )
                .await?;
            if claim.predicate == ALIAS {
                if normalize_name(&claim.object) != normalize_name(&subject_name) {
                    cs.aliases.push(AliasWrite {
                        entity_id: subject.clone(),
                        alias: claim.object.clone(),
                        source_id: ep.source_id.clone(),
                    });
                    resolve_state.names.insert(
                        normalize_name(&claim.object),
                        (subject.clone(), subject_name.clone()),
                    );
                }
                continue;
            }
            let (object_entity, object_name) = match &claim.object_kind {
                Some(kind) => {
                    let (id, name) = self
                        .resolve_entity(
                            &mut cs,
                            &mut resolve_state,
                            part,
                            &ep.source_id,
                            &claim.object,
                            kind,
                        )
                        .await?;
                    (Some(id), name)
                }
                None => (None, claim.object.clone()),
            };
            let object_key = object_entity
                .clone()
                .unwrap_or_else(|| normalize_name(&object_name));
            let text = c.text.clone().unwrap_or_else(|| {
                format!(
                    "{subject_name} {} {object_name}",
                    claim.predicate.replace('_', " ")
                )
            });

            let mut chosen: Option<(String, Option<Fact>)> = None;
            for n in 0..8 {
                let key = if n == 0 {
                    object_key.clone()
                } else {
                    format!("{object_key}#{n}")
                };
                let id = Fact::id_for(corpus, part, &subject, &claim.predicate, &key);
                let existing = match touched.get(&id) {
                    Some(f) => Some(f.clone()),
                    None => self
                        .ledger
                        .facts(corpus, std::slice::from_ref(&id))
                        .await?
                        .pop(),
                };
                match existing {
                    None => {
                        chosen = Some((id, None));
                        break;
                    }
                    Some(f) => {
                        let closed_before = f.current().is_some_and(|v| {
                            v.status == FactStatus::Superseded
                                && v.valid_to
                                    .zip(claim.valid_from)
                                    .is_some_and(|(to, from)| to <= from)
                        });
                        if !closed_before {
                            chosen = Some((id, Some(f)));
                            break;
                        }
                    }
                }
            }
            let Some((fact_id, existing)) = chosen else {
                continue;
            };
            let mut evidence: Vec<Evidence> = Vec::with_capacity(c.spans.len());
            for sp in &c.spans {
                let id = Evidence::id_for(corpus, &fact_id, &sp.episode_id, sp.start, sp.end);
                if evidence.iter().any(|e| e.id == id) {
                    continue;
                }
                evidence.push(Evidence {
                    corpus: corpus.into(),
                    id,
                    fact_id: fact_id.clone(),
                    episode_id: sp.episode_id.clone(),
                    source_id: sp.source_id.clone(),
                    partition: part.into(),
                    char_start: sp.start,
                    char_end: sp.end,
                    quote: sp.quote.clone(),
                    extractor: c.extractor.into(),
                    recorded_at: now,
                });
            }
            if let Some(f) = existing {
                let new_source = evidence
                    .iter()
                    .any(|e| !f.evidence.iter().any(|x| x.source_id == e.source_id));
                if new_source
                    && !cs
                        .jobs
                        .iter()
                        .any(|j| j.kind == JobKind::Project && j.target == fact_id)
                {
                    cs.jobs.push(NewJob {
                        kind: JobKind::Project,
                        target: fact_id.clone(),
                        lane: Lane::Interactive,
                    });
                }
                for evidence in evidence {
                    if f.evidence.iter().any(|e| e.id == evidence.id) {
                        continue;
                    }
                    if let Some(nf) = cs.new_facts.iter_mut().find(|x| x.id == fact_id) {
                        nf.evidence.push(evidence);
                    } else if !cs.evidence.iter().any(|e| e.id == evidence.id) {
                        cs.evidence.push(evidence);
                    }
                }
                continue;
            }

            let mut rivals = Vec::new();
            if c.single_valued {
                let mut current: BTreeMap<String, Fact> = self
                    .ledger
                    .current_facts(corpus, part, &subject, &claim.predicate)
                    .await?
                    .into_iter()
                    .map(|f| (f.id.clone(), f))
                    .collect();
                for f in touched.values() {
                    if f.subject == subject && f.predicate == claim.predicate {
                        current.insert(f.id.clone(), f.clone());
                    }
                }
                for f in current.values() {
                    if let Some(v) = f.current() {
                        rivals.push(Rival {
                            fact_id: f.id.clone(),
                            current: v.clone(),
                        });
                    }
                }
            }
            let p = plan(
                &Incoming {
                    fact_id: fact_id.clone(),
                    valid_from: claim.valid_from,
                    basis: claim.basis,
                },
                &rivals,
                now,
            );
            let fact = Fact {
                corpus: corpus.into(),
                id: fact_id.clone(),
                partition: part.into(),
                subject: subject.clone(),
                predicate: claim.predicate.clone(),
                object: object_name,
                object_entity,
                text,
                versions: vec![p.incoming],
                evidence,
            };
            for (rid, expected, v) in p.rival_versions {
                if let Some(nf) = cs.new_facts.iter_mut().find(|x| x.id == rid) {
                    let first = &mut nf.versions[0];
                    first.valid_to = v.valid_to;
                    first.status = v.status;
                    first.cause = v.cause.clone();
                    touched.insert(rid.clone(), nf.clone());
                } else if let Some(w) = cs.versions.iter_mut().find(|w| w.fact_id == rid) {
                    w.version = FactVersion {
                        version: w.version.version,
                        ..v
                    };
                    if let Some(t) = touched.get_mut(&rid) {
                        *t.versions.last_mut().expect("version") = w.version.clone();
                    }
                } else {
                    let mut f = match touched.get(&rid) {
                        Some(f) => f.clone(),
                        None => self
                            .ledger
                            .facts(corpus, std::slice::from_ref(&rid))
                            .await?
                            .pop()
                            .ok_or_else(|| KnowledgeError::Conflict("rival vanished".into()))?,
                    };
                    if let Some(cur) = f.versions.last_mut() {
                        cur.invalidated_at = Some(now);
                    }
                    f.versions.push(v.clone());
                    touched.insert(rid.clone(), f);
                    cs.versions.push(VersionWrite {
                        fact_id: rid,
                        expected_current: expected,
                        version: v,
                    });
                }
            }
            cs.jobs.push(NewJob {
                kind: JobKind::Project,
                target: fact_id.clone(),
                lane: Lane::Interactive,
            });
            touched.insert(fact_id, fact.clone());
            cs.new_facts.push(fact);
        }
        Ok(cs)
    }

    async fn resolve_entity(
        &self,
        cs: &mut ChangeSet,
        state: &mut EntityResolveState,
        partition: &str,
        source_id: &str,
        name: &str,
        kind: &str,
    ) -> Result<(String, String)> {
        let norm = normalize_name(name);
        if let Some(hit) = state.names.get(&norm) {
            return Ok(hit.clone());
        }
        let found = match self
            .ledger
            .find_entity(&cs.corpus, partition, &norm)
            .await?
        {
            Some(e) => (e.id, e.name),
            None => {
                let (matched, query_vec) = self
                    .semantic_match_entity(
                        &cs.corpus,
                        partition,
                        name.trim(),
                        kind,
                        &mut state.entity_vecs,
                    )
                    .await?;
                if let Some((id, canonical)) = matched {
                    cs.aliases.push(AliasWrite {
                        entity_id: id.clone(),
                        alias: name.trim().to_string(),
                        source_id: source_id.to_string(),
                    });
                    (id, canonical)
                } else {
                    let trimmed = name.trim().to_string();
                    let id = digest_id("ent", &[&cs.corpus, partition, &norm]);
                    cs.entities.push(EntityWrite {
                        id: id.clone(),
                        name: trimmed.clone(),
                        kind: kind.into(),
                    });
                    if let Some(vec) = query_vec {
                        let digest = self.vector_digest(&format!("ent:{trimmed}"));
                        self.cache_entity_vector(&cs.corpus, &id, &digest, vec.clone());
                        if let Some(cached) = state.entity_vecs.as_mut() {
                            cached.push(CachedPartitionEntity {
                                id: id.clone(),
                                name: trimmed.clone(),
                                kind: kind.into(),
                                vector: vec,
                            });
                        }
                    }
                    (id, trimmed)
                }
            }
        };
        state.names.insert(norm, found.clone());
        Ok(found)
    }

    fn cache_entity_vector(&self, corpus: &str, id: &str, digest: &str, vector: Vec<f32>) {
        const MAX_CACHED_ENTITY_VECTORS: usize = 16_384;
        let mut cache = self.entity_vectors.lock().expect("entity_vectors lock");
        if cache.len() >= MAX_CACHED_ENTITY_VECTORS {
            cache.clear();
        }
        cache.insert(
            (corpus.to_owned(), id.to_owned(), digest.to_owned()),
            vector,
        );
    }

    fn forget_entity_vectors(&self, corpus: &str) {
        let mut cache = self.entity_vectors.lock().expect("entity_vectors lock");
        cache.retain(|(c, _, _), _| c != corpus);
    }

    async fn semantic_match_entity(
        &self,
        corpus: &str,
        partition: &str,
        name: &str,
        kind: &str,
        entity_vecs: &mut Option<Vec<CachedPartitionEntity>>,
    ) -> Result<(Option<(String, String)>, Option<Vec<f32>>)> {
        const SEMANTIC_ENTITY_THRESHOLD: f32 = 0.90;
        const EMBED_BATCH_SIZE: usize = 64;
        if !self.config.semantic_entity_resolution
            || self.embedder.descriptor().provider == "hash"
            || name.len() < 3
        {
            return Ok((None, None));
        }
        if entity_vecs.is_none() {
            let inputs = self.ledger.index_inputs(corpus, partition, None).await?;
            let raw: Vec<(String, String, String, String)> = inputs
                .entities
                .into_iter()
                .filter(|e| !e.name.is_empty())
                .map(|e| {
                    let digest = self.vector_digest(&format!("ent:{}", e.name));
                    (e.id, e.name, e.kind, digest)
                })
                .collect();
            let mut cached = Vec::with_capacity(raw.len());
            let mut missing: Vec<(String, String, String, String)> = Vec::new();
            {
                let store = self.entity_vectors.lock().expect("entity_vectors lock");
                for (id, cname, ckind, digest) in raw {
                    let key = (corpus.to_owned(), id.clone(), digest.clone());
                    if let Some(vector) = store.get(&key) {
                        cached.push(CachedPartitionEntity {
                            id,
                            name: cname,
                            kind: ckind,
                            vector: vector.clone(),
                        });
                    } else {
                        missing.push((id, cname, ckind, digest));
                    }
                }
            }
            for chunk in missing.chunks(EMBED_BATCH_SIZE) {
                let batch_texts: Vec<String> = chunk.iter().map(|(_, n, _, _)| n.clone()).collect();
                let Ok(resp) = self.embedder.embed(&batch_texts).await else {
                    *entity_vecs = Some(cached);
                    return Ok((None, None));
                };
                if resp.vectors.len() != batch_texts.len() {
                    *entity_vecs = Some(cached);
                    return Ok((None, None));
                }
                for ((id, cname, ckind, digest), vector) in chunk.iter().cloned().zip(resp.vectors)
                {
                    self.cache_entity_vector(corpus, &id, &digest, vector.clone());
                    cached.push(CachedPartitionEntity {
                        id,
                        name: cname,
                        kind: ckind,
                        vector,
                    });
                }
            }
            *entity_vecs = Some(cached);
        }
        let Some(cached) = entity_vecs.as_deref() else {
            return Ok((None, None));
        };
        let eligible: Vec<&CachedPartitionEntity> = cached
            .iter()
            .filter(|e| e.kind == kind && semantic_entity_compatible(name, &e.name))
            .collect();
        let Ok(resp) = self.embedder.embed(&[name.to_owned()]).await else {
            return Ok((None, None));
        };
        let Some(query) = resp.vectors.into_iter().next() else {
            return Ok((None, None));
        };
        let mut best: Option<(f32, &CachedPartitionEntity)> = None;
        for cand in eligible {
            let sim = cosine_similarity(&query, &cand.vector);
            if sim >= SEMANTIC_ENTITY_THRESHOLD && best.is_none_or(|(b, _)| sim > b) {
                best = Some((sim, cand));
            }
        }
        Ok((
            best.map(|(_, c)| (c.id.clone(), c.name.clone())),
            Some(query),
        ))
    }

    async fn readable(&self, corpus: &str, access: &Access) -> Result<Vec<String>> {
        Ok(self
            .ledger
            .partitions(corpus)
            .await?
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| access.allows(p))
            .collect())
    }

    async fn scope(&self, corpus: &str, access: &Access) -> Result<ReadScope> {
        let parts = self.readable(corpus, access).await?;
        let sources = match &access.collections {
            Some(cols) => {
                let cols: Vec<String> = cols.iter().cloned().collect();
                let in_cols = if parts.is_empty() || cols.is_empty() {
                    Vec::new()
                } else {
                    self.ledger
                        .sources_in_collections(corpus, &parts, &cols)
                        .await?
                };
                Some(
                    in_cols
                        .into_iter()
                        .filter(|id| access.sources.as_ref().is_none_or(|s| s.contains(id)))
                        .collect(),
                )
            }
            None => access.sources.clone(),
        };
        Ok(ReadScope {
            tags: sources
                .as_ref()
                .map(|s| s.iter().map(|id| source_tag(corpus, id)).collect()),
            list: sources.as_ref().map(|s| s.iter().cloned().collect()),
            sources,
            parts,
        })
    }

    async fn restricted(&self, scope: &ReadScope, f: &Fact) -> Result<Option<Fact>> {
        let Some(allowed) = &scope.sources else {
            return Ok(Some(f.clone()));
        };
        if !f.versions.iter().any(|v| v.cause.is_some()) {
            return Ok(scope.restrict(f).map(std::borrow::Cow::into_owned));
        }
        let group = self
            .ledger
            .current_facts(&f.corpus, &f.partition, &f.subject, &f.predicate)
            .await?;
        let group: Vec<&Fact> = group.iter().collect();
        Ok(crate::resolve::restrict(f, allowed, &group))
    }

    async fn citation_for_chunk(&self, c: &Chunk) -> Result<Citation> {
        let label = self.source_label(&c.corpus, &c.source_id).await?;
        Ok(chunk_citation(c, label))
    }

    async fn source_label(&self, corpus: &str, source_id: &str) -> Result<Label> {
        Ok(self
            .ledger
            .source(corpus, source_id)
            .await?
            .map(|s| (s.title, s.metadata))
            .unwrap_or_default())
    }

    async fn citation_for_evidence(&self, e: &Evidence) -> Result<Option<Citation>> {
        let Some(ep) = self.ledger.episode(&e.corpus, &e.episode_id).await? else {
            return Ok(None);
        };
        let (title, metadata) = self.source_label(&e.corpus, &e.source_id).await?;
        Ok(Some(Citation {
            reference: format!("keep:{}", e.id),
            source_id: e.source_id.clone(),
            source_title: title,
            episode_id: e.episode_id.clone(),
            speaker: ep.speaker,
            occurred_at: ep.occurred_at,
            char_start: e.char_start,
            char_end: e.char_end,
            quote: e.quote.clone(),
            source_metadata: metadata,
        }))
    }

    pub async fn search(
        &self,
        req: &SearchRequest,
        allowance: &mut EvidenceAllowance,
    ) -> Result<SearchResult> {
        let _t = timing::span("knowledge.search").items(1);
        let mut out = SearchResult {
            method: self.method(),
            ..Default::default()
        };
        let scope = self.scope(&req.corpus, &req.access).await?;
        if scope.is_empty() || req.query.trim().is_empty() {
            return Ok(out);
        }
        let limit = if req.limit == 0 { 10 } else { req.limit };
        let pool = self.config.candidate_pool.max(limit * 4);
        if let LexicalMode::Bm25(params) = self.config.lexical {
            return self
                .search_visible(req, allowance, params, &scope, limit, pool, out)
                .await;
        }

        let LedgerRanked {
            order: fused,
            chunks,
            facts,
            degraded,
            ..
        } = self.rank_ledger(req, &scope, pool).await?;
        out.degraded = degraded;

        let mut caches = HitCaches::default();
        for (item, score) in fused {
            if out.hits.len() >= limit {
                break;
            }
            let hit = match &item {
                ItemRef::Chunk(id) => {
                    let Some(c) = chunks.get(id) else { continue };
                    if !req.access.allows(&c.partition)
                        || !scope.allows_source(&c.source_id)
                        || !chunk_visible(c, req.as_of)
                    {
                        continue;
                    }
                    let label = self
                        .cached_source_label(&c.corpus, &c.source_id, &mut caches)
                        .await?;
                    chunk_hit_titled(&*self.tokenizer, &item, score, c, label)
                }
                ItemRef::Fact(id) => {
                    let Some(f) = facts.get(id) else { continue };
                    if !req.access.allows(&f.partition) {
                        continue;
                    }
                    let Some(f) = self.restricted(&scope, f).await? else {
                        continue;
                    };
                    let Some(hit) = self
                        .fact_hit_cached(&item, score, &f, req.as_of, &mut caches)
                        .await?
                    else {
                        continue;
                    };
                    hit
                }
            };
            charge(&mut out, allowance, hit);
        }
        Ok(out)
    }

    async fn rank_ledger(
        &self,
        req: &SearchRequest,
        scope: &ReadScope,
        pool: usize,
    ) -> Result<LedgerRanked> {
        let mut degraded = Vec::new();
        let mut near = HashMap::new();
        let lexical: Vec<String> = self
            .ledger
            .lexical(
                &req.corpus,
                &scope.parts,
                &req.query,
                pool,
                scope.list.as_deref(),
            )
            .await?
            .into_iter()
            .map(|h| h.id)
            .collect();
        let vector = match self
            .vector_candidates(&req.corpus, scope, &req.query, pool)
            .await
        {
            Ok(v) => {
                near = v.iter().map(|h| (h.id.clone(), h.score)).collect();
                v.into_iter().map(|h| h.id).collect()
            }
            Err(_) => {
                degraded.push("vector_unavailable".into());
                Vec::new()
            }
        };
        if self.vectors.is_none() {
            degraded.push("vector_disabled".into());
        }
        let fused = rrf(&[lexical, vector], self.config.rrf_k);
        let fused: Vec<(ItemRef, f32)> = fused
            .into_iter()
            .take(pool * 2)
            .filter_map(|(id, s)| ItemRef::from_point_id(&id).map(|r| (r, s)))
            .collect();

        let chunk_ids: Vec<String> = fused
            .iter()
            .filter_map(|(r, _)| match r {
                ItemRef::Chunk(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        let fact_ids: Vec<String> = fused
            .iter()
            .filter_map(|(r, _)| match r {
                ItemRef::Fact(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        let chunks: HashMap<String, Chunk> = self
            .ledger
            .chunks(&req.corpus, &chunk_ids)
            .await?
            .into_iter()
            .map(|c| (c.id.clone(), c))
            .collect();
        let facts: HashMap<String, Fact> = self
            .ledger
            .facts(&req.corpus, &fact_ids)
            .await?
            .into_iter()
            .map(|f| (f.id.clone(), f))
            .collect();
        Ok(LedgerRanked {
            order: fused,
            chunks,
            facts,
            near,
            degraded,
        })
    }

    async fn cached_source_label(
        &self,
        corpus: &str,
        source_id: &str,
        caches: &mut HitCaches,
    ) -> Result<Label> {
        if let Some(label) = caches.titles.get(source_id) {
            return Ok(label.clone());
        }
        let label = self.source_label(corpus, source_id).await?;
        caches.titles.insert(source_id.to_owned(), label.clone());
        Ok(label)
    }

    async fn cached_episode(
        &self,
        corpus: &str,
        episode_id: &str,
        caches: &mut HitCaches,
    ) -> Result<Option<Episode>> {
        if let Some(ep) = caches.episodes.get(episode_id) {
            return Ok(ep.clone());
        }
        let ep = self.ledger.episode(corpus, episode_id).await?;
        caches.episodes.insert(episode_id.to_owned(), ep.clone());
        Ok(ep)
    }

    async fn fact_hit_cached(
        &self,
        item: &ItemRef,
        score: f32,
        f: &Fact,
        as_of: AsOf,
        caches: &mut HitCaches,
    ) -> Result<Option<Hit>> {
        let Some(view) = fact_as_of(f, as_of) else {
            return Ok(None);
        };
        let summary = summary_of(&view.version, view.valid);
        let text = render_fact(&f.text, &summary);
        let first = &view.evidence[0];
        let Some(ep) = self
            .cached_episode(&first.corpus, &first.episode_id, caches)
            .await?
        else {
            return Ok(None);
        };
        let (title, metadata) = self
            .cached_source_label(&first.corpus, &first.source_id, caches)
            .await?;
        let occurred_at = ep.occurred_at;
        let citation = Citation {
            reference: format!("keep:{}", first.id),
            source_id: first.source_id.clone(),
            source_title: title,
            episode_id: first.episode_id.clone(),
            speaker: ep.speaker,
            occurred_at,
            char_start: first.char_start,
            char_end: first.char_end,
            quote: first.quote.clone(),
            source_metadata: metadata,
        };
        Ok(Some(Hit {
            item: item.clone(),
            rank: 0,
            score,
            tokens: self.tokenizer.count(&text),
            text,
            source_id: first.source_id.clone(),
            occurred_at,
            fact: Some(summary),
            citation,
        }))
    }

    async fn snapshot(&self, corpus: &str) -> Result<Arc<Snapshot>> {
        let mut key = self.ledger.partitions(corpus).await?;
        key.sort();
        if let Some(s) = self.snapshots.get(corpus, &key) {
            return Ok(s);
        }
        let _t = timing::span("knowledge.snapshot").items(1);
        let ids = self.ledger.point_ids(corpus).await?;
        let (mut chunk_ids, mut fact_ids) = (Vec::new(), Vec::new());
        for id in ids {
            match ItemRef::from_point_id(&id) {
                Some(ItemRef::Chunk(id)) => chunk_ids.push(id),
                Some(ItemRef::Fact(id)) => fact_ids.push(id),
                None => {}
            }
        }
        let chunks = self.ledger.chunks(corpus, &chunk_ids).await?;
        let facts = self.ledger.facts(corpus, &fact_ids).await?;
        let snap = Arc::new(Snapshot::new(key, chunks, facts));
        self.snapshots.put(corpus, snap.clone());
        Ok(snap)
    }

    async fn rank_visible(
        &self,
        req: &SearchRequest,
        params: Bm25Params,
        scope: &ReadScope,
        pool: usize,
    ) -> Result<Ranked> {
        let mut degraded = Vec::new();
        let snap = self.snapshot(&req.corpus).await?;
        let vis = snap.visible(&scope.parts, &req.access, scope.sources.as_ref(), req.as_of);
        let lexical: Vec<String> = snap
            .bm25(params, &vis)
            .search(&req.query, pool)
            .into_iter()
            .map(|h| h.id)
            .collect();

        let mut similarity = None;
        let vector: Vec<String> = match self
            .vector_candidates(&req.corpus, scope, &req.query, pool + vis.hidden)
            .await
        {
            Ok(v) => {
                let seen: Vec<ScoredId> = v
                    .into_iter()
                    .filter(|h| vis.by_id.contains_key(&h.id))
                    .take(pool)
                    .collect();
                similarity = best_score(seen.iter().map(|h| h.score));
                seen.into_iter().map(|h| h.id).collect()
            }
            Err(_) => {
                degraded.push("vector_unavailable".into());
                Vec::new()
            }
        };
        if self.vectors.is_none() {
            degraded.push("vector_disabled".into());
        }
        let mut lists: Vec<Vec<String>> = vec![lexical.clone(), vector];
        if self.config.query_decompose {
            let facets = decompose_query(&req.query);
            if facets.len() > 1 {
                let bm25 = snap.bm25(params, &vis);
                for facet in &facets {
                    let f_lex: Vec<String> =
                        bm25.search(facet, pool).into_iter().map(|h| h.id).collect();
                    if !f_lex.is_empty() {
                        lists.push(f_lex);
                    }
                    if let Ok(v) = self
                        .vector_candidates(&req.corpus, scope, facet, pool + vis.hidden)
                        .await
                    {
                        let f_vec: Vec<String> = v
                            .into_iter()
                            .map(|h| h.id)
                            .filter(|id| vis.by_id.contains_key(id))
                            .take(pool)
                            .collect();
                        if !f_vec.is_empty() {
                            lists.push(f_vec);
                        }
                    }
                }
            }
        }
        if self.config.temporal_boost {
            let anchor = req
                .as_of
                .valid_at
                .or(req.as_of.known_at)
                .unwrap_or_else(|| self.clock.now())
                .date_naive();
            if let Some(win) = crate::time_ref::question_window(&req.query, anchor) {
                let rank_pos: HashMap<&str, usize> = lexical
                    .iter()
                    .enumerate()
                    .map(|(r, id)| (id.as_str(), r))
                    .collect();
                let mut temporal: Vec<(usize, String)> = vis
                    .items
                    .iter()
                    .filter_map(|&idx| {
                        let date = match snap.chunks.get(idx as usize) {
                            Some(c) => c.occurred_at.map(|t| t.date_naive()),
                            None => {
                                let f = &snap.facts[idx as usize - snap.chunks.len()];
                                fact_as_of(f, req.as_of)
                                    .and_then(|v| {
                                        v.version.valid_from.or(Some(v.version.recorded_at))
                                    })
                                    .map(|t| t.date_naive())
                            }
                        }?;
                        if !win.contains(date) {
                            return None;
                        }
                        let id = snap.id(idx);
                        let pos = rank_pos.get(id).copied().unwrap_or(usize::MAX);
                        Some((pos, id.to_owned()))
                    })
                    .collect();
                temporal.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let temporal_ids: Vec<String> =
                    temporal.into_iter().take(pool).map(|(_, id)| id).collect();
                if !temporal_ids.is_empty() {
                    lists.push(temporal_ids);
                }
            }
        }
        if self.config.graph_expand {
            let prelim = rrf(&lists, self.config.rrf_k);
            let mut seed_entities: BTreeSet<&str> = BTreeSet::new();
            let mut seed_facts: BTreeSet<&str> = BTreeSet::new();
            for (id, _) in prelim.iter().take(5) {
                if let Some(&idx) = vis.by_id.get(id)
                    && (idx as usize) >= snap.chunks.len()
                {
                    let f = &snap.facts[idx as usize - snap.chunks.len()];
                    seed_facts.insert(&f.id);
                    seed_entities.insert(&f.subject);
                    if let Some(obj) = &f.object_entity {
                        seed_entities.insert(obj);
                    }
                }
            }
            if !seed_entities.is_empty() {
                let rank_pos: HashMap<&str, usize> = lexical
                    .iter()
                    .enumerate()
                    .map(|(r, id)| (id.as_str(), r))
                    .collect();
                let mut neighbors: Vec<(usize, String)> = vis
                    .items
                    .iter()
                    .filter_map(|&idx| {
                        let fi = (idx as usize).checked_sub(snap.chunks.len())?;
                        let f = &snap.facts[fi];
                        if seed_facts.contains(f.id.as_str()) {
                            return None;
                        }
                        let connected = seed_entities.contains(f.subject.as_str())
                            || f.object_entity
                                .as_deref()
                                .is_some_and(|o| seed_entities.contains(o));
                        if !connected {
                            return None;
                        }
                        let pos = rank_pos.get(f.id.as_str()).copied().unwrap_or(usize::MAX);
                        Some((pos, f.id.clone()))
                    })
                    .collect();
                neighbors.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let neighbor_ids: Vec<String> =
                    neighbors.into_iter().take(pool).map(|(_, id)| id).collect();
                if !neighbor_ids.is_empty() {
                    lists.push(neighbor_ids);
                }
            }
        }
        let mut fused: Vec<(u32, f32)> = rrf(&lists, self.config.rrf_k)
            .into_iter()
            .filter_map(|(id, s)| vis.by_id.get(&id).map(|&i| (i, s)))
            .collect();
        let mut rerank = None;
        if let Some((reranker, top_n)) = &self.reranker {
            let head = fused.len().min(*top_n);
            if head > 0 {
                let texts: Vec<String> = fused[..head]
                    .iter()
                    .map(|&(i, _)| rerank_text(&snap, i, req.as_of))
                    .collect();
                let scores = reranker.score(&req.query, &texts).await?;
                rerank = best_score(scores.iter().copied());
                let mut order: Vec<usize> = (0..head).collect();

                order.sort_by(|&a, &b| {
                    scores[b]
                        .partial_cmp(&scores[a])
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let reordered: Vec<(u32, f32)> = order.iter().map(|&j| fused[j]).collect();
                fused.splice(..head, reordered);
            }
        }
        Ok(Ranked {
            snap,
            order: fused,
            similarity,
            rerank,
            degraded,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_visible(
        &self,
        req: &SearchRequest,
        allowance: &mut EvidenceAllowance,
        params: Bm25Params,
        scope: &ReadScope,
        limit: usize,
        pool: usize,
        mut out: SearchResult,
    ) -> Result<SearchResult> {
        let Ranked {
            snap,
            order: fused,
            degraded,
            ..
        } = self.rank_visible(req, params, scope, pool).await?;
        out.degraded = degraded;

        let mut caches = HitCaches::default();
        let mut shown_episodes: BTreeSet<String> = BTreeSet::new();
        let mut seen_claims: BTreeSet<(String, String, String)> = BTreeSet::new();
        for (i, score) in fused {
            if out.hits.len() >= limit {
                break;
            }
            let item = ItemRef::from_point_id(snap.id(i)).expect("snapshot ids are point ids");
            let hit = match snap.chunks.get(i as usize) {
                Some(c) => {
                    let title = self
                        .cached_source_label(&c.corpus, &c.source_id, &mut caches)
                        .await?;
                    let hit = chunk_hit_titled(&*self.tokenizer, &item, score, c, title);
                    shown_episodes.insert(c.episode_id.clone());
                    hit
                }
                None => {
                    let f = &snap.facts[i as usize - snap.chunks.len()];
                    let f = match &scope.sources {
                        Some(allowed) => match snap.restricted(f, allowed) {
                            Some(f) => std::borrow::Cow::Owned(f),
                            None => continue,
                        },
                        None => std::borrow::Cow::Borrowed(f),
                    };
                    if self.config.verbatim_first {
                        let key = (
                            f.subject.clone(),
                            f.predicate.clone(),
                            normalize_name(&f.object),
                        );
                        if !seen_claims.insert(key) {
                            continue;
                        }
                        if let Some(view) = fact_as_of(&f, req.as_of)
                            && view.version.status == FactStatus::Active
                            && !view.evidence.is_empty()
                            && view
                                .evidence
                                .iter()
                                .all(|e| shown_episodes.contains(&e.episode_id))
                        {
                            continue;
                        }
                    }
                    let Some(hit) = self
                        .fact_hit_cached(&item, score, &f, req.as_of, &mut caches)
                        .await?
                    else {
                        continue;
                    };
                    hit
                }
            };
            charge(&mut out, allowance, hit);
        }
        Ok(out)
    }

    async fn vector_candidates(
        &self,
        corpus: &str,
        scope: &ReadScope,
        query: &str,
        pool: usize,
    ) -> Result<Vec<ScoredId>> {
        let Some((index, _)) = &self.vectors else {
            return Ok(Vec::new());
        };
        self.ensure_collection().await?;
        let q = self
            .embedder
            .embed(&[query.to_string()])
            .await?
            .vectors
            .pop()
            .unwrap_or_default();
        let mut hits: Vec<ScoredId> = Vec::new();
        for p in &scope.parts {
            let ns = namespace(corpus, p);
            hits.extend(match &scope.tags {
                Some(tags) => {
                    index
                        .search_tagged(&self.config.collection, &ns, &q, pool, tags)
                        .await?
                }
                None => index.search(&self.config.collection, &ns, &q, pool).await?,
            });
        }
        Ok(keep_store::rank(hits, pool))
    }

    pub async fn fetch(
        &self,
        corpus: &str,
        access: &Access,
        id: &str,
        as_of: AsOf,
        allowance: &mut EvidenceAllowance,
    ) -> Result<FetchResult> {
        let item = ItemRef::from_point_id(id).ok_or(KnowledgeError::NotFound)?;
        let scope = self.scope(corpus, access).await?;
        match item {
            ItemRef::Chunk(id) => {
                let c = self
                    .ledger
                    .chunks(corpus, std::slice::from_ref(&id))
                    .await?
                    .pop()
                    .filter(|c| {
                        access.allows(&c.partition)
                            && scope.allows_source(&c.source_id)
                            && chunk_visible(c, as_of)
                    })
                    .ok_or(KnowledgeError::NotFound)?;
                let text = render_chunk(&c);
                let tokens = self.tokenizer.count(&text);
                if !allowance.try_charge(tokens) {
                    return Err(KnowledgeError::BudgetExhausted);
                }
                let citation = self.citation_for_chunk(&c).await?;
                Ok(FetchResult {
                    item: Fetched::Chunk { chunk: c, citation },
                    text,
                    tokens,
                    truncated: false,
                })
            }
            ItemRef::Fact(id) => {
                let f = self
                    .ledger
                    .facts(corpus, std::slice::from_ref(&id))
                    .await?
                    .pop()
                    .filter(|f| access.allows(&f.partition))
                    .ok_or(KnowledgeError::NotFound)?;
                let f = self
                    .restricted(&scope, &f)
                    .await?
                    .ok_or(KnowledgeError::NotFound)?;
                let view = fact_as_of(&f, as_of).ok_or(KnowledgeError::NotFound)?;
                let summary = summary_of(&view.version, view.valid);
                let mut text = render_fact(&f.text, &summary);
                let mut tokens = self.tokenizer.count(&text);
                if !allowance.try_charge(tokens) {
                    return Err(KnowledgeError::BudgetExhausted);
                }
                let mut citations = Vec::new();
                let mut truncated = false;
                for e in &view.evidence {
                    let Some(c) = self.citation_for_evidence(e).await? else {
                        continue;
                    };
                    let line = format!(
                        "\n  evidence {}: [{}] {}: \"{}\"",
                        c.reference,
                        render_date(c.occurred_at),
                        c.speaker,
                        c.quote
                    );
                    let t = self.tokenizer.count(&line);
                    if !allowance.try_charge(t) {
                        truncated = true;
                        break;
                    }
                    text.push_str(&line);
                    tokens += t;
                    citations.push(c);
                }

                let mut fact = f.clone();
                fact.versions
                    .retain(|v| as_of.known_at.is_none_or(|t| v.recorded_at <= t));
                fact.evidence = view.evidence;
                Ok(FetchResult {
                    item: Fetched::Fact {
                        fact,
                        summary,
                        citations,
                    },
                    text,
                    tokens,
                    truncated,
                })
            }
        }
    }

    pub async fn cite(&self, corpus: &str, access: &Access, id: &str) -> Result<Vec<Citation>> {
        let scope = self.scope(corpus, access).await?;
        if id.starts_with("ev_") {
            let e = self
                .ledger
                .evidence(corpus, id)
                .await?
                .filter(|e| access.allows(&e.partition) && scope.allows_source(&e.source_id))
                .ok_or(KnowledgeError::NotFound)?;
            return Ok(vec![
                self.citation_for_evidence(&e)
                    .await?
                    .ok_or(KnowledgeError::NotFound)?,
            ]);
        }
        match ItemRef::from_point_id(id).ok_or(KnowledgeError::NotFound)? {
            ItemRef::Chunk(cid) => {
                let c = self
                    .ledger
                    .chunks(corpus, &[cid])
                    .await?
                    .pop()
                    .filter(|c| access.allows(&c.partition) && scope.allows_source(&c.source_id))
                    .ok_or(KnowledgeError::NotFound)?;
                Ok(vec![self.citation_for_chunk(&c).await?])
            }
            ItemRef::Fact(fid) => {
                let f = self
                    .ledger
                    .facts(corpus, &[fid])
                    .await?
                    .pop()
                    .filter(|f| access.allows(&f.partition))
                    .ok_or(KnowledgeError::NotFound)?;
                let f = scope.restrict(&f).ok_or(KnowledgeError::NotFound)?;
                let mut out = Vec::new();
                for e in &f.evidence {
                    if let Some(c) = self.citation_for_evidence(e).await? {
                        out.push(c);
                    }
                }
                Ok(out)
            }
        }
    }

    pub async fn graph(
        &self,
        corpus: &str,
        access: &Access,
        limit: usize,
    ) -> Result<crate::ledger::GraphSlice> {
        let scope = self.scope(corpus, access).await?;
        if scope.is_empty() {
            return Ok(Default::default());
        }
        let mut slice = self.ledger.graph(corpus, &scope.parts, limit).await?;
        if let Some(allowed) = &scope.sources {
            slice.sources.retain(|s| allowed.contains(&s.id));
        }
        let mut facts = Vec::with_capacity(slice.facts.len());
        for f in &slice.facts {
            if access.allows(&f.partition)
                && let Some(f) = self.restricted(&scope, f).await?
            {
                facts.push(f);
            }
        }
        let named: BTreeSet<&str> = facts
            .iter()
            .flat_map(|f| std::iter::once(f.subject.as_str()).chain(f.object_entity.as_deref()))
            .collect();
        slice
            .entities
            .retain(|e| access.allows(&e.partition) && named.contains(e.id.as_str()));
        if let Some(list) = &scope.list {
            for e in &mut slice.entities {
                e.aliases = self.ledger.aliases_from(corpus, &e.id, list).await?;
            }
        }
        slice.facts = facts;
        Ok(slice)
    }

    pub async fn traverse(
        &self,
        corpus: &str,
        access: &Access,
        start: &str,
        depth: usize,
        fanout: usize,
        as_of: AsOf,
    ) -> Result<Neighbourhood> {
        let scope = self.scope(corpus, access).await?;
        let parts = &scope.parts;
        let mut out = Neighbourhood::default();
        if scope.is_empty() {
            return Ok(out);
        }
        let depth = depth.clamp(1, 2);
        let fanout = fanout.clamp(1, 25);
        let max_nodes = self.config.max_traverse_nodes;
        let norm = normalize_name(start);
        let mut frontier: Vec<Entity> = match self.ledger.entity(corpus, start).await? {
            Some(e) if access.allows(&e.partition) => vec![e],
            _ => {
                self.ledger
                    .entities_named(corpus, parts, &norm, scope.list.as_deref())
                    .await?
            }
        };
        if let Some(list) = &scope.list {
            let mut kept = Vec::new();
            for mut e in frontier {
                e.aliases = self.ledger.aliases_from(corpus, &e.id, list).await?;
                let named = e.aliases.iter().any(|a| normalize_name(a) == norm);
                if named
                    || !self
                        .ledger
                        .facts_about(corpus, parts, &e.id, 1, Some(list))
                        .await?
                        .is_empty()
                {
                    kept.push(e);
                }
            }
            frontier = kept;
        }
        let mut seen: BTreeSet<String> = frontier.iter().map(|e| e.id.clone()).collect();
        let mut edge_ids = BTreeSet::new();
        out.nodes.extend(frontier.iter().cloned());
        for _ in 0..depth {
            let mut next = Vec::new();
            for e in &frontier {
                let facts = self
                    .ledger
                    .facts_about(corpus, parts, &e.id, fanout + 1, scope.list.as_deref())
                    .await?;
                if facts.len() > fanout {
                    out.truncated = true;
                }
                for f in facts.into_iter().take(fanout) {
                    if !access.allows(&f.partition) {
                        continue;
                    }
                    let Some(f) = self.restricted(&scope, &f).await? else {
                        continue;
                    };
                    let Some(view) = fact_as_of(&f, as_of) else {
                        continue;
                    };
                    if edge_ids.insert(f.id.clone()) {
                        out.edges.push(Edge {
                            fact_id: f.id.clone(),
                            subject: f.subject.clone(),
                            predicate: f.predicate.clone(),
                            object: f.object.clone(),
                            object_entity: f.object_entity.clone(),
                            summary: summary_of(&view.version, view.valid),
                        });
                    }
                    for other in [Some(f.subject.clone()), f.object_entity.clone()]
                        .into_iter()
                        .flatten()
                    {
                        if seen.contains(&other) {
                            continue;
                        }
                        if seen.len() >= max_nodes {
                            out.truncated = true;
                            continue;
                        }
                        if let Some(mut n) = self.ledger.entity(corpus, &other).await?
                            && access.allows(&n.partition)
                        {
                            if let Some(list) = &scope.list {
                                n.aliases = self.ledger.aliases_from(corpus, &n.id, list).await?;
                            }
                            seen.insert(other);
                            out.nodes.push(n.clone());
                            next.push(n);
                        }
                    }
                }
            }
            frontier = next;
        }
        if scope.sources.is_some() {
            let linked: BTreeSet<&str> = out
                .edges
                .iter()
                .flat_map(|e| std::iter::once(e.subject.as_str()).chain(e.object_entity.as_deref()))
                .collect();
            let keep: BTreeSet<String> = linked.into_iter().map(String::from).collect();
            out.nodes.retain(|n| keep.contains(&n.id));
        }
        Ok(out)
    }

    pub async fn index(
        &self,
        corpus: &str,
        access: &Access,
        req: &IndexRequest,
    ) -> Result<IndexView> {
        let scope = self.scope(corpus, access).await?;
        for _ in 0..3 {
            let parts: Vec<(String, i64)> = self
                .ledger
                .partitions(corpus)
                .await?
                .into_iter()
                .filter(|(p, _)| access.allows(p))
                .collect();
            let mut built: Vec<(String, IndexInputs)> = Vec::new();
            for (p, generation) in &parts {
                let inputs = match &scope.list {
                    Some(list) => normalize(
                        self.ledger
                            .index_inputs(corpus, p, Some(list.as_slice()))
                            .await?,
                    ),
                    None => self.partition_index(corpus, p, *generation).await?,
                };
                built.push((p.clone(), inputs));
            }

            let after: Vec<(String, i64)> = self
                .ledger
                .partitions(corpus)
                .await?
                .into_iter()
                .filter(|(p, _)| access.allows(p))
                .collect();
            let consistent = after == parts
                && built
                    .iter()
                    .zip(&parts)
                    .all(|((_, b), (_, g))| b.generation == *g);
            if consistent {
                return Ok(render(
                    corpus,
                    &built,
                    req,
                    self.tokenizer.as_ref(),
                    self.clock.now(),
                ));
            }
        }
        Err(KnowledgeError::Conflict(
            "index kept changing while it was read".into(),
        ))
    }

    async fn partition_index(
        &self,
        corpus: &str,
        partition: &str,
        generation: i64,
    ) -> Result<IndexInputs> {
        if let Some((g, body)) = self.ledger.cached_index(corpus, partition).await?
            && g == generation
            && let Ok(inputs) = serde_json::from_str::<IndexInputs>(&body)
            && inputs.generation == generation
        {
            return Ok(inputs);
        }
        let inputs = normalize(self.ledger.index_inputs(corpus, partition, None).await?);
        let body =
            serde_json::to_string(&inputs).map_err(|e| KnowledgeError::Storage(e.to_string()))?;
        self.ledger
            .store_index(corpus, partition, inputs.generation, &body)
            .await?;
        Ok(inputs)
    }

    pub async fn forget_source(
        &self,
        corpus: &str,
        source_id: &str,
    ) -> Result<Option<ForgetReport>> {
        let now = self.clock.now();
        self.snapshots.forget(corpus);
        self.forget_entity_vectors(corpus);
        let Some(report) = self.ledger.purge_source(corpus, source_id, now).await? else {
            return Ok(None);
        };
        let (vectors_deleted, vectors_deferred) = self
            .clean_projection(corpus, &report, &report.point_ids, now)
            .await?;
        Ok(Some(ForgetReport {
            episodes: report.episodes,
            chunks: report.chunks,
            facts_deleted: report.facts_deleted,
            facts_kept: report.facts_kept,
            vectors_deleted,
            vectors_deferred,
        }))
    }

    pub async fn forget_sources(
        &self,
        corpus: &str,
        partition: Option<&str>,
        source_ids: &[String],
    ) -> Result<Vec<(String, ForgetReport)>> {
        let now = self.clock.now();
        self.snapshots.forget(corpus);
        self.forget_entity_vectors(corpus);
        let purged = self
            .ledger
            .purge_sources(corpus, partition, source_ids, now)
            .await?;
        if purged.is_empty() {
            return Ok(vec![]);
        }
        let erased: BTreeSet<&String> = purged.iter().flat_map(|(_, r)| &r.point_ids).collect();
        let mut by_partition: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (_, r) in &purged {
            by_partition
                .entry(r.partition.clone())
                .or_default()
                .extend(r.point_ids.iter().cloned());
        }
        let mut deferred_partitions = BTreeSet::new();
        for (partition, stale) in &by_partition {
            let one = PurgeReport {
                partition: partition.clone(),
                ..Default::default()
            };
            let (_, deferred) = self.clean_projection(corpus, &one, stale, now).await?;
            if deferred > 0 {
                deferred_partitions.insert(partition.clone());
            }
        }

        let kept = PurgeReport {
            kept_fact_ids: purged
                .iter()
                .flat_map(|(_, r)| &r.kept_fact_ids)
                .filter(|id| !erased.contains(id))
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            ..Default::default()
        };
        self.clean_projection(corpus, &kept, &[], now).await?;
        let projected = self.vectors.is_some();
        Ok(purged
            .into_iter()
            .map(|(id, r)| {
                let points = if projected { r.point_ids.len() } else { 0 };
                let deferred = deferred_partitions.contains(&r.partition);
                let report = ForgetReport {
                    episodes: r.episodes,
                    chunks: r.chunks,
                    facts_deleted: r.facts_deleted,
                    facts_kept: r.facts_kept,
                    vectors_deleted: if deferred { 0 } else { points },
                    vectors_deferred: if deferred { points } else { 0 },
                };
                (id, report)
            })
            .collect())
    }

    pub async fn forget_partition(
        &self,
        corpus: &str,
        partition: Option<&str>,
    ) -> Result<PartitionReport> {
        let mut out = PartitionReport::default();
        self.ledger.drop_operations(corpus, partition).await?;
        loop {
            let ids = self
                .ledger
                .partition_sources(corpus, partition, FORGET_SOURCE_BATCH)
                .await?;
            if ids.is_empty() {
                break;
            }
            for (_, r) in self.forget_sources(corpus, partition, &ids).await? {
                out.sources += 1;
                out.episodes += r.episodes;
                out.chunks += r.chunks;
                out.facts_deleted += r.facts_deleted;
                out.vectors_deleted += r.vectors_deleted;
                out.vectors_deferred += r.vectors_deferred;
            }
        }
        self.ledger.drop_orphan_jobs(corpus).await?;
        Ok(out)
    }

    pub async fn delete_corpus(&self, corpus: &str) -> Result<()> {
        let _t = timing::span("knowledge.delete_corpus").items(1);
        self.snapshots.forget(corpus);
        self.forget_entity_vectors(corpus);
        let parts = self.ledger.delete_corpus(corpus).await?;
        if let Some((index, _)) = &self.vectors {
            for p in parts {
                index
                    .delete_namespace(&self.config.collection, &namespace(corpus, &p))
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn rebuild_projection(&self, corpus: &str) -> Result<usize> {
        let jobs: Vec<NewJob> = self
            .ledger
            .point_ids(corpus)
            .await?
            .into_iter()
            .map(|target| NewJob {
                kind: JobKind::Project,
                target,
                lane: Lane::Bulk,
            })
            .collect();
        self.ledger.enqueue(corpus, &jobs, self.clock.now()).await?;
        Ok(jobs.len())
    }
}

fn retryable(e: &KnowledgeError) -> bool {
    match e {
        KnowledgeError::Provider(p) => p.retryable(),
        KnowledgeError::Vector(_) | KnowledgeError::Storage(_) | KnowledgeError::Conflict(_) => {
            true
        }
        _ => false,
    }
}

pub fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    use chrono::TimeZone;
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0)
        .single()
        .expect("valid date")
}

fn chunk_citation(c: &Chunk, (title, metadata): Label) -> Citation {
    Citation {
        reference: format!("keep:{}", c.id),
        source_id: c.source_id.clone(),
        source_title: title,
        episode_id: c.episode_id.clone(),
        speaker: c.speaker.clone(),
        occurred_at: c.occurred_at,
        char_start: c.char_start,
        char_end: c.char_end,
        quote: c.text.clone(),
        source_metadata: metadata,
    }
}

#[derive(Default)]
struct HitCaches {
    titles: HashMap<String, Label>,
    episodes: HashMap<String, Option<Episode>>,
}

fn decompose_query(query: &str) -> Vec<String> {
    const MAX_FACETS: usize = 3;
    let mut raw: Vec<&str> = Vec::new();
    for part in query.split([';', '?']) {
        for sub in part.split(", and ") {
            for clause in sub.split(" and ") {
                let c = clause.trim();
                if c.len() >= 8 && c.split_whitespace().count() >= 2 {
                    raw.push(c);
                }
            }
        }
    }
    let full_norm = query
        .trim()
        .trim_end_matches(['?', ';'])
        .trim()
        .to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for r in raw {
        let norm = r.to_lowercase();
        if norm != full_norm && seen.insert(norm) {
            out.push(r.to_owned());
            if out.len() >= MAX_FACETS {
                break;
            }
        }
    }
    if out.len() < 2 {
        out.clear();
    }
    out
}

#[derive(Default)]
struct EntityResolveState {
    names: HashMap<String, (String, String)>,
    entity_vecs: Option<Vec<CachedPartitionEntity>>,
}

struct CachedPartitionEntity {
    id: String,
    name: String,
    kind: String,
    vector: Vec<f32>,
}

fn digit_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn alpha_tokens(s: &str) -> BTreeSet<String> {
    s.split(|c: char| !c.is_alphabetic())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 3)
        .collect()
}

fn semantic_entity_compatible(a: &str, b: &str) -> bool {
    let da = digit_tokens(a);
    let db = digit_tokens(b);
    if (!da.is_empty() || !db.is_empty()) && da != db {
        return false;
    }
    let ta = alpha_tokens(a);
    let tb = alpha_tokens(b);
    ta.iter().any(|w| tb.contains(w))
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}

fn chunk_hit_titled(
    tokenizer: &dyn Tokenizer,
    item: &ItemRef,
    score: f32,
    c: &Chunk,
    label: Label,
) -> Hit {
    let text = render_chunk(c);
    Hit {
        item: item.clone(),
        rank: 0,
        score,
        tokens: tokenizer.count(&text),
        text,
        source_id: c.source_id.clone(),
        occurred_at: c.occurred_at,
        fact: None,
        citation: chunk_citation(c, label),
    }
}

#[cfg(test)]
mod retrieval_tests {
    use super::*;
    use crate::profile;
    use async_trait::async_trait;
    use keep_providers::{EmbedResponse, ProviderDescriptor, ProviderError};

    struct FixedEntityEmbedder {
        descriptor: ProviderDescriptor,
    }

    impl FixedEntityEmbedder {
        fn new() -> Self {
            Self {
                descriptor: ProviderDescriptor {
                    provider: "test-semantic".into(),
                    model: "fixed".into(),
                    revision: "1".into(),
                    mock: true,
                },
            }
        }
    }

    #[async_trait]
    impl Embedder for FixedEntityEmbedder {
        fn descriptor(&self) -> &ProviderDescriptor {
            &self.descriptor
        }

        fn dimensions(&self) -> usize {
            3
        }

        async fn embed(
            &self,
            texts: &[String],
        ) -> std::result::Result<EmbedResponse, ProviderError> {
            let vectors = texts
                .iter()
                .map(|t| {
                    let lc = t.to_lowercase();
                    if lc.contains("sarah") {
                        vec![1.0, 0.0, 0.0]
                    } else if lc.contains("northwind") {
                        vec![0.0, 1.0, 0.0]
                    } else {
                        vec![0.0, 0.0, 1.0]
                    }
                })
                .collect();
            Ok(EmbedResponse {
                vectors,
                usage: Default::default(),
            })
        }
    }

    #[tokio::test]
    async fn temporal_boost_and_graph_expand_rank_connected_and_dated_items() {
        let clock = Arc::new(ManualClock::new(day(2026, 6, 15)));
        let cfg = KnowledgeConfig {
            lexical: LexicalMode::Bm25(Bm25Params::default()),
            temporal_boost: true,
            graph_expand: true,
            ..KnowledgeConfig::default()
        };
        let k = profile::in_memory().with_config(cfg).with_clock(clock);
        let src = SourceInput {
            id: "s1".into(),
            partition: "p".into(),
            collection: "notes".into(),
            title: "Team notes".into(),
            kind: SourceKind::Conversation,
            metadata: BTreeMap::new(),
        };
        k.ingest(
            "c",
            src,
            vec![
                EpisodeInput {
                    id: "e1".into(),
                    speaker: "Priya".into(),
                    occurred_at: Some(day(2026, 1, 10)),
                    text: "Priya works at Northwind.".into(),
                },
                EpisodeInput {
                    id: "e2".into(),
                    speaker: "Priya".into(),
                    occurred_at: Some(day(2026, 5, 12)),
                    text: "Priya leads Orion. Priya works at Northwind.".into(),
                },
            ],
        )
        .await
        .unwrap();
        k.run_jobs("c", 10).await.unwrap();

        let mut allowance = EvidenceAllowance::new(4000);
        let res = k
            .search(
                &SearchRequest {
                    corpus: "c".into(),
                    access: Access::to(["p"]),
                    query: "What did Priya work on in May?".into(),
                    as_of: AsOf::default(),
                    limit: 5,
                },
                &mut allowance,
            )
            .await
            .unwrap();
        assert!(!res.hits.is_empty());
        assert_eq!(res.hits[0].occurred_at, Some(day(2026, 5, 12)));
    }

    #[tokio::test]
    async fn semantic_entity_resolution_links_alias_for_same_kind() {
        let cfg = KnowledgeConfig {
            semantic_entity_resolution: true,
            ..KnowledgeConfig::default()
        };
        let k = profile::in_memory()
            .with_config(cfg)
            .with_embedder(Arc::new(FixedEntityEmbedder::new()));
        let src = SourceInput {
            id: "s1".into(),
            partition: "p".into(),
            collection: "notes".into(),
            title: "People".into(),
            kind: SourceKind::Conversation,
            metadata: BTreeMap::new(),
        };
        k.ingest(
            "c",
            src,
            vec![
                EpisodeInput {
                    id: "e1".into(),
                    speaker: "user".into(),
                    occurred_at: Some(day(2026, 5, 1)),
                    text: "Sarah Chen works at Northwind.".into(),
                },
                EpisodeInput {
                    id: "e2".into(),
                    speaker: "user".into(),
                    occurred_at: Some(day(2026, 5, 2)),
                    text: "Dr Sarah leads Orion.".into(),
                },
            ],
        )
        .await
        .unwrap();
        k.run_jobs("c", 10).await.unwrap();

        let hood = k
            .traverse("c", &Access::to(["p"]), "Dr Sarah", 1, 10, AsOf::default())
            .await
            .unwrap();
        assert_eq!(hood.nodes.iter().filter(|n| n.kind == "person").count(), 1);
        assert!(hood.edges.len() >= 2);

        let person = hood.nodes.iter().find(|n| n.kind == "person").unwrap();
        let cache_key = (
            "c".to_owned(),
            person.id.clone(),
            k.vector_digest("ent:Sarah Chen"),
        );
        assert!(
            k.entity_vectors
                .lock()
                .expect("lock")
                .contains_key(&cache_key)
        );
    }

    #[test]
    fn decompose_query_splits_multi_clause_questions() {
        let facets = decompose_query("Where does Priya work and what project does Priya lead?");
        assert_eq!(facets.len(), 2);
        assert_eq!(facets[0], "Where does Priya work");
        assert_eq!(facets[1], "what project does Priya lead");
        assert!(decompose_query("Where does Priya work?").is_empty());
    }

    #[tokio::test]
    async fn verbatim_first_drops_redundant_active_fact_when_chunk_shown() {
        let cfg = KnowledgeConfig {
            lexical: LexicalMode::Bm25(Bm25Params::default()),
            verbatim_first: true,
            ..KnowledgeConfig::default()
        };
        let k = profile::in_memory().with_config(cfg);
        let src = SourceInput {
            id: "s1".into(),
            partition: "p".into(),
            collection: "notes".into(),
            title: "Team".into(),
            kind: SourceKind::Conversation,
            metadata: BTreeMap::new(),
        };
        k.ingest(
            "c",
            src,
            vec![EpisodeInput {
                id: "e1".into(),
                speaker: "Priya".into(),
                occurred_at: Some(day(2026, 5, 1)),
                text: "Priya works at Northwind.".into(),
            }],
        )
        .await
        .unwrap();
        k.run_jobs("c", 10).await.unwrap();

        let mut allowance = EvidenceAllowance::new(4000);
        let res = k
            .search(
                &SearchRequest {
                    corpus: "c".into(),
                    access: Access::to(["p"]),
                    query: "Priya works at Northwind".into(),
                    as_of: AsOf::default(),
                    limit: 5,
                },
                &mut allowance,
            )
            .await
            .unwrap();
        let has_chunk = res.hits.iter().any(|h| matches!(h.item, ItemRef::Chunk(_)));
        let has_fact = res.hits.iter().any(|h| matches!(h.item, ItemRef::Fact(_)));
        assert!(has_chunk);
        assert!(!has_fact);
    }

    #[test]
    fn semantic_entity_guard_blocks_versioned_or_disjoint_names() {
        assert!(!semantic_entity_compatible("Python 3.11", "Python 3.12"));
        assert!(!semantic_entity_compatible(
            "Q1 2025 roadmap",
            "Q2 2025 roadmap"
        ));
        assert!(!semantic_entity_compatible("Alpha", "Beta"));
        assert!(semantic_entity_compatible("Sarah Chen", "Dr Sarah"));
        assert!(semantic_entity_compatible("Acme Corp", "Acme Inc"));
    }

    struct ProbeSpyVectorIndex {
        probe_calls: std::sync::atomic::AtomicUsize,
        ensure_calls: std::sync::atomic::AtomicUsize,
        fail_probe: std::sync::atomic::AtomicBool,
    }

    impl ProbeSpyVectorIndex {
        fn new() -> Self {
            Self {
                probe_calls: std::sync::atomic::AtomicUsize::new(0),
                ensure_calls: std::sync::atomic::AtomicUsize::new(0),
                fail_probe: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl VectorIndex for ProbeSpyVectorIndex {
        fn capabilities(&self) -> keep_store::VectorCapabilities {
            keep_store::VectorCapabilities {
                backend: "spy".into(),
                distance: keep_store::Distance::Cosine,
                max_dimensions: 16,
                read_your_writes: true,
                namespace_filter: true,
                exact_search: true,
            }
        }

        async fn probe(&self) -> std::result::Result<(), keep_store::StoreError> {
            self.probe_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_probe.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(keep_store::StoreError::Backend("down".into()));
            }
            Ok(())
        }

        async fn ensure_collection(
            &self,
            _collection: &str,
            _dimensions: usize,
        ) -> std::result::Result<(), keep_store::StoreError> {
            self.ensure_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn upsert(
            &self,
            _collection: &str,
            _namespace: &str,
            _points: &[VectorPoint],
        ) -> std::result::Result<(), keep_store::StoreError> {
            Ok(())
        }

        async fn search(
            &self,
            _collection: &str,
            _namespace: &str,
            _query: &[f32],
            _k: usize,
        ) -> std::result::Result<Vec<ScoredId>, keep_store::StoreError> {
            Ok(Vec::new())
        }

        async fn delete_namespace(
            &self,
            _collection: &str,
            _namespace: &str,
        ) -> std::result::Result<(), keep_store::StoreError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn probe_vectors_uses_lightweight_probe_without_ensure_collection() {
        let spy = Arc::new(ProbeSpyVectorIndex::new());
        let k = Knowledge::new(
            Arc::new(crate::memory_ledger::MemoryLedger::new()),
            Some((spy.clone(), "spy".into())),
        );

        let res = k.probe_vectors().await.expect("vector index configured");
        assert!(res.is_ok());
        assert_eq!(spy.probe_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            spy.ensure_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        spy.fail_probe
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = k.probe_vectors().await.expect("vector index configured");
        assert!(err.is_err());
        assert_eq!(spy.probe_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            spy.ensure_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }
}
