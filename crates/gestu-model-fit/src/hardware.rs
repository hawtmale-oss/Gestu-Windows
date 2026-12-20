//! Probes are blocking. Call on a worker, never on the paint thread.
use crate::{Hardware, MIB, Memory};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
fn system_memory() -> Option<Memory> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut stat = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: stat has the required size and remains writable for this synchronous call.
    if unsafe { GlobalMemoryStatusEx(&mut stat) } == 0 {
        return None;
    }
    // Commit pressure can block a load even while physical pages remain available.
    Memory::new(
        stat.ullTotalPhys / MIB,
        stat.ullAvailPhys.min(stat.ullAvailPageFile) / MIB,
    )
}

#[cfg(any(target_os = "linux", test))]
fn meminfo(text: &str) -> Option<Memory> {
    let kib = |name: &str| {
        let mut parts = text
            .lines()
            .find_map(|l| l.strip_prefix(name))?
            .split_whitespace();
        let n = parts.next()?.parse::<u64>().ok()?;
        (parts.next() == Some("kB")).then_some(n / 1024)
    };
    Memory::new(kib("MemTotal:")?, kib("MemAvailable:")?)
}
#[cfg(target_os = "linux")]
fn system_memory() -> Option<Memory> {
    meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn system_memory() -> Option<Memory> {
    None
}

fn nvidia_memory(text: &str) -> Option<Memory> {
    // Aggregate all visible NVIDIA adapters so multi-GPU workstations are measured
    // rather than treated as missing VRAM.
    let mut total_sum = 0u64;
    let mut free_sum = 0u64;
    let mut count = 0u64;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (total, free) = line.split_once(',')?;
        let t: u64 = total.trim().parse().ok()?;
        let f: u64 = free.trim().parse().ok()?;
        let m = Memory::new(t, f)?;
        total_sum = total_sum.saturating_add(m.total);
        free_sum = free_sum.saturating_add(m.free);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    Memory::new(total_sum, free_sum)
}

#[cfg(windows)]
fn dxgi_gpu_memory() -> Option<Memory> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1,
    };
    use windows::core::Interface;

    const MIN_DISCRETE_VRAM_BYTES: u64 = 512 * MIB;

    // SAFETY: Standard Win32 DXGI factory creation and adapter enumeration.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };

    let mut discrete_total = 0u64;
    let mut discrete_free = 0u64;
    let mut discrete_count = 0u64;
    let mut best_integrated: Option<(u64, u64)> = None;

    for index in 0..32u32 {
        let adapter1 = match unsafe { factory.EnumAdapters1(index) } {
            Ok(a) => a,
            Err(_) => break,
        };
        let Ok(desc) = (unsafe { adapter1.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
            continue;
        }
        let dedicated_bytes = desc.DedicatedVideoMemory as u64;
        let (total_bytes, free_bytes) = if let Ok(adapter3) = adapter1.cast::<IDXGIAdapter3>() {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if unsafe {
                adapter3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
            }
            .is_ok()
            {
                let total = dedicated_bytes.max(info.Budget);
                // WDDM Budget reflects the OS-available VRAM ceiling; subtract live usage.
                let free_from_budget = info.Budget.saturating_sub(info.CurrentUsage);
                let free_from_dedicated = dedicated_bytes.saturating_sub(info.CurrentUsage);
                let free = if dedicated_bytes >= MIN_DISCRETE_VRAM_BYTES {
                    free_from_budget.min(free_from_dedicated).min(total)
                } else {
                    free_from_budget.min(total)
                };
                (total, free)
            } else {
                (dedicated_bytes, dedicated_bytes)
            }
        } else {
            (dedicated_bytes, dedicated_bytes)
        };

        if dedicated_bytes >= MIN_DISCRETE_VRAM_BYTES {
            discrete_total = discrete_total.saturating_add(total_bytes / MIB);
            discrete_free = discrete_free.saturating_add(free_bytes / MIB);
            discrete_count += 1;
        } else if total_bytes >= MIN_DISCRETE_VRAM_BYTES {
            let t_mib = total_bytes / MIB;
            let f_mib = free_bytes / MIB;
            if best_integrated.is_none_or(|(bt, _)| t_mib > bt) {
                best_integrated = Some((t_mib, f_mib));
            }
        }
    }

    if discrete_count > 0 {
        return Memory::new(discrete_total, discrete_free);
    }
    best_integrated.and_then(|(t, f)| Memory::new(t, f))
}

fn nvidia_smi_memory() -> Option<Memory> {
    let mut cmd = Command::new("nvidia-smi");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .args([
            "--query-gpu=memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let output = child.wait_with_output().ok()?;
                return nvidia_memory(std::str::from_utf8(&output.stdout).ok()?);
            }
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_millis(1500) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

pub fn gpu_memory() -> Option<Memory> {
    #[cfg(windows)]
    if let Some(mem) = dxgi_gpu_memory() {
        return Some(mem);
    }
    nvidia_smi_memory()
}

/// Read physical memory and Windows commit headroom without launching a GPU probe.
pub fn ram_memory() -> Option<Memory> {
    system_memory()
}

pub fn detect(check_gpu: bool) -> Result<Hardware, String> {
    let gpu = check_gpu.then(gpu_memory).flatten();
    let ram = system_memory().ok_or("Cannot measure available physical RAM.")?;
    Ok(Hardware { ram, gpu })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_memory_uses_available_and_ignores_swap() {
        let m=meminfo("MemTotal: 8388608 kB\nMemFree: 123 kB\nMemAvailable: 2097152 kB\nSwapFree: 32000000 kB").unwrap();
        assert_eq!((m.total, m.free), (8192, 2048));
        assert!(meminfo("MemTotal: 8388608 kB").is_none());
    }
    #[test]
    fn parses_single_and_multi_gpu_memory_and_rejects_malformed() {
        assert_eq!(nvidia_memory("12288, 1070\r\n").unwrap().free, 1070);
        let multi = nvidia_memory("8192, 6000\n8192, 6000").unwrap();
        assert_eq!((multi.total, multi.free), (16384, 12000));
        for bad in ["123, 900", "8192, N/A", "8192"] {
            assert!(nvidia_memory(bad).is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn dxgi_probe_executes_quickly_and_returns_valid_memory_bounds() {
        let start = Instant::now();
        if let Some(mem) = dxgi_gpu_memory() {
            assert!(
                mem.total >= 512,
                "expected >= 512 MiB GPU total, got {}",
                mem.total
            );
            assert!(
                mem.free <= mem.total,
                "free {} > total {}",
                mem.free,
                mem.total
            );
            println!(
                "DXGI GPU memory: {} MiB free / {} MiB total ({:?})",
                mem.free,
                mem.total,
                start.elapsed()
            );
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "DXGI probe should be fast"
        );
    }
}
