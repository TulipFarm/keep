use std::collections::BTreeSet;

const FILLER: &[&str] = &[
    "a", "an", "and", "are", "at", "be", "did", "do", "does", "for", "from", "had", "has", "have",
    "he", "her", "his", "how", "in", "is", "it", "of", "on", "or", "she", "that", "the", "their",
    "them", "they", "to", "was", "were", "what", "when", "where", "which", "who", "whom", "whose",
    "why", "with",
];

fn name_words(people: &[String]) -> BTreeSet<String> {
    people
        .iter()
        .flat_map(|p| p.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| w.chars().count() > 1)
        .map(str::to_lowercase)
        .collect()
}

fn core(token: &str) -> String {
    let t = token.trim_matches(|c: char| !c.is_alphanumeric());
    let t = t
        .strip_suffix("'s")
        .or_else(|| t.strip_suffix("\u{2019}s"))
        .unwrap_or(t);
    t.to_lowercase()
}

pub fn focus_query(question: &str, people: &[String]) -> Option<String> {
    let names = name_words(people);
    if names.is_empty() {
        return None;
    }
    let mut dropped = false;
    let kept: Vec<&str> = question
        .split_whitespace()
        .filter(|t| {
            let named = names.contains(&core(t));
            dropped |= named;
            !named
        })
        .collect();
    let content = kept
        .iter()
        .map(|t| core(t))
        .filter(|w| !w.is_empty() && !FILLER.contains(&w.as_str()))
        .count();
    (dropped && content > 0).then(|| kept.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people() -> Vec<String> {
        vec!["Caroline".into(), "Melanie".into()]
    }

    #[test]
    fn names_and_possessives_are_taken_out() {
        assert_eq!(
            focus_query("What is Caroline's relationship status?", &people()).as_deref(),
            Some("What is relationship status?")
        );
        assert_eq!(
            focus_query("When did Melanie and Caroline go camping?", &people()).as_deref(),
            Some("When did and go camping?")
        );
        assert_eq!(
            focus_query("What did caroline\u{2019}s friends give her?", &people()).as_deref(),
            Some("What did friends give her?")
        );
    }

    #[test]
    fn questions_without_names_or_content_are_kept() {
        assert_eq!(focus_query("What did I buy last week?", &people()), None);
        assert_eq!(focus_query("What did I buy last week?", &[]), None);
        assert_eq!(focus_query("Who is Caroline?", &people()), None);
        assert_eq!(focus_query("What did Carolinesque mean?", &people()), None);
    }
}
