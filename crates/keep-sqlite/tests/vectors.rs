use keep_sqlite::{Db, SqliteVectorIndex};
use keep_store::{ScoredId, VectorIndex, VectorPoint};

fn point(id: &str, vector: [f32; 3], tags: &[&str]) -> VectorPoint {
    VectorPoint {
        id: id.into(),
        vector: vector.into(),
        tags: tags.iter().map(ToString::to_string).collect(),
    }
}

fn arc(prefix: &str, count: usize, from: f32, to: f32, tags: &[&str]) -> Vec<VectorPoint> {
    (0..count)
        .map(|i| {
            let angle = from + (to - from) * i as f32 / count as f32;
            let id = format!("{prefix}{i:05}");
            point(&id, [angle.cos(), angle.sin(), 0.0], tags)
        })
        .collect()
}

fn ids(hits: Vec<ScoredId>) -> Vec<String> {
    hits.into_iter().map(|h| h.id).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn vectors_stay_in_their_namespace_and_outlive_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keep.db");
    let near_a1 = [0.9, 0.1, 0.0];
    {
        let index = SqliteVectorIndex::new(Db::open(&file, &[]).unwrap());
        index.ensure_collection("notes", 3).await.unwrap();
        let a = [
            point("a1", [1.0, 0.0, 0.0], &["s1"]),
            point("a2", [0.0, 1.0, 0.0], &["s2"]),
        ];
        index.upsert("notes", "a", &a).await.unwrap();
        let b = [point("b1", [1.0, 0.0, 0.0], &[])];
        index.upsert("notes", "b", &b).await.unwrap();
    }
    let index = SqliteVectorIndex::new(Db::open(&file, &[]).unwrap());
    let search = |space: &'static str, tags: Option<&'static str>| {
        let index = index.clone();
        async move {
            let hits = match tags {
                None => index.search("notes", space, &near_a1, 5).await,
                Some(tag) => {
                    let tags = [tag.to_owned()];
                    index
                        .search_tagged("notes", space, &near_a1, 5, &tags)
                        .await
                }
            };
            ids(hits.unwrap())
        }
    };
    assert_eq!(search("a", None).await, ["a1", "a2"]);
    assert_eq!(search("a", Some("s2")).await, ["a2"]);
    assert!(search("b", Some("s1")).await.is_empty());

    let moved = [point("a1", [1.0, 0.0, 0.0], &["s2"])];
    index.upsert("notes", "a", &moved).await.unwrap();
    assert!(search("a", Some("s1")).await.is_empty());
    assert_eq!(search("a", Some("s2")).await, ["a1", "a2"]);

    assert!(index.ensure_collection("notes", 4).await.is_err());
    assert!(index.search("notes", "a", &[1.0, 0.0], 5).await.is_err());
    index.delete_namespace("notes", "a").await.unwrap();
    assert!(search("a", None).await.is_empty());
    assert_eq!(search("b", None).await, ["b1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn search_fills_the_request_when_other_items_are_nearer() {
    let dir = tempfile::tempdir().unwrap();
    let index = SqliteVectorIndex::new(Db::open(&dir.path().join("keep.db"), &[]).unwrap());
    index.ensure_collection("notes", 3).await.unwrap();
    let near = arc("near", 12_000, 0.0, 0.5, &["common"]);
    let rare = arc("rare", 60, 1.0, 1.5, &["rare"]);
    let quiet = arc("quiet", 2_000, 1.0, 1.5, &["quiet"]);
    index.upsert("notes", "large", &near).await.unwrap();
    index.upsert("notes", "large", &rare).await.unwrap();
    index.upsert("notes", "small", &quiet).await.unwrap();

    let query = [1.0, 0.0, 0.0];
    let first = |prefix: &str, n: usize| -> Vec<String> {
        (0..n).map(|i| format!("{prefix}{i:05}")).collect()
    };
    let small = index.search("notes", "small", &query, 50).await.unwrap();
    assert_eq!(ids(small), first("quiet", 50));
    let tags = ["rare".to_owned()];
    let tagged = index.search_tagged("notes", "large", &query, 50, &tags);
    assert_eq!(ids(tagged.await.unwrap()), first("rare", 50));
    let large = index.search("notes", "large", &query, 200).await.unwrap();
    assert_eq!(ids(large), first("near", 200));
}
