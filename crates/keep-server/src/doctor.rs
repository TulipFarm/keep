use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::timeout;

use crate::backend::{Backend, HttpBackend, ScopeDefaults};
use crate::error::{ApiError, ErrorCode};
use crate::recovery::{
    DATA_VOLUME, Database, LocalKeep, Probe, Service, is_loopback, keep_home, read_env,
};

const INSTALL: &str = "curl -fsSL https://keep.tulipfarm.ai/install.sh | sh";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

struct Check {
    level: Level,
    name: &'static str,
    found: String,
    fix: Option<String>,
}

#[derive(Default)]
pub struct Report(Vec<Check>);

impl Report {
    fn ok(&mut self, name: &'static str, found: impl Into<String>) {
        self.add(Level::Ok, name, found, None);
    }

    fn warn(&mut self, name: &'static str, found: impl Into<String>, fix: impl Into<String>) {
        self.add(Level::Warn, name, found, Some(fix.into()));
    }

    fn fail(&mut self, name: &'static str, found: impl Into<String>, fix: impl Into<String>) {
        self.add(Level::Fail, name, found, Some(fix.into()));
    }

    fn add(
        &mut self,
        level: Level,
        name: &'static str,
        found: impl Into<String>,
        fix: Option<String>,
    ) {
        self.0.push(Check {
            level,
            name,
            found: found.into(),
            fix,
        });
    }

    pub fn healthy(&self) -> bool {
        self.0.iter().all(|c| c.level != Level::Fail)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in &self.0 {
            let level = match c.level {
                Level::Ok => "ok",
                Level::Warn => "warn",
                Level::Fail => "FAIL",
            };
            writeln!(f, "{level:<4}  {}: {}", c.name, c.found)?;
            if let Some(fix) = &c.fix {
                writeln!(f, "      Fix: {fix}")?;
            }
        }
        Ok(())
    }
}

struct Server {
    url: String,
    token: Option<String>,
    ca: Option<PathBuf>,
    env: PathBuf,
    ready: bool,
}

impl Server {
    fn backend(&self, token: Option<&str>) -> anyhow::Result<HttpBackend> {
        let token = token.map(str::to_owned);
        let defaults = ScopeDefaults::default();
        HttpBackend::new(&self.url, token, self.ca.as_deref(), defaults)
            .map(HttpBackend::without_recovery)
    }

    async fn search(&self, token: Option<&str>) -> Result<Value, ApiError> {
        let failed = |why: String| ApiError::new(ErrorCode::Unavailable, why);
        let backend = self.backend(token).map_err(|e| failed(e.to_string()))?;
        let args = json!({ "query": "keep doctor", "limit": 1 });
        timeout(ANSWER_TIMEOUT, backend.call("knowledge_search", args))
            .await
            .unwrap_or_else(|_| Err(failed("no answer in 20 seconds".into())))
    }

    async fn refuses(&self, token: Option<&str>) -> bool {
        let answer = self.search(token).await;
        answer.is_err_and(|e| e.code == ErrorCode::Unauthorized)
    }

    fn is_at(&self, url: &reqwest::Url) -> bool {
        reqwest::Url::parse(&self.url).is_ok_and(|ours| {
            let same_host = ours.host_str() == url.host_str();
            ours.scheme() == url.scheme()
                && ours.port_or_known_default() == url.port_or_known_default()
                && (same_host || (is_loopback(&ours) && is_loopback(url)))
        })
    }
}

pub async fn examine() -> Report {
    let mut report = Report::default();
    let home = keep_home().unwrap_or_default();
    let path = home.join("env");
    let Some(env) = read_env(&path) else {
        report.fail(
            "install",
            format!("there is no Keep in {}", home.display()),
            INSTALL,
        );
        return report;
    };
    let setting = |key: &str| env.get(key).filter(|v| !v.is_empty()).cloned();
    let mut server = Server {
        url: setting("KEEP_SERVER_URL").unwrap_or_default(),
        token: setting("KEEP_API_TOKEN"),
        ca: setting("KEEP_SERVER_CA").map(PathBuf::from),
        env: path.clone(),
        ready: false,
    };
    let local = LocalKeep::installed();
    if let Some(local) = &local {
        report.ok("install", home.display().to_string());
        server.url = local.url().to_owned();
        let stored = check_storage(local, &mut report).await;
        server.ready = check_server(local, stored, &mut report).await;
    } else if server.url.is_empty() {
        report.fail(
            "install",
            format!(
                "{} has no usable KEEP_BIND or KEEP_SERVER_URL",
                path.display()
            ),
            format!("run the installer again: {INSTALL}"),
        );
        return report;
    } else {
        report.ok("install", format!("{} uses another server", home.display()));
        server.ready = check_remote(&server, &mut report).await;
    }
    if server.ready {
        check_answers(&server, local.as_ref(), &mut report).await;
    }
    if let Some(local) = &local {
        check_service(local, &mut report);
    }
    check_agents(&server, &mut report).await;
    report
}

async fn check_storage(local: &LocalKeep, report: &mut Report) -> bool {
    const NAME: &str = "storage";
    match local.database().await {
        Some(Database::Running) => {
            report.ok(NAME, "the Docker database is running");
            return true;
        }
        Some(Database::NoDocker) => {
            report.fail(
                NAME,
                "Keep's database runs in Docker, and Docker is not running",
                "Start Docker, then run `keep init`",
            );
            return false;
        }
        Some(Database::Stopped) => {
            report.fail(NAME, "the Docker database is stopped", "run `keep init`");
            return false;
        }
        Some(Database::Missing) => {
            report.fail(
                NAME,
                format!("the saved data is missing: no Docker volume {DATA_VOLUME}"),
                "restore the volume from a backup, or run `keep init --fresh` to start empty",
            );
            return false;
        }
        None => {}
    }
    match local.storage() {
        "sqlite" => {
            let file = local.sqlite_file();
            if keep_sqlite::is_missing(&file) {
                report.fail(
                    NAME,
                    format!(
                        "the saved data is missing: {} does not exist",
                        file.display()
                    ),
                    "put the file back from a backup, or run `keep init --fresh` to start empty",
                );
                return false;
            }
            report.ok(NAME, file.display().to_string());
        }
        "in-memory" => report.warn(
            NAME,
            "in memory only, so everything is lost when Keep stops",
            format!(
                "set KEEP_STORAGE=sqlite in {}, then run {}, then {}",
                local.file("env").display(),
                local.file("stop.sh").display(),
                local.file("start.sh").display()
            ),
        ),
        other => report.ok(
            NAME,
            format!("{other}, at the address in KEEP_POSTGRES_URL"),
        ),
    }
    true
}

async fn check_server(local: &LocalKeep, stored: bool, report: &mut Report) -> bool {
    const NAME: &str = "server";
    let url = local.url();
    let init = |then: &str| {
        let first = if stored {
            ""
        } else {
            "fix the storage above first, then "
        };
        format!("{first}run `keep init`{then}")
    };
    let mut seen = local.probe().await;
    let unowned = matches!(local.service(), Service::Background);
    if seen == Probe::Silent && unowned && local.running_pid().await.is_none() {
        seen = Probe::NotKeep;
    }
    match seen {
        Probe::Ready => {
            report.ok(NAME, format!("ready at {url}"));
            return true;
        }
        Probe::Refused if local.file("paused").exists() => report.fail(
            NAME,
            "it was stopped on purpose",
            format!("run {}", local.file("start.sh").display()),
        ),
        Probe::Refused => report.fail(NAME, format!("not running at {url}"), init("")),
        Probe::Silent | Probe::NotReady => report.fail(
            NAME,
            format!("running at {url}, but not ready"),
            init(&format!(
                " to restart it. Its log is {}",
                local.file("keep.log").display()
            )),
        ),
        Probe::NotKeep => report.fail(
            NAME,
            format!("another program is using {url}"),
            format!("stop that program, or install on another port: {INSTALL} -s -- --port 7400"),
        ),
    }
    false
}

async fn check_remote(server: &Server, report: &mut Report) -> bool {
    let answer = match server.backend(server.token.as_deref()) {
        Ok(backend) => backend.health().await.map_err(|e| e.message),
        Err(e) => Err(e.to_string()),
    };
    match answer {
        Ok(_) => {
            report.ok("server", format!("ready at {}", server.url));
            true
        }
        Err(why) => {
            report.fail(
                "server",
                format!("{} does not answer: {why}", server.url),
                format!(
                    "start that server, or correct KEEP_SERVER_URL in {}",
                    server.env.display()
                ),
            );
            false
        }
    }
}

async fn check_answers(server: &Server, local: Option<&LocalKeep>, report: &mut Report) {
    let restart = |local: &LocalKeep| {
        format!(
            "run {}, then {}",
            local.file("stop.sh").display(),
            local.file("start.sh").display()
        )
    };
    if let (Some(local), Ok(backend)) = (local, server.backend(None)) {
        let health = backend.health().await.unwrap_or_default();
        match health["version"].as_str().unwrap_or("unknown") {
            VERSION => report.ok("version", VERSION),
            running => report.fail(
                "version",
                format!("the running server is {running}, but this program is {VERSION}"),
                format!(
                    "{}. If they still differ, run the installer again: {INSTALL}",
                    restart(local)
                ),
            ),
        }
    }
    let env = server.env.display();
    let found = match server.search(server.token.as_deref()).await {
        Err(e) if e.code == ErrorCode::Unauthorized => {
            let fix = match local {
                Some(local) => format!("{}, so that Keep reads the token again", restart(local)),
                None => "ask whoever runs the server for a new token".into(),
            };
            let found = format!("the server refuses KEEP_API_TOKEN from {env}");
            return report.fail("token", found, fix);
        }
        found => found,
    };
    report.ok("token", "accepted");
    let fix = match local {
        Some(local) => format!(
            "read {}, and check KEEP_EMBEDDER and KEEP_EMBED_ENDPOINT in {env}",
            local.file("keep.log").display()
        ),
        None => "ask whoever runs the server to read its log".into(),
    };
    match found {
        Err(e) if e.code == ErrorCode::PermissionDenied => {
            report.ok("search", "not checked: this token may not search");
        }
        Err(e) => report.fail("search", format!("it failed: {}", e.message), fix),
        Ok(found) => {
            let degraded = found["degraded"].as_array();
            let has = |reason: &str| degraded.is_some_and(|d| d.iter().any(|r| r == reason));
            if has("vector_unavailable") {
                let found = "by words only, because the embedding model or its index failed";
                report.fail("search", found, fix);
            } else if has("vector_disabled") {
                report.warn(
                    "search",
                    "by words only, because no embedding model is set",
                    fix,
                );
            } else if found["hits"].as_array().is_none_or(Vec::is_empty) {
                let found = "it answers. Search by meaning is not checked, because nothing is \
                             saved for this user";
                report.ok("search", found);
            } else {
                report.ok("search", "by words and by meaning");
            }
        }
    }
}

fn check_service(local: &LocalKeep, report: &mut Report) {
    match local.service() {
        Service::Launchd(_) => report.ok("service", "launchd starts Keep when you log in"),
        Service::Systemd => report.ok("service", "systemd starts Keep when you log in"),
        Service::Background => report.warn(
            "service",
            "Keep does not start when you log in, only when an agent first needs it",
            format!("run the installer again without --no-service: {INSTALL}"),
        ),
    }
}

struct Agent {
    name: &'static str,
    id: &'static str,
    file: PathBuf,
}

struct Connection {
    command: String,
    server: Option<String>,
    token: Option<String>,
}

fn connection(config: &Value) -> Option<Connection> {
    let entry = [
        "/mcpServers/keep",
        "/mcp_servers/keep",
        "/mcp/keep",
        "/mcp/servers/keep",
    ]
    .iter()
    .find_map(|at| config.pointer(at))?;
    let words = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(|w| Some(w.as_str()?.into())).collect(),
            _ => Vec::new(),
        }
    };
    let mut line = words(&entry["command"]);
    line.extend(words(&entry["args"]));
    let env: BTreeMap<String, String> = ["env", "environment"]
        .iter()
        .filter_map(|key| entry[key].as_object())
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    let flag = line.iter().enumerate().find_map(|(i, word)| {
        if word == "--server" {
            return line.get(i + 1).cloned();
        }
        word.strip_prefix("--server=").map(str::to_owned)
    });
    Some(Connection {
        command: line.first().cloned().unwrap_or_default(),
        server: flag.or_else(|| env.get("KEEP_SERVER_URL").cloned()),
        token: env.get("KEEP_API_TOKEN").cloned(),
    })
}

fn read_config(file: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(file).ok()?;
    if file.extension().is_some_and(|e| e == "toml") {
        return toml::from_str(&text).ok();
    }
    if text.trim().is_empty() {
        return Some(json!({}));
    }
    serde_json::from_str(&text).ok()
}

fn exists(command: &str) -> bool {
    if command.contains('/') {
        return Path::new(command).is_file();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    !command.is_empty() && std::env::split_paths(&path).any(|dir| dir.join(command).is_file())
}

async fn check_agents(server: &Server, report: &mut Report) {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let agents = [
        ("Claude Code", "claude", ".claude.json"),
        ("Codex", "codex", ".codex/config.toml"),
        ("Copilot CLI", "copilot", ".copilot/mcp-config.json"),
        ("OpenCode", "opencode", ".config/opencode/opencode.json"),
    ];
    for (name, id, file) in agents {
        let mut file = home.join(file);
        if id == "opencode" && !file.exists() {
            file.set_extension("jsonc");
        }
        if file.exists() {
            check_agent(&Agent { name, id, file }, server, report).await;
        }
    }
}

async fn check_agent(agent: &Agent, server: &Server, report: &mut Report) {
    let (name, file) = (agent.name, agent.file.display());
    let Some(config) = read_config(&agent.file) else {
        if agent.file.extension().is_some_and(|e| e == "jsonc") {
            let found = format!("not checked: {file} has comments, which this check cannot read");
            return report.ok(name, found);
        }
        let fix = format!("correct the mistake in {file}");
        return report.fail(name, "its settings cannot be read", fix);
    };
    let Some(keep) = connection(&config) else {
        return report.warn(
            name,
            "not connected to Keep",
            format!(
                "run the installer again: {INSTALL} -s -- --agents {}",
                agent.id
            ),
        );
    };
    if !exists(&keep.command) {
        let program = std::env::current_exe().unwrap_or_else(|_| "keep".into());
        return report.fail(
            name,
            format!("it runs {}, which does not exist", keep.command),
            format!("change the command to {} in {file}", program.display()),
        );
    }
    let Some(url) = keep.server else {
        return report.warn(
            name,
            "it opens its own storage, so it shares nothing with the server",
            format!("add `--server {}` after `mcp` in {file}", server.url),
        );
    };
    let Ok(parsed) = reqwest::Url::parse(&url) else {
        let fix = format!("change --server to {} in {file}", server.url);
        return report.fail(name, "its --server is not an address", fix);
    };
    let shown = parsed.origin().ascii_serialization();
    if !server.is_at(&parsed) {
        if is_loopback(&parsed) {
            return report.fail(
                name,
                format!("it connects to {shown}, but Keep is at {}", server.url),
                format!("change --server to {} in {file}", server.url),
            );
        }
        return report.ok(name, format!("connected to another server, {shown}"));
    }
    let written_elsewhere = keep.token.as_ref().is_some_and(|t| t.contains('{'));
    if keep.token == server.token || written_elsewhere {
        return report.ok(name, "connected");
    }
    if !server.ready {
        return report.ok(name, "connected. Its token is checked when Keep is running");
    }
    if server.refuses(keep.token.as_deref()).await {
        return report.fail(
            name,
            "the server refuses its token",
            format!(
                "copy KEEP_API_TOKEN from {} to {file}",
                server.env.display()
            ),
        );
    }
    report.ok(name, "connected with its own token");
}
