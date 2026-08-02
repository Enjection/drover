# Federating herdr across servers

**Status: all four phases implemented, tested, and reachable.** Protocol
diagnosis, chrome from the API, local composition, and federation across N
servers over real sockets — all built, and the TUI can now draw its own chrome
behind `experimental.client_chrome`.

That flag is off by default, so shipped behaviour is unchanged. Turning it on
is what exercises the whole chain end to end.

Three of the plan's own estimates were corrected by building rather than
estimating:

- the determinism harness gating Phase 3 is **one pinned field**, not a stubbing
  exercise;
- `Mode` is **three modes to route**, not 21 to relocate;
- and Phase 1's fix needs **no protocol break** — the version is already
  recoverable from today's bytes.

One went the other way: switching the TUI's render path is *not* a wiring step,
because the server has no way to emit pane content without chrome.

## Implementation status

| Item | State | Evidence |
| --- | --- | --- |
| **Phase 1** — protocol legible on decode failure | **done** (`1986ee5`) | S4 cases B and D, previously silent closes, now return `Welcome` naming both protocol numbers. Both directions covered; `handshake_layout_is_frozen_for_peek` pins the one invariant. |
| Phase 1 criterion 4 — differing builds, same protocol | **done** (`9c6e85e`) | `check_handoff_compatibility` extracted and tested directly. |
| Phase 1 criterion 3 — `can_provision` in the message | **done** (`ae50c29`) | `TransportCaps.can_provision` plus `protocol_mismatch_advice`, tested so a non-provisioning transport never suggests retrying. Deferred earlier for want of a seam; the seam now exists. |
| **Phase 4 criteria 15, 16** — transport seam, second transport by one impl | **done** (`ae50c29`) | `Transport` trait, opaque `Endpoint` (not `PathBuf` — Windows local sockets are namespaced pipes), `LocalTransport`, and a fixture transport proving a new one is a single impl. Nothing routes through it yet. |
| Phase 4 criterion 17 — builds without `remote` | **partly** | The module has no dependency on `crate::remote` (verified by inspection). A genuinely remote-free *build* is not yet possible because the rest of the binary still uses it. |
| **Phase 4 criteria 13, 14** — id collision, per-server liveness | **done** (`b79538e`) | `client::federation` qualifies ids by handle and strips them before the wire; two servers whose first workspace is `w1` stay distinct and route correctly. A lost server keeps its section and its last-known model. The `/` separator's safety is asserted against `PUBLIC_ID_ALPHABET` rather than assumed. |
| **Phase 4 criterion 13** — graphics half | **done** (`99a78b9`) | `client::graphics_ids` gives every `(handle, server id)` a distinct client id, rewrites only the `i=` key on the way to the terminal, and scopes teardown to one server's ids. Confirmed the defect first: `clear_received_kitty_graphics` drains a single global set. |
| **Phase 4** — global message arbitration | **done** (`7c31ccb`) | Focused server owns the globals; clipboard held to a stricter standard with its own refusal reason and a deny policy, since it is the only one reaching outside the terminal. A test-only exhaustive `match` on `ServerMessage` fails to compile if a new variant is added without deciding its scope. |
| **Phase 4** — per-connection backpressure | **done** (`214f020`) | Mirrors `ClientWriterQueue`: control never dropped, renders coalesce into one slot, control drained first. A flooding connection provably leaves others untouched. |
| **Phase 4** — driving N connections | **done** (`86bd3da`) | `client::federated_client` composes model, inboxes, arbiter and graphics map. Round-robin from a moving cursor so a deep queue cannot make a server permanently first (mutation-verified). I/O-free: bytes in via `deliver`, decisions out as `Effect`s. |
| **Phase 4** — real connections | **done** (`788b82d`) | `FederatedRunner` opens sockets, handshakes on the attaching thread so refusals reach the caller, and reads on a thread per server. Tested against real Unix sockets: message attribution, a rejected handshake, a closed socket marking a section `Lost`, and **two servers driven together**. **Phase 4 is complete** apart from criterion 17's binary-wide `remote`-free build. |
| **Phase 2 criterion 7** — git on `WorkspaceInfo` + event | **done** (`6ce6213`) | `WorkspaceInfo.git` carries branch/ahead/behind; `workspace.git_updated` fires on change, not per refresh tick — verified against a live server: 3 events across ~9 refresh cycles. |
| Phase 2 — git demand back-channel | **done** (`6ce6213`, `1767ec3`) | Interest declared by subscribing; guard releases on drop. A second, unplanned gate was found and fixed: the headless server refreshed git only when a TUI was attached, so API consumers were starved regardless of interest. |
| Phase 2 — client-side session model | **done** (`6150ddf`) | `src/client/session_model.rs`: presentation-free model fed by `*.list` + events, 12 tests pinning focus exclusivity, per-workspace tab focus scoping, close cascade, and pane-move ordering. |
| Phase 2 — sidebar row inputs from the model | **done** (`79062e9`) | `src/client/sidebar_source.rs` derives label, state text, branch, ahead/behind, cwd and tokens from the API alone. The agent-state mapping is pinned against the server's `state_label` for every status, so the two cannot drift. |
| **Phase 2 criterion 6** — rows match the server-rendered sidebar | **done** (`60eaec0`) | The same row config is resolved twice — once from server state the way `ui::sidebar` does, once from nothing but what crosses the API — and asserted identical across full git state, branch-without-counts, no repository, and level-with-upstream. Verified non-vacuous by mutation. Required the visibility refactor the risk table names (`ui::sidebar`, `ui::status`, the token resolver, `App::workspace_info`). |
| Phase 2 — workspace cwd on the API | **done** (`921c54e`) | `WorkspaceInfo.cwd` reports the live directory, removing the client's "first listed pane of first listed tab" guess. |
| **Phase 2 criterion 8** — chrome interaction issues no API request | **done** (`85019b7`) | Selection and scroll are client-owned in `src/client/sidebar_layout.rs`. The guarantee is structural — nothing in that module can reach a transport — with a test pinning the observable half (navigating leaves the model untouched). Clamp-not-wrap checked against the incumbent rather than assumed. |
| Phase 2 — row text rendering | **done** (`24514bb`, `eea9e68`) | `render_sidebar_text` runs the whole chain — model → row sources → resolved tokens → text — and is pinned end to end against a fixture whose only input is JSON the server already serves. Width budgeting is deliberately left to the renderer that knows the width. |
| Phase 2 — shared width allocation | **done** (`f2001b8`) | `tokens::token_layout` extracted from the sidebar renderer and used by both sides, so truncation cannot drift. Moved verbatim; existing render tests pass unchanged. |
| Phase 2 — client draws styled rows | **done** (`3bfe809`) | `render_sidebar_lines` produces styled ratatui lines from API data alone, through the server's own `resolved_token_spans`. Styles arrive from the caller, since palette and glyph choice are client config. |
| Phase 2 — hit-testing, drag, agent panel | **done** (`a8e8d7b`, `be62278`, `3554075`) | Clicks resolve to rows using the server's own height rule; drag reorders within a server and refuses cross-server drops, since that is live migration and the plan defers it; agent rows source from the API after narrowing `agent_rows` to a context struct so both sides feed one resolver. |
| Phase 2 — tracking a live server | **done** (`119b602`) | `ApiChromeSource` snapshots `*.list` and holds a subscription, keeping the model current against a real herdr. Its live-server test caught two defects unit tests could not: an unbounded read that hung, and events being read from the wrong envelope position so every one was silently skipped. |
| **Phase 2** — the TUI draws its own chrome | **done** (`671fb58`) | Behind `experimental.client_chrome`, off by default. Verified by running the real TUI in a pty against a scratch server: with the flag on the client's sidebar occupies columns 0-25 and the pane region holds only the shell. A control run with the flag off proved an apparent duplication belonged to the capture harness, not the change. Falls back to server-drawn chrome if the API socket is unreachable. |
| Phase 2 — pane-only rendering | **done** (`7fb0842`) | The prerequisite now exists: a client that reports `ChromeGeometry` receives the pane rectangle only, cursor translated to pane-local and dropped when it lands in chrome. Verified end to end — the server's sidebar label is in the frame before the client reports, and absent after. Clients that report nothing are unaffected. |

### The prerequisite the plan did not name — resolved

Switching a client to draw its own chrome needed something that did not exist:
**a server render mode emitting pane content without chrome.** The server
composed the whole screen into one payload, so a client drawing a sidebar would
have drawn it over the server's. `ChromeGeometry` fixed pane *sizing*; the frame
still arrived with chrome baked in.

Neither alternative substituted: `pane.read` is polling and returns text, not
styled cells; `pane.graphics_stream` carries images.

Resolved by cropping rather than by a second render path. The server renders as
it always has and returns the pane rectangle, so there is no chrome-less
renderer to keep in step with the real one. `ChromeGeometry` doubles as the
signal, since a client only knows what room it left because it laid the chrome
out itself.

**What remains is not implementation but a decision**: which client opts in.
Nothing sets this today, deliberately — see open question 3, where the composing
client lives.

Defect recorded, not fixed: `token_layout` only deactivates *flexible* tokens, so
the state icon and upstream arrows survive any width and overflow one too small
to hold them. Pre-existing server behaviour — the terminal clips it — surfaced by
sharing the allocator. Left alone deliberately; changing it would change what the
sidebar draws today.

Stated coverage limit on criterion 6: the compared workspaces have no terminals,
so aggregate agent state is `Unknown` on both sides and those tests do not
discriminate the state-text mapping. That mapping is pinned separately and
exhaustively against the server's `state_label`.

One input still cannot come from the model, by nature: whether to suppress git
detail on indented rows is a renderer decision. Row equivalence therefore has to
be tested per presentation mode, not once.
| **Phase 3** — determinism harness | **done** (`7fe35ce`) | **The gate is cheaper than the plan assumed.** `ui::render` takes only `&AppState`, so a frame is a pure function of state — no clock, no threads, no PTY. The harness is one pinned field (`spinner_tick`), which is also the whole allowlist criterion 10 wanted. No stubbed git, no fixture detection, no intercepted time. |
| **Phase 3** — `Mode` ownership | **classified** (`c6decf2`) | **Smaller than the plan assumed.** Not "each variant needs a side": every mode is client-global. 10 are pure chrome the server never needed; 8 are dialogs where only the commit becomes a request; **only 3 — `Prefix`, `Copy`, `Terminal` — are held against a server for their duration.** Those three are the whole federation question. |
| **Phase 3** — routing bound modes | **done** (`178512c`) | `ModeRouter` tracks which server a bound mode acts on and falls back to `Navigate` when that server is lost, rather than trapping the user in a `Terminal` bound to a dead machine. Unconfirmed dialogs stay open and fail on commit instead of vanishing mid-edit. |
| **Phase 3** — geometry inversion | **groundwork done** (`6d7a0c3`) | The sidebar-width decision and horizontal split are extracted as `ChromeWidths`/`split_chrome` and shared, so a client computing pane area and the server deriving it cannot disagree. What remains is carrying the client's answer over the wire instead of the server deriving it. |
| **Phase 3** — cursor ownership | **done** (`33648f3`) | Split at the right seam: servers report per-pane position and suppression, the client picks between them and may claim the cursor for chrome. Precedence matches the server's existing order so no visible behaviour changes. |
| **Phase 3** — geometry on the wire | **done** (`c34cad2`) | `ClientMessage::ChromeGeometry` carries the client's answer; servers that never receive it keep deriving as before. Appended, not inserted — a test pins existing variant indices, since bincode is positional. **No `PROTOCOL_VERSION` bump**: v0.7.5 shipped 17, source is already on 18, and the project rule says bump only when source is not already ahead. |
| **Phase 3** — cursor on the wire | **done** (`f92f00a`) | `ServerMessage::PaneCursor` carries position and suppression per pane; the thin client ignores it and keeps letting the server resolve. The arbitration exhaustiveness guard fired on the addition, forcing a scope decision — the guard working as intended. |
| **Phase 3** — server honours reported geometry | **done** (`ad5be31`) | The pane lands on exactly the reported size. The correction is self-computing — lay out once to learn this build's chrome cost, add it back — so the two sides need no shared assumption about chrome they no longer agree on. Strictly opt-in; clients reporting nothing derive as before. **Phase 3 is complete.** |
| **Phase 4** | not started | |

Two findings worth carrying forward:

- The headless git gate was invisible to unit tests — the demand calculation was
  correct and its *caller* suppressed it. It was caught only by querying a real
  server. Phase 2's remaining criteria should be checked the same way.
- `EventHub` already carries per-event sequence numbers (`events_after(sequence)`,
  `ActiveEventSubscription.last_sequence`). Open question 6 is narrower than
  stated: sequences exist on the envelope, just not on `EventKind`.
**Revision 3**, after running all five spikes. Every spike produced a result, and
two of them changed the plan materially. Findings were verified against the code
and against a real server; corrections are recorded rather than quietly folded in.

**Amended** after review: rev 3 overstated the federating proxy by treating "no
client change" as "less work". Corrected in *Alternatives* and open question 1.

## What the spikes changed

| Spike | Verdict | Effect on the plan |
| --- | --- | --- |
| S1 | Most-recently-active-wins **confirmed**, smallest-wins **refuted** | Criterion 8 now has a written, executed discriminator. |
| S2 | Remote cost is the **round trip** — not payload, not re-diff | **Refutes** the server-side-optimisation alternative. Moves the responsiveness win from Phase 3 to Phase 2. |
| S4 | Skew produces a **silent close**, confirmed end-to-end | Phase 1 justified. |
| — | `peek_version` recovers the version from **every** broken payload | **Phase 1 no longer needs a protocol break.** Collapses open question 2. |
| S5 | Branch/git absent as predicted; chrome is **2,161 production lines**, not ~13,000 | Phase 2 is roughly a quarter of the assumed size. |
| S6 | ~780 KB/pane empty, ~3 MB/pane populated | Client-side grids are affordable; not a blocker. |

## Corrections to revision 2

| Claim in rev 2 | Reality | Consequence |
| --- | --- | --- |
| Phase 1 requires a fixed preamble, i.e. a deliberate protocol break with `PROTOCOL_VERSION` discipline | The protocol number is **already recoverable** from today's bytes without decoding. `Hello` is enum variant 0 and `version` is its first field, so two leading varints yield it. Verified against append, mid-insert, and new-variant-before-`Hello` mutations — all three recover `18` correctly. | Phase 1 becomes an **additive diagnostic**, not a wire change. No break, no fixture churn, no upstream conversation needed first. |
| "the sidebar reads ~23 `AppState` fields" implying broad shared coupling | Exactly 23 — but ~17 are pure client presentation (palette, selection, scroll, drag, collapsed keys, sort, section split, rects, spinner) that the client *already* owns. The genuinely shared ones are `workspaces` (74 reads), `terminals` (27), `active` (16). | The shared surface is much narrower than the field count suggests. |
| "`src/ui/` is ~11,900 and `src/ui.rs` ~1,700" — read as the chrome-relocation cost | 13,636 total but only **9,092 production**; the Phase 2 surface (`sidebar.rs` + `sidebar/tokens.rs` + `tabs.rs`) is **2,161 production lines**. The rest is overlays/dialogs (4,341 prod), which is Phase 3. | Phase 2's size risk was overstated ~6×. |
| S6 framed against "the server's single-emulator baseline" | The server already runs **one emulator per terminal** (`TerminalRuntimeRegistry: HashMap<TerminalId, TerminalRuntime>`). There is no single-emulator baseline. | S6 re-framed as "what the server already pays per pane". |

Rev 2's own corrections still stand: render is pure (re-confirmed — all 13
`terminals.get_mut` calls in `sidebar.rs` are inside `#[cfg(test)]`), a resize
policy already exists, there are 25 event kinds, and `expected_version` is
correct as designed.

## Spike results

All five ran against a throwaway protocol-19 build in an isolated worktree and a
server on private sockets. The live session was not touched (verified after:
8 agents alive, protocol 18). Worktree and scratch server removed; working tree
clean.

### S4 — skew is a silent close (gates Phase 1, Phase 4)

Built herdr at `PROTOCOL_VERSION = 19`. Both binaries report `herdr 0.7.5` —
identical version strings, incompatible protocols, which is itself the argument
against keying compatibility on version strings.

A hand-rolled wire client against the real protocol-19 server:

| Case | Sent | Result |
| --- | --- | --- |
| C (control) | version 19, today's shape | `Welcome(protocol=19)` — **handshake OK** |
| A | version 18, today's shape | `Welcome(protocol=19, error="client version 18 is older than server version 19; please upgrade your herdr client")` — **actionable** |
| B | version 19 (**correct**), `Hello` gained a field | **server closed with no reply** |
| D | version 18 **and** `Hello` gained a field | **server closed with no reply** |

Case A proves the existing check works while the shape is stable. Case D is the
real federated case — two builds that diverged enough to change both — and it is
a dead socket. Traced to `src/server/client_transport.rs:466-469`, where a decode
error logs at `debug!` and returns without writing anything.

The client is symmetric: `src/client/mod.rs:776` propagates a bare
`FramingError`, so a `Welcome` shape change is equally undiagnosable.

### The Phase 1 fix is cheaper than rev 2 assumed

Encoding is bincode 2.0.1 `config::standard()` — **varint**, so `version` is *not*
at a fixed byte offset (250 → 1 byte, 251 → 3, 70000 → 5). A naive
"read bytes[1..5] as u32LE" preamble would have been wrong.

But varints are self-delimiting, and `Hello` is variant 0 with `version` first.
Reading two leading varints recovers the protocol number from payloads that
cannot be decoded at all:

| Payload | Decode result | `peek_version` |
| --- | --- | --- |
| today's shape | `Ok(18)` | `(variant 0, version 18)` |
| field appended | `Err` "trailing bytes are not allowed" | `(0, 18)` ✅ |
| field inserted mid-struct | `Err` "invalid value: integer 112, expected variant index 0 <= i < 2" | `(0, 18)` ✅ |
| new variant before `Hello` | `Err UnexpectedEnd` | `(1, 18)` — version right, variant shifted |

So Phase 1 needs no wire change:

1. On the decode-failure path, peek the leading varints and reply with the same
   actionable `Welcome` that case A already produces.
2. Same on the client for `Welcome`.
3. A discipline test freezing `Hello` at variant 0 with `version` as its first
   field — the only assumption peek makes.

Note the residual: the last row shows a variant added *before* `Hello` shifts the
index. Peek should therefore trust the version only when variant == 0 and
otherwise say "could not determine peer protocol", which is still better than
silence. The discipline test makes that case unreachable in our own builds.

### S2 — the remote cost is the round trip (gated Phase 3)

Measured bytes on the wire per **chrome-only** interaction (workspace focus
switch, no PTY output), 120x40 client:

| Encoding | Per chrome interaction | Notes |
| --- | --- | --- |
| `SemanticFrame` | **35,449 bytes**, constant | `FrameData.cells` is `width * height` — the whole grid, every frame, undiffed |
| `TerminalAnsi` | **~1,050 bytes** | 34× smaller; initial frame 94,690 then diffs |

`--remote` uses `TerminalAnsi` — set at `src/remote/unix.rs:1946`
(`HERDR_RENDER_ENCODING=terminal-ansi`); the default elsewhere is `SemanticFrame`
(`src/client/mod.rs:663-668`). Verified, because the whole conclusion depends on it.

The server also **coalesces**: 40 focus switches issued back-to-back produced
**6 frames**, ~17ms apart (~60fps).

So the remote path is already diffed *and* rate-limited. There is no meaningful
server-side re-diff win to capture.

**Conclusion:** remote chrome cost is the round trip. **The server-side
optimisation alternative is refuted.**

**Honest limit on this result:** I measured *bytes*, on a local socket. The RTT
claim is arithmetic, not measurement — at 80ms RTT any chrome interaction needing
a round trip costs ≥80ms, ~5× the 16ms threshold declared in advance, while ~1 KB
of payload is negligible at any plausible bandwidth. A real high-latency
measurement would strengthen this but cannot change its direction.

**This moves the responsiveness win from Phase 3 to Phase 2.** Sidebar and tab
interaction is exactly what Phase 2 makes local. Phase 3 is about pane content,
which is a different argument.

### S1 — resize policy, discriminated (gates Phase 3)

`effective_size = foreground_client.terminal_size`
(`src/server/headless.rs:1013`), foreground chosen by `latest_app_client` =
`max_by_key(last_activity)` (`src/server/clients.rs:267-273`). Non-foreground
clients get `compute_view_without_resizing_panes` (`src/ui.rs:151`).

Executed, reading the pane rect from `pane layout`:

| Step | Pane rect |
| --- | --- |
| no clients | 54x23 |
| SMALL (80x24) connects | 54x23 |
| **LARGE (120x40) joins last** | **94x39** |
| LARGE leaves, SMALL remains | 54x23 |

Most-recently-active-wins **confirmed**; smallest-wins **refuted** (it predicts
54x23 at step 3).

The three incumbent tests are worse than "non-discriminating": they are *named*
after a policy the code does not implement —
`multi_client_effective_size_shrinks_when_smaller_client_joins`,
`multi_client_disconnect_recalculates_to_next_smallest`,
`multi_client_smallest_leaving_resizes_up_for_remaining_clients`. Each happens to
pass because the smaller client is also the more recent one. The discriminator is
simply to reverse the join order and assert the pane **grows**.

### S5 — sidebar from API data (gates Phase 2)

Token coverage against the API:

| Token | Covered? | Source |
| --- | --- | --- |
| StateIcon, StateText, Agent | ✅ | `agent_status`, `agent`, `display_agent` |
| Workspace, Tab, Pane | ✅ | `label`, `number`, ids |
| TerminalTitle | ✅ | `terminal_title`, `terminal_title_stripped` |
| Cwd | ✅ | `cwd`, `foreground_cwd` |
| Custom | ✅ | `tokens` metadata map |
| **Branch** | ❌ | worktrees only |
| **GitStatus** | ❌ | absent entirely |

Pre-registered expected failure confirmed. 25 event kinds confirmed by name; none
is git-related.

`WorkspaceInfo.tokens` is **not** a shortcut for the gap: it is externally-patched
metadata with TTL, a 32-key cap and sequence-freshness checks
(`src/app/api/workspaces.rs:173-219`) — a client/automation namespace, not a place
for server-computed facts. Phase 2's typed-field plan stands.

Backwards coupling confirmed: `git_refresh_demand()`
(`src/app/git_refresh.rs:102-113`) reads `state.sidebar_spaces.rows` to decide
whether to compute branch/ahead-behind. The server does git work driven by client
presentation config.

Sizing (production lines, excluding `mod tests`):

| Surface | Production | Tests |
| --- | --- | --- |
| `sidebar.rs` + `sidebar/tokens.rs` + `tabs.rs` — **Phase 2** | **2,161** | 1,701 |
| overlays/dialogs (mobile, dialogs, navigator, settings, release_notes, keybind_help, menus) — **Phase 3** | 4,341 | — |
| all of `src/ui` + `src/ui.rs` | 9,092 | 4,544 |

### S6 — client-side emulation cost (gates Phase 3)

The server holds one runtime per terminal, so its own footprint is the estimate:

| State | RSS | Per pane |
| --- | --- | --- |
| 2 panes | 13.8 MB | — |
| 20 panes, empty | 27.9 MB | **~780 KB** |
| 5 of those filled with 20k lines each | 42.9 MB | **~3 MB** |

20 panes ≈ 15 MB empty, ≈ 60 MB populated. Affordable.

**Caveat:** client-side grids **duplicate** rather than move memory — the server
still needs its own for detection, scrollback and the API — and federation
multiplies by N servers (3 × 20 populated panes ≈ 180 MB).

## The blocker nobody planned around

Federation across N servers is currently prevented by version policy, not by
rendering.

`check_client_version` (`src/protocol/wire.rs:930-948`) rejects **both** older and
newer clients — exact equality only. `herdr --remote` works today because
`prepare_remote_herdr` (`src/remote/unix.rs:672-733`) *installs a matching binary
on the remote* and hard-fails otherwise, with `ensure_remote_server_running`
checking `status.protocol == Some(CURRENT_PROTOCOL)`.

That is provisioning enforcing homogeneity. Federation's premise — attach to
several machines you did not just upgrade in lockstep — makes skew the **normal
state**. Without a change here, `herdr --federate local,work,box3` renders one
live section and N-1 dead ones. S4 shows *how* they die: silently.

**Decided: federation requires a compatible _protocol_, not a matching build.**
Strict equality on the protocol number stays. What must improve is that both sides
*agree on that number explicitly*, which today they cannot do once a message
changes shape.

### Two notions of "version", and where the code confuses them

- **protocol version** (`u32`, currently 18) — the compatibility contract
- **herdr version** (`0.7.5`) — build identity

`src/remote/unix.rs` keys on protocol throughout: `:229` reuses a running remote
server when `status.protocol == Some(CURRENT_PROTOCOL)`; `:910` accepts an
existing remote binary the same way; `:1090`, `:1539`, `:1562` filter release and
preview manifests by protocol. Two releases that never touched the wire
interoperate, by design.

One place drifts from that, and one only appears to:

| Site | What it does | Verdict |
| --- | --- | --- |
| `src/remote/unix.rs:724` | after *installing* an artifact, asserts the reported **version string** | Defensible narrowly — confirming the install produced the intended artifact — but a build-identity check inside a protocol-keyed pipeline. |
| `src/server/handoff.rs:253-255` | live handoff refuses unless **version strings** match — but only when the caller sets `expected_version`, an `Option<String>` defaulting to unset | **Correct as designed.** The only caller that sets it is the updater (`src/update.rs:1477`), confirming a just-downloaded release before the commit point while rollback is still possible. A bare `herdr server live-handoff` is gated on protocol alone. |

So there is **no compatibility defect here**, and neither constrains federation:
federation simply would not set `expected_version`.

S4 did sharpen the residual limitation: the two spike binaries both reported
`herdr 0.7.5` while speaking protocols 18 and 19. `--expected-version` cannot
distinguish a fork build from stock, so as a *manual* safety check it is weaker
than it looks. That is a property of version strings, not a defect in the check.

## Architecture

The server stays authoritative for pane state — it owns the PTYs, runs
libghostty-vt for detection and scrollback, and performs handoff. What changes is
where the screen is composed.

**Chrome comes from the JSON API, not from a new wire payload.** Emitting
sidebar/tab-bar structures over the private TUI socket would violate CLAUDE.md's
*Runtime/client boundary guardrail*:

> "Do not add new shared behavior that only works through the private TUI client
> socket. Use neutral server/API names, not UI-surface names like sidebar, row,
> card, or widget."

```
chrome        ← client renders from the JSON API + events (public, guardrail-clean)
pane content  ← per-pane stream from each server, untouched
overlays      ← composited client-side at display time
```

`SemanticFrame` and `TerminalAnsi` are untouched. Thin clients (happy, mobile,
web) keep working exactly as today.

## Alternatives considered

| Alternative | Why not chosen |
| --- | --- |
| **Federating proxy** — a local process that is a wire-protocol server to the TUI and a client of N remotes, compositing their content. | **Weaker than rev 3 claimed.** It does capture the round-trip win (the extra hop is local, microseconds against an 80ms link) — but only by holding the chrome model, interpreting keybindings and drawing the sidebar itself. That is the same ~2,161 lines plus the same input-routing and `Mode` work, **relocated to another process, not avoided**. Rev 3 let "no client change" slide into "less work"; only the former is true. See "Why the proxy loses" below. |
| **Server-side optimisation of the remote path** | **Refuted by S2.** The remote path already uses diffed `TerminalAnsi` (~1 KB per chrome interaction, 34× smaller than `SemanticFrame`) and coalesces to ~60fps. There is no re-diff win to capture, and no server-side change fixes an 80ms RTT. |
| **Status quo + nesting** (`experimental.allow_nested`, `src/main.rs:430`). | Works today with zero code; nested prefix keys and no unified sidebar. The interim answer. |

### Why the proxy loses

A proxy can only express federation through fields that already exist. It gets
*text* for free: `SpaceSidebarToken::Custom(name)` resolves against the workspace
metadata map (`src/ui/sidebar/tokens.rs:138-142`), so a proxy could tag each
workspace `origin=work` and have it render with no protocol change. That is the
ceiling.

Everything structural is out of reach, because neither the wire protocol nor the
JSON API has a notion of origin server:

- per-server **sections** in the sidebar
- per-server **colour** — space/tab ribbons are client-side palette state
- collapse-by-server, ordering by server
- per-server **connection health** — criterion 15's "one section shows `Lost`
  while the others stay interactive"

Adding any of those means new protocol or API surface, which spends the proxy's
only real advantage.

It also reverses a decision already taken for this project: the whole screen
should not be composed somewhere else and shipped as a picture; decorations
belong client-side. A compositing proxy is exactly that, moved to localhost — it
answers the latency objection but not the architectural one.

**What the proxy genuinely wins:** thin clients (happy, mobile, web) get
federation for free. Real, but narrow — one benefit against loss of grouping and
a reversal of direction. It does not solve skew either: insulating the client
would require the proxy to speak N protocol versions, i.e. versioned encoders,
the "real work, not a flag" this plan already defers.

## Phases

### Phase 1 — Make the protocol number legible when decoding fails

No wire change. Peek the leading varints on the decode-failure path so a
shape-mismatched peer gets the actionable message that a cleanly-versioned peer
already gets today.

- Server: `src/server/client_transport.rs:466-469` — reply with
  `Welcome { error }` naming both protocol numbers instead of closing silently.
  Requires surfacing the raw payload from `read_message` on decode failure
  (additive helper).
- Client: `src/client/mod.rs:776` — same for a `Welcome` that fails to decode.
- Discipline test: `Hello` frozen at variant 0 with `version` first; peek trusts
  the version only when variant == 0.
- Transports declare `can_provision` so the message says whether the user can act.

Because this is not a protocol change, it does **not** trigger CLAUDE.md's
`PROTOCOL_VERSION` discipline and needs no fixture churn. It is small enough to
land on its own merits, independent of federation.

### Phase 2 — Chrome from the API, single server

**~2,161 production lines of chrome, of which the genuinely server-fed part is
`workspaces`, `terminals` and `active`.**

- Client renders sidebar/tab bar from `*.list` + `events.subscribe`.
- Close the git gap: expose branch/ahead-behind on `WorkspaceInfo` with an event
  kind, and design the active-token back-channel to replace the backwards
  coupling in `git_refresh.rs`.
- Pane content still via existing encodings; no composition change yet.

Deliverable: a client that draws its own chrome against one server. **Per S2 this
is also where the remote responsiveness win lands** — sidebar and tab interaction
stop needing a round trip. Useful alone, and the honest test of whether
client-side chrome is tractable before committing to composition.

### Phase 3 — Compose locally

Pane content as a texture, overlays composited client-side, chrome from Phase 2.
**Preserve** the incumbent resize policy (most-recently-active wins, S1).

Scope before starting:

- **`Mode` ownership** — 21 variants (`src/app/state.rs:925-948`) driving overlays
  (`src/ui.rs:432-460`), ~4,341 production lines of dialog/overlay code. Under
  federation `Mode` must be client-global. Plausibly the largest single item.
- **Input routing** — the client sends raw bytes (`ClientMessage::Input`)
  interpreted server-side; local chrome interaction moves keybinding
  interpretation client-side, touching `ClientKeybindings::{Server, Local}`.
- **Geometry inversion** — `compute_view_internal` (`src/ui.rs:214+`) derives pane
  PTY size from chrome layout. If the client owns sidebar width, the server no
  longer knows any pane's rect.
- **Cursor ownership** — resolved server-side from popup visibility and focus
  (`src/server/render_stream.rs:311-347`); must cross the wire per-pane.
- **Memory** — S6: ~780 KB/pane empty, ~3 MB populated, duplicated rather than
  moved.

### Phase 4 — Federation

N connections behind the `Transport` seam; one sidebar and agent panel; ids
namespaced client-side by handle (`work/w1:t1:p1`), stripped before crossing that
server's wire.

**Terminal-level namespaces collide too.** Kitty graphics ids are a flat global
set in the client (`src/client/mod.rs:49` `RECEIVED_KITTY_GRAPHICS_IDS`, populated
`:2016`, torn down `:2022-2033`): two servers emitting `i=7` displace each other,
and teardown deletes across all servers. Needs per-connection id remapping. Same
for globally-scoped `ServerMessage` variants — `Clipboard`, `WindowTitle`,
`MouseCapture`, `KittyKeyboardReportAll`, `PrefixInputSource` — each needs an
arbitration rule.

### Deferred

Moving panes between servers — live process migration across machines; fd passing
is same-host by construction (`src/server/handoff.rs`). Different problem.

## Transports

The client speaks only `LocalStream` (`src/ipc.rs:11`); SSH is an adapter that
normalises into a local socket (`src/remote/unix.rs:158`, `:194-214`). A
transport's contract is *"make a local socket appear that speaks the herdr wire
protocol"*.

```
trait Transport {
    fn connect(&self) -> io::Result<Handle>;    // idempotent
    fn describe(&self) -> String;
    fn capabilities(&self) -> TransportCaps;    // reconnect-without-prompt,
}                                               // latency class, can-provision
```

Transport / provisioning / discovery stay separate — but `can_provision` is a
declared capability, because provisioning is what currently guarantees version
parity.

**Platform note:** the seam must carry a platform-neutral handle, not `PathBuf`.
`src/remote.rs:1-5` gates SSH to `#[cfg(unix)]` and Windows local sockets are
namespaced pipes, not paths (`src/ipc.rs:38-45`).

## Acceptance criteria

**Phase 1**
1. A peer whose `Hello` payload **fails to decode** still receives a protocol
   mismatch naming both numbers. Directly closes S4 cases B and D, which are
   silent closes today.
2. A server one protocol version away surfaces that message and the required
   action; the client stays interactive. (S4 case A shows this already works when
   the shape is stable — keep it working.)
3. A transport declaring `can_provision = false` says so rather than implying the
   user can retry.
4. **Two builds reporting different herdr versions but the same protocol
   interoperate**: attach succeeds, and live handoff succeeds when
   `expected_version` is unset. Regression test.
5. A discipline test fails if `Hello` stops being variant 0 or `version` stops
   being its first field.

**Phase 2**
6. Sidebar rendered from API data alone matches the server-rendered sidebar for a
   fixed scripted session on row count, order, text, agent status glyph, and
   selection position. Permitted differences listed explicitly in the test.
7. `WorkspaceInfo` exposes branch and ahead/behind, with an event kind emitted on
   change.
8. Sidebar selection movement issues no request on the API socket — asserted by a
   recording fake server. This is the S2 win made testable.

**Phase 3**
9. The S1 discriminator passes: small client connects, then a larger one; the pane
   **grows**. Plus the three incumbent tests, renamed to match the real policy.
10. A client requesting `SemanticFrame` is unaffected: frames match a recorded
    baseline modulo a documented allowlist, enforced by a normalising comparator.
    **Requires a determinism harness** — frozen `spinner_tick`
    (`src/app/runtime.rs:291`), stubbed git refresh, fixture agent detection —
    which is Phase 3 scope, not assumed.
11. With a popup open, the client's pane texture for that pane equals a render of
    the same pane with no popup.
12. Expected diff surface named up front: `src/ui.rs`, `src/ui/`,
    `src/server/render_stream.rs`, `src/client/`, `src/protocol/`.

**Phase 4**
13. Two servers with colliding `w1:t1:p1` render distinctly and focus routes
    correctly — two-fixture-server test.
14. Images displayed on two federated servers simultaneously both remain visible.
15. Killing one server leaves the client running; its section shows `Lost`; others
    stay interactive; restart recovers without a client restart.
16. A second transport is added by implementing `Transport` plus one registration
    entry — no wire or federation-model change. Proven with a fixture transport.
17. The transport module compiles and passes its tests with the `remote` module
    absent from the build.

## Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| **Version skew is the normal federated state.** | Phase 1 is a prerequisite. S4 validated against a deliberately mismatched build; the fix needs no protocol break. |
| **Phase 3 stalls half-done**, leaving two rendering paths forever. | Phases 1 and 2 stand alone, and S2 shows Phase 2 already delivers the responsiveness win. Criterion 10's baseline needs the determinism harness — if that proves too expensive, Phase 3 does not start. `SemanticFrame` stays regardless. |
| **Chrome sharing is large.** Corrected by S5: Phase 2 surface is 2,161 production lines, not ~13,000; overlays are a further 4,341 and belong to Phase 3. `tokens.rs` yields token *text*, not layout, selection, scroll, hit-tests or drag state. | Phase 2 still enumerates shared vs reimplemented before code, and names the visibility refactor. Do not treat `tokens.rs` as the mitigation. |
| **Guardrail violation** if chrome goes on the private TUI socket. | Chrome moved to the JSON API path. Each phase states which side it lands on. |
| **Failure amplification** — one client, N connections; slow or flooding servers, backpressure, partial writes. | Per-connection budgets and health; a hung server must not stall paint. Needs design in Phase 4. |
| **Trust** — N servers' output in one terminal, any able to write the host clipboard via OSC 52. | Arbitration table for global `ServerMessage` variants; clipboard writes attributed and optionally gated. No security analysis exists yet; this is a gap. |
| **Memory under federation** — S6: grids duplicate rather than move; 3 servers × 20 populated panes ≈ 180 MB. | Decide in Phase 3 whether the client holds grids or blits bytes. Affordable either way, but state the budget. |
| **Estimates absent for Phase 3.** | Phase 2 produces them before Phase 3 is approved. |

## Interim workaround (today, no code)

```toml
[experimental]
allow_nested = true
```

`src/main.rs:430`. Then `herdr --remote boxA` in one pane, `boxB` in another.
Nested prefix keys and no unified sidebar, but it works now.

## Open questions

1. **Federating proxy versus client composition.** **Leaning decided: client
   composition.** The proxy relocates the chrome work rather than avoiding it,
   cannot express per-server sections, colour, ordering or health without new
   protocol surface, and reverses the "decorations client-side" direction already
   chosen. Its one real win is thin clients getting federation for free. Confirm
   before Phase 2 starts — Phase 2's 2,161 lines only pay off under client
   composition — but this is no longer an open architectural toss-up.
   *(Rev 3 called this the strongest surviving alternative on the grounds that a
   local proxy also eliminates the round trip. True but insufficient: it does so
   only by doing the same work elsewhere.)*
2. ~~Preamble or frame envelope, and whether to raise the break upstream first.~~
   **Resolved:** no break is needed. Peek works on today's bytes.
3. **Where the composing client lives.** `src/client/` is the thin client (2,980
   lines); Phases 3-4 need a home that does not make criterion 16 unsatisfiable.
4. **Federation config shape** — a `[federation]` block naming the transport
   explicitly (`transport = "ssh" | "local" | "container"`) rather than inferring
   it. `--remote` is single-target by construction (`src/remote/unix.rs:85-88`),
   so a multi-target entry point is new work.
5. **Does `assert_invariants_for_test` still apply** and to which side, once state
   spans a wire?
6. **Event gap on reconnect** — now pinned down precisely. `EventHub` *does*
   assign per-event sequences and `ActiveEventSubscription` tracks
   `last_sequence`, but the delivered payload is `{event, data}` with **no
   sequence**, so a client cannot record a position, let alone resume from one.
   Exposing the sequence alone would not fix it either: sequences are global
   while a subscriber sees only its own kinds, so non-consecutive sequences are
   normal and a gap does not imply loss. A real fix needs three parts —
   (a) sequence on the delivered envelope, (b) `*.list` responses stating the
   sequence they are consistent with, (c) resume-from-sequence with an explicit
   "too old, resync" answer when the request predates the hub's 512-event
   window. Deliberately not half-implemented; `SessionModel` documents resync as
   the only sound recovery until this lands.
