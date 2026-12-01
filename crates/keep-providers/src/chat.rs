use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::ProviderDescriptor;
use crate::budget::BudgetExceeded;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: MessageRole,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: content.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub max_output_tokens: u32,
    pub temperature: f32,
    pub seed: Option<u64>,
    pub estimated_input_tokens: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub provider_reported: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    pub usage: Usage,
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Billing {
    pub ai_credits: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    pub harness_overhead_tokens: u64,
    pub overhead_source: String,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderError {
    #[error("dispatch refused: {message}")]
    DispatchRefused { message: String },
    #[error("budget exhausted: {message}")]
    BudgetExhausted { message: String },
    #[error("rate limited (HTTP 429){}", retry_after_ms.map(|ms| format!(", retry after {ms} ms")).unwrap_or_default())]
    RateLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("request timed out")]
    Timeout,
    #[error("transport error: {message}")]
    Transport { message: String },
    #[error("malformed provider response: {message}")]
    Malformed { message: String },
    #[error("missing configuration: {message}")]
    Config { message: String },
    #[error("served model {served:?} does not match the pinned {expected:?}")]
    ModelMismatch { expected: String, served: String },
}

impl ProviderError {
    pub fn retryable(&self) -> bool {
        match self {
            ProviderError::RateLimited { .. }
            | ProviderError::Timeout
            | ProviderError::Transport { .. } => true,
            ProviderError::Http { status, .. } => *status >= 500,
            _ => false,
        }
    }

    pub fn fatal(&self) -> bool {
        matches!(self, ProviderError::ModelMismatch { .. })
    }

    pub fn retry_delay(&self, attempt: u32) -> std::time::Duration {
        let backoff = std::time::Duration::from_millis(500 * (1u64 << attempt.clamp(1, 7)));
        let asked = match self {
            ProviderError::RateLimited {
                retry_after_ms: Some(ms),
            } => std::time::Duration::from_millis(*ms),
            _ => std::time::Duration::ZERO,
        };
        backoff.max(asked).min(MAX_RETRY_WAIT)
    }
}

pub const MAX_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

impl From<BudgetExceeded> for ProviderError {
    fn from(value: BudgetExceeded) -> Self {
        ProviderError::BudgetExhausted {
            message: value.to_string(),
        }
    }
}

#[async_trait]
pub trait ChatModel: Send + Sync {
    fn descriptor(&self) -> &ProviderDescriptor;
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError>;
}
