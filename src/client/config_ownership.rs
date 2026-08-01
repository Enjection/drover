//! Ownership inventory for every field assigned by `App::apply_live_config`.
//!
//! Phase 2 consumes this table when applying the client's local configuration
//! to projected render state. Keeping it executable prevents a newly added
//! config assignment from silently inheriting the wrong machine's value.

#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Client,
    Server,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldOwnership {
    pub field: &'static str,
    pub owner: Ownership,
}

macro_rules! owned {
    ($field:literal, $owner:ident) => {
        FieldOwnership {
            field: $field,
            owner: Ownership::$owner,
        }
    };
}

/// The complete, mechanically checked population. Its count is derived with
/// `CONFIG_FIELD_OWNERSHIP.len()`; no estimated count is kept separately.
pub const CONFIG_FIELD_OWNERSHIP: &[FieldOwnership] = &[
    // Client process and presentation state.
    owned!("config_diagnostic_deadline", Client),
    owned!("loaded_host_cursor", Client),
    owned!("state.accent", Client),
    owned!("state.agent_panel_scroll", Client),
    owned!("state.agent_panel_sort", Client),
    owned!("state.confirm_close", Client),
    owned!("state.copy_on_select", Client),
    owned!("state.default_sidebar_width", Client),
    owned!("state.hide_tab_bar_when_single_tab", Client),
    owned!("state.keybinds", Client),
    owned!("state.mobile_width_threshold", Client),
    owned!("state.mouse_scroll_lines", Client),
    owned!("state.pane_borders", Client),
    owned!("state.pane_gaps", Client),
    owned!("state.prefix_code", Client),
    owned!("state.prefix_mods", Client),
    owned!("state.prompt_new_tab_name", Client),
    owned!("state.prompt_new_workspace_name", Client),
    owned!("state.redraw_on_focus_gained", Client),
    owned!("state.right_click_passthrough_modifiers", Client),
    owned!("state.show_agent_labels_on_pane_borders", Client),
    owned!("state.sidebar_agents", Client),
    owned!("state.sidebar_collapsed_mode", Client),
    owned!("state.sidebar_fold_glyphs", Client),
    owned!("state.sidebar_max_width", Client),
    owned!("state.sidebar_min_width", Client),
    owned!("state.sidebar_spaces", Client),
    owned!("state.sidebar_width", Client),
    owned!("state.switch_ascii_input_source_in_prefix", Client),
    owned!("state.theme_runtime", Client),
    owned!("state.toast_config", Client),
    // Runtime/session configuration remains on the selected server.
    owned!("next_agent_manifest_update_check", Server),
    owned!("next_auto_update_check", Server),
    owned!("persist_pane_history", Server),
    owned!("state.default_shell", Server),
    owned!("state.new_terminal_cwd", Server),
    owned!("state.pane_history_persistence", Server),
    owned!("state.pane_scrollback_limit_bytes", Server),
    owned!("state.shell_mode", Server),
    owned!("state.worktree_directory", Server),
    owned!("update_manifest_check_enabled", Server),
    owned!("update_version_check_enabled", Server),
    // These cross the runtime/client boundary: the client owns host behavior
    // and presentation, while the server still owns pane/runtime evidence or
    // originates the projected transient fact.
    owned!("state.cjk_ime_agent_filter_configured", Both),
    owned!("state.cjk_ime_agents", Both),
    owned!("state.cjk_ime_cursor_shape", Both),
    owned!("state.config_diagnostic", Both),
    owned!("state.host_cell_size", Both),
    owned!("state.kitty_graphics_enabled", Both),
    owned!("state.mouse_capture", Both),
    owned!("state.request_client_config_reload", Both),
    owned!("state.reveal_hidden_cursor_for_cjk_ime", Both),
    owned!("state.sound", Both),
    owned!("state.toast", Both),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTarget {
    ClientConfig,
    SelectedServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsOwnership {
    pub action: &'static str,
    pub target: SettingsTarget,
}

/// Settings is intentionally split: presentation and host preferences persist
/// in the client's config; runtime mutations and machine integration installs
/// target the currently selected server.
pub const SETTINGS_OWNERSHIP: &[SettingsOwnership] = &[
    SettingsOwnership {
        action: "theme",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "sound",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "toast_delivery",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "agent_border_labels",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "agent_panel_sort",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "switch_ascii_input_source_in_prefix",
        target: SettingsTarget::ClientConfig,
    },
    SettingsOwnership {
        action: "pane_history",
        target: SettingsTarget::SelectedServer,
    },
    SettingsOwnership {
        action: "install_recommended_integrations",
        target: SettingsTarget::SelectedServer,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn assigned_fields() -> BTreeSet<String> {
        let source = include_str!("../app/mod.rs");
        let body = source
            .split_once("fn apply_live_config")
            .expect("apply_live_config exists")
            .1
            .split_once("// Input routing for headless server mode")
            .expect("input-routing marker follows apply_live_config")
            .0;
        body.lines()
            .filter_map(|line| {
                let (left, _) = line.split_once('=')?;
                let left = left.trim();
                let field = left.strip_prefix("self.")?;
                field
                    .chars()
                    .all(|ch| ch == '.' || ch == '_' || ch.is_ascii_lowercase())
                    .then(|| field.to_string())
            })
            .collect()
    }

    #[test]
    fn every_live_config_assignment_has_an_explicit_owner() {
        let assigned = assigned_fields();
        let inventoried = CONFIG_FIELD_OWNERSHIP
            .iter()
            .map(|entry| entry.field.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(inventoried, assigned);
        assert_eq!(inventoried.len(), CONFIG_FIELD_OWNERSHIP.len());
    }

    #[test]
    fn settings_targets_are_explicit_and_unique() {
        let actions = SETTINGS_OWNERSHIP
            .iter()
            .map(|entry| entry.action)
            .collect::<BTreeSet<_>>();
        assert_eq!(actions.len(), SETTINGS_OWNERSHIP.len());
        assert!(SETTINGS_OWNERSHIP.iter().any(|entry| {
            entry.action == "theme" && entry.target == SettingsTarget::ClientConfig
        }));
        assert!(SETTINGS_OWNERSHIP.iter().any(|entry| {
            entry.action == "install_recommended_integrations"
                && entry.target == SettingsTarget::SelectedServer
        }));
    }
}
