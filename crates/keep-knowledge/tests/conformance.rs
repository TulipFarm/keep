use std::sync::Arc;

use async_trait::async_trait;
use keep_knowledge::engine::{EpisodeInput, ExternalClaim, SourceInput, day, namespace};
use keep_knowledge::extract::{Claim, FactExtractor, RuleExtractor};
use keep_knowledge::model::{
    Episode, FactStatus, JobCounts, JobKind, JobState, Lane, NewJob, TimeBasis, digest_hex,
};
use keep_knowledge::summary::{StoredSummary, SummarySaved, content_digest};
use keep_knowledge::temporal::ValidMatch;
use keep_knowledge::{
    Access, AsOf, EvidenceAllowance, Fetched, IndexRequest, ItemRef, Knowledge, KnowledgeConfig,
    KnowledgeError, LexicalMode, ManualClock, SearchRequest, SourceKind, profile,
};
use keep_providers::{EmbedResponse, Embedder, HashEmbedder, ProviderError, Reranker};
use keep_store::Bm25Params;

struct Env {
    k: Knowledge,
    clock: Arc<ManualClock>,
}

impl Env {
    fn new(k: Knowledge) -> Self {
        let clock = Arc::new(ManualClock::new(day(2024, 1, 1)));
        Self {
            k: k.with_clock(clock.clone()),
            clock,
        }
    }
}

fn source(id: &str, partition: &str, collection: &str, title: &str) -> SourceInput {
    SourceInput {
        id: id.into(),
        partition: partition.into(),
        collection: collection.into(),
        title: title.into(),
        kind: SourceKind::Conversation,
        metadata: Default::default(),
    }
}

fn turn(id: &str, at: chrono::DateTime<chrono::Utc>, text: &str) -> EpisodeInput {
    EpisodeInput {
        id: id.into(),
        speaker: "user".into(),
        occurred_at: Some(at),
        text: text.into(),
    }
}

fn everyone() -> Access {
    Access::to(["team", "hr"])
}

fn search_req(corpus: &str, access: Access, query: &str, as_of: AsOf) -> SearchRequest {
    SearchRequest {
        corpus: corpus.into(),
        access,
        query: query.into(),
        as_of,
        limit: 10,
    }
}

type FoundFact = (
    String,
    FactStatus,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<ValidMatch>,
);

async fn facts_found(k: &Knowledge, corpus: &str, query: &str, as_of: AsOf) -> Vec<FoundFact> {
    facts_seen(k, corpus, &everyone(), query, as_of).await
}

async fn facts_seen(
    k: &Knowledge,
    corpus: &str,
    access: &Access,
    query: &str,
    as_of: AsOf,
) -> Vec<FoundFact> {
    let res = k
        .search(
            &search_req(corpus, access.clone(), query, as_of),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    let mut out = Vec::new();
    for h in res.hits {
        if let ItemRef::Fact(id) = &h.item {
            let f = k
                .fetch(corpus, access, id, as_of, &mut EvidenceAllowance::default())
                .await
                .unwrap();
            let Fetched::Fact { fact, .. } = f.item else {
                panic!("fact id fetched a chunk")
            };
            let s = h.fact.unwrap();
            out.push((fact.object, s.status, s.valid_to, s.valid_match));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

async fn suite(label: &str, env: &Env) {
    eprintln!("[{label}] idempotent ingest");
    idempotent_ingest(env).await;
    eprintln!("[{label}] contradiction and as-of");
    contradiction_and_as_of(env).await;
    eprintln!("[{label}] external claims");
    external_claims(env).await;
    eprintln!("[{label}] hybrid search");
    hybrid_search(env).await;
    eprintln!("[{label}] permissions");
    permissions(env).await;
    eprintln!("[{label}] forget");
    forget(env).await;
    eprintln!("[{label}] forget many");
    forget_many(env).await;
    eprintln!("[{label}] forget partition");
    forget_partition(env).await;
    eprintln!("[{label}] evidence budget");
    evidence_budget(env).await;
    eprintln!("[{label}] traverse");
    traverse(env).await;
    eprintln!("[{label}] graph");
    graph(env).await;
    eprintln!("[{label}] table of contents");
    table_of_contents(env).await;
    eprintln!("[{label}] projection rebuild");
    projection_rebuild(env).await;
    repeated_projection_jobs(env).await;
    eprintln!("[{label}] source allowlist");
    source_allowlist(env).await;
    eprintln!("[{label}] source revision");
    source_revision(env).await;
    eprintln!("[{label}] allowlist hides supersession");
    allowlist_hides_supersession(env).await;
    eprintln!("[{label}] allowlist hides aliases");
    allowlist_hides_aliases(env).await;
    eprintln!("[{label}] retried document reuses vectors");
    retried_document_reuses_vectors(env).await;
    eprintln!("[{label}] source jobs stay in their source");
    source_jobs_stay_in_their_source(env).await;
    eprintln!("[{label}] source jobs stop at the deadline");
    source_jobs_stop_at_the_deadline(env).await;
    eprintln!("[{label}] bulk jobs wait their turn");
    bulk_jobs_wait_their_turn(env).await;
    eprintln!("[{label}] finished jobs are pruned oldest first");
    finished_jobs_are_pruned_oldest_first(env).await;
    eprintln!("[{label}] summaries wait for quiet and are claimed once");
    summaries_wait_for_quiet_and_are_claimed_once(env).await;
}

async fn summaries_wait_for_quiet_and_are_claimed_once(env: &Env) {
    let c = "summary_queue";
    let quiet = chrono::Duration::minutes(10);
    let lease = chrono::Duration::minutes(5);
    let k = env
        .k
        .sharing_storage(env.clock.clone())
        .with_summaries_after(quiet);
    let ledger = k.ledger();
    let start = env.k.now();
    let at = |minutes: i64| start + chrono::Duration::minutes(minutes);
    let say = async |id: &str, text: &str| {
        let from = source("standup", "team", "talks", "Standup");
        k.ingest(c, from, vec![turn(id, day(2024, 1, 1), text)])
            .await
            .unwrap();
    };
    let summary = |text: &str, digest: String| StoredSummary {
        text: text.into(),
        model: "stub".into(),
        prompt_version: "v1".into(),
        digest,
        created_at: start,
    };
    let digest = async || content_digest(&ledger.source_episodes(c, "standup").await.unwrap());

    say("s1", "Lena leads Zephyr.").await;
    env.clock.set(at(6));
    say("s2", "Priya joined.").await;
    say("s2", "Priya joined.").await;
    assert_eq!(ledger.claim_summary(at(15), lease).await.unwrap(), None);
    let crashed = ledger.claim_summary(at(16), lease).await.unwrap().unwrap();
    assert_eq!((crashed.corpus.as_str(), crashed.attempts), (c, 0));
    assert_eq!(crashed.source_id, "standup");
    assert_eq!(ledger.claim_summary(at(20), lease).await.unwrap(), None);
    let held = ledger.claim_summary(at(21), lease).await.unwrap().unwrap();

    ledger.finish_summary(&crashed).await.unwrap();
    ledger.postpone_summary(&held, at(30), 1).await.unwrap();
    assert_eq!(ledger.claim_summary(at(29), lease).await.unwrap(), None);
    let retried = ledger.claim_summary(at(30), lease).await.unwrap().unwrap();
    assert_eq!(retried.attempts, 1);

    let old = digest().await;
    env.clock.set(at(31));
    say("s3", "Tomas left.").await;
    let outdated = summary("Lena and Priya.", old);
    let saved = ledger.save_summary(c, "standup", &outdated).await.unwrap();
    assert_eq!(saved, SummarySaved::Changed);
    assert_eq!(ledger.summary(c, "standup").await.unwrap(), None);
    ledger.finish_summary(&retried).await.unwrap();
    ledger.postpone_summary(&retried, at(32), 5).await.unwrap();
    assert_eq!(ledger.claim_summary(at(40), lease).await.unwrap(), None);
    let last = ledger.claim_summary(at(41), lease).await.unwrap().unwrap();
    assert_eq!(last.attempts, 0);

    let current = summary("Lena, Priya and Tomas.", digest().await);
    let saved = ledger.save_summary(c, "standup", &current).await.unwrap();
    assert_eq!(saved, SummarySaved::Saved);
    ledger.finish_summary(&last).await.unwrap();
    assert_eq!(ledger.claim_summary(at(900), lease).await.unwrap(), None);
    assert_eq!(ledger.summary(c, "standup").await.unwrap(), Some(current));
    assert_eq!(ledger.summary("elsewhere", "standup").await.unwrap(), None);

    say("s4", "Lena is away.").await;
    assert_eq!(ledger.summary(c, "standup").await.unwrap(), None);
    let late = summary("Lena is away.", digest().await);
    k.forget_source(c, "standup").await.unwrap().unwrap();
    let saved = ledger.save_summary(c, "standup", &late).await.unwrap();
    assert_eq!(saved, SummarySaved::SourceMissing);
    assert_eq!(ledger.claim_summary(at(900), lease).await.unwrap(), None);
    env.clock.set(start);
}

struct LaneProbe {
    inner: HashEmbedder,
    seen: std::sync::Mutex<Vec<Lane>>,
}

#[async_trait]
impl Embedder for LaneProbe {
    fn descriptor(&self) -> &keep_providers::ProviderDescriptor {
        self.inner.descriptor()
    }
    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
    async fn embed(&self, texts: &[String]) -> Result<EmbedResponse, ProviderError> {
        self.seen.lock().unwrap().push(Lane::current());
        self.inner.embed(texts).await
    }
}

async fn bulk_jobs_wait_their_turn(env: &Env) {
    let probe = Arc::new(LaneProbe {
        inner: HashEmbedder::new(256),
        seen: Default::default(),
    });
    let k = env
        .k
        .sharing_storage(env.clock.clone())
        .with_embedder(probe.clone());
    env.clock.set(day(2024, 9, 1));
    k.run_due_jobs(1000).await.unwrap();
    let corpora = ["lanes-a", "lanes-b", "lanes-c"];
    let text = |n: usize| format!("Mira Sato leads Project Heron{n}.");
    for c in corpora {
        let docs = (0..20)
            .map(|n| turn(&format!("{c}-{n}"), day(2024, 9, 1), &text(n)))
            .collect();
        let import = source("import", "team", "docs", "Import");
        k.ingest_in(Lane::Bulk, c, import, docs, false)
            .await
            .unwrap();
    }
    let c = corpora[2];
    let note = vec![turn(
        "note",
        day(2024, 9, 1),
        "Ravi Rao leads Project Teal.",
    )];
    k.ingest(c, source("note", "team", "chats", "Note"), note)
        .await
        .unwrap();

    let queue = k.ledger().job_queue(k.now()).await.unwrap();
    assert_eq!(queue.lane(Lane::Interactive).counts.pending, 2);
    assert_eq!(queue.lane(Lane::Bulk).counts.pending, 120);
    assert!(queue.lane(Lane::Bulk).oldest_due.is_some());

    probe.seen.lock().unwrap().clear();
    k.run_due_jobs(2).await.unwrap();
    let left = |jobs: Vec<keep_knowledge::model::Job>, lane: Lane| {
        jobs.iter()
            .filter(|j| j.lane == lane && j.state == JobState::Pending)
            .count()
    };
    let jobs = k.ledger().jobs(c).await.unwrap();
    assert_eq!(left(jobs.clone(), Lane::Interactive), 0, "{jobs:?}");
    assert_eq!(left(jobs, Lane::Bulk), 40, "bulk jobs waited");
    assert!(
        probe
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|l| *l == Lane::Interactive)
    );

    probe.seen.lock().unwrap().clear();
    k.run_due_jobs(3).await.unwrap();
    for c in corpora {
        let jobs = k.ledger().jobs(c).await.unwrap();
        let ran = jobs
            .iter()
            .filter(|j| j.lane == Lane::Bulk && j.state == JobState::Succeeded)
            .count();
        assert_eq!(ran, 8, "each corpus gets the same share");
    }
    assert!(probe.seen.lock().unwrap().iter().all(|l| *l == Lane::Bulk));
    k.run_due_jobs(1000).await.unwrap();
    for c in corpora {
        let jobs = k.ledger().jobs(c).await.unwrap();
        assert!(jobs.iter().all(|j| j.state == JobState::Succeeded));
        let made = jobs.iter().skip(40).filter(|j| j.lane == Lane::Bulk);
        assert!(made.count() > 0, "facts keep the lane of their import");
        k.delete_corpus(c).await.unwrap();
    }
}

async fn finished_jobs_are_pruned_oldest_first(env: &Env) {
    let ledger = env.k.ledger();
    let c = "prune_jobs";
    let t0 = day(2024, 10, 1);
    let jobs: Vec<NewJob> = (0..4)
        .map(|n| NewJob {
            kind: JobKind::Project,
            target: format!("point-{n}"),
            lane: Lane::Interactive,
        })
        .collect();
    ledger.enqueue(c, &jobs, t0).await.unwrap();
    let mut done = Vec::new();
    for hours in 0..3 {
        let at = t0 + chrono::Duration::hours(hours);
        let job = ledger
            .claim_jobs(c, Lane::Interactive, at, 1)
            .await
            .unwrap()
            .remove(0);
        assert!(ledger.complete_job(&job, at).await.unwrap());
        done.push(job.id);
    }
    let ids = |jobs: Vec<keep_knowledge::model::Job>| -> Vec<(i64, JobState)> {
        jobs.into_iter().map(|j| (j.id, j.state)).collect()
    };
    let all = ids(ledger.jobs(c).await.unwrap());
    let pending = all[3];
    assert_eq!(pending.1, JobState::Pending);

    let cutoff = t0 + chrono::Duration::days(1);
    for state in [JobState::Pending, JobState::Running, JobState::Failed] {
        assert_eq!(ledger.prune_jobs(state, cutoff, 10).await.unwrap(), 0);
    }
    let early = t0 + chrono::Duration::minutes(35);
    assert_eq!(
        ledger
            .prune_jobs(JobState::Succeeded, early, 10)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        ledger
            .prune_jobs(JobState::Succeeded, cutoff, 1)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        ids(ledger.jobs(c).await.unwrap()),
        [(done[2], JobState::Succeeded), pending],
        "the oldest finished jobs went first"
    );
    assert_eq!(
        ledger
            .prune_jobs(JobState::Succeeded, cutoff, 10)
            .await
            .unwrap(),
        1
    );
    assert_eq!(ids(ledger.jobs(c).await.unwrap()), [pending]);
    env.k.delete_corpus(c).await.unwrap();
}

struct Counting {
    inner: HashEmbedder,
    texts: std::sync::atomic::AtomicUsize,
    delay: std::time::Duration,
}

impl Counting {
    fn new(delay: std::time::Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: HashEmbedder::new(256),
            texts: Default::default(),
            delay,
        })
    }
    fn texts(&self) -> usize {
        self.texts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl Embedder for Counting {
    fn descriptor(&self) -> &keep_providers::ProviderDescriptor {
        self.inner.descriptor()
    }
    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
    async fn embed(&self, texts: &[String]) -> Result<EmbedResponse, ProviderError> {
        self.texts
            .fetch_add(texts.len(), std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.inner.embed(texts).await
    }
}

fn doc_batches() -> (SourceInput, Vec<EpisodeInput>, Vec<EpisodeInput>) {
    let at = day(2024, 9, 1);
    let para = |i: usize| {
        turn(
            &format!("p{i}"),
            at,
            &format!("Paragraph {i} describes the quarterly glacier survey route {i}."),
        )
    };
    (
        source("manual", "team", "docs", "Survey manual"),
        (0..3).map(para).collect(),
        (3..6).map(para).collect(),
    )
}

async fn retried_document_reuses_vectors(env: &Env) {
    let embedder = Counting::new(std::time::Duration::ZERO);
    let k = env
        .k
        .sharing_storage(env.clock.clone())
        .with_embedder(embedder.clone());
    let c = "retry_doc";
    env.clock.set(day(2024, 9, 1));
    let (src, first, second) = doc_batches();
    k.ingest_revision(c, src.clone(), first.clone())
        .await
        .unwrap();
    k.ingest(c, src.clone(), second.clone()).await.unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let embedded = embedder.texts();
    assert!(embedded >= 6, "every chunk embedded once: {embedded}");

    let again = k.ingest(c, src.clone(), second.clone()).await.unwrap();
    assert_eq!(
        (
            again.episodes_added,
            again.episodes_unchanged,
            again.jobs_enqueued
        ),
        (0, 3, 0),
        "{again:?}"
    );

    let replaced = k
        .ingest_revision(c, src.clone(), first.clone())
        .await
        .unwrap();
    assert_eq!(
        (
            replaced.episodes_added,
            replaced.episodes_unchanged,
            replaced.episodes_removed
        ),
        (0, 3, 3),
        "{replaced:?}"
    );
    let appended = k.ingest(c, src.clone(), second.clone()).await.unwrap();
    assert_eq!(appended.episodes_added, 3, "{appended:?}");
    let run = k.run_jobs(c, 10).await.unwrap();
    assert_eq!(run.failed, 0, "{run:?}");
    assert_eq!(embedder.texts(), embedded, "no chunk embedded twice");

    let eps = k.ledger().source_episodes(c, "manual").await.unwrap();
    let mut ids: Vec<&str> = eps.iter().map(|e| e.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["p0", "p1", "p2", "p3", "p4", "p5"]);
    let res = k
        .search(
            &search_req(c, everyone(), "glacier survey route 4", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(!res.hits.is_empty());
    let embedded = embedder.texts();

    let mut edited = first.clone();
    edited[0].text = "Paragraph 0 describes the coastal survey route 0.".into();
    k.ingest_revision(c, src.clone(), edited).await.unwrap();
    k.run_jobs(c, 10).await.unwrap();
    assert_eq!(embedder.texts(), embedded + 1, "only the edited chunk");
    env.clock.advance(chrono::Duration::hours(2));
    k.run_due_jobs(1000).await.unwrap();
    let reverted = k.ingest_revision(c, src, first).await.unwrap();
    assert!(reverted.replaced);
    k.run_jobs(c, 10).await.unwrap();
    assert_eq!(
        embedder.texts(),
        embedded + 2,
        "swept vector embedded again"
    );
    k.delete_corpus(c).await.unwrap();
}

async fn source_jobs_stay_in_their_source(env: &Env) {
    let k = &env.k;
    let c = "source_jobs";
    env.clock.set(day(2024, 9, 1));
    let (_, first, second) = doc_batches();
    k.ingest(c, source("backlog", "hr", "docs", "Backlog"), first)
        .await
        .unwrap();
    let backlog = k.unfinished_job_counts(c, "hr").await.unwrap();
    assert!(backlog.pending > 0, "{backlog:?}");
    k.ingest(c, source("fresh", "team", "docs", "Fresh"), second)
        .await
        .unwrap();
    let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let run = k.run_source_jobs(c, "fresh", far).await.unwrap();
    assert!(run.succeeded > 0, "{run:?}");
    assert_eq!((run.failed, run.deferred), (0, 0), "{run:?}");
    assert_eq!(
        k.unfinished_job_counts(c, "team")
            .await
            .unwrap()
            .outstanding(),
        0
    );
    assert_eq!(k.unfinished_job_counts(c, "hr").await.unwrap(), backlog);
    k.run_jobs(c, 10).await.unwrap();
    assert_eq!(
        k.unfinished_job_counts(c, "hr")
            .await
            .unwrap()
            .outstanding(),
        0
    );
    k.delete_corpus(c).await.unwrap();
}

async fn source_jobs_stop_at_the_deadline(env: &Env) {
    let slow = std::time::Duration::from_millis(150);
    let k = env
        .k
        .sharing_storage(env.clock.clone())
        .with_embedder(Counting::new(slow));
    let c = "source_deadline";
    env.clock.set(day(2024, 9, 1));
    let eps: Vec<EpisodeInput> = (0..3)
        .map(|i| {
            let text = (0..200)
                .map(|j| format!("Field note {i} line {j} logs ice depth and wind."))
                .collect::<Vec<_>>()
                .join("\n\n");
            turn(&format!("n{i}"), day(2024, 9, 1), &text)
        })
        .collect();
    k.ingest(c, source("notes", "team", "docs", "Notes"), eps)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_millis(100);
    let run = k.run_source_jobs(c, "notes", deadline).await.unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(run.deferred > 0, "{run:?}");
    let left = k.unfinished_job_counts(c, "team").await.unwrap();
    assert!(left.pending >= run.deferred as i64, "{left:?}");
    assert_eq!(
        left.outstanding(),
        left.pending,
        "nothing left claimed: {left:?}"
    );
    let rest = k.run_jobs(c, 20).await.unwrap();
    assert_eq!(
        (rest.succeeded as i64, rest.retried, rest.failed),
        (left.pending, 0, 0)
    );
    assert!(
        k.ledger()
            .jobs(c)
            .await
            .unwrap()
            .iter()
            .all(|j| j.attempts <= 1)
    );
    k.delete_corpus(c).await.unwrap();
}

async fn idempotent_ingest(env: &Env) {
    let k = &env.k;
    let c = "idem";
    let eps = vec![
        turn("t1", day(2024, 1, 2), "Mira Sato works at Northwind Labs."),
        turn("t2", day(2024, 1, 2), "Tomas Reyes leads Project Heron."),
    ];
    let first = k
        .ingest(c, source("s1", "team", "chats", "Kickoff"), eps.clone())
        .await
        .unwrap();
    assert!(first.source_created);
    assert_eq!(first.episodes_added, 2);
    assert!(first.jobs_enqueued > 0);

    let again = k
        .ingest(c, source("s1", "team", "chats", "Kickoff"), eps)
        .await
        .unwrap();
    assert!(!again.source_created);
    assert_eq!(again.episodes_added, 0);
    assert_eq!(again.episodes_unchanged, 2);
    assert_eq!(again.jobs_enqueued, 0);

    let changed = k
        .ingest(
            c,
            source("s1", "team", "chats", "Kickoff"),
            vec![turn("t1", day(2024, 1, 2), "Something else entirely.")],
        )
        .await;
    assert!(matches!(changed, Err(KnowledgeError::Conflict(_))));

    let moved = k
        .ingest(
            c,
            source("s1", "hr", "chats", "Kickoff"),
            vec![turn("t3", day(2024, 1, 3), "Hello.")],
        )
        .await;
    assert!(moved.is_err());

    k.run_jobs(c, 10).await.unwrap();
    let run = k.run_jobs(c, 10).await.unwrap();
    assert_eq!(run.succeeded + run.retried + run.failed, 0);
    let found = facts_found(k, c, "Mira Sato Northwind", AsOf::now()).await;
    let objects: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(
        objects,
        ["Northwind Labs", "Project Heron"],
        "one fact each"
    );
    k.delete_corpus(c).await.unwrap();
}

async fn contradiction_and_as_of(env: &Env) {
    let k = &env.k;
    let c = "temporal";
    env.clock.set(day(2024, 1, 10));
    k.ingest(
        c,
        source("jan", "team", "chats", "January catch-up"),
        vec![turn("j1", day(2024, 1, 10), "Mira Sato lives in Lisbon.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();

    env.clock.set(day(2024, 6, 1));
    k.ingest(
        c,
        source("jun", "team", "chats", "June catch-up"),
        vec![turn("u1", day(2024, 6, 1), "Mira Sato moved to Porto.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();

    let now = facts_found(k, c, "Mira Sato lives", AsOf::now()).await;
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(now[0].0, "Lisbon");
    assert_eq!(now[0].1, FactStatus::Superseded);
    assert_eq!(now[0].2, Some(day(2024, 6, 1)));
    assert_eq!(now[1].0, "Porto");
    assert_eq!(now[1].1, FactStatus::Active);
    assert_eq!(now[1].2, None);

    let march = facts_found(k, c, "Mira Sato lives", AsOf::valid_at(day(2024, 3, 1))).await;
    assert_eq!(march.len(), 1, "{march:?}");
    assert_eq!(march[0].0, "Lisbon");
    assert_eq!(march[0].3, Some(ValidMatch::Inside));

    let known = facts_found(k, c, "Mira Sato lives", AsOf::known_at(day(2024, 3, 1))).await;
    assert_eq!(known.len(), 1, "{known:?}");
    assert_eq!(known[0].0, "Lisbon");
    assert_eq!(known[0].1, FactStatus::Active);
    assert_eq!(known[0].2, None);

    let res = k
        .search(
            &search_req(c, everyone(), "Lisbon", AsOf::known_at(day(2023, 1, 1))),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(res.hits.is_empty());

    env.clock.set(day(2024, 7, 1));
    k.ingest(
        c,
        source("old", "team", "chats", "Old notes"),
        vec![turn("o1", day(2023, 5, 1), "Mira Sato lives in Faro.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let now = facts_found(k, c, "Mira Sato lives", AsOf::now()).await;
    let faro = now.iter().find(|f| f.0 == "Faro").expect("faro fact");
    assert_eq!(faro.1, FactStatus::Superseded);
    assert_eq!(faro.2, Some(day(2024, 1, 10)));
    let porto = now.iter().find(|f| f.0 == "Porto").unwrap();
    assert_eq!(porto.1, FactStatus::Active);
    k.delete_corpus(c).await.unwrap();
}

fn external(
    predicate: &str,
    object: &str,
    from: chrono::DateTime<chrono::Utc>,
    single_valued: bool,
    episodes: &[&str],
) -> ExternalClaim {
    ExternalClaim {
        claim: Claim {
            subject: "user".into(),
            subject_kind: "person".into(),
            predicate: predicate.into(),
            object: object.into(),
            object_kind: None,
            valid_from: Some(from),
            basis: TimeBasis::Observed,
            quote: String::new(),
        },
        text: Some(format!("The user's {predicate} is {object}.")),
        single_valued,
        episodes: episodes.iter().map(|e| e.to_string()).collect(),
    }
}

async fn external_claims(env: &Env) {
    let k = &env.k;
    let c = "external";
    let label = "session:test";
    env.clock.set(day(2024, 1, 10));
    k.ingest(
        c,
        source("s1", "team", "chats", "January"),
        vec![
            turn("s1:1", day(2024, 1, 10), "I work as an engineer."),
            turn("s1:2", day(2024, 1, 10), "I bought a zoom lens."),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let n = k
        .apply_claims(
            c,
            label,
            &[
                external("job_title", "engineer", day(2024, 1, 10), true, &["s1:1"]),
                external(
                    "bought_item",
                    "zoom lens",
                    day(2024, 1, 10),
                    false,
                    &["s1:2"],
                ),
                external("pet", "cat", day(2024, 1, 10), true, &["missing"]),
            ],
        )
        .await
        .unwrap();
    assert_eq!(n, 2, "a claim citing no known turn is skipped");

    env.clock.set(day(2024, 6, 1));
    k.ingest(
        c,
        source("s2", "team", "chats", "June"),
        vec![
            turn("s2:1", day(2024, 6, 1), "I'm a senior engineer now."),
            turn(
                "s2:2",
                day(2024, 6, 1),
                "Got a tripod, and I still love that lens.",
            ),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    k.apply_claims(
        c,
        label,
        &[
            external(
                "job_title",
                "senior engineer",
                day(2024, 6, 1),
                true,
                &["s2:1"],
            ),
            external("bought_item", "tripod", day(2024, 6, 1), false, &["s2:2"]),
            external(
                "bought_item",
                "zoom lens",
                day(2024, 6, 1),
                false,
                &["s2:2", "s1:2"],
            ),
        ],
    )
    .await
    .unwrap();

    let user = k
        .ledger()
        .find_entity(c, "team", "user")
        .await
        .unwrap()
        .expect("user entity");
    let mut facts = k
        .ledger()
        .facts_about(c, &["team".to_string()], &user.id, 50, None)
        .await
        .unwrap();
    facts.sort_by(|a, b| a.object.cmp(&b.object));
    let summary: Vec<(
        String,
        FactStatus,
        Option<chrono::DateTime<chrono::Utc>>,
        usize,
    )> = facts
        .iter()
        .map(|f| {
            let v = f.current().unwrap();
            (f.object.clone(), v.status, v.valid_to, f.evidence.len())
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "engineer".into(),
                FactStatus::Superseded,
                Some(day(2024, 6, 1)),
                1
            ),
            ("senior engineer".into(), FactStatus::Active, None, 1),
            ("tripod".into(), FactStatus::Active, None, 1),
            ("zoom lens".into(), FactStatus::Active, None, 2),
        ]
    );
    let lens = facts.iter().find(|f| f.object == "zoom lens").unwrap();
    assert_eq!(lens.text, "The user's bought_item is zoom lens.");
    assert!(lens.evidence.iter().all(|e| e.extractor == label));
    let whole = lens
        .evidence
        .iter()
        .find(|e| e.episode_id == "s1:2")
        .unwrap();
    assert_eq!(
        (whole.char_start, whole.quote.as_str()),
        (0, "I bought a zoom lens.")
    );
    assert_eq!(
        whole.char_end as usize,
        "I bought a zoom lens.".chars().count()
    );
    k.delete_corpus(c).await.unwrap();
}

async fn hybrid_search(env: &Env) {
    let k = &env.k;
    let c = "hybrid";
    env.clock.set(day(2024, 2, 1));
    k.ingest(
        c,
        source("s", "team", "chats", "Planning"),
        vec![
            turn("a", day(2024, 2, 1), "Tomas Reyes leads Project Heron."),
            turn(
                "b",
                day(2024, 2, 1),
                "The quarterly offsite is booked for the coast.",
            ),
            turn(
                "c",
                day(2024, 2, 1),
                "Lunch options were discussed at length.",
            ),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let res = k
        .search(
            &search_req(c, everyone(), "who leads Project Heron", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(res.method.contains("rrf"), "{}", res.method);
    assert!(res.degraded.is_empty(), "{:?}", res.degraded);
    assert!(!res.hits.is_empty());
    assert!(res.hits.iter().any(|h| matches!(h.item, ItemRef::Fact(_))));
    assert!(res.hits.iter().any(|h| matches!(h.item, ItemRef::Chunk(_))));
    assert!(
        res.hits.iter().take(2).any(|h| h.text.contains("Heron")),
        "{:?}",
        res.hits
    );
    for (i, h) in res.hits.iter().enumerate() {
        assert_eq!(h.rank, i + 1);
        assert!(h.citation.reference.starts_with("keep:"));
        assert!(h.citation.quote.len() <= h.text.len() + 200);
    }
    let id = res.hits[0].item.point_id();
    let a = k.cite(c, &everyone(), &id).await.unwrap();
    let b = k.cite(c, &everyone(), &id).await.unwrap();
    assert_eq!(a, b);
    assert!(!a.is_empty());
    let ep = k
        .ledger()
        .episode(c, &a[0].episode_id)
        .await
        .unwrap()
        .unwrap();
    let span: String = ep
        .text
        .chars()
        .skip(a[0].char_start as usize)
        .take((a[0].char_end - a[0].char_start) as usize)
        .collect();
    assert_eq!(span, a[0].quote);
    k.delete_corpus(c).await.unwrap();
}

async fn permissions(env: &Env) {
    let k = &env.k;
    let c = "perm";
    env.clock.set(day(2024, 3, 1));
    k.ingest(
        c,
        source("pub", "team", "chats", "Team standup"),
        vec![turn(
            "p1",
            day(2024, 3, 1),
            "Mira Sato works on Project Heron.",
        )],
    )
    .await
    .unwrap();
    k.ingest(
        c,
        source("sec", "hr", "reviews", "Confidential Salary Review"),
        vec![turn(
            "h1",
            day(2024, 3, 1),
            "Mira Sato prefers remote work. Ingrid Falk works at Bluefin Partners.",
        )],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let team = Access::to(["team"]);
    let secret_words = [
        "Confidential",
        "Salary",
        "reviews",
        "Ingrid",
        "Bluefin",
        "remote",
    ];

    let res = k
        .search(
            &search_req(
                c,
                team.clone(),
                "Mira Sato remote work Bluefin",
                AsOf::now(),
            ),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    for h in &res.hits {
        for w in secret_words {
            assert!(!h.text.contains(w), "leaked {w} in {}", h.text);
            assert!(!h.citation.source_title.contains(w));
        }
    }
    let all = k
        .search(
            &search_req(c, everyone(), "Bluefin Partners", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    let secret = all
        .hits
        .iter()
        .find(|h| h.text.contains("Bluefin"))
        .expect("authorised caller sees it")
        .item
        .point_id();

    let none = k
        .search(
            &search_req(c, Access::default(), "Mira", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(none.hits.is_empty());

    let f = k
        .fetch(
            c,
            &team,
            &secret,
            AsOf::now(),
            &mut EvidenceAllowance::default(),
        )
        .await;
    assert!(matches!(f, Err(KnowledgeError::NotFound)), "{f:?}");
    let missing = k
        .fetch(
            c,
            &team,
            "fact_000000000000000000000000",
            AsOf::now(),
            &mut EvidenceAllowance::default(),
        )
        .await;
    assert!(matches!(missing, Err(KnowledgeError::NotFound)));
    assert!(matches!(
        k.cite(c, &team, &secret).await,
        Err(KnowledgeError::NotFound)
    ));

    let n = k
        .traverse(c, &team, "Mira Sato", 2, 10, AsOf::now())
        .await
        .unwrap();
    assert!(!n.nodes.is_empty());
    for e in &n.edges {
        assert_ne!(e.predicate, "prefers");
        assert!(!e.object.contains("Bluefin"));
    }
    for node in &n.nodes {
        assert_eq!(node.partition, "team");
    }

    for level in 0..=2u8 {
        let view = k
            .index(
                c,
                &team,
                &IndexRequest {
                    level,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let dump = format!("{} {:?}", view.text, view.entries);
        for w in secret_words {
            assert!(!dump.contains(w), "level {level} leaked {w}: {dump}");
        }
        assert_eq!(view.coverage.sources, 1, "level {level}");
        assert_eq!(view.coverage.episodes, 1);
        let full = k
            .index(
                c,
                &everyone(),
                &IndexRequest {
                    level,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(full.coverage.sources, 2);
        assert_ne!(full.generation, view.generation);
    }
    let full = k
        .index(
            c,
            &everyone(),
            &IndexRequest {
                level: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(full.text.contains("Ingrid Falk"), "{}", full.text);

    let empty = k
        .index(c, &Access::default(), &IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(empty.coverage.sources, 0);
    assert!(empty.entries.is_empty());
    k.delete_corpus(c).await.unwrap();
}

async fn forget(env: &Env) {
    let k = &env.k;
    let c = "forget";
    env.clock.set(day(2024, 4, 1));
    k.ingest(
        c,
        source("keep", "team", "chats", "Weekly sync"),
        vec![turn(
            "k1",
            day(2024, 4, 1),
            "Tomas Reyes works at Northwind Labs.",
        )],
    )
    .await
    .unwrap();
    k.ingest(
        c,
        source("drop", "team", "notes", "Garden Party Plans"),
        vec![
            turn(
                "d1",
                day(2024, 4, 2),
                "Tomas Reyes works at Northwind Labs.",
            ),
            turn("d2", day(2024, 4, 2), "Lena Park leads Project Juniper."),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();

    let before = k
        .index(
            c,
            &everyone(),
            &IndexRequest {
                level: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(before.text.contains("Juniper"), "{}", before.text);
    let toc_before = k
        .index(c, &everyone(), &IndexRequest::default())
        .await
        .unwrap();
    assert!(toc_before.text.contains("Garden Party Plans") || toc_before.text.contains("notes"));

    let juniper = k
        .search(
            &search_req(c, everyone(), "Lena Park Project Juniper", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    let juniper_ids: Vec<String> = juniper
        .hits
        .iter()
        .filter(|h| h.text.contains("Juniper"))
        .map(|h| h.item.point_id())
        .collect();
    assert!(!juniper_ids.is_empty());
    let point_ids_before = k.ledger().point_ids(c).await.unwrap();

    let report = k
        .forget_source(c, "drop")
        .await
        .unwrap()
        .expect("source existed");
    assert_eq!(report.episodes, 2);
    assert!(report.chunks >= 2);
    assert_eq!(report.facts_deleted, 1, "{report:?}");
    assert_eq!(report.facts_kept, 1, "{report:?}");
    assert_eq!(report.vectors_deferred, 0);
    assert!(report.vectors_deleted >= 3);
    assert!(k.forget_source(c, "drop").await.unwrap().is_none());

    let point_ids_after = k.ledger().point_ids(c).await.unwrap();
    assert!(point_ids_after.len() < point_ids_before.len());
    let vectors = k.vectors().unwrap();
    let ns = namespace(c, "team");
    let probe = keep_providers::HashEmbedder::new(256);
    let q =
        keep_providers::Embedder::embed(&probe, &["Lena Park leads Project Juniper.".to_string()])
            .await
            .unwrap()
            .vectors
            .remove(0);
    let hits = vectors
        .search(&k.config().collection, &ns, &q, 100)
        .await
        .unwrap();
    for id in &juniper_ids {
        assert!(!hits.iter().any(|h| &h.id == id), "vector {id} survived");
        assert!(!point_ids_after.contains(id));
        let f = k
            .fetch(
                c,
                &everyone(),
                id,
                AsOf::now(),
                &mut EvidenceAllowance::default(),
            )
            .await;
        assert!(matches!(f, Err(KnowledgeError::NotFound)));
    }
    assert_eq!(hits.len(), point_ids_after.len());
    let res = k
        .search(
            &search_req(c, everyone(), "Juniper", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(res.hits.iter().all(|h| !h.text.contains("Juniper")));

    let kept = facts_found(k, c, "Tomas Reyes Northwind", AsOf::now()).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].1, FactStatus::Active);

    for level in 0..=2u8 {
        let after = k
            .index(
                c,
                &everyone(),
                &IndexRequest {
                    level,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let dump = format!("{} {:?}", after.text, after.entries);
        for w in ["Garden Party", "Juniper", "Lena Park"] {
            assert!(!dump.contains(w), "level {level} still shows {w}");
        }
        assert_eq!(after.coverage.sources, 1);
        assert_ne!(after.generation, toc_before.generation);
    }

    let journal = k.ledger().erasure_journal().await.unwrap();
    let entry = journal.last().expect("journal entry");
    assert_eq!(entry.target_kind, "source");
    assert_eq!(entry.episodes, 2);
    let dump = format!("{journal:?}");
    for w in ["drop", "Garden", "Juniper", "Lena", "forget"] {
        assert!(!dump.contains(w), "journal holds {w}");
    }
    k.delete_corpus(c).await.unwrap();
}

async fn forget_many_corpus(k: &Knowledge, c: &str) {
    for (id, partition, texts) in [
        ("keep", "team", vec!["Tomas Reyes works at Northwind Labs."]),
        (
            "a",
            "team",
            vec![
                "Tomas Reyes works at Northwind Labs.",
                "Lena Park leads Project Juniper.",
            ],
        ),
        (
            "b",
            "team",
            vec![
                "Lena Park leads Project Juniper.",
                "Mira Chen leads Project Aspen.",
            ],
        ),
        ("c", "team", vec!["Omar Haddad works at Garden Analytics."]),
        ("ops", "ops", vec!["Mira Chen leads Project Aspen."]),
    ] {
        let turns = texts
            .iter()
            .enumerate()
            .map(|(i, t)| turn(&format!("{id}{i}"), day(2024, 5, 1), t))
            .collect();
        k.ingest(c, source(id, partition, "notes", id), turns)
            .await
            .unwrap();
    }
    k.run_jobs(c, 10).await.unwrap();
}

async fn forget_many(env: &Env) {
    let k = &env.k;
    env.clock.set(day(2024, 5, 1));
    let (one, many) = ("forget-one", "forget-many");
    forget_many_corpus(k, one).await;
    forget_many_corpus(k, many).await;
    let earlier = k.ledger().erasure_journal().await.unwrap().len();

    let mut serial = vec![];
    for id in ["b", "a", "c"] {
        serial.push((
            id.to_owned(),
            k.forget_source(one, id).await.unwrap().unwrap(),
        ));
    }
    let ids: Vec<String> = ["b", "missing", "a", "ops", "b", "c"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let batch = k.forget_sources(many, Some("team"), &ids).await.unwrap();
    assert_eq!(batch, serial);
    assert_eq!(batch[0].1.facts_deleted, 1, "{batch:?}");
    assert_eq!(batch[1].1.facts_deleted, 1, "{batch:?}");
    assert_eq!(batch[1].1.facts_kept, 1, "{batch:?}");
    assert!(
        k.forget_sources(many, None, &ids[..1])
            .await
            .unwrap()
            .is_empty()
    );

    let journal = k.ledger().erasure_journal().await.unwrap();
    let entries = |c: &str| -> Vec<(String, i64, i64, i64)> {
        journal[earlier..]
            .iter()
            .filter(|e| e.corpus_digest == digest_hex(&[c]))
            .map(|e| (e.target_digest.clone(), e.episodes, e.chunks, e.facts))
            .collect()
    };
    let (one_entries, many_entries) = (entries(one), entries(many));
    assert_eq!(many_entries.len(), 3);
    for (i, id) in ["b", "a", "c"].iter().enumerate() {
        assert_eq!(many_entries[i].0, digest_hex(&[many, id]));
        assert_eq!(
            many_entries[i].1..=many_entries[i].3,
            one_entries[i].1..=one_entries[i].3
        );
    }

    for c in [one, many] {
        assert!(k.ledger().source(c, "ops").await.unwrap().is_some());
        assert!(k.ledger().source(c, "a").await.unwrap().is_none());
        let kept = facts_found(k, c, "Tomas Reyes Northwind", AsOf::now()).await;
        assert!(kept.iter().any(|f| f.0.contains("Northwind")), "{c}");
        let gone = facts_found(k, c, "Lena Park Juniper", AsOf::now()).await;
        assert!(
            gone.iter().all(|f| !f.0.contains("Juniper")),
            "{c}: {gone:?}"
        );
        let res = k
            .search(
                &search_req(c, everyone(), "Juniper Garden Analytics", AsOf::now()),
                &mut EvidenceAllowance::default(),
            )
            .await
            .unwrap();
        assert!(
            res.hits
                .iter()
                .all(|h| !h.text.contains("Juniper") && !h.text.contains("Garden")),
            "{c}"
        );
        let names = k
            .index(
                c,
                &everyone(),
                &IndexRequest {
                    level: 2,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let dump = format!("{} {:?}", names.text, names.entries);
        for w in ["Lena Park", "Omar Haddad", "Garden Analytics"] {
            assert!(!dump.contains(w), "{c} still names {w}");
        }
        let points = k.ledger().point_ids(c).await.unwrap();
        let q = keep_providers::Embedder::embed(
            &keep_providers::HashEmbedder::new(256),
            &["Lena Park leads Project Juniper.".to_string()],
        )
        .await
        .unwrap()
        .vectors
        .remove(0);
        let mut found = 0;
        for partition in ["team", "ops"] {
            found += k
                .vectors()
                .unwrap()
                .search(&k.config().collection, &namespace(c, partition), &q, 100)
                .await
                .unwrap()
                .len();
        }
        assert_eq!(found, points.len(), "{c}");
        k.delete_corpus(c).await.unwrap();
    }
}

async fn forget_partition(env: &Env) {
    let k = &env.k;
    env.clock.set(day(2024, 5, 1));
    let c = "forget-partition";
    let neighbour = "forget-partition2";
    forget_many_corpus(k, c).await;
    forget_many_corpus(k, neighbour).await;
    let ledger = k.ledger();
    let failed = NewJob {
        kind: JobKind::Project,
        target: "gone".into(),
        lane: Lane::Interactive,
    };
    let unproject = NewJob {
        kind: JobKind::Unproject,
        target: format!("{}\u{1f}gone", namespace(c, "team")),
        lane: Lane::Bulk,
    };
    ledger
        .enqueue(c, &[failed, unproject], day(2024, 5, 1))
        .await
        .unwrap();
    let kept_before = ledger.source(c, "ops").await.unwrap();
    let neighbours_before = ledger.jobs(neighbour).await.unwrap().len();
    assert_eq!(
        ledger.partition_sources(c, Some("team"), 3).await.unwrap(),
        ["a", "b", "c"]
    );
    assert_eq!(
        ledger.partition_sources(c, None, 10).await.unwrap().len(),
        5
    );

    let out = k.forget_partition(c, Some("team")).await.unwrap();
    assert_eq!((out.sources, out.episodes), (4, 6));
    assert!(out.facts_deleted > 0);
    assert_eq!(out.vectors_deferred, 0);
    assert_eq!(
        ledger.partition_sources(c, None, 10).await.unwrap(),
        ["ops"]
    );
    assert_eq!(ledger.source(c, "ops").await.unwrap(), kept_before);
    let jobs = ledger.jobs(c).await.unwrap();
    assert!(jobs.iter().any(|j| j.kind == JobKind::Unproject));
    let points = ledger.point_ids(c).await.unwrap();
    let episodes: Vec<String> = ledger
        .source_episodes(c, "ops")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    for job in jobs.iter().filter(|j| j.kind != JobKind::Unproject) {
        assert!(
            points.contains(&job.target) || episodes.contains(&job.target),
            "{job:?}"
        );
    }

    let again = k.forget_partition(c, Some("team")).await.unwrap();
    assert_eq!((again.sources, again.chunks), (0, 0));
    let rest = k.forget_partition(c, None).await.unwrap();
    assert_eq!(rest.sources, 1);
    assert!(ledger.point_ids(c).await.unwrap().is_empty());
    assert_eq!(
        ledger
            .partition_sources(neighbour, None, 10)
            .await
            .unwrap()
            .len(),
        5
    );
    assert_eq!(
        ledger.jobs(neighbour).await.unwrap().len(),
        neighbours_before
    );
    for c in [c, neighbour] {
        k.delete_corpus(c).await.unwrap();
    }
}

fn only(ids: &[&str]) -> Access {
    everyone().only_sources(ids.iter().copied())
}

async fn source_allowlist(env: &Env) {
    let k = &env.k;
    let c = "allow";
    env.clock.set(day(2024, 7, 1));
    k.ingest(
        c,
        source("crowd", "team", "noise", "Noise"),
        (0..70)
            .map(|i| {
                turn(
                    &format!("n{i}"),
                    day(2024, 7, 1),
                    &format!("Heron budget heron budget review item {i}."),
                )
            })
            .collect(),
    )
    .await
    .unwrap();
    k.ingest(
        c,
        source("keep", "team", "docs", "Budget memo"),
        vec![
            turn("k1", day(2024, 7, 2), "The Heron budget memo was signed."),
            turn(
                "k2",
                day(2024, 7, 2),
                "Tomas Reyes works at Northwind Labs.",
            ),
            turn("k3", day(2024, 7, 2), "Mira Sato leads Project Heron."),
        ],
    )
    .await
    .unwrap();
    k.ingest(
        c,
        source("other", "team", "docs", "Juniper notes"),
        vec![
            turn(
                "o1",
                day(2024, 7, 3),
                "Tomas Reyes works at Northwind Labs.",
            ),
            turn("o2", day(2024, 7, 3), "Lena Park leads Project Juniper."),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 20).await.unwrap();
    let search = |access: Access, q: &str| {
        let req = SearchRequest {
            limit: 3,
            ..search_req(c, access, q, AsOf::now())
        };
        async move {
            k.search(&req, &mut EvidenceAllowance::default())
                .await
                .unwrap()
                .hits
        }
    };

    let hits = search(only(&["keep"]), "heron budget").await;
    assert!(
        hits.iter().any(|h| h.text.contains("memo was signed")),
        "{hits:?}"
    );
    assert!(hits.iter().all(|h| h.source_id == "keep"), "{hits:?}");
    assert!(hits.iter().all(|h| h.citation.source_id == "keep"));
    let unfiltered = search(everyone(), "heron budget").await;
    assert!(unfiltered.iter().all(|h| h.source_id == "crowd"));

    let docs = everyone().only_collections(["docs"]);
    let hits = search(docs.clone(), "heron budget").await;
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h.source_id == "keep"), "{hits:?}");
    let both = docs.only_sources(["other", "crowd"]);
    let hits = search(both, "heron budget memo").await;
    assert!(hits.iter().all(|h| h.source_id == "other"), "{hits:?}");

    assert!(search(only(&[]), "heron budget").await.is_empty());
    assert!(
        search(everyone().only_collections(Vec::<String>::new()), "heron")
            .await
            .is_empty()
    );

    let hits = search(only(&["other"]), "Tomas Reyes Northwind Labs").await;
    let fact = hits
        .iter()
        .find(|h| matches!(h.item, ItemRef::Fact(_)))
        .expect("fact hit");
    assert_eq!(fact.citation.source_id, "other");
    let fid = fact.item.point_id();
    let fetched = k
        .fetch(
            c,
            &only(&["other"]),
            &fid,
            AsOf::now(),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    let Fetched::Fact {
        fact, citations, ..
    } = fetched.item
    else {
        panic!("fact id fetched a chunk")
    };
    assert!(!fact.evidence.is_empty());
    assert!(fact.evidence.iter().all(|e| e.source_id == "other"));
    assert!(citations.iter().all(|c| c.source_id == "other"));
    let all = k.cite(c, &everyone(), &fid).await.unwrap();
    assert_eq!(
        all.iter()
            .map(|c| c.source_id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        2
    );
    let cited = k.cite(c, &only(&["keep"]), &fid).await.unwrap();
    assert!(!cited.is_empty());
    assert!(cited.iter().all(|c| c.source_id == "keep"));

    let other_ev = all
        .iter()
        .find(|c| c.source_id == "other")
        .unwrap()
        .reference
        .trim_start_matches("keep:")
        .to_string();
    let other_chunk = search(only(&["other"]), "Lena Park Juniper")
        .await
        .into_iter()
        .find(|h| matches!(h.item, ItemRef::Chunk(_)))
        .expect("chunk hit")
        .item
        .point_id();
    for id in [fid.as_str(), other_chunk.as_str(), other_ev.as_str()] {
        let crowd = only(&["crowd"]);
        assert!(matches!(
            k.cite(c, &crowd, id).await,
            Err(KnowledgeError::NotFound)
        ));
        if !id.starts_with("ev_") {
            let f = k
                .fetch(
                    c,
                    &crowd,
                    id,
                    AsOf::now(),
                    &mut EvidenceAllowance::default(),
                )
                .await;
            assert!(matches!(f, Err(KnowledgeError::NotFound)), "{id}");
        }
    }

    let none = k
        .traverse(c, &only(&["crowd"]), "Tomas Reyes", 2, 10, AsOf::now())
        .await
        .unwrap();
    assert!(none.nodes.is_empty() && none.edges.is_empty(), "{none:?}");
    let g = k
        .traverse(c, &only(&["other"]), "Tomas Reyes", 2, 10, AsOf::now())
        .await
        .unwrap();
    assert!(!g.edges.is_empty());
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"Northwind Labs"), "{names:?}");

    let level2 = IndexRequest {
        level: 2,
        ..Default::default()
    };
    let view = k.index(c, &only(&["keep"]), &level2).await.unwrap();
    let dump = format!("{} {:?}", view.text, view.entries);
    assert_eq!(view.coverage.sources, 1);
    for w in ["Juniper", "Lena Park"] {
        assert!(!dump.contains(w), "filtered index shows {w}: {dump}");
    }
    assert!(dump.contains("Tomas Reyes"), "{dump}");
    let toc = k
        .index(c, &only(&[]), &IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(toc.coverage.sources, 0);
    let full = k.index(c, &everyone(), &level2).await.unwrap();
    assert_eq!(full.coverage.sources, 3);
    assert!(format!("{:?}", full.entries).contains("Lena Park"));
    k.delete_corpus(c).await.unwrap();
}

async fn source_revision(env: &Env) {
    let k = &env.k;
    let c = "revise";
    env.clock.set(day(2024, 8, 1));
    let doc = |rev: &str| SourceInput {
        metadata: [
            ("url".to_string(), "https://example.com/doc/1".to_string()),
            ("revision".to_string(), rev.to_string()),
        ]
        .into(),
        ..source("doc", "team", "docs", "Handbook")
    };
    let first = k
        .ingest_revision(
            c,
            doc("1"),
            vec![turn("p1", day(2024, 8, 1), "Ravi Menon works at Contoso.")],
        )
        .await
        .unwrap();
    assert!(first.source_created && !first.replaced);
    k.run_jobs(c, 10).await.unwrap();
    let hits = k
        .search(
            &search_req(c, everyone(), "Ravi Menon Contoso", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap()
        .hits;
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| {
        h.citation.source_metadata.get("url").map(String::as_str)
            == Some("https://example.com/doc/1")
    }));
    let clash = k
        .ingest(
            c,
            doc("1"),
            vec![turn("p1", day(2024, 8, 2), "Ravi Menon works at Fabrikam.")],
        )
        .await;
    assert!(
        matches!(clash, Err(KnowledgeError::Conflict(_))),
        "{clash:?}"
    );
    let meta_clash = k.ingest(c, doc("2"), vec![]).await;
    assert!(matches!(meta_clash, Err(KnowledgeError::Conflict(_))));

    env.clock.set(day(2024, 8, 2));
    let second = k
        .ingest_revision(
            c,
            doc("2"),
            vec![turn("p1", day(2024, 8, 2), "Ravi Menon works at Fabrikam.")],
        )
        .await
        .unwrap();
    assert!(second.replaced && !second.source_created, "{second:?}");
    assert_eq!(second.episodes_added, 1);
    let old = k
        .search(
            &search_req(c, everyone(), "Contoso", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(
        old.hits.iter().all(|h| !h.text.contains("Contoso")),
        "{:?}",
        old.hits
    );
    k.run_jobs(c, 10).await.unwrap();
    let hits = k
        .search(
            &search_req(c, everyone(), "Ravi Menon Fabrikam", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap()
        .hits;
    assert!(hits.iter().any(|h| h.text.contains("Fabrikam")));
    assert!(hits.iter().all(|h| !h.text.contains("Contoso")));
    assert!(hits.iter().all(|h| {
        h.citation
            .source_metadata
            .get("revision")
            .map(String::as_str)
            == Some("2")
    }));
    let src = k.ledger().source(c, "doc").await.unwrap().unwrap();
    assert_eq!(src.metadata.get("revision").map(String::as_str), Some("2"));
    let point_ids = k.ledger().point_ids(c).await.unwrap();
    let probe = keep_providers::HashEmbedder::new(256);
    let q = keep_providers::Embedder::embed(&probe, &["Ravi Menon".to_string()])
        .await
        .unwrap()
        .vectors
        .remove(0);
    let vectors = k
        .vectors()
        .unwrap()
        .search(&k.config().collection, &namespace(c, "team"), &q, 100)
        .await
        .unwrap();
    assert_eq!(vectors.len(), point_ids.len());
    let journal = k.ledger().erasure_journal().await.unwrap();
    assert!(journal.iter().any(|e| e.target_kind == "source"));

    let same = k
        .ingest_revision(
            c,
            doc("2"),
            vec![turn("p1", day(2024, 8, 2), "Ravi Menon works at Fabrikam.")],
        )
        .await
        .unwrap();
    assert!(!same.replaced && same.episodes_unchanged == 1, "{same:?}");

    let mut big = doc("3");
    big.metadata = (0..17).map(|i| (format!("k{i}"), "v".into())).collect();
    assert!(matches!(
        k.ingest_revision(c, big, vec![]).await,
        Err(KnowledgeError::Invalid(_))
    ));
    k.delete_corpus(c).await.unwrap();
}

async fn allowlist_hides_supersession(env: &Env) {
    let k = &env.k;
    let c = "allow_versions";
    env.clock.set(day(2024, 1, 10));
    k.ingest(
        c,
        source("a", "team", "chats", "January"),
        vec![turn("a1", day(2024, 1, 10), "Mira Sato lives in Lisbon.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    env.clock.set(day(2024, 6, 1));
    k.ingest(
        c,
        source("b", "team", "chats", "June"),
        vec![turn("b1", day(2024, 6, 1), "Mira Sato moved to Porto.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let all = facts_found(k, c, "Mira Sato lives", AsOf::now()).await;
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0].1, FactStatus::Superseded);

    let a = only(&["a"]);
    for as_of in [AsOf::now(), AsOf::valid_at(day(2024, 9, 1))] {
        let seen = facts_seen(k, c, &a, "Mira Sato lives", as_of).await;
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].0, "Lisbon");
        assert_eq!(seen[0].1, FactStatus::Active, "{seen:?}");
        assert_eq!(seen[0].2, None, "{seen:?}");
    }
    let lisbon = k
        .search(
            &search_req(c, a.clone(), "Mira Sato Lisbon", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap()
        .hits
        .into_iter()
        .find(|h| matches!(h.item, ItemRef::Fact(_)))
        .expect("fact hit")
        .item
        .point_id();
    let fetched = k
        .fetch(
            c,
            &a,
            &lisbon,
            AsOf::now(),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    let Fetched::Fact { fact, summary, .. } = fetched.item else {
        panic!("fact id fetched a chunk")
    };
    assert_eq!(summary.status, FactStatus::Active);
    assert!(
        fact.versions.iter().all(|v| v.cause.is_none()),
        "{:?}",
        fact.versions
    );
    let current = fact.versions.iter().find(|v| v.is_current()).unwrap();
    assert_eq!(
        (current.status, current.valid_to),
        (FactStatus::Active, None)
    );

    let both = facts_seen(k, c, &only(&["a", "b"]), "Mira Sato lives", AsOf::now()).await;
    assert_eq!(both, all);
    k.delete_corpus(c).await.unwrap();
}

async fn allowlist_hides_aliases(env: &Env) {
    let k = &env.k;
    let c = "allow_alias";
    env.clock.set(day(2024, 2, 1));
    k.ingest(
        c,
        source("a", "team", "docs", "Staff"),
        vec![turn(
            "a1",
            day(2024, 2, 1),
            "Tomas Reyes works at Northwind Labs.",
        )],
    )
    .await
    .unwrap();
    k.ingest(
        c,
        source("b", "team", "docs", "Gossip"),
        vec![turn(
            "b1",
            day(2024, 2, 2),
            "Tomas Reyes, known as Tommy, joined Northwind.",
        )],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let a = only(&["a"]);
    let level2 = IndexRequest {
        level: 2,
        ..Default::default()
    };
    let full = k.index(c, &everyone(), &level2).await.unwrap();
    assert!(
        full.entries
            .iter()
            .any(|e| e.aliases.iter().any(|x| x == "Tommy")),
        "{:?}",
        full.entries
    );
    let view = k.index(c, &a, &level2).await.unwrap();
    let dump = format!("{} {:?}", view.text, view.entries);
    assert!(dump.contains("Tomas Reyes"), "{dump}");
    assert!(!dump.contains("Tommy"), "{dump}");

    let by_alias = k
        .traverse(c, &everyone(), "Tommy", 1, 10, AsOf::now())
        .await
        .unwrap();
    assert!(!by_alias.nodes.is_empty());
    let hidden = k
        .traverse(c, &a, "Tommy", 1, 10, AsOf::now())
        .await
        .unwrap();
    assert!(
        hidden.nodes.is_empty() && hidden.edges.is_empty(),
        "{hidden:?}"
    );
    let g = k
        .traverse(c, &a, "Tomas Reyes", 1, 10, AsOf::now())
        .await
        .unwrap();
    assert!(!g.edges.is_empty());
    assert!(
        g.nodes
            .iter()
            .all(|n| n.aliases.iter().all(|x| x != "Tommy")),
        "{:?}",
        g.nodes
    );
    k.delete_corpus(c).await.unwrap();
}

#[derive(Default)]
struct Gated {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    held: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl FactExtractor for Gated {
    fn id(&self) -> &str {
        RuleExtractor::ID
    }
    async fn extract(&self, ep: &Episode) -> Result<Vec<Claim>, ProviderError> {
        if !self.held.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        RuleExtractor.extract(ep).await
    }
}

async fn replace_during_extraction(env: Env) {
    let gate = Arc::new(Gated::default());
    let k = env.k.with_extractor(gate.clone());
    let c = "replace_race";
    env.clock.set(day(2024, 8, 1));
    let doc = |text: &str| {
        (
            source("doc", "team", "docs", "Handbook"),
            vec![turn("p1", day(2024, 8, 1), text)],
        )
    };
    let (src, eps) = doc("Ravi Menon works at Contoso.");
    k.ingest_revision(c, src, eps).await.unwrap();
    let swap = async {
        gate.started.notified().await;
        let (src, eps) = doc("Ravi Menon works at Fabrikam.");
        let report = k.ingest_revision(c, src, eps).await.unwrap();
        assert!(report.replaced, "{report:?}");
        gate.release.notify_one();
    };
    let (run, ()) = tokio::join!(k.run_jobs(c, 10), swap);
    run.unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let found = facts_found(&k, c, "Ravi Menon works", AsOf::now()).await;
    let objects: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(objects, ["Fabrikam"], "{found:?}");
    k.delete_corpus(c).await.unwrap();
}

async fn evidence_budget(env: &Env) {
    let k = &env.k;
    let c = "budget";
    env.clock.set(day(2024, 5, 1));
    let eps: Vec<EpisodeInput> = (0..30)
        .map(|i| {
            turn(
                &format!("e{i}"),
                day(2024, 5, 1),
                &format!(
                    "Status note {i}: the Heron migration moved forward and the rollout checklist grew longer again."
                ),
            )
        })
        .collect();
    k.ingest(c, source("s", "team", "chats", "Status"), eps)
        .await
        .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let mut allowance = EvidenceAllowance::new(60);
    let mut req = search_req(c, everyone(), "Heron migration rollout", AsOf::now());
    req.limit = 30;
    let res = k.search(&req, &mut allowance).await.unwrap();
    assert!(res.used_tokens <= 60);
    assert!(res.omitted > 0);
    assert!(!res.hits.is_empty());
    assert_eq!(allowance.used(), res.used_tokens);
    assert_eq!(EvidenceAllowance::default().limit(), 2000);
    let id = res.hits[0].item.point_id();
    let mut spent = EvidenceAllowance::new(1);
    let f = k.fetch(c, &everyone(), &id, AsOf::now(), &mut spent).await;
    assert!(
        matches!(f, Err(KnowledgeError::BudgetExhausted) | Ok(_)),
        "{f:?}"
    );
    if let Ok(f) = f {
        assert!(f.truncated);
    }
    assert!(spent.used() <= 1);
    k.delete_corpus(c).await.unwrap();
}

async fn traverse(env: &Env) {
    let k = &env.k;
    let c = "graph";
    env.clock.set(day(2024, 5, 1));
    k.ingest(
        c,
        source("s", "team", "chats", "Org chart"),
        vec![
            turn("a", day(2024, 5, 1), "Mira Sato works on Project Heron."),
            turn("b", day(2024, 5, 1), "Tomas Reyes works on Project Heron."),
            turn("c", day(2024, 5, 1), "Lena Park works on Project Heron."),
            turn("d", day(2024, 5, 1), "Tomas Reyes works at Northwind Labs."),
        ],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let one = k
        .traverse(c, &everyone(), "Mira Sato", 1, 10, AsOf::now())
        .await
        .unwrap();
    let names: Vec<&str> = one.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"Project Heron"), "{names:?}");
    assert!(!names.contains(&"Northwind Labs"));
    let two = k
        .traverse(c, &everyone(), "Mira Sato", 2, 10, AsOf::now())
        .await
        .unwrap();
    let names: Vec<&str> = two.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"Tomas Reyes"), "{names:?}");
    let narrow = k
        .traverse(c, &everyone(), "Project Heron", 1, 1, AsOf::now())
        .await
        .unwrap();
    assert_eq!(narrow.edges.len(), 1);
    assert!(narrow.truncated);
    k.delete_corpus(c).await.unwrap();
}

async fn graph(env: &Env) {
    let k = &env.k;
    let c = "graph";
    env.clock.set(day(2024, 9, 1));
    for (id, partition, text) in [
        ("pub", "team", "Mira Sato works on Project Heron."),
        ("sec", "hr", "Ingrid Falk works at Bluefin Partners."),
        ("more", "team", "Lena Park leads Project Juniper."),
    ] {
        k.ingest(
            c,
            source(id, partition, "docs", id),
            vec![turn(&format!("{id}1"), day(2024, 9, 1), text)],
        )
        .await
        .unwrap();
    }
    k.run_jobs(c, 20).await.unwrap();
    let names = |slice: &keep_knowledge::GraphSlice| {
        let mut n: Vec<String> = slice.entities.iter().map(|e| e.name.clone()).collect();
        n.sort();
        n
    };
    let source_ids = |slice: &keep_knowledge::GraphSlice| {
        let mut n: Vec<String> = slice.sources.iter().map(|s| s.id.clone()).collect();
        n.sort();
        n
    };

    let all = k.graph(c, &everyone(), 100).await.unwrap();
    assert_eq!(source_ids(&all), ["more", "pub", "sec"]);
    assert!(names(&all).contains(&"Bluefin Partners".to_string()));
    assert!(!all.truncated);
    for f in &all.facts {
        assert!(all.entities.iter().any(|e| e.id == f.subject));
    }

    let team = k.graph(c, &Access::to(["team"]), 100).await.unwrap();
    assert_eq!(source_ids(&team), ["more", "pub"]);
    assert!(team.facts.iter().all(|f| f.partition == "team"));
    for secret in ["Ingrid Falk", "Bluefin Partners"] {
        assert!(
            !names(&team).contains(&secret.to_string()),
            "leaked {secret}"
        );
    }

    let one = k.graph(c, &only(&["pub"]), 100).await.unwrap();
    assert_eq!(source_ids(&one), ["pub"]);
    assert!(names(&one).contains(&"Mira Sato".to_string()));
    assert!(!names(&one).contains(&"Lena Park".to_string()));

    let cut = k.graph(c, &everyone(), 1).await.unwrap();
    assert_eq!(cut.facts.len(), 1);
    assert!(cut.truncated);

    let none = k.graph(c, &Access::to(["nobody"]), 100).await.unwrap();
    assert!(none.sources.is_empty() && none.facts.is_empty() && none.entities.is_empty());
    k.delete_corpus(c).await.unwrap();
}

async fn table_of_contents(env: &Env) {
    let k = &env.k;
    let c = "toc";
    env.clock.set(day(2024, 6, 1));
    for i in 0..40 {
        k.ingest(
            c,
            source(
                &format!("s{i}"),
                "team",
                &format!("collection-{i:02}"),
                &format!("Meeting notes number {i} about the long running Heron programme"),
            ),
            vec![turn(
                &format!("t{i}"),
                day(2024, 1 + (i % 12) as u32, 1),
                &format!("Person{i} Example works on Project Heron."),
            )],
        )
        .await
        .unwrap();
    }
    k.run_jobs(c, 20).await.unwrap();
    let view = k
        .index(c, &everyone(), &IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(view.level, 0);
    assert!(view.tokens <= 640, "{}", view.tokens);
    assert!(view.truncated);
    assert!(view.text.contains("more"), "{}", view.text);
    assert_eq!(view.coverage.sources, 40);
    let again = k
        .index(c, &everyone(), &IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(view.text, again.text);
    assert_eq!(view.generation, again.generation);
    let next = k
        .index(
            c,
            &everyone(),
            &IndexRequest {
                level: 1,
                cursor: view.next_cursor,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(next.tokens <= 1000);
    let tiny = k
        .index(
            c,
            &everyone(),
            &IndexRequest {
                budget_tokens: Some(120),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(tiny.tokens <= 120, "{}", tiny.tokens);
    let entities = k
        .index(
            c,
            &everyone(),
            &IndexRequest {
                level: 2,
                prefix: Some("person1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!entities.entries.is_empty());
    assert!(
        entities
            .entries
            .iter()
            .all(|e| e.label.to_lowercase().starts_with("person1"))
    );
    assert!(entities.entries.iter().all(|e| !e.pointers.is_empty()));
    k.delete_corpus(c).await.unwrap();
}

async fn projection_rebuild(env: &Env) {
    let k = &env.k;
    let c = "rebuild";
    env.clock.set(day(2024, 7, 1));
    k.ingest(
        c,
        source("s", "team", "chats", "Notes"),
        vec![turn("a", day(2024, 7, 1), "Mira Sato leads Project Heron.")],
    )
    .await
    .unwrap();
    k.run_jobs(c, 10).await.unwrap();
    let ns = namespace(c, "team");
    let vectors = k.vectors().unwrap();
    vectors
        .delete_namespace(&k.config().collection, &ns)
        .await
        .unwrap();
    let rebuilt = k.rebuild_projection(c).await.unwrap();
    assert_eq!(rebuilt, k.ledger().point_ids(c).await.unwrap().len());
    let res = k
        .search(
            &search_req(c, everyone(), "Heron", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(!res.hits.is_empty());
    k.delete_corpus(c).await.unwrap();
}

async fn repeated_projection_jobs(env: &Env) {
    let k = &env.k;
    let c = "repeated-projection";
    env.clock.set(day(2024, 7, 1));
    k.ingest(
        c,
        source("s", "team", "chats", "Notes"),
        vec![turn("a", day(2024, 7, 1), "Mira Sato leads Project Heron.")],
    )
    .await
    .unwrap();
    assert!(k.rebuild_projection(c).await.unwrap() > 0);
    let run = k.run_jobs(c, 10).await.unwrap();
    assert_eq!((run.retried, run.failed), (0, 0), "{run:?}");
    let jobs = k.ledger().jobs(c).await.unwrap();
    assert!(
        jobs.iter().all(|j| j.state == JobState::Succeeded),
        "{jobs:?}"
    );
    k.delete_corpus(c).await.unwrap();
}

struct Flaky;

#[async_trait]
impl FactExtractor for Flaky {
    fn id(&self) -> &str {
        "flaky"
    }
    async fn extract(&self, _: &Episode) -> Result<Vec<Claim>, ProviderError> {
        Err(ProviderError::Timeout)
    }
}

async fn due_corpora(k: &Knowledge) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    while let Some(c) = k
        .ledger()
        .next_due_corpus(
            Lane::Interactive,
            out.last().map_or("", String::as_str),
            k.now(),
        )
        .await
        .unwrap()
    {
        out.push(c);
    }
    out
}

async fn job_retries(env: Env) {
    let k = env.k.with_extractor(Arc::new(Flaky));
    let c = "jobs";
    env.clock.set(day(2024, 8, 1));
    k.ingest(
        c,
        source("s", "team", "chats", "Notes"),
        vec![turn("a", day(2024, 8, 1), "Mira Sato leads Project Heron.")],
    )
    .await
    .unwrap();
    let queued = k.job_counts(c, "team").await.unwrap();
    assert!(queued.pending >= 2, "extract and project: {queued:?}");
    assert!(k.has_pending_jobs(c, "team").await.unwrap());
    assert!(!k.has_pending_jobs(c, "private").await.unwrap());
    assert_eq!(
        k.job_counts(c, "private").await.unwrap().outstanding(),
        0,
        "job counts are scoped to the partition"
    );
    assert!(due_corpora(&k).await.contains(&c.to_string()));
    let before = k.ledger().job_queue(k.now()).await.unwrap().total();
    assert!(before.counts.pending >= queued.pending, "{before:?}");
    assert!(
        before.oldest_due.is_some_and(|t| t <= k.now()),
        "{before:?}"
    );
    let first = k.run_jobs(c, 10).await.unwrap();
    assert_eq!(first.retried, 1, "{first:?}");
    let after = k.ledger().job_queue(k.now()).await.unwrap().total();
    assert_eq!(
        after.counts.pending,
        before.counts.pending - queued.pending,
        "{after:?}"
    );
    assert_eq!(
        after.counts.retry_scheduled,
        before.counts.retry_scheduled + 1
    );
    assert_eq!(after.counts.succeeded, 0, "finished jobs are not counted");
    let waiting = k.job_counts(c, "team").await.unwrap();
    assert_eq!((waiting.retry_scheduled, waiting.outstanding()), (1, 1));
    assert!(!k.has_pending_jobs(c, "team").await.unwrap());
    assert!(waiting.succeeded >= 1, "projection finished: {waiting:?}");
    let unfinished = k.unfinished_job_counts(c, "team").await.unwrap();
    assert_eq!(
        unfinished,
        JobCounts {
            succeeded: 0,
            ..waiting
        }
    );
    assert!(!due_corpora(&k).await.contains(&c.to_string()));
    assert_eq!(k.run_jobs(c, 10).await.unwrap().retried, 0);
    env.clock.advance(chrono::Duration::minutes(5));
    assert_eq!(k.run_due_jobs(1000).await.unwrap().retried, 1);
    env.clock.advance(chrono::Duration::minutes(5));
    let last = k.run_jobs(c, 10).await.unwrap();
    assert_eq!(last.failed, 1, "{last:?}");
    let left = k.ledger().job_queue(k.now()).await.unwrap().total();
    assert_eq!(left.counts.failed, before.counts.failed + 1, "{left:?}");
    let done = k.job_counts(c, "team").await.unwrap();
    assert_eq!((done.failed, done.outstanding()), (1, 0), "{done:?}");
    let jobs = k.ledger().jobs(c).await.unwrap();
    let extract = jobs
        .iter()
        .find(|j| j.state == JobState::Failed)
        .expect("failed job kept for inspection");
    assert_eq!(extract.attempts, 3);
    assert!(
        extract
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("timed out")
    );
    let res = k
        .search(
            &search_req(c, everyone(), "Heron", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(!res.hits.is_empty());
    assert!(res.hits.iter().all(|h| matches!(h.item, ItemRef::Chunk(_))));

    env.clock.advance(chrono::Duration::days(8));
    assert!(k.run_due_jobs(1000).await.unwrap().pruned >= 1);
    let left = k.ledger().jobs(c).await.unwrap();
    assert!(
        left.iter().all(|j| j.state == JobState::Failed) && left.len() == 1,
        "{left:?}"
    );
    let kept = k.job_counts(c, "team").await.unwrap();
    assert_eq!((kept.succeeded, kept.failed), (0, 1), "{kept:?}");
    env.clock.advance(chrono::Duration::days(23));
    assert_eq!(k.run_due_jobs(1000).await.unwrap().pruned, 1);
    assert!(k.ledger().jobs(c).await.unwrap().is_empty());
    k.delete_corpus(c).await.unwrap();
}

#[test]
fn rule_extractor_is_the_default() {
    assert_eq!(RuleExtractor.id(), RuleExtractor::ID);
}

#[tokio::test]
async fn in_memory_profile() {
    suite("in-memory", &Env::new(profile::in_memory())).await;
    job_retries(Env::new(profile::in_memory())).await;
    replace_during_extraction(Env::new(profile::in_memory())).await;
}

#[tokio::test]
async fn run_jobs_with_budget_stops_after_budget_expires() {
    let env = Env::new(profile::in_memory());
    let k = &env.k;
    let c = "job_budget";
    env.clock.set(day(2024, 5, 1));
    let eps: Vec<EpisodeInput> = (0..5)
        .map(|i| {
            turn(
                &format!("e{i}"),
                day(2024, 5, 1),
                &format!("Note {i} text."),
            )
        })
        .collect();
    k.ingest(c, source("s", "team", "docs", "Notes"), eps)
        .await
        .unwrap();

    let first = k
        .run_jobs_with_budget(c, 10, 2, Some(std::time::Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(first.succeeded, 2);

    let rest = k.run_jobs(c, 10).await.unwrap();
    assert!(rest.succeeded >= 3);
}

fn visible_first(k: Knowledge) -> Knowledge {
    let config = KnowledgeConfig {
        lexical: LexicalMode::Bm25(Bm25Params::default()),
        ..k.config().clone()
    };
    k.with_config(config)
}

#[tokio::test]
async fn in_memory_profile_with_visible_first_bm25() {
    suite(
        "in-memory bm25",
        &Env::new(visible_first(profile::in_memory())),
    )
    .await;
}

#[tokio::test]
async fn visible_first_search_keeps_early_items_that_later_ones_would_crowd_out() {
    let ingest = |k: Knowledge| async move {
        let env = Env::new(k);
        env.clock.set(day(2024, 1, 1));
        env.k
            .ingest(
                "crowd",
                source("early", "team", "chats", "Early"),
                vec![turn(
                    "e",
                    day(2024, 1, 1),
                    "We once talked about the heron, briefly, among many other topics that day.",
                )],
            )
            .await
            .unwrap();
        env.clock.set(day(2024, 6, 1));
        let later: Vec<_> = (0..80)
            .map(|i| turn(&format!("l{i}"), day(2024, 6, 1), "Heron heron heron."))
            .collect();
        env.k
            .ingest("crowd", source("late", "team", "chats", "Late"), later)
            .await
            .unwrap();
        env.k.run_jobs("crowd", 200).await.unwrap();
        let mut req = search_req(
            "crowd",
            everyone(),
            "heron",
            AsOf::known_at(day(2024, 2, 1)),
        );
        req.limit = 5;
        env.k
            .search(&req, &mut EvidenceAllowance::default())
            .await
            .unwrap()
            .hits
            .iter()
            .map(|h| h.citation.episode_id.clone())
            .collect::<Vec<_>>()
    };
    let classic = ingest(profile::in_memory()).await;
    assert!(classic.is_empty(), "the pool cut drops it: {classic:?}");
    let first = ingest(visible_first(profile::in_memory())).await;
    assert_eq!(first, ["e"]);
}

#[tokio::test]
async fn visible_first_bm25_matches_the_speaker() {
    let speaking = |speaker: &str, id: &str, text: &str| EpisodeInput {
        speaker: speaker.into(),
        ..turn(id, day(2024, 1, 1), text)
    };
    let top = |k: Knowledge| async move {
        let env = Env::new(k);
        env.k
            .ingest(
                "who",
                source("s", "team", "chats", "Notes"),
                vec![
                    speaking("Caroline", "c", "I went hiking last weekend."),
                    speaking("Melanie", "m", "I went hiking last weekend too."),
                ],
            )
            .await
            .unwrap();
        env.k.run_jobs("who", 10).await.unwrap();
        let req = search_req("who", everyone(), "Melanie hiking", AsOf::now());
        env.k
            .search(&req, &mut EvidenceAllowance::default())
            .await
            .unwrap()
            .hits
            .iter()
            .filter(|h| matches!(h.item, ItemRef::Chunk(_)))
            .map(|h| h.citation.episode_id.clone())
            .collect::<Vec<_>>()
    };
    let first = top(visible_first(Knowledge::new(
        Arc::new(keep_knowledge::MemoryLedger::new()),
        None,
    )))
    .await;
    assert_eq!(first.first().map(String::as_str), Some("m"), "{first:?}");
}

#[tokio::test]
async fn a_reranker_reorders_the_fused_head_only() {
    let k = visible_first(profile::in_memory());
    let env = Env::new(k);
    env.k
        .ingest(
            "rr",
            source("s", "team", "chats", "Notes"),
            vec![
                turn("a", day(2024, 1, 1), "Heron heron heron planning notes."),
                turn(
                    "b",
                    day(2024, 1, 1),
                    "Heron budget for the coastal office move.",
                ),
                turn("c", day(2024, 1, 1), "Heron kickoff."),
            ],
        )
        .await
        .unwrap();
    env.k.run_jobs("rr", 10).await.unwrap();
    let (plain, _) = chunk_order(&env.k).await;
    let reranked = env
        .k
        .sharing_storage(env.clock.clone())
        .with_reranker(Arc::new(Prefers::new("kickoff")), 50);
    let (ids, method) = chunk_order(&reranked).await;
    assert_eq!(ids[0], "c", "{plain:?} -> {ids:?}");
    assert_ne!(plain[0], "c", "{plain:?}");
    assert!(method.contains("rerank=mock:prefers"), "{method}");
    let rest: Vec<String> = plain.iter().filter(|i| *i != "c").cloned().collect();
    assert_eq!(ids[1..], rest[..]);
    let head_one = env
        .k
        .sharing_storage(env.clock.clone())
        .with_reranker(Arc::new(Prefers::new("kickoff")), 1);
    assert_eq!(chunk_order(&head_one).await.0, plain);
}

struct Prefers(&'static str, keep_providers::ProviderDescriptor);

impl Prefers {
    fn new(word: &'static str) -> Self {
        Self(
            word,
            keep_providers::ProviderDescriptor {
                provider: "mock".into(),
                model: "prefers".into(),
                revision: "v1".into(),
                mock: true,
            },
        )
    }
}

#[async_trait]
impl Reranker for Prefers {
    fn descriptor(&self) -> &keep_providers::ProviderDescriptor {
        &self.1
    }
    async fn score(&self, _: &str, texts: &[String]) -> Result<Vec<f32>, ProviderError> {
        Ok(texts
            .iter()
            .map(|t| f32::from(u8::from(t.contains(self.0))))
            .collect())
    }
}

async fn chunk_order(k: &Knowledge) -> (Vec<String>, String) {
    let req = search_req("rr", everyone(), "heron coastal office budget", AsOf::now());
    let res = k
        .search(&req, &mut EvidenceAllowance::default())
        .await
        .unwrap();
    let ids = res
        .hits
        .iter()
        .filter(|h| matches!(h.item, ItemRef::Chunk(_)))
        .map(|h| h.citation.episode_id.clone())
        .collect();
    (ids, res.method)
}

#[test]
fn the_default_lexical_mode_is_left_out_of_serialized_configs() {
    let json = serde_json::to_value(KnowledgeConfig::default()).unwrap();
    assert!(json.get("lexical").is_none(), "{json}");
    let back: KnowledgeConfig = serde_json::from_value(json).unwrap();
    assert_eq!(back, KnowledgeConfig::default());
}

#[tokio::test]
async fn ledger_only_search_degrades_without_vectors() {
    let k = Knowledge::new(Arc::new(keep_knowledge::MemoryLedger::new()), None);
    let env = Env::new(k);
    env.k
        .ingest(
            "lex",
            source("s", "team", "chats", "Notes"),
            vec![turn("a", day(2024, 1, 1), "Mira Sato leads Project Heron.")],
        )
        .await
        .unwrap();
    env.k.run_jobs("lex", 10).await.unwrap();
    let res = env
        .k
        .search(
            &search_req("lex", everyone(), "Heron", AsOf::now()),
            &mut EvidenceAllowance::default(),
        )
        .await
        .unwrap();
    assert!(!res.hits.is_empty());
    assert_eq!(res.degraded, vec!["vector_disabled".to_string()]);
}

struct PgSchema {
    admin: String,
    schema: String,
}

impl PgSchema {
    async fn create(admin: &str) -> (Self, String) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let schema = format!(
            "keep_knowledge_test_{}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000_000
        );
        let client = keep_postgres::connect(admin).await.unwrap();
        keep_postgres::ensure_vector_extension(&client)
            .await
            .unwrap();
        client
            .batch_execute(&format!("CREATE SCHEMA {schema}"))
            .await
            .unwrap();
        let sep = if admin.contains('?') { '&' } else { '?' };
        let url = format!("{admin}{sep}options=-csearch_path%3D{schema},public");
        (
            Self {
                admin: admin.into(),
                schema,
            },
            url,
        )
    }

    async fn drop(self) {
        let client = keep_postgres::connect(&self.admin).await.unwrap();
        client
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .await
            .unwrap();
    }
}

fn test_collection() -> String {
    format!("knowledge_test_{}", std::process::id())
}

fn with_collection(k: Knowledge, collection: &str) -> Knowledge {
    k.with_config(KnowledgeConfig {
        collection: collection.into(),
        ..KnowledgeConfig::default()
    })
}

async fn guarded<F>(body: F, cleanup: impl std::future::Future<Output = ()>)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let outcome = tokio::spawn(body).await;
    cleanup.await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
async fn postgres_vector_profile() {
    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let (schema, url) = PgSchema::create(&admin).await;
    let col = format!("{}_pg", test_collection());
    guarded(
        async move {
            let k = with_collection(profile::postgres_vector(&url).await.unwrap(), &col);
            suite("postgres-vector", &Env::new(k)).await;
            let k = with_collection(profile::postgres_vector(&url).await.unwrap(), &col);
            job_retries(Env::new(k)).await;
            let k = with_collection(profile::postgres_vector(&url).await.unwrap(), &col);
            replace_during_extraction(Env::new(k)).await;
        },
        schema.drop(),
    )
    .await;
}

#[tokio::test]
async fn postgres_probe_answers_while_the_ledger_is_busy() {
    use keep_knowledge::ledger::Ledger;
    use keep_knowledge::pg_ledger::PgLedger;
    use std::time::Duration;

    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let (schema, url) = PgSchema::create(&admin).await;
    guarded(
        async move {
            let ledger = Arc::new(PgLedger::connect(&url).await.unwrap());
            let other = keep_postgres::connect(&url).await.unwrap();
            let indexes: Vec<String> = other
                .query(
                    "SELECT indexname FROM pg_indexes WHERE schemaname = current_schema()
                       AND indexname IN ('knowledge_chunks_episode', 'knowledge_evidence_episode',
                         'knowledge_jobs_lane', 'knowledge_jobs_finished')
                     ORDER BY indexname",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(
                indexes,
                [
                    "knowledge_chunks_episode",
                    "knowledge_evidence_episode",
                    "knowledge_jobs_finished",
                    "knowledge_jobs_lane"
                ]
            );

            other
                .batch_execute("BEGIN; LOCK TABLE knowledge_sources IN ACCESS EXCLUSIVE MODE")
                .await
                .unwrap();
            let busy = {
                let ledger = ledger.clone();
                tokio::spawn(async move { ledger.source("c", "s").await.map(|_| ()) })
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!busy.is_finished(), "the shared connection is held");
            tokio::time::timeout(Duration::from_secs(2), ledger.probe(chrono::Utc::now()))
                .await
                .expect("the probe waited behind the busy connection")
                .unwrap();
            other.batch_execute("ROLLBACK").await.unwrap();
            busy.await.unwrap().unwrap();
        },
        schema.drop(),
    )
    .await;
}

fn test_qdrant_ca() -> Option<Vec<u8>> {
    std::env::var_os("KEEP_TEST_QDRANT_CA").map(|p| std::fs::read(p).unwrap())
}

async fn qdrant_profile(url: &str, qdrant: &str) -> Knowledge {
    profile::postgres_qdrant_with_ca(
        url,
        qdrant,
        std::env::var("KEEP_TEST_QDRANT_API_KEY").ok(),
        test_qdrant_ca().as_deref(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn postgres_qdrant_profile() {
    let (Ok(admin), Ok(qdrant)) = (
        std::env::var("KEEP_TEST_POSTGRES_URL"),
        std::env::var("KEEP_TEST_QDRANT_URL"),
    ) else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL or KEEP_TEST_QDRANT_URL is not set");
        return;
    };
    let (schema, url) = PgSchema::create(&admin).await;
    let col = format!("{}_qd", test_collection());
    let (q, c) = (qdrant.clone(), col.clone());
    guarded(
        async move {
            let k = with_collection(qdrant_profile(&url, &q).await, &c);
            suite("postgres-qdrant", &Env::new(k)).await;
            let k = with_collection(qdrant_profile(&url, &q).await, &c);
            suite("postgres-qdrant bm25", &Env::new(visible_first(k))).await;
            let k = with_collection(qdrant_profile(&url, &q).await, &c);
            job_retries(Env::new(k)).await;
            let k = with_collection(qdrant_profile(&url, &q).await, &c);
            replace_during_extraction(Env::new(k)).await;
        },
        async move {
            let index = keep_qdrant::QdrantIndex::connect(
                &qdrant,
                std::env::var("KEEP_TEST_QDRANT_API_KEY").ok(),
                test_qdrant_ca().as_deref(),
            )
            .unwrap();
            let _ = index.delete_collection(&col).await;
            schema.drop().await;
        },
    )
    .await;
}

#[tokio::test]
async fn postgres_ledger_reconnects_after_the_server_closes_its_connection() {
    use keep_knowledge::ledger::Ledger;
    use keep_knowledge::pg_ledger::PgLedger;
    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let (schema, url) = PgSchema::create(&admin).await;
    let app = schema.schema.clone();
    let admin_url = admin.clone();
    guarded(
        async move {
            let ledger = PgLedger::connect(&format!("{url}&application_name={app}"))
                .await
                .unwrap();
            assert!(ledger.point_ids("c").await.unwrap().is_empty());
            let client = keep_postgres::connect(&admin_url).await.unwrap();
            let killed = client
                .query_one(
                    "SELECT count(*) FROM (SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                     WHERE application_name = $1) t",
                    &[&app],
                )
                .await
                .unwrap()
                .get::<_, i64>(0);
            assert_eq!(killed, 1);
            let mut last = ledger.point_ids("c").await;
            for _ in 0..20 {
                if last.is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                last = ledger.point_ids("c").await;
            }
            assert!(last.unwrap().is_empty());
        },
        schema.drop(),
    )
    .await;
}

async fn ingest_snapshot(
    ledger: Arc<dyn keep_knowledge::ledger::Ledger>,
) -> (
    Vec<(String, String, JobState)>,
    Vec<keep_knowledge::model::Chunk>,
    Vec<keep_knowledge::model::Fact>,
    Vec<Vec<String>>,
) {
    use keep_providers::{Embedder, HashEmbedder};
    use keep_store::{InMemoryVectorIndex, VectorIndex};
    let index = Arc::new(InMemoryVectorIndex::new());
    let env = Env::new(Knowledge::new(
        ledger.clone(),
        Some((index.clone(), "memory".into())),
    ));
    let c = "equiv";
    let long = "Mira Sato works at Northwind Labs. ".repeat(80);
    let sessions = [
        vec![
            turn("a1", day(2024, 1, 2), "Tomas Reyes leads Project Heron."),
            turn("a2", day(2024, 1, 2), &long),
        ],
        vec![
            turn("b1", day(2024, 2, 3), "Mira Sato works at Contoso."),
            turn("b2", day(2024, 2, 3), "Lunch moved to Tuesday at noon."),
            turn("b3", day(2024, 2, 3), "Tomas Reyes lives in Lisbon."),
        ],
    ];
    for (i, eps) in sessions.into_iter().enumerate() {
        env.clock.set(day(2024, 1 + i as u32, 2));
        env.k
            .ingest(c, source(&format!("s{i}"), "team", "chats", "Notes"), eps)
            .await
            .unwrap();
        env.k.run_jobs(c, 50).await.unwrap();
    }
    let jobs = ledger
        .jobs(c)
        .await
        .unwrap()
        .into_iter()
        .map(|j| (j.kind.as_str().to_owned(), j.target, j.state))
        .collect();
    let ids = ledger.point_ids(c).await.unwrap();
    let chunks = ledger.chunks(c, &ids).await.unwrap();
    let facts = ledger.facts(c, &ids).await.unwrap();
    let embedder = HashEmbedder::new(256);
    let mut hits = Vec::new();
    for q in ["Where does Mira Sato work?", "Project Heron", "lunch"] {
        let v = embedder.embed(&[q.into()]).await.unwrap().vectors.remove(0);
        let ns = namespace(c, "team");
        let col = KnowledgeConfig::default().collection;
        hits.push(
            index
                .search(&col, &ns, &v, 10)
                .await
                .unwrap()
                .into_iter()
                .map(|h| h.id)
                .collect(),
        );
    }
    (jobs, chunks, facts, hits)
}

#[tokio::test]
async fn batched_postgres_writes_match_one_at_a_time_writes() {
    use keep_knowledge::pg_ledger::PgLedger;
    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let (schema, url) = PgSchema::create(&admin).await;
    guarded(
        async move {
            let expected = ingest_snapshot(Arc::new(keep_knowledge::MemoryLedger::new())).await;
            let pg = Arc::new(PgLedger::connect(&url).await.unwrap());
            let got = ingest_snapshot(pg.clone()).await;
            assert!(!expected.1.is_empty() && !expected.2.is_empty());
            assert!(expected.0.iter().all(|j| j.2 == JobState::Succeeded));
            assert_eq!(got.0, expected.0, "jobs");
            assert_eq!(got.1, expected.1, "chunks");
            assert_eq!(got.2, expected.2, "facts");
            assert_eq!(got.3, expected.3, "vector hits");

            use keep_knowledge::ledger::Ledger;
            let mut ids = pg.point_ids("equiv").await.unwrap();
            ids.push("missing".into());
            let mut one_by_one = Vec::new();
            for id in &ids {
                one_by_one.push(pg.projection("equiv", id).await.unwrap());
            }
            assert_eq!(pg.projections("equiv", &ids).await.unwrap(), one_by_one);
        },
        schema.drop(),
    )
    .await;
}

fn sqlite_file(dir: &tempfile::TempDir) -> keep_sqlite::Db {
    keep_sqlite::Db::open(
        &dir.path().join("keep.db"),
        keep_knowledge::sqlite_ledger::SQLITE_MIGRATIONS,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_profile() {
    let dir = tempfile::tempdir().unwrap();
    let open = || async { profile::sqlite(sqlite_file(&dir)).await.unwrap() };
    suite("sqlite", &Env::new(open().await)).await;
    suite("sqlite bm25", &Env::new(visible_first(open().await))).await;
    job_retries(Env::new(open().await)).await;
    replace_during_extraction(Env::new(open().await)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_writes_match_the_in_memory_ledger() {
    use keep_knowledge::ledger::Ledger;
    let dir = tempfile::tempdir().unwrap();
    let expected = ingest_snapshot(Arc::new(keep_knowledge::MemoryLedger::new())).await;
    let lite = Arc::new(
        keep_knowledge::SqliteLedger::new(sqlite_file(&dir))
            .await
            .unwrap(),
    );
    let got = ingest_snapshot(lite.clone()).await;
    assert_eq!(got.0, expected.0, "jobs");
    assert_eq!(got.1, expected.1, "chunks");
    assert_eq!(got.2, expected.2, "facts");
    assert_eq!(got.3, expected.3, "vector hits");

    let mut ids = lite.point_ids("equiv").await.unwrap();
    ids.push("missing".into());
    let mut one_by_one = Vec::new();
    for id in &ids {
        one_by_one.push(lite.projection("equiv", id).await.unwrap());
    }
    assert_eq!(lite.projections("equiv", &ids).await.unwrap(), one_by_one);
}
