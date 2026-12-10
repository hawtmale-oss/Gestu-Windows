# Gestu vs Orca — honest feature comparison

Baseline: Orca (github.com/stablyai/orca) README/feature surface vs the
Gestu Windows 2.9.x build in this repo. Short status per row:
**parity** (same capability), **partial** (exists, narrower), **ahead**
(Gestu goes deeper), **gap** (missing), **deliberate** (a decided
non-goal, not an oversight).

| Orca feature | Gestu today | Status |
|---|---|---|
| Bots: ask in Slack/GitHub/Linear → tested PR | Relay bot ingress: Slack slash commands, GitHub webhooks, and generic signed posts queue into PM jobs and reply with the result (`docs/MOBILE-PAIRING.md` "Bot ingress"). No Linear app, no bot-memory (SOUL.md-style) builder UI, no triggers on PR-open/check-fail beyond what a webhook can send. | Partial |
| Chat or Terminal: run any CLI agent (Claude Code/Codex…), move context between Chat UI and raw CLI | "Local CLI agent" provider runs any CLI binary as a chat model (command template in Settings → Services; `{prompt}` substitution or transcript on stdin; stdout streamed as the reply). The Harness terminal remains separate — no flip-a-conversation-between-views. | Partial |
| Orchestrate: one coordinator agent splits work into parallel worker agents in their own workspaces | One dispatch per job in its own git worktree; parallelism is manual (start several jobs). Nested dispatch is depth-guarded OFF by design (a worker cannot spawn workers). | Gap (deliberate safety divergence) |
| Run anywhere: remote server pairing, SSH hosts, per-worktree cloud VMs | Windows desktop + phone companion over the E2E relay. No SSH hosts or cloud workspaces; the desktop never listens on the public internet. | Gap |
| Mobile app: pinged when an agent needs you; reply from phone | Full Project Manager on the phone: jobs, roadblock overrides (Write/Keep/Edit/Discard), gates with group approve, Turbo toggle, conversation picker + rename, finalized decisions in Activity, audit trail on the desktop. Wake heads-up via in-app long-poll. | Ahead |
| Review AI output: diffs, notes on lines, feedback back to the agent | Diff review with inline line annotations; "Ask for changes" spawns a follow-up job carrying your notes. | Parity |
| Git integration: draft commits/PRs from the diff; send failing checks and PR comments back to the agent | Keep = commit on the job branch + fast-forward (or clean no-ff) merge into your folder; Push/PR tools exist inside gated dispatch. No checks/PR-comments feedback loop UI. | Partial |
| Parallel worktrees | Every job gets an isolated worktree + branch; cleanup on discard/clear. | Parity |
| Design Mode browser picker → paste HTML/styles/selector into agent chat | Built-in WebView2 browser pane (right, resizable) with Design Mode element picker that fills the chat prompt. | Parity |
| GitHub & Linear native: tasks in one place, workspace per task | Local projects/jobs only. GitHub arrives via webhook (bot ingress) and the updater; no issues/tasks panel. | Gap |
| Orca CLI: create worktrees, start workers, drive browser/apps, schedule from PSI | `gestu-cli` operates a running desktop: projects, dispatch jobs (with presets), approvals, scheduled tasks, route switching, browser navigation, bot hook URL (see `docs/AGENT-CLI.md`). No CLI desktop-app driving beyond the bridge's tool/UI actions. | Partial |
| Plugins marketplace (themes, editors, languages, panels) | None. | Gap (deliberate v1 scope) |
| Split anything: agents/terminals/browsers/diffs side by side | Harness split preview, browser right pane, side chat. No general pane manager. | Partial |
| Mobile emulator beside the agent (tap/type the emulator itself) | Physical-phone companion app instead; emulator explicitly not used in development or product flow. | Gap (deliberate) |
| Computer use: drive desktop apps and external browsers | Harness desktop-control toolset (screen/window/keyboard/mouse actions) available to agents under the same consent gates. | Parity (scope differs) |
| Usage/accounts: subscription quota + reset tracking | Ledger with token throughput and costs; Gestu Pro plan card shows managed-route quota (used/limit from relay response headers). Third-party subscription plan limits (e.g. Claude/Codex plan quotas) are not tracked. | Partial |
| Rich previews + drag files onto agents | Harness file previews (code/image/text); drag-and-drop onto the composer (files attach, folders become @mentions) plus clipboard file paths. | Parity |
| Jump anywhere (quick-open) | Ctrl+K command palette + full Settings search (pairing is findable). | Parity |
| Voice | Hands-free voice loop (F9: listen → answer aloud → re-listen) plus mic dictation. | Ahead |
| Automations: scheduled prompts | Scheduled tasks (cron-style + heartbeat active-hours sliders) and loopback webhook triggers with a ledger trail. | Parity |
| Signed builds / trust | Digest-verified in-app updates over HTTPS (downloads refuse unverified bytes) and E2E relay; the MSI itself is unsigned (SmartScreen shows a warning on first install). | Partial |

## Ease of use (the newcomer wedge)

- First-run wizard defaults to Read Only; every consent prompt names
  the folder and the exact change in plain language before it runs.
- Approvals say what will happen ("Keep changes in <folder>?
  Gestu will save them to your project") with details folded in —
  the phone shows the same summaries and supports editing a plan
  before approving it.
- Group actions where repetition hurts: Approve all / Deny all on
  the phone strip, Clear finished on the desktop (gate-confirmed,
  worktrees and branches cleaned up).
- Two full manuals ship in-repo (`docs/USER-MANUAL.md`,
  `docs/USER-MANUAL.fr.md`): install → first job → review → phone
  Project Manager → troubleshooting, written for a first-time user.

## Known deliberate divergences

- No plugin marketplace, no emulator-in-app, no cloud workspaces in
  v1 — depth over breadth on the project-manager core.
- Nested dispatch is refused (`depth` guard): a worker job cannot
  silently spawn worker jobs. Parallelism stays an explicit,
  user-visible choice.
- The desktop exposes no public listener: third parties reach it
  only through the relay queue (bot ingress above), and the phone
  path is end-to-end sealed. Bot-ingress text is the one deliberate
  exception (Slack/GitHub already hold that text).
