use std::path::{Path, PathBuf};

use anyhow::Context as _;

use crate::config::{ServiceArgs, StorageProfile};
use crate::recovery::{LocalKeep, keep_home};

const BUNDLED_DUMP: &str = "docker compose -p keep-db exec -T postgres \
                            pg_dump -U keep -d keep --format=custom > keep.dump";
const DUMP: &str = "pg_dump --format=custom --file=keep.dump \"$KEEP_POSTGRES_URL\"";

pub enum Source {
    Sqlite(PathBuf),
    Postgres { bundled: bool },
    InMemory,
}

impl Source {
    pub fn given(args: &ServiceArgs) -> anyhow::Result<Self> {
        Ok(match args.storage {
            StorageProfile::Sqlite => Self::Sqlite(args.sqlite_file()?),
            StorageProfile::InMemory => Self::InMemory,
            StorageProfile::PostgresVector | StorageProfile::PostgresQdrant => {
                Self::Postgres { bundled: false }
            }
        })
    }

    pub fn installed() -> anyhow::Result<Self> {
        let Some(local) = LocalKeep::installed() else {
            let home = keep_home().context("cannot find a home directory: set --sqlite-path")?;
            return Ok(Self::Sqlite(home.join("keep.db")));
        };
        Ok(match local.storage() {
            "sqlite" => Self::Sqlite(local.sqlite_file()),
            "in-memory" => Self::InMemory,
            _ => Self::Postgres {
                bundled: local.has_bundled_database(),
            },
        })
    }

    pub fn save(&self, to: &Path) -> anyhow::Result<String> {
        match self {
            Self::Sqlite(from) => {
                let bytes = keep_sqlite::backup(from, to)?;
                Ok(format!(
                    "Copied {} to {} ({:.1} MB)",
                    from.display(),
                    to.display(),
                    bytes as f64 / 1_000_000.0
                ))
            }
            Self::Postgres { bundled } => anyhow::bail!(
                "this Keep stores its data in Postgres, which has its own backup tool. Run:\n  {}",
                if *bundled { BUNDLED_DUMP } else { DUMP }
            ),
            Self::InMemory => anyhow::bail!(
                "this Keep holds its data in memory only, so there is no file to copy. To keep \
                 data, use `--storage sqlite`"
            ),
        }
    }
}
