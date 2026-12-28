use serde::{Deserialize, Serialize};

#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl Scope {
    pub fn personal(user: impl Into<String>) -> Self {
        Self {
            user: Some(user.into()),
            project: None,
        }
    }

    pub fn force_personal(user: impl Into<String>) -> Self {
        Self {
            user: Some(user.into()),
            project: Some(String::new()),
        }
    }

    pub fn project(user: impl Into<String>, project: impl Into<String>) -> Self {
        Self {
            user: Some(user.into()),
            project: Some(project.into()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.user.is_none() && self.project.is_none()
    }
}

#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeDeleteRequest {
    pub scope: Scope,
    pub all_projects: bool,
    pub confirm: String,
}

impl ScopeDeleteRequest {
    pub fn new(scope: Scope, confirm: impl Into<String>) -> Self {
        Self {
            scope,
            all_projects: false,
            confirm: confirm.into(),
        }
    }

    pub fn all_projects(mut self, all_projects: bool) -> Self {
        self.all_projects = all_projects;
        self
    }
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedMemory {
    pub trees: usize,
    pub files: usize,
    pub revisions: usize,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedKnowledge {
    pub sources: usize,
    pub episodes: i64,
    pub chunks: i64,
    pub facts: i64,
    pub vectors_deleted: usize,
    pub vectors_deferred: usize,
}

#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeDeleteResult {
    pub scope: String,
    pub all_projects: bool,
    pub memory: DeletedMemory,
    pub knowledge: DeletedKnowledge,
}
