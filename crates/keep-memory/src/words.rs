use std::collections::BTreeSet;

pub const SAME_WORDS: f64 = 2.0;

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub fn similarity(a: &str, b: &str) -> f64 {
    let (x, y) = (words(a), words(b));
    if x.is_empty() && y.is_empty() {
        return if a.trim() == b.trim() {
            SAME_WORDS
        } else {
            0.0
        };
    }
    if x == y {
        return SAME_WORDS;
    }
    let (x, y): (BTreeSet<String>, BTreeSet<String>) =
        (x.into_iter().collect(), y.into_iter().collect());
    let shared = x.intersection(&y).count();
    shared as f64 / (x.len() + y.len() - shared) as f64
}
