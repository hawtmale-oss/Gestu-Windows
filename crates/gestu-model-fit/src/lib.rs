//! Model admission arithmetic uses MiB, rounds demand up, and never credits swap or disk.
//! No desktop, database or inference runtime dependencies.
pub mod hardware;
pub mod pressure;
pub mod weights;
pub const MIB: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub free: u64,
}
impl Memory {
    pub fn new(total: u64, free: u64) -> Option<Self> {
        (total > 0 && free <= total).then_some(Self { total, free })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Hardware {
    pub ram: Memory,
    pub gpu: Option<Memory>,
}

impl Hardware {
    fn ram_reserve(self) -> u64 {
        4096.max(self.ram.total.saturating_mul(15).div_ceil(100))
    }

    pub fn summary(self, gpu_reserve: u64) -> String {
        let available = |m: Memory, keep: u64| {
            format!(
                "{} GiB free of {} · {} GiB usable after reserve",
                gib(m.free),
                gib(m.total),
                gib(m.free.saturating_sub(keep))
            )
        };
        let ram = available(self.ram, self.ram_reserve());
        let gpu = self
            .gpu
            .map(|g| available(g, gpu_reserve.max(MIN_GPU_RESERVE)))
            .unwrap_or_else(|| {
                "not reported (NVIDIA telemetry unavailable; GPU runners can still attempt launch)"
                    .into()
            });
        format!("RAM {ram}\nVRAM {gpu}")
    }
}

pub const MIN_GPU_RESERVE: u64 = 1536;

#[derive(Clone, Copy, Debug)]
pub enum Placement {
    Cpu,
    /// Only when the runner's automatic GPU fitting is actually enabled.
    Auto,
    Gpu,
    /// A manual layer split has no guaranteed minimum GPU residency.
    Partial,
    /// Exact device split or runtime quantization cannot be assumed.
    Runner,
}

#[derive(Debug, Clone, Copy)]
pub struct Demand {
    pub weights: u64,
    pub projector: u64,
    pub kv: u64,
    pub kv_in_ram: bool,
    pub prompt_cache: u64,
    pub gpu_reserve: u64,
    pub placement: Placement,
}

#[derive(Debug)]
pub struct Plan {
    pub permitted: bool,
    pub cache_mib: u64,
    pub gpu_reserve: u64,
    pub explanation: String,
}

fn gib(mib: u64) -> String {
    format!("{:.2}", mib as f64 / 1024.)
}

pub fn assess(hw: Hardware, d: Demand) -> Plan {
    // Leave at least 4 GiB or 15% for Windows, concurrent apps and measurement drift.
    let keep_ram = hw.ram_reserve();
    let keep_gpu = d.gpu_reserve.max(MIN_GPU_RESERVE);
    let available = hw.ram.free.saturating_sub(keep_ram);
    let gpu_budget = hw.gpu.map_or(0, |g| g.free.saturating_sub(keep_gpu));
    let weights = d.weights.saturating_add(d.projector);
    let gpu_kv = if d.kv_in_ram { 0 } else { d.kv };
    let ram_kv = d.kv - gpu_kv;
    let staging = weights.div_ceil(8).max(512);
    let (mode, ram, vram) = match d.placement {
        Placement::Cpu => ("CPU", weights.saturating_add(d.kv).saturating_add(1024), 0),
        Placement::Runner => (
            "Runner estimate",
            weights.saturating_add(2048),
            weights.saturating_add(2048),
        ),
        Placement::Gpu | Placement::Auto | Placement::Partial => {
            let fixed = gpu_kv.saturating_add(1024).saturating_add(d.projector);
            let split_fit = matches!(d.placement, Placement::Auto | Placement::Partial);
            let resident = if split_fit {
                d.weights.min(gpu_budget.saturating_sub(fixed))
            } else {
                d.weights
            };
            let spill = d.weights.saturating_sub(resident);
            // With a split, host layers may hold part of the KV cache too.
            let host_kv = if spill > 0 { d.kv } else { ram_kv };
            let ram = staging.saturating_add(host_kv).saturating_add(spill);
            (
                if spill > 0 { "GPU + RAM" } else { "GPU" },
                ram,
                fixed.saturating_add(resident),
            )
        }
    };
    let cache_mib = d.prompt_cache.min(available.saturating_sub(ram));
    let required_ram = ram.saturating_add(cache_mib);
    let gpu_label = if vram > 0 {
        let free = hw
            .gpu
            .map(|m| format!("{} GiB free", gib(m.free)))
            .unwrap_or_else(|| "unmeasured".into());
        format!(
            "\nVRAM {} GiB needed · {free} · {} GiB reserved",
            gib(vram),
            gib(keep_gpu)
        )
    } else {
        String::new()
    };
    let reason = if d.weights == 0 {
        Some("No readable weights.".to_owned())
    } else if vram > 0 && hw.gpu.is_none() {
        Some("No reliable single-GPU reading. Check GPU telemetry.".to_owned())
    } else if ram > available {
        Some(format!(
            "Free {} more GiB of RAM or use a smaller model or context.",
            gib(ram.saturating_add(keep_ram).saturating_sub(hw.ram.free))
        ))
    } else if vram > gpu_budget {
        Some(
            "Insufficient free VRAM. Reduce context, free GPU memory or use a smaller model."
                .to_owned(),
        )
    } else {
        None
    };
    let details = if matches!(d.placement, Placement::Runner) {
        "Includes a 2 GiB runtime allowance. Actual context and cache are runner-controlled."
            .to_owned()
    } else {
        let vision = if d.projector > 0 {
            format!(" · projector {} MiB", d.projector)
        } else {
            String::new()
        };
        format!(
            "KV {} MiB · prompt cache {cache_mib}/{} MiB{vision}",
            d.kv, d.prompt_cache
        )
    };
    let explanation = format!(
        "{} · {mode} · weights {} GiB{}\nRAM {} GiB needed · {} GiB free · {} GiB reserved{gpu_label}\n{details}",
        if reason.is_some() {
            "Advisory (tight fit)"
        } else {
            "Estimated fit"
        },
        gib(d.weights),
        reason
            .as_ref()
            .map(|s| format!("\n{s}"))
            .unwrap_or_default(),
        gib(required_ram),
        gib(hw.ram.free),
        gib(keep_ram),
    );
    Plan {
        permitted: reason.is_none(),
        cache_mib,
        gpu_reserve: keep_gpu,
        explanation,
    }
}

/// Hardware class used to translate raw RAM/VRAM telemetry into a plain-English report
/// of this system's current local AI capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareTier {
    /// No dedicated GPU (or < 3 GiB VRAM): relies on system RAM and CPU AVX2/NEON.
    EnterpriseCpuOnly,
    /// Entry discrete or shared integrated GPU (3–9 GiB VRAM).
    EntryGpu,
    /// Midrange discrete GPU (10–18 GiB VRAM, e.g. 12–16 GB cards).
    MidrangeGpu,
    /// High-VRAM workstation GPU (19+ GiB VRAM, e.g. 24 GB+ cards).
    WorkstationGpu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareAdvisor {
    pub tier: HardwareTier,
    pub tier_title: String,
    pub memory_line: String,
    pub summary: String,
    pub recommended_models: Vec<String>,
    pub capabilities: Vec<String>,
}

impl HardwareAdvisor {
    pub fn format_text(&self) -> String {
        let mut out = format!(
            "{}\n{}\n{}",
            self.tier_title, self.memory_line, self.summary
        );
        if !self.recommended_models.is_empty() {
            out.push_str("\nBest-fit models: ");
            out.push_str(&self.recommended_models.join(" · "));
        }
        if !self.capabilities.is_empty() {
            out.push_str("\nSystem profile: ");
            out.push_str(&self.capabilities.join(" · "));
        }
        out
    }
}

/// Classifies this PC's RAM + VRAM into a plain-English system capabilities report
/// (advisory only — describes what runs well on the current hardware).
pub fn advise_hardware(hw: Hardware, gpu_reserve: u64) -> HardwareAdvisor {
    let ram_gib = hw.ram.total as f64 / 1024.0;
    let ram_free_gib = hw.ram.free as f64 / 1024.0;
    let vram_mib = hw.gpu.map_or(0, |g| g.total);
    let vram_gib = vram_mib as f64 / 1024.0;
    let keep_gpu = gpu_reserve.max(MIN_GPU_RESERVE);

    let tier = if vram_mib < 3072 {
        HardwareTier::EnterpriseCpuOnly
    } else if vram_mib < 10_240 {
        HardwareTier::EntryGpu
    } else if vram_mib < 19_456 {
        HardwareTier::MidrangeGpu
    } else {
        HardwareTier::WorkstationGpu
    };

    let memory_line = match hw.gpu {
        Some(g) => format!(
            "RAM {:.1} GiB free / {:.1} GiB · VRAM {:.1} GiB free / {:.1} GiB (reserving {:.1} GiB)",
            ram_free_gib,
            ram_gib,
            g.free as f64 / 1024.0,
            vram_gib,
            keep_gpu as f64 / 1024.0,
        ),
        None => format!(
            "RAM {:.1} GiB free / {:.1} GiB · No dedicated GPU detected (CPU mode)",
            ram_free_gib, ram_gib
        ),
    };

    let (tier_title, summary, recommended_models) = match tier {
        HardwareTier::EnterpriseCpuOnly => (
            "CPU-Only System".to_string(),
            if ram_gib < 14.0 {
                "Runs compact GGUF models directly on CPU and system RAM with Auto-scaled 4K–8K context.".to_string()
            } else {
                "Runs small dense and sparse MoE GGUF models on CPU + system RAM without requiring a dedicated GPU.".to_string()
            },
            if ram_gib < 14.0 {
                vec![
                    "2B–4B Q4_K_M GGUF (Gemma 4 E4B, Qwen3.5-4B) — fits 8 GB RAM cleanly".into(),
                    "Best runtime on this PC: GGUF via llama.cpp CPU".into(),
                ]
            } else if ram_gib < 28.0 {
                vec![
                    "4B–9B Q4_K_M GGUF (Qwen3.5-9B, Gemma 4 E4B/12B, Ministral 3 8B) — best 16 GB CPU fit".into(),
                    "For coding, check the memory estimate before choosing a larger model".into(),
                ]
            } else {
                vec![
                    "Try a 7B–14B quantized GGUF model for CPU chat".into(),
                    "20B–35B sparse MoE GGUF (Gemma 4 26B-A4B, Qwen3.5-35B-A3B, gpt-oss-20b) — only 3–4B active/token".into(),
                ]
            },
        ),
        HardwareTier::EntryGpu => (
            format!("Entry GPU ({:.0} GB VRAM)", vram_gib.round()),
            "Keeps compact models fully on GPU and auto-spills larger MoE experts into system RAM via llama.cpp.".to_string(),
            vec![
                "Try a 4B–9B Q4_K_M GGUF model and check that the model and context fit in GPU memory".into(),
                if ram_gib >= 24.0 {
                    "Hybrid GPU+RAM MoE: Gemma 4 26B-A4B or Qwen3.5-35B-A3B (IQ3_M / IQ4_XS) with auto -ncmoe offload".into()
                } else {
                    "12B Q4_K_M GGUF with automatic GPU+RAM layer splitting (-fit on)".into()
                },
            ],
        ),
        HardwareTier::MidrangeGpu => (
            format!("Midrange GPU ({:.0} GB VRAM)", vram_gib.round()),
            "Fits 12B–27B ternary models 100% in VRAM at high speed and runs 20B–35B hybrid MoEs cleanly across VRAM + RAM.".to_string(),
            vec![
                "Start with a 7B–12B Q4 GGUF model for everyday chat".into(),
                if ram_gib >= 24.0 {
                    "Hybrid MoE (VRAM+RAM): Gemma 4 26B-A4B, Qwen3.5-35B-A3B (UD-Q4_K_XL / IQ4_XS), or Inkling-2-Mini (.basalt on NVIDIA)".into()
                } else {
                    "Lightest MoE bridge: gpt-oss-20b (11.5–13.5 GB) or Gemma 4 26B-A4B (IQ3_M)".into()
                },
            ],
        ),
        HardwareTier::WorkstationGpu => (
            format!("Workstation GPU ({:.0} GB VRAM)", vram_gib.round()),
            "Runs 24B–35B dense and MoE models largely or completely inside VRAM with generous long-context headroom.".to_string(),
            vec![
                "All-VRAM flagship: Gemma 4 26B-A4B / 31B, Qwen3.5-35B-A3B (UD-Q4_K_XL), or Inkling-2-Mini (.basalt)".into(),
                if ram_gib >= 56.0 {
                    "Large hybrid MoE: 100B+ sparse MoEs (e.g. gpt-oss-120b) with VRAM+RAM tiering".into()
                } else {
                    "Long-context 32K–64K workflows stay comfortably in VRAM".into()
                },
            ],
        ),
    };

    let auto_ctx_ceiling = match tier {
        HardwareTier::EnterpriseCpuOnly => {
            if ram_gib < 18.0 {
                "Auto context scales up to 8K tokens to protect RAM and prefill latency."
            } else if ram_gib < 36.0 {
                "Auto context scales up to 16K tokens in CPU + RAM mode."
            } else {
                "Auto context scales up to 32K tokens in CPU + RAM mode."
            }
        }
        HardwareTier::EntryGpu => {
            if vram_mib < 6_144 {
                "Auto context scales up to 8K tokens with automatic GPU+RAM layer splitting."
            } else {
                "Auto context scales up to 16K tokens with automatic GPU+RAM MoE offload."
            }
        }
        HardwareTier::MidrangeGpu | HardwareTier::WorkstationGpu => {
            "Auto context scales up to 32K tokens (GGUF) and 16K FP8 KV (Basalt) with automatic MoE expert offload."
        }
    };

    let offload_mode = match tier {
        HardwareTier::EnterpriseCpuOnly => {
            "Engine mode: Universal GGUF (llama.cpp CPU) — no GPU required; Basalt (.basalt) requires NVIDIA CUDA."
        }
        HardwareTier::EntryGpu => {
            "Offload mode: GPU-first with automatic -ncmoe / -fit on spill to system RAM when models exceed VRAM."
        }
        HardwareTier::MidrangeGpu | HardwareTier::WorkstationGpu => {
            "Offload mode: GPU-first; sparse MoE models exceeding VRAM auto-split hot attention in VRAM and cold experts in RAM."
        }
    };

    let capabilities = vec![auto_ctx_ceiling.to_string(), offload_mode.to_string()];

    HardwareAdvisor {
        tier,
        tier_title,
        memory_line,
        summary,
        recommended_models,
        capabilities,
    }
}

/// Automatically chooses the largest safe context window from standard presets when Context is
/// set to `Auto` (`0`), scaling down cleanly on low-RAM or zero-VRAM enterprise PCs.
#[allow(clippy::too_many_arguments)]
pub fn recommend_auto_context(
    hw: Hardware,
    weights_mib: u64,
    projector_mib: u64,
    attention: &weights::Attention,
    cache: weights::CacheType,
    gpu_layers: i32,
    kv_in_ram: bool,
    gpu_reserve: u64,
) -> u32 {
    const CANDIDATES: &[u32] = &[32_768, 24_576, 16_384, 8_192, 4_096, 2_048];
    let is_cpu = gpu_layers == 0 || hw.gpu.is_none();
    // Cap Auto context by hardware class so CPU-only / small-VRAM PCs stay responsive on prefill.
    let hardware_cap = if is_cpu {
        if hw.ram.total < 18_432 {
            8_192
        } else if hw.ram.total < 36_864 {
            16_384
        } else {
            32_768
        }
    } else {
        let vram_total = hw.gpu.map_or(0, |g| g.total);
        if vram_total < 6_144 {
            8_192
        } else if vram_total < 10_240 {
            16_384
        } else {
            32_768
        }
    };
    let placement = if is_cpu {
        Placement::Cpu
    } else if kv_in_ram {
        Placement::Gpu
    } else {
        Placement::Auto
    };
    for &ctx in CANDIDATES {
        if ctx > hardware_cap {
            continue;
        }
        let plan = assess(
            hw,
            Demand {
                weights: weights_mib,
                projector: projector_mib,
                kv: attention.kv_mib(ctx, cache),
                kv_in_ram,
                prompt_cache: 0,
                gpu_reserve,
                placement,
            },
        );
        if plan.permitted {
            return ctx;
        }
    }
    2_048
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Hardware, Demand) {
        (
            Hardware {
                ram: Memory::new(32768, 8192).unwrap(),
                gpu: Memory::new(12288, 8192),
            },
            Demand {
                weights: 4096,
                projector: 0,
                kv: 1024,
                kv_in_ram: false,
                prompt_cache: 8192,
                gpu_reserve: 1536,
                placement: Placement::Auto,
            },
        )
    }
    #[test]
    fn respects_free_ram_and_trims_the_optional_prompt_cache() {
        let (mut hw, d) = fixture();
        let plan = assess(hw, d);
        assert!(plan.permitted);
        assert_eq!(plan.cache_mib, 8192 - 4916 - 512);
        hw.ram.free = 3800;
        assert!(!assess(hw, d).permitted);
    }
    #[test]
    fn cpu_retry_requires_all_weights_and_kv() {
        let (hw, mut d) = fixture();
        assert!(assess(hw, d).permitted);
        d.placement = Placement::Cpu;
        assert!(!assess(hw, d).permitted);
    }
    #[test]
    fn a_manual_split_spills_overflow_to_ram_without_double_charging() {
        let (mut hw, mut d) = fixture();
        d.placement = Placement::Partial;
        // 4096 MiB weights fit on 8192 MiB GPU with 1536 reserve + 1024 KV + 1024 fixed.
        assert!(assess(hw, d).permitted);
        d.weights = 6144;
        hw.ram.free = 14000;
        assert!(assess(hw, d).permitted);
        d.gpu_reserve = 3072;
        // 3072 MiB reserve leaves 5120 MiB VRAM budget (2048 fixed + 3072 weights) and spills
        // the remaining 3072 MiB weights cleanly to RAM without double-charging.
        assert!(assess(hw, d).permitted);
    }
    #[test]
    fn cache_can_reach_zero_without_taking_the_desktop_reserve() {
        let (mut hw, mut d) = fixture();
        d.gpu_reserve = 512;
        hw.ram.free = 4916 + 512;
        let plan = assess(hw, d);
        assert!(plan.permitted);
        assert_eq!(plan.cache_mib, 0);
        assert_eq!(plan.gpu_reserve, 1536);
        hw.ram.free -= 1;
        assert!(!assess(hw, d).permitted);
    }
    #[test]
    fn check_vision_cache_placement_and_unknown_gpu() {
        let (mut hw, mut d) = fixture();
        d.placement = Placement::Gpu;
        d.projector = 800;
        assert!(!assess(hw, d).permitted);
        d.kv_in_ram = true;
        assert!(assess(hw, d).permitted);
        hw.gpu = None;
        assert!(!assess(hw, d).permitted);
        d.placement = Placement::Cpu;
        hw.ram.free = 16000;
        assert!(assess(hw, d).permitted);
    }
    #[test]
    fn auto_spill_is_charged_to_ram() {
        let (hw, mut d) = fixture();
        d.weights = 5120;
        assert!(assess(hw, d).permitted);
        d.placement = Placement::Gpu;
        assert!(!assess(hw, d).permitted);
        d.placement = Placement::Auto;
        d.weights = 8192;
        assert!(!assess(hw, d).permitted);
        d.weights = u64::MAX;
        assert!(!assess(hw, d).permitted);
    }

    #[test]
    fn hardware_advisor_classifies_enterprise_cpu_and_midrange_gpu() {
        let cpu_only = Hardware {
            ram: Memory::new(16384, 11000).unwrap(),
            gpu: None,
        };
        let adv_cpu = advise_hardware(cpu_only, 1536);
        assert_eq!(adv_cpu.tier, HardwareTier::EnterpriseCpuOnly);
        assert!(adv_cpu.capabilities.iter().any(|c| c.contains("8K")));
        assert!(adv_cpu.capabilities.iter().any(|c| c.contains("GGUF")));

        let mid_gpu = Hardware {
            ram: Memory::new(32768, 22000).unwrap(),
            gpu: Memory::new(12288, 11000),
        };
        let adv_mid = advise_hardware(mid_gpu, 1536);
        assert_eq!(adv_mid.tier, HardwareTier::MidrangeGpu);
        assert!(
            adv_mid
                .recommended_models
                .iter()
                .any(|m| m.contains("GGUF"))
        );
        assert!(
            adv_mid
                .recommended_models
                .iter()
                .any(|m| m.contains("Gemma 4 26B-A4B"))
        );
        assert!(adv_mid.capabilities.iter().any(|c| c.contains("MoE")));
    }

    #[test]
    fn auto_context_scales_down_on_low_ram_cpu_and_preserves_32k_on_12gb_gpu() {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(5u64.to_le_bytes());
        fn text(b: &mut Vec<u8>, s: &str) {
            b.extend((s.len() as u64).to_le_bytes());
            b.extend(s.as_bytes());
        }
        text(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        text(&mut b, "test");
        for (key, value) in [
            ("test.block_count", 32u32),
            ("test.attention.head_count", 32),
            ("test.attention.head_count_kv", 8),
            ("test.embedding_length", 4096),
        ] {
            text(&mut b, key);
            b.extend(4u32.to_le_bytes());
            b.extend(value.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("auto-ctx-{}.gguf", std::process::id()));
        std::fs::write(&path, &b).unwrap();
        let attn = weights::gguf(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        // 16 GB enterprise CPU-only laptop running a 5 GiB GGUF -> caps at <= 8192 instead of 32K.
        let laptop = Hardware {
            ram: Memory::new(16384, 10500).unwrap(),
            gpu: None,
        };
        let ctx_cpu = recommend_auto_context(
            laptop,
            5120,
            0,
            &attn,
            weights::CacheType::F16,
            0,
            false,
            1536,
        );
        assert!(
            ctx_cpu <= 8_192,
            "expected <= 8192 on 16 GB CPU laptop, got {ctx_cpu}"
        );
        assert!(ctx_cpu >= 2_048);

        // 12 GB RTX 3080 Ti + 32 GB RAM running a 7 GiB model -> comfortably gets 16K–32K.
        let desktop = Hardware {
            ram: Memory::new(32768, 22000).unwrap(),
            gpu: Memory::new(12288, 11000),
        };
        let ctx_gpu = recommend_auto_context(
            desktop,
            7168,
            0,
            &attn,
            weights::CacheType::Q8,
            99,
            false,
            1536,
        );
        assert!(
            ctx_gpu >= 16_384,
            "expected >= 16384 on 12 GB GPU desktop, got {ctx_gpu}"
        );
    }
}
