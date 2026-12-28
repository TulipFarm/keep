use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

use crate::error::{ApiError, ErrorCode};

const LABEL: &str = "ai.tulipfarm.keep";
const UNIT: &str = "keep.service";
const COMPOSE_PROJECT: &str = "keep-db";
const BUNDLED_POSTGRES: &str = "postgres://keep:keep-local-only@127.0.0.1:";
pub(crate) const DATA_VOLUME: &str = "keep-db_postgres-data";
const POLL: Duration = Duration::from_millis(200);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const STUCK_AFTER: Duration = Duration::from_secs(15);
const START_TIMEOUT: Duration = Duration::from_secs(50);
const LOCK_TIMEOUT: Duration = Duration::from_secs(120);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Call,
    Init { fresh: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Ready,
    NotReady,
    Silent,
    Refused,
    NotKeep,
}

pub(crate) enum Service {
    Launchd(PathBuf),
    Systemd,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Database {
    NoDocker,
    Running,
    Stopped,
    Missing,
}

pub struct LocalKeep {
    home: PathBuf,
    env: BTreeMap<String, String>,
    url: String,
    client: reqwest::Client,
}

fn failure(reason: &str, message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::Unavailable, message).with_reason(reason)
}

pub(crate) fn keep_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KEEP_HOME") {
        return Some(dir.into());
    }
    std::env::home_dir().map(|h| h.join(".keep"))
}

pub(crate) fn read_env(path: &Path) -> Option<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).ok()?;
    let unquote = |v: &str| {
        ['"', '\'']
            .iter()
            .find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q))
            .unwrap_or(v)
            .to_owned()
    };
    Some(
        text.lines()
            .filter_map(|l| l.trim().split_once('='))
            .filter(|(k, _)| !k.starts_with('#'))
            .map(|(k, v)| (k.trim().to_owned(), unquote(v.trim())))
            .collect(),
    )
}

pub(crate) fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|h| {
        h == "localhost"
            || h.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

async fn output(cmd: &mut Command, limit: Duration) -> Option<(bool, String)> {
    let child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = timeout(limit, child).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Some((out.status.success(), text))
}

async fn succeeds(cmd: &mut Command, args: &[&str]) -> bool {
    matches!(
        output(cmd.args(args), COMMAND_TIMEOUT).await,
        Some((true, _))
    )
}

fn docker() -> Command {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    dirs.extend(["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"].map(PathBuf::from));
    dirs.extend(std::env::home_dir().map(|h| h.join(".docker/bin")));
    let mut cmd = Command::new("docker");
    if let Ok(path) = std::env::join_paths(dirs) {
        cmd.env("PATH", path);
    }
    cmd
}

impl LocalKeep {
    pub fn installed() -> Option<Self> {
        let home = keep_home()?;
        let env = read_env(&home.join("env"))?;
        let bind: std::net::SocketAddr = env.get("KEEP_BIND")?.parse().ok()?;
        let url = format!("http://127.0.0.1:{}", bind.port());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(PROBE_TIMEOUT)
            .build()
            .ok()?;
        Some(Self {
            home,
            env,
            url,
            client,
        })
    }

    pub fn serving(url: &str) -> Option<Self> {
        let wanted = reqwest::Url::parse(url).ok()?;
        let local = Self::installed()?;
        let ours = reqwest::Url::parse(&local.url).ok()?;
        let same = wanted.scheme() == "http"
            && is_loopback(&wanted)
            && wanted.port_or_known_default() == ours.port_or_known_default();
        same.then_some(local)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.home.join(name)
    }

    pub(crate) fn setting(&self, key: &str) -> Option<&str> {
        self.env.get(key).map(String::as_str)
    }

    pub fn storage(&self) -> &str {
        self.setting("KEEP_STORAGE").unwrap_or("in-memory")
    }

    pub fn sqlite_file(&self) -> PathBuf {
        self.home
            .join(self.setting("KEEP_SQLITE_PATH").unwrap_or("keep.db"))
    }

    pub fn has_bundled_database(&self) -> bool {
        self.compose().is_some()
    }

    fn log(&self) -> String {
        self.home.join("keep.log").display().to_string()
    }

    pub async fn recover(&self, trigger: Trigger) -> Result<Vec<&'static str>, ApiError> {
        if self.probe().await == Probe::Ready {
            return Ok(Vec::new());
        }
        if self.home.join("paused").exists() {
            return Err(failure(
                "KEEP_PAUSED",
                format!(
                    "Keep was stopped on purpose. To start it again, run {}",
                    self.home.join("start.sh").display()
                ),
            ));
        }
        let _lock = self.lock().await?;
        if self.probe().await == Probe::Ready {
            return Ok(Vec::new());
        }
        let mut done = Vec::new();
        let fresh = trigger == Trigger::Init { fresh: true };
        self.check_sqlite_file(fresh)?;
        if self.start_database(fresh).await? {
            done.push("started the database");
        }
        match self.settle().await {
            Probe::Ready => return Ok(done),
            Probe::Refused => {
                self.start(false).await?;
                done.push("started Keep");
            }
            Probe::NotKeep => return Err(self.port_in_use()),
            Probe::Silent | Probe::NotReady if trigger == Trigger::Call => {
                return Err(failure(
                    "KEEP_NOT_READY",
                    format!(
                        "Keep is running but not ready. Call keep_init to restart it. Log: {}",
                        self.log()
                    ),
                ));
            }
            Probe::Silent | Probe::NotReady => {
                self.start(true).await?;
                done.push("restarted Keep");
            }
        }
        self.wait_until_ready().await?;
        Ok(done)
    }

    pub(crate) async fn probe(&self) -> Probe {
        let get = |path: &str| self.client.get(format!("{}{path}", self.url)).send();
        let health = match get("/v1/health").await {
            Err(e) if e.is_connect() => return Probe::Refused,
            Err(_) => return Probe::Silent,
            Ok(r) => r.json::<Value>().await.unwrap_or_default(),
        };
        if health["name"] != "keep" {
            return Probe::NotKeep;
        }
        match get("/v1/health/ready").await {
            Ok(r) if r.status().is_success() => Probe::Ready,
            _ => Probe::NotReady,
        }
    }

    async fn settle(&self) -> Probe {
        let end = Instant::now() + STUCK_AFTER;
        loop {
            let seen = self.probe().await;
            let waiting = matches!(seen, Probe::Silent | Probe::NotReady);
            if !waiting || Instant::now() >= end {
                return seen;
            }
            sleep(POLL).await;
        }
    }

    async fn wait_until_ready(&self) -> Result<(), ApiError> {
        let end = Instant::now() + START_TIMEOUT;
        while Instant::now() < end {
            match self.probe().await {
                Probe::Ready => return Ok(()),
                Probe::NotKeep => return Err(self.port_in_use()),
                _ => {}
            }
            if matches!(self.service(), Service::Background) && self.running_pid().await.is_none() {
                return Err(failure(
                    "START_FAILED",
                    format!("Keep stopped while starting. Log: {}", self.log()),
                ));
            }
            sleep(POLL).await;
        }
        Err(failure(
            "KEEP_STARTING",
            format!(
                "Keep is still starting. Try again shortly. Log: {}",
                self.log()
            ),
        ))
    }

    fn port_in_use(&self) -> ApiError {
        failure(
            "PORT_IN_USE",
            format!("another program is using Keep's address {}", self.url),
        )
    }

    async fn lock(&self) -> Result<File, ApiError> {
        let path = self.home.join("start.lock");
        let cannot = |e: std::io::Error| {
            failure(
                "START_FAILED",
                format!("cannot lock {}: {e}", path.display()),
            )
        };
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(cannot)?;
        let end = Instant::now() + LOCK_TIMEOUT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(cannot(e)),
                Err(TryLockError::WouldBlock) if Instant::now() < end => sleep(POLL).await,
                Err(TryLockError::WouldBlock) => {
                    return Err(failure(
                        "KEEP_STARTING",
                        "another agent is still starting Keep. Try again shortly.",
                    ));
                }
            }
        }
    }

    fn compose(&self) -> Option<Command> {
        let file = self.home.join("compose.yaml");
        let postgres = self.env.get("KEEP_POSTGRES_URL")?;
        let port = postgres
            .strip_prefix(BUNDLED_POSTGRES)?
            .strip_suffix("/keep")?;
        if !file.exists() {
            return None;
        }
        let profile = if self.uses_qdrant() {
            "postgres-qdrant"
        } else {
            "postgres-vector"
        };
        let mut cmd = docker();
        cmd.args(["compose", "-p", COMPOSE_PROJECT, "-f"])
            .arg(file)
            .args(["--profile", profile]);
        cmd.env("KEEP_PG_PORT", port);
        let qdrant = self.env.get("KEEP_QDRANT_URL");
        if let Some(port) = qdrant.and_then(|u| u.strip_prefix("http://127.0.0.1:")) {
            cmd.env("KEEP_QDRANT_PORT", port);
        }
        Some(cmd)
    }

    fn uses_qdrant(&self) -> bool {
        self.storage() == "postgres-qdrant"
    }

    fn check_sqlite_file(&self, fresh: bool) -> Result<(), ApiError> {
        let file = self.sqlite_file();
        if self.storage() != "sqlite" || !keep_sqlite::is_missing(&file) {
            return Ok(());
        }
        if fresh {
            return keep_sqlite::allow_empty(&file)
                .map_err(|e| failure("START_FAILED", format!("{}: {e}", file.display())));
        }
        Err(failure(
            "DATABASE_MISSING",
            format!(
                "Keep's saved data is missing: {} does not exist. Nothing was started. Put the \
                 file back from a copy, or ask the user to run `keep init --fresh` to start with \
                 an empty Keep.",
                file.display()
            ),
        ))
    }

    pub(crate) async fn database(&self) -> Option<Database> {
        let mut ps = self.compose()?;
        if !succeeds(&mut docker(), &["info"]).await {
            return Some(Database::NoDocker);
        }
        ps.args(["ps", "--status", "running", "--services"]);
        let names = output(&mut ps, COMMAND_TIMEOUT)
            .await
            .map_or(String::new(), |(_, names)| names);
        let running = |name: &str| names.lines().any(|l| l.trim() == name);
        if running("postgres") && (!self.uses_qdrant() || running("qdrant")) {
            return Some(Database::Running);
        }
        if succeeds(&mut docker(), &["volume", "inspect", DATA_VOLUME]).await {
            return Some(Database::Stopped);
        }
        Some(Database::Missing)
    }

    async fn start_database(&self, fresh: bool) -> Result<bool, ApiError> {
        let Some(mut up) = self.compose() else {
            return Ok(false);
        };
        match self.database().await {
            None | Some(Database::Running) => return Ok(false),
            Some(Database::NoDocker) => {
                return Err(failure(
                    "DOCKER_NOT_RUNNING",
                    "Keep's database runs in Docker, and Docker is not running. Start Docker, then try again.",
                ));
            }
            Some(Database::Missing) if !fresh => {
                return Err(failure(
                    "DATABASE_MISSING",
                    format!(
                        "Keep's saved data is missing: the Docker volume {DATA_VOLUME} does not exist. \
                         Nothing was started. Restore the volume from a backup, or ask the user to run \
                         `keep init --fresh` to start with an empty Keep."
                    ),
                ));
            }
            Some(Database::Missing | Database::Stopped) => {}
        }
        up.args(["up", "-d", "--wait"]);
        match output(&mut up, DATABASE_TIMEOUT).await {
            Some((true, _)) => Ok(true),
            _ => Err(failure(
                "DATABASE_START_FAILED",
                format!(
                    "Keep's database did not start. See `docker compose -p {COMPOSE_PROJECT} logs`."
                ),
            )),
        }
    }

    pub(crate) fn service(&self) -> Service {
        let Some(home) = std::env::home_dir() else {
            return Service::Background;
        };
        let plist = home.join(format!("Library/LaunchAgents/{LABEL}.plist"));
        if cfg!(target_os = "macos") && plist.exists() {
            return Service::Launchd(plist);
        }
        let unit = home.join(".config/systemd/user").join(UNIT);
        if cfg!(target_os = "linux") && unit.exists() {
            return Service::Systemd;
        }
        Service::Background
    }

    async fn start(&self, restart: bool) -> Result<(), ApiError> {
        let check = |ok: bool, what: &str| {
            ok.then_some(()).ok_or_else(|| {
                failure(
                    "START_FAILED",
                    format!("{what} did not start Keep. Log: {}", self.log()),
                )
            })
        };
        match self.service() {
            Service::Launchd(plist) => {
                let uid = output(Command::new("id").arg("-u"), COMMAND_TIMEOUT)
                    .await
                    .map_or(String::new(), |(_, uid)| uid);
                let domain = format!("gui/{}", uid.trim());
                let target = format!("{domain}/{LABEL}");
                succeeds(
                    &mut Command::new("launchctl"),
                    &["bootstrap", &domain, &plist.display().to_string()],
                )
                .await;
                let args: &[&str] = if restart {
                    &["kickstart", "-k", &target]
                } else {
                    &["kickstart", &target]
                };
                check(
                    succeeds(&mut Command::new("launchctl"), args).await,
                    "launchd",
                )
            }
            Service::Systemd => {
                let verb = if restart { "restart" } else { "start" };
                check(
                    succeeds(&mut Command::new("systemctl"), &["--user", verb, UNIT]).await,
                    "systemd",
                )
            }
            Service::Background => {
                if restart {
                    self.stop_background().await?;
                }
                self.spawn()
                    .map_err(|e| failure("START_FAILED", format!("cannot start Keep: {e}")))
            }
        }
    }

    pub(crate) async fn running_pid(&self) -> Option<String> {
        let pid = std::fs::read_to_string(self.home.join("keep.pid")).ok()?;
        let pid = pid.trim().parse::<u32>().ok()?.to_string();
        let mut ps = Command::new("ps");
        ps.args(["-p", &pid, "-o", "stat=,command="]);
        let (_, line) = output(&mut ps, COMMAND_TIMEOUT).await?;
        let line = line.trim();
        let ours = !line.starts_with('Z') && line.ends_with("keep serve");
        ours.then_some(pid)
    }

    async fn stop_background(&self) -> Result<(), ApiError> {
        let Some(pid) = self.running_pid().await else {
            return Err(self.port_in_use());
        };
        succeeds(&mut Command::new("kill"), &["-9", &pid]).await;
        let end = Instant::now() + PROBE_TIMEOUT;
        while self.running_pid().await.is_some() && Instant::now() < end {
            sleep(POLL).await;
        }
        Ok(())
    }

    fn spawn(&self) -> std::io::Result<()> {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("keep.log"))?;
        let program = std::env::current_exe()
            .ok()
            .filter(|p| p.exists())
            .unwrap_or_else(|| "keep".into());
        let mut cmd = std::process::Command::new(program);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("KEEP_") {
                cmd.env_remove(key);
            }
        }
        cmd.arg("serve")
            .envs(&self.env)
            .env("KEEP_HOME", &self.home)
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn()?;
        std::fs::write(self.home.join("keep.pid"), format!("{}\n", child.id()))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}
