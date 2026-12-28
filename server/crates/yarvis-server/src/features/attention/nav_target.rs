//! Where clicking an attention item lands, and the checks on a target an
//! agent hands in.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yarvis_forge::types::pr::PrRef;

/// `attention_items.nav_target`, in the shape the web UI and the native apps
/// decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum AttentionNavTarget {
    #[serde(rename_all = "camelCase")]
    WorkspaceClaude {
        workspace_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Workspace {
        workspace_id: String,
    },
    /// A terminal tab, by its PTY id. Carries the workspace when the session
    /// belongs to one, so the client can open it before focusing the tab.
    #[serde(rename_all = "camelCase")]
    Terminal {
        session_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
    },
    /// A chat, or Omni Chat when there is no session to open.
    #[serde(rename_all = "camelCase")]
    Chat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Pr {
        owner: String,
        repo: String,
        number: i64,
    },
    #[serde(rename_all = "camelCase")]
    AzurePr {
        org: String,
        project: String,
        repo: String,
        pr_id: i64,
    },
    #[serde(rename_all = "camelCase")]
    Issue {
        provider: String,
        source_key: String,
        external_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Task {
        task_id: String,
    },
    HeadsDown,
    Artifact {
        id: String,
    },
    #[serde(rename_all = "camelCase")]
    ReviewWorkspace {
        workspace_id: String,
        pr_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<ReviewWorkspaceTab>,
    },
    /// A factory run, on the Factory page.
    #[serde(rename_all = "camelCase")]
    Factory {
        run_id: String,
    },
    /// A report on the Reflect page.
    #[serde(rename_all = "camelCase")]
    VerificationReport {
        report_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewWorkspaceTab {
    Verification,
    SinceReview,
}

impl AttentionNavTarget {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a nav target always serializes")
    }

    /// Parses and checks a target an agent handed in. The error names what was
    /// wrong.
    pub fn from_agent(value: Value) -> Result<Self, String> {
        let target: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        target.validate()?;
        Ok(target)
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::WorkspaceClaude { workspace_id } | Self::Workspace { workspace_id } => {
                uuid("workspaceId", workspace_id)
            }
            Self::Terminal {
                session_key,
                workspace_id,
            } => {
                bounded("sessionKey", session_key, 256)?;
                workspace_id
                    .as_deref()
                    .map_or(Ok(()), |id| uuid("workspaceId", id))
            }
            Self::Chat { session_id } => session_id
                .as_deref()
                .map_or(Ok(()), |id| uuid("sessionId", id)),
            Self::Pr {
                owner,
                repo,
                number,
            } => {
                name("owner", owner)?;
                name("repo", repo)?;
                positive("number", *number)
            }
            Self::AzurePr {
                org,
                project,
                repo,
                pr_id,
            } => {
                name("org", org)?;
                name("project", project)?;
                name("repo", repo)?;
                positive("prId", *pr_id)
            }
            Self::Issue {
                provider,
                source_key,
                external_id,
            } => {
                name("provider", provider)?;
                name("sourceKey", source_key)?;
                name("externalId", external_id)
            }
            Self::Task { task_id } => uuid("taskId", task_id),
            Self::HeadsDown => Ok(()),
            Self::Artifact { id } => uuid("id", id),
            Self::ReviewWorkspace {
                workspace_id,
                pr_id,
                ..
            } => {
                uuid("workspaceId", workspace_id)?;
                uuid("prId", pr_id)
            }
            Self::Factory { run_id } => uuid("runId", run_id),
            Self::VerificationReport { report_id } => uuid("reportId", report_id),
        }
    }
}

fn bounded(field: &str, value: &str, max: usize) -> Result<(), String> {
    let len = value.chars().count();
    if len == 0 || len > max {
        return Err(format!("{field} must be 1 to {max} characters"));
    }
    Ok(())
}

fn name(field: &str, value: &str) -> Result<(), String> {
    bounded(field, value, 200)
}

fn positive(field: &str, value: i64) -> Result<(), String> {
    if value <= 0 {
        return Err(format!("{field} must be a positive integer"));
    }
    Ok(())
}

fn uuid(field: &str, value: &str) -> Result<(), String> {
    if is_rfc_uuid(value) {
        Ok(())
    } else {
        Err(format!("{field} must be a uuid"))
    }
}

/// zod's `.uuid()`: version 1 to 8 and the RFC variant, or the nil and max
/// ids. Stricter than [`crate::features::is_uuid`], which matches by shape.
pub fn is_rfc_uuid(value: &str) -> bool {
    if value == "00000000-0000-0000-0000-000000000000"
        || value.eq_ignore_ascii_case("ffffffff-ffff-ffff-ffff-ffffffffffff")
    {
        return true;
    }
    let bytes = value.as_bytes();
    crate::features::is_uuid(value)
        && matches!(bytes[14], b'1'..=b'8')
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

/// A workspace's pinned Claude session keeps the `workspace-claude` target,
/// which the clients already know how to focus. Any other session is a
/// specific terminal tab, carrying its workspace when it has one.
pub fn nav_target_for(session_key: &str, workspace_id: Option<&str>) -> AttentionNavTarget {
    if let Some(workspace_id) = workspace_id
        && session_key == format!("ws-claude:{workspace_id}")
    {
        return AttentionNavTarget::WorkspaceClaude {
            workspace_id: workspace_id.to_string(),
        };
    }
    AttentionNavTarget::Terminal {
        session_key: session_key.to_string(),
        workspace_id: workspace_id.map(str::to_string),
    }
}

/// Opens a pull request on the PRs tab, whichever provider it is on.
pub fn pr_nav_target(pr: &PrRef) -> AttentionNavTarget {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => AttentionNavTarget::Pr {
            owner: owner.clone(),
            repo: repo.clone(),
            number: *number,
        },
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => AttentionNavTarget::AzurePr {
            org: org.clone(),
            project: project.clone(),
            repo: repo.clone(),
            pr_id: *pr_id,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const WS: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn a_workspaces_pinned_session_targets_the_workspace_claude_tab() {
        assert_eq!(
            nav_target_for(&format!("ws-claude:{WS}"), Some(WS)).to_value(),
            json!({ "type": "workspace-claude", "workspaceId": WS })
        );
    }

    #[test]
    fn any_other_session_targets_its_terminal_tab() {
        assert_eq!(
            nav_target_for(&format!("ws:{WS}/t2"), Some(WS)).to_value(),
            json!({ "type": "terminal", "sessionKey": format!("ws:{WS}/t2"), "workspaceId": WS })
        );
        assert_eq!(
            nav_target_for("term-1", None).to_value(),
            json!({ "type": "terminal", "sessionKey": "term-1" })
        );
    }

    #[test]
    fn a_pr_target_follows_its_provider() {
        let github = PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        };
        assert_eq!(
            pr_nav_target(&github).to_value(),
            json!({ "type": "pr", "owner": "o", "repo": "r", "number": 7 })
        );
        let azure = PrRef::Azure {
            org: "a".into(),
            project: "p".into(),
            repo: "r".into(),
            pr_id: 3,
        };
        assert_eq!(
            pr_nav_target(&azure).to_value(),
            json!({ "type": "azure-pr", "org": "a", "project": "p", "repo": "r", "prId": 3 })
        );
    }

    #[test]
    fn an_agents_target_is_checked() {
        assert!(
            AttentionNavTarget::from_agent(json!({ "type": "workspace", "workspaceId": WS }))
                .is_ok()
        );
        assert!(AttentionNavTarget::from_agent(json!({ "type": "heads-down" })).is_ok());
        for bad in [
            json!({ "type": "workspace", "workspaceId": "not-a-uuid" }),
            json!({ "type": "workspace", "workspaceId": WS, "extra": 1 }),
            json!({ "type": "pr", "owner": "o", "repo": "r", "number": 0 }),
            json!({ "type": "pr", "owner": "", "repo": "r", "number": 1 }),
            json!({ "type": "nowhere" }),
            json!({ "type": "terminal", "sessionKey": "x".repeat(257) }),
            // Shape-valid but not an RFC uuid.
            json!({ "type": "task", "taskId": "11111111-1111-1111-1111-111111111111" }),
        ] {
            assert!(
                AttentionNavTarget::from_agent(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }
}
