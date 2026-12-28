pub mod lexical;
pub mod memory_vector;
pub mod vector;

pub use lexical::{Bm25Index, Bm25Params, LexicalIndex};
pub use memory_vector::InMemoryVectorIndex;
pub use vector::{Distance, ScoredId, StoreError, VectorCapabilities, VectorIndex, VectorPoint};

pub fn rank(mut hits: Vec<ScoredId>, k: usize) -> Vec<ScoredId> {
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    hits.truncate(k);
    hits
}
