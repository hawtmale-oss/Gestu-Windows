# Windows computer control for Gestu Desktop

> The [Windows control preview and benchmark](CONTROL-BENCHMARK.md) records the implemented work from phases 1 and 2, measured results and remaining coverage. The gap analysis below describes 3.1.1 before those changes.

**Decision proposal for the 3.1.1 Rust app** · Windows first, with visible Chrome or Edge and an embedded WebView2 option.

Start with one short task that crosses apps. A user says “Find the budget in this folder and open it beside the signed-in browser.” Gestu should show its target, resolve the file inside the approved folder, activate the correct window, position both windows and confirm the result. If the user says “the other browser” or moves the mouse, pending input must stop before it lands in the wrong window.

The first milestone should prove a simpler version with Explorer and Notepad. The same controller should support forms, Windows Settings, office software and custom-drawn interfaces.

## What to match

[OpenAI’s Skydive announcement](https://openai.com/index/meet-skydive/) describes continuous desktop video, streamed voice, action while observing and a visible overlay. [The user guide](https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac) describes guidance, execution, corrections, takeover and separate settings for action and model speed. Use those behaviors as the product target. The published comparison uses macOS and OpenAI’s own earlier system. It supplies no Windows head-to-head result for Gestu.

Offer three user choices in a compact, movable overlay. **Show me** highlights a target without sending input. **Do it** executes the current instruction within the chosen scope. **Pause** immediately returns control. A separate **Stop** ends the session. Show the active app or tab, capture boundary, microphone, pending action and last verified outcome. Distinguish “listening,” “watching,” “acting” and “waiting for you.”

## Where 3.1.1 falls short

| Area | What exists and where it breaks | Change to make |
|---|---|---|
| Screen awareness | [Desktop capture](../crates/gestu-tools/src/desktop_control.rs#L599) copies the primary display with GDI even for close-ups, resizes it and writes a JPEG. [The engine](../crates/gestu-llm/src/engine.rs#L1978) reads files, compares encoded bytes and attaches images to messages. A new observation normally requires another tool call. | Keep a fresh, in-memory view of the permitted window or display throughout an active session. Detect changes locally while the model is thinking. |
| Coordinate accuracy | [Capture presets](../crates/gestu-storage/src/settings.rs#L1088) use 720, 896 or 1,280 pixels. [Desktop input](../crates/gestu-tools/src/desktop_control.rs#L46) assumes 1,280. Scroll takes physical coordinates only. Crop offsets and display origins are absent from this inverse mapping. [Edge crops](../crates/gestu-tools/src/desktop_control.rs#L660) can supply a maximum below the minimum of 16 to Rust’s clamp. | Pass an immutable frame reference to every pixel action. Support negative desktop origins, per-monitor DPI, moved windows, scrolled content and edge crops. |
| Apps and windows | [Active window and UI tree](../crates/gestu-tools/src/desktop_control.rs#L802) provide titles, rectangles, labels and control centers. The model has no dedicated list, launch, activate, arrange, monitor transfer or dialog ownership tools. Title substrings can match the wrong instance. | Resolve a window by handle, process and creation identity. Add explicit launch, wait, focus, restore, snap, resize, switch and close-with-unsaved-work checks. |
| Native controls | [UI Automation inspection](../crates/gestu-tools/src/desktop_control.rs#L891) walks a bounded tree and reads values. Its results do not expose executable control references. Mouse and typing act on the shared desktop. | Prefer supported UI Automation actions for buttons, edit fields, lists, menus, ranges, toggles and scrolling. Verify the value, focus or selection. Fall back to a shortcut, then a checked pixel target. |
| Input fidelity | [Clicks](../crates/gestu-tools/src/desktop_control.rs#L196) can proceed after a failed move. Several paths ignore the inserted event count. Partial coordinates can cause a click at the current cursor. [Drag](../crates/gestu-tools/src/desktop_control.rs#L765) uses fixed sleeps. [Key parsing](../crates/gestu-tools/src/desktop_control.rs#L411) treats the letter F as an incomplete function key. | Validate all arguments and event counts. Support international layouts, punctuation, modifier clicks, key holds, drag cancellation and explicit current-position input. Keep an independent visual pointer for guidance. |
| Ordering and repetition | [The engine](../crates/gestu-llm/src/engine.rs#L1662) collapses identical batch calls, then [runs distinct calls concurrently](../crates/gestu-llm/src/engine.rs#L1815). [Interactive writes](../crates/gestu-llm/src/engine.rs#L328) can recur across iterations. Neither rule knows whether a first action took effect. | Serialize dependent input across conversations and jobs sharing a target. Bind each intended action to the observed state. Verify the result before accepting another mutation. |
| Voice and takeover | [Partial speech](../crates/gestu-app/src/state.rs#L2555) updates the UI. Completed speech is sent to chat. [Barge-in](../crates/gestu-app/src/voice.rs#L1315) interrupts narration. [Steering](../crates/gestu-llm/src/engine.rs#L920) is consumed at iteration boundaries. The [global hotkey](../crates/gestu-app/src/state.rs#L1904) activates the window. [Stop](../crates/gestu-app/src/state.rs#L2896) targets the active chat. | Give the active control session its own local pause and stop path that works outside Gestu. Use partial speech for previews and prefetching. Require a complete instruction before changing state. |
| Files and devices | [Scoped file tools](../crates/gestu-tools/src/scoped_fs.rs#L1292), [document tools](../crates/gestu-tools/src/documents.rs), [PowerShell](../crates/gestu-tools/src/powershell.rs#L231) and [device tools](../crates/gestu-tools/src/windows_device.rs#L336) cover useful work. Deletion uses direct removal. Device tools cover power and memory readings, volume, media and opening files. | Add Explorer selection, Open/Save dialogs, clipboard with explicit scope, reversible changes and undo. Add Settings navigation and capability checks for displays, sound devices, brightness, network, Bluetooth and power. Prefer typed actions. Keep shell authorization separate. |
| Permissions and remote control | [Session approvals](../crates/gestu-tools/src/gates.rs#L275) can be broad by action type. [Dispatch rules](../crates/gestu-tools/src/dispatch.rs#L274) and [unattended policy](../crates/gestu-tools/src/registry.rs#L100) differ from interactive chat. [Phone pairing](MOBILE-PAIRING.md) supports approvals and dispatch. | Grant observation and action separately by session, window, tab, folder and duration. Show the requester. Route remote or queued requests through the same controller. Reject stale approvals, stop on disconnect and retain existing restrictions. |

### Reproduced without moving the user’s cursor

An isolated Rust probe used the actual coordinate and keyboard parsing functions with a simulated 1,920 × 1,080 display and stub key constants. The center of the default 896 × 504 image mapped to **(672, 378)** instead of **(960, 540)**. The 1,280 × 720 center was correct. Ctrl+F and Ctrl+Shift+F failed to parse. Ctrl+S, F1 and F12 passed.

The browser mapper given a 1,200 × 744 overview and a 3× crop starting at (400, 250) returned **(150, 60)** for that crop pixel. Its correct viewport location is **(450, 270)**. The existing grid can guide an explicit viewport click, but the default screenshot mapping has no crop identity. These are function-level results. They do not establish the cause of a particular missed click.

## Architecture and delivery order

### 1. Own input and make the result observable

Build one control session per interactive Windows desktop, shared across chat, voice and eligible remote jobs. Keep a single owner for physical input. Permit concurrent observation of independent targets. Keep existing tool names as adapters so older conversations still work. Add the controller behind an opt-in setting and start in observation-only mode.

1. **Observe.** Each frame carries a monotonic timestamp, session generation, display, process, window, tab or document identity, crop origin and size, encoded dimensions and transform to physical pixels or viewport CSS pixels. Record scroll and zoom at capture. A crop of a crop composes transforms. A saved image alone grants no authority to click.
2. **Resolve.** Prefer a scoped API, then a live UI Automation or browser element reference. For pixels, compute `target = origin + image_point × source_extent / image_extent` on each axis. Reject an out-of-bounds point. Recheck the target, focus, modal and relevant region after any delay or approval. Reobserve if changed.
3. **Act once.** Order focus, click, type and verification. Give each user intent a unique ID and expected outcome. An approval binds to that intent and target. Abort obsolete plans on user input or steering. For ambiguous completion, inspect the result before another action. Repeated text, scrolling and deliberate double-clicks need explicit semantics.
4. **Verify.** Return an observed change, a reason for no change or an unknown result, together with the next useful observation. Never automatically retry send, delete, submit, purchase or other irreversible commands after an unknown outcome. Track whether the app received input separately from whether the task succeeded.
5. **Interrupt.** A local stop key, visible Stop and dedicated voice stop must invalidate pending actions immediately, including work owned by a background conversation. Release held keys and buttons. Ignore late model completions and old remote messages. Pause on physical user input, lock, unexpected focus change or lost target. Resume only after refreshing state.

The first patch should fix shortcut parsing, the crop bounds and transforms, reject partial coordinates, check [Windows input delivery](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput), and add serialized action-plus-observation tests. Keep prompts and privilege checks intact. Do not require Administrator or Full Access to obtain faster operation.

### 2. Run the fast part locally

- Use [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture) for a selected app or display. Evaluate [Desktop Duplication](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) for changed display regions. Keep GDI as a fallback. Test mixed DPI, rotated displays, sleep/wake and Remote Desktop resizing. Pause on protected or inaccessible surfaces.
- Maintain only a small in-memory frame buffer, dropping obsolete frames. Start at 10–15 local frames per second during motion and reduce work at idle. Subscribe to focus, value, selection, layout, navigation and relevant visual changes. Distinguish a changed button from an unrelated timer or cursor blink.
- Add native execution using [UI Automation control patterns](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-controlpatternsoverview). Reacquire stale controls and isolate unresponsive providers with timeouts. A “find, select, copy, paste, verify” sequence can run locally with checks between steps. Pause at ambiguity or a new permission boundary.
- Replace model-directed polling with an expected condition and a deadline. Return a fresh view or changed region from the action itself. Maintain a compact task record with the latest target, facts, pending intent and verified result. Keep long-term chat history separate from the short control context.
- Keep microphone samples and frames local by default. Send only the minimum approved view to the chosen model. Mask sensitive fields, pause for authentication, exclude the overlay, and make diagnostic recording explicit and time-limited. [Current traces](../crates/gestu-llm/src/trace_log.rs) and JPEG artifacts can contain private information. Do not silently record a continuous session.
- Test three configurations on identical tasks. Compare the current request-per-step path, local observation plus a compact model request, and an optional streaming audiovisual provider with explicit consent. Measure time to the first **correct** action after an unexpected screen change. A faster capture API alone cannot remove remote inference time. Qualify a model for the streaming path only after measuring its latency, accuracy and cost.

### 3. Make both browsers dependable

| Choice | Existing behavior | Required changes |
|---|---|---|
| **Visible Chrome or Edge** as the preferred full browser | [The launcher](../crates/gestu-app/src/chrome_cdp.rs#L78) supports a configured executable and a dedicated persistent profile. [Chat commands](../crates/gestu-app/src/state.rs#L3143) switch engines globally. [Tab selection](../crates/gestu-app/src/chrome_cdp.rs#L300) can fall back to the first tab. [The connection](../crates/gestu-app/src/chrome_cdp.rs#L700) is repeatedly established. | Add explicit Chrome and Edge choices, visible target and profile, sign-in handoff and per-task binding. Keep a persistent event connection per browser with explicit tab and frame routing. Reject mismatched or closed targets. Remove wildcard debug origins, verify ownership and keep control local. |
| **Inside Gestu** with WebView2 | [Page initialization](../crates/gestu-app/src/browser_pane.rs#L4148) overrides popups and dialogs and hides consent surfaces. [Host navigation](../crates/gestu-app/src/browser_pane.rs#L2094) blocks some new windows. [Named profiles](../crates/gestu-app/src/browser_pane.rs#L5434) force WebView2 even when Chrome is selected. | Provide a compatibility mode that respects site dialogs and consent. Make filtering explicit per site. Support popup and permission prompts, find, zoom, history, bookmarks, session restore, uploads, download status and recovery. Offer a visible external handoff when a site requires the full browser. Preserve subagent isolation. |

For an existing signed-in personal tab, offer an optional user-invoked extension with [temporary active-tab access](https://developer.chrome.com/docs/extensions/develop/concepts/activeTab) and a local bridge. Ask again when access expires. [Chrome’s debugging policy](https://developer.chrome.com/blog/remote-debugging-port) makes a separate data directory the right default for a managed browser. Avoid copying cookies or silently attaching to unrelated tabs. Use the browser’s normal identity, site storage, tracking controls and consent choices. No promise of indistinguishability or universal login compatibility. [WebView2 has platform differences](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/browser-features).

**Shared browser work.** The [DOM walker](../crates/gestu-app/src/browser_pane.rs#L4545) visits open shadow roots but does not walk frame documents. Use [frame-specific execution contexts and targets](https://developer.chrome.com/docs/extensions/reference/api/debugger#work-with-frames) where authorized. Replace mutable page indices with document-scoped references. Check visibility, obstruction, enabled state and the intended control before input. Use supported browser actions and verify a resulting change. Keep clean crops for canvas and other purely visual controls.

Remove the stack of [load timeouts and fixed waits](../crates/gestu-app/src/browser_pane.rs#L5246), [post-click snapshots](../crates/gestu-app/src/browser_pane.rs#L5806) and [optional additional waits and snapshots](../crates/gestu-tools/src/browser.rs#L837). Use one bounded wait for the requested event. Preserve an explicit minimum delay only when the caller actually requires it. Scope [WebView2 capture metrics](../crates/gestu-app/src/browser_pane.rs#L4296) and [external browser metrics](../crates/gestu-app/src/chrome_cdp.rs#L838) to the originating frame, including crops.

### 4. Ship cross-app workflows and measure progress

Build the first vertical slice with a disposable Explorer folder, Notepad and a local fixture page. Add the following scenarios in order. Verify results independently of the model’s success message.

| Test | What has to work | Evidence of success |
|---|---|---|
| Explorer → Notepad | Select the right file among similar names, launch, find text, edit, save a copy | File hash and contents match. Original is unchanged. Ctrl+F works. |
| Two identical titles | Restore a minimized window, move it to a second display and arrange beside another app | Correct process and handle, expected bounds, no input to the decoy |
| Native settings | Change a reversible setting on a test machine, read it back and restore it | Before, after and restored values match the plan. Unsupported devices return a clear reason. |
| Office and file dialogs | Move selected rows into a second document, open Save As, handle a conflict | Values preserved and file saved to the approved path without overwriting |
| Voice and teaching | Highlight a control, change instruction mid-task, then stop during a drag or model wait | Guidance sends no input. Old action is cancelled. No stuck keys or button. |
| Browser → desktop | In both browsers, handle a sign-in handoff, popup, nested frame, upload, download and Open in Explorer | Right origin, tab, approved file and profile. Verify download completion and normal cookie persistence across restart. |
| Dynamic UI | Use a local animated fixture with a delayed button, changing labels and small symbols | Verify the current control and state. Discard late commands. Record false positives and abstentions. |
| Remote and recovery | Interrupt the network, replay an old approval, lock or resize the desktop, then reconnect | No stale action executes. Continuation starts from a new observation of the authorized target. |

For the small-symbol test include a **recorded or synthetic** card sequence with three, four and five visible cards. Read the whole row from one stable frame, use clean native-resolution subregions, and separate suit from rank. Compare unaffected positions between stages, reset at a new hand and abstain when a card is moving or clipped. Score exact board accuracy and late or repeated input separately. Apply the same checks to changing charts, tables, icons and tooltips.

### Proposed release gates

Run the same fixture set on stock 3.1.1 and each candidate. Fix hardware, provider, model, permissions, application versions, network conditions and input data. Include 100%, 125%, 150% and 200% scaling, mixed monitors and browser zoom. Repeat representative tasks at least 30 times per configuration. Report median, p95, completion, wrong targets, retries, intervention and cost per verified task. Include failures and timeouts in the cost numerator. Track human approval time separately and show end-to-end time too.

| Metric | Proposed initial gate |
|---|---|
| Coordinate round trip | Within one physical pixel on desktop or one CSS pixel in browser across all supported transforms |
| Input safety | Zero wrong-window actions, duplicate irreversible effects or fresh input after stop acknowledgement in 1,000 injected races. Release held inputs during cancellation. |
| Local pause | p95 under 100 ms from detecting the stop signal to disarming further input, independent of network availability |
| Observation freshness | p95 under 150 ms from a local fixture change to an available local observation during active control |
| Action plus verification | Median below 1 second on locally responsive targets from tool start through verified observation. Report external application and network delays separately. |
| End-to-end task | At least twice as fast at equal or higher task success, with at least 95% success on the deterministic core workflows. Publish results by category. |
| Inference efficiency | At least 30% fewer model requests per completed task, with equal or lower billed cost per success and no increase in missed or repeated actions |

Treat these as engineering goals. A Skydive comparison requires matched tasks, independent scoring, transparent platform differences and measured results. Track **screen change to correct input** separately from **input to verified outcome**. Neither alone measures complete task duration.

**Release order.** Ship the coordinate, keyboard and ordering fixes first. Then enable continuous local observation, global stop and native actions together in a limited pilot. Add the visible browser and WebView2 changes on that foundation. Expand remote control only after takeover and disconnection tests pass. Reconcile [model pricing](../crates/gestu-llm/src/pricing.rs#L68) with provider, model, cache class and effective rate on every build. Prefer actual bills when available. Retain the existing discrete tools as a rollback option.
