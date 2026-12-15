# Gestu Desktop 3.0 for Windows

The Windows release candidate offers local AI first, personal API keys and an optional one-time trial. Projects, the Ledger and Harness remain available in the native desktop app. The MSI is a local build for validation.

[First run](desktop-3.0/setup.png) · [Local models](desktop-3.0/local.png) · [API keys](desktop-3.0/providers.png) · [Trial ended](desktop-3.0/trial-ended.png)

[Home](desktop-3.0/desktop.png) · [Last 7 days](desktop-3.0/week.png) · [Voice chat](desktop-3.0/voice.png) · [Voice settings](desktop-3.0/audio-settings.png) · [Plans](desktop-3.0/pricing.png)

## Windows 3.0.3

Windows now slows [relay checks](MOBILE-PAIRING.md#windows-relay-checks-from-303) as phone activity drops. For a paired PC, the normal interval increases from two seconds to 15 seconds, five minutes and finally 30 minutes. A new local approval wakes the timer. Total Privacy pauses checks.

A phone cannot wake an idle PC through this relay. Its first request may time out, and a queued bot job may wait up to 30 minutes. Open **Settings → Developer & Diagnostics → Pair phone** and choose **Check now** to check from the PC. Enable **Keep relay responsive** for that pairing if you need quick responses while away.

The Windows app suite passed 254 tests. One optional C++ peer test was skipped. A simulated first day with no activity produced 98 rounds, or 196 routine requests across the inbox and bot queue. The old two-second timer allowed up to 86,400 requests per day. These counts assume instant network responses, no retries and no intervening activity. Actual network bytes and phone latency remain unmeasured.

All 31 files in the unsigned x64 MSI matched the build inputs. Windows Installer reported the same upgrade code as 3.0.2 and a new product code. WiX warned about the existing same-version upgrade policy and dialog references during decompilation. The MSI database contained 215 dialog controls with no missing references. The 3.0.3 checks ran without opening the desktop UI, installing the update or contacting a phone.

## Windows 3.0.2

[Selective phone sync](PERSONAL-SYNC.md) · [Conflict review with demo data](desktop-3.0/sync-review-302.png)

The Windows side of selective sync uses the existing encrypted relay. Sharing starts off for each phone. Choose individual chats and saved facts under **Settings → Developer & Diagnostics → Chat & memory sync**. The Android 3.0 client can pair but has no personal sync requests yet.

The Windows app suite passed 248 tests, including nine sync tests. The optional C++ peer test was skipped. An isolated profile with a simulated pairing verified selecting one chat and one memory, reopening the app, accepting a conflicting phone version and disabling sync. The test used the executable extracted from the unsigned x64 installer for conflict review. All 31 packaged files matched their staged inputs. The installer shares the upgrade code with 3.0.1. WiX reported the existing same-version upgrade and decompiler warnings. A read of the MSI database found zero missing dialog control references. Installing over a live profile and syncing with a physical phone remain untested.

## Windows 3.0.1

[Android 3.0 comparison and remaining checks](ANDROID-3.0-PARITY.md) · [Wake-word settings](desktop-3.0/voice-settings-301.png) · [Delete confirmation](desktop-3.0/memory-delete-301.png)

- In **Agent, Soul & Memory**, edit or remove an individual daily log or saved memory. A second click confirms deletion. A mismatch or failed write leaves the entry available for review.
- Jenny starts capturing before loading the recognizer. The input queue retains the opening packets. A short silent prefix supplies acoustic context when speech begins immediately. The UI waits for microphone readiness before announcing **Listening**.
- **Voice & Audio → Start with Hey Gestu** explicitly opens a local wake-word session using the Jenny speech pack. Standby and playback keep the mic active for commands. Say **Hey Gestu**, wait for **Listening** and speak. **Stop talking** interrupts playback. **Go to sleep** returns to standby. **Stop listening**, **F9** or **End** closes the mic.
- Standard **F9** chat and draft dictation remain separate. Choosing a cloud chat provider sends completed turns as text. Standby and playback transcripts stay in the speech worker.

## What to check on Windows

| Area | Expected behavior |
| --- | --- |
| First launch | Recommend local AI. Open the model manager, add a personal API provider or explicitly choose the cloud trial. Never silently activate a legacy Free selection. Preserve existing providers, local models and Total Privacy. |
| Cloud trial | Five completed replies per Windows user on this PC. No monthly reset. A failed setup preserves the draft and attachments. No trial fallback, no scheduled trial use and no paid key fallback from the trial. |
| Privacy | Total Privacy blocks remote providers. Local files and explicit loopback services remain available. Local model failures never silently send the prompt to the cloud. |
| Home | Plan my day, Remember and Reminder append editable text. Briefing prepares a draft. Studio, Build and Activity open the existing desktop tools. The seven-day view uses local calendar days and merges overlapping entries from task history and Activity. Resume opens a recent answered chat. |
| Reply actions | An explicit preference can be saved from the user's own words. A document action drafts a request. Calendar requests open Upcoming on desktop. The check-in editor suggests up to five minutes before a clear future block. Check the local time and message before saving. The desktop app must be running to deliver the reminder. |
| Plans | Free, monthly Pro at US$7.99 and Pro Unlock at US$29.99 once. Pro Unlock grants features without recurring hosted inference. A personal Meta API key continues to use its own provider. |
| Voice | The microphone transcribes into an editable draft. Voice or F9 starts hands-free chat. An English pause ends an utterance, the selected chat provider receives the transcript, the reply is spoken and listening resumes. Say “stop listening” while listening, press F9, or click End. Changing chat, service or leaving Chat stops the session. |
| Model manager | Check available RAM, GPU memory, estimated weights and cache before launch. Use the per-run memory guard. A local Ternary Bonsai 2.5 27B Q2_0 launch checks the runner version before loading the weights. |

## Trial accounting

The app reserves a reply before sending. A completed nonempty answer records one receipt under `%LOCALAPPDATA%\Gestu Usage\cloud-trial`. The same limit applies across chats, voice and alternate profile directories. A failed request releases the reservation. The receipts contain no message content. The normal installer leaves these receipts in place. Provider quota headers and credential renewal cannot replenish them.

This is local Windows enforcement. An account-wide guarantee across computers or a tamper-resistant spending limit requires a separate check on the hosted service. The shared gateway and Android remain unchanged.

## Jenny and English recognition

The [Jenny Dioco model](https://huggingface.co/csukuangfj/vits-piper-en_GB-jenny_dioco-medium/tree/00bac9d2e32e93b1e60237d26b85971bba95092d) matches the Android model file. [Zipformer](https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26/tree/672fbf1b30579d6585301139bb363f42a0ad4a24) provides interim text and endpoint detection. [Whisper base.en](https://huggingface.co/csukuangfj/sherpa-onnx-whisper-base.en/tree/59eea950fc76df2453efb57e6c0fd334548e8ffe) refines turns under 28 seconds. Longer turns use the live transcript. The worker runs on CPU with two inference threads. In regular F9 chat, recognition and synthesis take turns. The optional wake-word session keeps local command recognition running during playback. F9 ends either session.

The model pack downloads about 301 MB on request. The installer checks pinned SHA-256 values before exposing the pack. The preview includes an unpacked copy beside the executable. A regular build stores a downloaded pack under the profile in `speech/jenny-en-v1`. Select a Windows voice to return to Windows speech recognition and playback.

## Build and verification

On Windows x64 the [Sherpa-ONNX 1.13.3 release](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v1.13.3) has a static library bundle built with the dynamic MSVC runtime. The preparation script verifies the archive and selects this build for Cargo. If a machine requires signed scripts, set `SHERPA_ONNX_LIB_DIR` to the verified MD bundle's extracted `lib` directory in the build shell.

```powershell
& .\scripts\prepare-sherpa.ps1
cargo build --locked -j1 -p gestu-app --bin gestu --features portable-preview
```

The portable feature uses **Preview Data** beside Gestu.exe. Keep the directory writable and separate from the regular installation. Omit the feature for the ordinary per-user build. Copy only the executable and the verified speech pack into a new preview folder. Never distribute a profile, its keys, conversations, logs or pairing files.

The packaged runtime can exercise speech synthesis and both recognition passes without using a microphone or speakers. From the preview directory run the following check.

```powershell
.\Gestu.exe --gestu-speech-worker check .\speech\jenny-en-v1 | Out-Host
```

To run the microphone-free command and turn tests, set `GESTU_TEST_PACK` to the verified `speech/jenny-en-v1` directory and run `cargo test -p gestu-voice --lib -- spoken_commands --ignored --test-threads=1`. The session test injects speech during standby, active listening and playback. Only the active request should be emitted as a chat turn.

The expected transcript from the packaged runtime check is “Hello, I'm Jenny. What are your top three priorities for today?” Use `GESTU_TEST_SPEECH` pointing to a folder containing the same `speech/jenny-en-v1` tree to run the opt-in Rust test.

## Windows installer verification

The local unsigned x64 build includes the app, CLI and CPU llama.cpp b11556. The runner does not include LLM weights. Supply a GGUF file separately. To use an existing GPU runner, set its executable path in Local Engines.

All 31 files extracted from the MSI matched the staged inputs. The 3.0.1, 3.0.0 and 2.9.1 packages share the same upgrade code. The extracted app opened with an isolated profile. The test covered starting local setup, the provider list and key editor, trial selection, a profile with five used replies, hardware detection and the speech worker. A live upgrade is still pending.

### 3.0.1 validation

The Windows app suite passed 239 tests. The C++ peer test requires a separate disposable host and was skipped. Targeted storage tests passed, including removal of a single entry from a day with two similar notes. In an isolated profile the UI test canceled a removal, confirmed deletion of one daily entry and one saved fact, then reopened the store and verified that the other daily entry remained.

Synthetic Jenny tests passed for speech starting in the first packet and for wake, interrupt, sleep and microphone shutdown. Only the active request produced a final message in the simulated session. An extracted copy of the MSI opened the wake-word screen and exited it with **End** using simulated input. The packaged runtime also transcribed a separate synthesized sentence.

WiX flagged the existing same-version upgrade policy. The decompiler issued dialog warnings. A direct check of the MSI database found 215 dialog controls and no missing control references. The MSI is unsigned and the installed 3.0.0 profile was left untouched.

## Before distribution

- Verify microphone permission, headset playback, two consecutive spoken turns, silence timeout and cancelling playback on physical hardware. Native screenshots used simulated microphone input. The audio check used synthetic speech.
- Verify trial activation and paid entitlement redemption with designated test accounts. Automated network tests used local fixtures. Check the standard installation in a writable Windows profile and verify the signed MSI upgrade.
- Confirm the speech pack download, cancellation and retry on a clean installation. Review upstream distribution terms before shipping any voice binaries or weights.
- Calendar currently opens Gestu Upcoming. Android-only OS features, the full Android voice catalog, cross-device sync and native Linux desktop operation have separate acceptance work. The speech crate uses portable Rust and CPAL. Windows was the build target for this preview.

## Local runner check

The [Prism ML card](https://huggingface.co/prism-ml/Ternary-Bonsai-2.5-27B-GGUF) specifies llama.cpp b11556 or newer for stock Q2_0 support. A single isolated completion using b11556, two CPU threads, no GPU offload and a 2,048-token context answered “Paris.” Load time was 14.5 seconds. Three generated tokens measured about 0.35 tokens per second. This short compatibility check gives no sustained throughput or GPU result. The runner was stopped and the temporary download removed. The older standalone runner reported build 10743. The new MSI bundles CPU build 11556.
