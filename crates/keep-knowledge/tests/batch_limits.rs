use keep_knowledge::engine::day;
use keep_knowledge::ledger::Ledger;
use keep_knowledge::pg_ledger::PgLedger;
use keep_providers::lane::Lane;

const WAITING: i64 = 40;
const LIMIT: usize = 8;

#[tokio::test]
async fn a_batch_keeps_its_limit_when_the_planner_expects_an_almost_empty_table() {
    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let schema = format!("keep_batch_limits_{}", std::process::id());
    let client = keep_postgres::connect(&admin).await.unwrap();
    client
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}"
        ))
        .await
        .unwrap();
    let sep = if admin.contains('?') { '&' } else { '?' };
    let url = format!("{admin}{sep}options=-csearch_path%3D{schema}");
    let ledger = PgLedger::connect(&url).await.unwrap();
    client
        .batch_execute(&format!(
            "SET search_path = {schema};
             INSERT INTO knowledge_jobs
                 (corpus, kind, target, state, max_attempts, next_attempt_at, lane)
             SELECT 'finished', 'extract', 'old-' || i, 'succeeded', 5, '2024-01-01', 'bulk'
             FROM generate_series(1, 2000) i;
             INSERT INTO knowledge_operations
             SELECT 'finished', 'old-' || i, 'team', true, '2024-12-01'
             FROM generate_series(1, 2000) i;
             DELETE FROM knowledge_jobs WHERE target <> 'old-2000';
             DELETE FROM knowledge_operations WHERE id <> 'old-2000';"
        ))
        .await
        .unwrap();
    client
        .batch_execute("VACUUM ANALYZE knowledge_jobs")
        .await
        .unwrap();
    client
        .batch_execute("VACUUM ANALYZE knowledge_operations")
        .await
        .unwrap();
    client
        .batch_execute(&format!(
            "INSERT INTO knowledge_sources
                 (corpus, id, partition_label, collection, title, kind, created_at)
             VALUES ('source', 'notes', 'team', 'notes', 'Notes', 'conversation', '2024-01-01');
             INSERT INTO knowledge_episodes
             SELECT 'source', 'job-' || i, 'notes', 'team', i, 'Ravi Menon', NULL,
                    '2024-01-01', 'Turn ' || i, 'hash-' || i
             FROM generate_series(1, {WAITING}) i;
             INSERT INTO knowledge_jobs
                 (corpus, kind, target, state, max_attempts, next_attempt_at, lane)
             SELECT corpus, 'extract', 'job-' || i, 'pending', 5, '2024-01-01', 'bulk'
             FROM unnest(ARRAY['lane', 'source']) corpus, generate_series(1, {WAITING}) i;
             INSERT INTO knowledge_operations
             SELECT 'finished', 'job-' || i, 'team', true, '2024-01-01'
             FROM generate_series(1, {WAITING}) i;"
        ))
        .await
        .unwrap();

    let now = day(2024, 6, 1);
    let lane = ledger.claim_jobs("lane", Lane::Bulk, now, LIMIT).await;
    let source = ledger
        .claim_source_jobs("source", "notes", now, LIMIT)
        .await;
    let pruned = ledger.prune_operations(now, LIMIT).await;
    drop(ledger);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();

    let oldest = |jobs: Vec<keep_knowledge::model::Job>| -> Vec<String> {
        jobs.into_iter().map(|j| j.target).collect()
    };
    let expected: Vec<String> = (1..=LIMIT).map(|i| format!("job-{i}")).collect();
    assert_eq!(
        (
            oldest(lane.unwrap()),
            oldest(source.unwrap()),
            pruned.unwrap()
        ),
        (expected.clone(), expected, LIMIT),
        "jobs claimed for a lane, jobs claimed for a source, operations pruned"
    );
}
