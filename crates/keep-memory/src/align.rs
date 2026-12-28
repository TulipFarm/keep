use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};

use crate::codec::{self, Block, EntryKind, EntryMode, bullet_text};
use crate::model::{Annotation, Entry, Lineage};
use crate::words::similarity;

const SAME_BULLET: f64 = 0.5;

pub struct AlignCtx<'a> {
    pub now: DateTime<Utc>,
    pub actor: &'a str,
    pub next_id: &'a mut dyn FnMut() -> String,
    pub dependencies: &'a BTreeSet<String>,
}

pub fn align(old: &[Entry], text: &str, mode: EntryMode, cx: AlignCtx<'_>) -> Vec<Entry> {
    let blocks = codec::parse(text, mode);
    let frag = |b: &Block| &text[b.start..b.end];
    let mut matched_old: Vec<Option<usize>> = vec![None; old.len()];
    let mut matched_new: Vec<Option<usize>> = vec![None; blocks.len()];

    let mut old_by_text: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in old.iter().enumerate() {
        old_by_text.entry(e.text.as_str()).or_default().push(i);
    }
    let mut new_by_text: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, b) in blocks.iter().enumerate() {
        new_by_text.entry(frag(b)).or_default().push(j);
    }
    for (t, js) in &new_by_text {
        if let (Some(is), [j]) = (old_by_text.get(t), js.as_slice())
            && let [i] = is.as_slice()
        {
            matched_old[*i] = Some(*j);
            matched_new[*j] = Some(*i);
        }
    }
    for (t, js) in &new_by_text {
        if let Some(is) = old_by_text.get(t)
            && js.len() > 1
        {
            let free_old = is.iter().filter(|i| matched_old[**i].is_none());
            let free_new = js.iter().filter(|j| matched_new[**j].is_none());
            let pairs: Vec<(usize, usize)> = free_old.copied().zip(free_new.copied()).collect();
            for (i, j) in pairs {
                matched_old[i] = Some(j);
                matched_new[j] = Some(i);
            }
        }
    }

    let mut old_by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in old.iter().enumerate() {
        if matched_old[i].is_none()
            && let Some(k) = entry_key(e, mode)
        {
            old_by_key.entry(k).or_default().push(i);
        }
    }
    let mut new_by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (j, b) in blocks.iter().enumerate() {
        if matched_new[j].is_none()
            && let Some(k) = &b.key
        {
            new_by_key.entry(k.clone()).or_default().push(j);
        }
    }
    for (k, js) in &new_by_key {
        if let (Some([i]), [j]) = (old_by_key.get(k).map(Vec::as_slice), js.as_slice())
            && old[*i].kind == blocks[*j].kind
        {
            matched_old[*i] = Some(*j);
            matched_new[*j] = Some(*i);
        }
    }

    let mut reworded: Vec<(f64, usize, usize)> = Vec::new();
    for (i, e) in old.iter().enumerate() {
        if matched_old[i].is_some() || e.kind != EntryKind::Bullet {
            continue;
        }
        for (j, b) in blocks.iter().enumerate() {
            if matched_new[j].is_none() && b.kind == EntryKind::Bullet {
                let score = similarity(bullet_text(&e.text), bullet_text(frag(b)));
                if score >= SAME_BULLET {
                    reworded.push((score, i, j));
                }
            }
        }
    }
    reworded.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
    for (_, i, j) in reworded {
        if matched_old[i].is_none() && matched_new[j].is_none() {
            matched_old[i] = Some(j);
            matched_new[j] = Some(i);
        }
    }

    let pairs: Vec<(usize, usize)> = matched_new
        .iter()
        .enumerate()
        .filter_map(|(j, m)| m.map(|i| (i, j)))
        .collect();
    let anchors = longest_increasing(&pairs);
    let mut bounds = vec![(None, None)];
    bounds.extend(anchors.iter().map(|(i, j)| (Some(*i), Some(*j))));
    bounds.push((None, None));
    for w in bounds.windows(2) {
        let (lo_i, lo_j) = w[0];
        let (hi_i, hi_j) = w[1];
        let in_range = |x: usize, lo: Option<usize>, hi: Option<usize>, len: usize| {
            lo.is_none_or(|l| x > l) && x < hi.unwrap_or(len)
        };
        let free_old: Vec<usize> = (0..old.len())
            .filter(|i| matched_old[*i].is_none() && in_range(*i, lo_i, hi_i, old.len()))
            .collect();
        let free_new: Vec<usize> = (0..blocks.len())
            .filter(|j| matched_new[*j].is_none() && in_range(*j, lo_j, hi_j, blocks.len()))
            .collect();
        if let ([i], [j]) = (free_old.as_slice(), free_new.as_slice())
            && old[*i].kind == blocks[*j].kind
        {
            matched_old[*i] = Some(*j);
            matched_new[*j] = Some(*i);
        }
    }
    let free_old: Vec<usize> = (0..old.len())
        .filter(|i| matched_old[*i].is_none())
        .collect();
    let free_new: Vec<usize> = (0..blocks.len())
        .filter(|j| matched_new[*j].is_none())
        .collect();
    if let ([i], [j]) = (free_old.as_slice(), free_new.as_slice())
        && old[*i].kind == blocks[*j].kind
    {
        matched_old[*i] = Some(*j);
        matched_new[*j] = Some(*i);
    }

    let mut inherited: BTreeSet<String> = cx.dependencies.clone();
    for (i, e) in old.iter().enumerate() {
        if matched_old[i].is_none() {
            inherited.extend(e.lineage.dependencies.iter().cloned());
        }
    }

    let mut out = Vec::with_capacity(blocks.len());
    for (j, b) in blocks.iter().enumerate() {
        let text = frag(b).to_owned();
        match matched_new[j] {
            Some(i) => {
                let mut e = old[i].clone();
                e.kind = b.kind;
                if e.text != text {
                    if e.annotation.expires_at.is_some()
                        && similarity(bullet_text(&e.text), bullet_text(&text)) < SAME_BULLET
                    {
                        e.annotation.expires_at = None;
                    }
                    e.text = text;
                    e.updated_at = cx.now;
                    e.lineage.updated_by = cx.actor.to_owned();
                    e.lineage.dependencies.extend(inherited.iter().cloned());
                }
                e.lineage
                    .dependencies
                    .extend(cx.dependencies.iter().cloned());
                out.push(e);
            }
            None => out.push(Entry {
                entry_id: (cx.next_id)(),
                kind: b.kind,
                text,
                created_at: cx.now,
                updated_at: cx.now,
                lineage: Lineage {
                    created_by: cx.actor.to_owned(),
                    updated_by: cx.actor.to_owned(),
                    dependencies: inherited.clone(),
                },
                annotation: Annotation::default(),
            }),
        }
    }
    out
}

fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let mut len = vec![1usize; pairs.len()];
    let mut prev = vec![usize::MAX; pairs.len()];
    for b in 0..pairs.len() {
        for a in 0..b {
            if pairs[a].0 < pairs[b].0 && len[a] + 1 > len[b] {
                len[b] = len[a] + 1;
                prev[b] = a;
            }
        }
    }
    let mut at = (0..pairs.len())
        .max_by_key(|i| (len[*i], usize::MAX - *i))
        .unwrap_or(0);
    let mut out = vec![pairs[at]];
    while prev[at] != usize::MAX {
        at = prev[at];
        out.push(pairs[at]);
    }
    out.reverse();
    out
}

fn entry_key(e: &Entry, mode: EntryMode) -> Option<String> {
    codec::parse(&e.text, mode)
        .first()
        .and_then(|b| b.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(old: &[Entry], text: &str, deps: &[&str], counter: &mut u32) -> Vec<Entry> {
        let deps: BTreeSet<String> = deps.iter().map(|s| s.to_string()).collect();
        let mut next = || {
            *counter += 1;
            format!("ent_{counter}")
        };
        align(
            old,
            text,
            EntryMode::Sections,
            AlignCtx {
                now: DateTime::UNIX_EPOCH,
                actor: "tester",
                next_id: &mut next,
                dependencies: &deps,
            },
        )
    }

    #[test]
    fn edits_keep_identities_and_moves_follow_text() {
        let mut n = 0;
        let v1 = run(&[], "intro\n# A\none\n# B\ntwo\n# C\nthree\n", &[], &mut n);
        let ids: Vec<_> = v1.iter().map(|e| e.entry_id.clone()).collect();
        assert_eq!(v1.len(), 4);
        assert_eq!(v1[1].kind, EntryKind::Section);

        let v2 = run(
            &v1,
            "intro\n# C\nthree\n# A\none\n# B\ntwo, edited\n",
            &[],
            &mut n,
        );
        let ids2: Vec<_> = v2.iter().map(|e| e.entry_id.clone()).collect();
        assert_eq!(
            ids2,
            vec![
                ids[0].clone(),
                ids[3].clone(),
                ids[1].clone(),
                ids[2].clone()
            ]
        );

        let v3 = run(
            &v2,
            "intro\n# C\nthree\n# A2\nuno\n# B\ntwo, edited\n",
            &[],
            &mut n,
        );
        assert_eq!(v3[2].entry_id, ids[1]);
        assert_eq!(
            v3.iter().map(|e| e.text.as_str()).collect::<String>(),
            "intro\n# C\nthree\n# A2\nuno\n# B\ntwo, edited\n"
        );
    }

    #[test]
    fn rewriting_text_never_drops_lineage() {
        let mut n = 0;
        let v1 = run(
            &[],
            "# Private\nfrom a restricted source\n",
            &["source:restricted"],
            &mut n,
        );
        assert!(v1[0].lineage.dependencies.contains("source:restricted"));
        let v2 = run(&v1, "fresh\n\n# Other\nunrelated\n", &[], &mut n);
        assert!(
            v2.iter()
                .all(|e| e.lineage.dependencies.contains("source:restricted"))
        );
    }
}
