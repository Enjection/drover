# The drover seam, and migrating today's divergence onto it

**Status:** pending approval
**Date:** 2026-08-02
**Revision:** 2 — rewritten after Architect + Critic review. Revision 1's
measurements were wrong in ways that invalidated its scope, its acceptance
criteria and its sequencing. See "What revision 1 got wrong".

## Requirements summary

Make continuous rebase onto upstream affordable, and move today's divergence
onto whatever mechanism achieves that.

Operating model: **continuous rebase** — drover is a patch series replayed onto
upstream regularly, not a branch that merges from it. A rebase replays the whole
series every time, so conflict surface is **rent, not a toll**.

## How every number here was produced

Principle 3 applies to this plan's own figures. `$BASE` is the merge base
`d4e0dd3d`; all hunk counts are at **`-U3`**.

```sh
BASE=$(git merge-base HEAD origin/master)          # d4e0dd3d

# the 83 upstream-owned files we modify
git diff --name-only "$BASE"..HEAD -- 'src/*' \
  | while read -r f; do git cat-file -e "$BASE:$f" 2>/dev/null && echo "$f"; done

# 524 hunks in them
git diff -U3 "$BASE"..HEAD -- $(<that list>) | grep -c '^@@'

# Class A = 98 (touches any path present at $BASE), Class B = 19 (does not)
for c in $(git rev-list "$BASE"..HEAD); do
  git show --name-only --format= "$c" \
    | while read -r f; do [ -n "$f" ] && git cat-file -e "$BASE:$f" 2>/dev/null \
        && echo A && break; done
done
```

Phase 0 commits this as a script so the before/after comparison is run, not
retyped.

**Class B is defined as: files absent at `$BASE`.** Revision 1 used "files we
think of as ours", which put `src/client/mod.rs` in both classes — it exists at
`$BASE`, carries 22 hunks and has seen 5 upstream commits since.

## What revision 1 got wrong

Recorded because the errors are instructive, and because two acceptance criteria
below exist to stop them recurring.

| claim | reality | consequence |
|---|---|---|
| "156 hunks across 9 upstream-owned files" | **524 hunks across 83** under `src/` | Revision 1 measured the *conflict set* from one trial merge and presented it as the *divergence surface*. The design was scoped to 28% of the problem |
| Class A 69 / Class B 48 | **Class A 98 / Class B 19** | The contribution escape hatch is a third the assumed size; the per-file curation target was unreachable |
| `src/client/**` is Class B, never conflicts | `src/client/mod.rs` exists at base, 22 hunks, 5 upstream commits since | Self-contradictory: the same file appeared in both classes |
| Hunks are a stable metric | Hunk count is a function of `-U`: `state.rs` is 49 hunks at `-U0`, 33 at `-U3`, **1 at `-U200`** | **All four footprint criteria passed on unmodified `HEAD`.** They measured nothing |
| S4 stops drover modifying `PROTOCOL_VERSION` | The fork **never** modified it. Base 18, fork 18, upstream 19 | The criterion was already satisfied; the proposed `18+1` would alias upstream's real 19 |
| The largest divergence is the sidebar | **`src/persist/restore.rs` — 48 hunks**, persisted state, absent from revision 1 entirely | 368 hunks in 74 files were governed by no criterion |

The through-line: revision 1 optimised the surface it had measured rather than
the surface that exists. Principle 3 below is the direct response.

## Principles

1. **Upstream files declare extension points; they never hold our logic.**
2. **Identity is stable and named; presentation is transient and indexed.**
3. **Measure the whole surface before designing for part of it.** Every metric
   must name the exact command that produces it.
4. **A hook body may implement drover behaviour. It may not re-implement
   upstream's.** *(New — see the shadow-file finding.)*
5. **Prefer a compile error to silent drift.**

## Decision drivers

1. **Silent-failure risk** *(promoted to first)*. Git auto-merges an in-place
   modification whenever upstream's edit is a few lines away, producing code
   that builds, passes and behaves wrongly. `src/app/input/mouse.rs:558-618`
   encodes sidebar hit-test priority **positionally, with no type**. That class
   of bug already cost this project a revert (`52d884a`).
2. **Recurring cost.** Rent, not toll — but see the honest caveat: conflict
   stops are not fungible, and the trial rebase stopped on *one* expensive
   collision, not 69 equal ones.
3. **Hot-path cost.** The entry list is rebuilt several times per frame.

## Viable options

**A — the seam.** Extension points in upstream files, logic in `src/drover/**`.
*Pros:* converts positional/implicit contracts into named ones that break the
build; removes drover's per-frame `String` allocations. *Cons:* refactor risk on
code verified today; cannot move in-place modifications (~half the hunks); scope
must be re-derived.

**B — ledger only.** Manage divergence as an indexed patch inventory, mirroring
`vendor/libghostty-vt.patches.md` and its `just check` enforcement.
*Pros:* zero refactor risk; the repo's own idiom, already enforced; a full file
census would have caught revision 1's scope error on day one. *Cons:* documents
the tax rather than reducing it; leaves the in-place hunks that auto-merge
wrongly.

**C — upstream the hooks.** *Rejected:* gated on the external-contributor
process (accepted issue + maintainer approval), unbounded latency, and upstream
has no reason to want drover's seam. Revisit per-hook later.

**D — stop tracking upstream; cherry-pick.** *Rejected:* abandons the stated
model; drift compounds.

**E — reduce divergence instead of managing it.** Delete or narrow drover
features; move federated sidebar work into client-owned views that never
re-enter `src/ui/sidebar.rs`.
*Pros:* the only option that shrinks the problem rather than reorganising it.
*Cons:* costs features; needs the census first to know what it would buy.

**F — raise cadence, change nothing structural.** Rebase weekly so each conflict
is small and in context.
*Pros:* free; the trial rebase's one expensive collision came from 79 commits of
accumulated drift. *Cons:* does nothing for the in-place-hunk failure mode.

**Chosen: B → measure → then A scoped by what B reveals, with F adopted
immediately regardless.** B and F are cheap and independently correct. A is
justified by driver 1, not by conflict counts.

## Design

Unchanged from revision 1 and still sound: **S1** one struct field per upstream
struct (`AppState.drover`, `ViewState.drover`, `Workspace.drover_group`);
**S2** one enum variant per upstream enum (`Mode::Drover(DroverMode)` — must stay
`Copy`, `state.rs:984`; `WorkspaceListEntry::Drover(DroverRow)`;
`ContextMenuKind::Drover(DroverMenu)`). Both verified wire-safe: neither `Mode`
nor `ContextMenuKind` derives `Serialize`.

**S3 revised — the hook signatures from revision 1 were wrong.**

- `decorate(app, &mut entries)` **cannot express the behaviour it replaces.**
  The grouping logic is interleaved *and subtractive*: `src/ui/sidebar.rs:483-496`
  `continue`s past upstream's own worktree-collapse branch at `:503-528`, and the
  two paths disagree on `indented`, which upstream's `next_entry_is_indented_workspace`
  (`:369`) reads for row gaps — and which upstream changed on 2026-07-31 in
  `7db744ab`. Replace with a hook *inside* the loop:
  `drover::sidebar::step(app, &GroupedEntry, &mut Vec, &mut FoldState) -> ControlFlow`.
- `place(..., &mut view)` **inverts Principle 1** — upstream's struct holds our
  write. Use `place(app, row, rect) -> Option<DroverArea>`.
- `sidebar_click -> bool` **is lossy**: the enclosing function returns
  `Option<MouseAction>`, so `bool` forbids drover ever emitting one. Use
  `enum SidebarClick { NotMine, Consumed, Action(MouseAction) }`.
- `GroupId` must be **generation-stamped** (`{ gen: u32, idx: u32 }`), because
  `ViewState`'s published hit areas are read on a *later* input event and a
  projection can land in between. Still `Copy`, still allocation-free.
- **The side table is load-bearing and was left unstated.** `DroverRow` carries
  *only* `GroupId`; the handle and label live once in
  `DroverState.groups: Vec<DroverGroup { handle: String, label: String }>`,
  rebuilt per projection. This is what makes both
  `size_of::<WorkspaceListEntry>() <= 16` and "no `String` per header/footer"
  reachable — without it they contradict Principle 2's "identity stays `String`",
  because the `String`s would still be in the row. Today's enum holds two
  `String`s in `GroupHeader` and one in `GroupFooter` (`sidebar.rs:334-360`),
  which is why it is ≥56 bytes.

The "39 hunks → ~5" estimate is **withdrawn** pending a signature that works.

**S4 withdrawn and replaced — and it exposed a live bug.**

Drover appended `RenderEncoding::SemanticDelta`, `ChromeGeometry` and
`ServerEvent::PaneCursor` **without bumping `PROTOCOL_VERSION`**. A drover build
and a stock herdr build both report `18`, pass the equality check at
`wire.rs:1174`, and negotiate as compatible while speaking different wire shapes.
This also violates `CLAUDE.md`'s explicit rule on protocol bumps.

Replace with an independent namespace — `drover_revision: Option<u32>` with
`#[serde(default)]` on `Hello`/`Welcome`, so an upstream server decodes it absent
and refuses. Apply the nesting rule to **every** enum crossing the wire, not just
message enums: `RenderEncoding` is a *field type*, so message-enum nesting does
not protect it, and upstream's next encoding takes `SemanticDelta`'s index.

**This is a correctness defect, not a rebase concern. It moves to Phase 0 and
ships independently of everything else in this plan.**

## Performance

The direction holds — drover's headers and footers allocate `String`s on a path
rebuilt several times per frame — but two claims are corrected:

- **"Zero heap allocations" is unachievable and contradicts Principle 1.**
  `workspace_list_entries_inner` allocates `Vec<GroupMember>` (`sidebar.rs:426`)
  and `group_entries` allocates a `HashMap`, a `HashSet` and a `Vec` per group
  (`sidebar/grouping.rs:41-76`) — all upstream-owned. Reaching zero means
  rewriting upstream hot-path code, which is what the seam exists to avoid.
  Restated goal: **no `String` allocation per group header or footer**.
- **"~8–12 rebuilds per frame" was reasoned, not traced.** Now measured:
  **7** — 3 in `compute_workspace_list_areas`, 4 in the render — pinned by
  `a_frame_rebuilds_the_entry_list_this_many_times`. With two servers that is
  6 `String`s per rebuild, so **42 string allocations per frame**, ~2,500/s at
  60 fps.
- **Row size measured at 56 bytes** (`a_workspace_list_row_is_this_big`), from
  two `String`s in `GroupHeader` and one in `GroupFooter`.
- **No allocation-counting dependency is needed.** `size_of::<String>()` is 24,
  so a row bounded at 16 bytes *cannot* contain one. The size assertion is the
  allocation assertion, checked at compile time, and `dhat` is not added —
  `CLAUDE.md` asks for a reason before a dependency and there is not one.

## Corner cases

Carried from revision 1 and verified accurate: `Mode` must stay `Copy` (1);
`dense_index`/`ALL_MODES` completeness (2) — **plus `HIGHEST_MODE_INDEX`
(`mode_ownership.rs:124`) must become derived**; `ownership()` classification (3);
`GroupId` never as identity (4); unknown ids must be total, not silent (5);
server-side inertness (6); persistence exclusion (7); mobile filter (8);
`ViewState` destructure test (9); invariant bounds (10); author dates on re-cut
(13) — **5 distinct days, not 6**; contribution total drops (14); `rebase -i`
unavailable (15); hooks as upstream-symbol dependencies (16).

**New:**

18. **Shadow files go stale silently.** `src/ui/sidebar/grouping.rs` and
    `src/client/mode_ownership.rs` are absent at base *and* absent upstream —
    fork-created re-implementations of upstream logic upstream still keeps
    inline. Upstream has since shipped `8843bbb0` and `7db744ab` against its
    version. Our copies will never receive them. "Never conflicts" and "never
    gets upstream's fixes" are the same fact, and revision 1 counted only one
    side. Principle 4 is the rule; the ledger must record the shadowed upstream
    symbol and the fork-point commit.
19. **`Workspace.group_key: Option<String>` → `Option<GroupId>` is an identity
    refactor over persisted state.** `restore.rs` (48 hunks) and `snapshot.rs`
    (12) sit in that path. `CLAUDE.md` mandates `assert_invariants_for_test` with
    `test_with_adversarial_identity_state` for exactly this.

## Pre-mortem

**It shipped and failed. How?**

1. **The seam landed and the next rebase was just as expensive**, because 74
   upstream files outside its scope carry 368 hunks. *Early warning:* the census
   in Phase 0.5 shows seam-covered files are a minority of the surface.
   *Prevention:* scope the seam from the ledger, not from the sidebar.
2. **A silent regression in the grouped sidebar survived to the user**, because
   the named guard was the single-server byte-identical test — which exercises
   the path where every drover row is *absent*. *Prevention:* R2's guards are
   now the multi-server and hit-area tests.
3. **History was rewritten and force-pushed, then the seam proved insufficient**,
   leaving no bisectable history to diagnose it with. *Prevention:* sequencing
   inverted — measure the real rebase before re-cutting anything.

## Implementation steps

### Phase 0 — fix the live wire bug, and measure

1. `drover_revision: Option<u32>` on `Hello`/`Welcome`; handshake-rejection test
   proving a drover build refuses a stock herdr build of the same
   `PROTOCOL_VERSION`. Ships independently.
2. Record the true baseline with pinned commands (below) and commit them as a
   script so they are reproducible, not retyped.
3. Trace, don't reason: instrument one `compute_view` and **count** entry-list
   rebuilds per frame.
4. ~~Add `dhat-rs`~~ — not needed: the 16-byte bound proves the absence of
   owned labels without a dependency.

### Phase 0.5 — the ledger, first

5. `DIVERGENCE.md`: every one of the 83 modified upstream files, its hunk count,
   its additive/in-place split, and for shadow files the upstream symbol and
   fork-point commit (corner case 18).
6. `scripts/test_divergence_ledger.py`, registered in **both** `justfile:6` (the unittest line;
   `:5` is nextest) and `justfile:32`.
7. **Scope the seam from this census.** Explicitly rule `restore.rs`,
   `headless.rs`, `tokens.rs` in or out, with reasons.

### Phase 1 — trial rebase, measure, decide

8. Rebase the **current, unmodified** series onto upstream. Record the true stop
   count and how many were expensive.
9. `git rerere train` over it so the resolutions exist.
10. **Gate:** if most stops were cheap and mechanical, prefer options B+F and
    scope A narrowly to the in-place hunks that auto-merge wrongly.

### Phases 2–4 — seam, then curate

Unchanged in mechanism; scope and targets set by Phases 0.5 and 1. Curation
(`reset --soft`) happens **last**, after the seam has been proven against a real
rebase.

## Acceptance criteria

Every metric names its command. Hunk counts are **banned** as criteria — they
are `-U`-dependent and revision 1's all passed on unmodified `HEAD`.

**Correctness (Phase 0, independent of the rest).**

- [ ] A drover build and a stock herdr build at the same `PROTOCOL_VERSION`
      **refuse** each other's handshake — asserted by a test, not by inspection.
- [ ] `ServerMessage::Drover` and `RenderEncoding` round-trip tests exist.

**Scope.**

- [ ] `DIVERGENCE.md` lists all 83 files from
      `git diff --name-only $BASE..HEAD -- 'src/*'` filtered by
      `git cat-file -e $BASE:$f`; the maintenance test fails if the sets differ.
- [ ] Every shadow file names its upstream symbol and fork-point commit.

**Rebase cost — the only honest measure.**

- [ ] Both arms replayed onto the **same** advanced upstream commit — the
      unmodified series and the seamed series — or the delta cannot be
      attributed to the seam. Pin that commit in `UPSTREAM_BASE`.
- [ ] After: **zero manual conflict resolutions** — every stop auto-resolved,
      confirmed by `git rerere remaining` being empty at each stop — `status` lists
      every tracked path including auto-resolved ones, so it is *not* empty on
      success. *(Not "0 stops";
      rerere resolves content, it does not prevent halts.)*
- [ ] The pinned comparison commit is **advanced past** the original rebase
      target, or a replay onto an unchanged upstream makes the result vacuous.

**Performance.**

- [x] Row size recorded: **56 bytes** today
      (`a_workspace_list_row_is_this_big`). Target after the seam: **≤ 16**,
      which also proves no `String` per row since `String` is 24.
- [x] Entry-list rebuilds per frame recorded: **7**
      (`a_frame_rebuilds_the_entry_list_this_many_times`). Must not increase.

**No regression.**

- [ ] `just check` green — which is `just ci` + `just windows-lint` + the nine
      maintenance modules (`justfile:31`).
- [ ] No test that passed before fails after. *(Not an absolute count — Phase 0
      adds tests.)*
- [ ] `assert_invariants_for_test` with `test_with_adversarial_identity_state`
      after each of Phases 2, 3, 4 — mandatory for the `group_key` identity
      refactor per `CLAUDE.md`.
- [ ] Multi-server guards named explicitly:
      `a_grouped_sidebar_keeps_every_part_of_the_ungrouped_one`,
      `every_published_row_area_resolves_to_the_row_it_claims`.
- [ ] Characterization test for the folded-group + collapsed-worktree
      interaction, written **before** any code moves.

## Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | In-place hunks cannot move behind a hook — roughly half of `sidebar.rs`'s | Ledger them as permanent divergence. Consider expressing colour as `fg` on upstream's connector glyphs (the fork already does this at `sidebar.rs:1362`) so the feature becomes *additive* to upstream's tree connectors instead of competing for the same columns — this would remove the one collision that actually stopped the trial rebase |
| R2 | Silent regression in the grouped sidebar | Guards are the **multi-server** tests named above, not the single-server byte-identical one, which exercises the path where drover rows are absent |
| R3 | `GroupId` invalidation across a projection | Generation-stamped ids; identity stays `String`; test that a fold survives detaching a *different* server |
| R4 | The seam looks tight but the real rebase disproves it | Phase 1 measures before any history is rewritten |
| R5 | `Mode` losing `Copy` | `const _: () = { fn assert_copy<T: Copy>() {} assert_copy::<Mode>(); };` |
| R6 | `rr-cache` is empty and lives in `.git` | `git rerere train` in Phase 1; commit the cache |
| R7 | No rollback for a mid-phase failure | `pre-rebase-backup` currently points at the same commit as `master` — make it an independent archive tag before Phase 2, and push it |

## Verification

1. `just check` — the repo's own gate (`justfile:31`), replacing revision 1's
   hand-rolled cargo invocations. Revision 1's step 3
   (`python3 -m unittest scripts.test_*`) **does not execute** — `unittest` takes
   module paths, not globs.
2. Adversarial-identity invariants after Phases 2–4.
3. Trial-rebase measurement by the Phase 0 script, against advanced upstream.
4. Live two-server probe: fold, pinned header, `[+]` on the unfocused server,
   detach, close-with-confirm, connect-by-prompt — with recorded expected output,
   not an unscripted walkthrough.
5. **Mutation checks** *(revision 1's best idea, kept)*: break the group-table
   rebuild and confirm the multi-server test fails; make the hook always emit and
   confirm the single-server test fails; downgrade `drover_revision` and confirm
   the handshake test fails.

## Costs you should weigh

- Curation reduces 117 commits to ~60: the contribution *squares* survive if
  `GIT_AUTHOR_DATE` is set per commit (5 distinct days), the running total does
  not. Class B is only 19 commits, so the "cut Class B finely" escape hatch is
  smaller than revision 1 claimed.
- Phase 0's wire fix is worth doing **whatever you decide about the seam**.

## Out of scope

- Renaming the crate/binary from `herdr` to `drover`.
- The detection bug where an agent emitting its OSC title once at startup has it
  discarded by the poll that notices the agent started.
