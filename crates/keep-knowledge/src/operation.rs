use serde::{Deserialize, Serialize};

use crate::ledger::{IngestReport, KnowledgeError, Result};

pub const INDEXING_FAILED: &str = "INDEXING_FAILED";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentState {
    Stored,
    Indexed,
    Unchanged,
    Failed,
}

impl DocumentState {
    pub const ALL: [Self; 4] = [Self::Stored, Self::Indexed, Self::Unchanged, Self::Failed];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Indexed => "indexed",
            Self::Unchanged => "unchanged",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub message: String,
}

impl DocumentError {
    pub(crate) fn indexing() -> Self {
        Self {
            code: "unavailable".into(),
            reason: Some(INDEXING_FAILED.into()),
            message: "indexing gave up on part of this document; its text is stored and \
                      searchable by word"
                .into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentResult {
    pub source_id: String,
    pub state: DocumentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DocumentError>,
}

impl DocumentResult {
    pub(crate) fn of(source_id: &str, report: &IngestReport) -> Self {
        let changed = report.source_created || report.replaced || report.episodes_added > 0;
        Self {
            source_id: source_id.into(),
            state: if changed {
                DocumentState::Stored
            } else {
                DocumentState::Unchanged
            },
            error: None,
        }
    }

    pub fn is_final(&self) -> bool {
        self.state != DocumentState::Failed
            || self
                .error
                .as_ref()
                .is_some_and(|e| e.reason.as_deref() == Some(INDEXING_FAILED))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationRef {
    pub id: String,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub digest: String,
    pub result: DocumentResult,
}

impl Recorded {
    pub fn answers(&self, digest: &str) -> bool {
        self.digest == digest && self.result.is_final()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationCounts {
    pub total: i64,
    pub stored: i64,
    pub indexed: i64,
    pub unchanged: i64,
    pub failed: i64,
}

impl OperationCounts {
    pub(crate) fn add(&mut self, state: DocumentState, n: i64) {
        self.total += n;
        match state {
            DocumentState::Stored => self.stored += n,
            DocumentState::Indexed => self.indexed += n,
            DocumentState::Unchanged => self.unchanged += n,
            DocumentState::Failed => self.failed += n,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PageRequest {
    pub state: Option<DocumentState>,
    pub after: i64,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationPage {
    pub closed: bool,
    pub counts: OperationCounts,
    pub documents: Vec<DocumentResult>,
    pub next_after: Option<i64>,
}

impl OperationPage {
    pub(crate) fn new(
        closed: bool,
        counts: OperationCounts,
        mut rows: Vec<(i64, DocumentResult)>,
        limit: usize,
    ) -> Self {
        let more = rows.len() > limit;
        rows.truncate(limit);
        Self {
            closed,
            counts,
            next_after: rows.last().filter(|_| more).map(|(id, _)| *id),
            documents: rows.into_iter().map(|(_, d)| d).collect(),
        }
    }
}

pub(crate) fn writable(closed: Option<bool>) -> Result<()> {
    match closed {
        None => Err(KnowledgeError::NotFound),
        Some(true) => Err(KnowledgeError::OperationClosed),
        Some(false) => Ok(()),
    }
}
