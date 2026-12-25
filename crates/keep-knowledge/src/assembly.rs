use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::NaiveDate;
use keep_providers::Tokenizer;

use crate::model::{FactStatus, TimeBasis};
use crate::subject::{About, Grounding};
use crate::time_ref::TimeWindow;

pub const FACTS_HEADER: &str = "Facts extracted from earlier sessions (dates are when each held or happened; \"current\" marks the latest value of something that changed):";
pub const EVIDENCE_HEADER: &str = "Conversation excerpts:";

const GROUP_LINES: usize = 30;

#[derive(Clone, Debug, PartialEq)]
pub struct FactLine {
    pub id: String,
    pub subject: String,
    pub predicate: String,
    pub value: String,
    pub text: String,
    pub valid_from: Option<NaiveDate>,
    pub valid_to: Option<NaiveDate>,
    pub basis: TimeBasis,
    pub status: FactStatus,
    pub turns: Vec<String>,
    pub age_days: Option<i64>,
}

impl FactLine {
    pub fn search_text(&self) -> String {
        format!(
            "{} {} {} {}",
            self.subject,
            self.predicate.replace('_', " "),
            self.value,
            self.text
        )
    }

    fn date_label(&self) -> String {
        match self.age_days {
            Some(n) => format!("{}, {}", self.plain_date_label(), age(n)),
            None => self.plain_date_label(),
        }
    }

    fn plain_date_label(&self) -> String {
        let from = self.valid_from.map(|d| d.to_string());
        match (self.status, from, self.valid_to) {
            (FactStatus::Superseded, Some(f), Some(t)) => format!("{f} until {t}, superseded"),
            (FactStatus::Superseded, None, Some(t)) => format!("until {t}, superseded"),
            (FactStatus::Superseded, f, None) => {
                format!("{}superseded", f.map(|f| f + ", ").unwrap_or_default())
            }
            (FactStatus::Disputed, f, _) => {
                format!("{}conflicting", f.map(|f| f + ", ").unwrap_or_default())
            }
            (FactStatus::Active, Some(f), Some(t)) => format!("{f} until {t}"),
            (FactStatus::Active, Some(f), None) => match self.basis {
                TimeBasis::Observed => format!("as of {f}"),
                _ => f,
            },
            (FactStatus::Active, None, _) => "undated".into(),
        }
    }
}

pub fn window_line(w: &TimeWindow) -> String {
    format!(
        "Question time reference: \"{}\" = {} to {}.",
        w.phrase, w.from, w.to
    )
}

pub fn age(days: i64) -> String {
    match days {
        0 => "the question date".into(),
        1 => "1 day before the question".into(),
        n if n > 1 => format!("{n} days before the question"),
        n => format!("{} days after the question", -n),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FactGroup {
    pub subject: String,
    pub predicate: String,
    pub lines: Vec<FactLine>,
}

impl FactGroup {
    pub fn changed(&self) -> bool {
        self.lines
            .iter()
            .any(|l| l.status == FactStatus::Superseded)
    }

    pub fn render(&self) -> String {
        self.render_newest(GROUP_LINES)
    }

    pub fn render_newest(&self, limit: usize) -> String {
        let shown = self.shown(limit);
        let omitted = self.lines.len() - shown.len();
        let line = |l: &FactLine| format!("[{}] {}", l.date_label(), l.text);
        if self.lines.len() == 1 {
            return format!("- {}", line(&self.lines[0]));
        }
        let attribute = self.predicate.replace('_', " ");
        let header = if self.changed() {
            let current: Vec<&FactLine> = self
                .lines
                .iter()
                .filter(|l| l.status != FactStatus::Superseded)
                .collect();
            match current.as_slice() {
                [c] => format!(
                    "- {} / {attribute}: current value {} (since {}); {} earlier value(s):",
                    self.subject,
                    c.value,
                    c.valid_from
                        .map_or_else(|| "unknown".into(), |d| d.to_string()),
                    self.lines.len() - 1
                ),
                _ => format!(
                    "- {} / {attribute}: {} values over time:",
                    self.subject,
                    self.lines.len()
                ),
            }
        } else {
            format!(
                "- {} / {attribute}: {} entries:",
                self.subject,
                self.lines.len()
            )
        };
        let mut out = vec![header];
        if omitted > 0 {
            out.push(format!("  ({omitted} older not shown)"));
        }
        out.extend(shown.iter().map(|l| format!("  {}", line(l))));
        out.join("\n")
    }
}

impl FactGroup {
    fn shown(&self, limit: usize) -> &[FactLine] {
        &self.lines[self.lines.len().saturating_sub(limit.clamp(1, GROUP_LINES))..]
    }
}

pub fn group_lines(lines: Vec<FactLine>) -> Vec<FactGroup> {
    let mut groups: BTreeMap<(String, String), Vec<FactLine>> = BTreeMap::new();
    for l in lines {
        groups
            .entry((l.subject.clone(), l.predicate.clone()))
            .or_default()
            .push(l);
    }
    groups
        .into_iter()
        .map(|((subject, predicate), mut lines)| {
            lines.sort_by(|a, b| {
                a.valid_from
                    .cmp(&b.valid_from)
                    .then_with(|| a.valid_to.is_none().cmp(&b.valid_to.is_none()))
                    .then_with(|| a.id.cmp(&b.id))
            });
            FactGroup {
                subject,
                predicate,
                lines,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FactsBlock {
    pub text: String,
    pub tokens: usize,
    pub fact_ids: Vec<String>,
    pub turns: BTreeSet<String>,
    pub groups: usize,
}

pub fn assemble(ranked: &[FactGroup], budget: usize, tokenizer: &dyn Tokenizer) -> FactsBlock {
    let mut parts: Vec<String> = vec![FACTS_HEADER.to_owned()];
    let mut used = tokenizer.count(FACTS_HEADER);
    let mut block = FactsBlock::default();
    for g in ranked {
        let fit = (1..=g.lines.len().min(GROUP_LINES))
            .rev()
            .find_map(|limit| {
                let text = g.render_newest(limit);
                let cost = tokenizer.count(&text) + 1;
                (used + cost <= budget).then_some((limit, text, cost))
            });
        let Some((limit, text, cost)) = fit else {
            continue;
        };
        used += cost;
        parts.push(text);
        block.groups += 1;
        for l in g.shown(limit) {
            block.fact_ids.push(l.id.clone());
            block.turns.extend(l.turns.iter().cloned());
        }
    }
    if block.groups == 0 {
        return FactsBlock::default();
    }
    block.text = parts.join("\n");
    block.tokens = tokenizer.count(&block.text);
    block
}

pub fn assemble_grounded(
    ranked: &[FactGroup],
    other: impl Fn(&FactGroup) -> bool,
    other_heading: &str,
    budget: usize,
    tokenizer: &dyn Tokenizer,
) -> FactsBlock {
    let mut asked_parts: Vec<String> = Vec::new();
    let mut other_parts: Vec<String> = Vec::new();
    let mut used = tokenizer.count(FACTS_HEADER) + tokenizer.count(other_heading) + 1;
    let mut block = FactsBlock::default();
    for g in ranked {
        let fit = (1..=g.lines.len().min(GROUP_LINES))
            .rev()
            .find_map(|limit| {
                let text = g.render_newest(limit);
                let cost = tokenizer.count(&text) + 1;
                (used + cost <= budget).then_some((limit, text, cost))
            });
        let Some((limit, text, cost)) = fit else {
            continue;
        };
        used += cost;
        if other(g) {
            other_parts.push(text);
        } else {
            asked_parts.push(text);
        }
        block.groups += 1;
        for l in g.shown(limit) {
            block.fact_ids.push(l.id.clone());
            block.turns.extend(l.turns.iter().cloned());
        }
    }
    if block.groups == 0 {
        return FactsBlock::default();
    }
    let mut parts = vec![FACTS_HEADER.to_owned()];
    parts.extend(asked_parts);
    if !other_parts.is_empty() {
        parts.push(other_heading.to_owned());
        parts.extend(other_parts);
    }
    block.text = parts.join("\n");
    block.tokens = tokenizer.count(&block.text);
    block
}

pub fn grounding_line(g: &Grounding) -> String {
    format!(
        "The question asks about {asked}. Facts and excerpts about {others} are not about {asked}.",
        asked = g.asked_label(),
        others = g.others_label()
    )
}

pub fn other_heading(g: &Grounding) -> String {
    format!(
        "Facts about {}, not about {}:",
        g.others_label(),
        g.asked_label()
    )
}

pub const SUMMARIES_HEADER: &str = "Session summaries (most relevant sessions, oldest first):";

#[derive(Clone, Debug, PartialEq)]
pub struct SummaryLine {
    pub session: String,
    pub date: Option<NaiveDate>,
    pub text: String,
}

impl SummaryLine {
    pub fn render(&self) -> String {
        match self.date {
            Some(d) => format!("- [{d}] {}", self.text),
            None => format!("- [date unknown] {}", self.text),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SummariesBlock {
    pub text: String,
    pub tokens: usize,
    pub sessions: Vec<String>,
}

pub fn assemble_summaries(
    lines: &[SummaryLine],
    ranked: &[usize],
    budget: usize,
    tokenizer: &dyn Tokenizer,
) -> SummariesBlock {
    let mut used = tokenizer.count(SUMMARIES_HEADER);
    let mut taken: Vec<usize> = Vec::new();
    for &i in ranked {
        let cost = tokenizer.count(&lines[i].render()) + 1;
        if used + cost <= budget {
            used += cost;
            taken.push(i);
        }
    }
    if taken.is_empty() {
        return SummariesBlock::default();
    }
    taken.sort_by(|a, b| lines[*a].date.cmp(&lines[*b].date).then_with(|| a.cmp(b)));
    let mut parts = vec![SUMMARIES_HEADER.to_owned()];
    parts.extend(taken.iter().map(|&i| lines[i].render()));
    let text = parts.join("\n");
    SummariesBlock {
        tokens: tokenizer.count(&text),
        text,
        sessions: taken.iter().map(|&i| lines[i].session.clone()).collect(),
    }
}

const NOT_ENTITIES: &[&str] = &[
    "the",
    "a",
    "an",
    "and",
    "or",
    "but",
    "if",
    "then",
    "this",
    "that",
    "these",
    "those",
    "she",
    "he",
    "they",
    "her",
    "his",
    "their",
    "it",
    "its",
    "we",
    "our",
    "you",
    "your",
    "i",
    "my",
    "user",
    "assistant",
    "after",
    "before",
    "during",
    "while",
    "when",
    "what",
    "which",
    "who",
    "also",
    "both",
    "some",
    "many",
    "one",
    "two",
    "three",
    "last",
    "next",
    "first",
    "new",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "today",
    "yesterday",
    "tomorrow",
    "mr",
    "mrs",
    "ms",
    "dr",
];

pub fn named_entities(text: &str, people: &[String]) -> BTreeSet<String> {
    let people: BTreeSet<String> = people
        .iter()
        .flat_map(|p| p.split_whitespace().map(str::to_lowercase))
        .collect();
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .map(|w| w.trim_end_matches("'s").trim_matches('\''))
        .filter(|w| w.chars().count() >= 3 && w.chars().next().is_some_and(char::is_uppercase))
        .map(str::to_lowercase)
        .filter(|w| !NOT_ENTITIES.contains(&w.as_str()) && !people.contains(w))
        .collect()
}

pub const EXPAND_SEEDS: usize = 5;

pub fn expansion(
    lines: &[FactLine],
    fused: &[String],
    order: &[String],
    people: &[String],
) -> Vec<String> {
    let by_id: HashMap<&str, &FactLine> = lines.iter().map(|l| (l.id.as_str(), l)).collect();
    let seeds: Vec<&FactLine> = fused
        .iter()
        .take(EXPAND_SEEDS)
        .filter_map(|id| by_id.get(id.as_str()).copied())
        .collect();
    let entities: BTreeSet<String> = seeds
        .iter()
        .flat_map(|l| named_entities(&format!("{} {}", l.value, l.text), people))
        .collect();
    let occasions: BTreeSet<(&str, NaiveDate)> = seeds
        .iter()
        .filter_map(|l| Some((l.subject.as_str(), l.valid_from?)))
        .collect();
    let seed_ids: BTreeSet<&str> = seeds.iter().map(|l| l.id.as_str()).collect();
    order
        .iter()
        .filter(|id| !seed_ids.contains(id.as_str()))
        .filter(|id| {
            by_id.get(id.as_str()).is_some_and(|l| {
                l.valid_from
                    .is_some_and(|d| occasions.contains(&(l.subject.as_str(), d)))
                    || !named_entities(&format!("{} {}", l.value, l.text), people)
                        .is_disjoint(&entities)
            })
        })
        .cloned()
        .collect()
}

pub fn rank_groups(groups: Vec<FactGroup>, fused: &[String]) -> Vec<FactGroup> {
    let rank: HashMap<&str, usize> = fused
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut keyed: Vec<(usize, FactGroup)> = groups
        .into_iter()
        .map(|g| {
            let best = g
                .lines
                .iter()
                .filter_map(|l| rank.get(l.id.as_str()).copied())
                .min()
                .unwrap_or(usize::MAX);
            (best, g)
        })
        .collect();
    keyed.sort_by_key(|(r, _)| *r);
    keyed.into_iter().map(|(_, g)| g).collect()
}

pub fn other_fact_ids(lines: &[FactLine], grounding: &Grounding) -> BTreeSet<String> {
    lines
        .iter()
        .filter(|line| {
            grounding.about(&line.subject) == About::Other
                && grounding.about(&line.text) != About::Asked
        })
        .map(|line| line.id.clone())
        .collect()
}

pub fn individual_groups(lines: Vec<FactLine>, order: &[String]) -> Vec<FactGroup> {
    let mut by_id: HashMap<_, _> = lines.into_iter().map(|l| (l.id.clone(), l)).collect();
    let mut seen = BTreeSet::new();
    order
        .iter()
        .filter_map(|id| {
            let l = by_id.remove(id)?;
            let key = (
                l.subject.to_lowercase(),
                l.predicate.clone(),
                l.value.to_lowercase(),
                l.valid_from,
                l.valid_to,
                format!("{:?}", l.status),
            );
            if !seen.insert(key) {
                return None;
            }
            Some(FactGroup {
                subject: l.subject.clone(),
                predicate: l.predicate.clone(),
                lines: vec![l],
            })
        })
        .collect()
}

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
    use keep_providers::ApproxTokenizer;

    fn d(s: &str) -> Option<NaiveDate> {
        Some(s.parse().unwrap())
    }

    fn line(id: &str, pred: &str, value: &str, text: &str) -> FactLine {
        FactLine {
            id: id.into(),
            subject: "user".into(),
            predicate: pred.into(),
            value: value.into(),
            text: text.into(),
            valid_from: None,
            valid_to: None,
            basis: TimeBasis::Explicit,
            status: FactStatus::Active,
            turns: vec![format!("t-{id}")],
            age_days: None,
        }
    }

    #[test]
    fn changed_values_show_the_current_one_and_dated_history() {
        let mut old = line(
            "a",
            "gym_class_time",
            "7 pm",
            "The user's gym class is at 7 pm.",
        );
        old.valid_from = d("2023-03-01");
        old.valid_to = d("2023-05-10");
        old.status = FactStatus::Superseded;
        old.basis = TimeBasis::Observed;
        let mut new = line(
            "b",
            "gym_class_time",
            "6 pm",
            "The user's gym class moved to 6 pm.",
        );
        new.valid_from = d("2023-05-10");
        new.basis = TimeBasis::Observed;
        let groups = group_lines(vec![new, old]);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].render(),
            "- user / gym class time: current value 6 pm (since 2023-05-10); 1 earlier value(s):\n  \
             [2023-03-01 until 2023-05-10, superseded] The user's gym class is at 7 pm.\n  \
             [as of 2023-05-10] The user's gym class moved to 6 pm."
        );
    }

    #[test]
    fn temporal_lines_show_their_age_at_the_question() {
        let mut l = line(
            "a",
            "met",
            "Emma @ 2023-04-11",
            "On 2023-04-11 the user met Emma.",
        );
        l.valid_from = d("2023-04-11");
        l.age_days = Some(9);
        assert_eq!(
            group_lines(vec![l])[0].render(),
            "- [2023-04-11, 9 days before the question] On 2023-04-11 the user met Emma."
        );
        assert_eq!(age(1), "1 day before the question");
        assert_eq!(age(0), "the question date");
    }

    #[test]
    fn events_are_counted_and_dated() {
        let mut a = line(
            "a",
            "bought_item",
            "lens @ 2023-05-02",
            "On 2023-05-02 the user bought a lens.",
        );
        a.valid_from = d("2023-05-02");
        let mut b = line(
            "b",
            "bought_item",
            "tripod @ 2023-04-01",
            "On 2023-04-01 the user bought a tripod.",
        );
        b.valid_from = d("2023-04-01");
        let single = line("c", "home_city", "Lisbon", "The user lives in Lisbon.");
        let groups = group_lines(vec![a, b, single]);
        assert_eq!(
            groups[0].render(),
            "- user / bought item: 2 entries:\n  \
             [2023-04-01] On 2023-04-01 the user bought a tripod.\n  \
             [2023-05-02] On 2023-05-02 the user bought a lens."
        );
        assert_eq!(groups[1].render(), "- [undated] The user lives in Lisbon.");
    }

    #[test]
    fn assembly_takes_whole_groups_in_rank_order_within_budget() {
        let groups = group_lines(vec![
            line("a", "pet", "cat", "The user has a cat named Mo."),
            line("b", "job_title", "nurse", "The user works as a nurse."),
        ]);
        let ranked = rank_groups(groups, &["b".into(), "a".into()]);
        assert_eq!(ranked[0].predicate, "job_title");
        let tok = ApproxTokenizer;
        let all = assemble(&ranked, 10_000, &tok);
        assert_eq!(all.groups, 2);
        assert!(all.text.starts_with(FACTS_HEADER));
        assert_eq!(all.fact_ids, vec!["b", "a"]);
        assert!(all.turns.contains("t-a") && all.turns.contains("t-b"));
        assert!(all.tokens <= 10_000);
        let one = tok.count(FACTS_HEADER) + tok.count(&ranked[0].render()) + 1;
        let cut = assemble(&ranked, one, &tok);
        assert_eq!(cut.fact_ids, vec!["b"]);
        assert!(cut.tokens <= one);
        assert_eq!(assemble(&ranked, 5, &tok), FactsBlock::default());
    }

    fn person(id: &str, subject: &str, pred: &str, text: &str) -> FactLine {
        FactLine {
            subject: subject.into(),
            ..line(id, pred, text, text)
        }
    }

    #[test]
    fn grounded_facts_set_other_people_apart_under_their_heading() {
        let people = vec!["Ilse".to_string(), "Bram".to_string()];
        let g = Grounding::of("What does Ilse paint?", &people).unwrap();
        assert_eq!(
            grounding_line(&g),
            "The question asks about Ilse. Facts and excerpts about Bram are not about Ilse."
        );
        let groups = group_lines(vec![
            person("b", "Bram", "paints", "Bram paints sunsets."),
            person("i", "Ilse", "paints", "Ilse paints forests."),
        ]);
        let ranked = rank_groups(groups, &["b".into(), "i".into()]);
        let heading = other_heading(&g);
        let block = assemble_grounded(
            &ranked,
            |grp| {
                grp.lines
                    .iter()
                    .all(|l| g.about(&l.subject) == About::Other)
            },
            &heading,
            1_000,
            &ApproxTokenizer,
        );
        let lines: Vec<&str> = block.text.lines().collect();
        assert_eq!(lines[0], FACTS_HEADER);
        assert!(lines[1].contains("Ilse paints forests."), "{lines:?}");
        assert_eq!(lines[2], "Facts about Bram, not about Ilse:");
        assert!(lines[3].contains("Bram paints sunsets."), "{lines:?}");
        assert_eq!(block.groups, 2);

        let only_ilse = rank_groups(
            group_lines(vec![person("i", "Ilse", "paints", "Ilse paints forests.")]),
            &["i".into()],
        );
        let block = assemble_grounded(&only_ilse, |_| false, &heading, 1_000, &ApproxTokenizer);
        assert!(!block.text.contains(&heading));
        let plain = assemble(&only_ilse, 1_000, &ApproxTokenizer);
        let tight = assemble_grounded(
            &only_ilse,
            |_| false,
            &heading,
            plain.tokens,
            &ApproxTokenizer,
        );
        assert_eq!(tight, FactsBlock::default());
    }

    #[test]
    fn expansion_adds_facts_sharing_an_entity_or_occasion_with_the_seeds() {
        let people = vec!["Ilse".to_string(), "Bram".to_string()];
        assert_eq!(
            named_entities(
                "On Monday Ilse and Bram's dog Pixel went to Lisbon. The end.",
                &people
            ),
            ["lisbon", "pixel"].into_iter().map(String::from).collect()
        );
        let mut seed = person("s", "Ilse", "trip", "Ilse went to Lisbon.");
        seed.valid_from = d("2023-06-01");
        let same_place = person("p", "Bram", "moved", "Bram once lived in Lisbon.");
        let mut same_day = person("o", "Ilse", "bought", "Ilse bought a hat.");
        same_day.valid_from = d("2023-06-01");
        let mut other_day = person("x", "Ilse", "bought", "Ilse bought shoes.");
        other_day.valid_from = d("2023-06-02");
        let unrelated = person("u", "Bram", "likes", "Bram likes Porto.");
        let lines = vec![seed, same_place, same_day, other_day, unrelated];
        let fused = vec!["s".to_string()];
        let order: Vec<String> = ["u", "x", "o", "s", "p"].map(String::from).to_vec();
        assert_eq!(expansion(&lines, &fused, &order, &people), ["o", "p"]);
        assert!(expansion(&lines, &[], &order, &people).is_empty());
    }

    #[test]
    fn summaries_fill_in_rank_order_and_show_oldest_first() {
        let s = |session: &str, date: &str, text: &str| SummaryLine {
            session: session.into(),
            date: d(date),
            text: text.into(),
        };
        let lines = vec![
            s("a", "2023-01-01", "Ilse started painting."),
            s("b", "2023-03-01", "Bram moved to Lisbon."),
            s("c", "2023-02-01", &"Ilse travelled. ".repeat(80)),
        ];
        let undated = SummaryLine {
            date: None,
            ..lines[0].clone()
        };
        assert_eq!(undated.render(), "- [date unknown] Ilse started painting.");
        let block = assemble_summaries(&lines, &[1, 2, 0], 60, &ApproxTokenizer);
        assert_eq!(block.sessions, ["a", "b"]);
        assert_eq!(
            block.text,
            format!(
                "{SUMMARIES_HEADER}\n- [2023-01-01] Ilse started painting.\n- [2023-03-01] Bram moved to Lisbon."
            )
        );
        assert!(block.tokens <= 60);
        assert_eq!(
            assemble_summaries(&lines, &[0], 5, &ApproxTokenizer),
            SummariesBlock::default()
        );
    }

    fn activity(id: &str, value: &str) -> FactLine {
        person(id, "Mira", "activity", value)
    }

    #[test]
    fn relevant_old_fact_is_kept_instead_of_newest_in_group() {
        let old = activity("old", "studied pottery");
        let recent = activity("recent", "visited a park");
        let duplicate = activity("duplicate", "studied pottery");
        let groups = individual_groups(
            vec![recent, duplicate, old],
            &["old".into(), "duplicate".into(), "recent".into()],
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].lines[0].id, "old");
    }

    fn couple() -> Vec<String> {
        vec!["Caroline".into(), "Melanie".into()]
    }

    #[test]
    fn names_and_possessives_are_taken_out() {
        assert_eq!(
            focus_query("What is Caroline's relationship status?", &couple()).as_deref(),
            Some("What is relationship status?")
        );
        assert_eq!(
            focus_query("When did Melanie and Caroline go camping?", &couple()).as_deref(),
            Some("When did and go camping?")
        );
        assert_eq!(
            focus_query("What did caroline\u{2019}s friends give her?", &couple()).as_deref(),
            Some("What did friends give her?")
        );
    }

    #[test]
    fn questions_without_names_or_content_are_kept() {
        assert_eq!(focus_query("What did I buy last week?", &couple()), None);
        assert_eq!(focus_query("What did I buy last week?", &[]), None);
        assert_eq!(focus_query("Who is Caroline?", &couple()), None);
        assert_eq!(focus_query("What did Carolinesque mean?", &couple()), None);
    }
}
