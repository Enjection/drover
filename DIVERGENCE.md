# Divergence ledger

Every upstream-owned file drover modifies, why, and what it would take to stop.

Kept for the same reason `vendor/libghostty-vt.patches.md` is kept for vendored
code: a fork that does not know what it changed cannot rebase, and cannot tell
which of its changes upstream has since made unnecessary. This file is enforced
by `scripts/test_divergence_ledger.py` — adding a hunk to an unlisted upstream
file fails `just check`.

Regenerate the numbers with `scripts/divergence_census.sh`.

## How to read this

- **hunks** at `-U3`. Hunk counts mean nothing without a pinned context width:
  the same diff is 49 hunks at `-U0` and 1 at `-U200`.
- **del** — upstream lines this file's diff deletes. A purely additive change
  (`del` near 0) can usually move behind a hook. An in-place modification cannot;
  git will also happily auto-merge it into something that builds and behaves
  wrongly, which is the failure mode that matters.
- **upstream** — commits upstream has made to this file since the merge base.
- **score** = hunks x upstream. Rebase pain is the product, not either factor.
  A large diff in a file upstream never touches is free; a small diff in a file
  upstream churns is expensive.

## What this measures

83 upstream-owned files, 541 hunks, total score 1538.

**68% of the risk is in six files.** That is the scope the seam should address:

| file | why drover touches it | can it move behind a hook? |
|---|---|---|
| `src/app/state.rs` | Five `AppState` fields for federation and connection UI | **Yes** — collapses to one `drover` field |
| `src/app/mod.rs` | Field initialisers, mode dispatch | **Yes** — follows `state.rs` |
| `src/ui/sidebar.rs` | Group rows, footers, colour stripes, fold chevrons | **Partly.** 200 deleted lines: the row-prefix work modifies upstream's rendering in place and collides with upstream's own tree connectors. Rows and footers can move; stripes cannot |
| `src/server/headless.rs` | Render-stream wiring for federated encodings | **Unexamined** — absent from the original design, ranks 4th |
| `src/client/mod.rs` | Peer resolution, federated runner loop | **Mostly** — this is drover's own subsystem living in an upstream file |
| `src/ui.rs` | `compute_view` plumbing, overlay dispatch | **Yes** — one field, one match arm |

Two corrections to earlier assumptions, both from this table:

- **`src/persist/restore.rs` is not the problem it looked like.** 48 hunks, the
  largest single diff — but upstream has touched it **once**, so it scores 48 and
  ranks 7th. Big and quiet.
- **25 of the 83 files carry no rebase risk at all** (zero upstream commits
  since the base, 95 hunks between them). They are listed for completeness, not
  because they cost anything.

## Shadow files

Files drover *created* that re-implement logic upstream still maintains. These
never conflict — and never receive upstream's fixes. Principle 4 of the seam
plan exists for them.

| file | shadows | forked at | status |
|---|---|---|---|
| `src/ui/sidebar/grouping.rs` | upstream's inline worktree grouping, `origin/master:src/ui/sidebar.rs` | `d4e0dd3d` | **Stale.** Upstream has since shipped `8843bbb0` (worktree hierarchy and reordering) and `7db744ab` (keep worktree groups packed). Neither is in our copy |
| `src/client/mode_ownership.rs` | possibly nothing — needs review | `d4e0dd3d` | **Unreviewed.** Classifies `Mode`, which is upstream's type, so it drifts when upstream adds a mode |

## The full table

| file | hunks | del | upstream | score |
|---|---:|---:|---:|---:|
| `src/app/state.rs` | 34 | 21 | 9 | 306 |
| `src/app/mod.rs` | 19 | 3 | 11 | 209 |
| `src/ui/sidebar.rs` | 39 | 200 | 5 | 195 |
| `src/server/headless.rs` | 15 | 7 | 8 | 120 |
| `src/client/mod.rs` | 22 | 106 | 5 | 110 |
| `src/ui.rs` | 19 | 28 | 4 | 76 |
| `src/persist/restore.rs` | 48 | 37 | 1 | 48 |
| `src/workspace.rs` | 17 | 3 | 2 | 34 |
| `src/app/input/mouse.rs` | 22 | 19 | 2 | 44 |
| `src/app/input/mod.rs` | 10 | 4 | 4 | 40 |
| `src/app/api.rs` | 13 | 15 | 2 | 26 |
| `src/server/render_stream.rs` | 13 | 7 | 2 | 26 |
| `src/app/input/navigate.rs` | 5 | 9 | 5 | 25 |
| `src/app/api/panes.rs` | 11 | 11 | 2 | 22 |
| `src/protocol/wire.rs` | 11 | 9 | 2 | 22 |
| `src/api/schema/tests.rs` | 9 | 0 | 2 | 18 |
| `src/pane.rs` | 3 | 0 | 6 | 18 |
| `src/app/input/modal.rs` | 15 | 12 | 1 | 15 |
| `src/ui/mobile.rs` | 6 | 13 | 2 | 12 |
| `src/api/schema/events.rs` | 11 | 0 | 1 | 11 |
| `src/app/actions.rs` | 2 | 2 | 5 | 10 |
| `src/app/api/tabs.rs` | 9 | 4 | 1 | 9 |
| `src/app/api/workspaces.rs` | 9 | 8 | 1 | 9 |
| `src/main.rs` | 1 | 0 | 7 | 7 |
| `src/ui/status.rs` | 6 | 4 | 1 | 6 |
| `src/api/subscriptions.rs` | 3 | 0 | 2 | 6 |
| `src/config/model.rs` | 2 | 0 | 3 | 6 |
| `src/app/input/sidebar.rs` | 5 | 0 | 1 | 5 |
| `src/api/wait.rs` | 4 | 5 | 1 | 4 |
| `src/app/api/plugins/mod.rs` | 4 | 4 | 1 | 4 |
| `src/app/api/worktrees.rs` | 4 | 4 | 1 | 4 |
| `src/server/client_transport.rs` | 4 | 3 | 1 | 4 |
| `src/server/clients.rs` | 4 | 0 | 1 | 4 |
| `src/workspace/tab.rs` | 4 | 0 | 1 | 4 |
| `src/app/runtime.rs` | 1 | 0 | 4 | 4 |
| `src/pane/terminal.rs` | 1 | 0 | 4 | 4 |
| `src/api/schema/workspaces.rs` | 3 | 0 | 1 | 3 |
| `src/api/server.rs` | 3 | 1 | 1 | 3 |
| `src/app/api/plugins/context.rs` | 3 | 2 | 1 | 3 |
| `src/ui/dialogs.rs` | 3 | 0 | 1 | 3 |
| `src/ui/navigator.rs` | 3 | 11 | 1 | 3 |
| `src/ui/panes.rs` | 4 | 8 | 1 | 4 |
| `src/app/worktrees.rs` | 1 | 1 | 3 | 3 |
| `src/api/schema.rs` | 2 | 0 | 1 | 2 |
| `src/workspace/aggregate.rs` | 2 | 0 | 1 | 2 |
| `src/app/api_helpers.rs` | 1 | 1 | 2 | 2 |
| `src/cli/spec.rs` | 1 | 0 | 2 | 2 |
| `src/raw_input.rs` | 1 | 0 | 2 | 2 |
| `src/agent_resume.rs` | 1 | 0 | 1 | 1 |
| `src/api/mod.rs` | 1 | 0 | 1 | 1 |
| `src/api/schema/panes.rs` | 1 | 0 | 1 | 1 |
| `src/app/api/agents.rs` | 1 | 0 | 1 | 1 |
| `src/app/input/clipboard.rs` | 1 | 0 | 1 | 1 |
| `src/app/input/settings.rs` | 1 | 1 | 1 | 1 |
| `src/app/runtime_mutations.rs` | 1 | 0 | 1 | 1 |
| `src/config.rs` | 1 | 1 | 1 | 1 |
| `src/server/autodetect.rs` | 1 | 0 | 1 | 1 |
| `src/terminal/id.rs` | 1 | 0 | 1 | 1 |
| `src/ui/sidebar/tokens.rs` | 16 | 27 | 0 | 0 |
| `src/persist/snapshot.rs` | 12 | 0 | 0 | 0 |
| `src/config/sidebar.rs` | 10 | 4 | 0 | 0 |
| `src/ui/tabs.rs` | 8 | 1 | 0 | 0 |
| `src/app/creation.rs` | 7 | 5 | 0 | 0 |
| `src/app/api/layouts.rs` | 5 | 5 | 0 | 0 |
| `src/pane/osc.rs` | 5 | 1 | 0 | 0 |
| `src/app/ids.rs` | 4 | 4 | 0 | 0 |
| `src/ui/tab_surface.rs` | 4 | 2 | 0 | 0 |
| `src/server/handoff.rs` | 3 | 27 | 0 | 0 |
| `src/session.rs` | 3 | 0 | 0 | 0 |
| `src/api/event_hub.rs` | 2 | 0 | 0 | 0 |
| `src/api/schema/tabs.rs` | 2 | 0 | 0 | 0 |
| `src/app/git_refresh.rs` | 2 | 0 | 0 | 0 |
| `src/layout.rs` | 2 | 2 | 0 | 0 |
| `src/api/schema/agents.rs` | 1 | 2 | 0 | 0 |
| `src/app/agent_view.rs` | 1 | 0 | 0 | 0 |
| `src/app/agents.rs` | 1 | 1 | 0 | 0 |
| `src/app/api/session.rs` | 1 | 2 | 0 | 0 |
| `src/app/api/worktrees/deferred.rs` | 1 | 1 | 0 | 0 |
| `src/app/terminal_targets.rs` | 1 | 1 | 0 | 0 |
| `src/config/io.rs` | 1 | 0 | 0 | 0 |
| `src/handoff_runtime.rs` | 1 | 0 | 0 | 0 |
| `src/protocol/mod.rs` | 1 | 0 | 0 | 0 |
| `src/remote.rs` | 1 | 0 | 0 | 0 |
