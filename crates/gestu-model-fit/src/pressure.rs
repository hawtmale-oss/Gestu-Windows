//! Per-process memory pressure policy. Samples are available MiB, never allocations.
//! The caller supplies RAM every tick and GPU readings less frequently.
use crate::Memory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    Low,
    UnloadIdle,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuSample {
    Skip,
    Read(Option<Memory>),
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub ram: Option<Memory>,
    pub gpu: Option<Memory>,
    pub level: Level,
}

#[derive(Default)]
pub struct Pressure {
    low_ram: u8,
    critical_ram: u8,
    low_gpu: u8,
    gpu: Option<Memory>,
}

fn streak(previous: u8, low: bool) -> u8 {
    if low { previous.saturating_add(1) } else { 0 }
}

impl Pressure {
    pub fn observe(&mut self, ram: Option<Memory>, gpu: GpuSample) -> Reading {
        // Invalid readings reset the affected counter. A skipped GPU poll is
        // neither a fresh low reading nor evidence of recovery.
        self.low_ram = streak(self.low_ram, ram.is_some_and(|m| m.free <= 2048));
        self.critical_ram = streak(self.critical_ram, ram.is_some_and(|m| m.free <= 1024));
        if let GpuSample::Read(current) = gpu {
            self.gpu = current;
            self.low_gpu = streak(self.low_gpu, current.is_some_and(|m| m.free <= 512));
        }
        let level = if self.critical_ram >= 2 || ram.is_some_and(|m| m.free <= 512) {
            Level::Critical
        } else if self.low_ram >= 3 || self.low_gpu >= 2 {
            Level::UnloadIdle
        } else if self.low_ram > 0 || self.low_gpu > 0 {
            Level::Low
        } else {
            Level::Normal
        };
        Reading {
            ram,
            gpu: self.gpu,
            level,
        }
    }
}

impl Reading {
    pub fn should_stop(&self, busy: bool) -> bool {
        self.level == Level::Critical || (self.level == Level::UnloadIdle && !busy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GpuSample::*;
    fn sample(free: u64) -> Option<Memory> {
        Memory::new(16384, free)
    }

    #[test]
    fn short_dips_and_missing_telemetry_do_not_unload() {
        let mut p = Pressure::default();
        for n in [900, 1700, 3200, 900, 2100, 1700, 1700] {
            assert!(!p.observe(sample(n), Skip).should_stop(false));
        }
        assert_eq!(p.observe(None, Read(None)).level, Level::Normal);
        assert_eq!(p.observe(sample(850), Skip).level, Level::Low);
    }

    #[test]
    fn sustained_low_memory_waits_for_streams_to_complete() {
        let mut p = Pressure::default();
        for _ in 0..2 {
            assert_eq!(p.observe(sample(2048), Skip).level, Level::Low)
        }
        let low = p.observe(sample(1800), Skip);
        assert!(low.should_stop(false));
        assert!(!low.should_stop(true));
        assert_eq!(p.observe(sample(4096), Skip).level, Level::Normal);
    }

    #[test]
    fn critical_ram_interrupts_even_a_busy_runner() {
        let mut p = Pressure::default();
        assert!(!p.observe(sample(1000), Skip).should_stop(true));
        assert!(p.observe(sample(1024), Skip).should_stop(true));
        assert_eq!(p.observe(sample(4096), Skip).level, Level::Normal);
        assert!(p.observe(sample(512), Skip).should_stop(true));
    }

    #[test]
    fn gpu_requires_independent_samples_and_never_interrupts_a_reply() {
        let mut p = Pressure::default();
        assert_eq!(p.observe(sample(9000), Read(sample(410))).level, Level::Low);
        for _ in 0..8 {
            assert!(!p.observe(sample(9000), Skip).should_stop(false));
        }
        let gpu = p.observe(sample(9000), Read(sample(350)));
        assert!(gpu.should_stop(false));
        assert!(!gpu.should_stop(true));
        assert_eq!(p.observe(sample(9000), Read(None)).level, Level::Normal);
    }
}
