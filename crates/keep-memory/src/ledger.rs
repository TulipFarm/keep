use async_trait::async_trait;

use crate::error::Result;
use crate::model::{ErasureRecord, FileRecord, Receipt, Revision, TreeRecord};

#[async_trait]
pub trait MemoryLedger: Send + Sync {
    async fn begin(&self) -> Result<Box<dyn LedgerTx + '_>>;
}

#[async_trait]
pub trait LedgerTx: Send {
    async fn tree(&mut self, tree_id: &str) -> Result<Option<TreeRecord>>;
    async fn put_tree(&mut self, tree: &TreeRecord) -> Result<()>;
    async fn tree_ids(&mut self, prefix: &str) -> Result<Vec<String>>;

    async fn files(&mut self, tree_id: &str, include_trashed: bool) -> Result<Vec<FileRecord>>;
    async fn file(&mut self, memory_id: &str) -> Result<Option<FileRecord>>;
    async fn put_file(&mut self, file: &FileRecord) -> Result<()>;
    async fn purge_file(&mut self, memory_id: &str) -> Result<()>;

    async fn put_revision(&mut self, revision: &Revision) -> Result<()>;
    async fn revision(&mut self, revision_id: &str) -> Result<Option<Revision>>;
    async fn revisions(&mut self, memory_id: &str) -> Result<Vec<Revision>>;
    async fn delete_revision(&mut self, revision_id: &str) -> Result<()>;

    async fn receipt(
        &mut self,
        tree_id: &str,
        principal: &str,
        key: &str,
    ) -> Result<Option<Receipt>>;
    async fn put_receipt(&mut self, receipt: &Receipt) -> Result<()>;
    async fn receipts_for_file(&mut self, memory_id: &str) -> Result<Vec<Receipt>>;

    async fn journal(&mut self, _record: &ErasureRecord) -> Result<Option<u64>> {
        Ok(None)
    }

    async fn commit(self: Box<Self>) -> Result<()>;
}

#[async_trait]
pub trait ErasureJournal: Send + Sync {
    async fn append(&self, record: ErasureRecord) -> Result<u64>;
    async fn records(&self, tree_id: &str) -> Result<Vec<ErasureRecord>>;
    fn independent(&self) -> bool;
}
