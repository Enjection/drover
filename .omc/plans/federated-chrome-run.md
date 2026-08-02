# Federated chrome unattended run

Started 2026-08-01 from `519884d`.

## Preflight

- `git grep -n 'Workspace::new' src/ | grep -v '^src/workspace.rs'`: 4 lines
  (`creation.rs` plus three test modules), as expected.
- Mode reachability grep: only `src/client/mod.rs:28,29`, as expected.
- `git grep smallest_reported_pane_area HEAD`: 2 matches in
  `src/server/headless.rs`, as expected.
- `git status --short`: only untracked `.omc/`, as expected.

## Steps

### Phase 0 step 1 — completed after prerequisite repairs

- TDD red:
  `cargo test --bin herdr ui::determinism::tests::projected_state_with_workspace_renders_without_a_pty -- --exact`
  failed to compile because `AppState::projected`, `Workspace::projected`, and
  `Tab::projected` did not exist.
- TDD green: the same command passed (`1 passed; 0 failed`).
- `cargo fmt --check`: passed.
- `cargo clippy --all-targets --locked -- -D warnings`: passed.
- Full unit binary, outside the filesystem/network sandbox because Unix sockets
  are part of the suite:
  `cargo test --bin herdr -- --test-threads=1` produced `3144 passed; 1 failed;
  1 ignored`. The sole failure was the whitelisted
  `api::server::pane_graphics_stream::tests::inactive_owner_cancels_idle_stream_and_dispatches_close`;
  its exact isolated rerun passed (`1 passed; 0 failed`).
- Windows lint:
  `LIBGHOSTTY_VT_SIMD=false cargo clippy --bin herdr --locked --target
  x86_64-pc-windows-msvc -- -D warnings` failed on pre-existing
  `src/agent_resume.rs:42`: `AgentResumePolicy::enabled` is dead code on the
  Windows target. `git blame` attributes that unchanged line to `491c5e0a`;
  this step does not touch `agent_resume.rs`.
- The user authorized fixing whatever was required. Prerequisite commit
  `a09af7b` compile-gates the Unix/test-only `AgentResumePolicy::enabled`
  convenience constructor; the Windows lint then passed.
- The full maintenance suite exposed four previously undocumented unreleased
  config keys. Commit `cfc8643` adds them to the next-release config reference;
  all 93 Python maintenance tests then passed.
- Integration asset tests passed outside the sandbox (`17 passed; 0 failed`),
  and plugin marketplace tests passed (`12 passed; 0 failed`).
- Commit: `0dfd846` (`feat: add PTY-free projected state constructors`).

### Phase 0 step 2 — completed

- Characterization green before the refactor:
  `default_runtime_dispatch_stays_inside_the_local_app` pinned the shipped
  in-process single-server path.
- TDD red: `both_runtime_dispatch_seams_preserve_the_designated_server_handle`
  initially failed to compile because no per-handle transport abstraction
  existed.
- TDD red: `nonlocal_dispatch_without_a_transport_fails_instead_of_mutating_local_state`
  initially failed because a request designated for another handle still
  mutated the local app.
- TDD green: immediate and deferred dispatch now preserve the designated
  handle, including `WorktreeCreate` and `WorktreeRemove`; a missing non-local
  transport returns `server_transport_unavailable` without local mutation.
- `runtime.rs` records that socket ingress has already reached its owning
  server and intentionally stays on the local handler instead of re-entering
  the outbound transport seam.
- `cargo fmt --check`, macOS clippy, and Windows-target clippy passed.
- Full unit binary produced `3147 passed; 1 failed; 1 ignored`; the sole failure
  was the whitelisted graphics-stream timing test and its exact isolated rerun
  passed.
- All 93 Python maintenance tests, 17 integration asset tests, and 12 plugin
  marketplace tests passed.
- Commit: `1fb5365` (`feat: add per-server API dispatch transport`).

### Phase 0 step 3 — completed

- TDD red: the two projected-workspace invariant tests failed to compile because
  `Workspace::projected` accepted exactly one `Tab` and could not reject a
  tabless collection or normalize an invalid active-tab reference.
- TDD green: `cargo test --bin herdr projected_` passed all four focused tests.
  Empty projected state renders, tabless workspaces return `None`, and a partial
  payload with an invalid active-tab index falls back to its first real tab.
- The constructor assigns public pane numbers across every projected tab and
  returns only workspaces satisfying `Workspace::assert_invariants_for_test()`.
- `cargo fmt --check`, macOS clippy, and Windows-target clippy passed.
- Full unit binary produced `3150 passed; 1 failed; 1 ignored`; the sole failure
  was the whitelisted graphics-stream timing test and its exact isolated rerun
  passed.
- All 93 Python maintenance tests, 17 integration asset tests, and 12 plugin
  marketplace tests passed.
- Commit: `c1703ce` (`fix: reject tabless projected workspaces`).

### Phase 0 step 6 — completed

- Recorded D8 and D9 in the plan before acting, as required: per-mode ownership
  governs binding lifetime while handlers keep per-arm dispatch; `ModeRouter`
  is the reusable lifecycle core but not a complete semantic dispatcher.
- Re-derived all 21 modes from the `App::handle_key` dispatch table and their
  concrete handlers. The residual audit corrected three classifications:
  `ContextMenu` is `CommitsToOwningServer`; `Settings` and `Navigator` are
  `CommitsToSelectedServer`.
- TDD red: after pinning the newly derived values, the ownership test failed on
  the old `Settings = ClientOnly` classification. The mechanical mode/router
  run then exposed the stale assertion that a context menu must open with no
  server; a context menu necessarily belongs to the item that opened it.
- TDD green: all 34 `client::mode_` tests passed. There is one independently
  named content test per `Mode`, plus completeness and router behavior tests.
  `Prefix` does not forward input; default/no-server `Navigate` and bound-server
  loss remain valid.
- `cargo fmt --check`, macOS clippy, and Windows-target clippy passed.
- Full unit binary produced `3170 passed; 1 failed; 1 ignored`; the sole failure
  was the whitelisted graphics-stream timing test and its exact isolated rerun
  passed.
- All 93 Python maintenance tests, 17 integration asset tests, and 12 plugin
  marketplace tests passed.
- Commit: `c6841e7` (`fix: finish federated mode ownership audit`).

### Phase 0 step 9 — completed

- Added `direct_mutation_twins_remain_test_only`, which inspects
  `navigate.rs` and `modal.rs` and requires an immediately preceding
  `#[cfg(test)]` on all seven named direct-state mutation helpers.
- The first test run exposed that `handle_navigate_key` also has a production
  `App` method; the test was corrected to select the later free-function twin
  rather than weakening the assertion. Its exact rerun passed.
- `cargo fmt --check`, macOS clippy, and Windows-target clippy passed.
- Full unit binary produced `3171 passed; 1 failed; 1 ignored`; the sole failure
  was the whitelisted graphics-stream timing test and its exact isolated rerun
  passed.
- All 93 Python maintenance tests, 17 integration asset tests, and 12 plugin
  marketplace tests passed.
- Commit: `5edc999` (`test: fence direct state mutation helpers`).

### Phase 0 step 10 — completed

- Classified as refactor-risk because the stable workspace ID helper feeds API,
  input, event, plugin, worktree, layout, and terminal-target surfaces.
- TDD red: changing `public_workspace_id` to `Option<String>` made the compiler
  enumerate 52 production callers and then 34 test callers that still assumed
  unchecked indexing.
- TDD green: valid indices preserve the exact stable workspace ID; `usize::MAX`
  returns `None` without panicking. Fallible builders propagate `None`, API
  handlers return their existing not-found errors, stale event paths skip the
  event, and callers already holding a validated `Workspace` use its `id`.
- Focused API validation passed 194 tests; its two sandboxed failures were
  plugin-directory `Operation not permitted` errors and both pass as part of
  the outside-sandbox full suite.
- `cargo fmt --check`, macOS clippy, and Windows-target clippy passed. No
  production `unwrap` or `expect` was introduced.
- Full unit binary produced `3173 passed; 1 failed; 1 ignored`; the sole failure
  was the whitelisted graphics-stream timing test and its exact isolated rerun
  passed.
- All 93 Python maintenance tests, 17 integration asset tests, and 12 plugin
  marketplace tests passed.
- Commit: `26728a8` (`fix: bounds-check public workspace IDs`).

### Phase 0 — completed

All remaining prerequisites (steps 1, 2, 3, 6, 9, and 10) are committed and
their per-step done-when checks are green. Previously closed steps 4, 5, 7, and
8 remain intact.
## Phase 1 step 1 — SessionModel projection

- Added `client::projection` with PTY-free `SessionModel` →
  `Workspace`/`Tab`/`PaneState`/`TerminalState` projection.
- Added a bidirectional, handle-qualified public-pane ↔ internal-`PaneId` map;
  identical pane ids from two servers remain distinct.
- Preserved workspace labels/CWD/Git/worktree/tokens, tab labels/order/focus,
  and pane CWD/labels/agent presentation/status/tokens/revision.
- Invalid workspaces with no usable tab/pane are omitted without violating the
  `Workspace` non-empty invariant.
- Audited and recorded two gaps: exact layout/zoom is not in `SessionModel`,
  and `WorkspaceInfo.label` does not expose custom-name provenance. Both are
  routed to Phase 5; the interim layout retains every pane deterministically.
- TDD evidence: projection tests failed before the implementation existed;
  3 focused tests now pass.
- Validation: `cargo fmt --check`, Linux clippy with `-D warnings`, Windows
  clippy target with `-D warnings`, and focused projection tests all pass.
## Phase 1 step 2 — merged state and stable focus

- Added `PerServerFacts`, storing active focus as a qualified `WorkspaceId`
  rather than a merged vector position.
- Added `FederatedProjection` and merged projected workspaces/terminals.
- Active/selected indices are derived by stable-id lookup after merging and can
  be re-synchronised after reordering.
- TDD evidence: the reorder/focus test failed before the merge types existed;
  all 4 projection tests now pass.
- Validation: formatting, Linux clippy with warnings denied, and focused tests
  pass; Windows clippy is run before the step commit.
## Phase 1 step 3 — semantic determinism gate

- Ungated `ui::determinism` from test-only compilation.
- Replaced trimmed symbol rows with fixed-size `SemanticFrame` rows containing
  `(symbol, fg, bg, modifiers)` for every cell.
- `differing_rows` now asserts equal heights before comparing rows.
- Added `snapshot_with_runtimes`; `snapshot` is its empty-registry wrapper, and
  both compute view before rendering with the same registry.
- Added tests for style capture, exact row width, empty-wrapper equivalence,
  and the previously silent height mismatch. The height test failed first, as
  expected, against the old zip comparator.
- Added the Phase 1 gate: projected client and server chrome are cell-identical
  outside `view.terminal_area` at 80x24, 120x36, and 200x55.
- The gate exposed `TabInfo.label` custom-name provenance as a real input gap;
  ordinary numeric auto-labels are preserved and the ambiguous explicit
  numeric-name case is now routed to Phase 5.
- Validation: 11 determinism tests, 4 projection tests, formatting, Linux
  all-target clippy, Windows clippy, and the full Rust suite pass. Full result:
  3182 passed, 0 failed, 1 ignored.
## Phase 2 step 0 — config ownership inventory

- Added executable `CONFIG_FIELD_OWNERSHIP`; a source-characterization test
  extracts every direct `self`/`self.state` assignment from
  `App::apply_live_config` and requires exact set equality and uniqueness.
- Derived population: 53 fields (31 client, 11 server, 11 both); no estimated
  or ellipsis entry remains.
- Added explicit Settings targets: theme, sound, toast, agent-border labels,
  agent sorting and prefix input-source preferences persist client config;
  pane-history and recommended-integration installation target the selected
  server.
- TDD evidence: the inventory test first failed with all 53 assignments listed
  against an empty inventory, then passed after classification.
- Validation: 2 ownership tests, formatting, and Linux all-target clippy pass;
  Windows clippy is run before commit.
## Phase 2 step 1 — standard client render and ViewState

- Added production `client::render::render_client_frame`, which calls
  `compute_view_without_resizing_panes` and
  `render_with_runtime_registry` into a local full-terminal buffer.
- `ViewState`, pane geometry and split geometry now implement exact structural
  comparison; client/server computation on the same `AppState` is equal at
  80x24, 120x36 and 200x55.
- Replaced `ClientChrome`'s bespoke tree-only sidebar painter with the standard
  AppState renderer. Pane composition and `ChromeGeometry` now use the locally
  computed `view.terminal_area`, including desktop/mobile/tab-row geometry.
- ClientChrome rebuilds projected AppState after API-model changes while
  retaining client config and interaction state; pane and terminal ids remain
  stable through `ProjectionIds`.
- Added `AppState::projected_for_client` / `apply_client_config` for every
  client/both presentation input used by the frame. A local config reload now
  refreshes active client chrome without discarding session projection.
- Validation: exact three-size ViewState test, client config/resize tests, all
  344 non-ignored client tests, formatting, Linux all-target clippy and Windows
  clippy pass. Full suite: 3185 passed; the sole known load-sensitive graphics
  test failed under load and passed exact isolation; 1 ignored.

## Phase 2 step 2 — frame transport benchmark

- Added an ignored, release-mode benchmark at a realistic 16-pane, 200x60
  frame. It measures the same protocol encode/decode round trip for pane-only
  and full-terminal frames, plus the local client render cost.
- Measured over 300 iterations: local render 0.336ms/frame; pane-only transport
  0.476ms/frame; full-frame transport 0.579ms/frame.
- Full-frame overhead was 21.6% (0.103ms/frame). It exceeds R3's 5% relative
  threshold, so D11 keeps pane-only server frames.
- Command:
  `ZIG=/Users/innokentii/.local/share/ottrtl/zig-0.15.2/zig cargo test --release --bin herdr client::render::tests::benchmark_full_frame_against_pane_only_at_sixteen_panes -- --ignored --exact --nocapture`
- Commit: `344b68e` (`perf: keep pane-only client frame transport`).

## Phase 2 step 3 — A1-A14 render and view contracts

- Added all fourteen named contracts against the production client renderer.
  Every positive case compares glyph, foreground, background and modifiers
  outside `view.terminal_area` against the standard server renderer.
- A1-A13 cover expanded/collapsed/sidebar agent states, hit areas, two section
  splits, mobile chrome, tab counts and overflow controls, toast/copy/config
  notices, empty state, and pane/split geometry. A14 proves a popup renders with
  its server runtime and is absent from the PTY-free client frame.
- TDD red: the config-diagnostic sanitizer test first failed to compile because
  the render boundary had no sanitizer. `render_config_diagnostic` now strips
  control characters before measuring or drawing each line; the 14-contract
  sweep and the focused sanitizer test pass.
- Validation: formatting, Linux all-target clippy, Windows-target clippy, 14
  A-contract tests, 93 Python maintenance tests, 17 integration asset tests and
  12 marketplace tests pass. Full Rust suite: 3200 passed, 2 ignored; the sole
  whitelisted graphics-stream timing test failed under full load and passed its
  exact isolated rerun.
- Commit: `68b0696` (`fix: complete client chrome render contracts`).

## Phase 2 step 4 — overlay contracts

- Added an exhaustive table covering all 20 overlay-bearing `Mode` variants.
  Each fixture opens real mode content and compares the complete client frame
  to the server frame, which is stronger than the required comparison outside
  `terminal_area` and covers the bottom bars inside it.
- B1 asserts Navigator detail is `alpha · 1 panes`, not blank or placeholder;
  B2 asserts ConfirmClose names `alpha`; B3 compares the complete mobile
  Navigate switcher and asserts its `alpha` content.
- `Mode::Terminal` has an explicit negative assertion for overlay markers.
- Validation: the four overlay/B tests and the Terminal negative test pass;
  formatting, Linux all-target clippy and Windows-target clippy pass.
- Commit: `5597b5f` (`test: cover every client chrome overlay`).

## Phase 2 step 5 — hover and animation

- Re-ran the production mouse-path hover contracts: GlobalMenu and ContextMenu
  highlights move; Settings selection and Onboarding state deliberately do not.
  The existing drag hover-only negative contract also remains green.
- Added the client/server animation comparator with a working agent visible in
  Navigator. Frames are full-frame identical at fixed tick 3 and demonstrably
  differ at tick 11 (the spinner advances every eight ticks).
- Validation: the animation test and all five hover-filter tests pass;
  formatting, Linux all-target clippy and Windows-target clippy pass.
- Commit: `7efe998` (`test: pin client chrome hover and animation`).

## Phase 2 gate — single-peer federation restored

- Added a process-level integration test using two isolated, PID-registered
  Herdr servers and a real PTY client invoked with an absolute-socket
  `--federate remote=...` target.
- The first deterministic screen assertion exposed a false setup: debug builds
  read `herdr-dev/config.toml`, while the test had written `herdr/config.toml`,
  so the frame was still server-drawn and contained only `local-gate`.
- Correcting the config directory enables production client chrome; decoded PTY
  output then contains both `local-gate` and `remote-gate`.
- Validation: the exact gate passed, all 13 `client_mode` integration tests
  passed serially, formatting passed, macOS all-target clippy passed with
  warnings denied, and Windows binary clippy passed with warnings denied.
- Commit: `6100ae4` (`test: restore federated client chrome gate`).

## Phase 3 step 1 — shared mouse action seam

- TDD red: the exhaustive client/server mouse contract failed to compile
  because `MouseAction` and `AppState::handle_mouse` were private to
  `app::input`, and `ClientChrome` had no mouse entry point.
- Exposed the semantic action and pure state handler within the crate, then
  added `ClientChrome::handle_mouse` with an empty runtime registry. It invokes
  the exact server-TUI state path rather than duplicating hit-testing.
- The contract exhaustively destructures all 15 `ViewState` fields and supplies
  one concrete desktop/mobile mouse probe per field. Action discriminants match
  the server-state path and the comparison is asserted non-vacuous.
- Validation: the exact contract, formatting, macOS all-target clippy and
  Windows binary clippy pass with warnings denied.
- Commit: `3344171` (`feat: share chrome mouse actions with clients`).

## Phase 3 step 2 — bound versus client input routing

- TDD red: the two-server terminal and Navigate routing tests failed to compile
  before a client input router or routed-input effects existed.
- Added an I/O-free router that preserves original terminal bytes only for
  `BoundToFocusedServer`; Terminal input aimed at server B yields exactly one
  `Forward { handle: "server-b" }` effect, never server A.
- Navigate input is parsed into client events and produces no wire effect.
  Missing bound targets produce an explicit refusal instead of guessing.
- Validation includes one explicit case for every ownership class; formatting,
  macOS all-target clippy, and Windows binary clippy pass with warnings denied.
- Commit: `12451ad` (`feat: route bound input by server handle`).

## Phase 3 step 3 — production ownership split

- Wired the ownership router into both Unix byte input and Windows semantic
  input in the real client loop. Bound input is forwarded only when its handle
  is the attached primary peer; a not-yet-connected remote pane wire is refused
  explicitly instead of falling through to the primary server.
- All client-only, owning-at-entry, and selected-at-commit modes are retained as
  client semantic events. Mouse events already run through the shared Phase 3
  step 1 state path; the remaining mode handlers are completed in step 5.
- Removed the module-wide dead-code allowances from `mode_ownership` and
  `mode_router`; production routing now consumes the exhaustive ownership
  match. Test-only completeness/loss helpers are compile-gated individually.
- Validation: all ownership-router tests, formatting, macOS all-target clippy,
  Windows binary clippy, and the real federated process gate pass.
- Commit: `0383ceb` (`feat: apply mode ownership in client input`).

## Phase 3 step 4 — per-server semantic API transport

- TDD red: the immediate/deferred two-server contract failed to compile before
  a production client API transport and route control existed.
- Added a per-handle JSON API transport and installed it into a PTY-free `App`
  owned by interactive `ClientChrome`. Qualified workspace/tab/pane IDs choose
  the authoritative server and are stripped back to that server's public ID at
  the wire boundary; create-style requests without an ID use the selected mode
  target.
- The two-socket fixture deliberately sets the opposite selected default:
  immediate `WorkspaceFocus("b/w9")` reaches only B as `w9`, while deferred
  `WorktreeRemove("a/w2")` reaches only A as `w2`. This exercises both Phase 0
  dispatch seams rather than covering deferred work by analogy.
- Client semantic events now run through the projected `App` dispatcher, with
  its synchronous request flags drained after each batch and no PTY runtimes.
- Validation: the socket fixture, formatting, macOS all-target clippy, Windows
  binary clippy, and the federated process gate pass.
- Commit: `88b9dab` (`feat: dispatch client actions by server handle`).

## Phase 3 step 5 — all-mode production behavior sweep

- Added an exhaustive `ALL_MODES` behavior sweep. For each of the 21 modes it
  first asserts the recorded ownership route, then either preserves opaque
  bound input or executes a harmless Escape through the real projected `App`
  production handler and drains its client action flags.
- The sweep covers all four ownership variants and fails mechanically when a
  new `Mode` is added without entering `ALL_MODES` and its exhaustive ownership
  match.
- `ColorPicker` remains client-local by D7: its accent changes presentation
  state and needs no server API. No other handler was found unroutable at this
  step; owning and selected server intents go through the transport from step 4.
- Validation: the 21-mode production sweep, formatting, macOS all-target
  clippy, and Windows binary clippy pass with warnings denied.
- Commit: `74fc88a` (`test: exercise every client input mode`).

## Phase 3 step 6 — cross-handle drag decision

- Recorded D12: reject cross-handle workspace and tab drops. Reorder APIs are
  server-local; pretending either operation can migrate live pane processes
  would be destructive and non-atomic.
- Made the existing drag decision explicit about the dragged entity kind.
  Separate workspace and tab tests both return `CrossServerRefused` naming the
  source and destination handles, while same-handle drops retain reorder/no-op
  behavior.
- Validation: all 9 client drag decision tests pass.
- Commit: `96088aa` (`fix: refuse cross-server tab and workspace drops`).

## Phase 3 step 7 — drag routing sweep

- Added an exhaustive drag-surface router and exercised all 10 supported
  `DragTarget` classes for both `local` and `remote` owners (20 cases).
  Workspace, tab, and pane-split commits retain their server handle; seven
  presentation scroll/divider drags remain client-local.
- `PaneScrollbar` is the single explicit exclusion for both handles. Projected
  clients have no pane runtime scroll metrics, so manufacturing a hit here
  would be false precision.
- Validation: all 11 drag tests, macOS all-target clippy, and Windows binary
  clippy pass with warnings denied.
- Commit: `4f0c718` (`test: sweep client drag routing surfaces`).

### Phase 3 — completed

- All seven step contracts pass. The phase-wide client suite passed outside the
  sandbox: 374 passed, 0 failed, 2 ignored. The sandbox-only run's seven
  failures were all `Operation not permitted` socket binds and disappeared
  unchanged with socket permission.

## Phase 4 step 1 — live multi-peer wires

- Promoted `federated_runner` into the production client loop. Each additional
  peer derives its client socket from its API socket, performs an independent
  semantic-frame handshake, receives its own `ChromeGeometry`, and keeps a
  handle-addressed writer plus reader thread. SSH federation now forwards both
  the API and client sockets in one tunnel.
- The already-attached primary stream feeds the same `FederatedClient`, so
  primary and remote messages share fairness and global arbitration. Remote
  input, resizes, and chrome geometry route to the named writer rather than
  falling through to the primary server.
- Retained the latest pane frame per handle. API-only chrome changes and
  focused-peer loss repaint from that cache, avoiding a freeze while a quiet
  surviving pane waits to emit output.
- Wire fixture: two real sockets receive distinct handshakes and geometry;
  after one closes, only its handle becomes `Lost`, input still reaches the
  survivor, and the survivor returns a new frame.
- End-to-end gate: two PID-registered Herdr servers plus a PTY client rendered
  both workspaces; after terminating the remote server, creating
  `local-survivor` on the primary rendered successfully and the client remained
  alive.
- Validation: `client::` suite 375 passed / 0 failed / 2 ignored; the focused
  PTY gate passed; macOS all-target clippy and Windows binary clippy passed with
  warnings denied.
- Commit: `52ca3c1` (`feat: connect federated client wires`).

## Phase 4 step 2 — fair service queues

- The production runner now services every handle through the existing
  rotating `FederatedClient` cursor and one-slot render inbox. Control traffic
  remains lossless; stale renders coalesce per peer, so a saturated server
  cannot consume another server's turn.
- Retired module-wide dead-code allowances from `federated_client` and `inbox`;
  test-only queue diagnostics are now compile-gated individually and the unused
  duplicate API-event fold was removed.
- The control-limit saturation contract
  `a_server_with_a_backlog_cannot_starve_another` passes, along with all 10
  federated-client and all 7 inbox tests.
- macOS all-target clippy and Windows binary clippy pass with warnings denied.
- Commit: `2df982e` (`refactor: activate federated service queues`).

## Phase 4 step 3 — global and modal arbitration

- Retired the arbitration module's dead-code allowance. Clipboard, window
  title, mouse capture, Kitty report-all mode, and prefix input source now each
  have a named focused/unfocused ownership test; background clipboard writes
  still surface the stricter `Refused` trust result.
- Appended `ServerMessage::ConfigDiagnostic` without shifting existing wire
  indexes. The server sends edge-triggered, per-client diagnostics filtered for
  server-vs-local keybindings and explicitly sends clears.
- The federated driver retains diagnostics from every server. Only the focused
  server's warning becomes `AppState.config_diagnostic`; each background
  warning produces an attention dot on that server header and remains
  available when focus moves.
- D4 gate: two simultaneous diagnostics assert one focused modal and one
  background attention fact/dot. The server transport test also decodes the
  distinct warnings delivered to local- and server-keybinding clients.
- Validation: client suite 381 passed / 0 failed / 2 ignored; the server socket
  test passed outside the sandbox; macOS all-target and Windows binary clippy
  passed with warnings denied.
- Commit: `64121e2` (`feat: arbitrate federated server modals`).

## Phase 4 step 4 — collision-safe pane identity

- Audited every `PaneId` holder with the plan's mechanical search. Client
  projection remains the boundary where server-local string pane ids become
  process-local numeric ids; every `(handle, public pane id)` receives a unique
  allocation.
- Added the missing load-bearing reverse map to `AppState` and `app/ids.rs`.
  Pane API actions now recover the exact qualified source id instead of
  regenerating an id from a process-local pane number; the per-handle API
  transport strips the qualifier at dispatch.
- Strengthened the collision test with two servers both reporting pane `1`:
  internal ids differ, reverse API ids are exactly `alpha/1` and `beta/1`, and
  each `Tab.root_pane` resolves the cwd from its own server's terminal rather
  than silently borrowing the collision partner.
- Retired dead-code allowances from projection, federation, and graphics-id
  mapping; obsolete test-only convenience methods were compile-gated or
  removed.
- All 4 projection tests, macOS all-target clippy, and Windows binary clippy
  pass with warnings denied.
- Commit: `884c70a` (`fix: preserve federated pane identity`).

## Phase 4 step 7 — federated trust boundary

- Added a single ingress sanitizer for remote API schema values and semantic
  wire messages. Control characters are removed and remote text is bounded to
  512 Unicode scalars before it enters `SessionModel`, frame cells, window
  titles, notifications, shutdown reasons, or config diagnostics.
- `SessionModel` applies the same sanitizer to both initial snapshots and live
  events, so resync cannot reintroduce unsafe data. Terminal ANSI and Kitty
  graphics remain protocol payloads; federated pane wires negotiate semantic
  frames instead of trusting remote ANSI.
- Adversarial snapshot and event tests inject cursor-moving escapes, CR/LF,
  OSC title bytes, and 10,000-character labels. Stored values contain no
  controls and remain bounded; the generic sanitizer contract is tested
  independently as well.
- macOS all-target and Windows binary clippy pass with warnings denied.
- Commit: `b9c13bf` (`fix: sanitize federated data on ingest`).

## Phase 4 step 8 — projections are never persisted

- Added an explicit persistence capability to pure `AppState`. Normal server
  and monolithic states are persistable; `AppState::projected()` is not.
  `mark_session_dirty()` now refuses to dirty a projection at the source, so a
  later caller cannot accidentally schedule or save the merged multi-server
  workspace list as a local session.
- The regression test invokes both the raw dirty marker and a real destructive
  state action (`close_selected_workspace`) against projected state; neither
  can set `session_dirty`. Existing action tests retain persistable `test_new`
  semantics.
- macOS all-target and Windows binary clippy pass with warnings denied.
- Commit: `e4a8d21` (`fix: keep projected sessions nonpersistent`).

## Phase 4 step 6 — event-gap recovery

- Added a monotonic delivery sequence to every event written by an
  `events.subscribe` connection. The sequence is per connection, so filtered
  event kinds cannot create false gaps and every delivered JSON envelope is
  contiguous.
- `ApiChromeSource` tracks the sequence. Any duplicate, rewind, or skipped
  value triggers an immediate authoritative workspace/tab/pane resnapshot;
  older servers without the additive field continue through the compatibility
  path.
- The injected-gap test proves both detection and convergence by replacing a
  stale model with an authoritative snapshot. The real subscription disconnect
  test and macOS/Windows clippy gates pass.
- Commit: `494fba6` (`fix: recover federated chrome event gaps`).

## Phase 4 step 5 — per-server state ownership

- Added a handle-keyed `ServerScoped<T>` store and moved federated config
  diagnostics onto it, preventing a background server's modal fact from
  overwriting another server's value.
- Added a production `TargetedRequest<T>` envelope at the JSON API transport
  boundary. Every UI request is paired with its resolved server handle before
  serialization, including creation and config requests that carry no object
  id from which a handle could be inferred.
- Added one named isolation test for every §3.1 fact and every member of the
  complete 13-field `request_*` family: 30 passed. The real Unix-socket test
  confirms immediate and deferred requests reach their designated peer.
- macOS all-target and Windows binary clippy pass with warnings denied.
- Commit: `de43f99` (`refactor: enforce per-server state ownership`).

## Phase 5 step 1 — pane state-change sequence

- Added optional `state_change_seq` to `PaneInfo`, populated from the terminal
  and retained when a remote pane is projected back into `TerminalState`.
- API response, schema round-trip, and projection tests cover a positive
  sequence while preserving the distinct absent case.
- Commit: `34cdacd` (`feat: expose pane state change sequence`).

## Phase 5 step 2 — absent agent sequence

- Changed `AgentInfo.state_change_seq` from a defaulted integer to an optional
  value and removed the `unwrap_or(0)` collapse.
- Prompt-wait fencing now distinguishes no fence, an absent baseline, and a
  numeric baseline. The priority-sort regression proves `None` and `Some(0)`
  take their intended different positions.
- Commit: `0b01134` (`fix: preserve absent agent change sequence`).

## Phase 5 step 3 — rename provenance

- Added additive optional `custom_name` fields to `WorkspaceInfo` and
  `TabInfo`; server responses populate them directly and projection no longer
  guesses provenance from an effective label.
- Existing rename dialogs now prefill only a user-set name. Tests separately
  cover an unnamed workspace, an unnamed tab, and a tab explicitly named `1`.
- Regenerated `docs/next/api/herdr-api.schema.json`; the artifact-current test
  passes normally after regeneration.
- Commit: `8a4070a` (`feat: expose custom name provenance`).

## Phase 5 step 4 — client-local color ownership

- The mode audit records ColorPicker as deliberately client-local: workspace
  and tab colors affect client presentation and require no server API.
- Fixed the resulting refresh edge: projection now carries colors by stable
  qualified workspace identity and tab number across authoritative API
  resnapshots. The regression confirms both workspace and tab colors survive.
- macOS all-target and Windows binary clippy pass with warnings denied.
- Commit: `ece78c6` (`fix: retain client-owned federated colors`).

## Final cleanup — dead-code enforcement

- Removed every remaining module-wide `allow(dead_code)` under `src/client`.
  Production code is warning-clean; proof-only ownership/layout modules and
  helpers are explicitly test-compiled, and unused duplicate helpers were
  removed.
- macOS all-target and Windows binary clippy pass with warnings denied.
- Commit: `a975f6c` (`refactor: retire client dead code allowances`).

## Final verification

- `cargo fmt --check`: passed.
- `cargo clippy --all-targets --locked -- -D warnings`: passed with the pinned
  Zig 0.15.2 binary.
- Windows target clippy (`x86_64-pc-windows-msvc`, SIMD disabled): passed with
  warnings denied.
- Full main-binary suite: 3261 passed, 2 ignored, and only the explicitly
  whitelisted load-sensitive graphics-stream test failed; that exact test
  passed in isolation. A second terse run reproduced the same single known
  failure and no other failure.
- All nine standalone integration targets were invoked explicitly after the
  unit target: 90 passed, 0 failed. The macOS-gated CLI and auto-detect targets
  correctly contained zero tests; `client_mode` passed all 13 cases.
- Maintenance suites: Python 93 passed; integration assets 17 passed (socket
  fixtures outside the sandbox); plugin marketplace 12 passed.
- Generated next API schema is current. Tracked worktree is clean; `.omc/`
  remains intentionally untracked as the local plan/run artifact.
