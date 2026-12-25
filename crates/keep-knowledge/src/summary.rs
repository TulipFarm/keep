use crate::model::{Episode, Time, digest_hex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSummary {
    pub text: String,
    pub model: String,
    pub prompt_version: String,
    pub digest: String,
    pub created_at: Time,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummarySaved {
    Saved,
    Changed,
    SourceMissing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryClaim {
    pub corpus: String,
    pub source_id: String,
    pub due_at: Time,
    pub attempts: i32,
}

pub fn content_digest(episodes: &[Episode]) -> String {
    digest_of(
        episodes
            .iter()
            .map(|e| (e.id.as_str(), e.content_hash.as_str()))
            .collect(),
    )
}

pub(crate) fn digest_of(mut turns: Vec<(&str, &str)>) -> String {
    turns.sort_unstable();
    let parts: Vec<&str> = turns
        .into_iter()
        .flat_map(|(id, hash)| [id, hash])
        .collect();
    digest_hex(&parts)
}
