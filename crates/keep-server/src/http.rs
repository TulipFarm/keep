use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use crate::api::{TOOLS, tool};
use crate::auth::{Auth, Principal};
use crate::backend::SESSION_HEADER;
use crate::config::check_bind;
use crate::error::{ApiError, ErrorCode};
use crate::service::KeepService;
use crate::telemetry::Telemetry;
use crate::tls::TlsListener;

pub const DEFAULT_MAX_BODY_BYTES: usize = 1 << 20;

const LARGE_MAX_BODY_BYTES: usize = 4 << 20;

struct AppState {
    service: Arc<KeepService>,
    auth: Auth,
}

pub fn router(service: Arc<KeepService>, auth: impl Into<Auth>, max_body_bytes: usize) -> Router {
    let state = Arc::new(AppState {
        service,
        auth: auth.into(),
    });
    let large = DefaultBodyLimit::max(max_body_bytes.max(LARGE_MAX_BODY_BYTES));
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/health/live", get(health))
        .route("/v1/health/ready", get(ready))
        .route("/v1/tools", get(tools))
        .route("/v1/{area}/{op}", post(call))
        .route("/v1/knowledge/search", post(search).layer(large))
        .route("/v1/knowledge/context", post(context).layer(large))
        .route(
            "/v1/knowledge/ingest_batch",
            post(ingest_batch).layer(large),
        )
        .fallback(fallback)
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .layer(middleware::from_fn_with_state(state.clone(), count))
        .with_state(state)
}

async fn count(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    if let Some(t) = state.service.telemetry() {
        t.http_response(response.status().as_u16());
    }
    response
}

async fn serve_metrics(bind: SocketAddr, telemetry: Arc<Telemetry>) -> anyhow::Result<()> {
    let tcp = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| anyhow::anyhow!("binding the metrics address {bind}: {e}"))?;
    eprintln!("keep: metrics on http://{}/metrics", tcp.local_addr()?);
    let app = Router::new().route(
        "/metrics",
        get(move || async move {
            (
                [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
                telemetry.render(),
            )
        }),
    );
    tokio::spawn(async move {
        if let Err(e) = axum::serve(tcp, app).await {
            eprintln!("keep: metrics stopped: {e}");
        }
    });
    Ok(())
}

async fn stopped() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = interrupt => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = interrupt.await;
}

pub struct ServeConfig {
    pub bind: SocketAddr,
    pub auth: Auth,
    pub max_body_bytes: usize,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    pub insecure_http: bool,
    pub dev: bool,
    pub metrics_bind: Option<SocketAddr>,
}

pub async fn serve(service: Arc<KeepService>, config: ServeConfig) -> anyhow::Result<()> {
    let ServeConfig {
        bind,
        auth,
        max_body_bytes,
        tls,
        insecure_http,
        dev,
        metrics_bind,
    } = config;
    if let Some(warning) = check_bind(&bind, !auth.is_open(), tls.is_some(), insecure_http)
        .map_err(anyhow::Error::msg)?
    {
        eprintln!("keep: warning: {warning}");
    }
    if dev {
        crate::config::check_dev(&bind, auth.is_open()).map_err(anyhow::Error::msg)?;
    }
    let telemetry = service.telemetry().cloned();
    if let (Some(bind), Some(t)) = (metrics_bind, &telemetry) {
        serve_metrics(bind, t.clone()).await?;
    }
    let tcp = tokio::net::TcpListener::bind(bind).await?;
    eprintln!(
        "keep: listening on {}://{} (token {})",
        if tls.is_some() { "https" } else { "http" },
        tcp.local_addr()?,
        if auth.is_open() {
            "not required"
        } else {
            "required"
        }
    );
    let mut app = router(service.clone(), auth, max_body_bytes);
    if dev {
        app = app.merge(crate::dev::routes(service));
        eprintln!(
            "keep: graph view on {}://{}/dev/graph",
            if tls.is_some() { "https" } else { "http" },
            tcp.local_addr()?
        );
    }
    match tls {
        Some(config) => {
            axum::serve(TlsListener::new(tcp, config)?, app)
                .with_graceful_shutdown(stopped())
                .await?
        }
        None => {
            axum::serve(tcp, app)
                .with_graceful_shutdown(stopped())
                .await?
        }
    }
    if let Some(t) = telemetry {
        t.shutdown().await;
    }
    Ok(())
}

struct ErrorResponse(ApiError);

impl IntoResponse for ErrorResponse {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut res = (status, axum::Json(self.0.to_json())).into_response();
        if self.0.code == ErrorCode::Unauthorized {
            res.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        res
    }
}

impl From<ApiError> for ErrorResponse {
    fn from(e: ApiError) -> Self {
        Self(e)
    }
}

async fn health(State(state): State<Arc<AppState>>) -> axum::Json<Value> {
    let mut info = state.service.info();
    info["status"] = json!("ok");
    axum::Json(info)
}

async fn ready(State(state): State<Arc<AppState>>) -> Response {
    let (ok, body) = state.service.readiness().await;
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, axum::Json(body)).into_response()
}

async fn tools(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<axum::Json<Value>, ErrorResponse> {
    guard_open(&state, &headers)?;
    authorize(&state, &headers)?;
    let list: Vec<Value> = TOOLS
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "method": "POST",
                "path": t.http_path(),
                "description": t.description,
                "readOnly": t.read_only,
                "destructive": t.destructive,
                "inputSchema": (t.input_schema)(),
            })
        })
        .collect();
    Ok(axum::Json(json!({ "tools": list })))
}

async fn call(
    State(state): State<Arc<AppState>>,
    Path((area, op)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<axum::Json<Value>, ErrorResponse> {
    run(state, &area, &op, headers, body).await
}

async fn search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<axum::Json<Value>, ErrorResponse> {
    run(state, "knowledge", "search", headers, body).await
}

async fn context(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<axum::Json<Value>, ErrorResponse> {
    run(state, "knowledge", "context", headers, body).await
}

async fn ingest_batch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<axum::Json<Value>, ErrorResponse> {
    run(state, "knowledge", "ingest_batch", headers, body).await
}

async fn run(
    state: Arc<AppState>,
    area: &str,
    op: &str,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<axum::Json<Value>, ErrorResponse> {
    guard_open(&state, &headers)?;
    let principal = authorize(&state, &headers)?;
    let name = format!("{area}_{op}");
    let Some(spec) = tool(&name) else {
        return Err(
            ApiError::not_found(format!("no operation at /v1/{area}/{op}"))
                .with_reason("UNKNOWN_ROUTE")
                .into(),
        );
    };
    let body = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(ErrorCode::PayloadTooLarge, "request body is too large")
        } else {
            ApiError::invalid(format!("could not read the request body: {e}"))
        }
    })?;
    let args: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        require_json(&headers)?;
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::invalid(format!("request body is not valid JSON: {e}")))?
    };
    if !(args.is_object() || args.is_null()) {
        return Err(ApiError::invalid("request body must be a JSON object").into());
    }
    let args = principal.authorize(spec, args, state.service.defaults())?;
    let session = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 128);
    Ok(axum::Json(
        state
            .service
            .call_traced(spec.name, args, principal.label(), session, Some(&headers))
            .await?,
    ))
}

async fn fallback() -> ErrorResponse {
    ApiError::not_found("no such route")
        .with_reason("UNKNOWN_ROUTE")
        .into()
}

fn guard_open(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if !state.auth.is_open() {
        return Ok(());
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "browser requests are refused when the server has no token",
        )
        .with_reason("BROWSER_ORIGIN"));
    }
    match headers.get(header::HOST).map(|h| h.to_str()) {
        None => Ok(()),
        Some(Ok(host)) if is_loopback_host(host) => Ok(()),
        Some(_) => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "the Host header must name this machine when the server has no token",
        )
        .with_reason("NON_LOOPBACK_HOST")),
    }
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ip, port)) if port.is_empty() || port.starts_with(':') => ip,
            _ => return false,
        }
    } else {
        host.rsplit_once(':').map_or(host, |(name, _)| name)
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn require_json(headers: &HeaderMap) -> Result<(), ApiError> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if json {
        Ok(())
    } else {
        Err(
            ApiError::invalid("the request body must be sent as Content-Type: application/json")
                .with_reason("NOT_JSON"),
        )
    }
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    state
        .auth
        .identify(given)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized, "missing or wrong bearer token"))
}
