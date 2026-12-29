use std::collections::{HashMap, VecDeque};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::{Client, Statement};

use crate::connect::{ConnectError, cancel, connect};

pub const DEFAULT_MAX_CONNECTIONS: usize = 16;
pub const JOURNAL_MAX_CONNECTIONS: usize = 2;
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolEntry {
    client: Client,
    statements: HashMap<String, Statement>,
}

struct Inner {
    url: String,
    schema: Option<String>,
    idle: Mutex<VecDeque<PoolEntry>>,
    permits: Arc<Semaphore>,
}

#[derive(Clone)]
pub struct PgPool {
    inner: Arc<Inner>,
}

pub struct PooledClient {
    entry: Option<PoolEntry>,
    inner: Arc<Inner>,
    permit: Option<OwnedSemaphorePermit>,
    cancel_if_dropped: bool,
}

impl PooledClient {
    pub fn discard(mut self) {
        self.entry = None;
    }

    pub fn cancel_if_dropped(&mut self) {
        self.cancel_if_dropped = true;
    }

    pub fn finished(&mut self) {
        self.cancel_if_dropped = false;
    }

    fn cancel(&mut self, entry: PoolEntry) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = self.inner.clone();
        let permit = self.permit.take();
        handle.spawn(async move {
            let stop = cancel(&inner.url, entry.client.cancel_token());
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, stop).await;
            drop(entry);
            drop(permit);
        });
    }

    pub async fn prepare_cached(&mut self, sql: &str) -> Result<Statement, tokio_postgres::Error> {
        let entry = self.entry.as_mut().expect("pooled client is live");
        if let Some(stmt) = entry.statements.get(sql) {
            return Ok(stmt.clone());
        }
        let stmt = entry.client.prepare(sql).await?;
        entry.statements.insert(sql.to_owned(), stmt.clone());
        Ok(stmt)
    }
}

impl Deref for PooledClient {
    type Target = Client;

    fn deref(&self) -> &Self::Target {
        &self.entry.as_ref().expect("pooled client is live").client
    }
}

impl DerefMut for PooledClient {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entry.as_mut().expect("pooled client is live").client
    }
}

impl Drop for PooledClient {
    fn drop(&mut self) {
        let Some(entry) = self.entry.take().filter(|e| !e.client.is_closed()) else {
            return;
        };
        if self.cancel_if_dropped {
            self.cancel(entry);
        } else if let Ok(mut idle) = self.inner.idle.lock() {
            idle.push_back(entry);
        }
    }
}

pub fn max_connections_from_env() -> usize {
    std::env::var("KEEP_POSTGRES_MAX_CONNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_CONNECTIONS)
}

pub fn component_pool_size() -> usize {
    (max_connections_from_env().saturating_sub(JOURNAL_MAX_CONNECTIONS) / 3).max(2)
}

impl PgPool {
    pub fn new(url: impl Into<String>, max_connections: usize) -> Self {
        Self::new_in_schema(url, None, max_connections)
    }

    pub fn new_in_schema(
        url: impl Into<String>,
        schema: Option<String>,
        max_connections: usize,
    ) -> Self {
        let cap = max_connections.max(1);
        Self {
            inner: Arc::new(Inner {
                url: url.into(),
                schema,
                idle: Mutex::new(VecDeque::with_capacity(cap)),
                permits: Arc::new(Semaphore::new(cap)),
            }),
        }
    }

    pub fn with_initial(
        url: impl Into<String>,
        schema: Option<String>,
        max_connections: usize,
        initial: Client,
    ) -> Self {
        let pool = Self::new_in_schema(url, schema, max_connections);
        if !initial.is_closed()
            && let Ok(mut idle) = pool.inner.idle.lock()
        {
            idle.push_back(PoolEntry {
                client: initial,
                statements: HashMap::new(),
            });
        }
        pool
    }

    pub async fn get(&self) -> Result<PooledClient, ConnectError> {
        let permit = self
            .inner
            .permits
            .clone()
            .acquire_owned()
            .await
            .expect("pool semaphore is never closed");
        let existing = {
            let mut idle = self.inner.idle.lock().expect("pool idle lock");
            let mut found = None;
            while let Some(entry) = idle.pop_front() {
                if !entry.client.is_closed() {
                    found = Some(entry);
                    break;
                }
            }
            found
        };
        let entry = match existing {
            Some(e) => e,
            None => {
                let client = connect(&self.inner.url).await?;
                if let Some(schema) = &self.inner.schema {
                    client
                        .batch_execute(&format!("SET search_path TO {schema}"))
                        .await?;
                }
                PoolEntry {
                    client,
                    statements: HashMap::new(),
                }
            }
        };
        Ok(PooledClient {
            entry: Some(entry),
            inner: self.inner.clone(),
            permit: Some(permit),
            cancel_if_dropped: false,
        })
    }

    pub fn max_connections(&self) -> usize {
        self.inner.permits.available_permits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_enforces_at_least_one_connection() {
        let pool = PgPool::new("postgres://127.0.0.1/keep", 0);
        assert_eq!(pool.max_connections(), 1);
    }

    #[test]
    fn pool_tracks_configured_capacity() {
        let pool = PgPool::new("postgres://127.0.0.1/keep", 8);
        assert_eq!(pool.max_connections(), 8);
    }
}
