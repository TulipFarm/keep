use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeepPath {
    M,
    K0,
    K1,
    Mk0,
    Mk1,
    K2,
    Mk2,
    K3,
    Mk3,
}

impl KeepPath {
    pub fn uses_memory(self) -> bool {
        matches!(
            self,
            KeepPath::M | KeepPath::Mk0 | KeepPath::Mk1 | KeepPath::Mk2 | KeepPath::Mk3
        )
    }
    pub fn uses_knowledge(self) -> bool {
        !matches!(self, KeepPath::M)
    }
    pub fn uses_toc(self) -> bool {
        matches!(self, KeepPath::K1 | KeepPath::Mk1)
    }
    pub fn is_ranked(self) -> bool {
        matches!(
            self,
            KeepPath::K2 | KeepPath::Mk2 | KeepPath::K3 | KeepPath::Mk3
        )
    }
    pub fn uses_extracted_facts(self) -> bool {
        matches!(self, KeepPath::K3 | KeepPath::Mk3)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Representation {
    Raw,
    #[default]
    Structured,
    StructuredBullets,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Chunking {
    #[default]
    Turn,
    Session,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ArmKind {
    NoMemory,
    FullContext,
    RecentWindow {
        budget_tokens: usize,
    },
    Bm25 {
        budget_tokens: usize,
        top_k: usize,
    },
    Dense {
        budget_tokens: usize,
        top_k: usize,
    },
    NotesGrep {
        budget_tokens: usize,
    },
    FilesystemAgent {
        budget_tokens: usize,
        max_steps: usize,
    },
    OracleEvidence,
    Keep {
        path: KeepPath,
        #[serde(default)]
        representation: Representation,
    },
}

impl ArmKind {
    pub fn label(&self) -> &'static str {
        match self {
            ArmKind::NoMemory => "no-memory",
            ArmKind::FullContext => "full-context",
            ArmKind::RecentWindow { .. } => "recent-window",
            ArmKind::Bm25 { .. } => "bm25",
            ArmKind::Dense { .. } => "dense",
            ArmKind::NotesGrep { .. } => "notes-grep",
            ArmKind::FilesystemAgent { .. } => "filesystem-agent",
            ArmKind::OracleEvidence => "oracle-evidence",
            ArmKind::Keep { .. } => "keep",
        }
    }

    pub fn unavailable_reason(&self) -> Option<String> {
        match self {
            ArmKind::FilesystemAgent { .. } => {
                Some("the model-driven filesystem agent is not implemented yet".into())
            }
            _ => None,
        }
    }

    pub fn is_diagnostic(&self) -> bool {
        matches!(self, ArmKind::OracleEvidence)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArmSpec {
    pub name: String,
    #[serde(flatten)]
    pub kind: ArmKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temporal: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preferences: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assistant_route: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subjects: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summaries: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expand: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provenance: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relative_dates: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decompose: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fact_selection: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focus: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verbatim_first: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_prompt: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FactOptions {
    pub temporal: bool,
    pub preferences: bool,
    pub assistant_route: bool,
    pub subjects: bool,
    pub summaries: bool,
    pub expand: bool,
    pub provenance: bool,
    pub relative_dates: bool,
    pub decompose: bool,
    pub fact_selection: bool,
    pub focus: bool,
    pub verbatim_first: bool,
}

impl ArmSpec {
    pub fn new(name: impl Into<String>, kind: ArmKind) -> Self {
        Self {
            name: name.into(),
            kind,
            temporal: false,
            preferences: false,
            assistant_route: false,
            subjects: false,
            summaries: false,
            expand: false,
            provenance: false,
            relative_dates: false,
            decompose: false,
            fact_selection: false,
            focus: false,
            verbatim_first: false,
            answer_prompt: None,
        }
    }

    pub fn fact_options(&self) -> FactOptions {
        FactOptions {
            temporal: self.temporal,
            preferences: self.preferences,
            assistant_route: self.assistant_route,
            subjects: self.subjects,
            summaries: self.summaries,
            expand: self.expand,
            provenance: self.provenance,
            relative_dates: self.relative_dates,
            decompose: self.decompose,
            fact_selection: self.fact_selection,
            focus: self.focus,
            verbatim_first: self.verbatim_first,
        }
    }

    pub fn answer_prompt<'a>(&'a self, default: &'a str) -> &'a str {
        self.answer_prompt.as_deref().unwrap_or(default)
    }
}

pub fn keep_ablation_grid() -> Vec<ArmSpec> {
    let mut arms: Vec<ArmSpec> = [
        KeepPath::M,
        KeepPath::K0,
        KeepPath::K1,
        KeepPath::Mk0,
        KeepPath::Mk1,
    ]
    .into_iter()
    .map(|path| {
        ArmSpec::new(
            format!("keep-{}", format!("{path:?}").to_lowercase()),
            ArmKind::Keep {
                path,
                representation: Representation::Structured,
            },
        )
    })
    .collect();
    for representation in [Representation::Raw, Representation::StructuredBullets] {
        arms.push(ArmSpec::new(
            format!(
                "keep-m-{}",
                serde_json::to_value(representation)
                    .unwrap()
                    .as_str()
                    .unwrap()
            ),
            ArmKind::Keep {
                path: KeepPath::M,
                representation,
            },
        ));
    }
    arms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_round_trip_through_toml_and_every_keep_path_runs() {
        #[derive(Serialize, Deserialize)]
        struct Wrap {
            arms: Vec<ArmSpec>,
        }
        let text = r#"
[[arms]]
name = "bm25-2k"
kind = "bm25"
budget_tokens = 2000
top_k = 20

[[arms]]
name = "keep-mk1"
kind = "keep"
path = "mk1"
representation = "structured-bullets"
"#;
        let w: Wrap = toml::from_str(text).unwrap();
        assert_eq!(
            w.arms[0].kind,
            ArmKind::Bm25 {
                budget_tokens: 2000,
                top_k: 20
            }
        );
        let ArmKind::Keep {
            path,
            representation,
        } = w.arms[1].kind
        else {
            panic!("expected keep arm")
        };
        assert!(path.uses_memory() && path.uses_knowledge() && path.uses_toc());
        assert_eq!(representation, Representation::StructuredBullets);
        assert!(w.arms.iter().all(|a| a.kind.unavailable_reason().is_none()));
    }

    #[test]
    fn ablation_grid_covers_paths_and_representations() {
        let grid = keep_ablation_grid();
        let names: Vec<_> = grid.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "keep-m",
                "keep-k0",
                "keep-k1",
                "keep-mk0",
                "keep-mk1",
                "keep-m-raw",
                "keep-m-structured-bullets"
            ]
        );
    }
}
