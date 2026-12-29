use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, anyhow, bail};
use axum::http::HeaderMap;
use chrono::{DateTime, NaiveDate, Utc};
use keep_knowledge::engine::JobRetention;
use keep_knowledge::engine::context::is_lasting;
use keep_knowledge::ledger::MAX_JOB_ATTEMPTS;
use keep_knowledge::memory_ledger::LEASE_SECONDS;
use keep_knowledge::model::{FactStatus, JobCounts, JobState, Lane, digest_hex};
use keep_knowledge::operation::{
    DocumentError, DocumentResult, DocumentState, OperationRef, PageRequest,
};
use keep_knowledge::session_extract::{SessionExtractor, SessionInput, SessionTurn, text_turns};
use keep_knowledge::session_summary::SessionSummarizer;
use keep_knowledge::summary::{StoredSummary, SummaryClaim, SummarySaved, content_digest};
use keep_knowledge::{
    Access, AsOf, ContextRequest as KnowledgeContext, DEFAULT_EVIDENCE_TOKENS, EpisodeInput,
    EvidenceAllowance, IndexRequest, Knowledge, KnowledgeConfig, KnowledgeError,
    MAX_EVIDENCE_TOKENS, SearchRequest, Section, SourceInput, SourceKind, SummaryVersion, profile,
};
use keep_memory::context::{DEFAULT_CONTEXT_TOKENS, LABEL_KNOWLEDGE, MAX_CONTEXT_TOKENS};
use keep_memory::portable::{InstructionPolicy, export_bundle};
use keep_memory::service::FileView;
use keep_memory::{
    ContextBudget, ContextRequest, CreateFile, Edit, Entry, EntryInput, EntryKind, EntryOutcome,
    EntryPatch, FileRef, ForgetSelector, Head, InMemoryJournal, InMemoryLedger, KnowledgeToc,
    ListQuery, MemoryError, MemoryService, MetadataPatch, OpCtx,
};
use keep_providers::{ProviderError, Tokenizer, Usage, tokenizer_for};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::*;
use crate::budget::{BudgetConfig, BudgetPer, EvidenceBudget, Reservation};
use crate::config::{EmbedderKind, ServiceArgs, StorageProfile};
use crate::embedder;
use crate::error::{ApiError, ErrorCode};
use crate::model::ModelSetup;
use crate::scope::{Scope, ScopeArg};
use crate::settings::{
    SQLITE_MIGRATIONS, Settings, check_embedder, database_receipt_key, file_receipt_key,
};
use crate::telemetry::{Metered, Telemetry, ToolCall};

const VECTOR_UPKEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);
const REBUILD_EXTRA_ROUNDS: usize = 50;

pub const DEFAULT_INGEST_JOB_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
const MAX_LIST_PAGE: usize = 100;
const DEFAULT_COLLECTION: &str = "general";

const MAX_SUMMARIZE_EPISODES: usize = 200;
const MAX_SUMMARIZE_CHARS: usize = 200_000;

const WORKER_BATCHES: usize = 200;

pub const WORKER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

const SUMMARY_BUDGET_WAIT: chrono::Duration = chrono::Duration::hours(1);

struct SourceText {
    session: SessionInput,
    digest: String,
}

pub struct ServiceOptions {
    pub defaults: Scope,

    pub agent: Option<String>,
    pub tokenizer: Arc<dyn Tokenizer>,

    pub profile_writes: bool,

    pub receipt_key: Option<Vec<u8>>,

    pub log_calls: bool,

    pub evidence_budget: Option<BudgetConfig>,

    pub model: Option<ModelSetup>,

    pub ingest_job_budget: std::time::Duration,

    pub job_pause: std::time::Duration,

    pub job_retention: JobRetention,

    pub auto_curate: bool,

    pub telemetry: Option<Arc<Telemetry>>,
}

fn seconds(d: std::time::Duration) -> chrono::Duration {
    chrono::Duration::seconds(d.as_secs() as i64)
}

fn source_not_found(id: &str) -> ApiError {
    ApiError::not_found(format!("source {id:?}"))
}

fn model_error(e: ProviderError) -> ApiError {
    match e {
        ProviderError::BudgetExhausted { .. } => {
            ApiError::new(ErrorCode::BudgetExceeded, format!("model budget: {e}"))
                .with_reason("MODEL_BUDGET_EXHAUSTED")
        }
        e => ApiError::new(ErrorCode::Unavailable, format!("model call failed: {e}"))
            .with_reason("PROVIDER"),
    }
}

fn check_summary_size(session: &SessionInput) -> Result<(), ApiError> {
    let chars: usize = session.turns.iter().map(|t| t.text.chars().count()).sum();
    if chars > MAX_SUMMARIZE_CHARS {
        return Err(ApiError::new(
            ErrorCode::LimitExceeded,
            format!("{chars} characters to summarize; the limit is {MAX_SUMMARIZE_CHARS}"),
        )
        .with_reason("SUMMARIZE_TOO_LARGE"));
    }
    if session.turns.iter().all(|t| t.text.trim().is_empty()) {
        return Err(ApiError::invalid("nothing to summarize: the text is empty"));
    }
    Ok(())
}

impl ServiceOptions {
    pub fn new(defaults: Scope) -> Self {
        Self {
            defaults,
            agent: None,
            tokenizer: Arc::new(keep_providers::ApproxTokenizer),
            profile_writes: true,
            receipt_key: None,
            log_calls: false,
            evidence_budget: None,
            model: None,
            ingest_job_budget: DEFAULT_INGEST_JOB_BUDGET,
            job_pause: std::time::Duration::ZERO,
            job_retention: JobRetention::default(),
            auto_curate: false,
            telemetry: None,
        }
    }
}

async fn open_sqlite(args: &ServiceArgs) -> anyhow::Result<(MemoryService, Knowledge, Settings)> {
    let migrations = [
        keep_ledger::SQLITE_MIGRATIONS,
        keep_knowledge::sqlite_ledger::SQLITE_MIGRATIONS,
        SQLITE_MIGRATIONS,
    ]
    .concat();
    let db = keep_sqlite::Db::open(&args.sqlite_file()?, &migrations)?;
    let memory = MemoryService::new(
        Arc::new(keep_ledger::SqliteMemoryLedger::new(db.clone())),
        Arc::new(keep_ledger::SqliteErasureJournal::new(db.clone())),
    );
    let knowledge = profile::sqlite(db.clone())
        .await
        .context("opening Knowledge")?;
    Ok((memory, knowledge, Settings::Sqlite(db)))
}

async fn open_postgres(args: &ServiceArgs) -> anyhow::Result<(MemoryService, Knowledge, Settings)> {
    let url = args
        .postgres_url
        .as_deref()
        .context("KEEP_POSTGRES_URL (or --postgres-url) is required for this storage profile")?;
    let with_ca;
    let url = match &args.postgres_ca {
        Some(ca) => {
            with_ca = with_root_cert(url, ca);
            with_ca.as_str()
        }
        None => url,
    };

    keep_postgres::connect::target(url).map_err(|e| anyhow!("KEEP_POSTGRES_URL: {e}"))?;
    let schema = args.postgres_schema.as_deref();
    let ledger = keep_ledger::PgMemoryLedger::connect_in_schema(url, schema)
        .await
        .context("connecting the Memory ledger")?;
    let journal = keep_ledger::PgErasureJournal::connect(url, schema, false)
        .await
        .context("connecting the Memory erasure journal")?;
    let memory = MemoryService::new(Arc::new(ledger), Arc::new(journal));
    let kurl = match schema {
        Some(s) => in_schema(url, s),
        None => url.to_owned(),
    };
    let knowledge = match args.storage {
        StorageProfile::PostgresVector => profile::postgres_vector(&kurl).await,
        StorageProfile::PostgresQdrant => {
            let Some(q) = args.qdrant_url.as_deref() else {
                bail!("KEEP_QDRANT_URL (or --qdrant-url) is required for postgres-qdrant");
            };
            let ca = match &args.qdrant_ca {
                Some(path) => Some(
                    std::fs::read(path)
                        .with_context(|| format!("reading KEEP_QDRANT_CA {}", path.display()))?,
                ),
                None => None,
            };
            warn_plaintext_qdrant(q);
            profile::postgres_qdrant_with_ca(&kurl, q, args.qdrant_api_key.clone(), ca.as_deref())
                .await
        }
        StorageProfile::InMemory | StorageProfile::Sqlite => {
            unreachable!("not a Postgres profile")
        }
    }
    .context("connecting Knowledge")?;
    let settings = Settings::connect(&kurl, schema).await?;
    Ok((memory, knowledge, settings))
}

pub struct KeepService {
    memory: MemoryService,
    knowledge: Knowledge,
    tokenizer: Arc<dyn Tokenizer>,
    defaults: Scope,
    agent: Option<String>,
    profile_writes: bool,
    log_calls: bool,
    storage: &'static str,
    budget: Option<EvidenceBudget>,
    model: Option<ModelSetup>,
    summarizer: Option<SessionSummarizer>,
    ingest_job_budget: std::time::Duration,
    auto_curate: bool,
    pending_curations: tokio::sync::Mutex<BTreeMap<(String, String), (Scope, Lane)>>,
    telemetry: Option<Arc<Telemetry>>,
}

impl KeepService {
    pub fn new(
        memory: MemoryService,
        knowledge: Knowledge,
        storage: &'static str,
        mut opts: ServiceOptions,
    ) -> Self {
        if let (Some(t), Some(m)) = (&opts.telemetry, &mut opts.model) {
            m.chat = Arc::new(Metered::new(m.chat.clone(), t.clone()));
        }
        let memory = match opts.receipt_key {
            Some(k) => memory.with_receipt_key(k),
            None => memory,
        };
        let mut knowledge = knowledge
            .with_tokenizer(opts.tokenizer.clone())
            .with_job_pause(opts.job_pause)
            .with_job_retention(opts.job_retention);
        let mut summarizer = None;
        if let Some(m) = &opts.model {
            if m.extraction {
                let sx =
                    SessionExtractor::new(Some(m.chat.clone()), m.id.clone(), None, m.reply_tokens);
                knowledge = knowledge.with_session_extractor(Arc::new(sx), m.concurrency);
            }
            if let Some(quiet) = m.summary_quiet {
                knowledge = knowledge.with_summaries_after(seconds(quiet));
            }
            summarizer = Some(
                SessionSummarizer::new(Some(m.chat.clone()), m.id.clone(), None, m.reply_tokens)
                    .for_documents(),
            );
        }
        Self {
            memory,
            knowledge,
            tokenizer: opts.tokenizer,
            defaults: opts.defaults,
            agent: opts.agent,
            profile_writes: opts.profile_writes,
            log_calls: opts.log_calls,
            storage,
            budget: opts.evidence_budget.map(EvidenceBudget::new),
            model: opts.model,
            summarizer,
            ingest_job_budget: opts.ingest_job_budget,
            auto_curate: opts.auto_curate,
            pending_curations: tokio::sync::Mutex::new(BTreeMap::new()),
            telemetry: opts.telemetry,
        }
    }

    pub fn in_memory(opts: ServiceOptions) -> Self {
        let memory = MemoryService::new(
            Arc::new(InMemoryLedger::new()),
            Arc::new(InMemoryJournal::new()),
        );
        Self::new(
            memory,
            profile::in_memory(),
            StorageProfile::InMemory.as_str(),
            opts,
        )
    }

    pub async fn open(args: &ServiceArgs) -> anyhow::Result<Self> {
        Self::open_with(args, None).await
    }

    pub async fn open_with(
        args: &ServiceArgs,
        telemetry: Option<Arc<Telemetry>>,
    ) -> anyhow::Result<Self> {
        let tokenizer = tokenizer_for(&args.tokenizer)
            .ok_or_else(|| anyhow!("unknown tokenizer {:?}", args.tokenizer))?;
        let defaults = Scope::new(args.user.clone(), args.project.clone())
            .map_err(|e| anyhow!("default scope: {}", e.message))?;
        let mut opts = ServiceOptions {
            defaults,
            agent: args.agent.clone(),
            tokenizer,
            profile_writes: !args.no_profile_writes,
            receipt_key: std::env::var("KEEP_RECEIPT_KEY")
                .ok()
                .filter(|k| !k.is_empty())
                .map(String::into_bytes),
            log_calls: true,
            evidence_budget: args.evidence_budget()?,
            model: args.model.build()?,
            ingest_job_budget: std::time::Duration::from_millis(args.ingest_job_budget_ms),
            job_pause: std::time::Duration::from_millis(args.job_pause_ms),
            job_retention: args.job_retention(),
            auto_curate: args.auto_curate,
            telemetry,
        };
        let config = KnowledgeConfig {
            collection: args.collection.clone(),
            lexical: args.lexical_mode(),
            temporal_boost: true,
            graph_expand: true,
            semantic_entity_resolution: args.embedder_kind() != EmbedderKind::Hash,
            query_decompose: true,
            verbatim_first: true,
            ..KnowledgeConfig::default()
        };

        let record = embedder::record(args)?;
        let reranker = embedder::load_reranker(args).await?;
        if args.storage == StorageProfile::InMemory {
            let embedder = embedder::load(args).await?;
            if opts.receipt_key.is_none() {
                opts.receipt_key = match args.data_dir() {
                    Ok(dir) => Some(file_receipt_key(&dir.join("receipt.key"))?),
                    Err(e) => {
                        eprintln!("keep: warning: {e}; receipts use a key for this process only");
                        None
                    }
                };
            }
            let svc = Self::in_memory(opts);
            let mut knowledge = svc
                .knowledge
                .with_config(config)
                .with_embedder(embedder)
                .with_relevance_cutoff(args.relevance_cutoff);
            if let Some(r) = reranker {
                knowledge = knowledge.with_reranker(r, args.reranker_top_n);
            }
            return Ok(Self { knowledge, ..svc });
        }
        let (memory, knowledge, settings) = match args.storage {
            StorageProfile::Sqlite => open_sqlite(args).await?,
            _ => open_postgres(args).await?,
        };
        let knowledge = knowledge.with_config(config);
        check_embedder(&settings, knowledge.vectors(), &args.collection, &record).await?;
        if opts.receipt_key.is_none() {
            opts.receipt_key = Some(database_receipt_key(&settings).await?);
        }
        let embedder = embedder::load(args).await?;
        let mut knowledge = knowledge
            .with_embedder(embedder)
            .with_relevance_cutoff(args.relevance_cutoff);
        if let Some(r) = reranker {
            knowledge = knowledge.with_reranker(r, args.reranker_top_n);
        }
        Ok(Self::new(memory, knowledge, args.storage.as_str(), opts))
    }

    pub fn defaults(&self) -> &Scope {
        &self.defaults
    }

    pub fn info(&self) -> Value {
        json!({
            "name": "keep",
            "version": env!("CARGO_PKG_VERSION"),
            "storage": self.storage,
            "tokenizer": self.tokenizer.id(),
            "embeddings": self.knowledge.method(),
            "defaultScope": self.defaults,
            "model": self.model.as_ref().map(ModelSetup::info),
        })
    }

    pub async fn readiness(&self) -> (bool, Value) {
        let ledger = self.knowledge.probe_ledger().await.is_ok();
        let vectors = match self.knowledge.probe_vectors().await {
            None => "none",
            Some(Ok(())) => "ok",
            Some(Err(_)) => "degraded",
        };
        let mut info = self.info();
        info["status"] = json!(if ledger { "ready" } else { "unavailable" });
        info["checks"] = json!({
            "ledger": if ledger { "ok" } else { "unavailable" },
            "vectors": vectors,
        });
        (ledger, info)
    }

    pub async fn run_due_jobs(&self) -> Result<keep_knowledge::engine::JobRun, ApiError> {
        let run = self.knowledge.run_due_jobs(WORKER_BATCHES).await?;
        if self.auto_curate && self.profile_writes {
            let drained = self.drain_pending_curations().await;
            if drained == 0 && run.succeeded > 0 {
                let _ = self.reconcile_learned_facts(&self.defaults).await;
            }
        }
        Ok(run)
    }

    async fn curate_later(&self, scope: &Scope, lane: Lane) {
        let mut pending = self.pending_curations.lock().await;
        let entry = pending
            .entry((scope.corpus(), scope.partition()))
            .or_insert_with(|| (scope.clone(), lane));
        entry.1 = entry.1.min(lane);
    }

    async fn drain_pending_curations(&self) -> usize {
        let pending = std::mem::take(&mut *self.pending_curations.lock().await);
        let count = pending.len();
        for ((corpus, partition), (scope, lane)) in pending {
            let done = matches!(
                self.knowledge
                    .has_jobs(&corpus, &partition, &[JobState::Pending])
                    .await,
                Ok(false)
            );
            if done || lane == Lane::Interactive {
                let _ = self.reconcile_learned_facts(&scope).await;
            }
            if !done {
                self.curate_later(&scope, lane).await;
            }
        }
        count
    }

    pub fn spawn_worker(
        self: &Arc<Self>,
        every: std::time::Duration,
    ) -> tokio::task::JoinHandle<()> {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            tokio::join!(
                service.job_loop(every),
                service.summary_loop(every),
                service.vector_upkeep_loop()
            );
        })
    }

    async fn job_loop(&self, every: std::time::Duration) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tick.tick().await;
            match self.run_due_jobs().await {
                Ok(_) if failing => {
                    failing = false;
                    eprintln!("keep: background jobs running again");
                }
                Ok(_) => {}
                Err(e) if !failing => {
                    failing = true;
                    eprintln!("keep: background jobs paused: {}", e.code.as_str());
                }
                Err(_) => {}
            }
        }
    }

    async fn vector_upkeep_loop(&self) {
        let mut tick = tokio::time::interval(VECTOR_UPKEEP_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tick.tick().await;
            match self.knowledge.maintain_vectors().await {
                Ok(()) if failing => {
                    failing = false;
                    eprintln!("keep: vector index upkeep running again");
                }
                Ok(()) => {}
                Err(_) if !failing => {
                    failing = true;
                    eprintln!("keep: vector index upkeep paused, searches still work");
                }
                Err(_) => {}
            }
        }
    }

    async fn summary_loop(&self, every: std::time::Duration) {
        let (Some(summarizer), Some(model)) = (&self.summarizer, &self.model) else {
            return;
        };
        let Some(quiet) = model.summary_quiet else {
            return;
        };
        let mut tick = tokio::time::interval(every.min(quiet / 4));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tick.tick().await;
            loop {
                match self.summarize_next(summarizer, model, seconds(quiet)).await {
                    Ok(true) if failing => {
                        failing = false;
                        eprintln!("keep: automatic summaries running again");
                    }
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        if !failing {
                            failing = true;
                            let why = e.reason.as_deref().unwrap_or(e.code.as_str());
                            eprintln!("keep: automatic summaries paused: {why}");
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn summarize_next(
        &self,
        summarizer: &SessionSummarizer,
        model: &ModelSetup,
        quiet: chrono::Duration,
    ) -> Result<bool, ApiError> {
        let ledger = self.knowledge.ledger();
        let lease = seconds(model.timeout) + chrono::Duration::seconds(LEASE_SECONDS);
        let Some(claim) = ledger.claim_summary(self.knowledge.now(), lease).await? else {
            return Ok(false);
        };
        let SummaryClaim {
            corpus, source_id, ..
        } = &claim;
        let text = match self.source_text(corpus, source_id).await {
            Ok(text) if check_summary_size(&text.session).is_ok() => text,
            Err(e) if e.code == ErrorCode::Unavailable => return Err(e),
            _ => {
                ledger.finish_summary(&claim).await?;
                return Ok(true);
            }
        };
        let stored = self
            .stored_summary(corpus, source_id, &text.digest, summarizer, model)
            .await?;
        if stored.is_some() {
            ledger.finish_summary(&claim).await?;
            return Ok(true);
        }
        let written = match summarizer.summarize(&text.session).await {
            Ok(s) if s.text.is_empty() => Err(ProviderError::Malformed {
                message: "the summary is empty".into(),
            }),
            other => other,
        };
        let now = self.knowledge.now();
        match written {
            Ok(s) => {
                let summary = self.summary_record(s.text, text.digest, summarizer, model);
                match ledger.save_summary(corpus, source_id, &summary).await? {
                    SummarySaved::Changed => {
                        ledger.postpone_summary(&claim, now + quiet, 0).await?;
                    }
                    _ => ledger.finish_summary(&claim).await?,
                }
                Ok(true)
            }
            Err(e) => {
                let attempts = claim.attempts + 1;
                if matches!(e, ProviderError::BudgetExhausted { .. }) {
                    ledger
                        .postpone_summary(&claim, now + SUMMARY_BUDGET_WAIT, claim.attempts)
                        .await?;
                } else if attempts >= MAX_JOB_ATTEMPTS {
                    ledger.finish_summary(&claim).await?;
                } else {
                    ledger
                        .postpone_summary(&claim, now + quiet * attempts, attempts)
                        .await?;
                }
                Err(model_error(e))
            }
        }
    }

    async fn stored_summary(
        &self,
        corpus: &str,
        source_id: &str,
        digest: &str,
        summarizer: &SessionSummarizer,
        model: &ModelSetup,
    ) -> Result<Option<String>, ApiError> {
        let stored = self.knowledge.ledger().summary(corpus, source_id).await?;
        Ok(stored
            .filter(|s| {
                s.digest == digest
                    && s.model == model.id
                    && s.prompt_version == summarizer.prompt_version()
            })
            .map(|s| s.text))
    }

    fn summary_version(&self) -> Option<SummaryVersion> {
        let (summarizer, model) = (self.summarizer.as_ref()?, self.model.as_ref()?);
        Some(SummaryVersion {
            model: model.id.clone(),
            prompt_version: summarizer.prompt_version().into(),
        })
    }

    fn summary_record(
        &self,
        text: String,
        digest: String,
        summarizer: &SessionSummarizer,
        model: &ModelSetup,
    ) -> StoredSummary {
        StoredSummary {
            text,
            model: model.id.clone(),
            prompt_version: summarizer.prompt_version().into(),
            digest,
            created_at: self.knowledge.now(),
        }
    }

    pub fn telemetry(&self) -> Option<&Arc<Telemetry>> {
        self.telemetry.as_ref()
    }

    pub fn spawn_job_metrics(self: &Arc<Self>, every: std::time::Duration) {
        let Some(telemetry) = self.telemetry.clone() else {
            return;
        };
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                telemetry.jobs(service.knowledge.job_queue().await.ok());
            }
        });
    }

    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, ApiError> {
        self.call_as(tool, args, "local", None).await
    }

    pub async fn call_as(
        &self,
        tool: &str,
        args: Value,
        token: &str,
        session: Option<&str>,
    ) -> Result<Value, ApiError> {
        self.call_traced(tool, args, token, session, None).await
    }

    pub async fn call_traced(
        &self,
        tool: &str,
        args: Value,
        token: &str,
        session: Option<&str>,
        headers: Option<&HeaderMap>,
    ) -> Result<Value, ApiError> {
        let label = crate::api::tool(tool).map_or("unknown", |t| t.name);
        let call = ToolCall::start(self.telemetry.clone(), label, headers, self.log_calls);
        let args = if args.is_null() { json!({}) } else { args };
        let caller = match self.budget.as_ref().map(|b| b.config().per) {
            Some(BudgetPer::Session) => format!("{token}/{}", session.unwrap_or("-")),
            _ => token.to_owned(),
        };
        let work = self.dispatch(tool, args, &caller);
        let out = opentelemetry::trace::FutureExt::with_context(work, call.context()).await;
        match &out {
            Ok(_) => call.finish("ok", false),
            Err(e) => call.finish(e.code.as_str(), e.code.http_status() >= 500),
        }
        out
    }

    async fn dispatch(&self, tool: &str, args: Value, caller: &str) -> Result<Value, ApiError> {
        match tool {
            "memory_context" => self.memory_context(parse(args)?).await,
            "memory_list" => self.memory_list(parse(args)?).await,
            "memory_read" => self.memory_read(parse(args)?).await,
            "memory_write" => self.memory_write(parse(args)?).await,
            "memory_entry_add" => self.memory_entry_add(parse(args)?).await,
            "memory_entry_list" => self.memory_entry_list(parse(args)?).await,
            "memory_entry_update" => self.memory_entry_update(parse(args)?).await,
            "memory_entry_remove" => self.memory_entry_remove(parse(args)?).await,
            "memory_history" => self.memory_history(parse(args)?).await,
            "memory_undo" => self.memory_undo(parse(args)?).await,
            "memory_update_metadata" => self.memory_update_metadata(parse(args)?).await,
            "memory_delete" => self.memory_delete(parse(args)?).await,
            "memory_restore" => self.memory_restore(parse(args)?).await,
            "memory_forget" => self.memory_forget(parse(args)?).await,
            "memory_export" => self.memory_export(parse(args)?).await,
            "knowledge_ingest" => self.knowledge_ingest(parse(args)?).await,
            "knowledge_ingest_batch" => self.knowledge_ingest_batch(parse(args)?).await,
            "knowledge_operation" => self.knowledge_operation(parse(args)?).await,
            "knowledge_search" => self.knowledge_search(parse(args)?, caller).await,
            "knowledge_context" => self.knowledge_context(parse(args)?, caller).await,
            "knowledge_fetch" => self.knowledge_fetch(parse(args)?, caller).await,
            "knowledge_index" => self.knowledge_index(parse(args)?).await,
            "knowledge_cite" => self.knowledge_cite(parse(args)?).await,
            "knowledge_traverse" => self.knowledge_traverse(parse(args)?).await,
            "knowledge_rebuild_projection" => self.knowledge_rebuild_projection(parse(args)?).await,
            "knowledge_status" => self.knowledge_status(parse(args)?).await,
            "knowledge_summarize" => self.knowledge_summarize(parse(args)?).await,
            "knowledge_forget_source" => self.knowledge_forget_source(parse(args)?).await,
            "knowledge_forget_sources" => self.knowledge_forget_sources(parse(args)?).await,
            "scope_delete" => self.scope_delete(parse(args)?).await,
            _ => Err(unknown_tool(tool)),
        }
    }

    pub async fn memory_context(&self, req: MemoryContextReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let total = req.budget_tokens.unwrap_or(DEFAULT_CONTEXT_TOKENS);
        if total == 0 {
            return Err(ApiError::invalid("budget_tokens must be at least 1"));
        }
        if total > MAX_CONTEXT_TOKENS {
            return Err(budget_cap("budget_tokens", total, MAX_CONTEXT_TOKENS));
        }
        let budget = ContextBudget::for_total(total)?;
        let mut notes = Vec::new();
        let toc = if req.include_knowledge.unwrap_or(true) {
            match self.toc_for_slot(&scope, budget.knowledge).await {
                Ok(t) => t,
                Err(e) => {
                    notes.push(format!(
                        "knowledge contents unavailable: {}",
                        e.code.as_str()
                    ));
                    None
                }
            }
        } else {
            None
        };
        let has_toc = toc.is_some();
        let toc_fn = move |_: usize| toc.clone();
        let request = ContextRequest {
            budget,
            query: req.query,
            referenced_paths: req.referenced_paths,
            knowledge: has_toc.then_some(&toc_fn as &dyn KnowledgeToc),
            ..ContextRequest::default()
        };
        let personal = scope.project.is_some() && req.include_personal.unwrap_or(true);
        let mut block = if personal {
            let mine = self.tree(&Scope::new(scope.user.clone(), None)?).await?;
            self.memory
                .context_layers(
                    &[(&tree, "project"), (&mine, "personal")],
                    &request,
                    self.tokenizer.as_ref(),
                )
                .await?
        } else {
            self.memory
                .context(&tree, &request, self.tokenizer.as_ref())
                .await?
        };
        block.notes.extend(notes);
        let mut out = to_value(&block);
        out["scope"] = json!(scope.label());
        Ok(out)
    }

    pub async fn memory_list(&self, req: MemoryListReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let limit = req.limit.unwrap_or(MAX_LIST_PAGE);
        if limit == 0 || limit > MAX_LIST_PAGE {
            return Err(ApiError::invalid(format!(
                "limit must be between 1 and {MAX_LIST_PAGE}"
            )));
        }
        let query = ListQuery {
            category: req.category.map(|c| (!c.is_empty()).then_some(c)),
            after: req.after,
            limit,
            include_trashed: req.include_trashed,
        };
        let page = self.memory.list(&tree, &query).await?;
        let record = self.memory.tree(&tree).await?;
        let files: Vec<Value> = page
            .files
            .iter()
            .map(|f| {
                json!({
                    "memoryId": f.memory_id,
                    "path": f.meta.path,
                    "category": f.meta.category_id,
                    "displayName": f.meta.display_name,
                    "description": f.meta.description,
                    "revisionId": f.head_revision_id,
                    "version": f.version,
                    "sizeBytes": f.size_bytes,
                    "updatedAt": f.updated_at,
                    "trashed": f.deleted_at.is_some(),
                })
            })
            .collect();

        let mut categories = record.categories.clone();
        categories.sort_by_key(|c| c.sort_order);
        let mut tree_md = String::new();
        for c in &categories {
            let in_cat: Vec<_> = page
                .files
                .iter()
                .filter(|f| f.meta.category_id == c.id)
                .collect();
            if in_cat.is_empty() {
                continue;
            }
            tree_md.push_str(&format!("- {}\n", c.display_name));
            for f in in_cat {
                tree_md.push_str(&format!("  - {}", f.meta.path));
                if !f.meta.description.is_empty() {
                    tree_md.push_str(&format!(": {}", f.meta.description));
                }
                if f.deleted_at.is_some() {
                    tree_md.push_str(" (trashed)");
                }
                tree_md.push('\n');
            }
        }
        Ok(json!({
            "scope": scope.label(),
            "treeRevision": page.tree_revision,
            "total": page.total,
            "nextAfter": page.next_after,
            "tree": tree_md,
            "files": files,
        }))
    }

    pub async fn memory_read(&self, req: MemoryReadReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, false).await?;
        let view = self.memory.view(&tree, &id).await?;
        let head = view.head();
        let revision = match &req.revision_id {
            Some(r) => self.memory.view_revision(&tree, &id, r).await?,
            None => view.revision,
        };
        let mut out = json!({
            "scope": scope.label(),
            "memoryId": id,
            "path": revision.meta.path,
            "category": view.file.meta.category_id,
            "description": view.file.meta.description,
            "revisionId": revision.revision_id,
            "version": revision.version,
            "isHead": revision.revision_id == head.revision_id,
            "head": head_json(&head),
            "updatedAt": view.file.updated_at,
            "text": revision.text(),
        });
        let now = Utc::now();
        if req.include_entries {
            out["entries"] = revision
                .entries
                .iter()
                .map(|e| {
                    let mut v = entry_json(e, now);
                    v["text"] = json!(e.text);
                    v
                })
                .collect();
        }
        let expired = revision
            .entries
            .iter()
            .filter(|e| e.annotation.expired(now))
            .count();
        if expired > 0 {
            out["expiredEntries"] = json!(expired);
        }
        Ok(out)
    }

    pub async fn memory_write(&self, req: MemoryWriteReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let edit: Edit = match (req.text, req.edit) {
            (Some(text), None) => Edit::Write { text },
            (None, Some(e)) => e.into(),
            _ => return Err(ApiError::invalid("give exactly one of text or edit")),
        };
        let ctx = self.ctx(&scope, req.idempotency_key);
        let existing = match self.memory.view_by_path(&tree, &req.path).await {
            Ok(v) => Some(v),
            Err(MemoryError::NotFound { .. }) => None,
            Err(e) => return Err(e.into()),
        };
        let (out, created) = match (existing, req.expected_revision_id) {
            (None, Some(_)) => {
                return Err(ApiError::conflict(format!(
                    "there is no file at {} any more; it was moved, deleted or never existed",
                    req.path
                ))
                .with_reason("FILE_MISSING"));
            }
            (existing, None) => {
                let Edit::Write { text } = edit else {
                    return Err(match existing {
                        Some(v) => exists_conflict(&req.path, &v),
                        None => ApiError::not_found(format!("no file at {} to edit", req.path))
                            .with_reason("NOT_FOUND"),
                    });
                };
                let mut create = CreateFile::new(&req.path, text);
                if let Some(d) = req.description {
                    create = create.describe(d);
                }

                match self.memory.create(&ctx, &tree, &create).await {
                    Ok(out) => (out, true),
                    Err(MemoryError::PathExists(_)) => {
                        let v = self.memory.view_by_path(&tree, &req.path).await?;
                        return Err(exists_conflict(&req.path, &v));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            (Some(view), Some(expected)) => {
                let head = self.expected_head(&tree, &view, &expected).await?;
                let id = &view.file.memory_id;
                let out = if req.merge {
                    self.memory
                        .edit_merging(&ctx, &tree, id, &head, &edit)
                        .await?
                } else {
                    self.memory.edit(&ctx, &tree, id, &head, &edit).await?
                };
                (out, false)
            }
        };
        let mut v = to_value(&out);
        v["scope"] = json!(scope.label());
        v["path"] = json!(req.path);
        v["created"] = json!(created && !out.replayed);
        v["revisionId"] = json!(out.head.revision_id);
        Ok(v)
    }

    pub async fn memory_entry_add(&self, req: MemoryEntryAddReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let file = file_ref(&req)?;
        let tree = self.tree(&scope).await?;
        let input = EntryInput {
            text: req.text,
            kind: req.kind,
            fields: req.fields,
            sources: req.sources,
            expires_at: parse_time_opt("expires_at", req.expires_at.as_deref())?,
            keep_newest: req.keep_newest,
            description: req.description,
        };
        let ctx = self.ctx(&scope, req.idempotency_key);
        let out = self.memory.add_entry(&ctx, &tree, &file, &input).await?;
        let mut v = entry_write_json(&scope, &out);
        v["created"] = json!(out.change.created && !out.write.replayed);
        v["merged"] = json!(out.change.merged);
        v["droppedSources"] = json!(out.change.dropped_sources);
        v["trimmed"] = json!(out.change.trimmed);
        v["expired"] = json!(out.change.expired);
        Ok(v)
    }

    pub async fn memory_entry_list(&self, req: MemoryEntryListReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, false).await?;
        let view = self.memory.view(&tree, &id).await?;
        let now = Utc::now();
        let mut entries: Vec<(usize, &Entry)> = view
            .revision
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == EntryKind::Bullet)
            .filter(|(_, e)| req.kind.is_none() || e.annotation.kind == req.kind)
            .collect();
        let expired = entries
            .iter()
            .filter(|(_, e)| e.annotation.expired(now))
            .count();
        entries.retain(|(_, e)| req.include_expired || !e.annotation.expired(now));
        entries.sort_by_key(|(i, e)| std::cmp::Reverse((e.updated_at, *i)));
        Ok(json!({
            "scope": scope.label(),
            "memoryId": id,
            "path": view.file.meta.path,
            "revisionId": view.file.head_revision_id,
            "entries": entries.iter().map(|(_, e)| entry_json(e, now)).collect::<Vec<_>>(),
            "expired": expired,
        }))
    }

    pub async fn memory_entry_update(&self, req: MemoryEntryUpdateReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let file = file_ref(&req)?;
        let tree = self.tree(&scope).await?;
        let patch = EntryPatch {
            text: req.text,
            kind: req.kind,
            fields: req.fields,
            sources: req.sources,
            expires_at: match req.expires_at.as_deref() {
                None => None,
                Some("") => Some(None),
                Some(t) => Some(Some(parse_time("expires_at", t)?)),
            },
        };
        let expected = req.expected_revision_id.as_deref();
        let out = self
            .memory
            .update_entry(
                &self.ctx(&scope, None),
                &tree,
                &file,
                expected,
                &req.entry_id,
                &patch,
            )
            .await?;
        Ok(entry_write_json(&scope, &out))
    }

    pub async fn memory_entry_remove(&self, req: MemoryEntryRemoveReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let file = file_ref(&req)?;
        let tree = self.tree(&scope).await?;
        let expected = req.expected_revision_id.as_deref();
        let out = self
            .memory
            .remove_entries(
                &self.ctx(&scope, None),
                &tree,
                &file,
                expected,
                &req.entry_ids,
            )
            .await?;
        let mut v = entry_write_json(&scope, &out);
        v["removed"] = json!(out.change.removed);
        Ok(v)
    }

    pub async fn memory_history(&self, req: MemoryHistoryReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, true).await?;
        let revisions = self.memory.history(&tree, &id).await?;
        Ok(json!({ "scope": scope.label(), "memoryId": id, "revisions": revisions }))
    }

    pub async fn memory_undo(&self, req: MemoryUndoReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, false).await?;
        let view = self.memory.view(&tree, &id).await?;
        let head = self
            .expected_head(&tree, &view, &req.expected_revision_id)
            .await?;
        let ctx = self.ctx(&scope, None);
        let out = self
            .memory
            .undo(&ctx, &tree, &id, &head, req.target_revision_id.as_deref())
            .await?;
        Ok(write_json(&scope, &out))
    }

    pub async fn memory_update_metadata(
        &self,
        req: MemoryUpdateMetadataReq,
    ) -> Result<Value, ApiError> {
        if req.description.is_none() && req.display_name.is_none() {
            return Err(ApiError::invalid(
                "give a description or a display_name to change",
            ));
        }
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, false).await?;
        let view = self.memory.view(&tree, &id).await?;
        let head = self
            .expected_head(&tree, &view, &req.expected_revision_id)
            .await?;
        let ctx = self.ctx(&scope, None);
        let patch = MetadataPatch {
            description: req.description,
            display_name: req.display_name,
            entry_mode: None,
        };
        let out = self
            .memory
            .update_metadata(&ctx, &tree, &id, &head, &patch)
            .await?;
        let view = self.memory.view(&tree, &id).await?;
        let mut v = write_json(&scope, &out);
        v["path"] = json!(view.file.meta.path);
        v["description"] = json!(view.file.meta.description);
        v["displayName"] = json!(view.file.meta.display_name);
        Ok(v)
    }

    pub async fn memory_delete(&self, req: MemoryDeleteReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, false).await?;
        let view = self.memory.view(&tree, &id).await?;
        let head = self
            .expected_head(&tree, &view, &req.expected_revision_id)
            .await?;
        let ctx = self.ctx(&scope, None);
        let out = self.memory.delete(&ctx, &tree, &id, &head).await?;
        Ok(write_json(&scope, &out))
    }

    pub async fn memory_restore(&self, req: MemoryRestoreReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let id = self.resolve(&tree, &req, true).await?;
        let ctx = self.ctx(&scope, None);
        let out = self.memory.restore(&ctx, &tree, &id).await?;
        Ok(write_json(&scope, &out))
    }

    pub async fn memory_export(&self, req: MemoryExportReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let policy = match req.instruction_files.as_deref() {
            None | Some("refuse") => InstructionPolicy::Refuse,
            Some("skip") => InstructionPolicy::Skip,
            Some("allow_marked") => InstructionPolicy::AllowMarked,
            Some(other) => {
                return Err(ApiError::invalid(format!(
                    "instruction_files must be refuse, skip or allow_marked, not {other:?}"
                )));
            }
        };
        let tree = self.tree(&scope).await?;
        let bundle = export_bundle(&self.memory, &tree, policy).await?;
        Ok(json!({
            "scope": scope.label(),
            "files": bundle.files,
            "skippedInstructionFiles": bundle.report.skipped_instruction_files,
            "markedInstructionFiles": bundle.report.marked_instruction_files,
            "manifest": bundle.report.manifest,
        }))
    }

    pub async fn memory_forget(&self, req: MemoryForgetReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let tree = self.tree(&scope).await?;
        let names_file = req.path.is_some() || req.memory_id.is_some();
        let selector = match (req.text.clone(), req.entry_id.clone()) {
            (Some(_), Some(_)) => {
                return Err(ApiError::invalid("give text or entry_id, not both"));
            }
            (Some(text), None) => ForgetSelector::Text {
                memory_id: match names_file {
                    true => Some(self.resolve(&tree, &req, true).await?),
                    false => None,
                },
                text,
            },
            (None, Some(entry_id)) => ForgetSelector::Entry {
                memory_id: self.resolve(&tree, &req, true).await?,
                entry_id,
            },
            (None, None) => ForgetSelector::File {
                memory_id: self.resolve(&tree, &req, true).await?,
            },
        };
        let ctx = self.ctx(&scope, None);
        let receipt = self.memory.forget(&ctx, &tree, &selector).await?;
        Ok(json!({ "scope": scope.label(), "receipt": receipt }))
    }

    async fn prepare(&self, scope: &Scope, req: KnowledgeIngestReq) -> Result<Prepared, ApiError> {
        let (default_kind, mut episodes) = match (req.text, req.episodes) {
            (Some(text), None) => {
                let ep = EpisodeInput {
                    id: "body".into(),
                    speaker: String::new(),
                    occurred_at: parse_time_opt("occurred_at", req.occurred_at.as_deref())?,
                    text,
                };
                (SourceKind::Document, vec![ep])
            }
            (None, Some(eps)) if !eps.is_empty() => {
                if req.occurred_at.is_some() {
                    return Err(ApiError::invalid(
                        "occurred_at applies to text; set it on each episode instead",
                    ));
                }
                let mut out = Vec::with_capacity(eps.len());
                for (i, e) in eps.into_iter().enumerate() {
                    out.push(EpisodeInput {
                        id: e.id.unwrap_or_else(|| format!("ep{:05}", i + 1)),
                        speaker: e.speaker.unwrap_or_else(|| "user".into()),
                        occurred_at: parse_time_opt("occurred_at", e.occurred_at.as_deref())?,
                        text: e.text,
                    });
                }
                (SourceKind::Conversation, out)
            }
            _ => {
                return Err(ApiError::invalid(
                    "give either text or a non-empty episodes list",
                ));
            }
        };
        if episodes.iter().all(|e| e.text.trim().is_empty()) {
            return Err(ApiError::invalid("nothing to ingest: the text is empty"));
        }
        let kind = match req.kind.as_deref() {
            None => default_kind,
            Some("document") => SourceKind::Document,
            Some("conversation") => SourceKind::Conversation,
            Some(other) => {
                return Err(ApiError::invalid(format!(
                    "kind must be document or conversation, not {other:?}"
                )));
            }
        };
        let lane = match req.priority.as_deref() {
            None | Some("interactive") => Lane::Interactive,
            Some("bulk") => Lane::Bulk,
            Some(other) => {
                return Err(ApiError::invalid(format!(
                    "priority must be interactive or bulk, not {other:?}"
                )));
            }
        };
        let source_id = match req.source_id {
            Some(id) if id.trim().is_empty() => {
                return Err(ApiError::invalid("source_id is empty"));
            }
            Some(id) => id,
            None => content_id(&episodes),
        };

        for e in &mut episodes {
            e.id = format!("{source_id}#{}", e.id);
        }
        let corpus = scope.corpus();
        let partition = scope.partition();
        if let Some(existing) = self.knowledge.ledger().source(&corpus, &source_id).await?
            && existing.partition != partition
        {
            return Err(ApiError::conflict(format!(
                "source id {source_id:?} is already used in another scope; choose another id"
            ))
            .with_reason("SOURCE_IN_OTHER_SCOPE"));
        }
        let collection = req
            .collection
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_COLLECTION.into());
        let source = SourceInput {
            id: source_id.clone(),
            partition,
            collection,
            title: req.title.unwrap_or(source_id),
            kind,
            metadata: req.metadata.unwrap_or_default(),
        };
        Ok(Prepared {
            lane,
            source,
            episodes,
            replace: req.replace,
        })
    }

    async fn ingest_document(
        &self,
        scope: &Scope,
        operation: OperationRef,
        document: BatchDocument,
    ) -> Result<DocumentResult, ApiError> {
        let source_id = document.source_id.clone();
        let stored = async {
            let p = self.prepare(scope, document.into()).await?;
            let report = self
                .knowledge
                .ingest_for(
                    Some(operation.clone()),
                    p.lane,
                    &scope.corpus(),
                    p.source,
                    p.episodes,
                    p.replace,
                )
                .await?;
            report
                .document
                .ok_or_else(|| ApiError::new(ErrorCode::Internal, "no result was recorded"))
        };
        let e: ApiError = match stored.await {
            Ok(result) => return Ok(result),
            Err(e) => e,
        };
        let about_the_document = matches!(
            e.code,
            ErrorCode::Invalid | ErrorCode::Conflict | ErrorCode::LimitExceeded
        ) && e.reason.as_deref() != Some("OPERATION_CLOSED");
        if !about_the_document {
            return Err(e);
        }
        let result = DocumentResult {
            source_id,
            state: DocumentState::Failed,
            error: Some(DocumentError {
                code: e.code.as_str().into(),
                reason: e.reason,
                message: e.message,
            }),
        };
        self.knowledge
            .ledger()
            .record_document(&scope.corpus(), &operation, &result)
            .await?;
        Ok(result)
    }

    pub async fn knowledge_ingest_batch(
        &self,
        req: KnowledgeIngestBatchReq,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        check_batch(&req)?;
        let (corpus, partition) = (scope.corpus(), scope.partition());
        let create = req.operation_id.is_none();
        let id = match (req.operation_id, req.idempotency_key) {
            (Some(id), _) => id,
            (None, Some(key)) => {
                let digest = digest_hex(&[&corpus, &partition, &key]);
                format!("op_{}", &digest[..32])
            }
            (None, None) => format!("op_{}", uuid::Uuid::new_v4().simple()),
        };
        let ledger = self.knowledge.ledger();
        let closed = ledger
            .open_operation(&corpus, &partition, &id, create, Utc::now())
            .await?
            .ok_or_else(|| ApiError::not_found(format!("operation {id:?}")))?;
        let sent: Vec<(String, BatchDocument)> = req
            .documents
            .into_iter()
            .map(|d| (digest_hex(&[&to_value(&d).to_string()]), d))
            .collect();
        let in_operation = |e: ApiError| e.with_details(json!({ "operationId": id }));

        let mut documents = Vec::with_capacity(sent.len());
        if closed {
            let ids: Vec<String> = sent.iter().map(|(_, d)| d.source_id.clone()).collect();
            let mut known: BTreeMap<String, _> = ledger
                .recorded_documents(&corpus, &id, &ids)
                .await?
                .into_iter()
                .map(|r| (r.result.source_id.clone(), r))
                .collect();
            for (digest, d) in &sent {
                let same = known.remove(&d.source_id).filter(|r| r.digest == *digest);
                let Some(same) = same else {
                    return Err(in_operation(KnowledgeError::OperationClosed.into()));
                };
                documents.push(same.result);
            }
        } else {
            for (digest, d) in sent {
                let operation = OperationRef {
                    id: id.clone(),
                    digest,
                };
                let result = self.ingest_document(&scope, operation, d).await;
                documents.push(result.map_err(in_operation)?);
            }
            if req.last {
                ledger
                    .close_operation(&corpus, &id, Utc::now())
                    .await
                    .map_err(|e| in_operation(e.into()))?;
            }
        }
        let stored = documents.iter().any(|d| d.state == DocumentState::Stored);
        if stored && self.auto_curate && self.profile_writes {
            self.curate_later(&scope, Lane::Bulk).await;
        }
        Ok(json!({
            "scope": scope.label(),
            "operationId": id,
            "closed": closed || req.last,
            "documents": documents,
        }))
    }

    pub async fn knowledge_operation(&self, req: KnowledgeOperationReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let limit = req.limit.unwrap_or(DEFAULT_OPERATION_PAGE);
        if !(1..=MAX_BATCH_DOCUMENTS).contains(&limit) {
            return Err(ApiError::invalid(format!(
                "limit must be between 1 and {MAX_BATCH_DOCUMENTS}"
            )));
        }
        let state = req
            .state
            .map(|s| {
                DocumentState::parse(&s).ok_or_else(|| {
                    ApiError::invalid("state must be stored, indexed, unchanged or failed")
                })
            })
            .transpose()?;
        let page = PageRequest {
            state,
            after: req.after.unwrap_or(0),
            limit,
        };
        let page = self
            .knowledge
            .ledger()
            .operation_page(&scope.corpus(), &scope.partition(), &req.operation_id, page)
            .await?
            .ok_or_else(|| ApiError::not_found(format!("operation {:?}", req.operation_id)))?;
        let state = match (page.closed, page.counts.stored) {
            (false, _) => "open",
            (true, 0) => "complete",
            (true, _) => "indexing",
        };
        Ok(json!({
            "scope": scope.label(),
            "operationId": req.operation_id,
            "state": state,
            "counts": page.counts,
            "documents": page.documents,
            "nextAfter": page.next_after,
        }))
    }

    pub async fn knowledge_ingest(&self, req: KnowledgeIngestReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let Prepared {
            lane,
            source,
            episodes,
            replace,
        } = self.prepare(&scope, req).await?;
        let corpus = scope.corpus();
        let source_id = source.id.clone();
        let partition = source.partition.clone();
        let collection = source.collection.clone();
        let report = self
            .knowledge
            .ingest_in(lane, &corpus, source, episodes, replace)
            .await?;

        let run_later = lane == Lane::Bulk || self.ingest_job_budget.is_zero();
        let deadline = Instant::now() + self.ingest_job_budget;
        let jobs = if run_later {
            Ok(Default::default())
        } else {
            self.knowledge
                .run_source_jobs(&corpus, &source_id, deadline)
                .await
        };
        let (jobs, jobs_error) = match jobs {
            Ok(run) => (Some(run), None),
            Err(e) => (None, Some(ApiError::from(e).code.as_str())),
        };
        let mut enrichment = match jobs_error {
            None if lane == Lane::Bulk && report.jobs_enqueued > 0 => json!({ "state": "pending" }),
            None => self.enrichment(&scope).await,
            Some(_) => json!({ "state": "unknown" }),
        };
        if let Some(code) = jobs_error {
            enrichment["error"] = json!(code);
        }
        let mut auto_curate_pending = false;
        let auto_curated = if self.auto_curate && self.profile_writes {
            let still_pending = jobs_error.is_some()
                || run_later
                || enrichment.get("state").and_then(Value::as_str) == Some("pending");
            if still_pending {
                self.curate_later(&scope, lane).await;
                auto_curate_pending = true;
            }
            if jobs_error.is_none() && lane == Lane::Interactive {
                match self.reconcile_learned_facts(&scope).await {
                    Ok(n) => Some(n),
                    Err(e) => {
                        eprintln!("keep: auto-curate skipped for {source_id}: {}", e.message);
                        Some(0)
                    }
                }
            } else {
                Some(0)
            }
        } else {
            None
        };
        let mut out = json!({
            "scope": scope.label(),
            "sourceId": source_id,
            "partition": partition,
            "collection": collection,
            "captured": true,
            "replaced": report.replaced,
            "report": report,
            "jobs": jobs,
            "enrichment": enrichment,
        });
        if let Some(n) = auto_curated {
            out["autoCurated"] = json!(n);
            if auto_curate_pending {
                out["autoCuratePending"] = json!(true);
            }
        }
        Ok(out)
    }

    async fn reconcile_learned_facts(&self, scope: &Scope) -> Result<usize, ApiError> {
        const MAX_ERASE_RESTARTS: usize = 8;
        let tree = self.tree(scope).await?;
        for _ in 0..MAX_ERASE_RESTARTS {
            let generation = self.memory.tree(&tree).await?.erasure_generation;
            if let Some(n) = self.curate_facts(scope, &tree, generation).await? {
                return Ok(n);
            }
        }
        Err(ApiError::new(
            ErrorCode::Conflict,
            "memory was erased repeatedly while facts were curated",
        ))
    }

    async fn curate_facts(
        &self,
        scope: &Scope,
        tree: &str,
        generation: u64,
    ) -> Result<Option<usize>, ApiError> {
        const LEARNED_PATH: &str = "/you/learned.md";
        const LEARNED_MAX_BYTES: usize = 7_500;
        const MAX_CAS_RETRIES: usize = 4;
        let corpus = scope.corpus();
        let partition = scope.partition();
        let inputs = self
            .knowledge
            .ledger()
            .index_inputs(&corpus, &partition, None)
            .await?;
        let part_slice = [partition.clone()];
        let mut seen_facts = BTreeSet::new();
        let mut active: Vec<(DateTime<Utc>, String)> = Vec::new();
        for ent in &inputs.entities {
            let facts = self
                .knowledge
                .ledger()
                .facts_about(&corpus, &part_slice, &ent.id, 64, None)
                .await?;
            for fact in facts {
                if !seen_facts.insert(fact.id.clone()) {
                    continue;
                }
                let durable = is_lasting(&fact.predicate) || ent.name.eq_ignore_ascii_case("user");
                if !durable {
                    continue;
                }
                let Some(current) = fact.versions.last() else {
                    continue;
                };
                if current.status != FactStatus::Active || current.invalidated_at.is_some() {
                    continue;
                }
                let src = fact
                    .evidence
                    .first()
                    .map(|e| e.source_id.as_str())
                    .unwrap_or("unknown");
                active.push((
                    current.recorded_at,
                    format!("- {} (source: {})", fact.text.trim(), src),
                ));
            }
        }
        active.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut active_lines: Vec<String> = Vec::with_capacity(active.len());
        let mut seen_lines = BTreeSet::new();
        for (_, line) in active {
            if seen_lines.insert(line.clone()) {
                active_lines.push(line);
            }
        }

        let is_managed = |line: &str| {
            (line.starts_with("- ") && line.contains(" (source: ") && line.ends_with(')'))
                || (line.starts_with("- ... (") && line.ends_with(" older facts omitted)"))
        };

        let render_learned = |manual_header: &str, facts: &[String]| -> String {
            let mut out = String::new();
            let base = if manual_header.trim().is_empty() {
                "# Learned Facts\n\n"
            } else {
                manual_header
            };
            out.push_str(base);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            let reserve = 64;
            let mut omitted = 0usize;
            for (idx, line) in facts.iter().enumerate() {
                let needed = line.len() + 1;
                if out.len() + needed + reserve > LEARNED_MAX_BYTES {
                    omitted = facts.len() - idx;
                    break;
                }
                out.push_str(line);
                out.push('\n');
            }
            if omitted > 0 {
                out.push_str(&format!("- ... ({omitted} older facts omitted)\n"));
            }
            out
        };

        let mut ctx = self.ctx(scope, None);
        ctx.actor.harness = Some("keep-auto-curate".into());
        for attempt in 0..MAX_CAS_RETRIES {
            let learned = self.memory.view_by_path(tree, LEARNED_PATH).await;
            let now = self.memory.tree(tree).await?;
            if now.erasure_generation != generation {
                return Ok(None);
            }
            let res = match learned {
                Ok(view) => {
                    let existing_text = view.text();
                    let mut manual = String::new();
                    let mut prev_managed = BTreeSet::new();
                    for line in existing_text.lines() {
                        if is_managed(line) {
                            prev_managed.insert(line.to_owned());
                        } else {
                            manual.push_str(line);
                            manual.push('\n');
                        }
                    }
                    let updated = render_learned(&manual, &active_lines);
                    if updated == existing_text {
                        return Ok(Some(0));
                    }
                    let added = active_lines
                        .iter()
                        .filter(|l| !prev_managed.contains(l.as_str()))
                        .count();
                    let head = view.head();
                    self.memory
                        .edit(
                            &ctx,
                            tree,
                            &view.file.memory_id,
                            &head,
                            &Edit::Write { text: updated },
                        )
                        .await
                        .map(|_| added)
                }
                Err(MemoryError::NotFound { .. }) => {
                    if active_lines.is_empty() {
                        return Ok(Some(0));
                    }
                    let text = render_learned("", &active_lines);
                    let count = active_lines.len();
                    let mut create = CreateFile::new(LEARNED_PATH, text)
                        .describe("Durable facts auto-curated from Knowledge ingests (reviewable)");
                    create.expected_tree_revision = Some(now.tree_revision);
                    self.memory.create(&ctx, tree, &create).await.map(|_| count)
                }
                Err(e) => Err(e),
            };
            match res {
                Ok(count) => return Ok(Some(count)),
                Err(
                    MemoryError::VersionConflict { .. }
                    | MemoryError::TreeConflict { .. }
                    | MemoryError::PathExists(_),
                ) if attempt + 1 < MAX_CAS_RETRIES => {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Some(0))
    }

    pub async fn knowledge_status(&self, req: KnowledgeStatusReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let counts = self
            .knowledge
            .job_counts(&scope.corpus(), &scope.partition())
            .await?;
        Ok(json!({
            "scope": scope.label(),
            "enrichment": enrichment_of(&counts),
        }))
    }

    pub async fn knowledge_summarize(&self, req: KnowledgeSummarizeReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let access = read_access(&scope, req.source_ids, req.collections)?;
        let corpus = scope.corpus();
        let mut source = None;
        let session = match (req.source_id, req.text, req.episodes) {
            (Some(id), None, None) => {
                match self.knowledge.ledger().source(&corpus, &id).await? {
                    Some(s) if access.allows_source(&s) => {}
                    _ => return Err(source_not_found(&id)),
                }
                let text = self.source_text(&corpus, &id).await?;
                source = Some((id, text.digest));
                text.session
            }
            (None, Some(text), None) => SessionInput {
                id: "text".into(),
                date: None,
                turns: text_turns("text", "", &text),
            },
            (None, None, Some(eps)) if !eps.is_empty() => {
                if eps.len() > MAX_SUMMARIZE_EPISODES {
                    return Err(ApiError::invalid(format!(
                        "episodes lists more than {MAX_SUMMARIZE_EPISODES} turns"
                    )));
                }
                let mut turns = Vec::with_capacity(eps.len());
                let mut date = None;
                for (i, e) in eps.into_iter().enumerate() {
                    let at = parse_time_opt("occurred_at", e.occurred_at.as_deref())?;
                    date = date.or(at);
                    turns.push(SessionTurn {
                        id: e.id.unwrap_or_else(|| format!("ep{:05}", i + 1)),
                        speaker: e.speaker.unwrap_or_else(|| "user".into()),
                        assistant: false,
                        text: e.text,
                    });
                }
                SessionInput {
                    id: "episodes".into(),
                    date,
                    turns,
                }
            }
            _ => {
                return Err(ApiError::invalid(
                    "give exactly one of source_id, text or a non-empty episodes list",
                ));
            }
        };
        check_summary_size(&session)?;
        let (Some(summarizer), Some(model)) = (&self.summarizer, &self.model) else {
            return Err(ApiError::new(
                ErrorCode::Unavailable,
                "no model is configured; set KEEP_MODEL_ENDPOINT and KEEP_MODEL_NAME",
            )
            .with_reason("MODEL_NOT_CONFIGURED"));
        };
        let answer = |text: String, usage: Usage, reused: bool| {
            json!({
                "scope": scope.label(),
                "summary": text,
                "model": model.id,
                "reused": reused,
                "usage": {
                    "inputTokens": usage.input_tokens,
                    "outputTokens": usage.output_tokens,
                },
            })
        };
        if let Some((id, digest)) = &source
            && let Some(text) = self
                .stored_summary(&corpus, id, digest, summarizer, model)
                .await?
        {
            return Ok(answer(text, Usage::default(), true));
        }
        let summary = summarizer.summarize(&session).await.map_err(model_error)?;
        if let Some((id, digest)) = source.filter(|_| !summary.text.is_empty()) {
            let record = self.summary_record(summary.text.clone(), digest, summarizer, model);
            let ledger = self.knowledge.ledger();
            if let Ok(SummarySaved::SourceMissing) =
                ledger.save_summary(&corpus, &id, &record).await
            {
                return Err(source_not_found(&id));
            }
        }
        Ok(answer(summary.text, summary.usage, false))
    }

    async fn source_text(&self, corpus: &str, id: &str) -> Result<SourceText, ApiError> {
        let mut episodes = self.knowledge.ledger().source_episodes(corpus, id).await?;
        if episodes.len() > MAX_SUMMARIZE_EPISODES * 10 {
            return Err(ApiError::new(
                ErrorCode::LimitExceeded,
                format!(
                    "source {id:?} has {} episodes; too many to summarize",
                    episodes.len()
                ),
            )
            .with_reason("SUMMARIZE_TOO_LARGE"));
        }
        let digest = content_digest(&episodes);
        let dated = episodes.iter().all(|e| e.occurred_at.is_some());
        episodes.sort_by_key(|e| (e.occurred_at.filter(|_| dated), e.recorded_at, e.ordinal));
        let date = episodes.iter().find_map(|e| e.occurred_at);
        let turns = episodes
            .iter()
            .flat_map(|e| text_turns(&e.id, &e.speaker, &e.text))
            .collect();
        Ok(SourceText {
            session: SessionInput {
                id: id.to_owned(),
                date,
                turns,
            },
            digest,
        })
    }

    async fn enrichment(&self, scope: &Scope) -> Value {
        let (corpus, partition) = (scope.corpus(), scope.partition());
        let has = |states| self.knowledge.has_jobs(&corpus, &partition, states);
        let state = match has(JobState::OUTSTANDING).await {
            Ok(true) => "pending",
            Ok(false) => match has(&[JobState::Failed]).await {
                Ok(true) => "failed",
                Ok(false) => "complete",
                Err(_) => "unknown",
            },
            Err(_) => "unknown",
        };
        json!({ "state": state })
    }

    pub async fn knowledge_search(
        &self,
        req: KnowledgeSearchReq,
        caller: &str,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        if req.query.trim().is_empty() {
            return Err(ApiError::invalid("query is empty"));
        }
        let request = SearchRequest {
            corpus: scope.corpus(),
            access: listed_access(&scope, req.source_ids, req.collections, MAX_SEARCH_SOURCES)?,
            query: req.query,
            as_of: as_of(req.as_of.as_deref(), req.valid_at.as_deref())?,
            limit: req.limit.unwrap_or(10),
        };
        let (mut allowance, held) = self.allowance_for(caller, req.budget_tokens)?;
        let res = self.knowledge.search(&request, &mut allowance).await;
        self.settle(held, &allowance);
        let res = res?;
        let mut out = to_value(&res);
        out["scope"] = json!(scope.label());
        out["allowance"] = json!({ "limit": allowance.limit(), "used": allowance.used() });
        Ok(out)
    }

    pub async fn knowledge_context(
        &self,
        req: KnowledgeContextReq,
        caller: &str,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        if req.query.trim().is_empty() {
            return Err(ApiError::invalid("query is empty"));
        }
        let include = match req.include {
            None => BTreeSet::from(Section::ALL),
            Some(parts) if parts.is_empty() => {
                return Err(ApiError::invalid("include is empty; leave it out for all"));
            }
            Some(parts) => parts
                .into_iter()
                .map(|p| match p {
                    ContextPart::Profile => Section::Profile,
                    ContextPart::Facts => Section::Facts,
                    ContextPart::Summaries => Section::Summaries,
                    ContextPart::Excerpts => Section::Excerpts,
                })
                .collect(),
        };
        let request = KnowledgeContext {
            corpus: scope.corpus(),
            access: listed_access(&scope, req.source_ids, req.collections, MAX_SEARCH_SOURCES)?,
            query: req.query,
            as_of: as_of(req.as_of.as_deref(), req.valid_at.as_deref())?,
            include,
            summaries: self.summary_version(),
        };
        let (mut allowance, held) = self.allowance_for(caller, req.budget_tokens)?;
        let res = self.knowledge.context(&request, &mut allowance).await;
        self.settle(held, &allowance);
        let mut out = to_value(&res?);
        out["scope"] = json!(scope.label());
        out["allowance"] = json!({ "limit": allowance.limit(), "used": allowance.used() });
        Ok(out)
    }

    pub async fn knowledge_fetch(
        &self,
        req: KnowledgeFetchReq,
        caller: &str,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let access = read_access(&scope, req.source_ids, req.collections)?;
        let as_of = as_of(req.as_of.as_deref(), req.valid_at.as_deref())?;
        let (mut allowance, held) = self.allowance_for(caller, req.budget_tokens)?;
        let res = self
            .knowledge
            .fetch(&scope.corpus(), &access, &req.id, as_of, &mut allowance)
            .await;
        self.settle(held, &allowance);
        let res = res?;
        let mut out = to_value(&res);
        out["scope"] = json!(scope.label());
        out["allowance"] = json!({ "limit": allowance.limit(), "used": allowance.used() });
        Ok(out)
    }

    pub async fn knowledge_index(&self, req: KnowledgeIndexReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        if req.level > 2 {
            return Err(ApiError::invalid("level must be 0, 1 or 2"));
        }
        let access = read_access(&scope, req.source_ids, req.collections)?;
        let request = IndexRequest {
            level: req.level,
            collection: req.collection,
            prefix: req.prefix,
            cursor: req.cursor,
            budget_tokens: req.budget_tokens,
        };
        let view = self
            .knowledge
            .index(&scope.corpus(), &access, &request)
            .await?;
        let mut out = to_value(&view);
        out["scope"] = json!(scope.label());
        Ok(out)
    }

    pub async fn knowledge_forget_source(
        &self,
        req: KnowledgeForgetSourceReq,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let corpus = scope.corpus();
        let not_found = || ApiError::not_found(format!("source {:?}", req.source_id));

        match self
            .knowledge
            .ledger()
            .source(&corpus, &req.source_id)
            .await?
        {
            Some(s) if s.partition == scope.partition() => {}
            _ => {
                let ids = std::slice::from_ref(&req.source_id);
                self.knowledge
                    .forget_sources(&corpus, Some(&scope.partition()), ids)
                    .await?;
                return Err(not_found());
            }
        }
        let receipt = self
            .knowledge
            .forget_source(&corpus, &req.source_id)
            .await?
            .ok_or_else(not_found)?;
        if self.auto_curate && self.profile_writes {
            let _ = self.reconcile_learned_facts(&scope).await;
        }
        Ok(json!({
            "scope": scope.label(),
            "sourceId": req.source_id,
            "receipt": receipt,
        }))
    }

    pub async fn knowledge_forget_sources(
        &self,
        req: KnowledgeForgetSourcesReq,
    ) -> Result<Value, ApiError> {
        if req.source_ids.is_empty() || req.source_ids.len() > MAX_FORGET_SOURCES {
            return Err(ApiError::invalid(format!(
                "source_ids must list between 1 and {MAX_FORGET_SOURCES} ids"
            )));
        }
        let scope = self.scope(req.scope.as_ref())?;

        let forgotten = self
            .knowledge
            .forget_sources(&scope.corpus(), Some(&scope.partition()), &req.source_ids)
            .await?;
        if !forgotten.is_empty() && self.auto_curate && self.profile_writes {
            let _ = self.reconcile_learned_facts(&scope).await;
        }
        let done: BTreeSet<&str> = forgotten.iter().map(|(id, _)| id.as_str()).collect();
        let mut seen = BTreeSet::new();
        let missing: Vec<&String> = req
            .source_ids
            .iter()
            .filter(|id| !done.contains(id.as_str()) && seen.insert(id.as_str()))
            .collect();
        let forgotten: Vec<Value> = forgotten
            .iter()
            .map(|(id, receipt)| json!({ "sourceId": id, "receipt": receipt }))
            .collect();
        Ok(json!({
            "scope": scope.label(),
            "forgotten": forgotten,
            "missing": missing,
        }))
    }

    pub async fn knowledge_cite(&self, req: KnowledgeCiteReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let access = read_access(&scope, req.source_ids, req.collections)?;
        let citations = self
            .knowledge
            .cite(&scope.corpus(), &access, &req.id)
            .await?;
        Ok(json!({ "scope": scope.label(), "id": req.id, "citations": citations }))
    }

    pub async fn knowledge_traverse(&self, req: KnowledgeTraverseReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        if req.start.trim().is_empty() {
            return Err(ApiError::invalid("start is empty"));
        }
        let depth = req.depth.unwrap_or(1);
        if !(1..=2).contains(&depth) {
            return Err(ApiError::invalid("depth must be 1 or 2"));
        }
        let fanout = req.fanout.unwrap_or(10);
        if !(1..=25).contains(&fanout) {
            return Err(ApiError::invalid("fanout must be between 1 and 25"));
        }
        let as_of = as_of(req.as_of.as_deref(), req.valid_at.as_deref())?;
        let access = read_access(&scope, req.source_ids, req.collections)?;
        let n = self
            .knowledge
            .traverse(&scope.corpus(), &access, &req.start, depth, fanout, as_of)
            .await?;
        let mut out = to_value(&n);
        out["scope"] = json!(scope.label());
        Ok(out)
    }

    pub async fn scope_delete(&self, req: ScopeDeleteReq) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        if req.all_projects && scope.project.is_some() {
            return Err(ApiError::invalid(
                "all_projects needs an empty scope.project",
            ));
        }
        let label = scope.label();
        if req.confirm != label {
            return Err(ApiError::invalid(format!(
                "confirm must be exactly `{label}`"
            )));
        }
        let partition = (!req.all_projects).then(|| scope.partition());
        let knowledge = self
            .knowledge
            .forget_partition(&scope.corpus(), partition.as_deref())
            .await?;
        let mut trees = vec![scope.memory_tree()];
        if req.all_projects {
            trees.extend(self.memory.tree_ids(&scope.project_trees()).await?);
        }
        let (mut erased, mut files, mut revisions) = (0, 0, 0);
        for tree in &trees {
            let out = self.memory.forget_tree(tree).await?;
            erased += usize::from(out.files_purged > 0);
            files += out.files_purged;
            revisions += out.revisions_purged;
        }
        Ok(json!({
            "scope": label,
            "allProjects": req.all_projects,
            "memory": { "trees": erased, "files": files, "revisions": revisions },
            "knowledge": {
                "sources": knowledge.sources,
                "episodes": knowledge.episodes,
                "chunks": knowledge.chunks,
                "facts": knowledge.facts_deleted,
                "vectorsDeleted": knowledge.vectors_deleted,
                "vectorsDeferred": knowledge.vectors_deferred,
            },
        }))
    }

    pub async fn knowledge_rebuild_projection(
        &self,
        req: KnowledgeRebuildProjectionReq,
    ) -> Result<Value, ApiError> {
        let scope = self.scope(req.scope.as_ref())?;
        let corpus = scope.corpus();
        let queued = self.knowledge.rebuild_projection(&corpus).await?;
        let jobs = self
            .knowledge
            .run_jobs(&corpus, rebuild_rounds(queued))
            .await?;
        Ok(json!({ "scope": scope.label(), "queued": queued, "jobs": jobs }))
    }

    pub async fn graph(
        &self,
        scope: Option<&ScopeArg>,
        max_facts: usize,
    ) -> Result<crate::graph::Graph, ApiError> {
        let scope = self.scope(scope)?;
        let slice = self
            .knowledge
            .graph(&scope.corpus(), &scope.access(), max_facts)
            .await?;
        let tree = self.tree(&scope).await?;
        let (record, files) = self.memory.snapshot(&tree).await?;
        Ok(crate::graph::build(
            scope.label(),
            &slice,
            crate::graph::MemoryTree {
                categories: &record.categories,
                files: &files,
            },
        ))
    }
    fn allowance_for(
        &self,
        caller: &str,
        tokens: Option<usize>,
    ) -> Result<(EvidenceAllowance, Option<Reservation>), ApiError> {
        let allowance = allowance(tokens)?;
        let Some(budget) = &self.budget else {
            return Ok((allowance, None));
        };
        let held = budget.reserve(caller, allowance.limit())?;
        Ok((EvidenceAllowance::new(held.tokens), Some(held)))
    }

    fn settle(&self, held: Option<Reservation>, allowance: &EvidenceAllowance) {
        if let (Some(budget), Some(held)) = (&self.budget, held) {
            budget.settle(held, allowance.used());
        }
    }

    fn scope(&self, arg: Option<&ScopeArg>) -> Result<Scope, ApiError> {
        Scope::resolve(arg, &self.defaults)
    }

    async fn tree(&self, scope: &Scope) -> Result<String, ApiError> {
        let id = scope.memory_tree();
        self.memory.ensure_tree(&id, &scope.memory_scope()).await?;
        Ok(id)
    }

    fn ctx(&self, scope: &Scope, key: Option<String>) -> OpCtx {
        let mut ctx = OpCtx::new(scope.user.clone());
        if let Some(a) = &self.agent {
            ctx = ctx.harness(a.clone());
        }
        if let Some(k) = key {
            ctx = ctx.with_key(k);
        }
        if self.profile_writes {
            ctx = ctx.pinning();
        }
        ctx
    }

    async fn resolve(
        &self,
        tree: &str,
        req: &impl NamesFile,
        trashed: bool,
    ) -> Result<String, ApiError> {
        if let Some(id) = req.memory_id() {
            return Ok(id.to_owned());
        }
        let Some(path) = req.path() else {
            return Err(ApiError::invalid("give a path or a memory_id"));
        };
        match self.memory.view_by_path(tree, path).await {
            Ok(v) => return Ok(v.file.memory_id),
            Err(MemoryError::NotFound { .. }) if trashed => {}
            Err(e) => return Err(e.into()),
        }
        let mut after = None;
        loop {
            let page = self
                .memory
                .list(
                    tree,
                    &ListQuery {
                        after: after.clone(),
                        limit: MAX_LIST_PAGE,
                        include_trashed: true,
                        ..ListQuery::default()
                    },
                )
                .await?;
            if let Some(f) = page.files.iter().find(|f| f.meta.path == path) {
                return Ok(f.memory_id.clone());
            }
            match page.next_after {
                Some(a) => after = Some(a),
                None => return Err(ApiError::not_found(format!("file {path}"))),
            }
        }
    }

    async fn expected_head(
        &self,
        tree: &str,
        view: &FileView,
        expected: &str,
    ) -> Result<Head, ApiError> {
        if expected == view.file.head_revision_id {
            return Ok(view.head());
        }
        let version = match self
            .memory
            .view_revision(tree, &view.file.memory_id, expected)
            .await
        {
            Ok(r) => r.version,

            Err(MemoryError::RevisionNotRetained(_)) => String::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Head {
            revision_id: expected.to_owned(),
            version,
        })
    }

    async fn toc_for_slot(&self, scope: &Scope, slot: usize) -> Result<Option<String>, ApiError> {
        let tok = self.tokenizer.as_ref();
        let mut budget = slot.saturating_sub(toc_block_tokens("", tok));

        for _ in 0..4 {
            if budget == 0 {
                break;
            }
            let view = self
                .knowledge
                .index(
                    &scope.corpus(),
                    &scope.access(),
                    &IndexRequest {
                        level: 0,
                        budget_tokens: Some(budget),
                        ..IndexRequest::default()
                    },
                )
                .await?;
            if view.entries.is_empty() || view.text.trim().is_empty() {
                return Ok(None);
            }
            let cost = toc_block_tokens(&view.text, tok);
            if cost <= slot {
                return Ok(Some(view.text));
            }
            budget = budget.saturating_sub(cost - slot);
        }
        Ok(None)
    }
}

const MAX_READ_FILTER: usize = 1000;
const MAX_SEARCH_SOURCES: usize = 20_000;
const MAX_FORGET_SOURCES: usize = 1000;
const MAX_BATCH_DOCUMENTS: usize = 1000;
const MAX_BATCH_SOURCE_ID_BYTES: usize = 1024;
const DEFAULT_OPERATION_PAGE: usize = 100;

struct Prepared {
    lane: Lane,
    source: SourceInput,
    episodes: Vec<EpisodeInput>,
    replace: bool,
}

impl From<BatchDocument> for KnowledgeIngestReq {
    fn from(d: BatchDocument) -> Self {
        Self {
            scope: None,
            source_id: Some(d.source_id),
            title: d.title,
            collection: d.collection,
            kind: d.kind,
            text: d.text,
            occurred_at: d.occurred_at,
            episodes: d.episodes,
            metadata: d.metadata,
            replace: d.replace,
            priority: Some("bulk".into()),
        }
    }
}

fn check_batch(req: &KnowledgeIngestBatchReq) -> Result<(), ApiError> {
    if req.operation_id.is_some() && req.idempotency_key.is_some() {
        return Err(ApiError::invalid(
            "give either operation_id or idempotency_key, not both",
        ));
    }
    let blank = |k: &String| k.trim().is_empty();
    if req.idempotency_key.as_ref().is_some_and(blank) {
        return Err(ApiError::invalid("idempotency_key is empty"));
    }
    if req.documents.len() > MAX_BATCH_DOCUMENTS {
        return Err(ApiError::invalid(format!(
            "documents must list at most {MAX_BATCH_DOCUMENTS}"
        )));
    }
    if req.documents.is_empty() && !req.last {
        return Err(ApiError::invalid(
            "documents is empty; that is only allowed with final",
        ));
    }
    let mut seen = BTreeSet::new();
    for (i, d) in req.documents.iter().enumerate() {
        let id = d.source_id.as_str();
        let problem = if id.trim().is_empty() {
            "is empty"
        } else if id.contains(char::from(0)) {
            "has a NUL character"
        } else if id.len() > MAX_BATCH_SOURCE_ID_BYTES {
            "is longer than 1024 bytes"
        } else if !seen.insert(id) {
            "appears twice in this call"
        } else {
            continue;
        };
        return Err(ApiError::invalid(format!(
            "documents[{i}].source_id {problem}"
        )));
    }
    Ok(())
}

fn read_access(
    scope: &Scope,
    source_ids: Option<Vec<String>>,
    collections: Option<Vec<String>>,
) -> Result<Access, ApiError> {
    listed_access(scope, source_ids, collections, MAX_READ_FILTER)
}

fn listed_access(
    scope: &Scope,
    source_ids: Option<Vec<String>>,
    collections: Option<Vec<String>>,
    max_sources: usize,
) -> Result<Access, ApiError> {
    let mut access = scope.access();
    for (field, list, max) in [
        ("source_ids", &source_ids, max_sources),
        ("collections", &collections, MAX_READ_FILTER),
    ] {
        if list.as_ref().is_some_and(|l| l.len() > max) {
            return Err(ApiError::invalid(format!(
                "{field} lists more than {max} entries"
            )));
        }
    }
    if let Some(ids) = source_ids {
        access = access.only_sources(ids);
    }
    if let Some(names) = collections {
        access = access.only_collections(names);
    }
    Ok(access)
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args)
        .map_err(|e| ApiError::invalid(format!("invalid arguments: {e}")).with_reason("ARGUMENTS"))
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn head_json(h: &Head) -> Value {
    json!({ "revisionId": h.revision_id, "version": h.version })
}

fn write_json(scope: &Scope, out: &keep_memory::service::WriteOutcome) -> Value {
    let mut v = to_value(out);
    v["scope"] = json!(scope.label());
    v["revisionId"] = json!(out.head.revision_id);
    v
}

fn file_ref(req: &impl NamesFile) -> Result<FileRef, ApiError> {
    match (req.memory_id(), req.path()) {
        (Some(id), _) => Ok(FileRef::Id(id.to_owned())),
        (None, Some(path)) => Ok(FileRef::Path(path.to_owned())),
        (None, None) => Err(ApiError::invalid("give a path or a memory_id")),
    }
}

fn entry_json(e: &Entry, now: DateTime<Utc>) -> Value {
    let mut v = json!({
        "entryId": e.entry_id,
        "text": keep_memory::codec::bullet_text(&e.text),
        "createdAt": e.created_at,
        "updatedAt": e.updated_at,
    });
    let a = &e.annotation;
    if let Some(kind) = &a.kind {
        v["kind"] = json!(kind);
    }
    if !a.fields.is_empty() {
        v["fields"] = json!(a.fields);
    }
    if !a.sources.is_empty() {
        v["sources"] = json!(a.sources);
    }
    if let Some(t) = a.expires_at {
        v["expiresAt"] = json!(t);
        if a.expired(now) {
            v["expired"] = json!(true);
        }
    }
    v
}

fn entry_write_json(scope: &Scope, out: &EntryOutcome) -> Value {
    let mut v = write_json(scope, &out.write);
    v["path"] = json!(out.path);
    if let Some(e) = &out.entry {
        v["entry"] = entry_json(e, Utc::now());
    }
    v
}

fn exists_conflict(path: &str, v: &FileView) -> ApiError {
    ApiError::conflict(format!(
        "{path} already exists; read it and pass its revisionId as expected_revision_id"
    ))
    .with_reason("EXPECTED_REVISION_REQUIRED")
    .with_details(json!({ "memoryId": v.file.memory_id, "current": head_json(&v.head()) }))
}

fn budget_cap(what: &str, asked: usize, cap: usize) -> ApiError {
    ApiError::new(
        ErrorCode::BudgetExceeded,
        format!("{what} is {asked}; the most allowed is {cap}"),
    )
    .with_details(json!({ "requested": asked, "max": cap }))
}

fn rebuild_rounds(queued: usize) -> usize {
    queued.div_ceil(64) + REBUILD_EXTRA_ROUNDS
}

fn allowance(tokens: Option<usize>) -> Result<EvidenceAllowance, ApiError> {
    let tokens = tokens.unwrap_or(DEFAULT_EVIDENCE_TOKENS);
    if tokens == 0 {
        return Err(ApiError::invalid("budget_tokens must be at least 1"));
    }
    if tokens > MAX_EVIDENCE_TOKENS {
        return Err(budget_cap("budget_tokens", tokens, MAX_EVIDENCE_TOKENS));
    }
    Ok(EvidenceAllowance::new(tokens))
}

fn as_of(known: Option<&str>, valid: Option<&str>) -> Result<AsOf, ApiError> {
    Ok(AsOf {
        known_at: parse_time_opt("as_of", known)?,
        valid_at: parse_time_opt("valid_at", valid)?,
    })
}

pub fn parse_time(field: &str, s: &str) -> Result<DateTime<Utc>, ApiError> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc())
        .ok_or_else(|| ApiError::invalid(format!("{field} must be RFC 3339 or YYYY-MM-DD")))
}

fn parse_time_opt(field: &str, s: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    s.map(|s| parse_time(field, s)).transpose()
}

fn content_id(episodes: &[EpisodeInput]) -> String {
    let mut h = Sha256::new();
    for e in episodes {
        for part in [e.id.as_str(), e.speaker.as_str(), e.text.as_str()] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
    }
    format!("src_{}", &hex::encode(h.finalize())[..24])
}

fn toc_block_tokens(toc: &str, tokenizer: &dyn Tokenizer) -> usize {
    let body = json!({ "text": toc });
    tokenizer.count(&format!("\n{LABEL_KNOWLEDGE}\n{body}"))
}

fn enrichment_of(counts: &JobCounts) -> Value {
    let state = if counts.outstanding() > 0 {
        "pending"
    } else if counts.failed > 0 {
        "failed"
    } else {
        "complete"
    };
    json!({ "state": state, "jobs": counts })
}

fn with_root_cert(url: &str, ca: &std::path::Path) -> String {
    let path = ca.display().to_string();
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        let sep = if url.contains('?') { '&' } else { '?' };
        let mut enc = String::new();
        for b in path.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                enc.push(b as char);
            } else {
                enc.push_str(&format!("%{b:02X}"));
            }
        }
        format!("{url}{sep}sslrootcert={enc}")
    } else {
        format!("{url} sslrootcert='{path}'")
    }
}

fn warn_plaintext_qdrant(url: &str) {
    let Some(rest) = url.strip_prefix("http://") else {
        return;
    };
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    let local = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        || !host.contains('.');
    if !local {
        eprintln!(
            "keep: warning: KEEP_QDRANT_URL uses plain HTTP to {host}; use https:// for a remote Qdrant"
        );
    }
}

pub fn in_schema(url: &str, schema: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}options=-csearch_path%3D{schema},public")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_accept_rfc3339_and_dates() {
        assert_eq!(
            parse_time("t", "2025-03-04").unwrap().to_rfc3339(),
            "2025-03-04T00:00:00+00:00"
        );
        assert_eq!(
            parse_time("t", "2025-03-04T10:00:00+02:00")
                .unwrap()
                .to_rfc3339(),
            "2025-03-04T08:00:00+00:00"
        );
        assert_eq!(
            parse_time("t", "March").unwrap_err().code,
            ErrorCode::Invalid
        );
    }

    #[test]
    fn evidence_budgets_above_the_cap_are_refused_not_clamped() {
        let e = allowance(Some(MAX_EVIDENCE_TOKENS + 1)).unwrap_err();
        assert_eq!(e.code, ErrorCode::BudgetExceeded);
        assert_eq!(allowance(None).unwrap().limit(), DEFAULT_EVIDENCE_TOKENS);
    }
}
