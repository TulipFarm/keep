use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use keep_knowledge::engine::{EpisodeInput, SourceInput};
use keep_knowledge::session_extract::{
    ExtractionCache, FactKind, SessionExtractor, SessionInput, SessionTurn,
};
use keep_knowledge::session_summary::SessionSummarizer;
use keep_knowledge::{Knowledge, ManualClock, SourceKind};
use keep_providers::{ChatModel, ProviderError, timing};
use serde::{Deserialize, Serialize};

pub use keep_knowledge::assembly::{EVIDENCE_HEADER, FACTS_HEADER, SUMMARIES_HEADER};
pub use keep_knowledge::session_extract::claims_for;

use crate::dataset::{History, Session};
use crate::manifest::ModelSpec;

pub const DEFAULT_CACHE_DIR: &str = ".keep-cache/extractions";

pub fn cache_dir() -> PathBuf {
    std::env::var_os("KEEP_EXTRACT_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CACHE_DIR))
}

pub fn cache() -> ExtractionCache {
    ExtractionCache::new(cache_dir())
}

pub fn session_input(s: &Session) -> SessionInput {
    SessionInput {
        id: s.id.clone(),
        date: s.date,
        turns: s
            .turns
            .iter()
            .filter(|t| !t.text.trim().is_empty())
            .map(|t| SessionTurn {
                id: t.id.clone(),
                speaker: t.role.label().into(),
                assistant: t.role == keep_core::knowledge::Role::Assistant,
                text: t.text.clone(),
            })
            .collect(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtractStats {
    pub sessions: usize,
    pub cached: usize,
    pub called: usize,
    pub missing: usize,
    pub failed: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub ai_credits: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fatal: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

pub fn model_id(spec: &ModelSpec) -> String {
    let kind = serde_json::to_value(spec.provider)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    format!("{kind}:{}@{}", spec.model, spec.revision)
}

pub fn extractor(spec: &ModelSpec, model: Option<Arc<dyn ChatModel>>) -> SessionExtractor {
    let cache = if spec.provider == crate::manifest::ProviderKind::Mock {
        ExtractionCache::new(std::env::temp_dir().join("keep-mock-extractions"))
    } else {
        cache()
    };
    SessionExtractor::new(model, model_id(spec), Some(cache), spec.max_output_tokens)
}

pub fn stats_warnings(stats: &ExtractStats) -> Vec<String> {
    let mut out = Vec::new();
    if stats.missing > 0 {
        out.push(format!(
            "{} of {} sessions have no cached fact extraction and no extraction model to call; k3 and mk3 see no facts from them (run `keep-bench extract` first)",
            stats.missing, stats.sessions
        ));
    }
    if stats.failed > 0 {
        out.push(format!(
            "fact extraction failed for {} of {} sessions; k3 and mk3 see no facts from them: {}",
            stats.failed,
            stats.sessions,
            stats.errors.join("; ")
        ));
    }
    out
}

pub trait SessionPass: Send + Sync + 'static {
    fn what(&self) -> &'static str;
    fn key(&self, session: &SessionInput) -> String;
    fn is_cached(&self, session: &SessionInput) -> bool;
    fn has_model(&self) -> bool;
    fn read(
        &self,
        session: &SessionInput,
    ) -> impl std::future::Future<Output = Result<PassReply, ProviderError>> + Send;
}

pub struct PassReply {
    pub cached: bool,
    pub usage: keep_providers::Usage,
    pub ai_credits: Option<f64>,
}

impl SessionPass for SessionExtractor {
    fn what(&self) -> &'static str {
        "fact extraction"
    }
    fn key(&self, session: &SessionInput) -> String {
        SessionExtractor::key(self, session)
    }
    fn is_cached(&self, session: &SessionInput) -> bool {
        SessionExtractor::is_cached(self, session)
    }
    fn has_model(&self) -> bool {
        SessionExtractor::has_model(self)
    }
    async fn read(&self, session: &SessionInput) -> Result<PassReply, ProviderError> {
        let x = self.extract(session).await?;
        Ok(PassReply {
            cached: x.cached,
            usage: x.usage,
            ai_credits: x.ai_credits,
        })
    }
}

impl SessionPass for SessionSummarizer {
    fn what(&self) -> &'static str {
        "session summary"
    }
    fn key(&self, session: &SessionInput) -> String {
        SessionSummarizer::key(self, session)
    }
    fn is_cached(&self, session: &SessionInput) -> bool {
        SessionSummarizer::is_cached(self, session)
    }
    fn has_model(&self) -> bool {
        SessionSummarizer::has_model(self)
    }
    async fn read(&self, session: &SessionInput) -> Result<PassReply, ProviderError> {
        let x = self.summarize(session).await?;
        Ok(PassReply {
            cached: x.cached,
            usage: x.usage,
            ai_credits: x.ai_credits,
        })
    }
}

pub const SUMMARY_MAX_OUTPUT_TOKENS: u32 = 400;

pub fn summarizer(spec: &ModelSpec, model: Option<Arc<dyn ChatModel>>) -> SessionSummarizer {
    let cache = if spec.provider == crate::manifest::ProviderKind::Mock {
        ExtractionCache::new(std::env::temp_dir().join("keep-mock-extractions"))
    } else {
        cache()
    };
    SessionSummarizer::new(
        model,
        model_id(spec),
        Some(cache),
        spec.max_output_tokens.min(SUMMARY_MAX_OUTPUT_TOKENS),
    )
}

pub fn summary_warnings(stats: &ExtractStats) -> Vec<String> {
    let mut out = Vec::new();
    if stats.missing > 0 {
        out.push(format!(
            "{} of {} sessions have no cached summary and no extraction model to call (run `keep-bench extract` first)",
            stats.missing, stats.sessions
        ));
    }
    if stats.failed > 0 {
        out.push(format!(
            "session summaries failed for {} of {} sessions: {}",
            stats.failed,
            stats.sessions,
            stats.errors.join("; ")
        ));
    }
    out
}

pub async fn warm_cache<P: SessionPass>(
    extractor: Arc<P>,
    sessions: Vec<SessionInput>,
    concurrency: usize,
    max_attempts: u32,
) -> ExtractStats {
    let what = extractor.what();
    let mut stats = ExtractStats::default();
    let mut seen = BTreeSet::new();
    let mut pending = Vec::new();
    for s in sessions {
        if !seen.insert(extractor.key(&s)) {
            continue;
        }
        stats.sessions += 1;
        if extractor.is_cached(&s) {
            stats.cached += 1;
        } else {
            pending.push(s);
        }
    }
    if !extractor.has_model() {
        stats.missing = pending.len();
        return stats;
    }
    let total = pending.len();
    let gate = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tasks = tokio::task::JoinSet::new();
    for s in pending {
        let (extractor, gate, stop) = (extractor.clone(), gate.clone(), stop.clone());
        tasks.spawn(async move {
            let _permit = gate.acquire_owned().await.expect("semaphore open");
            let mut attempts = 0;
            loop {
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return (s.id, Err((false, "stopped after a fatal error".to_owned())));
                }
                attempts += 1;
                match extractor.read(&s).await {
                    Ok(x) => return (s.id, Ok(x)),
                    Err(e) => {
                        if e.fatal() {
                            stop.store(true, std::sync::atomic::Ordering::SeqCst);
                            return (s.id, Err((true, e.to_string())));
                        }
                        if !e.retryable() || attempts >= max_attempts.max(1) {
                            return (s.id, Err((false, e.to_string())));
                        }
                        tokio::time::sleep(e.retry_delay(attempts)).await;
                    }
                }
            }
        });
    }
    let tag = if what == "fact extraction" {
        "extract"
    } else {
        "summarize"
    };
    let mut done = 0;
    while let Some(r) = tasks.join_next().await {
        done += 1;
        match r {
            Ok((_, Ok(x))) => {
                if x.cached {
                    stats.cached += 1;
                } else {
                    stats.called += 1;
                    stats.input_tokens += x.usage.input_tokens;
                    stats.output_tokens += x.usage.output_tokens;
                    stats.ai_credits += x.ai_credits.unwrap_or(0.0);
                }
            }
            Ok((id, Err((fatal, e)))) => {
                stats.failed += 1;
                if fatal && stats.fatal.is_none() {
                    stats.fatal = Some(format!("{what}: {e}"));
                }
                if stats.errors.len() < 10 {
                    stats.errors.push(format!("{id}: {e}"));
                }
            }
            Err(e) => {
                stats.failed += 1;
                if stats.errors.len() < 10 {
                    stats.errors.push(format!("{what} task: {e}"));
                }
            }
        }
        if done % 100 == 0 || done == total {
            eprintln!(
                "[{tag}] {done}/{total} sessions; {} called, {} failed, {:.1} credits",
                stats.called, stats.failed, stats.ai_credits
            );
        }
    }
    stats
}

#[derive(Clone, Debug, Default)]
pub struct IngestedFacts {
    pub sessions: usize,
    pub missing: usize,
    pub claims: usize,
    pub preferences: Vec<Preference>,
    pub source_times: HashMap<String, crate::v5::SourceSnippet>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preference {
    pub said: Option<chrono::DateTime<chrono::Utc>>,
    pub attribute: String,
    pub value: String,
    pub statement: String,
    pub turns: Vec<String>,
}

impl Preference {
    pub fn fact_key(&self) -> (String, String) {
        (self.attribute.clone(), self.value.clone())
    }
}

pub async fn ingest_facts(
    k: &Knowledge,
    clock: &ManualClock,
    corpus: &str,
    history: &History,
    extractor: &SessionExtractor,
) -> anyhow::Result<IngestedFacts> {
    let _t = timing::span("bench.facts_corpus").items(1);
    k.delete_corpus(corpus).await?;
    let label = extractor.evidence_label();
    let mut out = IngestedFacts {
        source_times: crate::v5::source_annotations(history),
        ..Default::default()
    };
    let mut sessions: Vec<_> = history.sessions.iter().collect();
    sessions.sort_by_key(|s| s.date.unwrap_or(chrono::DateTime::UNIX_EPOCH));
    for s in sessions {
        let at = s.date.unwrap_or(chrono::DateTime::UNIX_EPOCH);
        clock.set(at);
        let input = session_input(s);
        out.sessions += 1;
        let episodes: Vec<EpisodeInput> = input
            .turns
            .iter()
            .map(|t| EpisodeInput {
                id: t.id.clone(),
                speaker: t.speaker.clone(),
                occurred_at: s.date,
                text: t.text.clone(),
            })
            .collect();
        if episodes.is_empty() {
            continue;
        }
        k.ingest(
            corpus,
            SourceInput {
                id: s.id.clone(),
                partition: crate::knowledge_arm::PARTITION.into(),
                collection: crate::knowledge_arm::COLLECTION.into(),
                title: format!(
                    "Session {} ({})",
                    s.id,
                    s.date_raw.as_deref().unwrap_or("date unknown")
                ),
                metadata: Default::default(),
                kind: SourceKind::Conversation,
            },
            episodes,
        )
        .await?;
        let facts = match extractor.cached(&input) {
            Some(r) => r?.facts,
            None => {
                out.missing += 1;
                continue;
            }
        };
        out.preferences.extend(
            facts
                .iter()
                .filter(|f| f.kind == FactKind::Preference)
                .map(|f| Preference {
                    said: s.date,
                    attribute: f.attribute.clone(),
                    value: f.value.clone(),
                    statement: f.statement.clone(),
                    turns: f.turns.clone(),
                }),
        );
        let claims = claims_for(&facts);
        out.claims += k.apply_claims(corpus, &label, &claims).await?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keep_knowledge::model::TimeBasis;

    #[test]
    fn events_keep_their_date_in_the_object_and_states_supersede() {
        use keep_knowledge::session_extract::SessionFact;
        let at = chrono::DateTime::parse_from_rfc3339("2023-05-02T00:00:00Z")
            .unwrap()
            .to_utc();
        let fact = |kind| SessionFact {
            subject: "user".into(),
            attribute: "bought_item".into(),
            value: "lens".into(),
            kind,
            valid_from: Some(at),
            basis: TimeBasis::Explicit,
            when: Some("today".into()),
            turns: vec!["s:0".into()],
            confidence: 0.9,
            statement: "On 2023-05-02 the user bought a lens.".into(),
        };
        let c = claims_for(&[fact(FactKind::Event), fact(FactKind::State)]);
        assert_eq!(c[0].claim.object, "lens @ 2023-05-02");
        assert!(!c[0].single_valued);
        assert_eq!(c[1].claim.object, "lens");
        assert!(c[1].single_valued);
        assert_eq!(
            c[1].text.as_deref(),
            Some("On 2023-05-02 the user bought a lens.")
        );
        assert_eq!(c[1].episodes, vec!["s:0"]);
    }
}
