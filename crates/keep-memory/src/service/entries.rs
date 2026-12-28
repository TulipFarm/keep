use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Content, Draft, MemoryService, OpCtx, ReceiptCheck, WriteOutcome, load_revision, load_tree,
    outcome, validate_annotation,
};
use crate::align::{AlignCtx, align};
use crate::codec::{self, EntryKind, EntryMode};
use crate::error::{MemoryError, Result};
use crate::model::{
    Annotation, ChangeKind, Entry, EntryChange, FileMeta, FileRecord, Lineage, MAX_SOURCES,
    Revision,
};
use crate::path;
use crate::words::similarity;

pub const SAME_MEMORY: f64 = 0.8;
pub const MAX_ENTRY_BATCH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileRef {
    Id(String),
    Path(String),
}

impl FileRef {
    fn label(&self) -> String {
        match self {
            FileRef::Id(s) | FileRef::Path(s) => format!("file {s}"),
        }
    }

    fn request(&self) -> Value {
        match self {
            FileRef::Id(id) => json!({ "memory": id }),
            FileRef::Path(path) => json!({ "path": path }),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EntryInput {
    pub text: String,
    pub kind: Option<String>,
    pub fields: BTreeMap<String, String>,
    pub sources: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub keep_newest: Option<usize>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EntryPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Option<DateTime<Utc>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryOutcome {
    pub write: WriteOutcome,
    pub path: String,
    pub change: EntryChange,
    pub entry: Option<Entry>,
}

struct EntryEdit {
    entries: Vec<Entry>,
    change: EntryChange,
    kind: ChangeKind,
}

struct Target<'a> {
    file: &'a FileRef,
    expected: Option<&'a str>,
    create: Option<&'a str>,
}

impl MemoryService {
    pub async fn add_entry(
        &self,
        ctx: &OpCtx,
        tree_id: &str,
        file: &FileRef,
        input: &EntryInput,
    ) -> Result<EntryOutcome> {
        let text = one_line(&input.text)?;
        let annotation = Annotation {
            sources: joined(&[], &input.sources),
            kind: input.kind.clone(),
            fields: input.fields.clone(),
            expires_at: input.expires_at,
            ..Annotation::default()
        };
        validate_annotation(&annotation)?;
        if let Some(n) = input.keep_newest {
            if input.kind.is_none() {
                return Err(MemoryError::InvalidRequest(
                    "keep_newest counts the entries of one kind, so it needs a kind".into(),
                ));
            }
            if !(1..=MAX_ENTRY_BATCH).contains(&n) {
                return Err(MemoryError::InvalidRequest(format!(
                    "keep_newest must be between 1 and {MAX_ENTRY_BATCH}"
                )));
            }
        }
        let request = json!({"op": "entry_add", "file": file.request(), "entry": input});
        let target = Target {
            file,
            expected: None,
            create: Some(input.description.as_deref().unwrap_or_default()),
        };
        let new_id = self.ids.next("ent");
        self.change_entries(ctx, tree_id, target, request, |entries, now| {
            check_expiry(annotation.expires_at, now)?;
            let entry = Entry {
                entry_id: new_id,
                kind: EntryKind::Bullet,
                text,
                created_at: now,
                updated_at: now,
                lineage: Lineage {
                    created_by: ctx.actor.principal.clone(),
                    updated_by: ctx.actor.principal.clone(),
                    dependencies: ctx.dependencies.clone(),
                },
                annotation,
            };
            add(entries, entry, input.keep_newest, now)
        })
        .await
    }

    pub async fn update_entry(
        &self,
        ctx: &OpCtx,
        tree_id: &str,
        file: &FileRef,
        expected: Option<&str>,
        entry_id: &str,
        patch: &EntryPatch,
    ) -> Result<EntryOutcome> {
        if *patch == EntryPatch::default() {
            return Err(MemoryError::InvalidRequest(
                "give at least one thing to change".into(),
            ));
        }
        let text = patch.text.as_deref().map(one_line).transpose()?;
        let request = json!({"op": "entry_update", "file": file.request(), "expected": expected,
                             "entry": entry_id, "patch": patch});
        let target = Target {
            file,
            expected,
            create: None,
        };
        self.change_entries(ctx, tree_id, target, request, |mut entries, now| {
            check_expiry(patch.expires_at.flatten(), now)?;
            let e = entries
                .iter_mut()
                .find(|e| e.kind == EntryKind::Bullet && e.entry_id == entry_id)
                .ok_or_else(|| MemoryError::not_found(format!("entry {entry_id}")))?;
            let before = e.clone();
            if let Some(text) = &text {
                e.text = reworded(&e.text, text);
            }
            if let Some(kind) = &patch.kind {
                e.annotation.kind = (!kind.is_empty()).then(|| kind.clone());
            }
            if let Some(fields) = &patch.fields {
                e.annotation.fields = fields.clone();
            }
            if let Some(sources) = &patch.sources {
                e.annotation.sources = joined(&[], sources);
            }
            if let Some(expires_at) = patch.expires_at {
                e.annotation.expires_at = expires_at;
            }
            validate_annotation(&e.annotation)?;
            if *e != before {
                touch(e, ctx, now);
            }
            Ok(EntryEdit {
                kind: if e.text == before.text {
                    ChangeKind::Annotate
                } else {
                    ChangeKind::Edit
                },
                entries,
                change: EntryChange {
                    entry_id: Some(entry_id.to_owned()),
                    ..EntryChange::default()
                },
            })
        })
        .await
    }

    pub async fn remove_entries(
        &self,
        ctx: &OpCtx,
        tree_id: &str,
        file: &FileRef,
        expected: Option<&str>,
        entry_ids: &[String],
    ) -> Result<EntryOutcome> {
        if !(1..=MAX_ENTRY_BATCH).contains(&entry_ids.len()) {
            return Err(MemoryError::InvalidRequest(format!(
                "give 1 to {MAX_ENTRY_BATCH} entry ids"
            )));
        }
        let request = json!({"op": "entry_remove", "file": file.request(), "expected": expected,
                             "entries": entry_ids});
        let target = Target {
            file,
            expected,
            create: None,
        };
        self.change_entries(ctx, tree_id, target, request, |entries, _| {
            let known: BTreeSet<&str> = entries
                .iter()
                .filter(|e| e.kind == EntryKind::Bullet)
                .map(|e| e.entry_id.as_str())
                .collect();
            if let Some(id) = entry_ids.iter().find(|id| !known.contains(id.as_str())) {
                return Err(MemoryError::not_found(format!("entry {id}")));
            }
            let gone: BTreeSet<String> = entry_ids.iter().cloned().collect();
            Ok(EntryEdit {
                entries: without(entries, &gone),
                change: EntryChange {
                    removed: gone.into_iter().collect(),
                    ..EntryChange::default()
                },
                kind: ChangeKind::Edit,
            })
        })
        .await
    }

    async fn change_entries<F>(
        &self,
        ctx: &OpCtx,
        tree_id: &str,
        target: Target<'_>,
        request: Value,
        edit: F,
    ) -> Result<EntryOutcome>
    where
        F: FnOnce(Vec<Entry>, DateTime<Utc>) -> Result<EntryEdit> + Send,
    {
        let mut tx = self.ledger.begin().await?;
        let mut tree = load_tree(tx.as_mut(), tree_id).await?;
        let op = request["op"].as_str().unwrap_or("entry").to_owned();
        let digest = match self
            .check_receipt(tx.as_mut(), ctx, tree_id, &request)
            .await?
        {
            ReceiptCheck::Replay(write) => {
                let revision = tx.revision(&write.head.revision_id).await?;
                return Ok(entry_outcome(write, revision.as_ref()));
            }
            ReceiptCheck::Fresh(d) => d,
        };
        let current = match target.file {
            FileRef::Id(id) => Some(self.live_file(tx.as_mut(), tree_id, id).await?),
            FileRef::Path(path) => tx
                .files(tree_id, false)
                .await?
                .into_iter()
                .find(|f| f.meta.path == *path),
        };
        if let (Some(file), Some(expected)) = (&current, target.expected)
            && file.head_revision_id != expected
        {
            return Err(MemoryError::VersionConflict {
                current: file.head(),
            });
        }
        let now = self.now();
        let (memory_id, head, meta, entries) = match (&current, target.create, target.file) {
            (Some(file), create, _) => {
                let head = load_revision(tx.as_mut(), &file.head_revision_id).await?;
                let (meta, entries) = if create.is_some() {
                    self.with_bullets(&head)
                } else {
                    (head.meta.clone(), head.entries.clone())
                };
                (file.memory_id.clone(), Some(head), meta, entries)
            }
            (None, Some(description), FileRef::Path(path)) => (
                self.ids.next("mem"),
                None,
                new_file(path, description)?,
                Vec::new(),
            ),
            (None, _, file) => return Err(MemoryError::not_found(file.label())),
        };
        let EntryEdit {
            entries,
            mut change,
            kind,
        } = edit(entries, now)?;
        let text = codec::render(entries.iter().map(|e| e.text.as_str()));
        let entries = self.align_text(&entries, &text, &meta, ctx, now)?;
        if let Some(id) = &change.entry_id
            && !entries
                .iter()
                .any(|e| e.entry_id == *id && e.kind == EntryKind::Bullet)
        {
            return Err(MemoryError::InvalidRequest(
                "this file cannot hold the entry as a list item; check for a code block \
                 that is never closed"
                    .into(),
            ));
        }
        change.created = current.is_none();
        let draft = Draft {
            memory_id,
            parents: head.iter().map(|h| h.revision_id.clone()).collect(),
            change: if change.created {
                ChangeKind::Create
            } else {
                kind
            },
            content: if change.merged {
                Content::Confirmed(entries)
            } else {
                Content::Entries(entries)
            },
            current,
            head,
            meta,
        };
        self.commit_entries(tx, &mut tree, ctx, (&op, digest), draft, change, now)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_entries(
        &self,
        mut tx: Box<dyn crate::ledger::LedgerTx + '_>,
        tree: &mut crate::model::TreeRecord,
        ctx: &OpCtx,
        (op, digest): (&str, Option<(String, String)>),
        draft: Draft,
        change: EntryChange,
        now: DateTime<Utc>,
    ) -> Result<EntryOutcome> {
        let tree_id = tree.tree_id.clone();
        let (file, changed): (FileRecord, _) = self
            .commit_change(tx.as_mut(), tree, ctx, now, draft)
            .await?;
        let mut write = outcome(&file, tree, changed.is_some());
        write.entry = Some(change);
        let revision = load_revision(tx.as_mut(), &file.head_revision_id).await?;
        self.store_receipt(tx.as_mut(), ctx, &tree_id, op, digest, &write, now)
            .await?;
        tx.commit().await?;
        Ok(entry_outcome(write, Some(&revision)))
    }

    fn with_bullets(&self, head: &Revision) -> (FileMeta, Vec<Entry>) {
        let mut meta = head.meta.clone();
        if meta.entry_mode == EntryMode::SectionsAndBullets {
            return (meta, head.entries.clone());
        }
        meta.entry_mode = EntryMode::SectionsAndBullets;
        let dependencies: BTreeSet<String> = head
            .entries
            .iter()
            .flat_map(|e| e.lineage.dependencies.iter().cloned())
            .collect();
        let mut next = || self.ids.next("ent");
        let entries = align(
            &head.entries,
            &head.text(),
            meta.entry_mode,
            AlignCtx {
                now: head.created_at,
                actor: &head.actor,
                next_id: &mut next,
                dependencies: &dependencies,
            },
        );
        (meta, entries)
    }
}

fn entry_outcome(mut write: WriteOutcome, revision: Option<&Revision>) -> EntryOutcome {
    let change = write.entry.take().unwrap_or_default();
    EntryOutcome {
        path: revision.map(|r| r.meta.path.clone()).unwrap_or_default(),
        entry: revision.and_then(|r| {
            let id = change.entry_id.as_deref()?;
            r.entries.iter().find(|e| e.entry_id == id).cloned()
        }),
        write,
        change,
    }
}

fn new_file(file_path: &str, description: &str) -> Result<FileMeta> {
    let parsed = path::validate_path(file_path)?;
    path::validate_description(description)?;
    let (category_id, project_id) = path::infer(&parsed)?;
    Ok(FileMeta {
        path: file_path.to_owned(),
        category_id,
        display_name: path::default_display_name(&parsed),
        description: description.to_owned(),
        project_id,
        entry_mode: EntryMode::SectionsAndBullets,
    })
}

fn check_expiry(expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Result<()> {
    if expires_at.is_some_and(|t| t <= now) {
        return Err(MemoryError::InvalidRequest(
            "expires_at must be in the future".into(),
        ));
    }
    Ok(())
}

fn one_line(text: &str) -> Result<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = ["- ", "* ", "+ "]
        .iter()
        .find_map(|m| line.strip_prefix(m))
        .unwrap_or(&line);
    if line.is_empty() {
        return Err(MemoryError::InvalidRequest("the entry has no text".into()));
    }
    Ok(line.to_owned())
}

fn joined(old: &[String], new: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(old.len() + new.len());
    for s in old.iter().chain(new) {
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

fn touch(e: &mut Entry, ctx: &OpCtx, now: DateTime<Utc>) {
    e.updated_at = now;
    e.lineage.updated_by = ctx.actor.principal.clone();
    e.lineage
        .dependencies
        .extend(ctx.dependencies.iter().cloned());
}

fn blank_lines_at(text: &str) -> usize {
    let end = text.trim_end().len();
    text[end..]
        .find('\n')
        .map(|i| end + i + 1)
        .unwrap_or(text.len())
}

fn reworded(old: &str, text: &str) -> String {
    let marker = &old[..codec::marker_len(old)];
    let tail = &old[old.trim_end().len().max(marker.len())..];
    format!("{marker}{text}{tail}")
}

fn without(entries: Vec<Entry>, gone: &BTreeSet<String>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    for e in entries {
        if !gone.contains(&e.entry_id) {
            out.push(e);
        } else if let Some(prev) = out.last_mut()
            && prev.kind == EntryKind::Bullet
            && blank_lines_at(&prev.text) == prev.text.len()
        {
            prev.text.push_str(&e.text[blank_lines_at(&e.text)..]);
        }
    }
    out
}

fn place(entries: &mut Vec<Entry>, mut entry: Entry) {
    let is_peer =
        |e: &Entry| e.kind == EntryKind::Bullet && e.annotation.kind == entry.annotation.kind;
    let at = entries
        .iter()
        .rposition(is_peer)
        .map_or(entries.len(), |i| i + 1);
    let mut blank = String::new();
    if let Some(prev) = at.checked_sub(1).map(|i| &mut entries[i]) {
        if prev.kind == EntryKind::Bullet {
            blank = prev.text.split_off(blank_lines_at(&prev.text));
        }
        if !prev.text.ends_with('\n') {
            prev.text.push('\n');
        }
        if prev.kind != EntryKind::Bullet
            && prev
                .text
                .lines()
                .last()
                .is_some_and(|l| !l.trim().is_empty())
        {
            prev.text.push('\n');
        }
    }
    entry.text = format!("- {}\n{blank}", entry.text);
    entries.insert(at, entry);
}

fn add(
    entries: Vec<Entry>,
    entry: Entry,
    keep_newest: Option<usize>,
    now: DateTime<Utc>,
) -> Result<EntryEdit> {
    let expired: BTreeSet<String> = entries
        .iter()
        .filter(|e| e.annotation.expired(now))
        .map(|e| e.entry_id.clone())
        .collect();
    let mut entries = without(entries, &expired);
    let kind = entry.annotation.kind.clone();
    let same = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == EntryKind::Bullet && e.annotation.kind == kind)
        .map(|(i, e)| (similarity(codec::bullet_text(&e.text), &entry.text), i))
        .filter(|(score, _)| *score >= SAME_MEMORY)
        .max_by(|(a, i), (b, j)| {
            a.total_cmp(b)
                .then_with(|| entries[*i].updated_at.cmp(&entries[*j].updated_at))
        });
    let mut change = EntryChange {
        expired: expired.into_iter().collect(),
        ..EntryChange::default()
    };
    let id = match same {
        Some((_, i)) => {
            let old = &mut entries[i];
            old.text = reworded(&old.text, &entry.text);
            let mut sources = joined(&old.annotation.sources, &entry.annotation.sources);
            change.dropped_sources = sources.len().saturating_sub(MAX_SOURCES);
            old.annotation.sources = sources.split_off(change.dropped_sources);
            old.annotation.fields.extend(entry.annotation.fields);
            if entry.annotation.expires_at.is_some() {
                old.annotation.expires_at = entry.annotation.expires_at;
            }
            validate_annotation(&old.annotation)?;
            old.updated_at = now;
            old.lineage.updated_by = entry.lineage.updated_by;
            old.lineage.dependencies.extend(entry.lineage.dependencies);
            change.merged = true;
            old.entry_id.clone()
        }
        None => {
            let id = entry.entry_id.clone();
            place(&mut entries, entry);
            id
        }
    };
    if let Some(keep) = keep_newest {
        let mut others: Vec<(DateTime<Utc>, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.kind == EntryKind::Bullet && e.annotation.kind == kind && e.entry_id != id
            })
            .map(|(i, e)| (e.updated_at, i))
            .collect();
        others.sort_unstable_by(|a, b| b.cmp(a));
        let gone: BTreeSet<String> = others
            .into_iter()
            .skip(keep - 1)
            .map(|(_, i)| entries[i].entry_id.clone())
            .collect();
        entries = without(entries, &gone);
        change.trimmed = gone.into_iter().collect();
    }
    change.entry_id = Some(id);
    Ok(EntryEdit {
        entries,
        change,
        kind: ChangeKind::Edit,
    })
}
