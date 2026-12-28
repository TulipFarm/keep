use std::sync::Arc;

use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches};
use keep_server::auth::{self, Auth};
use keep_server::backup::Source;
use keep_server::config::{Cli, Command, StorageProfile, TokenCommand, api_token, check_bind};
use keep_server::http::ServeConfig;
use keep_server::mcp::KeepMcp;
use keep_server::recovery::{LocalKeep, Trigger};
use keep_server::service::WORKER_INTERVAL;
use keep_server::telemetry::Telemetry;
use keep_server::{HttpBackend, KeepService, ScopeDefaults, doctor, http, tls};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches)?;
    let explicit = |id: &str| {
        matches!(
            matches.value_source(id),
            Some(ValueSource::CommandLine | ValueSource::EnvVariable)
        )
    };
    match cli.command {
        Command::Mcp(args) if args.server.is_some() => {
            let url = args.server.as_deref().unwrap_or_default();
            let defaults = ScopeDefaults {
                user: explicit("user").then(|| cli.service.user.clone()),
                project: explicit("project")
                    .then(|| cli.service.project.clone())
                    .flatten(),
            };
            let backend = HttpBackend::new(url, api_token(), args.server_ca.as_deref(), defaults)?;
            match backend.health().await {
                Ok(h) => eprintln!(
                    "keep: forwarding to {} (storage={}, version={})",
                    backend.base(),
                    h["storage"].as_str().unwrap_or("?"),
                    h["version"].as_str().unwrap_or("?"),
                ),
                Err(e) => eprintln!(
                    "keep: forwarding to {}, which is not answering yet ({})",
                    backend.base(),
                    e.code.as_str()
                ),
            }
            KeepMcp::new(Arc::new(backend)).serve_stdio().await
        }
        Command::Init(args) => {
            let local = LocalKeep::installed()
                .ok_or_else(|| anyhow::anyhow!("no local Keep install found in ~/.keep"))?;
            let done = local.recover(Trigger::Init { fresh: args.fresh }).await?;
            for action in done {
                println!("{action}");
            }
            println!("Keep is ready at {}", local.url());
            Ok(())
        }
        Command::Doctor => {
            let report = doctor::examine().await;
            print!("{report}");
            if !report.healthy() {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Backup(args) => {
            let source = if explicit("storage") {
                Source::given(&cli.service)?
            } else if explicit("sqlite_path") {
                Source::Sqlite(cli.service.sqlite_file()?)
            } else {
                Source::installed()?
            };
            println!("{}", source.save(&args.file)?);
            Ok(())
        }
        Command::Mcp(_) => {
            let telemetry = Telemetry::from_env(false, cli.service.storage.as_str())?;
            let service = Arc::new(KeepService::open_with(&cli.service, telemetry).await?);
            announce(&cli.service.storage, &service);
            service.spawn_worker(WORKER_INTERVAL);
            service.spawn_job_metrics(WORKER_INTERVAL);
            if cli.service.storage == StorageProfile::InMemory {
                eprintln!(
                    "keep: note: in-memory storage lives in this process only. Memory is \
                     not shared with other agents and is lost on exit. To keep it, use \
                     `--storage sqlite`. To share it, run one `keep serve` with that storage \
                     and connect each agent with `keep mcp --server URL`."
                );
            }
            let telemetry = service.telemetry().cloned();
            let served = KeepMcp::new(service).serve_stdio().await;
            if let Some(t) = telemetry {
                t.shutdown().await;
            }
            served
        }
        Command::Serve(args) => {
            let admin = api_token();
            let auth = match &args.tokens_file {
                Some(path) => Auth::load(admin.as_deref(), path)?,
                None => Auth::from(admin),
            };
            let tls = match (&args.tls_cert, &args.tls_key) {
                (Some(cert), Some(key)) => Some(tls::server_config(cert, key)?),
                _ => None,
            };
            check_bind(
                &args.bind,
                !auth.is_open(),
                tls.is_some(),
                args.insecure_http,
            )
            .map_err(anyhow::Error::msg)?;
            if args.dev {
                keep_server::config::check_dev(&args.bind, auth.is_open())
                    .map_err(anyhow::Error::msg)?;
            }
            if auth.token_count() > 0 {
                eprintln!("keep: {} scoped tokens loaded", auth.token_count());
            }
            let telemetry =
                Telemetry::from_env(args.metrics_bind.is_some(), cli.service.storage.as_str())?;
            let service = Arc::new(KeepService::open_with(&cli.service, telemetry).await?);
            announce(&cli.service.storage, &service);
            service.spawn_worker(WORKER_INTERVAL);
            service.spawn_job_metrics(WORKER_INTERVAL);
            let config = ServeConfig {
                bind: args.bind,
                auth,
                max_body_bytes: args.max_body_bytes,
                tls,
                insecure_http: args.insecure_http,
                dev: args.dev,
                metrics_bind: args.metrics_bind,
            };
            http::serve(service, config).await
        }
        Command::Token(TokenCommand::Hash) => {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let token = line.trim_end_matches(['\r', '\n']);
            anyhow::ensure!(!token.is_empty(), "no token on stdin");
            println!("{}", auth::hash_hex(token));
            Ok(())
        }
        Command::Healthcheck(args) => {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()?;
            let status = client.get(&args.url).send().await?.status();
            anyhow::ensure!(status.is_success(), "not ready: HTTP {status}");
            Ok(())
        }
        Command::FetchModel(args) => {
            let cache = match args.dir {
                Some(dir) => dir,
                None => cli.service.model_cache()?,
            };
            let dir = keep_server::embedder::fetch_local(&cache).await?;
            eprintln!("keep: the local embedding model is in {}", dir.display());
            Ok(())
        }
        Command::Token(TokenCommand::New) => {
            let token = auth::new_token();
            println!("{token}\n{}", auth::hash_hex(&token));
            Ok(())
        }
    }
}

fn announce(storage: &StorageProfile, service: &KeepService) {
    eprintln!(
        "keep: storage={} default scope={}",
        storage.as_str(),
        service.defaults().label()
    );
}
