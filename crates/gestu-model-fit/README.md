# Gestu model memory checks

This crate isolates memory measurement, GGUF inspection and the fit calculation from the Windows UI. It does not start an inference engine. In the desktop app, `gestu-llm/src/model_fit.rs` runs the blocking work on a worker and shares the policy between Settings and the managed launchers.

## Readings and reserves

| Resource | Reading | Reserved for other work |
| --- | --- | --- |
| Windows RAM | Smaller of available physical memory and available commit from [GlobalMemoryStatusEx](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-globalmemorystatusex) | Greater of 4 GiB and 15% of physical RAM |
| Linux RAM | `MemAvailable` in `/proc/meminfo` | Same rule as Windows |
| GPU | Free memory reported by a single NVIDIA adapter through `nvidia-smi` | At least 1.5 GiB, increased by the GGUF headroom setting or CUDA safe mode |

No swap, page file or SSD capacity is added to these budgets. Unavailable RAM telemetry prevents a managed start. Missing or ambiguous GPU telemetry prevents GPU admission. On Linux, the reading describes the host and does not account for container memory limits. The desktop integration targets Windows.

## Estimation policy

- Read standard shard lengths and up to 64 MiB of [GGUF v2 or v3 metadata](https://github.com/ggml-org/ggml/blob/master/docs/gguf.md). Reject unreadable dimensions. Approximate a conventional attention cache from layer count, KV heads, key and value widths, padded context and cache precision. The metadata check cannot validate tensor contents.
- CPU mode budgets all weights, the projector, F16 KV and 1 GiB of working space. GPU mode budgets 1 GiB of working space and at least 512 MiB of host staging. Automatic fitting charges overflow to RAM. For manual partial offload, budget the full weight size on both devices because the byte split is unknown.
- Limit the optional GGUF prompt cache to remaining RAM on each attempt. Legacy launches without cache controls require an extra 8 GiB allowance. Only the per-launch arguments change.
- Basalt and SafeTensors require the full file footprint plus 2 GiB on both devices. Runtime quantization savings are uncertain during startup. Actual allocations depend on the runner and its context configuration.
- Serialize managed launches within one Gestu process until the runner reports readiness or fails. Recheck every retry. Existing and external servers remain outside this policy.

## Runtime memory protection

Gestu samples available system memory about once per second during loading and every two seconds after readiness. GPU runners also check free VRAM about every 16 seconds when the host has more than 2 GiB available. Normal readings update **Local Engines** at that slower cadence. Warnings update on the next reported change. The checks stay active independently of the GGUF idle timer.

| Reading | Response |
| --- | --- |
| RAM at or below 2 GiB for three consecutive checks | Unload a ready model when idle if pressure persists |
| VRAM at or below 512 MiB for two GPU readings | Unload when idle, allow active requests to finish |
| RAM at or below 1 GiB for two consecutive checks, or 512 MiB once | Interrupt even a load or an active request and stop the managed runner |
| Unavailable reading | Reset that counter without treating missing data as zero |

Only the engine holding the matching process handle can stop it. An emergency stop bypasses connection retries, CUDA recovery and provider fallback for the interrupted turn. External and reused servers are outside this policy. These thresholds are application defaults. Polling cannot enforce a hard allocation limit or prevent a sudden spike between samples. There is no disk paging controller or automatic model download.

## Local verification

From the Windows workspace root, these commands use synthetic fixtures or read memory counters. No model download is required.

```text
cargo test --locked --offline -j1 -p gestu-model-fit -- --test-threads=1
cargo test --locked --offline -j1 -p gestu-llm --lib -- model_fit runtime_memory launch_args_ idle_watchdog --test-threads=1
cargo run --locked --offline -j1 -p gestu-model-fit --example memory
```
