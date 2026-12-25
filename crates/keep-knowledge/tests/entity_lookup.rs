use std::time::{Duration, Instant};

use keep_knowledge::ledger::Ledger;
use keep_knowledge::pg_ledger::PgLedger;
use tokio_postgres::Client;

const CORPUS: &str = "names";
const ENTITIES: i64 = 5_000;
const LOOKUPS: i64 = 40;

async fn reads(client: &Client, schema: &str) -> (i64, i64) {
    let row = client
        .query_one(
            "SELECT coalesce(sum(idx_scan), 0)::bigint,
                    coalesce(sum(seq_tup_read + idx_tup_fetch), 0)::bigint
             FROM pg_stat_all_tables
             WHERE schemaname = $1
               AND relname IN ('knowledge_entities', 'knowledge_entity_aliases')",
            &[&schema],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn finding_a_name_reads_only_the_rows_that_match() {
    let Ok(admin) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let schema = format!("keep_entity_lookup_{}", std::process::id());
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
             INSERT INTO knowledge_entities
             SELECT '{CORPUS}', 'e' || lpad(i::text, 5, '0'),
                    CASE WHEN i % 2 = 0 THEN 'left' ELSE 'right' END,
                    'Person ' || i, 'person ' || i, 'person'
             FROM generate_series(1, {ENTITIES}) i;
             INSERT INTO knowledge_entity_aliases
             SELECT '{CORPUS}', 'e' || lpad(i::text, 5, '0'),
                    'Person ' || i, 'person ' || i, 'notes'
             FROM generate_series(1, {ENTITIES}) i;
             INSERT INTO knowledge_entity_aliases VALUES
                 ('{CORPUS}', 'e00002', 'Person 4', 'person 4', 'chat'),
                 ('{CORPUS}', 'e00003', 'Person 4', 'person 4', 'chat');
             ANALYZE knowledge_entities, knowledge_entity_aliases;
             SELECT pg_stat_force_next_flush();"
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = reads(&client, &schema).await;

    let both = ["left".to_owned(), "right".to_owned()];
    let notes = ["notes".to_owned()];
    for _ in 0..LOOKUPS / 4 {
        let found = ledger.find_entity(CORPUS, "left", "person 4").await;
        assert_eq!(found.unwrap().unwrap().id, "e00002");
        let found = ledger.find_entity(CORPUS, "right", "person 4").await;
        assert_eq!(found.unwrap().unwrap().id, "e00003");
        for (sources, expected) in [
            (None, vec!["e00002", "e00003", "e00004"]),
            (Some(&notes[..]), vec!["e00004"]),
        ] {
            let named = ledger
                .entities_named(CORPUS, &both, "person 4", sources)
                .await
                .unwrap();
            let ids: Vec<&str> = named.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(ids, expected);
        }
    }
    drop(ledger);

    let end = Instant::now() + Duration::from_secs(20);
    let read = loop {
        let now = reads(&client, &schema).await;
        if now.0 - before.0 >= LOOKUPS {
            tokio::time::sleep(Duration::from_millis(500)).await;
            break reads(&client, &schema).await.1 - before.1;
        }
        assert!(Instant::now() < end, "lookup statistics never arrived");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    assert!(
        read < LOOKUPS * 50,
        "{LOOKUPS} lookups over {ENTITIES} entities read {read} rows"
    );
}
