pub mod align;
pub mod codec;
pub mod conformance;
pub mod context;
pub mod digest;
pub mod error;
pub mod inmem;
pub mod ledger;
pub mod merge;
pub mod model;
pub mod path;
pub mod portable;
pub mod service;
mod words;

pub use codec::{EntryKind, EntryMode};
pub use context::{ContextBlock, ContextBudget, ContextRequest, KnowledgeToc, Layer};
pub use error::{LimitKind, MemoryError, Result};
pub use inmem::{InMemoryJournal, InMemoryLedger};
pub use ledger::{ErasureJournal, LedgerTx, MemoryLedger};
pub use model::{
    Annotation, Confidence, Entry, EntryChange, FileRecord, Head, Revision, TreeRecord,
};
pub use service::entries::{EntryInput, EntryOutcome, EntryPatch, FileRef};
pub use service::{
    CreateFile, Edit, ForgetSelector, Hunk, ListQuery, ManualClock, MemoryService, MetadataPatch,
    OpCtx, Retention, SequentialIds,
};
