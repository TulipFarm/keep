use keep_postgres::PgVectorIndex;
use keep_store::{ScoredId, VectorIndex, VectorPoint};

#[tokio::test]
async fn pgvector_round_trip_with_namespace_isolation() {
    let Ok(url) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let idx = PgVectorIndex::connect(&url).await.unwrap();
    let col = format!("test_{}", std::process::id());
    idx.ensure_collection(&col, 3).await.unwrap();
    idx.upsert(
        &col,
        "conv-a",
        &[
            VectorPoint {
                id: "a1".into(),
                vector: vec![1.0, 0.0, 0.0],
                tags: vec!["s1".into()],
            },
            VectorPoint {
                id: "a2".into(),
                vector: vec![0.0, 1.0, 0.0],
                tags: vec!["s2".into()],
            },
        ],
    )
    .await
    .unwrap();
    idx.upsert(
        &col,
        "conv-b",
        &[VectorPoint {
            id: "b1".into(),
            vector: vec![1.0, 0.0, 0.0],
            tags: vec![],
        }],
    )
    .await
    .unwrap();
    let hits = idx
        .search(&col, "conv-a", &[0.9, 0.1, 0.0], 5)
        .await
        .unwrap();
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["a1", "a2"]
    );
    assert!(hits[0].score > hits[1].score);
    let tagged = idx
        .search_tagged(&col, "conv-a", &[0.9, 0.1, 0.0], 1, &["s2".into()])
        .await
        .unwrap();
    assert_eq!(
        tagged.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["a2"]
    );
    assert!(
        idx.search_tagged(&col, "conv-b", &[1.0, 0.0, 0.0], 5, &["s1".into()])
            .await
            .unwrap()
            .is_empty()
    );
    idx.upsert(
        &col,
        "conv-a",
        &[VectorPoint {
            id: "a1".into(),
            vector: vec![1.0, 0.0, 0.0],
            tags: vec!["s2".into()],
        }],
    )
    .await
    .unwrap();
    assert!(
        idx.search_tagged(&col, "conv-a", &[1.0, 0.0, 0.0], 5, &["s1".into()])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(idx.ensure_collection(&col, 4).await.is_err());
    idx.delete_namespace(&col, "conv-a").await.unwrap();
    assert!(
        idx.search(&col, "conv-a", &[1.0, 0.0, 0.0], 5)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        idx.search(&col, "conv-b", &[1.0, 0.0, 0.0], 5)
            .await
            .unwrap()
            .len(),
        1
    );
}

fn arc(prefix: &str, count: usize, from: f32, to: f32, tags: &[&str]) -> Vec<VectorPoint> {
    (0..count)
        .map(|i| {
            let angle = from + (to - from) * i as f32 / count as f32;
            VectorPoint {
                id: format!("{prefix}{i:05}"),
                vector: vec![angle.cos(), angle.sin(), 0.0],
                tags: tags.iter().map(ToString::to_string).collect(),
            }
        })
        .collect()
}

fn nearest_ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|i| format!("{prefix}{i:05}")).collect()
}

#[tokio::test]
async fn search_fills_the_request_when_other_items_are_nearer() {
    let Ok(url) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let idx = PgVectorIndex::connect(&url).await.unwrap();
    let col = format!("test_crowded_{}", std::process::id());
    idx.ensure_collection(&col, 3).await.unwrap();
    idx.upsert(&col, "large", &arc("near", 12_000, 0.0, 0.5, &["common"]))
        .await
        .unwrap();
    idx.upsert(&col, "large", &arc("rare", 60, 1.0, 1.5, &["rare"]))
        .await
        .unwrap();
    idx.upsert(&col, "small", &arc("quiet", 2_000, 1.0, 1.5, &["quiet"]))
        .await
        .unwrap();
    let admin = keep_postgres::connect(&url).await.unwrap();
    admin
        .batch_execute(&format!("ANALYZE keep_vectors_{col}"))
        .await
        .unwrap();
    let query = [1.0, 0.0, 0.0];
    let ids = |hits: Vec<ScoredId>| hits.into_iter().map(|h| h.id).collect::<Vec<_>>();

    let small = idx.search(&col, "small", &query, 50).await.unwrap();
    let rare = idx
        .search_tagged(&col, "large", &query, 50, &["rare".into()])
        .await
        .unwrap();
    let large = idx.search(&col, "large", &query, 200).await.unwrap();
    let every = idx.search(&col, "large", &query, 11_000).await.unwrap();
    let common = idx
        .search_tagged(&col, "large", &query, 200, &["common".into()])
        .await
        .unwrap();
    admin
        .batch_execute(&format!(
            "DROP TABLE keep_vectors_{col};
             DELETE FROM keep_vector_collections WHERE name = '{col}'"
        ))
        .await
        .unwrap();

    assert_eq!(
        [
            small.len(),
            rare.len(),
            large.len(),
            common.len(),
            every.len()
        ],
        [50, 50, 200, 200, 11_000]
    );
    assert_eq!(ids(small), nearest_ids("quiet", 50));
    assert_eq!(ids(rare), nearest_ids("rare", 50));
}

async fn drop_collection(admin: &tokio_postgres::Client, col: &str) {
    admin
        .batch_execute(&format!(
            "DROP TABLE keep_vectors_{col};
             DELETE FROM keep_vector_collections WHERE name = '{col}'"
        ))
        .await
        .unwrap();
}

async fn own_indexes(admin: &tokio_postgres::Client, col: &str) -> Vec<(String, bool, i64)> {
    admin
        .query(
            "SELECT pg_get_expr(i.indpred, i.indrelid), i.indisvalid, s.idx_scan
             FROM pg_index i JOIN pg_stat_user_indexes s USING (indexrelid)
             WHERE i.indrelid = to_regclass($1) AND i.indpred IS NOT NULL",
            &[&format!("keep_vectors_{col}")],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

#[tokio::test]
async fn mid_size_namespaces_get_their_own_index() {
    let Ok(url) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let idx = PgVectorIndex::connect(&url).await.unwrap();
    let other = PgVectorIndex::connect(&url).await.unwrap();
    let col = format!("test_own_{}", std::process::id());
    let table = format!("keep_vectors_{col}");
    let mid = "mid's";
    idx.ensure_collection(&col, 3).await.unwrap();
    for (ns, points) in [
        ("large", arc("near", 26_000, 0.0, 0.5, &["common"])),
        (mid, arc("mine", 12_000, 0.6, 1.5, &["mine"])),
        (mid, arc("rare", 60, 1.5, 1.6, &["rare"])),
        ("small", arc("quiet", 2_000, 1.0, 1.5, &["quiet"])),
    ] {
        idx.upsert(&col, ns, &points).await.unwrap();
    }
    let admin = keep_postgres::connect(&url).await.unwrap();
    admin
        .batch_execute(&format!("ANALYZE {table}"))
        .await
        .unwrap();
    let query = [1.0, 0.0, 0.0];
    let many = |tag: &str| {
        (0..100)
            .map(|i| format!("absent{i}"))
            .chain([tag.to_string()])
            .collect::<Vec<_>>()
    };

    let (one, two) = tokio::join!(idx.maintain(&col), other.maintain(&col));
    one.unwrap();
    two.unwrap();
    let built = own_indexes(&admin, &col).await;
    let mut used = 0;
    let mut hits = Vec::new();
    for _ in 0..30 {
        hits = idx
            .search_tagged(&col, mid, &query, 50, &many("mine"))
            .await
            .unwrap();
        used = own_indexes(&admin, &col).await[0].2;
        if used > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let rare = idx
        .search_tagged(&col, mid, &query, 50, &many("rare"))
        .await
        .unwrap();

    admin
        .batch_execute(&format!(
            "UPDATE pg_index SET indisvalid = false
             WHERE indrelid = '{table}'::regclass AND indpred IS NOT NULL"
        ))
        .await
        .unwrap();
    idx.maintain(&col).await.unwrap();
    let repaired = own_indexes(&admin, &col).await;

    idx.delete_namespace(&col, mid).await.unwrap();
    admin
        .batch_execute(&format!("ANALYZE {table}"))
        .await
        .unwrap();
    idx.maintain(&col).await.unwrap();
    let emptied = own_indexes(&admin, &col).await;
    drop_collection(&admin, &col).await;

    assert_eq!(built.len(), 1, "{built:?}");
    assert!(built[0].0.contains("mid''s") && built[0].1, "{built:?}");
    assert!(used > 0);
    let ids = |hits: Vec<ScoredId>| hits.into_iter().map(|h| h.id).collect::<Vec<_>>();
    assert_eq!(ids(hits), nearest_ids("mine", 50));
    assert_eq!(ids(rare), nearest_ids("rare", 50));
    assert_eq!(repaired.len(), 1);
    assert!(repaired[0].1);
    assert!(emptied.is_empty(), "{emptied:?}");
}

#[tokio::test]
async fn a_dropped_search_stops_in_the_database() {
    let Ok(url) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
        eprintln!("skipping: KEEP_TEST_POSTGRES_URL is not set");
        return;
    };
    let idx = PgVectorIndex::connect(&url).await.unwrap();
    let col = format!("test_dropped_{}", std::process::id());
    let table = format!("keep_vectors_{col}");
    idx.ensure_collection(&col, 3).await.unwrap();
    idx.upsert(&col, "a", &arc("p", 10, 0.0, 1.0, &[]))
        .await
        .unwrap();
    let admin = keep_postgres::connect(&url).await.unwrap();
    let watcher = keep_postgres::connect(&url).await.unwrap();
    let waiting = async || -> i64 {
        watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE wait_event_type = 'Lock' AND query LIKE '%' || $1 || '%'
                   AND pid <> pg_backend_pid()",
                &[&table],
            )
            .await
            .unwrap()
            .get(0)
    };
    let query = [1.0, 0.0, 0.0];
    admin
        .batch_execute(&format!(
            "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
        ))
        .await
        .unwrap();
    let mut blocked = 0;
    for _ in 0..12 {
        let search = idx.search(&col, "a", &query, 5);
        let observed = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            waiting().await
        };
        tokio::select! {
            _ = search => panic!("the search finished while its table was locked"),
            n = observed => blocked = blocked.max(n),
        }
    }
    let mut left = i64::MAX;
    for _ in 0..25 {
        left = waiting().await;
        if left == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    admin.batch_execute("COMMIT").await.unwrap();
    let after = idx.search(&col, "a", &query, 5).await.unwrap().len();
    drop_collection(&admin, &col).await;

    assert!(blocked > 0);
    assert_eq!(left, 0);
    assert_eq!(after, 5);
}
