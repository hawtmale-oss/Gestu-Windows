//! Inspect file lengths and bounded GGUF metadata without mapping tensor data.
use crate::MIB;
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

fn parts(path: &Path) -> Option<(&str, u32, u32, &str)> {
    let (stem, ext) = path.file_name()?.to_str()?.rsplit_once('.')?;
    let (left, total) = stem.rsplit_once("-of-")?;
    let (base, index) = left.rsplit_once('-')?;
    if index.len() != 5 || total.len() != 5 {
        return None;
    }
    Some((base, index.parse().ok()?, total.parse().ok()?, ext))
}

fn bytes(path: &Path) -> Result<u64, String> {
    let m = fs::metadata(path).map_err(|e| format!("Cannot read {} ({e}).", path.display()))?;
    if !m.is_file() || m.len() == 0 {
        return Err(format!("Missing or empty model file {}.", path.display()));
    }
    Ok(m.len())
}

fn file_set(path: &Path) -> Result<u64, String> {
    let Some((base, index, count, ext)) = parts(path) else {
        return bytes(path);
    };
    if index != 1 || !(1..=512).contains(&count) {
        return Err("Select the first shard of a complete model (up to 512 parts).".into());
    }
    (1..=count).try_fold(0u64, |sum, i| {
        let part = path.with_file_name(format!("{base}-{i:05}-of-{count:05}.{ext}"));
        sum.checked_add(bytes(&part)?)
            .ok_or_else(|| "Invalid total shard size.".to_string())
    })
}

pub fn size_mib(path: &Path) -> Result<u64, String> {
    let size = if path.is_dir() {
        let mut size = 0u64;
        let mut count = 0;
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let p = entry.map_err(|e| e.to_string())?.path();
            if !p
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("safetensors"))
            {
                continue;
            }
            count += 1;
            if count > 512 {
                return Err("Too many SafeTensors files to inspect.".into());
            }
            if let Some((base, index, total, ext)) = parts(&p) {
                if index == 0
                    || index > total
                    || total > 512
                    || !p
                        .with_file_name(format!("{base}-00001-of-{total:05}.{ext}"))
                        .is_file()
                {
                    return Err("Incomplete SafeTensors shard set.".into());
                }
                if index != 1 {
                    continue;
                }
            }
            size = size
                .checked_add(file_set(&p)?)
                .ok_or("Invalid total weight size.")?;
        }
        size
    } else {
        file_set(path)?
    };
    if size == 0 {
        return Err("No readable weights found.".into());
    }
    Ok(size.div_ceil(MIB))
}

#[derive(Debug, Clone, Copy)]
pub enum CacheType {
    F16,
    Q8,
    Q4,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported or invalid GGUF metadata",
    )
}
fn number<const N: usize>(r: &mut impl Read) -> io::Result<u64> {
    let mut buf = [0; 8];
    r.read_exact(&mut buf[..N])?;
    Ok(u64::from_le_bytes(buf))
}
fn string(r: &mut impl Read) -> io::Result<String> {
    let n = number::<8>(r)?;
    if n > 1024 {
        return Err(invalid());
    }
    let mut bytes = vec![0; n as usize];
    r.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| invalid())
}
fn skip(r: &mut impl BufRead, mut n: u64) -> io::Result<()> {
    while n > 0 {
        let len = n.min(r.fill_buf()?.len() as u64);
        if len == 0 {
            return Err(invalid());
        }
        r.consume(len as usize);
        n -= len;
    }
    Ok(())
}
fn skip_values(r: &mut impl BufRead, kind: u64, n: u64) -> io::Result<()> {
    if n > 16 * MIB {
        return Err(invalid());
    }
    let width = match kind {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        8 => {
            if n > 1_000_000 {
                return Err(invalid());
            }
            for _ in 0..n {
                let len = number::<8>(r)?;
                skip(r, len)?;
            }
            return Ok(());
        }
        _ => return Err(invalid()),
    };
    skip(r, n * width)
}

#[derive(Debug, Clone, Copy)]
pub struct Attention {
    pub layers: u64,
    heads: u64,
    key: u64,
    value: u64,
    /// Number of routed experts per layer (`{arch}.expert_count`), or `0` for dense models.
    pub expert_count: u64,
    /// Number of active experts per token (`{arch}.expert_used_count`), or `0` for dense models.
    pub expert_used_count: u64,
    /// Interval between full-attention layers for hybrid SSM/attention models (`1` = every layer).
    pub full_attention_interval: u64,
    /// True when the GGUF carries lazy NVMe-mappable per-layer embeddings (e.g. `qwen4exp` PLE),
    /// where `llama.cpp` manages 3-tier VRAM + RAM + lazy NVMe placement via `-fit on --lazy-mode auto`.
    pub has_lazy_ple: bool,
}
impl Attention {
    pub fn is_moe(&self) -> bool {
        self.expert_count > 1
    }

    pub fn kv_layers(&self) -> u64 {
        if self.full_attention_interval > 1 {
            self.layers.div_ceil(self.full_attention_interval)
        } else {
            self.layers
        }
    }

    pub fn kv_mib(&self, context: u32, cache: CacheType) -> u64 {
        // Per 32 values, including block scales. Pad each head independently.
        let block_bytes = match cache {
            CacheType::F16 => 64,
            CacheType::Q8 => 34,
            CacheType::Q4 => 18,
        };
        let blocks = self.key.div_ceil(32) + self.value.div_ceil(32);
        (context as u64)
            .next_multiple_of(256)
            .saturating_mul(blocks)
            .saturating_mul(block_bytes)
            .saturating_mul(self.heads)
            .saturating_mul(self.kv_layers())
            .div_ceil(MIB)
    }

    /// Computes automatic `llama.cpp` MoE CPU expert offload (`0` = all in VRAM, `-1` = `-cmoe`
    /// all experts in RAM, `1..=layers` = `-ncmoe N` first N layers' experts in RAM) when a
    /// sparse MoE overflows usable VRAM. Always returns `0` for dense models.
    pub fn recommended_moe_cpu_layers(
        &self,
        weights_mib: u64,
        kv_mib: u64,
        projector_mib: u64,
        gpu_budget_mib: u64,
    ) -> i32 {
        if !self.is_moe() || self.layers == 0 || weights_mib == 0 {
            return 0;
        }
        let fixed_gpu_mib = kv_mib.saturating_add(projector_mib).saturating_add(1024);
        if weights_mib.saturating_add(fixed_gpu_mib) <= gpu_budget_mib {
            return 0;
        }
        // Dense/shared tensors (embeddings, attention, routers, shared experts, lm_head) typically
        // account for ~20% of an MoE GGUF; keep those on GPU and spill routed experts as needed.
        let dense_share_mib = (weights_mib / 5).max(512).min(weights_mib);
        let expert_pool_mib = weights_mib.saturating_sub(dense_share_mib).max(1);
        let avail_for_experts =
            gpu_budget_mib.saturating_sub(fixed_gpu_mib.saturating_add(dense_share_mib));
        let per_layer_expert_mib = expert_pool_mib.div_ceil(self.layers);
        if avail_for_experts < per_layer_expert_mib {
            return -1;
        }
        let gpu_expert_layers = (avail_for_experts / per_layer_expert_mib).min(self.layers);
        let spill_layers = self.layers.saturating_sub(gpu_expert_layers);
        if spill_layers == 0 {
            0
        } else if spill_layers >= self.layers {
            -1
        } else {
            spill_layers.min(256) as i32
        }
    }
}

fn attention(r: &mut impl BufRead, shards: u32) -> io::Result<Attention> {
    let mut magic = [0; 4];
    r.read_exact(&mut magic)?;
    if &magic != b"GGUF" || !matches!(number::<4>(r)?, 2 | 3) || number::<8>(r)? == 0 {
        return Err(invalid());
    }
    let count = number::<8>(r)?;
    if count > 4096 {
        return Err(invalid());
    }
    let mut fields = HashMap::new();
    let mut arch = String::new();
    for _ in 0..count {
        let key = string(r)?;
        let kind = number::<4>(r)?;
        let value = match kind {
            0 => number::<1>(r)?,
            2 => number::<2>(r)?,
            4 => number::<4>(r)?,
            10 => number::<8>(r)?,
            8 if key == "general.architecture" => {
                arch = string(r)?;
                continue;
            }
            9 => {
                let elem = number::<4>(r)?;
                let n = number::<8>(r)?;
                skip_values(r, elem, n)?;
                continue;
            }
            _ => {
                skip_values(r, kind, 1)?;
                continue;
            }
        };
        if fields.insert(key, value).is_some() {
            return Err(invalid());
        }
    }
    if arch.is_empty()
        || fields.get("split.count").copied().unwrap_or(1) != u64::from(shards)
        || fields.get("split.no").copied().unwrap_or(0) != 0
    {
        return Err(invalid());
    }
    let field = |suffix: &str| fields.get(&format!("{arch}.{suffix}")).copied();
    let layers = field("block_count").ok_or_else(invalid)?;
    let heads = field("attention.head_count").ok_or_else(invalid)?;
    let kv = field("attention.head_count_kv").unwrap_or(heads);
    let width = field("embedding_length").and_then(|d| d.checked_div(heads));
    let key = field("attention.key_length")
        .or(width)
        .ok_or_else(invalid)?;
    let value = field("attention.value_length")
        .or(width)
        .ok_or_else(invalid)?;
    if kv > heads
        || [layers, heads, kv, key, value]
            .iter()
            .any(|v| !(1..=65536).contains(v))
    {
        return Err(invalid());
    }
    let expert_count = field("expert_count").unwrap_or(0);
    let expert_used_count = field("expert_used_count").unwrap_or(0);
    let full_attention_interval = field("full_attention_interval").unwrap_or(1).max(1);
    let has_lazy_ple = arch.eq_ignore_ascii_case("qwen4exp")
        || field("ple.ngram_size").is_some()
        || field("embedding_length_per_layer_input").is_some();
    Ok(Attention {
        layers,
        heads: kv,
        key,
        value,
        expert_count,
        expert_used_count,
        full_attention_interval,
        has_lazy_ple,
    })
}

pub fn gguf(path: &Path) -> Result<Attention, String> {
    let f = fs::File::open(path).map_err(|e| e.to_string())?;
    let shards = parts(path).map_or(1, |p| p.2);
    attention(&mut BufReader::new(f).take(64 * MIB), shards).map_err(|e| {
        format!("Cannot estimate context memory ({e}). Check the GGUF header and shards.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn text(b: &mut Vec<u8>, s: &str) {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    }
    fn header() -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(6u64.to_le_bytes());
        text(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        text(&mut b, "test");
        text(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        text(&mut b, "test");
        for (key, value) in [
            ("test.block_count", 16u32),
            ("test.attention.head_count", 16),
            ("test.attention.head_count_kv", 4),
            ("test.embedding_length", 2048),
        ] {
            text(&mut b, key);
            b.extend(4u32.to_le_bytes());
            b.extend(value.to_le_bytes());
        }
        b
    }
    #[test]
    fn grouped_query_and_block_scale_accounting() {
        let b = header();
        let m = attention(&mut b.as_slice(), 1).unwrap();
        assert!(!m.is_moe());
        assert_eq!(m.recommended_moe_cpu_layers(20_000, 1024, 0, 10_000), 0);
        assert_eq!(m.kv_mib(4096, CacheType::F16), 128);
        assert_eq!(m.kv_mib(4096, CacheType::Q8), 68);
        assert_eq!(m.kv_mib(8192, CacheType::Q4), 72);
    }

    #[test]
    fn parses_moe_experts_and_hybrid_full_attention_interval() {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(8u64.to_le_bytes());
        text(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        text(&mut b, "qwen35moe");
        for (key, value) in [
            ("qwen35moe.block_count", 40u32),
            ("qwen35moe.attention.head_count", 16),
            ("qwen35moe.attention.head_count_kv", 4),
            ("qwen35moe.embedding_length", 2048),
            ("qwen35moe.expert_count", 128),
            ("qwen35moe.expert_used_count", 8),
            ("qwen35moe.full_attention_interval", 4),
        ] {
            text(&mut b, key);
            b.extend(4u32.to_le_bytes());
            b.extend(value.to_le_bytes());
        }
        let m = attention(&mut b.as_slice(), 1).unwrap();
        assert!(m.is_moe());
        assert!(!m.has_lazy_ple);
        assert_eq!(m.expert_count, 128);
        assert_eq!(m.expert_used_count, 8);
        assert_eq!(m.kv_layers(), 10);
        // Fits on 24 GB GPU -> no CPU expert spill needed.
        assert_eq!(m.recommended_moe_cpu_layers(20_000, 512, 0, 22_000), 0);
        // On 12 GB GPU (~9.5 GiB budget) with 20 GiB MoE -> partial -ncmoe spill.
        let spill = m.recommended_moe_cpu_layers(20_000, 512, 0, 9_500);
        assert!(
            (20..=36).contains(&spill),
            "unexpected partial spill: {spill}"
        );
        // On 4 GB GPU (~2.5 GiB budget) -> full -cmoe (-1).
        assert_eq!(m.recommended_moe_cpu_layers(20_000, 512, 0, 2_500), -1);
    }
    #[test]
    fn bad_headers_and_shard_count_rejected() {
        let mut b = header();
        assert!(attention(&mut b.as_slice(), 2).is_err());
        for i in 0..b.len() {
            assert!(attention(&mut &b[..i], 1).is_err());
        }
        b[24..32].fill(255);
        assert!(attention(&mut b.as_slice(), 1).is_err());
    }
    #[test]
    fn incomplete_shards_do_not_look_like_small_models() {
        let dir = std::env::temp_dir().join(format!("gestu-shards-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for ext in ["gguf", "safetensors"] {
            let a = dir.join(format!("tiny-00001-of-00002.{ext}"));
            let b = dir.join(format!("tiny-00002-of-00002.{ext}"));
            fs::write(&a, [1]).unwrap();
            assert!(size_mib(&a).is_err());
            fs::write(&b, [2]).unwrap();
            assert!(size_mib(&b).is_err());
            assert_eq!(size_mib(&a).unwrap(), 1);
            if ext == "safetensors" {
                assert_eq!(size_mib(&dir).unwrap(), 1);
            }
            fs::remove_file(a).unwrap();
            fs::remove_file(b).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
