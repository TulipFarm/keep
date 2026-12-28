use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, anyhow, bail};
use async_trait::async_trait;
use axum::http::HeaderMap;
use keep_knowledge::model::{JobQueue, Lane, Time};
use keep_providers::{ChatModel, ChatRequest, ChatResponse, ProviderDescriptor, ProviderError};
use opentelemetry::metrics::{Counter, Gauge, Histogram, MeterProvider as _, UpDownCounter};
use opentelemetry::propagation::TextMapPropagator as _;
use opentelemetry::trace::{
    Span as _, SpanKind, Status, TraceContextExt as _, Tracer as _, TracerProvider as _,
};
use opentelemetry::{Context, KeyValue};
use opentelemetry_http::{Bytes, HeaderExtractor, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{MetricExporter, SpanExporter, WithHttpConfig as _};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};

const BUCKETS: [f64; 16] = [
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 30.0, 60.0,
];
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Counter,
    UpDown,
    Gauge,
    Histogram,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Metric {
    BuildInfo,
    ToolDuration,
    ToolsInFlight,
    HttpResponses,
    PhaseDuration,
    PhaseItems,
    Jobs,
    OldestDueJob,
    ModelDuration,
    ModelTokens,
}

struct Def {
    metric: Metric,
    kind: Kind,
    otel: &'static str,
    prometheus: &'static str,
    help: &'static str,
}

const DEFS: [Def; 10] = [
    Def {
        metric: Metric::BuildInfo,
        kind: Kind::Gauge,
        otel: "keep.build.info",
        prometheus: "keep_build_info",
        help: "Always 1, labelled with the running version and storage profile.",
    },
    Def {
        metric: Metric::ToolDuration,
        kind: Kind::Histogram,
        otel: "keep.tool.call.duration",
        prometheus: "keep_tool_call_duration_seconds",
        help: "Tool call time. The outcome is ok, an error code, cancelled when the client gave up, or panicked.",
    },
    Def {
        metric: Metric::ToolsInFlight,
        kind: Kind::UpDown,
        otel: "keep.tool.calls.in_flight",
        prometheus: "keep_tool_calls_in_flight",
        help: "Tool calls running now.",
    },
    Def {
        metric: Metric::HttpResponses,
        kind: Kind::Counter,
        otel: "keep.http.responses",
        prometheus: "keep_http_responses_total",
        help: "HTTP responses by status code, including rejected requests.",
    },
    Def {
        metric: Metric::PhaseDuration,
        kind: Kind::Histogram,
        otel: "keep.phase.duration",
        prometheus: "keep_phase_duration_seconds",
        help: "Time in each internal phase of search, ingestion and background jobs.",
    },
    Def {
        metric: Metric::PhaseItems,
        kind: Kind::Counter,
        otel: "keep.phase.items",
        prometheus: "keep_phase_items_total",
        help: "Items each internal phase handled.",
    },
    Def {
        metric: Metric::Jobs,
        kind: Kind::Gauge,
        otel: "keep.jobs",
        prometheus: "keep_jobs",
        help: "Knowledge jobs in the whole database by lane and state.",
    },
    Def {
        metric: Metric::OldestDueJob,
        kind: Kind::Gauge,
        otel: "keep.job.oldest_due.age",
        prometheus: "keep_job_oldest_due_age_seconds",
        help: "How long the oldest due Knowledge job of each lane has waited, or 0.",
    },
    Def {
        metric: Metric::ModelDuration,
        kind: Kind::Histogram,
        otel: "keep.model.call.duration",
        prometheus: "keep_model_call_duration_seconds",
        help: "Model call time, including the wait for a free slot.",
    },
    Def {
        metric: Metric::ModelTokens,
        kind: Kind::Counter,
        otel: "keep.model.tokens",
        prometheus: "keep_model_tokens_total",
        help: "Model tokens by direction.",
    },
];

impl Kind {
    fn prometheus(self) -> &'static str {
        match self {
            Kind::Counter => "counter",
            Kind::UpDown | Kind::Gauge => "gauge",
            Kind::Histogram => "histogram",
        }
    }
}

type Label = (&'static str, Cow<'static, str>);
type SeriesMap = BTreeMap<(Metric, Vec<Label>), Series>;

#[derive(Clone, Debug, Default)]
struct Series {
    value: f64,
    count: u64,
    buckets: [u64; BUCKETS.len()],
}

enum Instrument {
    Counter(Counter<f64>),
    UpDown(UpDownCounter<f64>),
    Gauge(Gauge<f64>),
    Histogram(Histogram<f64>),
}

struct Otlp {
    metrics: Option<(SdkMeterProvider, BTreeMap<Metric, Instrument>)>,
    traces: Option<(SdkTracerProvider, SdkTracer)>,
}

pub struct Telemetry {
    series: Mutex<SeriesMap>,
    otlp: Option<Otlp>,
}

impl Telemetry {
    pub fn from_env(prometheus: bool, storage: &'static str) -> anyhow::Result<Option<Arc<Self>>> {
        let otlp = Otlp::from_env()?;
        if !prometheus && otlp.is_none() {
            return Ok(None);
        }
        let telemetry = Arc::new(Self {
            series: Mutex::default(),
            otlp,
        });
        telemetry.record(
            Metric::BuildInfo,
            vec![
                ("version", env!("CARGO_PKG_VERSION").into()),
                ("storage", storage.into()),
            ],
            1.0,
        );
        let sink = Arc::clone(&telemetry);
        keep_providers::timing::set_sink(Box::new(move |phase, elapsed, items| {
            sink.phase(phase, elapsed, items);
        }));
        Ok(Some(telemetry))
    }

    fn lock(&self) -> MutexGuard<'_, SeriesMap> {
        self.series.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, metric: Metric, labels: Vec<Label>, value: f64) {
        if let Some((_, instruments)) = self.otlp.as_ref().and_then(|o| o.metrics.as_ref()) {
            let attrs: Vec<KeyValue> = labels
                .iter()
                .map(|(k, v)| KeyValue::new(*k, v.clone()))
                .collect();
            match &instruments[&metric] {
                Instrument::Counter(i) => i.add(value, &attrs),
                Instrument::UpDown(i) => i.add(value, &attrs),
                Instrument::Gauge(i) => i.record(value, &attrs),
                Instrument::Histogram(i) => i.record(value, &attrs),
            }
        }
        let mut series = self.lock();
        let s = series.entry((metric, labels)).or_default();
        match def(metric).kind {
            Kind::Gauge => s.value = value,
            Kind::Counter | Kind::UpDown => s.value += value,
            Kind::Histogram => {
                s.value += value;
                s.count += 1;
                for (n, le) in s.buckets.iter_mut().zip(BUCKETS) {
                    *n += u64::from(value <= le);
                }
            }
        }
    }

    fn phase(&self, phase: &'static str, elapsed: Duration, items: u64) {
        let labels: Vec<Label> = vec![("phase", phase.into())];
        if !elapsed.is_zero() {
            self.record(Metric::PhaseDuration, labels.clone(), elapsed.as_secs_f64());
            self.phase_span(phase, elapsed, items);
        }
        if items > 0 {
            self.record(Metric::PhaseItems, labels, items as f64);
        }
    }

    fn phase_span(&self, phase: &'static str, elapsed: Duration, items: u64) {
        let Some((_, tracer)) = self.otlp.as_ref().and_then(|o| o.traces.as_ref()) else {
            return;
        };
        let parent = Context::current();
        if !parent.has_active_span() {
            return;
        }
        let end = SystemTime::now();
        let mut span = tracer
            .span_builder(phase)
            .with_start_time(end - elapsed)
            .with_attributes([KeyValue::new("keep.items", items as i64)])
            .start_with_context(tracer, &parent);
        span.end_with_timestamp(end);
    }

    pub fn http_response(&self, status: u16) {
        self.record(
            Metric::HttpResponses,
            vec![("status", status.to_string().into())],
            1.0,
        );
    }

    pub fn jobs(&self, queue: Option<(JobQueue, Time)>) {
        let Some((queue, now)) = queue else {
            self.lock()
                .retain(|(m, _), _| !matches!(m, Metric::Jobs | Metric::OldestDueJob));
            return;
        };
        for lane in Lane::ALL {
            let q = queue.lane(lane);
            for (state, n) in [
                ("pending", q.counts.pending),
                ("running", q.counts.running),
                ("retry_scheduled", q.counts.retry_scheduled),
                ("failed", q.counts.failed),
            ] {
                let labels = vec![("lane", lane.as_str().into()), ("state", state.into())];
                self.record(Metric::Jobs, labels, n as f64);
            }
            let age = q
                .oldest_due
                .and_then(|t| (now - t).to_std().ok())
                .unwrap_or_default();
            let labels = vec![("lane", lane.as_str().into())];
            self.record(Metric::OldestDueJob, labels, age.as_secs_f64());
        }
    }

    fn start_span(&self, tool: &'static str, headers: Option<&HeaderMap>) -> Option<Context> {
        let (_, tracer) = self.otlp.as_ref()?.traces.as_ref()?;
        let parent = headers.map_or_else(Context::new, |h| {
            TraceContextPropagator::new().extract_with_context(&Context::new(), &HeaderExtractor(h))
        });
        let span = tracer
            .span_builder(tool)
            .with_kind(SpanKind::Server)
            .start_with_context(tracer, &parent);
        Some(parent.with_span(span))
    }

    pub fn render(&self) -> String {
        let series = self.lock();
        let mut out = String::new();
        for d in &DEFS {
            let mut rows = series
                .iter()
                .filter(|((m, _), _)| *m == d.metric)
                .peekable();
            if rows.peek().is_none() {
                continue;
            }
            let name = d.prometheus;
            let _ = writeln!(out, "# HELP {name} {}", d.help);
            let _ = writeln!(out, "# TYPE {name} {}", d.kind.prometheus());
            for ((_, labels), s) in rows {
                let plain = braces(labels, None);
                if d.kind != Kind::Histogram {
                    let _ = writeln!(out, "{name}{plain} {}", s.value);
                    continue;
                }
                for (n, le) in s.buckets.iter().zip(BUCKETS) {
                    let labels = braces(labels, Some(&le.to_string()));
                    let _ = writeln!(out, "{name}_bucket{labels} {n}");
                }
                let inf = braces(labels, Some("+Inf"));
                let _ = writeln!(out, "{name}_bucket{inf} {}", s.count);
                let _ = writeln!(out, "{name}_sum{plain} {}", s.value);
                let _ = writeln!(out, "{name}_count{plain} {}", s.count);
            }
        }
        out
    }

    pub async fn shutdown(self: Arc<Self>) {
        let flushed = tokio::task::spawn_blocking(move || {
            let Some(otlp) = &self.otlp else { return };
            if let Some((provider, _)) = &otlp.traces {
                let _ = provider.shutdown_with_timeout(FLUSH_TIMEOUT);
            }
            if let Some((provider, _)) = &otlp.metrics {
                let _ = provider.shutdown_with_timeout(FLUSH_TIMEOUT);
            }
        });
        let _ = tokio::time::timeout(FLUSH_TIMEOUT * 2, flushed).await;
    }
}

fn def(metric: Metric) -> &'static Def {
    &DEFS[metric as usize]
}

fn braces(labels: &[Label], le: Option<&str>) -> String {
    let mut parts: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
    parts.extend(le.map(|le| format!("le=\"{le}\"")));
    if parts.is_empty() {
        String::new()
    } else {
        format!("{{{}}}", parts.join(","))
    }
}

pub struct ToolCall {
    telemetry: Option<Arc<Telemetry>>,
    tool: &'static str,
    log: bool,
    started: Instant,
    outcome: Option<&'static str>,
    failed: bool,
    context: Option<Context>,
}

impl ToolCall {
    pub fn start(
        telemetry: Option<Arc<Telemetry>>,
        tool: &'static str,
        headers: Option<&HeaderMap>,
        log: bool,
    ) -> Self {
        let context = telemetry.as_ref().and_then(|t| {
            t.record(Metric::ToolsInFlight, vec![("tool", tool.into())], 1.0);
            t.start_span(tool, headers)
        });
        Self {
            telemetry,
            tool,
            log,
            started: Instant::now(),
            outcome: None,
            failed: false,
            context,
        }
    }

    pub fn context(&self) -> Context {
        self.context.clone().unwrap_or_default()
    }

    pub fn finish(mut self, outcome: &'static str, failed: bool) {
        self.outcome = Some(outcome);
        self.failed = failed;
    }
}

impl Drop for ToolCall {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        let outcome = self.outcome.unwrap_or(if std::thread::panicking() {
            "panicked"
        } else {
            "cancelled"
        });
        if self.log {
            eprintln!(
                "keep: tool={} outcome={outcome} ms={}",
                self.tool,
                elapsed.as_millis()
            );
        }
        let Some(t) = &self.telemetry else { return };
        let tool: Label = ("tool", self.tool.into());
        t.record(Metric::ToolsInFlight, vec![tool.clone()], -1.0);
        t.record(
            Metric::ToolDuration,
            vec![tool, ("outcome", outcome.into())],
            elapsed.as_secs_f64(),
        );
        if let Some(cx) = &self.context {
            let span = cx.span();
            span.set_attribute(KeyValue::new("keep.outcome", outcome));
            if self.failed || outcome == "panicked" {
                span.set_status(Status::error(outcome));
            }
            span.end();
        }
    }
}

pub struct Metered {
    inner: Arc<dyn ChatModel>,
    telemetry: Arc<Telemetry>,
}

impl Metered {
    pub fn new(inner: Arc<dyn ChatModel>, telemetry: Arc<Telemetry>) -> Self {
        Self { inner, telemetry }
    }
}

#[async_trait]
impl ChatModel for Metered {
    fn descriptor(&self) -> &ProviderDescriptor {
        self.inner.descriptor()
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let started = Instant::now();
        let out = self.inner.complete(request).await;
        let outcome = if out.is_ok() { "ok" } else { "error" };
        self.telemetry.record(
            Metric::ModelDuration,
            vec![("outcome", outcome.into())],
            started.elapsed().as_secs_f64(),
        );
        if let Ok(r) = &out {
            for (direction, n) in [
                ("input", r.usage.input_tokens),
                ("output", r.usage.output_tokens),
            ] {
                let labels = vec![("direction", direction.into())];
                self.telemetry.record(Metric::ModelTokens, labels, n as f64);
            }
        }
        out
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn signal(name: &str) -> anyhow::Result<bool> {
    let endpoint = format!("OTEL_EXPORTER_OTLP_{name}_ENDPOINT");
    if var(&endpoint)
        .or_else(|| var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        .is_none()
    {
        return Ok(false);
    }
    let exporter = format!("OTEL_{name}_EXPORTER");
    match var(&exporter).as_deref() {
        Some("none") => return Ok(false),
        None | Some("otlp") => {}
        Some(_) => bail!("{exporter} must be otlp or none"),
    }
    for protocol in [
        format!("OTEL_EXPORTER_OTLP_{name}_PROTOCOL"),
        "OTEL_EXPORTER_OTLP_PROTOCOL".to_owned(),
    ] {
        match var(&protocol).as_deref() {
            None => {}
            Some("http/protobuf") => break,
            Some(_) => bail!("{protocol} must be http/protobuf, the only protocol Keep sends"),
        }
    }
    Ok(true)
}

impl Otlp {
    fn from_env() -> anyhow::Result<Option<Self>> {
        if var("OTEL_SDK_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            return Ok(None);
        }
        let (traces, metrics) = (signal("TRACES")?, signal("METRICS")?);
        if !traces && !metrics {
            return Ok(None);
        }
        let mut resource = Resource::builder();
        let named = var("OTEL_SERVICE_NAME").is_some()
            || var("OTEL_RESOURCE_ATTRIBUTES").is_some_and(|v| v.contains("service.name="));
        if !named {
            resource = resource.with_service_name("keep");
        }
        let resource = resource
            .with_attribute(KeyValue::new("service.version", env!("CARGO_PKG_VERSION")))
            .build();
        let client = ReportingClient::new()?;
        let traces = traces
            .then(|| {
                let exporter = SpanExporter::builder()
                    .with_http()
                    .with_http_client(client.clone())
                    .build()
                    .map_err(|_| anyhow!("the OTLP trace settings are not valid"))?;
                let provider = SdkTracerProvider::builder()
                    .with_resource(resource.clone())
                    .with_batch_exporter(exporter)
                    .build();
                let tracer = provider.tracer("keep");
                anyhow::Ok((provider, tracer))
            })
            .transpose()?;
        let metrics = metrics
            .then(|| {
                let exporter = MetricExporter::builder()
                    .with_http()
                    .with_http_client(client)
                    .build()
                    .map_err(|_| anyhow!("the OTLP metric settings are not valid"))?;
                let provider = SdkMeterProvider::builder()
                    .with_resource(resource)
                    .with_periodic_exporter(exporter)
                    .build();
                let instruments = instruments(&provider);
                anyhow::Ok((provider, instruments))
            })
            .transpose()?;
        Ok(Some(Self { metrics, traces }))
    }
}

fn instruments(provider: &SdkMeterProvider) -> BTreeMap<Metric, Instrument> {
    let meter = provider.meter("keep");
    DEFS.iter()
        .map(|d| {
            let unit = if d.prometheus.ends_with("_seconds") {
                "s"
            } else {
                ""
            };
            let instrument = match d.kind {
                Kind::Counter => Instrument::Counter(
                    meter
                        .f64_counter(d.otel)
                        .with_description(d.help)
                        .with_unit(unit)
                        .build(),
                ),
                Kind::UpDown => Instrument::UpDown(
                    meter
                        .f64_up_down_counter(d.otel)
                        .with_description(d.help)
                        .with_unit(unit)
                        .build(),
                ),
                Kind::Gauge => Instrument::Gauge(
                    meter
                        .f64_gauge(d.otel)
                        .with_description(d.help)
                        .with_unit(unit)
                        .build(),
                ),
                Kind::Histogram => Instrument::Histogram(
                    meter
                        .f64_histogram(d.otel)
                        .with_description(d.help)
                        .with_unit(unit)
                        .with_boundaries(BUCKETS.to_vec())
                        .build(),
                ),
            };
            (d.metric, instrument)
        })
        .collect()
}

#[derive(Clone, Debug)]
struct ReportingClient {
    inner: reqwest::blocking::Client,
    failing: Arc<AtomicBool>,
}

impl ReportingClient {
    fn new() -> anyhow::Result<Self> {
        let timeout = match var("OTEL_EXPORTER_OTLP_TIMEOUT") {
            Some(ms) => Duration::from_millis(
                ms.trim()
                    .parse()
                    .context("OTEL_EXPORTER_OTLP_TIMEOUT must be milliseconds")?,
            ),
            None => EXPORT_TIMEOUT,
        };
        let inner = std::thread::spawn(move || {
            reqwest::blocking::Client::builder()
                .timeout(timeout)
                .build()
        })
        .join()
        .map_err(|_| anyhow!("could not start the OTLP client"))??;
        Ok(Self {
            inner,
            failing: Arc::default(),
        })
    }
}

#[async_trait]
impl HttpClient for ReportingClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let out = self.inner.send_bytes(request).await;
        let problem = match &out {
            Ok(r) if r.status().is_success() => None,
            Ok(r) => Some(format!("HTTP {}", r.status().as_u16())),
            Err(_) => Some("no answer from the endpoint".to_owned()),
        };
        let was_failing = self.failing.swap(problem.is_some(), Ordering::Relaxed);
        match problem {
            Some(p) if !was_failing => eprintln!("keep: telemetry export failing: {p}"),
            None if was_failing => eprintln!("keep: telemetry export working again"),
            _ => {}
        }
        out
    }
}
