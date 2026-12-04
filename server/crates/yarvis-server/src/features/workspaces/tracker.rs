//! Where a repo's tickets are filed. Ported from `sidecar/src/workspaces/tracker.ts`.
//!
//! `repos.pull_issues` only says whether the Issues tab shows the repo's GitHub
//! issues; this says which tracker the agent should file and move the repo's
//! tickets in, which for some repos is not GitHub at all.
//!
//! Azure Boards names a project and, optionally, an area path, but no org: every
//! Boards call goes to the one org URL configured in Settings, so an org stored
//! here could only disagree with it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider")]
pub enum RepoTracker {
    #[serde(rename = "github")]
    Github,
    #[serde(rename = "azure-boards", rename_all = "camelCase")]
    AzureBoards {
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        area_path: Option<String>,
    },
    #[serde(rename = "jira", rename_all = "camelCase")]
    Jira { project_key: String },
}

impl RepoTracker {
    /// Checks and normalizes a tracker from a request body, as the zod schema
    /// did: the area path and project key are trimmed, the project is not.
    pub fn validated(self) -> Result<Self, String> {
        match self {
            Self::Github => Ok(Self::Github),
            Self::AzureBoards { project, area_path } => {
                if !is_project_name(&project) {
                    return Err("tracker.project: invalid project".into());
                }
                let area_path = area_path
                    .map(|path| {
                        let trimmed = path.trim().to_string();
                        if is_area_path(&trimmed) {
                            Ok(trimmed)
                        } else {
                            Err("tracker.areaPath: invalid area path".to_string())
                        }
                    })
                    .transpose()?;
                Ok(Self::AzureBoards { project, area_path })
            }
            Self::Jira { project_key } => {
                let key = project_key.trim().to_string();
                if is_jira_project_key(&key) {
                    Ok(Self::Jira { project_key: key })
                } else {
                    Err("tracker.projectKey: invalid JIRA project key".into())
                }
            }
        }
    }
}

fn is_control(ch: char) -> bool {
    ch < ' ' || ch == '\x7f'
}

/// Azure project names can't contain `/`, `\` or control characters, and `..`
/// would traverse once interpolated into an API path. The name also lands in
/// the agent's brief, so a newline must not get through.
fn is_project_name(name: &str) -> bool {
    let len = name.chars().count();
    (1..=64).contains(&len)
        && !name
            .chars()
            .any(|ch| is_control(ch) || ch == '/' || ch == '\\')
        && !name.contains("..")
}

/// An area path uses `\` between levels ("Project\Team"), so only control
/// characters are refused. It is sent as a field value, never in a URL path.
fn is_area_path(path: &str) -> bool {
    let len = path.chars().count();
    (1..=256).contains(&len) && !path.chars().any(is_control)
}

fn is_jira_project_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    key.chars().count() <= 64
        && first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Result<RepoTracker, String> {
        serde_json::from_value::<RepoTracker>(value)
            .map_err(|e| e.to_string())?
            .validated()
    }

    #[test]
    fn reads_each_provider_and_trims_what_zod_trimmed() {
        assert_eq!(
            parse(json!({"provider": "github"})),
            Ok(RepoTracker::Github)
        );
        assert_eq!(
            parse(json!({"provider": "azure-boards", "project": "Web", "areaPath": " Web\\Team "})),
            Ok(RepoTracker::AzureBoards {
                project: "Web".into(),
                area_path: Some("Web\\Team".into())
            })
        );
        assert_eq!(
            parse(json!({"provider": "jira", "projectKey": " PROJ "})),
            Ok(RepoTracker::Jira {
                project_key: "PROJ".into()
            })
        );
    }

    #[test]
    fn refuses_a_missing_project_or_an_unsafe_one() {
        assert!(parse(json!({"provider": "azure-boards"})).is_err());
        assert!(parse(json!({"provider": "azure-boards", "project": "../x"})).is_err());
        assert!(parse(json!({"provider": "azure-boards", "project": "a/b"})).is_err());
        assert!(parse(json!({"provider": "jira", "projectKey": "1ABC"})).is_err());
        assert!(parse(json!({"provider": "trello"})).is_err());
    }

    #[test]
    fn serializes_as_the_sidecar_stored_it() {
        assert_eq!(
            serde_json::to_value(RepoTracker::AzureBoards {
                project: "Web".into(),
                area_path: None
            })
            .unwrap(),
            json!({"provider": "azure-boards", "project": "Web"})
        );
    }
}
