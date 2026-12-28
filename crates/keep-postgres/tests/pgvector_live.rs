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
