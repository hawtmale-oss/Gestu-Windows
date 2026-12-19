# Gestu Desktop control and voice comparisons

These December 18, 2026 runs used Windows 11 and live DeepSeek Flash inference. The tables describe the builds named in each column. Later voice handoff and desktop interface changes through 3.1.8 have separate functional tests.

## Windows and browser tasks

Each build ran the same 48 tasks once with fresh chats, memory off and low reasoning effort. The suite included Windows Calculator, visible Chrome and Edge windows, documentation navigation, visual readouts and moving targets. The [driver benchmark](../CONTROL-BENCHMARK.md) measures coordinate mapping separately.

| Measure | 3.1.1 | 3.1.2 | 3.1.3 |
|---|---:|---:|---:|
| Strict passes | 36/48 | 33/48 | 43/48 |
| Verified outcomes | 38/48 | 38/48 | 46/48 |
| Median turn | 6.89 s | 5.90 s | 4.39 s |
| 90th percentile turn | 29.49 s | 21.44 s | 12.92 s |
| Model calls | 255 | 253 | 181 |
| Screenshot requests | 101 | 89 | 51 |
| Estimated inference cost relative to 3.1.1 | 100% | 95.3% | 60.4% |

A strict pass required the correct outcome, response and action sequence. Moving targets accounted for most of the gain. On the 36 stationary tasks, the builds passed 33, 30 and 32 respectively. On the 30 tasks both 3.1.2 and 3.1.3 passed, 3.1.3 cost 6.5% more. Avoiding expensive failures reduced the total cost.

## Voice during work

Each build ran 12 jobs covering conversation, restart and correction during shell commands. The harness submitted completed transcripts. The worker ran at maximum reasoning effort and dialogue used thinking off. Windows audio meters measured the onset of Kokoro speech. Latency starts at transcript submission and excludes microphone capture and speech recognition.

| Measure | 3.1.3 | 3.1.4 | 3.1.5 |
|---|---:|---:|---:|
| Median time to first reply audio | 8.800 s | 0.655 s | 0.689 s |
| Replies starting while the command ran | 0/10 | 10/10 | 10/10 |
| Correct conversational answers | 9/10 | 10/10 | 10/10 |
| Follow-up replies before command completion | 0/2 | 0/2 | 2/2 |
| Median time to first audio after a correction | 9.426 s | 7.388 s | 0.189 s |
| Corrections reflected in final reports | 2/2 | 2/2 | 2/2 |
| Correct command results | 12/12 | 12/12 | 12/12 |
| Estimated inference cost relative to 3.1.3 | 100% | 88.8% | 83.2% |

A local spoken acknowledgement counts toward correction latency. Final reports were scored separately. A separate synthesized speech replay preserved the full question after an interruption in 2 of 6 cases on 3.1.4 and 6 of 6 on 3.1.5.

Costs use recorded token usage, including two 3.1.4 requests reconstructed from turn totals. Both comparisons apply fixed cached input, uncached input and output rates and exclude local compute. Small samples, provider load and caching limit how well these results predict everyday performance.
