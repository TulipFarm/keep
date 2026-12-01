//! Choosing and loading Knowledge's embedder and optional reranker.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use keep_providers::openai::{ApiStyle, AuthHeader, OpenAiCompatibleEmbedder, OpenAiConfig};
use keep_providers::{
    BudgetCaps, BudgetLedger, CachedEmbedder, DispatchPolicy, Embedder, HashEmbedder, Price,
    Reranker,
};

use crate::config::{EmbedderKind, RerankerKind, ServiceArgs};
use crate::settings::EmbedderRecord;

/// Dimensions of the hash embedder, as earlier servers used.
pub const HASH_DIMENSIONS: usize = 256;

/// Bounded in-memory embedding cache size for `keep serve`.
const EMBED_CACHE_MAX_ENTRIES: usize = 16_384;

/// What `args.embedder_kind()` would record, without loading a model.
pub fn record(args: &ServiceArgs) -> anyhow::Result<EmbedderRecord> {
    match args.embedder_kind() {
        EmbedderKind::Hash => Ok(EmbedderRecord::of(&HashEmbedder::new(HASH_DIMENSIONS))),
        EmbedderKind::Local => local_record(),
        EmbedderKind::Openai => openai_record(args),
    }
}

/// Build the embedder. `local` downloads its pinned model into the model
/// cache on first use; `openai` calls the configured endpoint; `hash` is
/// offline.
pub async fn load(args: &ServiceArgs) -> anyhow::Result<Arc<dyn Embedder>> {
    match args.embedder_kind() {
        EmbedderKind::Hash => Ok(Arc::new(HashEmbedder::new(HASH_DIMENSIONS))),
        EmbedderKind::Local => load_local(args, &args.model_cache()?).await,
        EmbedderKind::Openai => load_openai(args),
    }
}

/// Build the optional cross-encoder reranker.
pub async fn load_reranker(args: &ServiceArgs) -> anyhow::Result<Option<Arc<dyn Reranker>>> {
    match args.reranker {
        RerankerKind::None => Ok(None),
        RerankerKind::Local => load_local_reranker(args, &args.model_cache()?)
            .await
            .map(Some),
    }
}

fn openai_params(args: &ServiceArgs) -> anyhow::Result<(String, String, usize)> {
    let endpoint = args
        .embed_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("KEEP_EMBED_ENDPOINT (or --embed-endpoint) is required with --embedder openai")?
        .to_owned();
    let model = args
        .embed_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("KEEP_EMBED_MODEL (or --embed-model) is required with --embedder openai")?
        .to_owned();
    let dimensions = args.embed_dimensions.filter(|&d| d > 0).context(
        "KEEP_EMBED_DIMENSIONS (or --embed-dimensions) must be > 0 with --embedder openai",
    )?;
    Ok((endpoint, model, dimensions))
}

fn openai_record(args: &ServiceArgs) -> anyhow::Result<EmbedderRecord> {
    let (_endpoint, model, dimensions) = openai_params(args)?;
    Ok(EmbedderRecord {
        provider: "openai-compatible".into(),
        model,
        revision: "unpinned".into(),
        dimensions,
    })
}

fn openai_api_key(args: &ServiceArgs) -> anyhow::Result<Option<String>> {
    match (&args.embed_api_key, &args.embed_api_key_file) {
        (Some(_), Some(_)) => {
            bail!("set KEEP_EMBED_API_KEY or KEEP_EMBED_API_KEY_FILE, not both")
        }
        (Some(k), None) => Ok(Some(k.trim().to_owned()).filter(|k| !k.is_empty())),
        (None, Some(path)) => {
            let k = std::fs::read_to_string(path)
                .with_context(|| format!("reading KEEP_EMBED_API_KEY_FILE {}", path.display()))?;
            let k = k.trim().to_owned();
            if k.is_empty() {
                bail!("KEEP_EMBED_API_KEY_FILE {} is empty", path.display());
            }
            Ok(Some(k))
        }
        (None, None) => Ok(None),
    }
}

fn load_openai(args: &ServiceArgs) -> anyhow::Result<Arc<dyn Embedder>> {
    let (endpoint, model, dimensions) = openai_params(args)?;
    let api_key = openai_api_key(args)?;
    if args.embed_timeout_secs == 0 {
        bail!("--embed-timeout-secs must be at least 1");
    }
    let config = OpenAiConfig {
        base_url: endpoint.clone(),
        api_key,
        model: model.clone(),
        revision: "unpinned".into(),
        price: Price::default(),
        timeout: Duration::from_secs(args.embed_timeout_secs),
        api_style: ApiStyle::Openai,
        auth_header: AuthHeader::Bearer,
        api_version: None,
        deployment: None,
        served_model: None,
        reasoning_effort: None,
        limiter: None,
    };
    let caps = BudgetCaps {
        max_calls: u64::MAX / 2,
        max_input_tokens: u64::MAX / 2,
        max_output_tokens: u64::MAX / 2,
        max_cost_usd: f64::MAX,
    };
    let permit = DispatchPolicy {
        manifest_allows: true,
        operator_allows: true,
    }
    .permit("keep-server", Vec::new())
    .map_err(|e| anyhow!("{e}"))?;
    let ledger = Arc::new(BudgetLedger::new(caps));
    let inner = OpenAiCompatibleEmbedder::new(config, dimensions, &permit, ledger)
        .map_err(|e| anyhow!("KEEP_EMBED_ENDPOINT: {e}"))?
        .with_request_dimensions(true);
    let cache_extra = format!("endpoint={endpoint};model={model};dim={dimensions}");
    let cached = CachedEmbedder::new(Arc::new(inner), &cache_extra, None)
        .map_err(|e| anyhow!("initializing OpenAI embedding cache: {e}"))?
        .with_max_entries(EMBED_CACHE_MAX_ENTRIES);
    Ok(Arc::new(cached))
}

#[cfg(feature = "local-embeddings")]
fn local_record() -> anyhow::Result<EmbedderRecord> {
    use keep_providers::local_embed::*;
    Ok(EmbedderRecord {
        provider: "local-onnx".into(),
        model: BGE_SMALL_EN_V1_5_REPO.into(),
        revision: BGE_SMALL_EN_V1_5_REVISION.into(),
        dimensions: BGE_SMALL_EN_V1_5_DIMENSIONS,
    })
}

#[cfg(feature = "local-embeddings")]
async fn load_local(args: &ServiceArgs, model_cache: &Path) -> anyhow::Result<Arc<dyn Embedder>> {
    use keep_providers::local_embed::{LocalEmbedConfig, LocalEmbedder};
    let mut config =
        LocalEmbedConfig::bge_small_en_v1_5(model_cache.to_owned()).with_env_overrides()?;
    if let Some(n) = args.onnx_sessions {
        config.sessions = Some(n as usize);
    }
    if let Some(n) = args.onnx_threads {
        config.intra_threads = Some(n as usize);
    }
    let (sessions, threads) = config.parallelism();
    eprintln!(
        "keep: local embeddings use {sessions} session(s) x {threads} thread(s){}",
        if config.allow_spinning {
            ", spinning"
        } else {
            ""
        }
    );
    if !config.model_dir().exists() {
        eprintln!(
            "keep: downloading the local embedding model (about 130 MB) into {}",
            model_cache.display()
        );
    }
    let cache_extra = format!(
        "pool={:?};max_len={};device={:?};sha256={}",
        config.pooling,
        config.max_length,
        config.device,
        config.sha256.join(",")
    );
    let e = LocalEmbedder::load(config)
        .await
        .map_err(|e| anyhow::anyhow!("loading the local embedding model: {e}"))?;
    let cached = CachedEmbedder::new(Arc::new(e), &cache_extra, None)
        .map_err(|e| anyhow::anyhow!("initializing local embedding cache: {e}"))?
        .with_max_entries(EMBED_CACHE_MAX_ENTRIES);
    Ok(Arc::new(cached))
}

#[cfg(feature = "local-embeddings")]
async fn load_local_reranker(
    args: &ServiceArgs,
    model_cache: &Path,
) -> anyhow::Result<Arc<dyn Reranker>> {
    use keep_providers::local_rerank::{LocalRerankConfig, LocalReranker};
    let mut config =
        LocalRerankConfig::ms_marco_minilm_l6_v2(model_cache.to_owned()).with_env_overrides()?;
    if let Some(n) = args.onnx_sessions {
        config.sessions = Some(n as usize);
    }
    if let Some(n) = args.onnx_threads {
        config.intra_threads = Some(n as usize);
    }
    let reranker = LocalReranker::load(config)
        .await
        .map_err(|e| anyhow::anyhow!("loading the local reranker model: {e}"))?;
    Ok(Arc::new(reranker))
}

/// Download (or verify) the pinned local model under `model_cache`, and
/// return the directory holding it.
#[cfg(feature = "local-embeddings")]
pub async fn fetch_local(model_cache: &Path) -> anyhow::Result<std::path::PathBuf> {
    use keep_providers::local_embed::{LocalEmbedConfig, ensure_files};
    let config =
        LocalEmbedConfig::bge_small_en_v1_5(model_cache.to_owned()).with_env_overrides()?;
    ensure_files(&config)
        .await
        .map_err(|e| anyhow::anyhow!("fetching the local embedding model: {e}"))?;
    Ok(config.model_dir())
}

#[cfg(not(feature = "local-embeddings"))]
pub async fn fetch_local(_: &Path) -> anyhow::Result<std::path::PathBuf> {
    Err(not_compiled())
}

#[cfg(not(feature = "local-embeddings"))]
fn local_record() -> anyhow::Result<EmbedderRecord> {
    Err(not_compiled())
}

#[cfg(not(feature = "local-embeddings"))]
async fn load_local(_: &ServiceArgs, _: &Path) -> anyhow::Result<Arc<dyn Embedder>> {
    Err(not_compiled())
}

#[cfg(not(feature = "local-embeddings"))]
async fn load_local_reranker(_: &ServiceArgs, _: &Path) -> anyhow::Result<Arc<dyn Reranker>> {
    Err(anyhow::anyhow!(
        "--reranker local needs a keep binary built with the local-embeddings feature \
         (cargo build -p keep-server --features local-embeddings); use --reranker none otherwise"
    ))
}

#[cfg(not(feature = "local-embeddings"))]
fn not_compiled() -> anyhow::Error {
    anyhow::anyhow!(
        "--embedder local needs a keep binary built with the local-embeddings feature \
         (cargo build -p keep-server --features local-embeddings); use --embedder hash or --embedder openai otherwise"
    )
}
