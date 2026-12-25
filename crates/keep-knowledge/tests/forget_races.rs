use std::sync::Arc;
use std::time::{Duration, Instant};

use keep_knowledge::engine::{EpisodeInput, SourceInput, day, namespace};
use keep_knowledge::pg_ledger::PgLedger;
use keep_knowledge::{Knowledge, SourceKind};
use tokio::task::JoinHandle;
use tokio_postgres::Client;

const CORPUS: &str = "races";
const PARTITION: &str = "team";
const RAVI: &str = "Ravi Menon works at Contoso.";
const LENA: &str = "Lena Park works at Juniper.";
const WAIT: Duration = Duration::from_secs(20);

struct Race {
    schema: String,
    url: String,
    k: Arc<Knowledge>,
    other: Client,
    watch: Client,
}

impl Race {
    async fn start(name: &str, deadlock_timeout: &str) -> Option<Self> {
        let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
            eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
            return None;
        };
        let schema = format!("keep_forget_race_{name}_{}", std::process::id());
        let client = keep_postgres::connect(&admin).await.unwrap();
        client
            .batch_execute(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}"
            ))
            .await
            .unwrap();
        let sep = if admin.contains('?') { '&' } else { '?' };
        let base = format!("{admin}{sep}options=-csearch_path%3D{schema}");
        let url =
            format!("{base}%20-cdeadlock_timeout%3D{deadlock_timeout}&application_name={schema}");
        let other = keep_postgres::connect(&format!("{base}%20-cdeadlock_timeout%3D60s"))
            .await
            .unwrap();
        let k = Arc::new(engine(&url).await);
        Some(Self {
            schema,
            url,
            k,
            other,
            watch: client,
        })
    }

    async fn ingest(&self, id: &str, text: &str) {
        self.k
            .ingest(CORPUS, source(id), vec![turn(id, text)])
            .await
            .unwrap();
    }

    async fn learn(&self, id: &str, text: &str) {
        self.ingest(id, text).await;
        self.k.run_jobs(CORPUS, 50).await.unwrap();
    }

    fn extract(&self) -> JoinHandle<()> {
        let k = self.k.clone();
        tokio::spawn(async move {
            let run = k.run_jobs(CORPUS, 1).await.unwrap();
            assert_eq!((run.failed, run.retried), (0, 0), "{run:?}");
        })
    }

    fn forget(&self, ids: &[&str]) -> JoinHandle<i64> {
        let k = self.k.clone();
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        tokio::spawn(async move {
            let out = k.forget_sources(CORPUS, None, &ids).await.unwrap();
            assert_eq!(out.len(), ids.len());
            out.iter().map(|(_, r)| r.facts_deleted).sum()
        })
    }

    async fn hold(&self, sql: &str) {
        self.other
            .batch_execute(&format!("BEGIN; {sql}"))
            .await
            .unwrap();
    }

    async fn hold_commits(&self) {
        self.hold("SELECT 1 FROM knowledge_partitions FOR UPDATE")
            .await;
    }

    async fn release(&self) {
        self.other.batch_execute("COMMIT").await.unwrap();
    }

    async fn blocked(&self, n: i64) {
        let end = Instant::now() + WAIT;
        loop {
            let now: i64 = self
                .watch
                .query_one(
                    "SELECT count(DISTINCT l.pid) FROM pg_locks l
                     JOIN pg_stat_activity a USING (pid)
                     WHERE NOT l.granted AND a.application_name = $1",
                    &[&self.schema],
                )
                .await
                .unwrap()
                .get(0);
            if now == n {
                return;
            }
            assert!(Instant::now() < end, "{now} sessions blocked, not {n}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn rows(&self, sql: &str) -> Vec<String> {
        self.other
            .query(sql, &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    async fn facts(&self) -> Vec<String> {
        self.rows(
            "SELECT f.text || ' <- ' || COALESCE(string_agg(DISTINCT e.source_id, ','), 'nothing')
             FROM knowledge_facts f
             LEFT JOIN knowledge_evidence e ON e.corpus = f.corpus AND e.fact_id = f.id
             GROUP BY f.corpus, f.id, f.text ORDER BY 1",
        )
        .await
    }

    async fn finish(self) {
        drop(self.k);
        self.other
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .await
            .unwrap();
    }
}

async fn engine(url: &str) -> Knowledge {
    Knowledge::new(Arc::new(PgLedger::connect(url).await.unwrap()), None)
}

fn source(id: &str) -> SourceInput {
    SourceInput {
        id: id.into(),
        partition: PARTITION.into(),
        collection: "chats".into(),
        title: id.into(),
        kind: SourceKind::Conversation,
        metadata: Default::default(),
    }
}

fn turn(source: &str, text: &str) -> EpisodeInput {
    EpisodeInput {
        id: format!("{source}-1"),
        speaker: "user".into(),
        occurred_at: Some(day(2024, 1, 2)),
        text: text.into(),
    }
}

fn from(text: &str, sources: &str) -> String {
    format!("{} <- {sources}", text.trim_end_matches('.'))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_a_source_takes_the_facts_its_extraction_is_committing() {
    let Some(r) = Race::start("extract", "30s").await else {
        return;
    };
    for batch in [vec!["a"], vec!["a", "b"]] {
        for id in &batch {
            r.ingest(id, RAVI).await;
        }
        r.hold_commits().await;
        let extracting = r.extract();
        r.blocked(1).await;
        let forgetting = r.forget(&batch);
        r.blocked(2).await;
        r.release().await;
        extracting.await.unwrap();
        assert_eq!(forgetting.await.unwrap(), 1);
        assert_eq!(r.facts().await, Vec::<String>::new());
    }

    r.ingest("a", RAVI).await;
    r.hold_commits().await;
    let extracting = r.extract();
    r.blocked(1).await;
    let k = r.k.clone();
    let forgetting = tokio::spawn(async move { k.forget_source(CORPUS, "a").await.unwrap() });
    r.blocked(2).await;
    r.release().await;
    extracting.await.unwrap();
    assert_eq!(forgetting.await.unwrap().unwrap().facts_deleted, 1);
    assert_eq!(r.facts().await, Vec::<String>::new());
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacing_a_source_takes_the_facts_its_extraction_is_committing() {
    let Some(r) = Race::start("replace", "30s").await else {
        return;
    };
    r.ingest("a", RAVI).await;
    r.hold_commits().await;
    let extracting = r.extract();
    r.blocked(1).await;
    let k = r.k.clone();
    let replacing = tokio::spawn(async move {
        k.ingest_revision(CORPUS, source("a"), vec![turn("a", LENA)])
            .await
            .unwrap()
    });
    r.blocked(2).await;
    r.release().await;
    extracting.await.unwrap();
    replacing.await.unwrap();
    r.k.run_jobs(CORPUS, 50).await.unwrap();
    assert_eq!(r.facts().await, [from(LENA, "a")]);
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_forgets_sharing_a_fact_do_not_both_leave_it() {
    let Some(r) = Race::start("pair", "30s").await else {
        return;
    };
    r.learn("a", RAVI).await;
    r.learn("b", RAVI).await;
    assert_eq!(r.facts().await, [from(RAVI, "a,b")]);
    r.hold_commits().await;
    let first = r.forget(&["a"]);
    r.blocked(1).await;
    let second = r.forget(&["b"]);
    r.blocked(2).await;
    r.release().await;
    assert_eq!(first.await.unwrap() + second.await.unwrap(), 1);
    assert_eq!(r.facts().await, Vec::<String>::new());
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_one_source_keeps_a_fact_another_is_confirming() {
    let Some(r) = Race::start("confirm", "30s").await else {
        return;
    };
    r.learn("a", RAVI).await;
    r.ingest("b", RAVI).await;
    r.hold_commits().await;
    let confirming = r.extract();
    r.blocked(1).await;
    let forgetting = r.forget(&["a"]);
    r.blocked(2).await;
    r.release().await;
    confirming.await.unwrap();
    assert_eq!(forgetting.await.unwrap(), 0);
    assert_eq!(r.facts().await, [from(RAVI, "b")]);

    r.ingest("c", RAVI).await;
    r.hold_commits().await;
    let forgetting = r.forget(&["b"]);
    r.blocked(1).await;
    let confirming = r.extract();
    r.blocked(2).await;
    r.release().await;
    assert_eq!(forgetting.await.unwrap(), 1);
    confirming.await.unwrap();
    assert_eq!(r.facts().await, [from(RAVI, "c")]);
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fact_is_not_superseded_by_one_being_forgotten() {
    let Some(r) = Race::start("cause", "30s").await else {
        return;
    };
    r.learn("new", "Ravi Menon lives in Lisbon.").await;
    let mut older = turn("old", "Ravi Menon lives in Porto.");
    older.occurred_at = Some(day(2023, 1, 2));
    r.k.ingest(CORPUS, source("old"), vec![older])
        .await
        .unwrap();
    r.hold_commits().await;
    let forgetting = r.forget(&["new"]);
    r.blocked(1).await;
    let extracting = r.extract();
    r.blocked(2).await;
    r.release().await;
    assert_eq!(forgetting.await.unwrap(), 1);
    extracting.await.unwrap();
    assert_eq!(r.facts().await, [from("Ravi Menon lives in Porto.", "old")]);
    let versions = "SELECT status || ':' || COALESCE(cause, 'none') FROM knowledge_fact_versions";
    assert_eq!(r.rows(versions).await, ["active:none"]);
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn extraction_and_forget_lock_shared_facts_in_one_order() {
    let Some(r) = Race::start("order", "5s").await else {
        return;
    };
    for (n, text) in [format!("{RAVI} {LENA}"), format!("{LENA} {RAVI}")]
        .iter()
        .enumerate()
    {
        let (keep, gone, new) = (format!("k{n}"), format!("g{n}"), format!("n{n}"));
        r.learn(&keep, text).await;
        r.learn(&gone, text).await;
        r.ingest(&new, text).await;
        r.hold("SELECT 1 FROM knowledge_facts WHERE id = (SELECT min(id) FROM knowledge_facts) FOR UPDATE")
            .await;
        let forgetting = r.forget(&[&gone]);
        r.blocked(1).await;
        let confirming = r.extract();
        r.blocked(2).await;
        let start = Instant::now();
        r.release().await;
        assert_eq!(forgetting.await.unwrap(), 0);
        confirming.await.unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "waited for the deadlock timeout"
        );
        let left = format!("{keep},{new}");
        assert_eq!(r.facts().await, [from(LENA, &left), from(RAVI, &left)]);
        r.forget(&[&keep, &new]).await.unwrap();
    }
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_chosen_as_deadlock_victim_runs_again() {
    let Some(r) = Race::start("victim", "300ms").await else {
        return;
    };
    r.learn("a", RAVI).await;
    r.hold_commits().await;
    let forgetting = r.forget(&["a"]);
    r.blocked(1).await;
    r.other
        .batch_execute("SELECT 1 FROM knowledge_facts FOR UPDATE")
        .await
        .unwrap();
    r.release().await;
    assert_eq!(forgetting.await.unwrap(), 1);
    assert_eq!(r.facts().await, Vec::<String>::new());

    r.learn("a", RAVI).await;
    r.hold_commits().await;
    let k = r.k.clone();
    let replacing = tokio::spawn(async move {
        k.ingest_revision(CORPUS, source("a"), vec![turn("a", LENA)])
            .await
            .unwrap()
    });
    r.blocked(1).await;
    r.other
        .batch_execute("SELECT 1 FROM knowledge_facts FOR UPDATE")
        .await
        .unwrap();
    r.release().await;
    replacing.await.unwrap();
    r.k.run_jobs(CORPUS, 50).await.unwrap();
    assert_eq!(r.facts().await, [from(LENA, "a")]);
    r.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrading_erases_facts_that_lost_their_source() {
    let Some(r) = Race::start("upgrade", "30s").await else {
        return;
    };
    r.learn("a", RAVI).await;
    r.learn("b", LENA).await;
    r.k.index(
        CORPUS,
        &keep_knowledge::Access::to([PARTITION]),
        &Default::default(),
    )
    .await
    .unwrap();
    let orphan = r
        .rows("SELECT id FROM knowledge_facts WHERE text LIKE 'Ravi%'")
        .await;
    r.other
        .batch_execute(
            "DELETE FROM knowledge_sources WHERE id = 'a';
             UPDATE knowledge_fact_versions SET invalidated_at = now()
               WHERE fact_id = (SELECT id FROM knowledge_facts WHERE text LIKE 'Lena%');
             INSERT INTO knowledge_fact_versions
               (corpus, fact_id, version, valid_from_basis, status, recorded_at, cause)
               SELECT f.corpus, f.id, 2, 'recorded', 'superseded', now(),
                      (SELECT id FROM knowledge_facts WHERE text LIKE 'Ravi%')
               FROM knowledge_facts f WHERE f.text LIKE 'Lena%';
             ALTER TABLE knowledge_jobs DROP COLUMN lane;
             DROP TABLE knowledge_operation_documents, knowledge_operations,
               knowledge_summaries, knowledge_summary_queue;
             DELETE FROM knowledge_schema_migrations WHERE version > 'knowledge_0005_job_indexes'",
        )
        .await
        .unwrap();
    assert_eq!(r.facts().await, [from(LENA, "b"), from(RAVI, "nothing")]);

    for _ in 0..2 {
        engine(&r.url).await;
        assert_eq!(r.facts().await, [from(LENA, "b")]);
        let versions = "SELECT version || status || (invalidated_at IS NULL)::text
                        FROM knowledge_fact_versions";
        assert_eq!(r.rows(versions).await, ["1activetrue"]);
        let names = "SELECT name FROM knowledge_entities ORDER BY 1";
        assert_eq!(r.rows(names).await, ["Juniper", "Lena Park"]);
        let cached = "SELECT body FROM knowledge_index_cache";
        assert_eq!(r.rows(cached).await, Vec::<String>::new());
        let ns = namespace(CORPUS, PARTITION);
        assert_eq!(
            r.rows("SELECT target FROM knowledge_jobs WHERE kind = 'unproject'")
                .await,
            [format!("{ns}\u{1f}{}", orphan[0])]
        );
    }
    r.finish().await;
}
