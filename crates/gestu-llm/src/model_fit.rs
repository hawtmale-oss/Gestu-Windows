//! Shared policy for the Settings preview and every managed local process start.
use crate::local_llama::{DEFAULT_GPU_LAYERS, KvCacheQuant, LlamaLaunchConfig, LocalLlamaEngine};
use crate::local_models::{
    LocalModelFormat, find_sibling_basalt_pack, parse_safetensors_config,
    requires_basalt_delegation,
};
use gestu_model_fit::{
    Demand, Hardware, HardwareAdvisor, MIB, Placement, Plan, advise_hardware, assess, hardware,
    recommend_auto_context,
    weights::{self, CacheType},
};
use std::path::{Path, PathBuf};

// Serialize measurement through readiness, even across independent engine instances.
// Never acquire this before delegating to another runner.
pub(crate) static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn on_worker<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("Model check failed ({e})."))?
}

struct Gguf {
    weights: u64,
    projector: u64,
    attention: weights::Attention,
}

pub(crate) struct AdaptedGgufLaunch {
    pub plan: Plan,
    pub context_tokens: u32,
    pub moe_cpu_layers: i32,
    pub note: Option<String>,
}

impl Gguf {
    /// Estimated resident (VRAM + RAM) weight footprint in MiB. Architectures with lazy NVMe
    /// per-layer embeddings (`qwen4exp` PLE) keep the ~38% n-gram table memory-mapped on NVMe via
    /// `--lazy-mode auto --load-mode none` rather than resident in VRAM/RAM.
    fn resident_weights_mib(&self) -> u64 {
        if self.attention.has_lazy_ple {
            self.weights.saturating_mul(62).div_ceil(100)
        } else {
            self.weights
        }
    }

    fn resolve_cache_type(cfg: &LlamaLaunchConfig, layers: i32, optimized: bool) -> CacheType {
        match (optimized && layers != 0, cfg.kv_cache_quant) {
            (true, KvCacheQuant::Q8_0) => CacheType::Q8,
            (true, KvCacheQuant::Q4_0) => CacheType::Q4,
            _ => CacheType::F16,
        }
    }

    fn adapt(
        &self,
        hw: Hardware,
        cfg: &LlamaLaunchConfig,
        layers: i32,
        optimized: bool,
    ) -> Result<AdaptedGgufLaunch, String> {
        let cache = Self::resolve_cache_type(cfg, layers, optimized);
        let resident_weights = self.resident_weights_mib();
        let mut notes: Vec<String> = Vec::new();

        // 1. Auto context scaling when Context Window is set to Auto (`ctx_size == 0`).
        //    Explicit user presets (`auto_context == false`) are NEVER overridden.
        let context_tokens = if cfg.auto_context {
            let ctx = recommend_auto_context(
                hw,
                resident_weights,
                self.projector,
                &self.attention,
                cache,
                layers,
                optimized && cfg.kv_cache_in_ram,
                cfg.vram_headroom_mb as u64,
            );
            notes.push(format!("auto ctx={ctx}"));
            ctx
        } else {
            cfg.context_tokens
        };

        // 2. Auto MoE CPU offload (`-ncmoe` / `-cmoe`) when MoE Offload is set to Auto (`0`)
        //    and a sparse MoE GGUF exceeds usable GPU VRAM. Dense models, `qwen4exp` lazy-PLE
        //    models (which use native `-fit on --lazy-mode auto`), and explicit user values
        //    are NEVER overridden.
        let moe_cpu_layers = if cfg.moe_cpu_layers == 0
            && layers != 0
            && optimized
            && self.attention.is_moe()
            && !self.attention.has_lazy_ple
        {
            if let Some(gpu) = hw.gpu {
                let reserve = (cfg.vram_headroom_mb as u64).max(gestu_model_fit::MIN_GPU_RESERVE);
                let budget_mib = gpu.free.saturating_sub(reserve);
                let kv_mib = if cfg.kv_cache_in_ram {
                    0
                } else {
                    self.attention.kv_mib(context_tokens, cache)
                };
                let rec = self.attention.recommended_moe_cpu_layers(
                    resident_weights,
                    kv_mib,
                    self.projector,
                    budget_mib,
                );
                if rec < 0 {
                    notes.push(format!(
                        "auto MoE offload=-cmoe ({} experts)",
                        self.attention.expert_count
                    ));
                } else if rec > 0 {
                    notes.push(format!(
                        "auto MoE offload=-ncmoe {rec} ({} experts)",
                        self.attention.expert_count
                    ));
                }
                rec
            } else {
                0
            }
        } else {
            if cfg.moe_cpu_layers == 0 && layers != 0 && optimized && self.attention.has_lazy_ple {
                notes.push("3-tier lazy NVMe PLE + native -fit".to_string());
            }
            cfg.moe_cpu_layers
        };

        let mut eff = cfg.clone();
        eff.context_tokens = context_tokens;
        eff.moe_cpu_layers = moe_cpu_layers;
        let plan = self.plan(hw, &eff, layers, optimized)?;
        let note =
            (!notes.is_empty()).then(|| format!("Auto-adapted launch: {}", notes.join(" · ")));
        Ok(AdaptedGgufLaunch {
            plan,
            context_tokens,
            moe_cpu_layers,
            note,
        })
    }

    fn preview(&self, hw: Hardware, cfg: &LlamaLaunchConfig, layers: i32) -> Result<Plan, String> {
        let adapted = self.adapt(hw, cfg, layers, true)?;
        let mut plan = adapted.plan;
        if let Some(note) = adapted.note {
            plan.explanation.push_str(&format!("\n{note}"));
        }
        if !plan.permitted {
            // Only suggest a smaller selectable preset that passes the same checks.
            let mut trial = cfg.clone();
            trial.auto_context = false;
            for &(n, _) in crate::local_llama::CONTEXT_PRESETS.iter().rev() {
                let tokens = n as u32;
                if tokens == 0 || tokens >= adapted.context_tokens {
                    continue;
                }
                trial.context_tokens = tokens;
                if self.plan(hw, &trial, layers, true)?.permitted {
                    plan.explanation.push_str(&format!(
                        "\nTry {tokens} tokens in Settings → Local AI to fit this snapshot."
                    ));
                    break;
                }
            }
        }
        Ok(plan)
    }

    fn inspect(model: &Path, projector: Option<&Path>) -> Result<Self, String> {
        Ok(Self {
            weights: weights::size_mib(model)?,
            projector: projector.map(weights::size_mib).transpose()?.unwrap_or(0),
            attention: weights::gguf(model)?,
        })
    }

    fn plan(
        &self,
        hw: Hardware,
        cfg: &LlamaLaunchConfig,
        layers: i32,
        optimized: bool,
    ) -> Result<Plan, String> {
        let cache = match (optimized && layers != 0, cfg.kv_cache_quant) {
            (true, KvCacheQuant::Q8_0) => CacheType::Q8,
            (true, KvCacheQuant::Q4_0) => CacheType::Q4,
            _ => CacheType::F16,
        };
        let placement = if layers == 0 {
            Placement::Cpu
        } else if optimized
            && !cfg.kv_cache_in_ram
            && layers == DEFAULT_GPU_LAYERS
            && cfg.vram_headroom_mb > 0
        {
            Placement::Auto
        } else if layers as u64 <= self.attention.layers {
            Placement::Partial
        } else {
            Placement::Gpu
        };
        let prompt_cache = if optimized {
            cfg.ram_cache_mb as u64
        } else {
            crate::local_llama::DEFAULT_RAM_CACHE_MB.into()
        };
        let mut plan = assess(
            hw,
            Demand {
                weights: self.resident_weights_mib(),
                projector: self.projector,
                kv: self.attention.kv_mib(cfg.context_tokens, cache),
                kv_in_ram: optimized && cfg.kv_cache_in_ram,
                prompt_cache,
                gpu_reserve: cfg.vram_headroom_mb as u64,
                placement,
            },
        );
        plan.explanation
            .push_str(&format!(" · {} tokens", cfg.context_tokens));
        if !cfg.extra_args.is_empty() {
            plan.explanation
                .push_str(" (custom runner arguments present; estimate is advisory)");
        }
        Ok(plan)
    }
}

#[cfg(test)]
pub(crate) async fn check_gguf(
    path: PathBuf,
    projector: Option<PathBuf>,
    cfg: LlamaLaunchConfig,
    layers: i32,
    optimized: bool,
) -> Result<Plan, String> {
    on_worker(move || {
        let model = Gguf::inspect(&path, projector.as_deref())?;
        model.plan(hardware::detect(layers != 0)?, &cfg, layers, optimized)
    })
    .await
}

pub(crate) async fn adapt_gguf_launch(
    path: PathBuf,
    projector: Option<PathBuf>,
    cfg: LlamaLaunchConfig,
    layers: i32,
    optimized: bool,
) -> Result<AdaptedGgufLaunch, String> {
    on_worker(move || {
        let model = Gguf::inspect(&path, projector.as_deref())?;
        model.adapt(hardware::detect(layers != 0)?, &cfg, layers, optimized)
    })
    .await
}

pub(crate) struct RunnerPlan {
    pub plan: Plan,
    #[cfg(test)]
    pub vram_bytes: Option<u64>,
}
fn runner_plan(weight_mib: u64, mut hw: Hardware, budget: Option<u64>) -> RunnerPlan {
    if let (Some(gpu), Some(limit)) = (&mut hw.gpu, budget) {
        gpu.free = gpu.free.min(limit);
    }
    let plan = assess(
        hw,
        Demand {
            weights: weight_mib,
            projector: 0,
            kv: 0,
            kv_in_ram: false,
            prompt_cache: 0,
            gpu_reserve: 0,
            placement: Placement::Runner,
        },
    );
    RunnerPlan {
        #[cfg(test)]
        vram_bytes: hw.gpu.map(|g| g.free.saturating_mul(MIB)),
        plan,
    }
}
fn inspect_runner(path: &Path, budget: Option<u64>) -> Result<RunnerPlan, String> {
    Ok(runner_plan(
        weights::size_mib(path)?,
        hardware::detect(true)?,
        budget,
    ))
}
/// Best-effort advisory inspection for Basalt/SafeTensors runners. Never blocks a launch
/// when memory heuristics or GPU telemetry disagree with the user's setup.
pub(crate) async fn inspect_runner_advisory(
    path: PathBuf,
    budget: Option<u64>,
) -> (u64, Option<u64>, Option<String>) {
    on_worker(move || {
        let weight_mib = weights::size_mib(&path).unwrap_or(0);
        let weight_bytes = weight_mib.saturating_mul(MIB);
        let hw = hardware::detect(true).ok();
        let vram_bytes = hw.and_then(|h| {
            h.gpu.map(|g| {
                let eff = budget.map_or(g.free, |b| g.free.min(b));
                eff.saturating_mul(MIB)
            })
        });
        let note = hw.map(|h| runner_plan(weight_mib, h, budget).plan.explanation);
        Ok((weight_bytes, vram_bytes, note))
    })
    .await
    .unwrap_or((0, None, None))
}

#[cfg(test)]
pub(crate) async fn check_runner(path: PathBuf, budget: Option<u64>) -> Result<RunnerPlan, String> {
    on_worker(move || {
        let result = inspect_runner(&path, budget)?;
        tracing::info!("{}", result.plan.explanation);
        Ok(result)
    })
    .await
}

impl LocalLlamaEngine {
    /// Conservative pre-download estimate. The normal GGUF check uses actual
    /// model metadata and the configured context before launching the runner.
    pub async fn download_fit(&self, bytes: u64) -> Result<(bool, String), String> {
        on_worker(move || {
            let hw = hardware::detect(false)?;
            let weights = bytes.div_ceil(MIB);
            let plan = assess(
                hw,
                Demand {
                    weights,
                    projector: 0,
                    kv: 1024,
                    kv_in_ram: true,
                    prompt_cache: 0,
                    gpu_reserve: 0,
                    placement: Placement::Cpu,
                },
            );
            Ok((plan.permitted, plan.explanation))
        })
        .await
    }

    pub async fn memory_snapshot(&self) -> Result<String, String> {
        let reserve = self.effective_launch_config().vram_headroom_mb;
        on_worker(move || Ok(hardware::detect(true)?.summary(reserve.into()))).await
    }

    pub async fn hardware_advisor(&self) -> Result<HardwareAdvisor, String> {
        let reserve = self.effective_launch_config().vram_headroom_mb;
        on_worker(move || Ok(advise_hardware(hardware::detect(true)?, reserve.into()))).await
    }

    /// A point-in-time snapshot. Never starts, unloads or reconfigures a runner.
    pub async fn check_fit(&self, path: PathBuf) -> Result<String, String> {
        let cfg = self.effective_launch_config();
        if !cfg.external_server_url.is_empty() {
            return Ok(
                "External server selected. Gestu does not manage memory on that server.".into(),
            );
        }
        let budget = self.safetensors_engine().config().vram_budget_mb;
        let search_dirs = self.runner_search_dirs();
        on_worker(move || {
            match LocalModelFormat::detect_from_path(&path).ok_or("Local model not found.")? {
                LocalModelFormat::Gguf => {
                    let projector = cfg
                        .vision_projector_enabled
                        .then(|| crate::local_llama::find_mmproj_file(&path))
                        .flatten();
                    let model = Gguf::inspect(&path, projector.as_deref())?;
                    if crate::local_llama::find_llama_server_executable(
                        Some(&cfg.server_executable_path),
                        Some(&path),
                        &search_dirs,
                    )
                    .is_some_and(|exe| crate::local_llama::is_bundled_cpu_runner(&exe))
                    {
                        let cpu = model.preview(hardware::detect(false)?, &cfg, 0)?;
                        return Ok(format!("Bundled CPU engine · {}", cpu.explanation));
                    }
                    let hw = hardware::detect(cfg.gpu_layers != 0)?;
                    let plan = model.preview(hw, &cfg, cfg.gpu_layers)?;
                    if !plan.permitted && cfg.gpu_layers != 0 && cfg.cpu_fallback {
                        let cpu = model.preview(hw, &cfg, 0)?;
                        return Ok(format!(
                            "{}\nCPU fallback · {}",
                            plan.explanation, cpu.explanation
                        ));
                    }
                    Ok(plan.explanation)
                }
                LocalModelFormat::Basalt => Ok(inspect_runner(&path, None)?.plan.explanation),
                LocalModelFormat::SafeTensors => {
                    let meta =
                        parse_safetensors_config(&path.join("config.json")).unwrap_or_default();
                    if requires_basalt_delegation(&meta) {
                        let pack = find_sibling_basalt_pack(&path)
                            .ok_or("This architecture needs a sibling Basalt pack.")?;
                        return Ok(format!(
                            "Basalt pack · {}",
                            inspect_runner(&pack, None)?.plan.explanation
                        ));
                    }
                    Ok(inspect_runner(&path, budget)?.plan.explanation)
                }
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_model_fit::Memory;
    fn hardware() -> Hardware {
        Hardware {
            ram: Memory::new(16384, 12000).unwrap(),
            gpu: Memory::new(12288, 10240),
        }
    }
    #[test]
    fn model_fit_runner_budget_can_only_reduce_available_vram() {
        assert!(runner_plan(4096, hardware(), None).plan.permitted);
        assert!(!runner_plan(4096, hardware(), Some(4096)).plan.permitted);
        assert_eq!(
            runner_plan(1024, hardware(), Some(12288)).vram_bytes,
            Some(10240 * MIB)
        );
        let mut hw = hardware();
        hw.gpu = None;
        assert!(!runner_plan(1024, hw, Some(12288)).plan.permitted);
    }

    #[tokio::test]
    async fn model_fit_missing_files_cannot_start() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(check_runner(path.clone(), None).await.is_err());
        assert!(
            check_gguf(path, None, LlamaLaunchConfig::default(), 0, true)
                .await
                .is_err()
        );
    }

    #[test]
    fn model_fit_recommends_an_available_preset_without_mutating_settings() {
        // Metadata only, no tensors. 16 layers of grouped-query attention.
        let mut header = b"GGUF".to_vec();
        header.extend(3u32.to_le_bytes());
        header.extend(1u64.to_le_bytes());
        header.extend(5u64.to_le_bytes());
        fn field(b: &mut Vec<u8>, s: &str) {
            b.extend((s.len() as u64).to_le_bytes());
            b.extend(s.as_bytes());
        }
        field(&mut header, "general.architecture");
        header.extend(8u32.to_le_bytes());
        field(&mut header, "test");
        for (key, value) in [
            ("test.block_count", 16u32),
            ("test.attention.head_count", 16),
            ("test.attention.head_count_kv", 4),
            ("test.embedding_length", 2048),
        ] {
            field(&mut header, key);
            header.extend(4u32.to_le_bytes());
            header.extend(value.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("{}.gguf", uuid::Uuid::new_v4()));
        std::fs::write(&path, header).unwrap();
        let model = Gguf::inspect(&path, None).unwrap();
        std::fs::remove_file(path).unwrap();
        let mut hw = hardware();
        hw.ram.free = 7500;
        let mut cfg = LlamaLaunchConfig {
            context_tokens: 131072,
            ..Default::default()
        };
        let cpu = model.preview(hw, &cfg, 0).unwrap();
        assert!(!cpu.permitted);
        assert!(
            cpu.explanation.contains("Try 65536 tokens"),
            "{}",
            cpu.explanation
        );
        assert_eq!(cfg.context_tokens, 131072);
        assert!(model.plan(hw, &cfg, 99, true).unwrap().permitted);
        assert!(model.plan(hw, &cfg, 99, false).is_ok());
        cfg.extra_args = vec!["--ctx-size".into(), "131072".into()];
        let custom_plan = model.plan(hw, &cfg, 99, true).unwrap();
        assert!(custom_plan.explanation.contains("custom runner arguments"));
    }

    #[tokio::test]
    async fn model_fit_bad_header_warns_advisory_and_allows_launch_attempt() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let model = dir.join("tiny.gguf");
        let exe = dir.join("llama-server.exe");
        std::fs::write(&model, b"GGUF").unwrap();
        std::fs::write(&exe, b"inert test file").unwrap();
        let cfg = LlamaLaunchConfig {
            server_executable_path: exe.to_string_lossy().into_owned(),
            models_dir: Some(dir.clone()),
            reuse_existing_server: false,
            ..Default::default()
        };
        let engine = LocalLlamaEngine::new(reqwest::Client::new(), cfg);
        assert!(
            engine
                .check_fit(model.clone())
                .await
                .unwrap_err()
                .contains("GGUF")
        );
        // Launch is no longer hard-blocked by model_fit before trying the runner.
        let _ = engine.ensure_started(model.to_str().unwrap(), None).await;
        let logs = engine.snapshot_logs(50);
        assert!(!logs.iter().any(|l| l.text.contains("Local start blocked")));
        assert!(logs.iter().any(|l| l.text.starts_with("launch:")));
        std::fs::remove_file(model).unwrap();
        std::fs::remove_file(exe).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn model_fit_advisory_never_blocks_dedicated_runners_before_spawn() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let pack = dir.join("tiny.basalt");
        std::fs::write(&pack, []).unwrap();
        let (bytes, _vram, _note) = inspect_runner_advisory(pack.clone(), None).await;
        assert_eq!(bytes, 0);
        std::fs::remove_file(pack).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn model_fit_external_server_does_not_require_a_local_file() {
        let cfg = LlamaLaunchConfig {
            external_server_url: "http://127.0.0.1:12345".into(),
            ..Default::default()
        };
        let engine = LocalLlamaEngine::new(reqwest::Client::new(), cfg);
        assert!(
            engine
                .check_fit(PathBuf::new())
                .await
                .unwrap()
                .contains("External server")
        );
    }

    #[test]
    fn adapt_auto_scales_context_and_moe_offload_without_overriding_explicit_choices() {
        let mut header = b"GGUF".to_vec();
        header.extend(3u32.to_le_bytes());
        header.extend(1u64.to_le_bytes());
        header.extend(7u64.to_le_bytes());
        fn field(b: &mut Vec<u8>, s: &str) {
            b.extend((s.len() as u64).to_le_bytes());
            b.extend(s.as_bytes());
        }
        field(&mut header, "general.architecture");
        header.extend(8u32.to_le_bytes());
        field(&mut header, "qwen3moe");
        for (key, value) in [
            ("qwen3moe.block_count", 48u32),
            ("qwen3moe.attention.head_count", 32),
            ("qwen3moe.attention.head_count_kv", 4),
            ("qwen3moe.embedding_length", 2048),
            ("qwen3moe.expert_count", 128),
            ("qwen3moe.expert_used_count", 8),
        ] {
            field(&mut header, key);
            header.extend(4u32.to_le_bytes());
            header.extend(value.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("moe-adapt-{}.gguf", uuid::Uuid::new_v4()));
        std::fs::write(&path, header).unwrap();
        let mut model = Gguf::inspect(&path, None).unwrap();
        std::fs::remove_file(&path).unwrap();
        model.weights = 18_432; // 18 GiB sparse MoE weights

        // 1) Enterprise CPU-only 16 GB laptop + Auto context -> scales down to <= 8192 and leaves moe_cpu_layers = 0.
        let laptop = Hardware {
            ram: Memory::new(16384, 11000).unwrap(),
            gpu: None,
        };
        let auto_cfg = LlamaLaunchConfig {
            context_tokens: 0,
            ..Default::default()
        }
        .normalized();
        assert!(auto_cfg.auto_context);
        let cpu_adapted = model.adapt(laptop, &auto_cfg, 0, true).unwrap();
        assert!(cpu_adapted.context_tokens <= 8_192);
        assert_eq!(cpu_adapted.moe_cpu_layers, 0);

        // 2) 12 GB RTX 3080 Ti + 32 GB RAM + Auto MoE offload -> computes partial -ncmoe N (1..=48) automatically.
        let desktop = Hardware {
            ram: Memory::new(32768, 22000).unwrap(),
            gpu: Memory::new(12288, 10800),
        };
        let gpu_adapted = model.adapt(desktop, &auto_cfg, 99, true).unwrap();
        assert!(
            gpu_adapted.moe_cpu_layers > 0 && gpu_adapted.moe_cpu_layers < 48,
            "expected partial -ncmoe offload on 12 GB card, got {}",
            gpu_adapted.moe_cpu_layers
        );

        // 3) Explicit user settings (ctx=131072, moe_cpu_layers=12) are NEVER overridden ("allow user error").
        let explicit_cfg = LlamaLaunchConfig {
            context_tokens: 131_072,
            moe_cpu_layers: 12,
            ..Default::default()
        }
        .normalized();
        assert!(!explicit_cfg.auto_context);
        let explicit_adapted = model.adapt(desktop, &explicit_cfg, 99, true).unwrap();
        assert_eq!(explicit_adapted.context_tokens, 131_072);
        assert_eq!(explicit_adapted.moe_cpu_layers, 12);
    }

    #[test]
    fn adapt_qwen4exp_preserves_native_fit_and_accounts_for_lazy_nvme_ple() {
        let mut header = b"GGUF".to_vec();
        header.extend(3u32.to_le_bytes());
        header.extend(1u64.to_le_bytes());
        header.extend(10u64.to_le_bytes());
        fn field(b: &mut Vec<u8>, s: &str) {
            b.extend((s.len() as u64).to_le_bytes());
            b.extend(s.as_bytes());
        }
        field(&mut header, "general.architecture");
        header.extend(8u32.to_le_bytes());
        field(&mut header, "qwen4exp");
        for (key, value) in [
            ("qwen4exp.block_count", 40u32),
            ("qwen4exp.attention.head_count", 16),
            ("qwen4exp.attention.head_count_kv", 2),
            ("qwen4exp.embedding_length", 2048),
            ("qwen4exp.attention.key_length", 256),
            ("qwen4exp.attention.value_length", 256),
            ("qwen4exp.expert_count", 256),
            ("qwen4exp.expert_used_count", 8),
            ("qwen4exp.full_attention_interval", 4),
        ] {
            field(&mut header, key);
            header.extend(4u32.to_le_bytes());
            header.extend(value.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("qwen4-adapt-{}.gguf", uuid::Uuid::new_v4()));
        std::fs::write(&path, header).unwrap();
        let mut model = Gguf::inspect(&path, None).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(model.attention.has_lazy_ple);
        model.weights = 34_335; // 33.53 GiB on disk (~20.4 GiB resident + ~13.1 GiB lazy NVMe PLE)

        let desktop = Hardware {
            ram: Memory::new(32768, 24000).unwrap(),
            gpu: Memory::new(12288, 11000),
        };
        let auto_cfg = LlamaLaunchConfig {
            context_tokens: 0,
            ..Default::default()
        }
        .normalized();
        let adapted = model.adapt(desktop, &auto_cfg, 99, true).unwrap();
        assert_eq!(
            adapted.moe_cpu_layers, 0,
            "qwen4exp must stay on native -fit on"
        );
        assert_eq!(adapted.context_tokens, 32_768);
        assert!(
            adapted
                .note
                .as_deref()
                .unwrap_or("")
                .contains("3-tier lazy NVMe PLE")
        );
    }
}
