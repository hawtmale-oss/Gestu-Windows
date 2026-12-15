# Android 3.0 and Windows 3.0.2

**Windows 3.0.2 update** — The Windows side of [selective sync](PERSONAL-SYNC.md) now accepts versioned requests from a compatible phone over the existing relay. Selected saved facts and chats support incremental reads, matching edits and conflict review. Android 3.0 remains unchanged, so two-device sync is pending. The original comparison below describes the 3.0.1 baseline.

Reviewed December 12, 2026. The Android baseline is the published FOSS 3.0.0 changelog, build 67, checked against the matching local version catalog and Kotlin sources. Windows is the local x64 release candidate. This is a source and workflow comparison. No Android files, accounts or live pairings were changed.

**Verdict** — The two apps share the main planning and chat workflows. Full parity remains open. Windows intentionally differs on hosted usage and hands-free voice. The largest missing companion feature is continuity of personal chats and memories across devices.

| Area | Android 3.0 | Windows 3.0.1 | Assessment |
| --- | --- | --- | --- |
| Home and planning | Plan my day, Remember, Reminder, resume a chat, Last 7 days, suggested check-in | Corresponding flows in [Home](../crates/gestu-app/src/ui/today.rs), [chat](../crates/gestu-app/src/ui/chat.rs) and [follow-ups](../crates/gestu-app/src/ui/follow_up.rs) | Core flows present. Check the two devices against matching dates, overlapping runs and larger text. |
| First run and usage | New installs start on Free Cloud. The Android plan has managed allowances. | Local AI recommended. Personal provider keys supported. Optional trial of five completed cloud replies, with no monthly reset. | Intentional Windows policy. Keep local use and personal keys outside the trial. |
| Pro | Free, US$7.99 monthly and US$29.99 one-time Pro Unlock | Same [displayed prices](../crates/gestu-app/src/pro_checkout.rs). Purchase and activation use the desktop path. | Matching prices alone do not verify purchase restoration or feature entitlements. |
| Memory | Device-local saved facts, daily log and consent workflow | Individual edit and confirmed deletion of saved memories and daily entries in [Memory settings](../crates/gestu-app/src/ui/settings/memory_panel.rs). Independent of Pro. | Local management verified on Windows. Deleting an entry affects that PC only. |
| Voice | The microphone gesture starts one listen. The Sherpa catalog declares 18 model entries, with Jenny first. | [Regular F9 chat](../crates/gestu-app/src/voice.rs) alternates listening and speaking. Jenny plus installed Windows voices. [Optional Hey Gestu](../crates/gestu-voice/src/worker/session.rs) adds local wake, sleep, interruption and shutdown commands. | Different interaction. Wider Android voice catalog and physical microphone testing remain open. |
| Calendar and scheduling | Calendar handoff, proposed check-ins and Android background scheduling | Calendar opens Upcoming. [Heartbeat](../crates/gestu-win/src/scheduler.rs) checks active hours. Gestu must stay running to deliver Windows reminders. | Native calendar handoff and sleep, restart and missed-reminder tests remain open. |
| Device integration | Android assistant entry points, Quick Settings and phone-specific services | Desktop shortcuts, system tray, local model manager, project tools, Ledger and Harness | Define equivalent user outcomes per platform. Android OS controls have no direct Windows equivalent. |

## What the pair code already supports

Windows **Settings → Developer & Diagnostics → Pair phone** creates the code. The Android pairing screen accepts it. Select the same transport on both devices. Keep the code in the two apps.

- [LAN pairing](../crates/gestu-app/src/mobile_server.rs) supports the pending work list and approvals.
- [Relay pairing](../crates/gestu-app/src/relay_client.rs) also handles Project Manager snapshots, task actions, selected desktop conversation history and sending a message to that desktop conversation. [Job updates](../crates/gestu-app/src/relay_client/job_sync.rs) use a baseline and incremental changes.
- The phone can work with a desktop thread remotely. Each device still has its own conversation database. A remote history view does not reconcile both histories, offline edits or deletions.
- [Project memory](../crates/gestu-app/src/project_memory.rs) supports review of published project facts. The local project cache and personal memory have separate lifecycles. There is no automatic two-way merge of native saved memories or daily logs.

Android code checked in the build 67 source under `composeApp/src/commonMain/kotlin/com/gestu/app` includes `pairing/PairingClient.kt`, `pairing/PairingViewModel.kt`, `pairing/RelayClient.kt`, `ui/chat/ChatScreen.kt` and `tts/SherpaVoiceCatalog.kt`. The comparison covers the code paths. No live relay exchange or end-to-end phone test was performed.

## Recommended order

1. While Android is locked, test the current pair, reconnect, approval and selected desktop chat flows with an isolated account. Label remote conversations clearly. Show which computer holds each record and when it was last refreshed.
2. Test local voice pickup on a headset and open speakers. Check the first word after activation and after a reply, missed wake words, accidental activations, interruption while speech is audible and complete microphone shutdown.
3. Verify a real Pro activation and restoration on Windows, native calendar handoff, reminders across sleep and restart, and the most requested additional Sherpa voices.
4. When both clients can change, add optional per-project sync. Start with user-selected facts and summaries. Exchange only changed records with stable IDs, revisions and deletion markers. Record conflicts for review. Fetch full conversations only on demand. Test a disconnected phone, concurrent edits, interrupted transfers and paired-device removal.
