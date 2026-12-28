use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Speaker(String),
    System,
}

impl Role {
    pub fn label(&self) -> &str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Speaker(name) => name,
            Role::System => "system",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    pub id: String,
    pub source_id: String,
    pub role: Role,
    pub occurred_at_raw: Option<String>,
    pub occurred_at: Option<DateTime<Utc>>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ValidTime {
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_to: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub valid: ValidTime,
    pub recorded_at: DateTime<Utc>,
    pub evidence: Vec<String>,
}

impl Fact {
    pub fn validate(&self) -> Result<(), String> {
        if self.evidence.is_empty() {
            return Err(format!("fact {} has no evidence", self.id));
        }
        if let (Some(from), Some(to)) = (self.valid.valid_from, self.valid.valid_to)
            && to < from
        {
            return Err(format!("fact {} ends before it starts", self.id));
        }
        Ok(())
    }
}
