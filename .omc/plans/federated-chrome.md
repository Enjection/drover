# Federated chrome: rendering the whole TUI client-side

**Status: implemented, then independently verified.** Phases 0-5 landed in 38
commits (`519884d..a975f6c`, 74 files, +5434/-504). §0c is the autonomy
contract; §0b holds the user's decisions; §2.7 turns the render inventory into
assertions.

An independent verification pass on 2026-08-01 confirmed the suite, the flag
gating, the dead-code retirement, the `cfg(test)` fences, the trust boundary and
the transport benchmark — and **found one real coverage gap, since fixed**: the
§2.7 A-checks were rendering both halves from the same hand-built `AppState`, so
they compared the standard renderer with itself and passed with the projection
broken outright. Proven by mutation, not by reading. See §9.

Nine adversarial review rounds. Every code claim below was verified against
source and every quoted command was run.

**Preflight — re-run these first; each is a premise the plan rests on:**

| Command | Expected |
| --- | --- |
| `git grep -n 'Workspace::new' src/ \| grep -v '^src/workspace.rs'` | 4 lines; 3 are in `mod tests` |
| `grep -rEn 'mode_router\|mode_ownership\|ModeRouter\|ModeOwnership\|needs_a_server\|ALL_MODES' src/ tests/ \| grep -v '^src/client/mode_'` | 2 lines — `src/client/mod.rs:28,29` |
| `git grep smallest_reported_pane_area HEAD` | non-empty — landed in `b88ac36` |
| `git status --short` | clean apart from untracked `.omc/` |

If any differs, the section citing it is stale — fix the plan before the code.

Note the second row is **already stale by design**: `mode_ownership.rs` gained a
fourth variant and a per-mode pin test in `519884d`, so the two-line count still
holds but the file it describes has changed. Re-read it, do not trust §1.2's
description of it.

Supersedes `experimental.client_chrome`, which drew a workspace tree while the
server cropped its chrome to a client-reported pane rect. That lost the tab bar,
agents panel and every sidebar control, and would next have clipped the overlays
that render to `frame.area()`.

---

## 0. Executing this plan — read before touching anything

None of this is derivable from the repo. It cost real time to learn.

### Reading the citations in this plan

**Line numbers are stale.** 38 commits (74 files, +5434/−504) landed after §1-§4
were written. Treat every `file.rs:NNN` as "roughly here, verify by symbol name".
Symbol names were checked and are accurate; offsets were not.

**Bare filenames are ambiguous — eight resolve to more than one real file.**
Resolve them this way, never by guessing:

| Written as | Means | Also exists (do NOT use) |
| --- | --- | --- |
| `input/mod.rs` | `src/app/input/mod.rs` | **`src/input/mod.rs`** — a real 15-line file |
| `modal.rs`, `mouse.rs`, `navigate.rs`, `overlays.rs` | `src/app/input/<name>` | — |
| `terminal.rs` | `src/app/input/terminal.rs` | `src/pane/terminal.rs` |
| `state.rs` | `src/app/state.rs` | `src/pane/state.rs`, `src/terminal/state.rs` |
| `actions.rs` | `src/app/actions.rs` | `src/integration/actions.rs` |
| `api.rs` | `src/app/api.rs` | `src/cli/api.rs` |
| `runtime.rs` | `src/app/runtime.rs` | 3 others |
| `sidebar.rs` | `src/ui/sidebar.rs` | `src/config/sidebar.rs`, `src/app/input/sidebar.rs` |
| `panes.rs` | `src/ui/panes.rs` | `src/api/schema/panes.rs`, 2 others |
| `workspace.rs` | `src/workspace.rs` | `src/cli/workspace.rs` |

`input/mod.rs:94` resolved against `src/input/mod.rs` lands in a 15-line file
that has nothing to do with key dispatch. All 330 line citations were checked
mechanically and every one is in range **once resolved by this table**.

### Safety — two hard rules

1. **There is a live herdr server running the user's own agents.** Do not stop,
   restart, or hand off any server you did not start. `herdr server live-handoff`
   would update the running binary but moves live panes — do not run it.
2. **Never `pkill`, `killall`, or any pattern-based kill.** A `pkill -f herdr`
   killed the user's live server once already. Record the PID when you spawn
   something and kill only that PID.

### Build

Zig is required by the vendored libghostty-vt and is **not** on `PATH`:

```bash
export ZIG="/Users/innokentii/.local/share/ottrtl/zig-0.15.2/zig"
cargo build --release --bin herdr
```

- `~/.local/bin/herdr` is a **symlink** to `target/release/herdr`, so a release
  build immediately changes what the user runs. Their next new session picks it
  up; running sessions keep the old binary.
- **`cargo test` and `cargo clippy` do not rebuild the binary.** Build explicitly
  before any pty capture, or you will screenshot the previous build and conclude
  a fix did not work.
- **Cross-compiling clobbers the host build.** `cargo zigbuild --target
  x86_64-unknown-linux-musl` writes the musl `.a` into the shared
  `vendor/libghostty-vt/zig-out`, overwriting the macOS one. To recover:
  `rm -rf vendor/libghostty-vt/zig-out && touch build.rs`.

### Test

```bash
just check                      # clippy --all-targets + windows-lint + fmt + nextest
cargo test --bin herdr -- --test-threads=1
```

`just check` (`justfile:31`) is `ci` + `windows-lint`; the Windows pass has no
`--all-targets` (`justfile:28`), so nothing counts as test-only there — a
`#[cfg(test)]`-only helper still has to compile clean.

**Known pre-existing flake**, unrelated to this work: `api::server::
pane_graphics_stream::tests::inactive_owner_cancels_idle_stream_and_dispatches_close`.
Passes in isolation; timing-sensitive under full-suite load. Baseline is
**3143 passing, 1 ignored**.

### Running the CLI from inside a herdr pane

Inherited socket overrides make a debug build talk to the *stable* server. Clear
them:

```bash
env -u HERDR_SOCKET_PATH -u HERDR_CLIENT_SOCKET_PATH cargo run -- <command>
```

Debug builds use config dir `herdr-dev`, release uses `herdr` (`config/io.rs:21`),
so the two do not share state. `HERDR_ENV` (`main.rs:11`) is the nesting guard.

### Live remote for testing

`root@157.180.99.53` runs a build of this branch, reachable as
`--federate ssh://root@157.180.99.53`. It has two throwaway workspaces
(`prod-api`, `prod-db`) created during earlier verification — not the user's real
work and safe to use for non-destructive validation. They predate this run, so
the run must not remove them. The permissions and teardown boundary are stated
in §0c stop condition 6.

### The user's config right now

`~/.config/herdr/config.toml` has `experimental.client_chrome = false`, turned
off after the client-drawn sidebar lost every sidebar control. Phases 2-5 live
behind that flag. Do not turn it on in their config to test — build and run
explicitly instead.

### Committing

`CLAUDE.md` rules that bite here: no `unwrap()` in production; `#[allow]` only
with an explanatory comment; lowercase conventional commits, no emojis, no AI
co-author lines. The default repository rule is to propose the commit message
and get alignment before committing; **§0c grant 1 explicitly waives only that
proposal/alignment requirement for this unattended run.** The acting account is
not `ogulcancelik`, so the external contributor guardrail applies: never open
GitHub issues or PRs.

If the wire protocol changes, compare `src/protocol/wire.rs::PROTOCOL_VERSION`
(currently **18**) against the latest released tag (0.7.5 ships **17**). It is
already ahead, so **do not bump it again**.

---

## 0b. Decisions taken

Recorded 2026-08-01. Each closes a question the plan left open; the sections
they touch are edited to match, so these are the authority where prose disagrees.

| # | Question | Decision |
| --- | --- | --- |
| D1 | Remote panes (step 7, open Q3) | **In — full multiplex.** Every peer gets its own wire connection; panes from any server render side by side. |
| D2 | Fate of `src/client/**` (step 4) | Follows from D1 — see below. |
| D3 | `--federate` during Phases 0–1 | **May break**, fixed by end of Phase 2. No per-commit characterization tests for the flag. |
| D4 | Modal arbitration (open Q4) | **Focused server only.** Others surface as an attention dot on their tree row, openable on demand. |
| D5 | Git subscription cost (open Q5) | Subscribe per peer, but **only while that peer's tree section is expanded**. Folding a server collapses its subscription too. |
| D6 | Latency (open Q1) | Deferred — measure in Phase 2 against R3's budget, not decided up front. |
| D7 | Workspace colour (step 8) | ~~Client-owned, no `WorkspaceInfo.color`~~ — **reversed, see D7a**. |
| D7a | Workspace/tab colour, revised | **Server-owned and exposed over the API.** `WorkspaceInfo.color`, `TabInfo.color`, plus `workspace.set_color` / `tab.set_color` and a `tab.updated` event. |
| D8 | Per-arm vs per-mode routing (open Q6) | **Per-mode lifecycle is sufficient; handlers keep per-arm dispatch.** The four ownership variants express whether entry binds and whether commit targets the opener or current selection. Mixed handlers do not need a second taxonomy: `ContextMenu` is `CommitsToOwningServer`; `Settings` is `CommitsToSelectedServer` because client-preference arms remain local while machine-specific integration installation targets the selected server; `Navigator` is likewise selected-at-commit. |
| D9 | Reuse `mode_router.rs` (open Q7) | **Fold it in as the mode-target lifecycle core, not as a complete dispatcher.** Its no-server `Navigate` state, entry binding, and bound-server-loss fallback are correct after `519884d`. Phase 3 must still wire a production caller and resolve `CommitsToSelectedServer` at each committing handler arm. |
| D10 | Config field and Settings ownership | The mechanically checked `CONFIG_FIELD_OWNERSHIP` table contains all **53** direct fields assigned by `apply_live_config`: 31 client, 11 server, 11 both. Presentation/host Settings actions persist client config; pane-history and integration-install actions target the selected server. |
| D11 | Server frame transport (Phase 2 step 2) | **Keep pane-only.** At 16 panes and 200x60 in a release build, local render cost 0.336ms/frame; pane-only wire encode/decode cost 0.476ms/frame; full-frame cost 0.579ms/frame. Full-frame overhead was **21.6%**, exceeding R3's 5% threshold (absolute delta 0.103ms/frame). |
| D12 | Cross-handle drag (Phase 3 step 6) | **Reject at drop.** Workspace and tab moves are reorder operations within one server; moving live panes/processes between servers is migration, has no `TabMove`/`WorkspaceMove` API, and cannot be represented atomically. The client returns an explicit cross-server refusal and leaves both servers unchanged. |

**D1 is the load-bearing one.** It roughly doubles Phases 2 and 3, and it makes
the one-clipboard / one-title / one-mouse-mode arbitration surface real rather
than hypothetical.

**Open Q9 closes as "it already converges" — no new work.** An earlier draft of
this section claimed the reported pane rect had to become per-peer. That was
wrong, and the error is worth recording because it is the kind D1 invites.

`ClientChrome::pane_area` (`client_chrome.rs:145`) is
`terminal_width - sidebar_width`, by the full terminal height — a property of
**the client's own screen**, not of which server is showing. And only one
server's panes are ever on screen at a time, because a `Tab` owns its layout
tree and a `Tab` lives on exactly one server; there is no split with local panes
on the left and remote on the right. So every peer is told the same
`ChromeGeometry { cols, rows }`, and `smallest_reported_pane_area`
(`server/headless.rs:942`, `b88ac36`) keeps converging: each server only ever
compares clients that draw *its* panes.

One deliberate consequence, stated rather than discovered later: a client
federated to server X reports its geometry to X **even while viewing server Y**,
so it constrains X's pane size without showing X's panes. That is tmux-consistent
— an attached client constrains regardless of which window it is looking at — and
it is what makes switching to X instant instead of triggering a resize storm.

What D1 *does* add here is smaller and differently shaped: `ChromeGeometry` is
sent to one wire connection today (`client/mod.rs:1635`, and again on resize at
`:1806`). Under D1 there are N connections, each needing its own handshake and
its own copy of the same geometry. Phase 0 step 2 puts geometry on the per-handle
transport contract; Phase 4 step 1 implements the N-connection handshake and
fan-out. It is not a separate plan step.

**D7 was reversed on 2026-08-01, in testing.** Client-owned colour meant a
client drawing its own chrome could neither read the accents the server had
persisted nor make a new one stick — every band vanished, and the picker's
change died with the process. The original argument for client ownership was
`CLAUDE.md:50` listing colours as TUI/client; the argument against, recorded at
the time, was that colour is *already* server-persisted
(`persist/snapshot.rs:56,91,296`), so exposing it surfaces existing session
state rather than pushing UI state down. That is now decisive, and the user's
reason settles it: **the common case is one user across several servers, not
several users on one**, so every client agreeing is the wanted behaviour.

Consequences: the client-side colour carry-over in `merge_sessions_with_state`
is removed — with the server authoritative, re-applying a client's previous
value would overwrite the truth. `ColorPicker`, which §4.4 listed as
"unroutable", is now routable and routed.

**D2 — per-module verdicts.** Reachability traced with
`grep -rn '<module>::' src/ --include=*.rs`, excluding the module's own file:

| Module | Lines | Production callers | Verdict |
| --- | ---: | ---: | --- |
| `federated_runner.rs` | 456 | 0 | **fold in** — D1 makes it the transport layer |
| `federated_client.rs` | 423 | 0 (only `federated_runner`) | **fold in** — the I/O-free driver D1 needs |
| `arbitration.rs` | 331 | 0 (only the two above) | **fold in** — extend to cover D4's modals |
| `mode_ownership.rs` | 283 | 0 (only `mode_router`) | **fold in** — corrected in `519884d` |
| `mode_router.rs` | 206 | 0 | **fold in** — read before sizing Phase 3 (open Q7) |
| `drag.rs` | 218 | 0 | **fold in** — already encodes the per-server drag rule (§2.5) |
| `federation.rs` | 475 | live via `client_chrome` | **keep** |

Nothing deletes. Under D1 the whole 1,210-line cone is the thing being built,
not abandoned scaffolding — which is why D1 had to be answered before step 4.
Every one of them carries `#![allow(dead_code)]`; **each allow is retired by the
step that wires its first production caller**, and no module may keep one past
Phase 3.


---

## 0c. Autonomy contract — what an unattended agent may and may not do

Granted 2026-08-01 for an unattended end-to-end run. **These are permissions,
not instructions**: nothing here obliges an agent to act, and every rule in §0
still binds.

### Granted

1. **Commit without proposing the message.** This explicitly waives the
   repository `AGENTS.md` / `CLAUDE.md` per-commit proposal and alignment rule
   **for this run only**. One lowercase conventional commit per plan step, no
   emojis, no AI co-author lines. Message states what changed and why, and names
   the step.
2. **Revert and continue.** If a commit turns `just check` red and the cause is
   not on the flake whitelist, revert that commit, record it under "Reverted"
   in the run log, and move to the next step — *unless* the reverted step is a
   prerequisite of what remains, in which case **stop** (see below).
3. **Decide open questions Q6 and Q7.** Read `mode_router.rs` and judge whether
   per-arm granularity buys anything over `mode_ownership`'s per-mode
   granularity. Write the reasoning and the verdict into §8 as a D-numbered
   decision before acting on it.

### Explicitly NOT granted

- **No push.** Nothing goes to `fork/ottrtl` or any remote. The branch is ~44
  commits ahead; it stays that way. No `git push`, no PR, no issue.
- **No decision reversal.** D1-D7 in §0b were made by the user. Discovering
  evidence against one is a **stop** condition, not a licence to re-decide.
- **No protocol bump.** `PROTOCOL_VERSION` is 18 against a released 17 — already
  ahead. If a change appears to need a bump, that means the change is bigger
  than the plan; stop.
- **No touching `~/.config/herdr/config.toml`**, and no starting, stopping, or
  handing off any server the agent did not itself spawn.
- **`.omc/` stays untracked.** The user declined to track it. The plan therefore
  exists **only in this working tree** — an agent must run here, not in a fresh
  clone or a worktree, or it will not have this file. Do not "fix" this by
  committing it.

### Stop conditions — end the run, write findings, wait

Stop, do not work around:

1. `just check` is red for a reason not on the whitelist, and reverting does not
   clear it.
2. A step's done-when cannot be met after **two** genuine attempts. Two, not
   ten — a third attempt on a failing approach is how a wrong idea gets
   entrenched instead of surfaced.
3. Evidence contradicts a §0b decision, or a stated fact in §1 turns out false.
4. The work requires **aesthetic judgment** — glyphs, spacing, alignment,
   wording, colour. The user has made every such call personally this session
   (fold glyphs, header style, right-alignment, the trailing dash) and none of
   it is testable. Render it, capture it, stop, show it.
5. A prerequisite step was reverted under grant 2.
6. Anything that would touch the user's live server, the user's config, a Git
   remote, or an external machine other than the listed throwaway test host.
   `root@157.180.99.53` is explicitly allowed for non-destructive protocol and
   manual validation using its throwaway workspaces. Do not stop, restart, hand
   off, or reconfigure its existing server, and do not remove anything not
   created during this run. Connection-loss tests must use PID-tracked servers
   spawned by the run, locally or in an isolated runtime on that host.

### Flake whitelist

Exactly one, verified pre-existing and unrelated:

```
api::server::pane_graphics_stream::tests::inactive_owner_cancels_idle_stream_and_dispatches_close
```

Passes in isolation; timing-sensitive under full-suite load. **Baseline: 3143
passing, 1 ignored.** A *second* failure is never a flake — it is a stop
condition until proven otherwise by isolation.

### Run log

Append to `.omc/plans/federated-chrome-run.md`, one entry per step: step number,
commit sha or "reverted", done-when evidence (the command and its output, not a
claim), and anything surprising. This is the handoff artifact — it is what the
user reads instead of the transcript.

### Process hygiene — mechanical, not remembered

Prose rules are what failed before: a `pkill -f herdr` killed the user's live
server. For an unattended run:

- Every spawned herdr goes through the `tests/support/mod.rs` pattern —
  `register_spawned_herdr_pid` / `register_runtime_dir`, isolated runtime dir
  with an owner marker, PID-tracked teardown.
- Manual runs outside the harness get their own runtime dir and an explicitly
  recorded PID, killed by PID.
- **Never** `pkill`, `killall`, `kill %1`, or any pattern or job-spec kill.

---

## 1. What is actually true

### 1.1 Render — holds

`src/ui.rs:442`:

```rust
pub fn render(app: &AppState, frame: &mut Frame) {
    let terminal_runtimes = TerminalRuntimeRegistry::new();   // empty
    render_with_runtime_registry(app, &terminal_runtimes, frame);
}
```

Sidebar, agents panel, tab bar, notifications and the overlays render from an
`AppState` with **zero** runtimes: `Workspace::pane_details` takes only
`&terminals` (`workspace/aggregate.rs:39-44,117`) and `display_name_from` falls
through `terminals` then `identity_cwd` (`workspace.rs:1099-1108,1156-1168`).

Caveat: `render` itself carries `#[cfg_attr(not(test), allow(dead_code))]`
(`ui.rs:441`) — it is the *test* entry point. Production enters at
`render_with_runtime_registry` (`ui.rs:447`). The argument holds, but the
zero-runtime path is exercised only by tests today.

**Prior art pointing the same way:** `compute_view_without_resizing_panes`
(`ui.rs:154-166`), written for non-foreground clients; and
`ChromeWidths`/`split_chrome` (`ui.rs:216-270`), whose doc calls it *"the one
geometry decision a client drawing its own chrome has to make for itself"*.

### 1.2 Input — routed for `NavigateAction`; the classification WAS wrong

> **STALE AS DIAGNOSIS, KEPT AS RATIONALE.** Everything this section reports as
> broken was fixed in `519884d`. `Navigate`, `GlobalMenu` and `Prefix` are
> reclassified, a fourth variant `CommitsToSelectedServer` was added, and every
> one of the 21 modes now has an individually pinned expected value. **Read
> `src/client/mode_ownership.rs` for current truth; read this section only for
> why the taxonomy has four variants instead of three.** Line numbers below no
> longer resolve.
>
> The residual work is Phase 0 step 6: 16 of the 21 pins record *today's* value
> without having been derived from their handler. They are pinned, not verified.


**Verified true.** `App::execute_tui_navigate_action` (`navigate.rs:179`) is the
production `NavigateAction` path, reached from `App::handle_key`
(`input/mod.rs:94`) ← `runtime.rs:121,148`. Its mutating arms are API calls:

| Action | Production method |
| --- | --- |
| `CloseWorkspace` | `close_workspace_idx_via_api` |
| `SwitchWorkspace` | `focus_workspace_idx_via_api` |
| `SwitchTab` | `focus_tab_idx_via_api` |
| `CloseTab` | `close_active_tab_via_api_requires_confirmation` |
| `FocusPane*` | `focus_pane_direction_via_api` |
| `SwapPane*` | `swap_pane_direction_via_api` |
| `Split*` | `split_focused_pane_via_api` |
| `ClosePane` | `close_focused_pane_via_api_requires_confirmation` |
| `Zoom` | `zoom_focused_pane_via_api` |
| `CyclePane*`/`LastPane` | `cycle_pane_via_api` / `last_pane_via_api` |
| also | `focus_pane_internal_via_api`, `focus_toast_target_via_api` |

Method names, not line numbers: the names are exact and greppable, and line
numbers in this table drifted 1-6 lines across earlier drafts.

Funnelling through `app/runtime_mutations.rs:24-178` → `App::dispatch_api_request`
(`app/api.rs:51`). `AppState::split_pane` (`input/mod.rs:790`) has **zero
production callers** — `navigate.rs:1736,1740` are inside a `#[cfg(test)]` fn
(`:1590`), `modal.rs:1012,1028` inside `apply_context_menu_action`, `#[cfg(test)]`
at `modal.rs:856`.

**Verified FALSE as a generalization.** `execute_tui_navigate_action` is one of
21 mode arms in `App::handle_key` (`input/mod.rs:76`). At least two others mutate
`AppState` directly in production:

| Mode | Path | Direct mutation |
| --- | --- | --- |
| `Navigator` | `input/mod.rs:116` → `handle_navigator_key` (`modal.rs:162`, **not** `cfg(test)`) → `actions.rs:775,789` | `switch_workspace` assigns `self.active`/`self.selected` (`actions.rs:1114-1115`) |
| `ColorPicker` | `input/mod.rs:112` → `handle_color_picker_key` (`modal.rs:818`) → `color_picker_apply` (`modal.rs:779`) | `ws.color = choice` (`:787`), `tab.color = choice` (`:793`) |

`ColorPicker` writes `ws.color` (`modal.rs:787,793`) and `Workspace.color` has
**no** counterpart in `WorkspaceInfo` (Phase 5 item 3). **This is not a Phase 0
blocker.**
Resolution: colour is client-owned (`CLAUDE.md:50`), so `ColorPicker` is never
routed and needs no field. The counter-argument is real and stated rather than
buried: colour is already server-persisted (`persist/snapshot.rs:56,91`), so
exposing it would be surfacing existing session state, not pushing UI state down.
**One ground for, one against; the decision goes to `CLAUDE.md:50` as the
project's own rule.** Step 8 records it.

**The mode audit already exists.**
`src/client/mode_ownership.rs:35-67` (committed as `c6decf2`) classifies **all 21
modes** into `ClientOnly` / `CommitsToOwningServer` / `BoundToFocusedServer`,
exhaustively, with completeness compiler-enforced via `dense_index` (`:75-99`)
and `ALL_MODES` (`:105-127`) and tested at `:146`. Its doc says so at `:13-14`.

There is no "18": 21 modes minus the
four discussed leaves 17, or 15 by distinct handler function.

**But that file is WRONG about the busiest mode, and this plan must not adopt
it.** `mode_ownership.rs:43` puts `Mode::Navigate` in the `ClientOnly` group
(`:48`), whose doc promises *"Entering, moving within, and leaving it touch
nothing a server owns"* (`:23-25`). Yet `Mode::Navigate` is precisely the mode
that dispatches **every** `*_via_api` call in the table above —
`input/mod.rs:94` → `handle_navigate_key` (`navigate.rs:123`) →
`execute_tui_navigate_action` (`:179`). Split, close, focus, swap, zoom and cycle
all originate there. The correct value is `CommitsToOwningServer`, whose doc
(`:26-28`) describes it exactly.

The misclassification has already produced routing code: `mode_router.rs:35-40`
starts in `Mode::Navigate` *because* it "needs nothing", `:83` falls back to it on
server loss, and `forwards_input()` (`:89-92`) returns false while in it. Both
files are `#![allow(dead_code)]` (`mode_ownership.rs:16`, `mode_router.rs:13`) so
nothing is broken for users today.

**How it survived:** the completeness test (`:146`) asserts every `Mode` variant
appears exactly once. That verifies the classification's *shape*, never its
*content* — the same error as this plan's, one level down.

**And `Navigate` is not the only wrong arm.** Round 5 found one; fixing only
that one would have been the same sample-to-population error again, so all 21
were opened. Verified by reading each handler via the dispatch table at
`input/mod.rs:91-121`:

| Mode | Committed | Verified actual | Evidence |
| --- | --- | --- | --- |
| `Navigate` | `ClientOnly` | ✗ **`CommitsToOwningServer`** | dispatches every `*_via_api` (`navigate.rs:123`→`:179`) |
| `Prefix` | `BoundToFocusedServer` | ✗ **self-contradictory** | that value makes `forwards_input()` **true** (`mode_router.rs:89-92`), while the mode exists to *capture* the next key and `mode_ownership.rs:64-65`'s own doc says it "suppresses forwarding" |
| `GlobalMenu` | `ClientOnly` | ✗ **commits** | `request_reload_config = true` and `request_detach(state)` (`modal.rs:135-141`) |
| `Settings` | `ClientOnly` | ⚠ **ambiguous** | `save_theme`/`save_sound`/`save_pane_history_persistence` (`input/settings.rs:44-54`) write config — under §3.3, *whose* config? |
| `ColorPicker` | `ClientOnly` | ⚠ **defensible, contested** | CLAUDE.md:50 says colours are client; but `ws.color` is server-persisted (`persist/snapshot.rs:56,91`) |
| the other 16 | — | **NOT VERIFIED in this pass** | labelled, not assumed |

**3 of 21 are provably wrong and 2 more are unresolved — from the 5 examined.**
That rate is why Phase 0 step 6 must re-derive all 21 from the dispatch table
rather than review the file's diff.

So Phase 0 step 6 **corrects** that file; it does not adopt it. And per-mode
granularity is now itself in question: if `Navigate` commits to a server, what is
the correct no-server fallback mode for `mode_router.rs:83`? Nothing else in
`ALL_MODES` obviously qualifies.

**The input population is wider than "modes reached from `input/mod.rs:76`".**
Also production, also unclassified: `App::handle_paste` (`input/mod.rs:125`, from
`runtime.rs:166`) → `paste_into_active_text_input` (`:149-169`) mutating state for
the rename and worktree modes; two pre-dispatch branches at `input/mod.rs:80-82`
and `:84-89`; and the headless family `handle_terminal_key_headless_from`
(`app/mod.rs:1648,1678`), `handle_mouse_event_headless` (`:1694`),
`handle_mouse_from_input_source` (`:1838`). Define the population **by function name, not line range** — ranges have now
drifted three revisions running and both `110-175` and `110-201` cut mid-arm
(`RawInputEvent` has **9** variants, `raw_input.rs:127-142`, and `Unsupported`
falls outside both bounds). The population is:
`App::handle_raw_input_event`, `App::route_client_events_from`,
`App::handle_non_terminal_key_headless`, `App::handle_mouse_event_headless`.
Note `sync_prefix_input_source` (`app/mod.rs:891-910`) runs on **every** input
event and emits `AppEvent::PrefixInputSource`, whose own comment says the
foreground applies the switch — a per-handle decision both earlier bounds missed.

Also verified: ~13 arms in `execute_tui_navigate_action` mutate `self.state`
directly (`navigate.rs:193,201,207,222,251,256,257,274,281,370,375,377`). Most
are legitimately client-local per §3.2, but `:222` (`self.state.selected = ws_idx`)
and `:193/201/207` (worktree request indices — see §3.1) are not.

**`handle_terminal_key` is out of the seam entirely.** `Mode::Terminal` — the
*default* mode — routes to `input/mod.rs:92` → `terminal.rs:56-60`, which needs
`lookup_runtime_sender(...).try_send_bytes(...)`. Under §1.1's zero-runtime
premise every keystroke into a pane is dropped. This is the same question as
Open Q3 (remote panes) and is promoted to a Phase 0 gate.

`AppState::handle_mouse` (`mouse.rs:103`) is an `AppState` method and reusable,
but it returns a `MouseAction` the App layer routes at `input/mod.rs:445-500` —
a second routing layer per-handle dispatch must also cover.

### 1.3 Sizing

| Surface | Raw | Non-test | Reuse |
| --- | ---: | ---: | --- |
| `src/ui/**` + `ui.rs` | 14,195 | ~9,000 | render: yes |
| `src/app/input/**` | 19,673 | ~9,700 | mouse yes; `NavigateAction` routed; 17 modes to reconcile (§1.2) |
| Existing `src/client/**` | 14,652 | ~8,300 | see Phase 0 |

All three were
guesses. The render side is ~9,000 lines of genuine reuse. **The input side
cannot be sized until Phase 0 step 6 reconciles the 17 remaining modes** — and no
revision should quote a figure for it before then.

---

## 2. Inventory of what the client must render

### 2.1 Persistent chrome

| Element | With empty runtimes | Note |
| --- | --- | --- |
| Sidebar expanded/collapsed | **yes** | spaces, agents panel, new/menu, dividers |
| Mobile header | **yes** | |
| Tab bar | **yes** | tabs, scroll arrows, new-tab, session-close |
| Notifications | **yes** | toasts, copy feedback, config diagnostic |
| Empty state | **yes** | |
| Tab surface — pane/split borders only | **partial** | see below |
| Popup pane | **no** | early-returns without a runtime (`ui/panes.rs:413`) |

Inside `ui/panes.rs:314` the per-pane body is gated on
`if let Some(rt) = app.runtime_for_pane_in_workspace(...)`. Without a runtime
these do **not** render: pane content (`:319`), pane scrollbar (`:320`),
inactive dimming (`:322-332`), copy-mode highlights (`:336,354`), selection
highlight (`:345`), copy-mode cursor (`:363`). `compute_pane_infos`
(`:271-291`) leaves `scrollbar_rect = None`, so `ViewState` carries **no**
pane-scrollbar hit areas client-side.

### 2.2 Modal overlays — 21 `Mode` variants

Three overlays also consume `terminal_runtimes` and degrade without them:

| Mode | Renderer | Degrades |
| --- | --- | --- |
| `Navigator` | `ui.rs:511` → `actions.rs:381-389`, `ui/navigator.rs:45,370,381-395` | row detail |
| `ConfirmClose` | `ui.rs:494` → `ui/dialogs.rs:855-870` | confirmation text |
| mobile `Navigate` | `ui.rs:487` → `ui/mobile.rs:310` | switcher content |

They degrade through `display_name_from` (validated in §1.1) rather than
panicking — so they render *something*, possibly wrong. `Mode::Terminal` renders
no overlay (`ui.rs:512`).

At least **ten** modes pass `frame.area()` explicitly (`ui.rs:482-513`), plus
`ContextMenu` (`ui.rs:497`), `GlobalMenu` (`:509`), `Navigator` (`:511`) and
`KeybindHelp` (`ui/keybind_help.rs:256,258`) which resolve it internally, plus
toasts (`ui.rs:540,547,555`). Any pane-rect crop clips all of them.

### 2.3 Animation

One input: `spinner_tick` → `ui::spinner_frame` (`ui.rs:114`), consumed at
`sidebar.rs:840,1367`, `navigator.rs:69-93,209`, `mobile.rs:331,542`.
`ui/determinism.rs:125` test-pins it as the only time-varying render input.
Global. `SelectionAutoscroll` (`state.rs:75`) likewise — one pointer.

### 2.4 Interaction — hit areas

`ViewState` (`state.rs:775-791`) is the whole mouse surface: `layout`
(`state.rs:776`, Desktop vs Mobile — **unclassified in §3, must be added**),
`sidebar_rect`, `workspace_card_areas`, `tab_bar_rect`, `tab_hit_areas`,
`tab_scroll_left/right_hit_area`, `new_tab_hit_area`, `session_close_hit_area`,
`terminal_area`, `mobile_header_rect`, `mobile_menu_hit_area`, `toast_hit_area`,
`pane_infos`, `split_borders`.

`compute_view()` produces all of it, so a client that computes the view gets
hit-testing for free and visible/clickable cannot drift — the exact defect seen
with the old flag. Except pane scrollbars (§2.1).

### 2.5 Drag — 11 targets

`DragTarget` (`state.rs:1274-1314`), plus `WorkspacePressState`/`TabPressState`
(`state.rs:1322-1333`) separating click from drag.

`PaneScrollbar` is **not reachable** client-side: `scrollbar_target_at`
(`mouse.rs:1846`) needs `rt.scroll_metrics()`, and the hit area is never
computed. Same class: `copy_selection` (`actions.rs:2228`) needs
`rt.extract_selection`, so client-side copy yields nothing.

### 2.6 Hover

`global_menu.hover` (`mouse.rs:150-153`), context-menu hover (`mouse.rs:1020-1022`),
`ListState::hover` (`state.rs:1221`). Settings and onboarding deliberately do
**not** move selection on hover (`settings.rs:645`, `overlays.rs:769`).

### 2.7 Assertable checks — §2.1 and §2.2 as tests, not as eyeballs

Verification 3 said *"every §2.1 element; overlays unclipped and
content-matched"*. That is a description of a judgement, not a test. Below is
what it means mechanically. **Every check compares client-rendered against
server-rendered output — a check that only asserts "something is there" passes
on the exact bug the old flag shipped.**

The comparator is `snapshot_with_runtimes` from Phase 1 step 3(d), which after
3(a) captures `(symbol, fg, bg, modifiers)` and after 3(b) asserts equal heights
rather than `zip`ping them. **Phase 1 step 3 is a prerequisite for every row
here** — before it, the harness can only compare two empty-registry frames and
is blind to the server side (§Phase 1).

`R` = the region outside `view.terminal_area`. Inside the pane rect client and
server can never match, so every row is scoped to `R`.

| # | Element | Assertion |
| --- | --- | --- |
| A1 | Sidebar, expanded | `R` cell-identical, sidebar width from config, at ≥3 terminal sizes |
| A2 | Sidebar, collapsed | as A1, after toggling `sidebar_collapsed` |
| A3 | Agents panel | `R` identical with ≥1 agent in each distinct state the dot renders |
| A4 | New / menu buttons | present in `ViewState` hit areas **and** cell-identical |
| A5 | Dividers, section split | `R` identical across ≥2 `sidebar_section_split` values |
| A6 | Mobile header | `R` identical with `view.layout == Mobile` |
| A7 | Tab bar | `R` identical with 1, 2, and enough tabs to force scroll arrows |
| A8 | Scroll arrows, new-tab, session-close | each present in `ViewState` **and** cell-identical |
| A9 | Toasts | `R` identical while a toast is live; `toast_hit_area` non-`None` |
| A10 | Copy feedback | `R` identical while shown |
| A11 | Config diagnostic | `R` identical; **and** §R13 — a diagnostic containing control bytes is sanitised, not drawn verbatim |
| A12 | Empty state | `R` identical with zero workspaces |
| A13 | Pane/split borders | `split_borders` equal between client and server `ViewState` |
| A14 | Popup pane | **negative check** — absent client-side (`ui/panes.rs:413` early-returns without a runtime). Asserting presence would be asserting a bug |

**Overlays (§2.2).** All 20 overlay-bearing modes (`Mode::Terminal` renders
none, `ui.rs:512`), each: open it, snapshot, assert `R` cell-identical to the
server's. Three need more than "unclipped", because they degrade through
`display_name_from` and will render *something* wrong rather than panic:

| # | Mode | Extra assertion |
| --- | --- | --- |
| B1 | `Navigator` | row detail matches; not blank, not placeholder |
| B2 | `ConfirmClose` | the confirmation text names the same workspace the server names |
| B3 | mobile `Navigate` | switcher content matches |

**Why "unclipped" alone is insufficient**, stated so a future reader does not
weaken these back: an overlay rendered at `frame.area()` on a client whose chrome
is 40 columns narrower is *unclipped* and *wrong*. Cell-identity over `R` is the
only check that catches it.

**Interaction (§2.4).** `ViewState` is 15 fields and is the entire mouse
surface. One check per field: client-computed value equals server-computed, same
`AppState`, same size. `pane_infos` compares `scrollbar_rect == None` on the
client (§2.1) — an inequality here is expected and pinned, not a failure.

**Drag (§2.5).** 10 of 11 `DragTarget`s × {local, remote}. `PaneScrollbar` is
excluded and the exclusion is itself asserted: `scrollbar_target_at`
(`mouse.rs:1846`) needs `rt.scroll_metrics()`, so a client-side hit must return
`None`. Cross-handle drags follow §4.4's decision once made.

**Hover (§2.6).** `global_menu.hover`, context-menu hover, `ListState::hover`
each move client-side; and the two deliberate non-movers — settings
(`settings.rs:645`) and onboarding (`overlays.rs:769`) — assert hover does
**not** change selection.

**Animation (§2.3).** `spinner_tick` is the only time-varying render input
(`ui/determinism.rs:125` already pins this). Client and server frames at the
same tick must match; at different ticks they legitimately differ, so the
comparator fixes the tick rather than tolerating a diff.

---

---

## 3. Per-federation-item vs global state

### 3.1 Per-server

| State | Field | Note |
| --- | --- | --- |
| Terminals | `terminals` (1559) | source of agent state/titles/cwd/tokens; `TerminalId(String)` qualifiable |
| Workspaces | `workspaces` (1565) | |
| Focus | `active` (1566), `previous_pane_focus` (1567) | **scalar + index — §4.2** |
| Repo folds | `collapsed_space_keys` (1600) | keys collide across machines |
| Update banner | `update_available` (1623), `update_install_command` (1624) | scalar |
| Integrations | `integration_recommendations` (1718) | own row — feeds a different badge path than the scalars |
| Config diagnostic | `config_diagnostic` (1627) | scalar; **also geometry, §4.2** |
| Worktree dir | `worktree_directory` (1599) | scalar; that machine's filesystem |
| Worktree modals | `worktree_create`/`open`/`remove` (1596-1598) | global modal, per-server target |
| **The whole `request_*` family** (`state.rs:1576-1591`, `:1601`) — 13 fields | see sub-rows | classify the family, not a sample of it |
| ↳ Worktree indices | `request_new_linked_worktree` (1578), `request_open_existing_worktree` (1579), `request_remove_linked_worktree` (1581) | **workspace indices**, set at `navigate.rs:193,201,207` and `modal.rs:1319,1323,1327`, consumed at `mod.rs:1006,1011,1029` / `headless.rs:797,803,827`, where the index selects the repo for a worktree removal (user-gated by `open_remove_linked_worktree_confirmation`, so a prompt not a silent delete — but on the wrong repo) |
| ↳ Config reload | `request_reload_config` (1585), `request_client_config_reload` (1588) | Production setters: `modal.rs:140` (GlobalMenu — **raw flag, unrouted**) and `navigate.rs:394-397` (`runtime_server_reload_config` — **already Seam-1 routed**). (`navigate.rs:1774` also sets it but is inside the `#[cfg(test)]` fn at `:1590`.) The real question is narrower than "which server reloads": **GlobalMenu's raw-flag path needs the treatment `NavigateAction::ReloadConfig` already has.** |
| ↳ Clipboard | `request_clipboard_write` (1591) | per-server request, client-side effect; `client/arbitration.rs:43` `ClipboardPolicy` already exists to arbitrate it |
| ↳ **Creation requests** | `request_new_workspace` (1576), `request_new_tab` (1577), `request_new_workspace_cwd` (1580) | `bool`, `bool`, `Option<PathBuf>` — **no room for a handle**. Under federation "new workspace" must name a target server; these cannot express one. Same defect class as the worktree indices |
| ↳ Worktree submits | `request_submit_worktree_create` (1582), `request_submit_worktree_open` (1583), `request_submit_worktree_remove` (1584) | commit the modal whose target is per-server |
| ↳ Onboarding | `request_complete_onboarding` (1601) | client-only; listed so the family is covered, not sampled |
| Resize locks | `direct_attach_resize_locks` (1562) | `TerminalId`-keyed. **Not** a `request_*` field, despite sitting near them |
| Pane notifications | `pending_agent_notifications` (1629) | `PaneId`-keyed — §4.3 |
| Popup pane | `popup_pane` (1736) | holds a `TerminalId` |
| Agent view | `agent_view_override` (1650) | server-set; N servers may each hold one |
| Version facts | `release_notes` (1604), `product_announcement` (1605), `latest_release_notes_available` (1625), `update_dismissed` (1626) | |
| Machine facts | `agent_manifest_summaries` (1720), `agent_manifest_update_status` (1722), `integration_install_messages` (1724), `installed_plugins` (1726) | |
| Id maps | `pane_id_aliases` (1563), `public_pane_id_aliases` (1564) | |
| Health / sync | *(new)* `ServerHealth`, last event seq | |

### 3.2 Global

`mode`, `spinner_tick`, `drag`/`workspace_press`/`tab_press`, hover,
`context_menu`, `sidebar_width`/`sidebar_collapsed`/`sidebar_section_split`,
`selected`, `workspace_scroll`/`agent_panel_scroll`/`tab_scroll`,
`agent_panel_sort`, `toast`/`copy_feedback`, `outer_terminal_focus`,
`prefix_code`/`prefix_mods`, `view.layout`, server-section folds *(new)*.

`selected` is **also an action-routing key** — `workspace_action_target`
(`navigate.rs:1793-1799`) returns it, `close_selected_workspace`
(`actions.rs:1621`) acts on it. Classify as *global cursor whose value selects
the target server*.

### 3.3 Config-derived fields — **provisional, pending enumeration**

~35 fields (`pane_borders`, `pane_gaps`, `hide_tab_bar_when_single_tab`,
`keybinds`, `mouse_capture`, `copy_on_select`, `confirm_close`, `sidebar_*`,
`toast_config`, `theme_*`, `palette`, …).

**Not yet decidable as stated.** "~35 fields … `…`" is a population verified by
sample — the same defect this plan has hit six times. Enumerate mechanically from
the config-apply block (`app/mod.rs:1450-1485` shows the shape) and mark each
client / server / both **before** treating this as decided. §1.2's table already
shows it failing on first contact: `Settings` writes config
(`input/settings.rs:44,45,51`) and *whose* config is unanswered.

Provisional rule, to be confirmed field-by-field: **client config owns everything
affecting the client's frame** —
*because the server already sizes panes from client-reported areas*
(`smallest_reported_pane_area`, `server/headless.rs:934-971`, regression test at
`:5763`). Fields such as `pane_borders`/`pane_gaps` (`ui/panes.rs:266`) and
`hide_tab_bar_when_single_tab` (`ui.rs:206`) affect both the frame *and* PTY
sizing; the reported-area mechanism reconciles them, so client ownership does not
desync the server.

---

## 4. Architecture

### 4.1 Shape

```
per server:  ApiChromeSource → SessionModel + PerServerFacts + health + seq
                        │  project (+ id mapping §4.3, id resolution §4.2)
                        ▼
        merged AppState ──► compute_view → ViewState ──► ui::render
                        │
   mouse ──► AppState::handle_mouse            (reuse as-is)
   keys  ──► App::execute_tui_navigate_action  (already API-routed, §1.2)
                        └──► dispatch_api_request, per-handle (§4.4)
```

### 4.2 Per-server scalars — resolve by id, not by offset

`active: Option<usize>` is an **index into `AppState.workspaces`**
(`workspace_action_target`, `navigate.rs:1793-1799`, guarded by
`< state.workspaces.len()`).

active = offsets[focused] + facts[focused].active`.
**That is broken.** It requires each server's workspaces to stay a contiguous
run, and `AppState::move_workspace` (`actions.rs:1360`) does
`workspaces.remove(source_idx); workspaces.insert(target_idx, workspace)`
(`:1382-1383`) **in place** — production-reachable from a mouse drag
(`input/mod.rs:477-480` → `api/workspaces.rs:141`). One cross-server drag
interleaves handles and the offsets are wrong permanently. Rebuilding offsets
whenever the projection is rebuilt does **not** save this: `move_workspace`
mutates the vector in place, without a rebuild.

**The codebase already solves this correctly** —
`move_workspace` resolves through stable ids across the same mutation:

```rust
let active_id = self.active.map(|idx| self.workspaces[idx].id.clone());
...
self.active = active_id.and_then(|id| self.workspaces.iter().position(|ws| ws.id == id));
```
(`actions.rs:1376-1385`)

**Rule:** `PerServerFacts` stores `active` as a **workspace id**, never an index.
The merged index is derived by `position()` at use. No offset table exists.

```rust
struct PerServerFacts { active: Option<WorkspaceId>, /* other §3.1 scalars */ }
struct FederatedProjection {
    merged: AppState,
    facts:  HashMap<Handle, PerServerFacts>,
    focused: Handle,
}
```

`App::public_workspace_id` (`app/ids.rs:15-16`) is `self.state.workspaces[ws_idx].id.clone()`
— an **unchecked index**. §4.4 puts handle resolution in front of it, so a stale
index would **panic the TUI**, which `CLAUDE.md` forbids. Add a bounds check as
part of Phase 0.

**Read sites** must not be hand-listed. Hand-listing missed five, two of them
*geometry*: `ui.rs:350` and `ui.rs:417` read
`config_diagnostic.is_some()` inside `compute_view` and shift `toast_hit_area`,
reproducing the visible-vs-clickable drift §2.4 exists to prevent. Also missed:
`global_menu_item_has_badge` (`state.rs:1805-1808`), `ui/menus.rs:192`,
`app/input/sidebar.rs:201`.

**Mechanism:** make the scalars private behind `Handle`-taking accessors so the
compiler enumerates. **This is necessary but not sufficient** — the compiler
can only enumerate fields already identified as per-server. See §3.1's
worktree-index entry, which no revision listed until now.

### 4.3 Pane identity

`PaneId(u32)` (`layout.rs:11`) comes from a process-global atomic (`:14`) and
**cannot** be string-qualified. Two servers both allocate `PaneId(1)`.

Enumerate mechanically —
`grep -rn 'PaneId' src/ | grep -E 'HashMap|: PaneId'` — not by hand. Hand-listing
missed at least: `App.overlay_panes` (`app/mod.rs:153`), `Tab.root_pane`
(`workspace/tab.rs:44`), `previous_pane_focus` (`state.rs:1567`),
`persist/restore.rs:60,465`.

`Tab.root_pane` is load-bearing: `resolved_identity_cwd_from`
(`workspace.rs:1099-1108`) resolves the workspace label via
`tab.cwd_for_pane(tab.root_pane, …)`, so a mismapped root pane **silently
mislabels a space** — and that label is what §1.1 depends on.

**What is new:** per-handle qualification plus a reverse allocator. The forward
direction already exists — `src/app/ids.rs:15-28` (`public_workspace_id` /
`public_tab_id` / `public_pane_id`) is the translation every `*_via_api` call
already performs, and is the extension point.

### 4.4 Action routing — two seams, plus an audit

Both halves were wrong.

**Seam 1** — `App::dispatch_api_request` (`app/api.rs:51`), covering the
`NavigateAction` and `MouseAction` paths verified in §1.2.

**Seam 2** — `dispatch_deferred_api_request` (`app/api.rs:62`) does **not** go
through seam 1; it calls `handle_deferred_worktree_api_request` directly
(`api.rs:68`), reached via `dispatch_deferred_runtime_mutation`
(`runtime_mutations.rs:16-22`) for `Method::WorktreeCreate` (`:161`) and
`Method::WorktreeRemove` (`:177`). Making only seam 1 pluggable ships a client
whose worktree create/remove silently targets the **local** machine. Combined
with the §3.1 index entry: wrong machine *and* wrong repository.

`handle_api_request` (`api.rs:950-953`) is a **wrapper**; the dispatcher is
`handle_api_request_after_internal_events_drained` (`:955`). The wrapper has two non-test
callers — `runtime.rs:75` and `dispatch_api_request` itself (`api.rs:56`); the **dispatcher** has three more that bypass
it — `headless.rs:1953`, `headless.rs:3251`, `headless/pane_graphics.rs:54`. All
three are in `src/server/`, so a client-side seam is unlikely to touch them, but
the plan must **say** that rather than assert an enumeration one call deep.
(`popup.rs:300,305` look like callers but are inside `#[cfg(test)] mod tests`,
`popup.rs:214`.)

**Audit, not assumption.** The remaining modes (§1.2 — 17 modes, 15 handler fns) must each be
classified {client-local | server intent | unroutable-until-API-exists} before
Phase 3 is sized. `ColorPicker` is already known unroutable.

**Cross-handle drags have no defined behaviour.**
`MouseAction::MoveTabToWorkspace { ws_idx, source_tab_idx, dest_ws_idx }`
(`input/mod.rs:486-490`) and `MouseAction::MoveWorkspace { source_ws_idx,
insert_idx }` (`:477-480`) each carry **two** workspace positions that may resolve
to two different handles. §4.4's "resolve the owning handle" is singular, and
there is no cross-server `TabMove` API. Decide per drag: reject cross-handle
drops at the hit-test layer with a stated UX, or specify a create-on-B /
close-on-A composite.

**Fencing.** The `#[cfg(test)]` direct-mutation twins must stay test-only:
`navigate.rs:1590,1326,1579` and `modal.rs:856,1072` (attribute lines throughout), plus `confirm_close_accept`
(`modal.rs:739`) which calls `state.close_selected_workspace()`, and
`handle_confirm_close_key` (`modal.rs:847`). Cite by attribute line consistently.
Add a test asserting all of them remain `cfg(test)`.

## 5. Phases

### Phase 0 — Prerequisites
1. Non-test, PTY-free constructors: `AppState::projected()`,
   `Workspace::projected()`, `Tab::projected()`. Today `AppState::test_new`
   (`state.rs:1944`) and `Workspace::test_new` (`workspace.rs:1327`) are
   `#[cfg(test)]`, and the production `Workspace` constructor spawns a PTY.
   There is exactly **one**, derived mechanically rather than hand-listed:
   `git grep -n 'Workspace::new' src/ | grep -v '^src/workspace.rs'` returns
   **four** lines — `src/app/creation.rs:246`, `src/app/input/mouse.rs:2983`,
   `src/app/input/navigate.rs:3198`, `src/app/input/terminal.rs:416` — of which
   the last three are inside `#[cfg(test)] mod tests` (`mouse.rs:1919`,
   `navigate.rs:1902`, `terminal.rs:394`). The survivor, `creation.rs:246`, sits
   in `create_workspace_with_launch_env` (`creation.rs:239`) and calls
   `Workspace::new_with_extra_env` (`workspace.rs:311`) — the sole production
   constructor. `Workspace::new` (`workspace.rs:285`,
   `#[cfg_attr(not(test), allow(dead_code))]` at `workspace.rs:284`),
   `new_argv_command` (`workspace.rs:340`, `#[allow(dead_code)]` at `:339`,
   "Kept for tests that do not need launch-env customization" …) and
   `new_argv_command_with_extra_env` (`workspace.rs:366`, reachable only from
   `:351`) are test-only; all four funnel into `new_with_tab` (`workspace.rs:394`).
   `Tab::projected()` needs its own inventory: `Tab` requires non-optional
   `events`, `render_notify` and `render_dirty` (`workspace/tab.rs:51-53`).

2. **Dispatch seams — both of them.** Make `dispatch_api_request`
   (`app/api.rs:51`) **and `dispatch_deferred_api_request` (`app/api.rs:62`)**
   transport-pluggable per handle. Seam 2 bypasses seam 1 entirely (`:68`), so
   wiring only the first ships a client whose worktree create/remove silently
   targets the local machine. Also state what `runtime.rs:75` — the sole
   non-test caller — does under federation. **Phase boundary:** this step adds
   the per-handle transport abstraction and preserves the shipped single-server
   path. It does not open N wire connections and does not yet teach every input
   path how to select a handle. Phase 3 selects the handle for semantic actions;
   Phase 4 supplies the multi-peer wire implementation.
3. **Projection invariant: every workspace carries ≥1 tab.**
   `impl Deref for Workspace` calls `.expect("workspace must always have at least
   one active tab")` (`workspace.rs:220,227`) — a tabless projection **panics**.
4. **~~Decide~~ the fate of existing `src/client/**`** — **CLOSED by D2.** All
   seven modules fold in or stay; none deletes. The gate has been passed: the
   architecture *is* half-built in-tree, and under D1 that half is the half we
   want. What remains of this step is mechanical — retire each
   `#![allow(dead_code)]` at the step that gives its module a production caller.

5. **~~Land the uncommitted `headless.rs` smallest-wins work~~** — **DONE**,
   `b88ac36`. `smallest_reported_pane_area` is in `HEAD`, so §3.3's justification
   and Verification 10 stand on committed code. Open Q8 is moot. D1 does not change
   what that function is fed — see §0b on open Q9.
6. **Re-derive `mode_ownership.rs` from the dispatch table** (`input/mod.rs:91-121`),
   all 21 modes, not a diff review.

   > **PARTIALLY DONE — `519884d`. Read this before assuming otherwise.** The 3
   > provably wrong arms are fixed, a fourth variant `CommitsToSelectedServer`
   > was added to separate "binds a server on entry" from "reaches one at
   > commit", and `every_mode_is_classified_deliberately` now pins all 21
   > individually. **The remaining 16 pins record today's value without having
   > been derived from their handler.** They are pinned, not verified — the test
   > will hold them stable and will *not* tell you they are right. Deriving those
   > 16 is the whole of what step 6 still owes.
 §1.2 records 3 provably wrong and 2 unresolved
   out of the 5 examined; the other 16 are unverified. (Baselines differ by
   design: 16 = 21 − 5 examined; 17 = 21 − 4 discussed in prose; 15 = 19 distinct
   handler fns − 4. Step 6 re-derives all 21 regardless.) Add a test that pins
   each classification to an observable property of its handler — the existing tests assert an aggregate
   count and a variant list, never an individual mode against its handler, which
   is how three wrong arms shipped. Then reconcile (§1.2/§4.4) and classify each arm.
   Until this is done the input side is **unsized** — three revisions have guessed
   at it and all three were wrong.
7. **~~Decide~~ `handle_terminal_key`** (`terminal.rs:56-60`) — **CLOSED by D1:
   remote panes are in.** Phases 2 and 3 keep the scope they already presumed.
   `handle_terminal_key` must therefore route by the focused pane's *owning
   server*, not to a single implied one; this is the `BoundToFocusedServer` arm
   of `mode_ownership` becoming load-bearing rather than notional.
8. **Resolve workspace colour — it is *not* a blocker.**
   **One ground for, one against.** *For* client ownership: `CLAUDE.md:50` lists
   colours as TUI/client. *Against*: colour is already server-persisted
   (`persist/snapshot.rs:56,91`), so exposing it would surface existing session
   state rather than push UI state down. `mode_ownership.rs:40` is **not**
   evidence either way — that file is unreliable per §1.2, and **Decision: client-owned**, on `CLAUDE.md:50` as the project's own rule.
   No `WorkspaceInfo.color` field is needed. `custom_name` is
   separate — `WorkspaceInfo.label` already exists (`api/schema/workspaces.rs:48`),
   so Phase 5 item 3's rename misfill may need no new field.

**Step 4 decision criteria** — applied, see D2. The criteria were: keep if it has
a caller in the post-Phase-0 design; delete if its role is subsumed by
`AppState` reuse; fold in if it encodes a decision this plan needs. Under D1
every module met the first or third test. Note the framing that made this the
right call: these are **just-landed feature work behind `--federate`**, not
abandoned archaeology.

The bar "do not regress a shipped flag" is **lifted for Phases 0–1 by D3** —
`--federate` may break there and is repaired by the end of Phase 2. It returns
in force from Phase 2 onward.

9. **Fencing test** — assert the `cfg(test)` direct-mutation twins stay
   `cfg(test)` (§4.4).
10. **Bounds-check `public_workspace_id`** (`app/ids.rs:15-16`) — §4.4 puts
    handle resolution in front of an unchecked index, and a panic in production is
    what `CLAUDE.md:181`'s no-`unwrap()` rule exists to prevent, even though slice
    indexing is not literally named.

**Ordering:** ~~step 4 before step 6~~ — both are now closed or substantially
done, so the constraint no longer binds. The live ordering constraint is
that **step 2 comes before everything that talks to a server** — both dispatch
seams establish the transport abstraction that all later server communication
uses. Phase 3 routes semantic actions through that abstraction and Phase 4 owns
all N wire connections; anything built directly against the old
single-connection shape first would be built twice.

**Done when**, per step:
1. `AppState::projected()` renders without a PTY.
2. Both seams accept a per-handle transport; mock-transport tests assert
   `Method::WorktreeCreate`/`WorktreeRemove` reach the handle-designated server.
3. Adversarial empty/partial/tabless payloads do not panic.
4. ✅ **Met by D2** — every `src/client/*.rs` has a recorded verdict. Residual:
   no module still carries `#![allow(dead_code)]` after Phase 3.
5. ✅ **Met by `b88ac36`** — `git grep smallest_reported_pane_area HEAD` is
   non-empty.
6. All 21 modes re-derived from the dispatch table; **one test per mode** pinning its
   classification to an observable property of its handler (the failure was *shape-only* assertions, not
   table-driven iteration: `most_modes_are_purely_client_side` (`:167`) is
   table-driven and asserts content, while `all_modes_lists_every_variant_exactly_once`
   (`:146`) is shape-only. Assert content, however it iterates.); `mode_router.rs:83`'s
   no-server fallback resolved (reclassifying `Navigate` makes
   `needs_a_server(Navigate)` true, breaking
   `chrome_modes_can_be_entered_without_any_server`, `mode_ownership.rs:193-207`);
   and the `Prefix`/`forwards_input()` contradiction resolved.
   **Do not hand-list the breaking tests.** rs:115,152`) break via
   `Prefix`. Per this plan's policy of mechanical populations, the instruction
   is: reclassify,
   then run `cargo nextest run -E 'test(mode_ownership) + test(mode_router)'` and
   fix every failure. Known to break: `mode_ownership.rs:167,181,193`,
   `mode_router.rs:115,138,152,190` — `:138` only if `Settings` resolves as
   committing. `a_new_router_needs_no_server` (`mode_router.rs:106`) keeps
   **passing** while pinning the invalid state, so it must be revisited even
   though it is green.
   `mode_router.rs:190` breaks because `enter(Navigate, None)` would return
   `Err(NeedsAServer)`. Also `ModeRouter::new()` (`mode_router.rs:35-40`)
   hardcodes `Mode::Navigate` with `bound_to: None` — a default-constructed router
   would then hold a server-committing mode with no binding, distinct from the
   `:83` fallback.
   **`#![allow(dead_code)]` stays until Phase 3.** `dead_code` is
   **reachability**-based, not call-site-based. `ownership()` has **five** call
   sites — `mode_ownership.rs:135,170,185` and `mode_router.rs:80,90`; `:170` and
   `:185` are inside `#[cfg(test)]` — but *all of them are dead in the non-test
   build*, because nothing outside the two files references either module
   (verified — note `-E`, without which the alternation is literal and the
   command returns nothing:
   `grep -rEn 'mode_router|mode_ownership|ModeRouter|ModeOwnership|needs_a_server|ALL_MODES' src/ tests/ | grep -v '^src/client/mode_'`
   returns exactly two lines, `src/client/mod.rs:28` and `:29`).
   The whole cone is dead, `ownership` among them — so item-level
   allows on the three test-only helpers are **not sufficient**, and deleting
   them does not compile (they exist for the tests). Wiring a production caller
   in Phase 3 is what retires the module allow.
   Verify with `just check`, which already runs both passes (`justfile:31`
   → `ci` + `windows-lint`); the Windows pass has no `--all-targets`
   (`justfile:28`), so nothing counts as test-only there.
7. ✅ **Met by D1** — Open Q3 closed in writing; Phase 2/3 keep the scope they
   presumed. Residual: `handle_terminal_key` routes by the focused pane's owning
   server, asserted with two servers each holding a focusable pane.
8. ✅ **Met by D7** — colour decision recorded.
9. Fencing test green.
10. Bounds check landed with a test.

**Rollback units.** Phases 2-5 are behind `experimental.client_chrome`, so
reverting them leaves shipped behaviour unchanged. **Phase 0 and Phase 1 are
not** — step 2 changes the dispatch path the TUI and headless server both use
today, step 10 changes `public_workspace_id`, and Phase 1 step 3(c) un-gates
`ui/determinism.rs`.
Those revert by commit, each needing a named characterization test before it
lands.

**D3 narrows this, it does not remove it.** What may break in Phases 0–1 is
`--federate`, the unreleased flag. The characterization tests above protect the
**single-server TUI and headless server**, which are shipped behaviour and are
not covered by D3. Step 2 touches both paths at once, so it still lands behind a
test pinning the single-server behaviour first.

### Phase 1 — Projection
**Execution status:** complete through Phase 1 step 3; Phase 1 gate green at
80x24, 120x36, and 200x55. Next: Phase 2 step 0.

**Input audit (Phase 1 step 1):** `SessionModel` carries the persistent-chrome
workspace/tab/pane labels, ordering and focus flags; workspace CWD, Git,
worktree and metadata tokens; and pane CWD, label, agent presentation, status,
tokens and revision. Two render facts are absent and are routed to Phase 5:

- the exact split tree, ratios and zoom state (the existing `layout.export` API
  exposes them, but `SessionModel` does not snapshot or fold them); Phase 1
  preserves every pane in a deterministic synthetic layout rather than dropping
  rows;
- whether `WorkspaceInfo.label` or `TabInfo.label` is automatic or user-set;
  visible workspace projection uses the label as the cached automatic label,
  and tabs preserve the ordinary numeric auto-label case, while Phase 5 item 3
  supplies the distinction required by rename-prefill and explicit numeric tab
  names.

1. `SessionModel` (`client/session_model.rs`) → `Workspace`/`Tab`/`Pane`, with
   §4.3 id mapping and §4.2 id resolution. First task: verify `SessionModel` actually
   carries enough — it is Phase 1's input and no earlier revision cited it.
2. Merged `AppState` + `PerServerFacts` (`active` stored as a **`WorkspaceId`**, never an index — §4.2).
3. **Fix the gate before relying on it.** `ui/determinism.rs` is `#[cfg(test)]`
   (`ui.rs:9`), renders with an empty registry (`:43`), compares `.symbol()` only
   with `.trim_end()` (`:59-61`), and `differing_rows` `.zip()`s so a height
   mismatch passes silently (`:68-74`). Required changes:
   a. capture `(symbol, fg, bg, modifiers)`;
   b. replace `zip` with a length assertion;
   c. un-gate from `#[cfg(test)]`;
   d. add `snapshot_with_runtimes(state, registry, w, h)`, with `snapshot()`
      as the empty-registry wrapper — **without this the harness can only compare
      two empty-registry frames and cannot see the server side at all.**

**Done when**, per step:
1. `SessionModel` shown to carry every field §2.1 renders from, or the gaps
   listed and routed to Phase 5. Verify **before** building on it.
2. `active` is a `WorkspaceId`; a test reorders workspaces and focus follows the
   workspace rather than the position (§4.2).
3. All four of (a)-(d) landed. (c) un-gates production code, so it is a
   **rollback unit** — it does not revert by flag (§Rollback units).

**Phase gate:** client vs server frame, **outside `view.terminal_area`**,
identical in glyph *and style*, ≥3 sizes. Inside the pane rect they can never
match. This gate is what every §2.7 check is built on, so it lands before
Phase 2 starts — not alongside it.

### Phase 2 — Render + view

**Execution status:** complete. Steps 0-5 landed with an executable 53-field ownership
inventory, explicit Settings targets, production standard client rendering,
the three-size exact `ViewState` gate, and D11's measured pane-only transport
decision. All A1-A14 render/view contracts are green, including control-byte
sanitization and A14's negative popup check. All 20 overlay modes are
full-frame identical in PTY-free fixtures; B1-B3 and Terminal's no-overlay
contract are explicit. Hover movers/non-movers and fixed-tick animation are
green. The process-level gate starts two isolated servers and a real PTY client;
the client renders workspaces from both its attached server and one absolute-
socket `--federate` peer. Next: Phase 3 step 1.

Behind `experimental.client_chrome`, so this phase reverts by flag rather than
by commit.

0. **Enumerate the config-derived fields.** §3.3 is explicitly *provisional* —
   "~35 fields … `…`" is a population verified by sample, the defect this plan
   hit six times. Enumerate mechanically from the config-apply block
   (`app/mod.rs:1450-1485` shows the shape), mark each **client / server /
   both**, and only then apply the provisional rule (client config owns
   everything affecting the client's frame). `Settings` writes config
   (`input/settings.rs:44,45,51`) and *whose* config is currently unanswered —
   answer it here.
   **Done when:** every field in the apply block appears in a table with a side;
   no `…`; the count is derived, not estimated. `Settings`' target is stated.
1. **Client computes its own view.** Call `compute_view_without_resizing_panes`
   (`ui.rs:154-166`) then `render_with_runtime_registry` into a local buffer.
   **Done when:** client and server `ViewState` agree field-by-field (§2.7
   Interaction), same `AppState`, ≥3 sizes.
2. **Branch point — decide before building.** Server keeps sending full frames
   (simple, wasteful) or the pane-only path stays (efficient, more parts).
   R3's budget is already numeric: **>5% client CPU or >2ms/frame ⇒ keep
   pane-only.**
   **Done when:** measured, not guessed — a recorded number for both options at
   a realistic pane count, the verdict written into §8 as a D-number.
3. **Land §2.7 A1-A14.**
   **Done when:** all 14 green, including A14's negative check.
4. **Land §2.7 B-checks for all 20 overlay-bearing modes**, with B1-B3's extra
   content assertions.
   **Done when:** 20 modes cell-identical over `R`; `Mode::Terminal` asserted to
   render no overlay (`ui.rs:512`).
5. **Hover and animation** — §2.7's last two blocks, including the two
   deliberate non-movers.
   **Done when:** green, with the spinner comparator fixing the tick rather than
   tolerating a diff.

**Phase gate:** the existing single-remote `--federate` path works again
end-to-end (D3's compatibility grace expires here). This gate does **not** claim
D1's N-peer multiplex is complete; full multiplex is the Phase 4 gate. Phase 2
must leave the flag usable with one local connection plus one configured remote,
using the projection and client-rendered chrome built so far.

### Phase 3 — Input

**Execution status:** complete. Client chrome uses the standard `AppState`
mouse path and a PTY-free `App` semantic dispatcher. All ownership classes and
all 21 modes are exercised, immediate/deferred API requests retain their server
handle, D12 rejects cross-handle workspace/tab drops, and the 20-case supported
drag sweep plus the pane-scrollbar exclusion are green.

The largest phase, and the one with the least prior art: **the client parses
nothing today.** `client/input.rs:5` — *"The server handles semantic parsing"* —
every keystroke and mouse byte is forwarded raw as `ClientMessage::Input`.

1. **Reuse `AppState::handle_mouse` as-is.** It is `AppState`-based, so it moves
   client-side for the same reason render does.
   **Done when:** a click on a chrome element produces the same `MouseAction`
   client-side as server-side, one case per `ViewState` hit-area field.
2. **Split the key path by `mode_ownership`.** `BoundToFocusedServer`
   (`Terminal`, `Copy`) forwards raw bytes to the focused pane's **owning**
   server. Everything else the client parses and dispatches itself.
   **Done when:** with two servers, a keystroke in a pane owned by B reaches B
   and not A; and a chrome key in `Navigate` is never forwarded to either.
3. **Consume, do not defer, Phase 0 step 6.** Phase 3 may not start while any of
   the 16 mode pins lacks its Phase 0 derivation. This step turns that completed
   classification into the key-path split; it does not perform the derivation
   here a second time.
   **Done when:** every routing arm cites the already-recorded ownership verdict,
   and a routing test exercises each ownership class.
4. **Select a handle and route through both Phase 0 seams** (§4.4) —
   `dispatch_api_request` **and**
   `dispatch_deferred_api_request`. Seam 2 bypasses seam 1 (`api.rs:68`), so
   selecting a handle only for the first ships a client whose worktree
   create/remove silently targets the local machine — combined with §3.1's
   index entry, wrong machine *and* wrong repository. The pluggable seam itself
   was introduced in Phase 0; this step supplies the semantic handle choice.
   **Done when:** `Method::WorktreeCreate`/`WorktreeRemove` demonstrably reach
   the handle-designated server, asserted with two servers.
5. **Implement the Phase 0 mode verdicts.** For each mode already classified as
   {client-local | server intent | unroutable-until-API-exists}, exercise its
   production handler and make the observed routing match the verdict.
   `ColorPicker` is already known unroutable.
   **Done when:** every mode has a behavior test matching its Phase 0 verdict;
   unroutable ones are listed in Phase 5.
6. **Decide cross-handle drags.** `MouseAction::MoveTabToWorkspace`
   (`input/mod.rs:486-490`) and `MoveWorkspace` (`:477-480`) each carry **two**
   workspace positions that may resolve to two different handles; §4.4's "resolve
   the owning handle" is singular and there is no cross-server `TabMove` API.
   Reject at the hit-test layer with a stated UX, or specify create-on-B /
   close-on-A. `client/drag.rs` already encodes refusal — *"Refusing is better
   than appearing to work."*
   **Done when:** decision recorded; a cross-handle drop does the decided thing,
   asserted.
7. **Drag sweep** — 10 of 11 targets × {local, remote}, with `PaneScrollbar`'s
   exclusion itself asserted (§2.7).
   **Done when:** 20 cases green, 1 pinned excluded.

### Phase 4 — Federation

Turns on the remaining transport/federation cone D2 kept. Each module's
`#![allow(dead_code)]` retires at the step that gives it a production caller;
the mode and drag modules become live in Phase 3 rather than here.

1. **N wire connections** via `federated_runner` — a reader thread per peer,
   `ConnectionEvent { handle, message }`, a thread ending is itself an event.
   Each peer gets its own handshake and its own `ChromeGeometry` (§0b, open Q9).
   **Done when:** two peers connected; killing one leaves the other's panes live
   and marks only the dead one lost.
2. **Service them through `federated_client`** — fair round-robin, `Effect::Render`
   vs `Effect::Global` vs `Refused`.
   **Done when:** a saturating peer cannot starve another, asserted with a
   control limit.
3. **Arbitration** for the five singletons — clipboard, window title,
   mouse capture, Kitty keyboard mode, prefix input source — plus **D4's modals**
   (focused server wins; others become an attention dot, openable on demand).
   Clipboard is held stricter: an unfocused server is refused, not raced.
   **Done when:** one test per singleton; a refused clipboard write surfaces as
   `Refused` rather than silently not happening; two servers raising a
   `config_diagnostic` produce one modal and one dot.
4. **Pane identity** (§4.3) — per-handle qualification plus a reverse allocator,
   extending `app/ids.rs:15-28`. `PaneId(u32)` comes from a process-global atomic
   so two servers both allocate `PaneId(1)`. Enumerate holders mechanically:
   `grep -rn 'PaneId' src/ | grep -E 'HashMap|: PaneId'`.
   **Done when:** pane-level collision test passes — the existing
   `colliding_ids_from_two_servers_stay_distinct` (`client/federation.rs:336`)
   covers **string** ids only, so this is a new test. `Tab.root_pane` is
   load-bearing: a mismapped root pane silently mislabels a space via
   `resolved_identity_cwd_from` (`workspace.rs:1099-1108`).
5. **§3.1 enforced by construction** — one test per row, not per sample. The
   whole 13-field `request_*` family, including the three creation requests
   (`bool`, `bool`, `Option<PathBuf>`) that have **no room for a handle** and so
   need a shape change to name a target server.
   **Done when:** every §3.1 row has a test; no row is covered "by analogy".
6. **Event-gap recovery** (R12) — `SessionModel` is an event fold, so a dropped
   event drifts silently forever. Sequence on the envelope plus resync.
   **Done when:** an injected gap is detected and converges, asserted on
   **recovery**, not just detection.
7. **Trust boundary** (R13) — remote labels, cwds, titles, toasts and
   `config_diagnostic` are drawn verbatim (`ui.rs:518-525`). Sanitise control
   sequences and bound width/length **on ingest**, not at draw time.
   **Done when:** a peer supplying escape sequences and a 10k-char label cannot
   move the cursor, repaint, or break layout. Pairs with §2.7 A11.
8. **`session_dirty`** (R14) — `mark_session_dirty()` (`actions.rs:1627`) could
   persist a merged federated session as local.
   **Done when:** a projection never marks dirty and is never saved, asserted.

**Phase gate:** D1 is complete end-to-end: at least two peer wire connections
are live simultaneously, panes from either peer remain usable, and losing one
peer leaves the other operational. This is the full-multiplex gate that Phase
2's single-remote compatibility gate deliberately does not claim.

### Phase 5 — API gaps

Each is a missing field, so each is a wire/schema change. **`PROTOCOL_VERSION`
is already 18 against a released 17 — do not bump again** (§0c).

1. **`state_change_seq` on `PaneInfo`.** Exists on `AgentInfo`
   (`api/schema/agents.rs:217`), absent on `PaneInfo`
   (`api/schema/panes.rs:395` — verified absent).
   **Done when:** present and populated; round-trips.
2. **Fix the `unwrap_or(0)` collapse.** `app/agents.rs:391` collapses `None` into
   `Some(0)`, while `AgentPanelEntry.last_agent_state_change_seq` is
   `Option<u64>` (`ui/sidebar.rs:43`) and `agent_view.rs:74` sorts
   `Reverse(Option<u64>)` — the two order differently.
   **Done when:** a pane with no change seq sorts where `None` sorts, not where
   `Some(0)` does, asserted against both orderings.
3. **`custom_name` on `WorkspaceInfo` and `TabInfo`.** `Workspace.color` needs **no** field —
   D7 makes colour client-owned. `custom_name` is separate and does need one:
   `WorkspaceInfo.label` already exists (`api/schema/workspaces.rs:48`), so
   check whether `label` already carries it before adding anything. Setting
   `custom_name` unconditionally would make every workspace look user-named and
   misfill the rename modal.
   `TabInfo.label` has the same provenance gap: the projection can infer that
   the ordinary numeric label is automatic, but cannot distinguish an auto
   `"1"` from a user explicitly naming the tab `"1"`.
   **Done when:** workspace and tab rename modals pre-fill with what the user
   actually set, and never-renamed entities pre-fill empty — asserted
   separately, including an explicitly numeric tab name.
4. **Whatever Phase 3 step 5 marked unroutable-until-API-exists**, `ColorPicker`
   included.
   **Done when:** each has either an API or a recorded reason for staying
   client-local.

---

## 6. Risks

| # | Risk | Mitigation |
| --- | --- | --- |
| R1 | Projection drifts from server state | Phase 1 gate — **only after** 3(a-d); keep in CI |
| R2 | Render path needs runtimes | Bounded in §2.1/§2.2; those elements explicitly out of scope |
| R3 | Double render cost | **Budget: >5% client CPU or >2ms/frame ⇒ keep pane-only.** Owner: Phase 2 |
| R4 | Handle resolution sends an action to the wrong server | Resolve in front of `app/ids.rs`; fail loudly on unknown handle |
| R5 | Per-server state leaks into globals | §3.1 is the contract; one test per row |
| R6 | Version skew | Extend the degrade-don't-fail rule from `bb6653b` to projection |
| R7 | **`cfg(test)` direct-mutation twins get un-gated**, reintroducing client-side PTY spawn | §4.4; test asserts they stay `cfg(test)` |
| R8 | `PaneId` collision misroutes close/drag/notification — silent, destructive | §4.3 allocator + map; pane-level test |
| R9 | **`src/client/**` is just-landed feature work behind `--federate`**, not abandoned prior art (`bbb4704`, `1d1a117` are the two commits before `HEAD`) | Phase 0 step 4 gate, with per-module keep/delete/fold criteria; the bar is *do not regress a shipped flag* |
| R10 | Latency — `client_chrome.rs:26-27` cites *"80ms to move a cursor one row"* | Production is already authoritative round-trip; the question is whether federation makes the existing cost worse (Open Q1) |
| R11 | `Deref` panic on tabless projection (`workspace.rs:220,227`) | Phase 0 invariant + adversarial payload test |
| R12 | Event gap — `SessionModel` is an event fold; a drop drifts silently forever | Sequence on envelope + resync; test **recovery** |
| R13 | Trust boundary — remote labels/cwds/titles/toasts/`config_diagnostic` drawn verbatim (`ui.rs:518-525`) | Sanitise control sequences; bound width/length on ingest |
| R14 | `session_dirty` — `mark_session_dirty()` (`actions.rs:1627`) could persist a merged federated session as local | Projection never marks dirty, never saved |

---

## 7. Verification

1. `just check` clean.
2. Phase 1 gate: glyph **and style** identical outside the pane rect, ≥3 sizes,
   using `snapshot_with_runtimes` vs `snapshot`.
3. Live pty against a real remote: **§2.7 A1-A14 and B1-B3**, plus all 20
   overlay-bearing modes cell-identical over `R`. "Unclipped" alone is not the
   check — an overlay drawn at `frame.area()` on a client whose chrome is 40
   columns narrower is unclipped *and wrong*.
4. Interaction sweep: §2.7's `ViewState` field-by-field comparison, plus 10 of 11
   drag targets × {local, remote} with `PaneScrollbar`'s exclusion asserted.
5. Per-server isolation: two servers, one test per §3.1 row.
6. Pane-level id collision (two servers, both `PaneId(1)`).
7. Adversarial projection: empty/partial/tabless payloads do not panic.
8. Event-gap recovery converges.
9. `cfg(test)` twins remain `cfg(test)`.
10. Multi-client smallest-wins sizing — landed in `b88ac36`; its two tests
    (`panes_are_sized_to_the_smallest_self_drawing_client`,
    `a_departed_client_no_longer_holds_the_panes_small`) must stay green.

---

## 8. Open questions

**Eight of nine are closed** by §0b. What follows is only what remains.

**Q6 and Q7 are closed by D8 and D9.** Q2 is closed by D11 after measuring R3's
numeric budget (>5% client CPU or >2ms/frame ⇒ keep pane-only).

1. **Latency** — open, deferred by D6. Production is *already* authoritative
   round-trip (§1.2), so the question is not "authoritative or optimistic" but
   "does federation make the existing 80ms cost unacceptable, and if so is
   optimistic-with-reconciliation worth its rollback complexity?" D1 sharpens
   it: with full multiplex the round trip crosses a network for remote peers,
   so the 80ms figure is a floor, not an estimate. **Measure in Phase 2.**
2. **Phase 2 branch** — closed by D11. Full-frame wire processing cost 21.6%
   more than pane-only at 16 panes and 200x60, so pane-only stays.
6. **Per-arm granularity** — closed by D8. Mixed handlers retain their existing
   per-arm branching; mode ownership only governs binding lifetime and target
   timing.
7. **`mode_router.rs` reuse** — closed by D9. Reuse its lifecycle state machine;
   do not mistake it for the semantic action dispatcher Phase 3 still needs.

**Closed:** Q2 → D11. Q3 → D1. Q4 → D4. Q5 → D5. Q6 → D8. Q7 → D9. Q8 → moot
(`b88ac36`). Q9 → converges already — see §0b.

**Numbering is deliberately not compacted** — earlier revisions cite these by
number.

---

## 9. Independent verification pass — 2026-08-01

Run after the 38 implementation commits, against `a975f6c`. Method: verify
mechanically, not by reading. Every claim below was produced by a command.

### Confirmed sound

| Check | Evidence |
| --- | --- |
| Unit suite | 3261 passed / 1 failed / 2 ignored, `--test-threads=1`; the 1 failure is the whitelisted flake and passes in isolation |
| Federated integration | `client_mode` 13/13, including two real servers, both workspaces asserted in pty output, and **peer-death survival** |
| Flag gating | `experimental.client_chrome` intact, off by default; the user's config untouched |
| Dead code | **zero** `allow(dead_code)` left in `src/client/` |
| R7 fence | `direct_mutation_twins_remain_test_only` present |
| R13 trust boundary | `src/client/trust.rs` real; A11 asserts no control char reaches any cell |
| Transport benchmark | real — 16 panes, 300 iterations, encode/decode round trip, `#[ignore]`d because wall-clock is not stable in CI |
| Citations | all **330** line references in this plan are in range once resolved by §0's table |

### Defect found and fixed: the A-checks could not fail

`assert_chrome_contract` rendered **both** halves from the same hand-built
`AppState`. `render_client_frame` and `snapshot_with_runtimes` perform identical
operations, so the assertion reduced to "the standard renderer is
deterministic". The fixtures never called `project_session` at all.

**Proven by mutation, not by argument.** Breaking `project_session` to emit a
wrong workspace label:

```
projected_and_server_chrome_match_outside_terminal_at_three_sizes ... FAILED
a1 / a3 / a4 / a7                                                 ... 4 passed
```

The Phase 1 gate caught it; every A-check passed with the projection broken.

**Root cause in the spec, not just the code.** §2.7 said "compares
client-rendered against server-rendered output", and that was implemented
literally. It never said *with the client's state produced by projection* —
which is the only variable that can differ, because the renderer is shared by
design. §2.7's wording has not been changed; this section is the correction.

**Fix.** `assert_chrome_contract` now round-trips the server `AppState` through
the **production** encoders and the **production** projection:

`AppState` → `App::session_snapshot` → `SessionModel::reset_to_snapshot` →
`project_session` → `merge_sessions_with_state` → client `AppState`

Both halves are production paths: `session_snapshot` is what the server answers
`session.snapshot` with, and the projection pair is what `ClientChrome` calls.
`session_snapshot` was widened to `pub(crate)` for this; a test that builds its
own payload proves only that the projection agrees with the test author.

Verified the fix bites: dropping a workspace in `project_session` now fails A1,
A3 and A7, which previously passed.

**Second defect the fix exposed.** The label mutation *still* passed, because
every fixture set `custom_name`, which outranks the server-derived label when a
space is drawn. Added `a1b_server_derived_label_survives_projection` — a
workspace with no custom name, so the derived label is the only thing that can
name it. That test fails under the label mutation while A1 correctly still
passes.

### Open: the suite is flaky under parallel execution, beyond the whitelist

`--test-threads=1`: **3263 passed, 0 failed.** Default parallelism, same tree:
2 failures. Stashing the fix and running the **unmodified** `a975f6c`: **4**
failures, in different tests again (`focus_gained_promotes_client_to_foreground`,
`structured_outer_focus_events_reach_reporting_pane`).

So this is pre-existing and not caused by the fix — but it means §0c's
one-entry flake whitelist understates the problem, and "a second failure is
never a flake" would halt an unattended run on a parallel invocation. Either
pin the suite to `--test-threads=1` or fix the shared-state races. **Not
investigated further; out of scope for this pass.**
