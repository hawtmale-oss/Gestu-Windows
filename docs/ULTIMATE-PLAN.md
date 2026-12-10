# Gestu Desktop — Ultimate Program Plan

Approved 2026-12-09. Objective: tower over Orca (stablyai/orca) by being the
easiest, safest, Windows-native project-manager agent IDE. Main selling point:
**ease of use for newcomers** — tools that just work, obvious navigation,
layman help tips. No mess, no extra text in UI.

## Evidence basis

Audits (2026-12-09): Gestu feature map, Orca competitive map, quality/security
audit, browser-pane scout, PM-model scout; 3-architect design panel +
adversarial review. Baseline: `cargo check` clean, 190/190 tests pass.

Key verified blockers: `AppController` single-stream guard forbids concurrent
turns (`state.rs` is_streaming/cancel slots); all 5 consent gates are
single-slot (`gestu-tools/src/gates.rs`); three-roots workspace inconsistency
(prompt vs shell cwd vs fs roots); `apply_patch` engine has no production
caller; approval banners render only in Chat route; no CI, committed absolute
`target-dir`, unsigned MSI, panic-cascade `lock().expect()`, fail-open gate
seams (`gates: Option` helpers, MCP confirm default false, root race).

## Target experience

Four destinations: **Chat** (home, unchanged) · **Projects** (ex-Harness:
Needs-you strip, tabs Agent / Review changes / Terminal / Files / Browser,
Details inspector) · **Ledger** (Activity+Stats) · **Settings**.
Today → drawer; Studio → Chat panel. Routes deleted only after replacements
ship. Palette (Ctrl+K) and split panes are power paths underneath, never
primary navigation.

Safety presets (plain words only): **Safe** — look and suggest only.
**Standard** (default) — edits only in the picked folder, asks before
commands/internet/extra spend. **Full access** — can do anything.
Scope/budget/depth machinery lives under Advanced. Helpers depth ≤1 in v1.

First-run (core slice): pick folder → plain-language goal → watch status →
Review ("Kept / Undo / Ask for changes"); worktree taught at point of need.
One-at-a-time dismissible tips (persisted), `?` Help with layman glossary +
recipes, teaching empty states, progressive disclosure.

Browser: full-pane tab in Projects (slice S4) via generalized
`inline_widget.rs` owned-WebView2 host (`browser_pane.rs`), shared
WebView2 profile (per-project profiles deferred — S23 audit
correction), Design Mode picker after.

## Slices (each leaves tree green; falsifiers gate progression)

- **S0 Foundations** — single WorkspaceRoot (ToolContext/resolver/harness/
  PowerShell/skills); queued Approve Center in gates.rs (fail-closed);
  `apply_patch` registered as gated tool; preset + tip-dismissal storage;
  CI workflow; `.cargo/config.toml` target-dir removal; file tracing in
  release. **F1:** two concurrent approvals independently answerable, flood
  loses none, timeout denies.
- **S1 PM core** — storage v5 (`projects/worktrees/dispatches/annotations`
  + conversation links, `db.rs` ALTER idiom, migration tests); per-conversation
  turn runtime extraction; registry shallow-clone `with_context`.
  **F2:** concurrent turns, no cross-talk, cancel isolation. **F3:** two
  registries, different roots/scopes.
- **S2 Safe dispatch v0 + worktrees** — `git.rs` shell-out module (serialized
  ops), scope = root-prefix + allowlists + effect ceiling, engine
  per-iteration budget, kill switch. **F4 red team** (path escape, shell
  attempt, non-allowlisted MCP, budget kill, scope widening) must pass.
- **S3 Guided Projects + Help** — Projects UI, presets UI, tips, `?` Help,
  first-run flow. **Newcomer falsifier:** 5 first-timers, no docs, each
  completes a first dispatch and explains folder safety + undo.
- **S4 Browser + Design Mode picker.**
- **S5 Diff review + annotate → agent loop; editable preview.**
- **S6 Palette + Ledger merge; Today drawer / Studio panel moves.**
- **S7 Scheduler → scoped dispatches (self-hosted bots).**
- **S8 Mobile pairing (approve/kill only) + agent CLI.**

Quality debts ride along per affected slice: lock-poison recovery in touched
modules, fail-closed gate seams closed in S0, query-scoped data paths,
migration/pro/adapter tests backfilled, signed MSI before release claims.

Explicit refusals: plugin marketplace, cloud bot relay, auto-merge,
bundled Chromium, global skip-permissions, raw jargon in default UI.

## TDD + verification

Rebuild/relaunch: always via `scripts/rebuild.ps1` (stop → build →
launch). A running `gestu.exe` locks its image on Windows, so building
before stopping fails with "Access is denied" and relaunches silently
run the stale binary. The script is the only sanctioned sequence.

TDD Route: off → skipped (project mode off; no strict RED mandate).
Every slice: `cargo test --workspace` green + slice falsifier tests +
`cargo check`. UI slices also screenshot-verified. No completion claim
without fresh evidence (verification-before-completion).

## Status addendum (2026-12-10)

Landed beyond the original S0–S8 sketch: storage v6 + push/PR loop,
scheduled UI, side-chat, steering chips, @-mentions, drag-and-drop,
follow-mode, split view + draggable divider, editable Harness
preview, in-app updater download with SHA-256 verification,
secret-gated MSI signing in CI, targeted conversation-cache refresh,
and the E2E phone relay (Worker `relay.ts` deployed to api.gestu.ca;
desktop `relay_client.rs`; Android pairing client in the Gestu repo).
Verified live: production relay smoke (7 endpoints), desktop↔relay
probe E2E (`examples/relay_probe.rs` RESULT PASS), release MSI
install→launch→uninstall cycle.

Remaining (user-gated): hands-on visual review pass, real-phone
pairing test, code-signing certificate, version bump + tag, and
creating/pushing the `hawtmale-oss/Gestu-Windows` releases repo that the
updater polls.

## Audit closeout (S23 audits, remediated S23–S37)

Two adversarial read-only audits (feature-completeness vs this plan;
quality/security) produced 1 Blocker + 9 Majors + minors, all fixed
and re-verified: relay low-order X25519 rejection; Key-merge into the
original folder with plain skip reasons; Projects Stop-job; Chat
approval-depth suffixes; desktop-side relay revoke; save-path leaf
symlink + post-gate recheck; dangling-intermediate junction closure
in apply_patch; scheduled-task editing; webhook ledger records;
updater https+digest-or-refuse policy; depth≤1 enforcement;
submit_plan tool wiring the previously producer-less plan gate;
poison-lock recovery swept workspace-wide (0 non-test expects);
corrupt-JSON backup-once readers; token-file ACL tightening; mobile
listener auto-close + 90-day token expiry; swallowed-DB-error
surfacing with a user-visible Chat banner; debug-server RST drain.

Final evidence at this commit: 434 workspace tests green; live
production-relay probe PASS; real Android app pair/refresh/unpair/
re-pair + Approve-tap resolving a desktop plan gate (57.5s, approved);
first-run walkthrough 12/12 on a fresh profile; release MSI rebuilt
and COM-verified with both executables. Post-release systems test on
the physical phone (CPH2749, Android 17, foss release 2.9.0): relay
pairing from scratch, Settings-search pairing entry, single centered
spinner in all pairing states, plan Edit with prefilled steps amended
on-device resolving `approved_edited` on desktop; desktop banner /
Approve Center plan editing verified locally (6.9s loop); relay inbox
poll tightened 20s→5s. Still user-gated: visual click-through verdict
and phone push credentials (FCM/APNs).

Post-release Android Settings polish (foss release 2.9.0, physical
phone CPH2749): the shared Settings button and chip renderers were
flattened (solid fill, thin uniform border, chip radius, 40dp,
no gradient/sheen/shadow) to match the surrounding cards, right-aligned
Settings icons enlarged 16-20dp to 24dp with glyphs unchanged, and the
Voice test-phrase section fixed (it emitted siblings into an anchor
Box, stacking the Test voice button over the text field; it is now one
Column with the button below the field). Pairing Refresh/Unpair pinned
to the screen bottom, and push settled on the in-app relay wake poller
(UnifiedPush distributor removed; Worker wake long-poll deployed).
Verified on-device by screenshot in General, Voice and Integrations;
pairing bottom-bar visual check and live wake delivery re-check stay
pending while the phone is in daily use.

Post-2.9.0 final-state addendum (v2.9.1, physical-phone verified
where noted): the phone Project Manager moved into the Activity tab
(jobs with roadblock results and Write/Keep/Edit/Discard overrides,
Turbo toggle synced with the desktop compose-bar chip and Settings,
finalized decisions in Activity with a persisted Clear, conversation
picker dropdown with long-press rename, timestamps, `[Phone]` audit
notes on the desktop, and group Approve/Deny with needs-you
auto-poll). Desktop gained clear-finished-jobs (gate-confirmed,
worktree/branch cleanup, in-flight guard), per-card Discard,
date+time job stamps with newest-first ordering, right-click
Reveal-in-Explorer, the compose-bar restructure (attachment left,
mic/voice floating pills), and the browser right-pane collapse +
drag fixes (root-caused to raw `ShowWindow` vs tao visibility, plus
stale-report detection). Keep merging was hardened (proceed-to-merge
on already-committed branches, no-ff fallback when the base moved,
live-proven via merge commit `6181ac6`), startup recovery marks
orphaned Running jobs Failed and resumes Queued ones, and Esc now
closes a job review (tracked focus handle). Third-party connectivity
to the harness shipped via the relay: Slack/GitHub/generic bot
ingress with optional preset passthrough, `issue_comment` and
`check_run` jobs, and finished-job replies (Slack `response_url`;
GitHub comments when `BOT_GITHUB_TOKEN` is set) — live-proven for
generic, Slack-form, PR, comment, and check_run shapes. A Local CLI
agent provider (any command-line agent such as Claude Code/Codex
via a command template) and CLI parity (`browser navigate`,
`bot hook-url`) round out the Orca comparison in
`docs/ORCA-COMPARISON.md`. Release 2.9.1 MSI is rebuilt and
digest-verified from `3afe17b`. Remaining open items are all
phone-present verifications (final APK install/visuals, traceroute
tests 6–9) and credential-gated live tests (real Slack/GitHub
tokens), deliberately deferred big-ticket gaps (coordinator
orchestration, SSH/cloud workspaces, Linear/tasks panel, general
split panes, signed builds) documented in the comparison.
