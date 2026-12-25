use std::sync::Arc;

use keep_ledger::{SQLITE_MIGRATIONS, SqliteErasureJournal, SqliteMemoryLedger};
use keep_memory::conformance::{self, Backend};
use keep_sqlite::Db;

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_passes_the_ledger_conformance_suite() {
    let dir = tempfile::tempdir().expect("a directory");
    let files = std::sync::atomic::AtomicUsize::new(0);
    conformance::run(|| {
        let n = files.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = dir.path().join(format!("{n}.db"));
        async move {
            let db = Db::open(&path, SQLITE_MIGRATIONS).expect("opens");
            Backend {
                ledger: Arc::new(SqliteMemoryLedger::new(db.clone())),
                journal: Arc::new(SqliteErasureJournal::new(db)),
            }
        }
    })
    .await;
}
