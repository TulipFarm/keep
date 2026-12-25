pub mod budget;
pub mod chat;
pub mod copilot;
pub mod credits;
pub mod dispatch;
pub mod embed;
pub mod embed_cache;
pub mod lane;
#[cfg(feature = "local-embeddings")]
pub mod local_embed;
#[cfg(feature = "local-embeddings")]
pub mod local_rerank;
pub mod mock;
pub mod openai;
pub mod ratelimit;
pub mod rerank;
pub mod timing;
pub mod tokenizer;

pub use budget::{BudgetCaps, BudgetExceeded, BudgetLedger, Price};
pub use chat::{
    Billing, ChatModel, ChatRequest, ChatResponse, Message, MessageRole, ProviderError, Usage,
};
pub use credits::{CreditLedger, CreditUsage};
pub use dispatch::{DispatchPermit, DispatchPolicy, DispatchRefused};
pub use embed::{EmbedResponse, Embedder, HashEmbedder};
pub use embed_cache::CachedEmbedder;
pub use lane::Lane;
pub use rerank::{MemoReranker, OverlapReranker, Reranker};
pub use tokenizer::{
    ApproxTokenizer, TiktokenEncoding, TiktokenTokenizer, Tokenizer, tokenizer_for,
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderDescriptor {
    pub provider: String,
    pub model: String,
    pub revision: String,
    pub mock: bool,
}
