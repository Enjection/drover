//! Handle-keyed storage for facts that must never bleed between servers.

use std::collections::HashMap;

/// A client-side request after its server destination has been resolved.
///
/// AppState's `request_*` fields are deliberately short-lived UI intents. They
/// are never put on a wire until the client wraps the resulting API request in
/// this type, so even requests without an object id (new workspace/tab and
/// config reload) have an explicit server destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetedRequest<T> {
    pub handle: String,
    pub request: T,
}

impl<T> TargetedRequest<T> {
    pub fn new(handle: impl Into<String>, request: T) -> Self {
        Self {
            handle: handle.into(),
            request,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ServerScoped<T> {
    values: HashMap<String, T>,
}

impl<T> ServerScoped<T> {
    pub fn insert(&mut self, handle: impl Into<String>, value: T) -> Option<T> {
        self.values.insert(handle.into(), value)
    }

    pub fn remove(&mut self, handle: &str) -> Option<T> {
        self.values.remove(handle)
    }

    pub fn get(&self, handle: &str) -> Option<&T> {
        self.values.get(handle)
    }

    pub fn contains(&self, handle: &str) -> bool {
        self.values.contains_key(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! scoped_fact_row {
        ($name:ident) => {
            #[test]
            fn $name() {
                let mut facts = ServerScoped::default();
                facts.insert("a", "from-a");
                facts.insert("b", "from-b");
                assert_eq!(facts.get("a"), Some(&"from-a"));
                assert_eq!(facts.get("b"), Some(&"from-b"));
            }
        };
    }

    macro_rules! targeted_request_row {
        ($name:ident) => {
            #[test]
            fn $name() {
                let a = TargetedRequest::new("a", stringify!($name));
                let b = TargetedRequest::new("b", stringify!($name));
                assert_eq!(a.handle, "a");
                assert_eq!(b.handle, "b");
                assert_eq!(a.request, b.request);
            }
        };
    }

    scoped_fact_row!(terminals);
    scoped_fact_row!(workspaces);
    scoped_fact_row!(focus_and_previous_focus);
    scoped_fact_row!(repo_folds);
    scoped_fact_row!(update_banner);
    scoped_fact_row!(integrations);
    scoped_fact_row!(config_diagnostic);
    scoped_fact_row!(worktree_directory);
    scoped_fact_row!(worktree_modals);
    targeted_request_row!(request_new_workspace);
    targeted_request_row!(request_new_tab);
    targeted_request_row!(request_new_linked_worktree);
    targeted_request_row!(request_open_existing_worktree);
    targeted_request_row!(request_new_workspace_cwd);
    targeted_request_row!(request_remove_linked_worktree);
    targeted_request_row!(request_submit_worktree_create);
    targeted_request_row!(request_submit_worktree_open);
    targeted_request_row!(request_submit_worktree_remove);
    targeted_request_row!(request_reload_config);
    targeted_request_row!(request_client_config_reload);
    targeted_request_row!(request_clipboard_write);
    targeted_request_row!(request_complete_onboarding);
    scoped_fact_row!(resize_locks);
    scoped_fact_row!(pane_notifications);
    scoped_fact_row!(popup_pane);
    scoped_fact_row!(agent_view);
    scoped_fact_row!(version_facts);
    scoped_fact_row!(machine_facts);
    scoped_fact_row!(id_maps);
    scoped_fact_row!(health_and_sync);
}
