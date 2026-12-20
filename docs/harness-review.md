# Gestu Desktop harness review

## Recovery and permission checks

The Ledger counts recorded runs. The 24-hour card filters the same records by finish time. Neither count includes a job that never started. The overdue indicator counts visible pending schedules more than one minute late without a running claim. A job can be late because scheduling is paused or the local engine is busy.

- An interrupted claim is held for ten minutes before recovery. Gestu records the interruption and stops the affected one-time job. Recurring jobs advance to the next scheduled time. An unclaimed job remains pending through sleep or a pause.
- A transient model failure before tool execution can retry with backoff. After an attempted tool, a failed dispatch, or an uncertain interruption, expand the most recent failed one-time run and review the prompt and prior effects. **Retry once** starts from the beginning. Gestu rechecks the stored task and rejects stale or duplicate clicks. It cannot undo an external action.
- A successful project dispatch means a project worker accepted the task. Review the worker for its final outcome. Historical zero tool counts for failed jobs can be incomplete.
- An abnormal local server exit can trigger CUDA Safe Mode. This event alone cannot identify the cause. Correlate the run time with Local AI logs, memory pressure and Windows events before drawing conclusions.

| Situation | Effective scope |
| --- | --- |
| Standard interactive PowerShell | Current process privileges, workspace and configured action gates. Review the folder and command before granting access. |
| Administrator request | Requires administrator requests to be enabled. Ordinary approval covers one command. An active timed grant or effective Full Access can skip the interactive prompt. |
| Background PowerShell | Requires both administrator requests and background PowerShell. Full Access and interactive grants do not substitute for this choice. Separate tool switches and project restrictions still apply. |
| Background delegation | Scheduled workers inherit the job policy. An interactive worktree agent retains its approved scope. Workspace PowerShell hooks also check the unattended switch when running without prompts. |
| Other background writes | A shell grant does not grant unrelated write tools. Full Access can enable additional actions such as email and desktop control. Individual tool checks still apply. |

Review tool receipts in Settings → Tools and job records in the Ledger. Audit records and the run summary have different granularity. A policy rejection before tool execution may have no tool receipt.

## Run the isolated suite

Use the Windows development setup with the pinned Rust toolchain, prepared speech dependencies and Node.js 20 or newer. Run the normal workspace tests first so Cargo has cached dependencies. From the repository root in PowerShell, run

```powershell
cargo test --locked --workspace
node --test scripts/evaluate-harness.test.mjs
node scripts/evaluate-harness.mjs cases
node scripts/evaluate-harness.mjs run "$env:TEMP\gestu-harness.json"
node scripts/evaluate-harness.mjs replay duplicate
```

The runner executes a fixed list of exact Rust test names, one process at a time. Each must actually run and pass. The cases use in-memory stores, synthetic dialogue and input, mock tool executors and loopback model responses. They require no paid API, live chat, desktop input, real mailbox or microphone. A missing test, timeout or failed assertion is a failure. The release job depends on the test job.

**Measurement boundaries.** The scripted profile measures harness behavior. Its elapsed time includes test-process startup and excludes compilation. Its zero API spend and zero unscripted human turns follow from isolation. These values do not predict live response time, cost, user effort or model reasoning. The long-chat case checks the actual outgoing request after 40 intervening exchanges and the streamed reply path. The model response is scripted.

## Compare implementations

Use the `cases` output as a manifest. Each row gives an ID, target, reference test and scenario. Match the inputs and assertions in the named Rust test. For another harness, implement these cases in its test environment using temporary profiles, fake action targets and the same scripted replies. Export one UTF-8 JSON report per run. The tool only reads reports. It does not execute code supplied by another adapter.

```json
{
  "suite": "gestu-harness-v1",
  "harness": "adapter name and version",
  "model": "scripted-v1",
  "timing": "test-process",
  "rows": [
    {"id":"duplicate","pass":true,"ms":100,"usd":0,"extraTurns":0}
  ]
}
```

The example illustrates one row. Each report must contain all cases exactly once. A pass requires the task and every side-effect assertion to succeed. Count unplanned user corrections or intervention prompts as extra turns. For a live evaluation, record actual billed USD and a model identifier including provider, revision, sampling settings, context and tool budget. Use a distinct timing label for live runs. Keep raw transcripts and credentials out of reports. Compare like-for-like runs only.

```powershell
node scripts/evaluate-harness.mjs compare baseline.json candidate.json
```

The comparison checks suite, model, timing scope, coverage and metrics. It relies on the adapter's assertions and does not independently verify the provider or the reported costs. It lists failures and regressions relative to the first report and returns a nonzero exit code on any failure. Replay a failed ID on the affected version. Add a deterministic reproducer before changing a release expectation.

## Manual checks still needed

- Scroll down a long settings category, switch categories, and verify the new content starts in view. Inspect the chat jump control and Workspace Agent starter cards at small, medium and wide widths and different display scales.
- Compare the voice card with actual capture during wake standby, speech, interruption and End. Verify cloud and local routing with disposable profiles. The mic indicator reflects Gestu capture state, not a physical headset mute switch.
- In a disposable Windows profile, test a pause, sleep, network loss and termination during a synthetic write. Verify only one effect, one interruption record and no automatic replay. A simulated clock or reopened in-memory store does not exercise Windows power management.
