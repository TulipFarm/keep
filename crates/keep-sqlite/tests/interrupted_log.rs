use std::path::Path;

use keep_sqlite::{Db, Migration, Query as _, rusqlite};

const NOTES: &[Migration] = &[(
    "notes_0001",
    "CREATE TABLE notes (n INTEGER PRIMARY KEY, body TEXT NOT NULL) STRICT",
)];
const COMMITS: i64 = 40;

fn body(n: i64) -> String {
    format!("note {n} ").repeat(700)
}

async fn notes(file: &Path) -> Vec<(i64, String)> {
    let db = Db::open(file, NOTES).unwrap();
    db.read(|conn| -> rusqlite::Result<_> {
        assert_eq!(
            conn.one("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
            Some("ok".into())
        );
        conn.all("SELECT n, body FROM notes ORDER BY n", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
    })
    .await
    .unwrap()
}

async fn reopened(database: &[u8], log: &[u8]) -> i64 {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keep.db");
    std::fs::write(&file, database).unwrap();
    std::fs::write(dir.path().join("keep.db-wal"), log).unwrap();
    let kept = notes(&file).await;
    let count = kept.len() as i64;
    let whole: Vec<_> = (1..=count).map(|n| (n, body(n))).collect();
    assert!(kept == whole, "{count} notes, but not the first {count}");
    count
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_cut_or_damaged_anywhere_opens_with_the_first_commits_whole() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keep.db");
    let db = Db::open(&file, NOTES).unwrap();
    for n in 1..=COMMITS {
        db.write(|tx| -> rusqlite::Result<_> {
            tx.run("INSERT INTO notes (n, body) VALUES (?1, ?2)", (n, body(n)))
        })
        .await
        .unwrap();
    }
    let database = std::fs::read(&file).unwrap();
    let log = std::fs::read(dir.path().join("keep.db-wal")).unwrap();
    assert_eq!(reopened(&database, &log).await, COMMITS);

    let mut last = 0;
    let mut seen = std::collections::BTreeSet::new();
    for cut in (0..log.len()).step_by(log.len() / 120) {
        let kept = reopened(&database, &log[..cut]).await;
        assert!(kept >= last, "a longer log kept fewer notes");
        last = kept;
        seen.insert(kept);
    }
    assert!(
        seen.len() > 30,
        "the cuts landed in too few commits: {seen:?}"
    );

    for at in (0..log.len()).step_by(log.len() / 40) {
        let mut damaged = log.clone();
        damaged[at] ^= 0xFF;
        assert!(reopened(&database, &damaged).await <= COMMITS);
    }
}
