use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use keep_store::{Bm25Index, Bm25Params};

use crate::model::{Access, Chunk, Fact};
use crate::temporal::{AsOf, chunk_visible, fact_as_of};

const SNAPSHOTS: usize = 8;
const INDEXES: usize = 16;

pub(crate) struct Snapshot {
    pub key: Vec<(String, i64)>,
    pub chunks: Vec<Chunk>,
    pub facts: Vec<Fact>,
    groups: HashMap<(String, String, String), Vec<usize>>,
    indexes: Mutex<VecDeque<(Vec<u32>, Arc<Bm25Index>)>>,
}

pub(crate) struct Visible {
    pub items: Vec<u32>,
    pub by_id: HashMap<String, u32>,
    pub hidden: usize,
}

impl Snapshot {
    pub fn new(key: Vec<(String, i64)>, mut chunks: Vec<Chunk>, mut facts: Vec<Fact>) -> Self {
        chunks.sort_by(|a, b| a.id.cmp(&b.id));
        facts.sort_by(|a, b| a.id.cmp(&b.id));
        let mut groups: HashMap<(String, String, String), Vec<usize>> = HashMap::new();
        for (i, f) in facts.iter().enumerate() {
            groups
                .entry((f.partition.clone(), f.subject.clone(), f.predicate.clone()))
                .or_default()
                .push(i);
        }
        Self {
            key,
            chunks,
            facts,
            groups,
            indexes: Mutex::new(VecDeque::new()),
        }
    }

    pub fn id(&self, item: u32) -> &str {
        let i = item as usize;
        match self.chunks.get(i) {
            Some(c) => &c.id,
            None => &self.facts[i - self.chunks.len()].id,
        }
    }

    pub fn restricted(&self, f: &Fact, allowed: &BTreeSet<String>) -> Option<Fact> {
        let key = (f.partition.clone(), f.subject.clone(), f.predicate.clone());
        let group: Vec<&Fact> = self
            .groups
            .get(&key)
            .map(|ix| ix.iter().map(|&i| &self.facts[i]).collect())
            .unwrap_or_default();
        crate::resolve::restrict(f, allowed, &group)
    }

    pub fn visible(
        &self,
        parts: &[String],
        access: &Access,
        sources: Option<&BTreeSet<String>>,
        as_of: AsOf,
    ) -> Visible {
        let mut items = Vec::new();
        let mut hidden = 0;
        let readable = |p: &String| access.allows(p) && parts.contains(p);
        for (i, c) in self.chunks.iter().enumerate() {
            if readable(&c.partition) && sources.is_none_or(|s| s.contains(&c.source_id)) {
                if chunk_visible(c, as_of) {
                    items.push(i as u32);
                } else {
                    hidden += 1;
                }
            }
        }
        for (i, f) in self.facts.iter().enumerate() {
            if !readable(&f.partition) {
                continue;
            }
            let shown = match sources {
                None => fact_as_of(f, as_of).is_some(),
                Some(s) => {
                    let Some(only) = self.restricted(f, s) else {
                        continue;
                    };
                    fact_as_of(&only, as_of).is_some()
                }
            };
            if shown {
                items.push((self.chunks.len() + i) as u32);
            } else {
                hidden += 1;
            }
        }
        let by_id = items.iter().map(|&i| (self.id(i).to_string(), i)).collect();
        Visible {
            items,
            by_id,
            hidden,
        }
    }

    pub fn bm25(&self, params: Bm25Params, visible: &Visible) -> Arc<Bm25Index> {
        let mut cache = self.indexes.lock().expect("snapshot lock");
        if let Some((_, idx)) = cache.iter().find(|(k, _)| *k == visible.items) {
            return idx.clone();
        }
        let docs = visible.items.iter().map(|&i| {
            let i = i as usize;
            match self.chunks.get(i) {
                Some(c) => (c.id.clone(), crate::engine::render_chunk(c)),
                None => {
                    let f = &self.facts[i - self.chunks.len()];
                    (f.id.clone(), f.text.clone())
                }
            }
        });
        let idx = Arc::new(Bm25Index::build(params, docs));
        if cache.len() >= INDEXES {
            cache.pop_front();
        }
        cache.push_back((visible.items.clone(), idx.clone()));
        idx
    }
}

#[derive(Default)]
pub(crate) struct Snapshots(Mutex<VecDeque<(String, Arc<Snapshot>)>>);

impl Snapshots {
    pub fn get(&self, corpus: &str, key: &[(String, i64)]) -> Option<Arc<Snapshot>> {
        let mut s = self.0.lock().expect("snapshots lock");
        let at = s
            .iter()
            .position(|(c, snap)| c == corpus && snap.key == key)?;
        let hit = s.remove(at).expect("present");
        let snap = hit.1.clone();
        s.push_back(hit);
        Some(snap)
    }

    pub fn put(&self, corpus: &str, snap: Arc<Snapshot>) {
        let mut s = self.0.lock().expect("snapshots lock");
        s.retain(|(c, _)| c != corpus);
        if s.len() >= SNAPSHOTS {
            s.pop_front();
        }
        s.push_back((corpus.to_string(), snap));
    }

    pub fn forget(&self, corpus: &str) {
        self.0
            .lock()
            .expect("snapshots lock")
            .retain(|(c, _)| c != corpus);
    }
}
