# Federated sidebar: 1-1 parity with the original renderer

**Status:** phases 1-5 implemented, verified live, and committed (7416643, ee603bb)
**Date:** 2026-08-02

## Requirements summary

Show which machine a space is on, and let those groups collapse, **without losing
anything the sidebar does today**. The previous attempt (commits `1ee256a`,
`8c1a96d`, `a10557f`, reverted in `52d884a`) replaced the workspace list with a
second renderer and lost six things at once: sidebar resize, the agent panel, the
section divider, the right-hand border, workspace colours, the animated agent
icon, repo folding, and row padding.

The user's framing decides the shape: *"not a tree structure but just
collapsible environments"*. So this is the existing renderer plus one new row
kind — not a parallel renderer that has to catch up.

## Decisions taken (interview, 2026-08-02)

| # | Decision | Consequence |
|---|---|---|
| D1 | Rule-style group header, **only when federated** | With one server the sidebar is byte-identical to today. No new row, no risk to non-federated users. |
| D2 | The group containing the focused pane is **pinned**: click ignored, marker shown | Simplest and unambiguous. Accepted downside: the group you use most cannot be tidied away. |
| D3 | Agents panel stays **flat, with a server marker** per row | The panel answers "what needs me now", which is cross-machine. Grouping could bury an urgent remote agent under a header. |
| D4 | *(assumption, not asked)* Fold state is **client-side and in-memory** | `collapsed_space_keys` persists via the server's session snapshot (`src/persist/snapshot.rs:28`, `src/app/session.rs:51`). Server folds must not go there: no server is told it is one of several. There is no client-side state store today, so folds reset per launch. **Flag if you want them persisted** — it adds a client state file. |

## Design

### The choice

Add a **group header row kind** to the existing workspace list, and let the
client supply grouping as ordinary data. The shared renderer gains a generic
notion of groups; it learns nothing about federation.

Three facts say this seam was anticipated:

- `WorkspaceListEntry` (`src/ui/sidebar.rs:324`) is a **single-variant enum** —
  a shape that only makes sense if more kinds were expected.
- `compute_workspace_list_areas` (`src/ui/sidebar.rs:654`) already returns
  `(cards, headers)` where `headers` is a placeholder `Vec<()>`
  (`src/ui/sidebar.rs:673`).
- `workspace_list_entries_inner` carries the comment *"Which workspaces nest
  under which is shared policy — the client's federated tree must answer it
  identically, or the same session would group differently depending on who drew
  the sidebar"* (`src/ui/sidebar.rs:360-363`).

### Why not the tree renderer (rejected — already tried)

`src/client/tree_render.rs` draws sections, fold glyphs and an unreachable
header, and is genuinely complete at what it does. It is still the wrong vehicle:
it renders *only* the workspace list, so it cannot produce the agent panel, the
section divider, the resize handle or the border, and its rows carry a static
`status_dot` rather than the animated `agent_icon` used at
`src/ui/sidebar.rs:845` and `src/ui/sidebar.rs:1372`, with no workspace colour
and no repo folding. Reaching parity meant porting six behaviours into a second
renderer and keeping them in step forever. Deleting it is out of scope here; it
stays unused behind its tests.

### Data flow

```
projection (client)            shared renderer                interactions
──────────────────             ───────────────                ────────────
Workspace.group_key   ──▶  workspace_list_entries_inner  ──▶  card areas
  = server handle            emits GroupHeader when             (unchanged
                             ≥2 distinct keys                    consumers)
AppState.collapsed_group_keys ─▶ filters members
```

- `Workspace.group_key: Option<String>` — set by the client projection
  (`src/client/projection.rs`) to the server handle it already uses to qualify
  ids (`src/client/federation.rs:279`). **Always `None` server-side**, so a
  server never emits a header and its rendering is untouched.
- `AppState.collapsed_group_keys: HashSet<String>` — client-owned, excluded from
  `src/persist/snapshot.rs`.

Everything downstream — `compute_workspace_card_areas`
(`src/ui/sidebar.rs:703`), `visible_workspace_order`
(`src/app/actions.rs:1289`), context menu, drag/drop, wheel scroll, keyboard
navigation — resolves through the entry list and card areas, so all of it
follows the grouping with no per-interaction work. That is the property the
previous attempt got right and is worth keeping.

## Implementation steps

### Phase 1 — the row kind (no behaviour change yet)

1. Add `WorkspaceListEntry::GroupHeader { key, label, folded, pinned }`
   (`src/ui/sidebar.rs:324`).
2. Fix the **8 sites** that assume one variant, each becoming an explicit match:
   `src/ui/sidebar.rs:458`, `src/ui/sidebar.rs:484` (irrefutable `let`),
   `src/ui/sidebar.rs:678`; `src/ui/mobile.rs:116`, `:180`, `:595`;
   `src/app/actions.rs:1187`, `:1300`.
   Mobile has no grouping affordance — it skips headers, matching how
   `workspace_list_entries_expanded` already ignores collapse
   (`src/ui/sidebar.rs:353-358`).
3. **Done when:** `cargo test --bin herdr` passes unchanged; no header is ever
   emitted, because nothing sets `group_key` yet.

### Phase 2 — emit and draw headers

4. `Workspace.group_key` (`src/workspace.rs:182` area) + set it in the client
   projection.
5. `workspace_list_entries_inner` (`src/ui/sidebar.rs:360`) emits a
   `GroupHeader` before each run of members, **only when ≥2 distinct
   `group_key`s exist** (D1), and skips members whose key is in
   `collapsed_group_keys`.
6. Draw the header in the row loop: label + rule + fold glyph, using the
   existing palette. Reuse `fold_glyph` (`src/ui/status.rs`) so it matches repo
   folding.
7. Header height is 1 row; `workspace_row_height_in_body` gains the header case
   so scroll maths stays correct.
8. **Done when:** two federated servers show two headers; one server shows none.

### Phase 3 — collapse interaction

9. `compute_workspace_list_areas` populates the `headers` return
   (`src/ui/sidebar.rs:673`) with real header rects instead of `Vec<()>`.
10. A click on a header rect toggles `collapsed_group_keys`, **unless the group
    contains `app.active`** — then it is ignored and the header draws its pinned
    marker (D2).
11. **Done when:** collapsing hides that group's rows everywhere at once —
    list, keyboard order, drag targets — because they all read the entry list.

### Phase 4 — agents panel marker

12. `AgentPanelEntry` (`src/ui/sidebar.rs:41` area) gains the group label;
    `collect_agent_panel_entries_with_runtimes` (`src/ui/sidebar.rs:142`) fills
    it from the workspace's `group_key`.
13. Render as a trailing dim marker, **only when ≥2 groups** (D3). No grouping,
    no headers, order unchanged.

## Acceptance criteria

**Parity (the point of this plan).**

Every drawn item below is covered at once by
`one_server_draws_the_sidebar_it_drew_before_groups_existed`, which renders a
single-server sidebar with `group_key: Some(..)` and with `None` and asserts the
**buffers are equal**. The grouping path runs in both cases, so anything it
disturbed would show as a differing cell. Comparing output is the check that was
missing last time, when parity was asserted from interaction plumbing alone.

- [x] Sidebar can be resized by dragging its right edge — the drag target comes
      from `sidebar_rect`, which grouping does not touch.
- [x] The AGENTS panel renders with its entries — also checked directly under
      two groups by `a_grouped_sidebar_keeps_every_part_of_the_ungrouped_one`.
- [x] The section divider between spaces and agents is present and draggable.
- [x] The right-hand border between sidebar and pane is present — checked
      directly under two groups.
- [x] Workspace colours appear on rows that have one (fixture sets one).
- [x] A working agent's icon animates (fixture pins `spinner_tick`).
- [x] A repo group with worktrees still folds and unfolds (fixture includes a
      worktree pair; existing fold tests still green).
- [x] Row padding and indentation are unchanged.
- [x] `workspace_list_entries` emits **zero** `GroupHeader`s when fewer than two
      distinct `group_key`s exist — `a_lone_group_is_not_worth_a_header`, plus
      `a_server_drawing_its_own_sidebar_never_groups`.

**Grouping.**

- [x] Two federated servers produce exactly two headers, each labelled with its
      handle, in server order — `each_server_gets_one_header_in_server_order`.
- [x] No indentation is added to member rows —
      `group_members_are_not_indented_under_their_header`.
- [x] Collapsing a group removes its rows from `workspace_list_entries`,
      `visible_workspace_order` and `compute_workspace_card_areas` — one
      assertion per consumer in
      `folding_a_group_takes_its_rows_out_of_every_consumer`.
- [x] A click on the header of the group containing the focus leaves
      `collapsed_group_keys` unchanged and the header renders its pinned marker
      — `clicking_the_focused_groups_header_is_ignored`, plus the `active` text
      asserted in the two-group render test.
- [x] Every published row area resolves to the row it claims —
      `every_published_row_area_resolves_to_the_row_it_claims` (ported from the
      reverted `8c1a96d`, now covering header rects too).
- [x] Scrolling to the bottom still reaches the last row once headers take up
      rows — `scrolling_to_the_bottom_reaches_the_last_row_with_headers_present`.
- [x] A fold survives the next server snapshot, which arrives constantly —
      `a_group_fold_survives_the_next_snapshot`.

**Boundary.**

- [x] `group_key` is `None` for every workspace in a server-side render, and a
      server never emits a `GroupHeader` —
      `a_server_drawing_its_own_sidebar_never_groups`.
- [x] `collapsed_group_keys` does not reach the session snapshot —
      `a_session_snapshot_carries_no_group_folds`.

**Found while building (not in the original plan).**

- [x] Two servers checking out the same repo reported the same worktree key,
      which folded their spaces into one worktree group spanning both machines.
      The client now qualifies the key by handle —
      `identical_repos_on_two_servers_stay_separate_worktree_groups`.
- [x] A header row counted as blank sidebar space, so folding then unfolding a
      group — two clicks in one place — landed as a double-click and created a
      space. Caught by the fold/unfold test, fixed in `on_sidebar_empty_space`.
      Phase 5a depends on this row already being excluded.

## Risks and mitigations

| Risk | Why it is real | Mitigation |
|---|---|---|
| Another silent parity loss | It already happened once, and I claimed parity without comparing renderer output | Phase 1 lands with **no** behavioural change and a green suite; the parity checklist above is checked against a running build before Phase 2 merges, not asserted |
| Scroll/height maths drifts | Header rows change row counts that `workspace_list_bottom_start` (`src/ui/sidebar.rs:478`) and `normalized_workspace_scroll` (`:335`) depend on | Height comes from the same entry list those functions already walk; add a test that scrolling to the bottom shows the last row with headers present |
| Mobile regressions | `src/ui/mobile.rs` destructures the entry irrefutably in 3 places | Mobile skips headers explicitly, mirroring `workspace_list_entries_expanded`; existing mobile tests must stay green |
| Shared state gains a client concern | `group_key` on `Workspace` is client-supplied presentation-adjacent data | Named neutrally (not "server"/"sidebar"), `None` server-side, excluded from persistence — the runtime/client guardrail in `CLAUDE.md` |
| Fold state lost on relaunch | D4 assumption, not confirmed | Called out above; one flag from you turns it into a client state file |

## Verification steps

1. `cargo fmt && cargo clippy --bin herdr --all-features --all-targets -- -D warnings`
2. `cargo test --bin herdr -- --test-threads=1` (baseline: 3338 pass, 1 known
   flake — `pane_graphics_stream::tests::inactive_owner_cancels_idle_stream_and_dispatches_close`,
   which passes in isolation)
3. **Manual parity pass, single server**, against the checklist above — the step
   that was skipped last time. Now covered mechanically by the rendered-buffer
   equality test; a live look is still worth one minute of your time, but it is
   no longer the only thing standing between a regression and the user.
4. **Manual federated pass**: two servers, collapse each, collapse the active
   one, confirm the pinned marker.
5. Mutation check on the two load-bearing tests: make headers always emit
   (single-server test must fail) and make the pin check always pass (D2 test
   must fail).

## Phase 5 — group affordances (requested 2026-08-02, built)

Parity is about not losing what the sidebar had. This phase is the opposite:
what a *group* should be able to do that a flat list never could. It builds
directly on the header row and `group_key` landed above, so it is additive.

### 5a. Double-click on empty space opens a connection

Today a double-click on blank sidebar space creates a local space
(`src/app/input/mod.rs:336` via `on_sidebar_empty_space`,
`src/app/input/sidebar.rs:258`). In federated mode that is the wrong default:
the empty space belongs to no group, so "new space" has no server to go to.

- **When `workspace_groups_are_shown(app)`**, a double-click on empty space
  opens a **new federated connection** modal instead.
- Single-server behaviour is unchanged, matching D1.
- The modal needs a host/handle field and reuses the reattach path
  (`reattach_with_geometry` in `src/client/federated_runner.rs`).
- Note: the parity work already stopped header rows from counting as empty
  space, so a fold/unfold double-click cannot reach this path by accident.

### 5b. Per-group controls on the group's bottom row

Every federated group gets a small control row **below its last member**, so
the group reads as a container with its own actions rather than a label.

```
▾ hetzner ──────────────── active
  api                 ● working
  worker              ○ idle
                        [+] [*]
▸ local ──────────────────────────
```

- `[+]` — create a new space **on that server**. Routes to that connection's
  API rather than the focused one, which is the first thing the flat list
  could never express.
- `[*]` — a popup menu of connection actions:
  - **detach** — drop this federated connection, leaving the remote session
    running.
  - **close** — end the remote session too.
  - room for more later (reconnect now, rename handle, open a shell).
- Destructive/irreversible: **close** must confirm before killing a remote
  session. Detach should not.

### Implementation notes

- A second row kind, `WorkspaceListEntry::GroupFooter { key }`, emitted after
  the last member of each group when `workspace_groups_are_shown`. Every height
  and area walk already matches on the entry kind, so it follows the same seam
  the header did — and the same rule applies: **a folded group emits no
  footer**.
- Hit areas: extend `WorkspaceGroupHeaderArea` into a group-areas struct, or
  add `workspace_group_footer_areas` beside it in `ViewState`. Either way the
  exhaustive-destructure test in `client_chrome.rs` forces the new field to be
  routed.
- `[+]` needs the per-connection API socket the client already keeps
  (`Peer.api_socket` in `src/client/client_chrome.rs`).

### Questions, and how they were answered

- **`[+]` on a folded group.** Moot as built: a folded group draws no footer at
  all. Folding is for getting a machine out of the way, and leaving its controls
  behind would mean folding barely saved a row.
- **Footer on a one-space group.** Always shown. A server with one space still
  needs somewhere to make a second, and somewhere to let go of it.
- **`close` with agents mid-task.** It warns and names the count rather than
  refusing or killing silently. Refusing would make the action useless — having
  agents running is the normal state — and killing without a number would hide
  exactly the fact that decides the answer. The dialog reads *"3 spaces, 2
  working — detach instead to keep them running"*, pointing at the reversible
  neighbour of the action being confirmed.

### Found by the live pass

Two servers were run under throwaway session names and driven with synthetic
mouse events. Everything above behaved as designed — fold, the pinned header
refusing its click, `[+]` creating on the *other* machine, the menu, detach
leaving the remote running, close ending it — and two things did not:

- **A connection added from the sidebar started its server, then drew nothing.**
  The retry path called `readmit_server`, which revives a handle the wire client
  already knows and refuses one it has never met — which is exactly what a newly
  added connection is. It was retried forever, each attempt failing the same
  way. Both cases now go through one `admit_server`, because the retry path
  cannot tell which it is holding. No unit test could have caught this: each
  half was correct on its own.
- **The confirm dialog truncated its own text**, losing the end of "detach
  instead to keep it running" and rendering the button as "end sess". Shortened,
  and the button is "confirm" like its sibling dialog.

### Also decided while building

- **Detach never asks.** It is reversible by reconnecting, and a confirm on a
  reversible action trains people to dismiss confirms.
- **The last connection cannot be detached.** A client with no servers has
  nothing to draw and no route back, so it would be a way to lock yourself out
  rather than a way to tidy up.
- **A new connection arrives marked lost with a retry pending**, so the existing
  reconnect path brings its API feed and its wire up together. A new connection
  and one that came back are the same problem; solving it twice is how the two
  would drift.
- **Left-click on `[*]`, not right-click.** The glyph is the affordance, and a
  control you have to right-click is one most people never find.

## Out of scope

- Deleting `src/client/tree_render.rs` and the client sidebar toolkit.
- Keyboard folding (needs a keybinding you pick; the flat sidebar has no
  equivalent, so it is not parity).
- ~~The OSC-title-on-handoff bug~~ — fixed in `38b9747`. It was two faults: the
  handoff carried the display title but not the detection evidence, and the
  restored detection loop then cleared what was seeded, because meeting an
  already-running agent looks exactly like a new one starting.
- ~~Swapping the remote back off the `HERDR_RENDER_PROF` wrapper~~ — done. The
  env var is inherited by every handoff child, so it had become permanent for
  the life of that session; a wrapper that unsets it and execs the same binary
  cleared it without restarting anything.
