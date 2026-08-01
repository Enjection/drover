use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::common::AgentStatus;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceCreateParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub focus: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceRenameParams {
    pub workspace_id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceSetColorParams {
    pub workspace_id: String,
    /// Palette slot name, or `None` to clear the accent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceMoveParams {
    pub workspace_id: String,
    pub insert_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceReportMetadataParams {
    pub workspace_id: String,
    pub source: String,
    #[schemars(schema_with = "super::common::metadata_token_patch_schema")]
    pub tokens: HashMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 86_400_000))]
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    pub number: usize,
    pub label: String,
    /// User-supplied name, distinct from the effective automatic label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    pub focused: bool,
    pub pane_count: usize,
    pub tab_count: usize,
    pub active_tab_id: String,
    pub agent_status: AgentStatus,
    /// Accent colour slot, as a palette name rather than a literal colour.
    ///
    /// Server-owned so it survives a restart and every client agrees: the
    /// common case is one user across several servers, not several users on
    /// one. A client drawing its own chrome has no other way to learn it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[schemars(schema_with = "super::common::metadata_token_values_schema")]
    pub tokens: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorkspaceWorktreeInfo>,
    /// Git facts about the workspace's repository, when it is in one.
    ///
    /// Absent for workspaces outside a repository, and absent for facts the
    /// server has not been asked to compute — see `WorkspaceGitInfo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<WorkspaceGitInfo>,
    /// The workspace's current working directory.
    ///
    /// This is the *live* directory — it follows a shell that has `cd`-ed —
    /// resolved from the workspace's first tab, not the directory the workspace
    /// was created in. Clients cannot derive this reliably themselves: pane
    /// listings do not mark which pane is a tab's root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Git state of a workspace's repository.
///
/// `ahead`/`behind` are `None` rather than `0` when they have not been
/// computed. The server only refreshes upstream counts when some client has
/// declared interest in them, so "not computed" and "in sync" are genuinely
/// different states and must not collapse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceGitInfo {
    /// Current branch name, when the repository is on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commits ahead of the branch's upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    /// Commits behind the branch's upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
}

impl WorkspaceGitInfo {
    /// Builds the git block, returning `None` when nothing is known so the
    /// field is omitted entirely rather than serialized as an empty object.
    pub fn new(branch: Option<String>, ahead_behind: Option<(usize, usize)>) -> Option<Self> {
        if branch.is_none() && ahead_behind.is_none() {
            return None;
        }
        Some(Self {
            branch,
            ahead: ahead_behind.map(|(ahead, _)| ahead),
            behind: ahead_behind.map(|(_, behind)| behind),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceWorktreeInfo {
    pub repo_key: String,
    pub repo_name: String,
    pub repo_root: String,
    pub checkout_path: String,
    pub is_linked_worktree: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_block_is_absent_when_nothing_is_known() {
        assert_eq!(WorkspaceGitInfo::new(None, None), None);
    }

    #[test]
    fn branch_alone_still_produces_a_block() {
        let git = WorkspaceGitInfo::new(Some("main".into()), None)
            .expect("a known branch is worth reporting");
        assert_eq!(git.branch.as_deref(), Some("main"));
        assert_eq!(git.ahead, None);
        assert_eq!(git.behind, None);
    }

    /// "not computed" and "in sync" must not collapse: a client that sees
    /// `ahead: 0` has been told the branch is level with upstream, whereas
    /// absence means the server was never asked to find out.
    #[test]
    fn in_sync_is_distinguishable_from_not_computed() {
        let not_computed =
            WorkspaceGitInfo::new(Some("main".into()), None).expect("branch is known");
        let in_sync =
            WorkspaceGitInfo::new(Some("main".into()), Some((0, 0))).expect("branch is known");

        assert_eq!(not_computed.ahead, None);
        assert_eq!(in_sync.ahead, Some(0));
        assert_ne!(not_computed, in_sync);

        let not_computed = serde_json::to_value(&not_computed).unwrap();
        let in_sync = serde_json::to_value(&in_sync).unwrap();
        assert!(
            not_computed.get("ahead").is_none(),
            "uncomputed counts must be omitted, not serialized as zero: {not_computed}"
        );
        assert_eq!(in_sync.get("ahead").and_then(|v| v.as_u64()), Some(0));
    }

    #[test]
    fn ahead_and_behind_keep_their_order() {
        let git =
            WorkspaceGitInfo::new(Some("main".into()), Some((3, 7))).expect("branch is known");
        assert_eq!(git.ahead, Some(3));
        assert_eq!(git.behind, Some(7));
    }
}
