use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use keep_core::memory::Category;
use serde::{Deserialize, Serialize};

use crate::codec::{EntryKind, EntryMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotation {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

pub const MAX_SOURCES: usize = 16;

impl Annotation {
    pub fn is_empty(&self) -> bool {
        *self == Annotation::default()
    }

    pub fn mentions(&self, needle: &str) -> bool {
        self.sources.iter().any(|s| s.contains(needle))
            || self.note.as_deref().is_some_and(|n| n.contains(needle))
            || self.kind.as_deref().is_some_and(|k| k.contains(needle))
            || self
                .fields
                .iter()
                .any(|(k, v)| k.contains(needle) || v.contains(needle))
    }

    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|t| t <= now)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lineage {
    pub created_by: String,
    pub updated_by: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub dependencies: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub entry_id: String,
    pub kind: EntryKind,
    pub text: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub lineage: Lineage,
    #[serde(default, skip_serializing_if = "Annotation::is_empty")]
    pub annotation: Annotation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Create,
    Edit,
    Annotate,
    Metadata,
    Rename,
    Undo,
    Merge,
    Restore,
    Forget,
    Import,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Create => "create",
            ChangeKind::Edit => "edit",
            ChangeKind::Annotate => "annotate",
            ChangeKind::Metadata => "metadata",
            ChangeKind::Rename => "rename",
            ChangeKind::Undo => "undo",
            ChangeKind::Merge => "merge",
            ChangeKind::Restore => "restore",
            ChangeKind::Forget => "forget",
            ChangeKind::Import => "import",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "create" => ChangeKind::Create,
            "edit" => ChangeKind::Edit,
            "annotate" => ChangeKind::Annotate,
            "metadata" => ChangeKind::Metadata,
            "rename" => ChangeKind::Rename,
            "undo" => ChangeKind::Undo,
            "merge" => ChangeKind::Merge,
            "restore" => ChangeKind::Restore,
            "forget" => ChangeKind::Forget,
            "import" => ChangeKind::Import,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    pub path: String,
    pub category_id: Option<String>,
    pub display_name: String,
    pub description: String,
    pub project_id: Option<String>,
    pub entry_mode: EntryMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Revision {
    pub revision_id: String,
    pub memory_id: String,
    pub tree_id: String,
    pub seq: u64,
    pub parents: Vec<String>,
    pub change: ChangeKind,
    pub actor: String,
    pub harness: Option<String>,
    pub created_at: DateTime<Utc>,
    pub version: String,
    pub meta: FileMeta,
    pub entries: Vec<Entry>,
}

impl Revision {
    pub fn text(&self) -> String {
        crate::codec::render(self.entries.iter().map(|e| e.text.as_str()))
    }

    pub fn rendered_len(&self) -> usize {
        self.entries.iter().map(|e| e.text.len()).sum()
    }

    pub fn metadata_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|e| {
                serde_json::to_vec(&(
                    &e.entry_id,
                    e.kind,
                    e.created_at,
                    e.updated_at,
                    &e.lineage,
                    &e.annotation,
                ))
                .map(|v| v.len())
                .unwrap_or(0)
            })
            .sum::<usize>()
            + serde_json::to_vec(&self.meta).map(|v| v.len()).unwrap_or(0)
    }

    pub fn mentions(&self, needle: &str) -> bool {
        self.text().contains(needle)
            || self.meta.description.contains(needle)
            || self.meta.display_name.contains(needle)
            || self.entries.iter().any(|e| e.annotation.mentions(needle))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRecord {
    pub memory_id: String,
    pub tree_id: String,
    pub meta: FileMeta,
    pub head_revision_id: String,
    pub head_seq: u64,
    pub version: String,
    pub size_bytes: usize,
    pub entry_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub dependencies: BTreeSet<String>,
}

impl FileRecord {
    pub fn head(&self) -> Head {
        Head {
            revision_id: self.head_revision_id.clone(),
            version: self.version.clone(),
        }
    }

    pub fn is_live(&self) -> bool {
        self.deleted_at.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    pub revision_id: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeRecord {
    pub tree_id: String,
    pub scope: String,
    pub tree_revision: u64,
    pub erasure_generation: u64,
    pub categories: Vec<Category>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptOutcome {
    pub memory_id: Option<String>,
    pub revision_id: Option<String>,
    pub version: Option<String>,
    pub seq: Option<u64>,
    pub tree_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryChange>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EntryChange {
    pub entry_id: Option<String>,
    pub created: bool,
    pub merged: bool,
    pub dropped_sources: usize,
    pub trimmed: Vec<String>,
    pub expired: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub tree_id: String,
    pub principal: String,
    pub key: String,
    pub operation: String,
    pub digest: Option<String>,
    pub memory_id: Option<String>,
    pub outcome: Option<ReceiptOutcome>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErasureRecord {
    pub seq: u64,
    pub tree_id: String,
    pub memory_id: Option<String>,
    pub selector: String,
    pub generation: u64,
    pub purged_revisions: Vec<String>,
    pub recorded_at: DateTime<Utc>,
}
