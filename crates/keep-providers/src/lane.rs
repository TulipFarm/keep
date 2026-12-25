use std::collections::VecDeque;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

pub const INTERACTIVE_RUN: usize = 4;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    #[default]
    Interactive,
    Bulk,
}

tokio::task_local! {
    static CURRENT: Lane;
}

impl Lane {
    pub const ALL: [Lane; 2] = [Lane::Interactive, Lane::Bulk];

    pub fn as_str(self) -> &'static str {
        match self {
            Lane::Interactive => "interactive",
            Lane::Bulk => "bulk",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "bulk" => Lane::Bulk,
            _ => Lane::Interactive,
        }
    }

    pub fn current() -> Self {
        CURRENT.try_with(|l| *l).unwrap_or_default()
    }

    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        CURRENT.scope(self, work).await
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Turns {
    run: usize,
}

impl Turns {
    pub fn next(&self, interactive: bool, bulk: bool) -> Option<Lane> {
        match (interactive, bulk) {
            (true, true) if self.run >= INTERACTIVE_RUN => Some(Lane::Bulk),
            (true, _) => Some(Lane::Interactive),
            (false, true) => Some(Lane::Bulk),
            (false, false) => None,
        }
    }

    pub fn took(&mut self, lane: Lane, bulk_waiting: bool) {
        self.run = match lane {
            Lane::Interactive if bulk_waiting => self.run + 1,
            _ => 0,
        };
    }
}

struct Waiting<T> {
    free: Vec<T>,
    queues: [VecDeque<u64>; 2],
    next_ticket: u64,
    turns: Turns,
}

pub struct Pool<T> {
    state: Mutex<Waiting<T>>,
    changed: Condvar,
}

pub struct Lent<'a, T> {
    pool: &'a Pool<T>,
    item: Option<T>,
}

impl<T> Pool<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self {
            state: Mutex::new(Waiting {
                free: items,
                queues: Default::default(),
                next_ticket: 0,
                turns: Turns::default(),
            }),
            changed: Condvar::new(),
        }
    }

    pub fn take(&self, lane: Lane) -> Lent<'_, T> {
        let mut s = self.lock();
        let ticket = s.next_ticket;
        s.next_ticket += 1;
        s.queues[lane as usize].push_back(ticket);
        loop {
            let [interactive, bulk] = &s.queues;
            let turn = s.turns.next(!interactive.is_empty(), !bulk.is_empty());
            if turn == Some(lane)
                && s.queues[lane as usize].front() == Some(&ticket)
                && let Some(item) = s.free.pop()
            {
                s.queues[lane as usize].pop_front();
                let bulk_waiting = !s.queues[Lane::Bulk as usize].is_empty();
                s.turns.took(lane, bulk_waiting);
                if !s.free.is_empty() {
                    self.changed.notify_all();
                }
                return Lent {
                    pool: self,
                    item: Some(item),
                };
            }
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn waiting(&self, lane: Lane) -> usize {
        self.lock().queues[lane as usize].len()
    }

    fn lock(&self) -> MutexGuard<'_, Waiting<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<T> Deref for Lent<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.item.as_ref().expect("lent until dropped")
    }
}

impl<T> DerefMut for Lent<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.item.as_mut().expect("lent until dropped")
    }
}

impl<T> Drop for Lent<'_, T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            self.pool.lock().free.push(item);
            self.pool.changed.notify_all();
        }
    }
}
