use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Distance {
    Cosine,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VectorCapabilities {
    pub backend: String,
    pub distance: Distance,
    pub max_dimensions: usize,
    pub read_your_writes: bool,
    pub namespace_filter: bool,
    pub exact_search: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorPoint {
    pub id: String,
    pub vector: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoredId {
    pub id: String,
    pub score: f32,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("unsupported capability: {0}")]
    Capability(String),
    #[error("vector has {got} dimensions, collection expects {expected}")]
    DimensionMismatch { expected: usize, got: usize },
    #[error("unknown collection {0}")]
    UnknownCollection(String),
    #[error("backend error: {0}")]
    Backend(String),
}

#[async_trait]
pub trait VectorIndex: Send + Sync {
    fn capabilities(&self) -> VectorCapabilities;
    async fn probe(&self) -> Result<(), StoreError> {
        Ok(())
    }
    async fn ensure_collection(
        &self,
        collection: &str,
        dimensions: usize,
    ) -> Result<(), StoreError>;
    async fn maintain(&self, collection: &str) -> Result<(), StoreError> {
        let _ = collection;
        Ok(())
    }
    async fn upsert(
        &self,
        collection: &str,
        namespace: &str,
        points: &[VectorPoint],
    ) -> Result<(), StoreError>;
    async fn search(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
    ) -> Result<Vec<ScoredId>, StoreError>;
    async fn search_tagged(
        &self,
        collection: &str,
        namespace: &str,
        query: &[f32],
        k: usize,
        tags: &[String],
    ) -> Result<Vec<ScoredId>, StoreError> {
        let _ = (collection, namespace, query, k, tags);
        Err(StoreError::Capability("search_tagged".into()))
    }
    async fn delete_namespace(&self, collection: &str, namespace: &str) -> Result<(), StoreError>;
    async fn delete_points(
        &self,
        collection: &str,
        namespace: &str,
        ids: &[String],
    ) -> Result<(), StoreError> {
        let _ = (collection, namespace, ids);
        Err(StoreError::Capability("delete_points".into()))
    }
}
