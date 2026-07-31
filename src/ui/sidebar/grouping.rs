//! Which workspaces form a worktree group, and which one heads it.
//!
//! Two sidebars now ask this question. The server's own asks it about
//! [`crate::workspace::Workspace`]; the client's federated tree asks it about
//! `WorkspaceInfo` arriving over the JSON API. The answer must be identical or
//! the same session would nest differently depending on who drew it, so the
//! policy lives here once and both call it.
//!
//! Deliberately data-shaped: it takes the two facts the decision actually needs
//! and returns indices. Neither caller's types appear in the signature, which is
//! what lets the same function serve a `Workspace` and a wire struct.

/// The grouping facts about one workspace, whatever type is carrying them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupMember<'a> {
    /// The repository a workspace belongs to, or `None` when it is not in one.
    pub repo_key: Option<&'a str>,
    pub is_linked_worktree: bool,
}

/// One position in the sidebar list, before collapse is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupedEntry {
    /// A workspace that stands alone.
    Flat(usize),
    /// A worktree group: `parent` heads it, `children` nest under it.
    Group { parent: usize, children: Vec<usize> },
}

/// Groups workspaces by repository, in the order the sidebar draws them.
///
/// A repository becomes a group only when it has at least two workspaces *and*
/// at least one of them is the main checkout. Two linked worktrees with no main
/// checkout present have nothing to nest under, so they stay flat rather than
/// promoting an arbitrary one to parent.
///
/// A group takes the list position of its **first** member, not of its parent:
/// nesting must not reorder the sidebar, because the user's mental index of
/// their own workspaces is positional.
pub(crate) fn group_entries(members: &[GroupMember<'_>]) -> Vec<GroupedEntry> {
    let mut members_by_key = std::collections::HashMap::<&str, Vec<usize>>::new();
    for (index, member) in members.iter().enumerate() {
        if let Some(key) = member.repo_key {
            members_by_key.entry(key).or_default().push(index);
        }
    }

    let mut entries = Vec::new();
    let mut emitted = std::collections::HashSet::<&str>::new();
    for (index, member) in members.iter().enumerate() {
        let Some(key) = member.repo_key else {
            entries.push(GroupedEntry::Flat(index));
            continue;
        };
        let Some(siblings) = members_by_key.get(key) else {
            entries.push(GroupedEntry::Flat(index));
            continue;
        };
        let parent = siblings
            .iter()
            .copied()
            .find(|idx| members.get(*idx).is_some_and(|m| !m.is_linked_worktree));
        let Some(parent) = parent.filter(|_| siblings.len() >= 2) else {
            entries.push(GroupedEntry::Flat(index));
            continue;
        };
        if !emitted.insert(key) {
            continue;
        }
        entries.push(GroupedEntry::Group {
            parent,
            children: siblings
                .iter()
                .copied()
                .filter(|idx| *idx != parent)
                .collect(),
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(repo_key: Option<&str>, is_linked_worktree: bool) -> GroupMember<'_> {
        GroupMember {
            repo_key,
            is_linked_worktree,
        }
    }

    #[test]
    fn workspaces_outside_a_repository_stay_flat() {
        let members = [member(None, false), member(None, false)];
        assert_eq!(
            group_entries(&members),
            vec![GroupedEntry::Flat(0), GroupedEntry::Flat(1)]
        );
    }

    /// One workspace in a repository is not a group — nesting a single child
    /// under itself would add a chevron that reveals nothing.
    #[test]
    fn a_lone_workspace_in_a_repository_is_not_a_group() {
        let members = [member(Some("herdr"), false)];
        assert_eq!(group_entries(&members), vec![GroupedEntry::Flat(0)]);
    }

    #[test]
    fn a_main_checkout_with_worktrees_becomes_a_group() {
        let members = [
            member(Some("herdr"), false),
            member(Some("herdr"), true),
            member(Some("herdr"), true),
        ];
        assert_eq!(
            group_entries(&members),
            vec![GroupedEntry::Group {
                parent: 0,
                children: vec![1, 2],
            }]
        );
    }

    /// Linked worktrees with no main checkout have nothing to nest under.
    /// Promoting one of them to parent would be an arbitrary choice that moves
    /// as workspaces are opened and closed.
    #[test]
    fn linked_worktrees_without_a_main_checkout_stay_flat() {
        let members = [member(Some("herdr"), true), member(Some("herdr"), true)];
        assert_eq!(
            group_entries(&members),
            vec![GroupedEntry::Flat(0), GroupedEntry::Flat(1)]
        );
    }

    /// The group appears where its first member was, even when the parent sits
    /// later in the list. Nesting must not reorder the sidebar.
    #[test]
    fn a_group_takes_the_position_of_its_first_member() {
        let members = [
            member(Some("other"), false),
            member(Some("herdr"), true),
            member(Some("other"), false),
            member(Some("herdr"), false),
        ];
        let entries = group_entries(&members);
        assert_eq!(
            entries,
            vec![
                GroupedEntry::Group {
                    parent: 0,
                    children: vec![2],
                },
                GroupedEntry::Group {
                    parent: 3,
                    children: vec![1],
                },
            ],
            "the herdr group sits at index 1, where its first member was, but is headed by the main checkout at 3"
        );
    }

    /// Every workspace must appear exactly once: a nesting rule that silently
    /// drops or repeats one is a workspace the user cannot reach.
    #[test]
    fn every_workspace_appears_exactly_once() {
        let members = [
            member(Some("a"), false),
            member(Some("a"), true),
            member(None, false),
            member(Some("b"), true),
            member(Some("b"), true),
            member(Some("a"), true),
        ];
        let mut seen = Vec::new();
        for entry in group_entries(&members) {
            match entry {
                GroupedEntry::Flat(index) => seen.push(index),
                GroupedEntry::Group { parent, children } => {
                    seen.push(parent);
                    seen.extend(children);
                }
            }
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn an_empty_list_groups_into_nothing() {
        assert_eq!(group_entries(&[]), Vec::new());
    }
}
