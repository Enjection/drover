use super::AgentPanelEntry;
use crate::config::{
    AgentSidebarToken, AgentsSidebarConfig, SidebarTokenStyle, SpaceSidebarToken,
    SpacesSidebarConfig,
};
use crate::ui::text::{display_width, truncate_end};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedToken {
    pub kind: ResolvedTokenKind,
    pub style: SidebarTokenStyle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedTokenKind {
    StateIcon,
    StateText(String),
    Workspace(String),
    Tab(String),
    Pane(String),
    Agent(String),
    TerminalTitle(String),
    Cwd(String),
    Branch(String),
    GitStatus { ahead: usize, behind: usize },
    Custom(String),
}

impl ResolvedToken {
    fn new(kind: ResolvedTokenKind, style: SidebarTokenStyle) -> Self {
        Self { kind, style }
    }

    #[cfg(test)]
    pub(crate) fn unstyled(kind: ResolvedTokenKind) -> Self {
        Self::new(kind, SidebarTokenStyle::default())
    }
}

/// The values an agent row needs.
///
/// Narrowed from `AgentPanelEntry`, which carries server-internal types
/// (`PaneId`, `AgentState`, `detect::Agent` handles) a client cannot construct.
/// Mirrors `SpaceTokenContext`, which was already shaped this way — agent rows
/// were the outlier.
pub(crate) struct AgentTokenContext<'a> {
    pub agent: Option<crate::detect::Agent>,
    pub primary_label: &'a str,
    pub primary_tab_label: Option<&'a str>,
    pub pane_label: Option<&'a str>,
    pub agent_label: Option<&'a str>,
    pub terminal_title: Option<&'a str>,
    pub terminal_title_stripped: Option<&'a str>,
    pub cwd: Option<&'a std::path::Path>,
    pub tokens: &'a std::collections::HashMap<String, String>,
}

impl<'a> AgentTokenContext<'a> {
    pub(crate) fn from_entry(entry: &'a AgentPanelEntry) -> Self {
        Self {
            agent: entry.agent,
            primary_label: &entry.primary_label,
            primary_tab_label: entry.primary_tab_label.as_deref(),
            pane_label: entry.pane_label.as_deref(),
            agent_label: entry.agent_label.as_deref(),
            terminal_title: entry.terminal_title.as_deref(),
            terminal_title_stripped: entry.terminal_title_stripped.as_deref(),
            cwd: Some(entry.cwd.as_path()),
            tokens: &entry.tokens,
        }
    }
}

pub(crate) fn agent_rows(
    config: &AgentsSidebarConfig,
    entry: &AgentTokenContext<'_>,
    state_text: &str,
) -> Vec<Vec<ResolvedToken>> {
    config
        .rows_for_agent(entry.agent)
        .iter()
        .filter_map(|row| {
            let resolved = row
                .iter()
                .filter_map(|configured| {
                    let (token, style) = configured.parts();
                    let kind = match token {
                        AgentSidebarToken::StateIcon => Some(ResolvedTokenKind::StateIcon),
                        AgentSidebarToken::StateText => {
                            Some(ResolvedTokenKind::StateText(state_text.to_string()))
                        }
                        AgentSidebarToken::Workspace => {
                            Some(ResolvedTokenKind::Workspace(entry.primary_label.to_owned()))
                        }
                        AgentSidebarToken::Tab => entry
                            .primary_tab_label
                            .map(|v| ResolvedTokenKind::Tab(v.to_owned())),
                        AgentSidebarToken::Pane => entry
                            .pane_label
                            .map(|v| ResolvedTokenKind::Pane(v.to_owned())),
                        AgentSidebarToken::Agent => entry
                            .agent_label
                            .map(|v| ResolvedTokenKind::Agent(v.to_owned())),
                        AgentSidebarToken::TerminalTitle => entry
                            .terminal_title
                            .map(|v| ResolvedTokenKind::TerminalTitle(v.to_owned())),
                        AgentSidebarToken::TerminalTitleStripped => entry
                            .terminal_title_stripped
                            .map(|v| ResolvedTokenKind::TerminalTitle(v.to_owned())),
                        AgentSidebarToken::Cwd => entry
                            .cwd
                            .and_then(|cwd| home_relative_path(cwd, home_dir()))
                            .map(ResolvedTokenKind::Cwd),
                        AgentSidebarToken::Custom(name) => entry
                            .tokens
                            .get(name)
                            .cloned()
                            .map(ResolvedTokenKind::Custom),
                        AgentSidebarToken::Styled { .. } => None,
                    }?;
                    Some(ResolvedToken::new(kind, style))
                })
                .collect::<Vec<_>>();
            (!resolved.is_empty()).then_some(resolved)
        })
        .collect()
}

pub(crate) struct SpaceTokenContext<'a> {
    pub workspace: &'a str,
    pub branch: Option<&'a str>,
    pub cwd: Option<&'a std::path::Path>,
    pub state_text: &'a str,
    pub ahead_behind: Option<(usize, usize)>,
    pub tokens: &'a std::collections::HashMap<String, String>,
    pub suppress_git_details: bool,
}

pub(crate) fn space_rows(
    config: &SpacesSidebarConfig,
    context: SpaceTokenContext<'_>,
) -> Vec<Vec<ResolvedToken>> {
    config
        .rows
        .iter()
        .filter_map(|row| {
            let resolved = row
                .iter()
                .filter_map(|configured| {
                    let (token, style) = configured.parts();
                    let kind = match token {
                        SpaceSidebarToken::StateIcon => Some(ResolvedTokenKind::StateIcon),
                        SpaceSidebarToken::StateText => {
                            Some(ResolvedTokenKind::StateText(context.state_text.to_string()))
                        }
                        SpaceSidebarToken::Workspace => {
                            Some(ResolvedTokenKind::Workspace(context.workspace.to_string()))
                        }
                        SpaceSidebarToken::Branch if !context.suppress_git_details => context
                            .branch
                            .map(|branch| ResolvedTokenKind::Branch(branch.to_string())),
                        SpaceSidebarToken::Branch => None,
                        SpaceSidebarToken::Cwd => context
                            .cwd
                            .and_then(|cwd| home_relative_path(cwd, home_dir()))
                            .map(ResolvedTokenKind::Cwd),
                        SpaceSidebarToken::GitStatus if !context.suppress_git_details => context
                            .ahead_behind
                            .filter(|(ahead, behind)| *ahead > 0 || *behind > 0)
                            .map(|(ahead, behind)| ResolvedTokenKind::GitStatus { ahead, behind }),
                        SpaceSidebarToken::GitStatus => None,
                        SpaceSidebarToken::Custom(name) => context
                            .tokens
                            .get(name)
                            .cloned()
                            .map(ResolvedTokenKind::Custom),
                        SpaceSidebarToken::Styled { .. } => None,
                    }?;
                    Some(ResolvedToken::new(kind, style))
                })
                .collect::<Vec<_>>();
            (!resolved.is_empty()).then_some(resolved)
        })
        .collect()
}

pub(crate) fn separator(previous: &ResolvedToken, current: &ResolvedToken) -> &'static str {
    if matches!(previous.kind, ResolvedTokenKind::StateIcon)
        || matches!(current.kind, ResolvedTokenKind::GitStatus { .. })
    {
        " "
    } else {
        " · "
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentSidebarToken, SpaceSidebarToken};
    use crate::detect::AgentState;

    fn entry() -> AgentPanelEntry {
        AgentPanelEntry {
            ws_idx: 0,
            cwd: std::path::PathBuf::new(),
            tab_idx: 0,
            pane_id: crate::layout::PaneId::from_raw(1),
            primary_label: "repo".into(),
            group_label: None,
            primary_tab_label: None,
            pane_label: None,
            terminal_title: None,
            terminal_title_stripped: None,
            agent_label: Some("pi".into()),
            agent_kind_label: Some("pi".into()),
            agent: Some(crate::detect::Agent::Pi),
            state: AgentState::Working,
            seen: true,
            last_agent_state_change_seq: None,
            state_labels: std::collections::HashMap::new(),
            tokens: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn missing_custom_tokens_elide_rows_and_separators() {
        let entry = entry();
        let config = AgentsSidebarConfig {
            rows: vec![
                vec![
                    AgentSidebarToken::StateIcon,
                    AgentSidebarToken::Custom("missing".into()),
                ],
                vec![AgentSidebarToken::Custom("missing".into())],
                vec![AgentSidebarToken::Agent],
            ],
            ..Default::default()
        };

        let rows = agent_rows(&config, &AgentTokenContext::from_entry(&entry), "working");

        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            vec![ResolvedToken::unstyled(ResolvedTokenKind::StateIcon)]
        );
        assert_eq!(
            rows[1],
            vec![ResolvedToken::unstyled(ResolvedTokenKind::Agent(
                "pi".into()
            ))]
        );
    }

    #[test]
    fn state_text_and_arbitrary_values_are_independent_tokens() {
        let mut entry = entry();
        entry
            .tokens
            .insert("summary".into(), "reviewing auth".into());
        let config = AgentsSidebarConfig {
            rows: vec![vec![
                AgentSidebarToken::StateText,
                AgentSidebarToken::Custom("summary".into()),
            ]],
            ..Default::default()
        };

        assert_eq!(
            agent_rows(
                &config,
                &AgentTokenContext::from_entry(&entry),
                "deep in the mines"
            ),
            vec![vec![
                ResolvedToken::unstyled(ResolvedTokenKind::StateText("deep in the mines".into())),
                ResolvedToken::unstyled(ResolvedTokenKind::Custom("reviewing auth".into())),
            ]]
        );
    }

    #[test]
    fn terminal_title_builtins_are_distinct_from_custom_tokens() {
        let mut entry = entry();
        entry.terminal_title = Some("⠋ raw title".into());
        entry.terminal_title_stripped = Some("raw title".into());
        entry
            .tokens
            .insert("terminal_title".into(), "custom title".into());
        let config = AgentsSidebarConfig {
            rows: vec![vec![
                AgentSidebarToken::TerminalTitle,
                AgentSidebarToken::TerminalTitleStripped,
                AgentSidebarToken::Custom("terminal_title".into()),
            ]],
            ..Default::default()
        };

        assert_eq!(
            agent_rows(&config, &AgentTokenContext::from_entry(&entry), "working"),
            vec![vec![
                ResolvedToken::unstyled(ResolvedTokenKind::TerminalTitle("⠋ raw title".into())),
                ResolvedToken::unstyled(ResolvedTokenKind::TerminalTitle("raw title".into())),
                ResolvedToken::unstyled(ResolvedTokenKind::Custom("custom title".into())),
            ]]
        );
    }

    #[test]
    fn known_agent_override_replaces_default_rows() {
        let mut config = AgentsSidebarConfig {
            rows: vec![vec![AgentSidebarToken::Workspace]],
            ..Default::default()
        };
        config
            .rows_by_agent
            .insert("pi".into(), vec![vec![AgentSidebarToken::Agent]]);
        let mut pi = entry();
        pi.agent_label = Some("renamed pi".into());

        assert_eq!(
            agent_rows(&config, &AgentTokenContext::from_entry(&pi), "working"),
            vec![vec![ResolvedToken::unstyled(ResolvedTokenKind::Agent(
                "renamed pi".into()
            ))]]
        );

        pi.agent = None;
        assert_eq!(
            agent_rows(&config, &AgentTokenContext::from_entry(&pi), "working"),
            vec![vec![ResolvedToken::unstyled(ResolvedTokenKind::Workspace(
                "repo".into()
            ))]]
        );
    }

    #[test]
    fn grouped_children_suppress_all_builtin_git_details() {
        let config = SpacesSidebarConfig::default();

        assert_eq!(
            space_rows(
                &config,
                SpaceTokenContext {
                    workspace: "feature",
                    branch: Some("worktree/feature"),
                    cwd: None,
                    state_text: "idle",
                    ahead_behind: Some((2, 1)),
                    tokens: &std::collections::HashMap::new(),
                    suppress_git_details: true,
                },
            ),
            vec![vec![
                ResolvedToken::unstyled(ResolvedTokenKind::StateIcon),
                ResolvedToken::unstyled(ResolvedTokenKind::Workspace("feature".into())),
            ]]
        );
    }

    #[test]
    fn workspace_custom_token_can_replace_git_specific_details() {
        let tokens = std::collections::HashMap::from([("jj_status".into(), "2 changes".into())]);
        let config = SpacesSidebarConfig {
            rows: vec![vec![SpaceSidebarToken::Custom("jj_status".into())]],
            ..Default::default()
        };

        assert_eq!(
            space_rows(
                &config,
                SpaceTokenContext {
                    workspace: "repo",
                    branch: None,
                    cwd: None,
                    state_text: "idle",
                    ahead_behind: None,
                    tokens: &tokens,
                    suppress_git_details: false,
                },
            ),
            vec![vec![ResolvedToken::unstyled(ResolvedTokenKind::Custom(
                "2 changes".into()
            ))]]
        );
    }
}

/// Home directory, resolved once.
///
/// Read at startup rather than per render: this runs for every agent row on
/// every frame, and tests elsewhere mutate HOME, which would otherwise make
/// rendering depend on which test happened to be running.
fn home_dir() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").ok().filter(|home| !home.is_empty()))
        .as_deref()
}

/// A directory as it should read in the sidebar, with `$HOME` collapsed to `~`.
///
/// The full path is kept here; narrowing it to the space available is
/// [`fit_path`]'s job at render time, when the budget is actually known.
/// Returns None for an empty path so the token disappears rather than
/// rendering blank.
pub(crate) fn home_relative_path(path: &std::path::Path, home: Option<&str>) -> Option<String> {
    let raw = path.to_string_lossy();
    if raw.is_empty() {
        return None;
    }

    let mut display = raw.to_string();
    if let Some(home) = home {
        if !home.is_empty() && (display == home || display.starts_with(&format!("{home}/"))) {
            display = format!("~{}", &display[home.len()..]);
        }
    }
    Some(display)
}

/// Narrows a directory to `budget` columns by initialling its parent
/// components: `~/homespace/jspace` becomes `~/h/jspace`.
///
/// The last component is what identifies the directory, so it survives intact
/// while everything above it shrinks to one character — enough to still tell
/// two sibling trees apart. Paths that already fit are left exactly as they
/// are, so the common case reads normally.
pub(crate) fn fit_path(display: &str, budget: usize) -> String {
    if display_width(display) <= budget {
        return display.to_string();
    }

    let rooted = display.starts_with('/');
    let parts: Vec<&str> = display.split('/').filter(|part| !part.is_empty()).collect();
    // Nothing to gain when there is no parent to shorten.
    if parts.len() < 2 {
        return truncate_end(display, budget);
    }

    let (last, parents) = parts.split_last().expect("checked non-empty above");
    let mut out = String::new();
    if rooted {
        out.push('/');
    }
    for parent in parents {
        out.push_str(&initial(parent));
        out.push('/');
    }
    out.push_str(last);

    truncate_end(&out, budget)
}

/// One character standing in for a path component, keeping the leading dot of
/// hidden directories so `.config` reads as `.c` rather than a bare `.`.
fn initial(component: &str) -> String {
    let mut chars = component.chars();
    match chars.next() {
        Some('.') => match chars.next() {
            Some(second) => format!(".{second}"),
            None => ".".to_string(),
        },
        Some(first) => first.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod cwd_tests {
    use super::{fit_path, home_relative_path};
    use std::path::Path;

    // Home is passed in rather than read from the environment, so these do not
    // depend on the machine or on tests elsewhere mutating HOME.
    const HOME: &str = "/Users/test";

    #[test]
    fn empty_path_yields_no_token() {
        assert_eq!(home_relative_path(Path::new(""), Some(HOME)), None);
    }

    #[test]
    fn home_collapses_to_tilde() {
        assert_eq!(
            home_relative_path(Path::new(HOME), Some(HOME)),
            Some("~".to_string()),
            "the home directory itself should render as ~"
        );
        assert_eq!(
            home_relative_path(Path::new("/Users/test/a/b/c"), Some(HOME)),
            Some("~/a/b/c".to_string()),
            "the whole path is kept; narrowing happens at render time"
        );
    }

    #[test]
    fn a_path_merely_prefixed_by_home_is_not_collapsed() {
        // "/Users/testOther" must not be treated as living under "/Users/test".
        let rendered = home_relative_path(Path::new("/Users/testOther"), Some(HOME)).unwrap();
        assert!(!rendered.starts_with('~'), "got {rendered}");
    }

    #[test]
    fn absent_home_leaves_paths_absolute() {
        assert_eq!(
            home_relative_path(Path::new("/Users/test/src"), None),
            Some("/Users/test/src".to_string())
        );
    }

    #[test]
    fn paths_that_fit_are_untouched() {
        assert_eq!(fit_path("~/homespace/jspace", 40), "~/homespace/jspace");
        assert_eq!(fit_path("/var/log", 20), "/var/log");
    }

    #[test]
    fn parents_shrink_to_initials_when_the_path_is_too_wide() {
        assert_eq!(fit_path("~/homespace/jspace", 12), "~/h/jspace");
        assert_eq!(fit_path("~/one/two/three/lastdir", 15), "~/o/t/t/lastdir");
        // Already as narrow as initialling can make it.
        assert_eq!(fit_path("~/a/b/c/lastdir", 15), "~/a/b/c/lastdir");
    }

    #[test]
    fn rooted_paths_keep_their_leading_slash() {
        assert_eq!(fit_path("/absolute/dir1", 10), "/a/dir1");
        assert_eq!(fit_path("/var/log/nginx/access", 13), "/v/l/n/access");
    }

    #[test]
    fn hidden_directories_keep_a_letter_after_the_dot() {
        // A bare "." would say nothing about which hidden directory it was.
        assert_eq!(fit_path("~/.config/herdr/panes", 12), "~/.c/h/panes");
    }

    #[test]
    fn a_last_component_too_wide_to_fit_is_clipped() {
        let fitted = fit_path("~/homespace/an-extremely-long-directory-name", 10);
        assert!(
            crate::ui::text::display_width(&fitted) <= 10,
            "must never overflow its budget, got {fitted:?}"
        );
    }

    #[test]
    fn a_single_component_has_nothing_to_shorten() {
        assert_eq!(fit_path("~", 1), "~");
        let fitted = fit_path("/verylongsinglecomponent", 8);
        assert!(crate::ui::text::display_width(&fitted) <= 8, "{fitted:?}");
    }
}

/// Which tokens fit in `max_width`, and how much width each flexible one gets.
///
/// Extracted from the sidebar renderer so a client drawing its own chrome uses
/// the *same* allocation rather than a second implementation that agrees until
/// it doesn't. Truncation rules are exactly the kind of thing that drifts
/// silently, so there is deliberately only one of them.
///
/// Returns the indices of tokens that survived, and a per-token budget (0 for
/// tokens with no flexible text).
///
/// When everything cannot fit, flexible tokens are dropped and then re-admitted
/// from the **last** backwards, so the rightmost tokens win. Remaining width is
/// then handed out round-robin, a column at a time, so no single long token
/// starves the others.
pub(crate) fn token_layout(
    resolved: &[ResolvedToken],
    state_icon_width: usize,
    max_width: usize,
) -> TokenLayout {
    use crate::ui::text::display_width;

    let fixed_widths = resolved
        .iter()
        .map(|token| match &token.kind {
            ResolvedTokenKind::StateIcon => state_icon_width,
            ResolvedTokenKind::GitStatus { ahead, behind } => {
                usize::from(*ahead > 0) * display_width(&format!("↑{ahead}"))
                    + usize::from(*behind > 0) * display_width(&format!("↓{behind}"))
                    + usize::from(*ahead > 0 && *behind > 0)
            }
            _ => 0,
        })
        .collect::<Vec<_>>();
    let flexible_widths = resolved
        .iter()
        .map(|token| match &token.kind {
            ResolvedTokenKind::StateText(text)
            | ResolvedTokenKind::Workspace(text)
            | ResolvedTokenKind::Tab(text)
            | ResolvedTokenKind::Pane(text)
            | ResolvedTokenKind::Agent(text)
            | ResolvedTokenKind::TerminalTitle(text)
            | ResolvedTokenKind::Cwd(text)
            | ResolvedTokenKind::Branch(text)
            | ResolvedTokenKind::Custom(text) => display_width(text),
            _ => 0,
        })
        .collect::<Vec<_>>();

    let minimum_width = |active: &[bool]| {
        let indices = active
            .iter()
            .enumerate()
            .filter_map(|(index, active)| active.then_some(index))
            .collect::<Vec<_>>();
        let content = indices
            .iter()
            .map(|index| fixed_widths[*index] + usize::from(flexible_widths[*index] > 0))
            .sum::<usize>();
        let separators = indices
            .windows(2)
            .map(|pair| display_width(separator(&resolved[pair[0]], &resolved[pair[1]])))
            .sum::<usize>();
        content + separators
    };

    let mut active = resolved.iter().map(|_| true).collect::<Vec<_>>();
    if minimum_width(&active) > max_width {
        for (index, width) in flexible_widths.iter().enumerate() {
            if *width > 0 {
                active[index] = false;
            }
        }
        for index in (0..resolved.len()).rev() {
            if flexible_widths[index] == 0 {
                continue;
            }
            active[index] = true;
            if minimum_width(&active) > max_width {
                active[index] = false;
            }
        }
    }

    let visible_indices = active
        .iter()
        .enumerate()
        .filter_map(|(index, active)| active.then_some(index))
        .collect::<Vec<_>>();
    let separator_width = visible_indices
        .windows(2)
        .map(|pair| display_width(separator(&resolved[pair[0]], &resolved[pair[1]])))
        .sum::<usize>();
    let fixed_width = visible_indices
        .iter()
        .map(|index| fixed_widths[*index])
        .sum::<usize>();
    let mut budgets = flexible_widths
        .iter()
        .enumerate()
        .map(|(index, width)| usize::from(active[index] && *width > 0))
        .collect::<Vec<_>>();
    let minimum = budgets.iter().sum::<usize>();
    let mut remaining = max_width
        .saturating_sub(separator_width + fixed_width)
        .saturating_sub(minimum);
    while remaining > 0 {
        let mut grew = false;
        for (budget, width) in budgets.iter_mut().zip(&flexible_widths) {
            if *budget > 0 && *budget < *width {
                *budget += 1;
                remaining -= 1;
                grew = true;
                if remaining == 0 {
                    break;
                }
            }
        }
        if !grew {
            break;
        }
    }

    TokenLayout {
        visible_indices,
        budgets,
    }
}

/// The result of fitting a row's tokens into a width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenLayout {
    /// Indices into the original slice, in order, of tokens that fit.
    pub visible_indices: Vec<usize>,
    /// Per-token width budget, indexed like the original slice.
    pub budgets: Vec<usize>,
}
