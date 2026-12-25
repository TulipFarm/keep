use std::path::Path;

use keep_core::sha256_hex;
use keep_knowledge::chunking::{DEFAULT_CHUNK_CHARS, chunk_text};
use keep_providers::{Embedder, Reranker};
use serde::Serialize;

use crate::dataset::{Dataset, History, Question};

const RERANKED: usize = 20;

#[derive(Clone, Debug, Serialize)]
pub struct Sample {
    pub question: String,
    pub group: &'static str,
    pub similarity: f32,
    pub rerank: Option<f32>,
}

struct Indexed {
    shown: Vec<String>,
    vectors: Vec<Vec<f32>>,
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b)).max(f32::EPSILON)
}

async fn index(history: &History, embedder: &dyn Embedder) -> anyhow::Result<Indexed> {
    let (mut texts, mut shown) = (Vec::new(), Vec::new());
    for session in &history.sessions {
        let date = session
            .date
            .map_or_else(|| "unknown".into(), |d| d.date_naive().to_string());
        for turn in &session.turns {
            let speaker = turn.role.label();
            for span in chunk_text(&turn.text, DEFAULT_CHUNK_CHARS) {
                shown.push(format!("[{date}] {}: {}", speaker, span.text));
                texts.push(span.text);
            }
        }
    }
    let mut vectors = Vec::with_capacity(texts.len());
    for batch in texts.chunks(64) {
        vectors.extend(embedder.embed(batch).await?.vectors);
    }
    Ok(Indexed { shown, vectors })
}

async fn best(
    question: &str,
    indexed: &Indexed,
    embedder: &dyn Embedder,
    reranker: Option<&dyn Reranker>,
) -> anyhow::Result<(f32, Option<f32>)> {
    let query = embedder
        .embed(&[question.to_owned()])
        .await?
        .vectors
        .remove(0);
    let mut scored: Vec<(f32, usize)> = indexed
        .vectors
        .iter()
        .enumerate()
        .map(|(i, v)| (cosine(&query, v), i))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let head: Vec<String> = scored
        .iter()
        .take(RERANKED)
        .map(|(_, i)| indexed.shown[*i].clone())
        .collect();
    let top = match reranker {
        Some(r) => r.score(question, &head).await?.into_iter().reduce(f32::max),
        None => None,
    };
    Ok((scored.first().map_or(-1.0, |s| s.0), top))
}

pub async fn measure(
    dataset: &Dataset,
    questions: usize,
    embedder: &dyn Embedder,
    reranker: Option<&dyn Reranker>,
) -> anyhow::Result<Vec<Sample>> {
    let mut picked: Vec<&Question> = dataset.questions.iter().collect();
    picked.sort_by_key(|q| (!q.abstention, sha256_hex(q.id.as_bytes())));
    picked.truncate(questions);
    anyhow::ensure!(picked.len() > 1, "at least two questions are needed");
    let mut out = Vec::new();
    for (i, own) in picked.iter().enumerate() {
        let history = dataset
            .history(&own.history_id)
            .ok_or_else(|| anyhow::anyhow!("{} has no history", own.id))?;
        let indexed = index(history, embedder).await?;
        let stranger = picked[(i + 1) % picked.len()];
        let group = if own.abstention {
            "near-miss"
        } else {
            "answerable"
        };
        for (q, group) in [(*own, group), (stranger, "unrelated")] {
            let (similarity, rerank) = best(&q.query.text, &indexed, embedder, reranker).await?;
            out.push(Sample {
                question: q.id.clone(),
                group,
                similarity,
                rerank,
            });
        }
        eprintln!("{}/{} histories", i + 1, picked.len());
    }
    Ok(out)
}

pub fn table(samples: &[Sample]) -> String {
    let mut out = String::from(
        "| Score | Group | Questions | p5 | p25 | p50 | p75 | p95 |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for (name, score) in [
        (
            "similarity",
            (|s| Some(s.similarity)) as fn(&Sample) -> Option<f32>,
        ),
        ("rerank", |s| s.rerank),
    ] {
        for group in ["answerable", "near-miss", "unrelated"] {
            let mut v: Vec<f32> = samples
                .iter()
                .filter(|s| s.group == group)
                .filter_map(score)
                .collect();
            if v.is_empty() {
                continue;
            }
            v.sort_by(f32::total_cmp);
            let at = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
            out.push_str(&format!(
                "| {name} | {group} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
                v.len(),
                at(0.05),
                at(0.25),
                at(0.5),
                at(0.75),
                at(0.95)
            ));
        }
    }
    out
}

pub fn write(samples: &[Sample], out: &Path) -> anyhow::Result<()> {
    let mut body = String::new();
    for s in samples {
        body.push_str(&serde_json::to_string(s)?);
        body.push('\n');
    }
    std::fs::write(out, body)?;
    Ok(())
}
