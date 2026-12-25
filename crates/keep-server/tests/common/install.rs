use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use super::Session;

const BUNDLED: &str = "postgres://keep:keep-local-only@127.0.0.1:1/keep";
pub const TOKEN: &str = "recovery-test-token";

const DOCKER: &str = r#"#!/bin/sh
D="$(dirname "$0")"
echo "$*" >> "$D/calls"
case "$*" in
  info*) [ ! -f "$D/no-docker" ] ;;
  "volume inspect"*) [ -f "$D/volume" ] ;;
  *" up "*) touch "$D/volume" "$D/running" ;;
  *" ps "*) [ -f "$D/running" ] && echo postgres; exit 0 ;;
esac
"#;

pub struct Install {
    pub dir: tempfile::TempDir,
    pub port: u16,
}

impl Install {
    pub fn new() -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        let it = Self { dir, port };
        it.write(
            "env",
            &format!(
                "KEEP_API_TOKEN={TOKEN}\nKEEP_STORAGE=in-memory\nKEEP_USER=alex\n\
                 KEEP_BIND=127.0.0.1:{port}\nKEEP_SERVER_URL=http://127.0.0.1:{port}\n\
                 KEEP_EMBEDDER=hash\nKEEP_DATA_DIR={}\n",
                it.path("data").display()
            ),
        );
        it
    }

    pub fn with_docker(files: &[&str]) -> Self {
        let it = Self::new();
        it.write(
            "env",
            &format!("{}KEEP_POSTGRES_URL={BUNDLED}\n", it.read("env")),
        );
        it.write("compose.yaml", "name: keep-db\n");
        it.write("bin/docker", DOCKER);
        let docker = it.path("bin/docker");
        std::fs::set_permissions(docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        for f in files {
            it.write(&format!("bin/{f}"), "");
        }
        it
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    pub fn envs(&self) -> Vec<(String, String)> {
        let home = self.dir.path().display().to_string();
        let path = std::env::var("PATH").unwrap();
        vec![
            ("HOME".into(), home.clone()),
            ("KEEP_HOME".into(), home.clone()),
            ("KEEP_API_TOKEN".into(), TOKEN.into()),
            ("PATH".into(), format!("{home}/bin:{path}")),
        ]
    }

    pub fn agent_at(&self, url: &str) -> Session {
        let envs = self.envs();
        let envs: Vec<_> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut s = Session::spawn(&["--user", "alex", "mcp", "--server", url], &envs);
        s.initialize();
        s
    }

    pub fn agent(&self) -> Session {
        self.agent_at(&format!("http://127.0.0.1:{}", self.port))
    }

    pub fn init(&self, args: &[&str]) -> Output {
        self.keep(&[&["init"], args].concat())
    }

    pub fn keep(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keep"));
        for (k, _) in std::env::vars() {
            if k.starts_with("KEEP_") {
                cmd.env_remove(k);
            }
        }
        cmd.args(args).envs(self.envs()).output().unwrap()
    }

    pub fn pid(&self) -> Option<String> {
        let pid = self.read("keep.pid").trim().to_owned();
        (!pid.is_empty()).then_some(pid)
    }

    pub fn starts(&self) -> usize {
        self.read("keep.log").matches("listening on").count()
    }

    pub fn answers(&self) -> bool {
        std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok()
    }

    pub fn kill(&self) {
        let Some(pid) = self.pid() else { return };
        let _ = Command::new("kill").args(["-9", &pid]).status();
        let end = Instant::now() + Duration::from_secs(10);
        while self.answers() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        self.kill();
    }
}
