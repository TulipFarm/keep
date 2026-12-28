use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context as _;
use clap::{Args, Parser, Subcommand, ValueEnum};

use keep_knowledge::engine::{JobRetention, LexicalMode};

use crate::budget::{BudgetConfig, BudgetPer};

#[derive(Debug, Parser)]
#[command(
    name = "keep",
    version,
    about = "Serve Keep's Memory and Knowledge to coding agents over MCP (stdio) or HTTP"
)]
pub struct Cli {
    #[command(flatten)]
    pub service: ServiceArgs,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(about = "Speak MCP over stdin/stdout. This is how coding agents connect.")]
    Mcp(McpArgs),
    #[command(about = "Serve the JSON API over HTTP.")]
    Serve(HttpArgs),
    #[command(
        about = "Start the Keep installed on this machine, and its database, if they are not running."
    )]
    Init(InitArgs),
    #[command(
        about = "Check the Keep used on this machine, and the agents connected to it. Says how to fix each problem and changes nothing. Exit 1 if something is broken."
    )]
    Doctor,
    #[command(
        about = "Copy a SQLite Keep to one file while it runs. To restore, stop Keep, put the copy in place of keep.db, and start Keep."
    )]
    Backup(BackupArgs),
    #[command(about = "Make and hash bearer tokens for a tokens file.")]
    #[command(subcommand)]
    Token(TokenCommand),
    #[command(
        about = "Exit 0 if a running `keep serve` is ready, 1 if not. For container health checks."
    )]
    Healthcheck(HealthcheckArgs),
    #[command(
        about = "Download the pinned local embedding model into the model cache and verify its SHA-256 digests, so a later `--embedder local` start never touches the network. For baking the model into an image."
    )]
    FetchModel(FetchModelArgs),
}

#[derive(Debug, Args)]
pub struct BackupArgs {
    #[arg(help = "The file to create. An existing file is never replaced.")]
    pub file: PathBuf,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    #[arg(
        help = "If the database's Docker volume or SQLite file no longer exists, create an empty one. Existing data is never removed."
    )]
    #[arg(long)]
    pub fresh: bool,
}

#[derive(Debug, Args)]
pub struct FetchModelArgs {
    #[arg(help = "The model cache to fill. Defaults to the one the server uses.")]
    #[arg(long, env = "KEEP_MODEL_CACHE")]
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct HealthcheckArgs {
    #[arg(help = "The server's readiness endpoint.")]
    #[arg(long, default_value = "http://127.0.0.1:7357/v1/health/ready")]
    pub url: String,
}

#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    #[command(about = "Read a token from stdin and print its SHA-256, for a tokens file.")]
    Hash,
    #[command(about = "Print a new random token on the first line and its SHA-256 on the second.")]
    New,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum StorageProfile {
    #[value(help = "Everything in this process; lost on exit. For tests and trying it out.")]
    #[default]
    InMemory,
    #[value(help = "Everything in one file on this machine, used by one server at a time.")]
    Sqlite,
    #[value(help = "Postgres for records, pgvector for vectors.")]
    PostgresVector,
    #[value(help = "Postgres for records, Qdrant as a rebuildable vector projection.")]
    PostgresQdrant,
}

impl StorageProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            StorageProfile::InMemory => "in-memory",
            StorageProfile::Sqlite => "sqlite",
            StorageProfile::PostgresVector => "postgres-vector",
            StorageProfile::PostgresQdrant => "postgres-qdrant",
        }
    }
}

#[derive(Clone, Debug, Args)]
pub struct ServiceArgs {
    #[arg(help = "Where Memory and Knowledge are stored.")]
    #[arg(long, env = "KEEP_STORAGE", value_enum, default_value_t, global = true)]
    pub storage: StorageProfile,
    #[arg(
        help = "The file for the sqlite profile, created if missing. Defaults to `keep.db` in `~/.keep`. Keep it on a local disk, not a network share."
    )]
    #[arg(long, env = "KEEP_SQLITE_PATH", global = true)]
    pub sqlite_path: Option<PathBuf>,
    #[arg(help = "Postgres connection URL for the postgres-* profiles.")]
    #[arg(long, env = "KEEP_POSTGRES_URL", hide_env_values = true, global = true)]
    pub postgres_url: Option<String>,
    #[arg(
        help = "Postgres schema for every table (created if missing). Defaults to the connection's search path."
    )]
    #[arg(long, env = "KEEP_POSTGRES_SCHEMA", global = true)]
    pub postgres_schema: Option<String>,
    #[arg(
        help = "Extra CA certificate (PEM) to trust for Postgres TLS, for a database behind a private CA. Same as `sslrootcert` in the URL."
    )]
    #[arg(long, env = "KEEP_POSTGRES_CA", global = true)]
    pub postgres_ca: Option<PathBuf>,
    #[arg(help = "Qdrant URL for the postgres-qdrant profile.")]
    #[arg(long, env = "KEEP_QDRANT_URL", global = true)]
    pub qdrant_url: Option<String>,
    #[arg(
        long,
        env = "KEEP_QDRANT_API_KEY",
        hide_env_values = true,
        global = true
    )]
    pub qdrant_api_key: Option<String>,
    #[arg(help = "Extra CA certificate (PEM) to trust for an `https://` Qdrant URL.")]
    #[arg(long, env = "KEEP_QDRANT_CA", global = true)]
    pub qdrant_ca: Option<PathBuf>,
    #[arg(help = "Vector collection that holds Knowledge's points.")]
    #[arg(
        long,
        env = "KEEP_COLLECTION",
        default_value = "knowledge",
        global = true
    )]
    pub collection: String,
    #[arg(help = "Default user for calls that do not name one.")]
    #[arg(long, env = "KEEP_USER", default_value = "local", global = true)]
    pub user: String,
    #[arg(help = "Default project for calls that do not name one.")]
    #[arg(long, env = "KEEP_PROJECT", global = true)]
    pub project: Option<String>,
    #[arg(
        help = "Name recorded as the harness on every Memory revision, such as `claude-code` or `codex`."
    )]
    #[arg(long, env = "KEEP_AGENT", global = true)]
    pub agent: Option<String>,
    #[arg(
        help = "Tokenizer used to count budgets: tiktoken-o200k-base, tiktoken-cl100k-base or approx-v1."
    )]
    #[arg(
        long,
        env = "KEEP_TOKENIZER",
        default_value = "tiktoken-o200k-base",
        global = true
    )]
    pub tokenizer: String,
    #[arg(
        help = "Refuse placing files in the always-included You category (`/profile.md`, `/you/<slug>.md`)."
    )]
    #[arg(long, env = "KEEP_NO_PROFILE_WRITES", global = true)]
    pub no_profile_writes: bool,
    #[arg(
        help = "Embedder for Knowledge's vectors: `local` (an on-device ONNX model, the default when compiled in), `openai` (an OpenAI-compatible `/embeddings` endpoint), or `hash` (offline word hashing, the default otherwise). A persisted collection remembers its embedder."
    )]
    #[arg(long, env = "KEEP_EMBEDDER", value_enum, global = true)]
    pub embedder: Option<EmbedderKind>,
    #[arg(
        help = "OpenAI-compatible endpoint for `--embedder openai`, e.g. `https://api.openai.com/v1` or `http://127.0.0.1:11434/v1`."
    )]
    #[arg(long, env = "KEEP_EMBED_ENDPOINT", global = true)]
    pub embed_endpoint: Option<String>,
    #[arg(help = "Model name sent to `--embedder openai`, e.g. `text-embedding-3-small`.")]
    #[arg(long, env = "KEEP_EMBED_MODEL", global = true)]
    pub embed_model: Option<String>,
    #[arg(help = "Output vector dimensions for `--embedder openai`, e.g. `1536`.")]
    #[arg(long, env = "KEEP_EMBED_DIMENSIONS", global = true)]
    pub embed_dimensions: Option<usize>,
    #[arg(help = "API key for `--embedder openai`. Prefer KEEP_EMBED_API_KEY_FILE.")]
    #[arg(
        long,
        env = "KEEP_EMBED_API_KEY",
        hide_env_values = true,
        global = true
    )]
    pub embed_api_key: Option<String>,
    #[arg(help = "File holding the API key for `--embedder openai`.")]
    #[arg(long, env = "KEEP_EMBED_API_KEY_FILE", global = true)]
    pub embed_api_key_file: Option<PathBuf>,
    #[arg(help = "Seconds before one `--embedder openai` request times out.")]
    #[arg(
        long,
        env = "KEEP_EMBED_TIMEOUT_SECS",
        default_value_t = 60,
        global = true
    )]
    pub embed_timeout_secs: u64,
    #[arg(
        help = "Cross-encoder reranker over the fused top-N Knowledge candidates: `none` (default) or `local` (ms-marco-MiniLM-L6-v2 ONNX, requires the `local-embeddings` build feature)."
    )]
    #[arg(
        long,
        env = "KEEP_RERANKER",
        value_enum,
        default_value_t,
        global = true
    )]
    pub reranker: RerankerKind,
    #[arg(help = "How many fused Knowledge candidates the reranker reorders.")]
    #[arg(long, env = "KEEP_RERANKER_TOP_N", default_value_t = 20, global = true)]
    pub reranker_top_n: usize,
    #[arg(
        help = "Opt-in: after `knowledge_ingest` extracts facts, append newly learned durable preference/state facts to `/you/learned.md` as a reviewable Memory revision (subject to `--no-profile-writes`)."
    )]
    #[arg(long, env = "KEEP_AUTO_CURATE", global = true)]
    pub auto_curate: bool,
    #[arg(
        help = "Directory for this server's own files, such as the receipt key and the model cache. Defaults to the platform's data directory."
    )]
    #[arg(long, env = "KEEP_DATA_DIR", global = true)]
    pub data_dir: Option<PathBuf>,
    #[arg(
        help = "Lowest vector similarity, from -1 to 1, at which knowledge_context treats its best match as relevant. Defaults to the value measured for the reranker or embedder in use, or no cut-off when none was measured. -1 turns it off."
    )]
    #[arg(
        long,
        env = "KEEP_RELEVANCE_CUTOFF",
        value_parser = cutoff,
        allow_negative_numbers = true,
        global = true
    )]
    pub relevance_cutoff: Option<f32>,
    #[arg(
        help = "Cap the Knowledge evidence (tokens returned by knowledge_search, knowledge_context and knowledge_fetch) each caller may draw per window. Off by default."
    )]
    #[arg(long, env = "KEEP_EVIDENCE_BUDGET_TOKENS", global = true)]
    pub evidence_budget_tokens: Option<usize>,
    #[arg(help = "Length of the evidence budget's rolling window, in seconds.")]
    #[arg(
        long,
        env = "KEEP_EVIDENCE_BUDGET_WINDOW_SECS",
        default_value_t = 3600,
        global = true
    )]
    pub evidence_budget_window_secs: u64,
    #[arg(
        help = "Whom the evidence budget applies to: each bearer token, or each session (each `keep mcp` process)."
    )]
    #[arg(
        long,
        env = "KEEP_EVIDENCE_BUDGET_PER",
        value_enum,
        default_value = "token",
        global = true
    )]
    pub evidence_budget_per: BudgetPer,
    #[arg(
        help = "Milliseconds an ingest spends on its own source's extraction and projection jobs before answering; the background worker finishes the rest. 0 leaves all of them to the worker."
    )]
    #[arg(
        long,
        env = "KEEP_INGEST_JOB_BUDGET_MS",
        default_value_t = 5000,
        global = true
    )]
    pub ingest_job_budget_ms: u64,
    #[arg(
        help = "Milliseconds the background worker sleeps between job batches, so backlog work yields CPU to requests. 0 runs batches back to back."
    )]
    #[arg(long, env = "KEEP_JOB_PAUSE_MS", default_value_t = 200, global = true)]
    pub job_pause_ms: u64,
    #[arg(
        help = "Days a succeeded background job is kept before the worker deletes it. 0 keeps them forever."
    )]
    #[arg(
        long,
        env = "KEEP_SUCCEEDED_JOB_RETENTION_DAYS",
        default_value_t = 7,
        global = true
    )]
    pub succeeded_job_retention_days: u32,
    #[arg(
        help = "Days a failed background job, and its last error, is kept before the worker deletes it. 0 keeps them forever."
    )]
    #[arg(
        long,
        env = "KEEP_FAILED_JOB_RETENTION_DAYS",
        default_value_t = 30,
        global = true
    )]
    pub failed_job_retention_days: u32,
    #[arg(
        help = "Days a bulk import's per-document results are kept after its last change. 0 keeps them forever."
    )]
    #[arg(
        long,
        env = "KEEP_OPERATION_RETENTION_DAYS",
        default_value_t = 30,
        global = true
    )]
    pub operation_retention_days: u32,
    #[arg(
        help = "Model sessions embedding at once with `--embedder local`. Sessions times threads is the most cores embedding uses. Defaults to fit half the available cores."
    )]
    #[arg(long, env = "KEEP_ONNX_SESSIONS", global = true, value_parser = clap::value_parser!(u32).range(1..))]
    pub onnx_sessions: Option<u32>,
    #[arg(help = "ONNX Runtime threads per session with `--embedder local`.")]
    #[arg(long, env = "KEEP_ONNX_THREADS", global = true, value_parser = clap::value_parser!(u32).range(1..))]
    pub onnx_threads: Option<u32>,
    #[arg(
        help = "Lexical search backend for Knowledge: `auto` (Postgres FTS on Postgres, in-memory BM25 for in-memory), `ledger`, or `bm25`."
    )]
    #[arg(long, env = "KEEP_LEXICAL", value_enum, default_value_t, global = true)]
    pub lexical: LexicalKind,
    #[command(flatten)]
    pub model: crate::model::ModelArgs,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum LexicalKind {
    #[value(
        help = "The ledger's own search on Postgres and SQLite storage; in-memory BM25 for in-memory storage."
    )]
    #[default]
    Auto,
    #[value(
        help = "Use the storage ledger's own lexical search (Postgres FTS, or SQLite FTS5 with BM25)."
    )]
    Ledger,
    #[value(help = "Build an in-memory BM25 index over the corpus.")]
    Bm25,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EmbedderKind {
    #[value(help = "Deterministic word hashing, 256 dimensions. No model, no download.")]
    Hash,
    #[value(
        help = "BAAI/bge-small-en-v1.5 on device, 384 dimensions. Needs the `local-embeddings` build feature."
    )]
    Local,
    #[value(
        help = "Any OpenAI-compatible `/embeddings` endpoint (OpenAI, Ollama, vLLM, Voyage, LiteLLM, etc.)."
    )]
    Openai,
}

impl EmbedderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EmbedderKind::Hash => "hash",
            EmbedderKind::Local => "local",
            EmbedderKind::Openai => "openai",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum RerankerKind {
    #[value(help = "No cross-encoder reranking.")]
    #[default]
    None,
    #[value(
        help = "cross-encoder/ms-marco-MiniLM-L6-v2 on device. Needs the `local-embeddings` build feature."
    )]
    Local,
}

impl RerankerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RerankerKind::None => "none",
            RerankerKind::Local => "local",
        }
    }
}

fn cutoff(s: &str) -> Result<f32, String> {
    match s.trim().parse::<f32>() {
        Ok(v) if (-1.0..=1.0).contains(&v) => Ok(v),
        _ => Err("must be a number from -1 to 1".into()),
    }
}

impl ServiceArgs {
    pub fn embedder_kind(&self) -> EmbedderKind {
        self.embedder
            .unwrap_or(if cfg!(feature = "local-embeddings") {
                EmbedderKind::Local
            } else {
                EmbedderKind::Hash
            })
    }

    pub fn job_retention(&self) -> JobRetention {
        let days = |d: u32| (d > 0).then(|| chrono::Duration::days(d.into()));
        JobRetention {
            succeeded: days(self.succeeded_job_retention_days),
            failed: days(self.failed_job_retention_days),
            operations: days(self.operation_retention_days),
        }
    }

    pub fn lexical_mode(&self) -> LexicalMode {
        match self.lexical {
            LexicalKind::Auto => match self.storage {
                StorageProfile::InMemory => LexicalMode::Bm25(Default::default()),
                StorageProfile::Sqlite
                | StorageProfile::PostgresVector
                | StorageProfile::PostgresQdrant => LexicalMode::Ledger,
            },
            LexicalKind::Ledger => LexicalMode::Ledger,
            LexicalKind::Bm25 => LexicalMode::Bm25(Default::default()),
        }
    }

    pub fn evidence_budget(&self) -> anyhow::Result<Option<BudgetConfig>> {
        let Some(tokens) = self.evidence_budget_tokens else {
            return Ok(None);
        };
        anyhow::ensure!(tokens > 0, "--evidence-budget-tokens must be at least 1");
        anyhow::ensure!(
            self.evidence_budget_window_secs > 0,
            "--evidence-budget-window-secs must be at least 1"
        );
        Ok(Some(BudgetConfig {
            tokens,
            window: std::time::Duration::from_secs(self.evidence_budget_window_secs),
            per: self.evidence_budget_per,
        }))
    }

    pub fn sqlite_file(&self) -> anyhow::Result<PathBuf> {
        match &self.sqlite_path {
            Some(file) => Ok(file.clone()),
            None => crate::recovery::keep_home()
                .map(|home| home.join("keep.db"))
                .context("cannot find a home directory: set KEEP_SQLITE_PATH or --sqlite-path"),
        }
    }

    pub fn data_dir(&self) -> anyhow::Result<PathBuf> {
        match &self.data_dir {
            Some(d) => Ok(d.clone()),
            None => default_data_dir().ok_or_else(|| {
                anyhow::anyhow!("cannot find a data directory: set KEEP_DATA_DIR or --data-dir")
            }),
        }
    }

    pub fn model_cache(&self) -> anyhow::Result<PathBuf> {
        match std::env::var_os("KEEP_MODEL_CACHE").filter(|v| !v.is_empty()) {
            Some(d) => Ok(PathBuf::from(d)),
            None => Ok(self.data_dir()?.join("models")),
        }
    }
}

pub fn default_data_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(x) = env("XDG_DATA_HOME") {
        return Some(x.join("keep"));
    }
    if cfg!(windows) {
        return env("APPDATA").map(|a| a.join("keep"));
    }
    let home = env("HOME")?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("keep")
    } else {
        home.join(".local").join("share").join("keep")
    })
}

#[derive(Clone, Debug, Default, Args)]
pub struct McpArgs {
    #[arg(
        help = "Forward every tool call to a running `keep serve` at this URL, such as `http://127.0.0.1:7357`, instead of opening storage here. Agents connected to one daemon share its Memory and Knowledge. The bearer token comes from KEEP_API_TOKEN."
    )]
    #[arg(long, env = "KEEP_SERVER_URL")]
    pub server: Option<String>,
    #[arg(
        help = "PEM file of a CA certificate to trust for an `https://` server with a private certificate."
    )]
    #[arg(long, env = "KEEP_SERVER_CA", requires = "server")]
    pub server_ca: Option<std::path::PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct HttpArgs {
    #[arg(
        help = "Address to listen on. Anything but loopback needs KEEP_API_TOKEN or a tokens file."
    )]
    #[arg(long, env = "KEEP_BIND", default_value = "127.0.0.1:7357")]
    pub bind: SocketAddr,
    #[arg(
        help = "TOML file of hashed bearer tokens, each limited to some users, projects and permissions. KEEP_API_TOKEN stays a full-access administrator token."
    )]
    #[arg(long, env = "KEEP_TOKENS_FILE")]
    pub tokens_file: Option<std::path::PathBuf>,
    #[arg(help = "PEM certificate chain for HTTPS. Needs --tls-key.")]
    #[arg(long, env = "KEEP_TLS_CERT", requires = "tls_key")]
    pub tls_cert: Option<std::path::PathBuf>,
    #[arg(help = "PEM private key for HTTPS. Needs --tls-cert.")]
    #[arg(long, env = "KEEP_TLS_KEY", requires = "tls_cert")]
    pub tls_key: Option<std::path::PathBuf>,
    #[arg(
        help = "Allow plain HTTP on a non-loopback address, such as behind a TLS-terminating reverse proxy on a private network. Tokens then cross the network in the clear."
    )]
    #[arg(long, env = "KEEP_INSECURE_HTTP")]
    pub insecure_http: bool,
    #[arg(help = "Largest accepted request body, in bytes.")]
    #[arg(long, env = "KEEP_MAX_BODY_BYTES", default_value_t = 1 << 20)]
    pub max_body_bytes: usize,
    #[arg(
        help = "Serve a graph view of Memory and Knowledge at `/dev/graph`, for development. Needs a loopback address and no token."
    )]
    #[arg(long, env = "KEEP_DEV")]
    pub dev: bool,
    #[arg(
        help = "Serve Prometheus metrics at /metrics on this separate address. Off by default. It needs no token and never names a user, project, file or query, but keep it on a private network."
    )]
    #[arg(long, env = "KEEP_METRICS_BIND")]
    pub metrics_bind: Option<SocketAddr>,
}

pub const TOKEN_ENV: &str = "KEEP_API_TOKEN";

pub fn api_token() -> Option<String> {
    std::env::var(TOKEN_ENV)
        .ok()
        .filter(|t| !t.trim().is_empty())
}

pub fn check_bind(
    bind: &SocketAddr,
    authenticated: bool,
    tls: bool,
    insecure_http: bool,
) -> Result<Option<String>, String> {
    if bind.ip().is_loopback() {
        return Ok(None);
    }
    if !authenticated {
        return Err(format!(
            "refusing to listen on {bind} without bearer tokens: set {TOKEN_ENV} \
             or --tokens-file, or bind to 127.0.0.1"
        ));
    }
    if tls {
        return Ok(None);
    }
    if insecure_http {
        return Ok(Some(format!(
            "serving plain HTTP on {bind}: bearer tokens and memory cross the network \
             unencrypted. Use --tls-cert and --tls-key, or a TLS-terminating reverse proxy."
        )));
    }
    Err(format!(
        "refusing plain HTTP on {bind}: set --tls-cert and --tls-key, or pass \
         --insecure-http (for example behind a TLS-terminating reverse proxy)"
    ))
}

pub fn check_dev(bind: &SocketAddr, auth_open: bool) -> Result<(), String> {
    if !bind.ip().is_loopback() {
        return Err(format!(
            "refusing --dev on {bind}: the graph view is for this machine only; bind to 127.0.0.1"
        ));
    }
    if !auth_open {
        return Err(format!(
            "refusing --dev with bearer tokens set: the graph view has no authentication; \
             unset {TOKEN_ENV} and --tokens-file for local development"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_loopback_binds_need_a_token() {
        let lo: SocketAddr = "127.0.0.1:7357".parse().unwrap();
        let lo6: SocketAddr = "[::1]:7357".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:7357".parse().unwrap();
        assert_eq!(check_bind(&lo, false, false, false), Ok(None));
        assert_eq!(check_bind(&lo6, false, false, false), Ok(None));
        assert!(check_bind(&any, false, true, true).is_err());
        assert!(check_bind(&any, true, false, false).is_err());
        assert_eq!(check_bind(&any, true, true, false), Ok(None));
        assert!(check_bind(&any, true, false, true).unwrap().is_some());
    }

    #[test]
    fn dev_needs_loopback_and_no_token() {
        let lo: SocketAddr = "127.0.0.1:7357".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:7357".parse().unwrap();
        assert_eq!(check_dev(&lo, true), Ok(()));
        assert!(check_dev(&lo, false).is_err());
        assert!(check_dev(&any, true).is_err());
    }

    #[test]
    fn flags_parse_with_defaults() {
        let cli = Cli::try_parse_from(["keep", "serve", "--project", "api"]).unwrap();
        assert_eq!(cli.service.project.as_deref(), Some("api"));
        assert!(matches!(cli.command, Command::Serve(_)));
        let cli = Cli::try_parse_from(["keep", "--storage", "postgres-qdrant", "mcp"]).unwrap();
        assert_eq!(cli.service.storage, StorageProfile::PostgresQdrant);
        let cli = Cli::try_parse_from(["keep", "mcp", "--server", "http://127.0.0.1:1"]).unwrap();
        let Command::Mcp(m) = cli.command else {
            panic!("mcp")
        };
        assert_eq!(m.server.as_deref(), Some("http://127.0.0.1:1"));
    }

    #[test]
    fn job_retention_is_in_days_and_zero_keeps_forever() {
        let cli = Cli::try_parse_from(["keep", "serve"]).unwrap();
        assert_eq!(cli.service.job_retention(), JobRetention::default());
        let cli = Cli::try_parse_from([
            "keep",
            "serve",
            "--succeeded-job-retention-days",
            "0",
            "--failed-job-retention-days",
            "2",
        ])
        .unwrap();
        assert_eq!(
            cli.service.job_retention(),
            JobRetention {
                succeeded: None,
                failed: Some(chrono::Duration::days(2)),
                operations: Some(chrono::Duration::days(30)),
            }
        );
    }

    #[test]
    fn lexical_mode_defaults_to_ledger_on_postgres_and_bm25_in_memory() {
        let cli = Cli::try_parse_from(["keep", "serve"]).unwrap();
        assert!(matches!(cli.service.lexical_mode(), LexicalMode::Bm25(_)));
        for storage in ["postgres-vector", "postgres-qdrant"] {
            let cli = Cli::try_parse_from(["keep", "--storage", storage, "serve"]).unwrap();
            assert_eq!(cli.service.lexical_mode(), LexicalMode::Ledger);
        }
        let cli = Cli::try_parse_from([
            "keep",
            "--storage",
            "postgres-vector",
            "--lexical",
            "bm25",
            "serve",
        ])
        .unwrap();
        assert!(matches!(cli.service.lexical_mode(), LexicalMode::Bm25(_)));
        let cli = Cli::try_parse_from(["keep", "--lexical", "ledger", "serve"]).unwrap();
        assert_eq!(cli.service.lexical_mode(), LexicalMode::Ledger);
    }
}
