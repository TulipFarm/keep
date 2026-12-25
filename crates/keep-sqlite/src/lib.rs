mod db;
mod file;
mod value;
mod vector;

pub use db::{Db, OpenTx, Query, Tx};
pub use file::{BACKEND, Migration, allow_empty, backup, is_missing};
pub use rusqlite;
pub use value::{Floats, Json, Micros, list};
pub use vector::SqliteVectorIndex;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "{0} is already in use by another Keep server. One server owns the file: connect to that \
         one with `keep mcp --server <its address>`, or set another file"
    )]
    InUse(String),
    #[error(
        "{0} is missing, but Keep has used it before. Put the file back from a copy, or run \
         `keep init --fresh` to start with an empty Keep. If this file is not part of the local \
         install, delete {0}.lock to start empty"
    )]
    Missing(String),
    #[error("{0} is not a Keep database. It was left as it is; set another file")]
    NotKeep(String),
    #[error(
        "{path} was last used by a newer version of Keep (it has {migration}). Update this Keep \
         to open it"
    )]
    Newer { path: String, migration: String },
    #[error("{path}: {why}")]
    File { path: String, why: String },
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
