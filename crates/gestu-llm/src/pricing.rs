/// Per-model token pricing table (USD per 1,000,000 tokens), ported from `ModelPricingCatalog.kt`.
///
/// Unknown custom models return `None` rather than a fabricated cost; on-device models
/// (`litert` / `.gguf` / `.litertlm` / `gemma-4-*`) return `Some(0.0)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPrice {
    pub input_per_million: f64,
    pub cached_input_per_million: f64,
    pub output_per_million: f64,
}

pub const GESTU_FREE_LABEL: &str = "Gestu Free";
pub const GESTU_PRO_LABEL: &str = "Gestu Pro";
pub const GESTU_ULTRA_LABEL: &str = "Gestu Ultra";

/// Looks up per-million-token pricing for `(service_id, model_id)`.
pub fn price_for(service_id: &str, model_id: &str) -> Option<ModelPrice> {
    let raw_m = model_id.trim().to_ascii_lowercase();
    let m = raw_m.strip_prefix("models/").unwrap_or(&raw_m);
    let p = service_id.trim().to_ascii_lowercase();

    if p == "litert"
        || m.ends_with(".gguf")
        || m.ends_with(".litertlm")
        || m.starts_with("gemma-4-")
        || m.starts_with("custom-")
    {
        return Some(ModelPrice {
            input_per_million: 0.0,
            cached_input_per_million: 0.0,
            output_per_million: 0.0,
        });
    }

    // Anthropic Claude families
    if m.contains("claude-opus") || m.contains("claude-3-opus") {
        return Some(ModelPrice {
            input_per_million: 15.0,
            cached_input_per_million: 1.50,
            output_per_million: 75.0,
        });
    }
    if m.contains("claude-sonnet")
        || m.contains("claude-3-5-sonnet")
        || m.contains("claude-3-7-sonnet")
    {
        return Some(ModelPrice {
            input_per_million: 3.0,
            cached_input_per_million: 0.30,
            output_per_million: 15.0,
        });
    }
    if m.contains("claude-haiku") || m.contains("claude-3-5-haiku") {
        return Some(ModelPrice {
            input_per_million: 0.80,
            cached_input_per_million: 0.08,
            output_per_million: 4.0,
        });
    }

    // DeepSeek families (2026 V4.1 Flash / V4 Pro + legacy V3/R1)
    if m.contains("deepseek-v4-pro")
        || m.contains("deepseek-v4.1-pro")
        || m.contains("deepseek-v4p1-pro")
    {
        return Some(ModelPrice {
            input_per_million: 0.66,
            cached_input_per_million: 0.022,
            output_per_million: 1.98,
        });
    }
    if m.contains("deepseek-flash")
        || m.contains("deepseek-v4.1-flash")
        || m.contains("deepseek-v4-1-flash")
        || m.contains("deepseek-v4p1-flash")
        || m.contains("deepseek-v4-flash")
        || m.starts_with("gestu-pro-flash")
        || m.starts_with("gestu-lite-flash")
        || m.starts_with("gestu-free-flash")
    {
        return Some(if p.contains("azure") {
            ModelPrice {
                input_per_million: 0.30,
                cached_input_per_million: 0.006,
                output_per_million: 1.20,
            }
        } else {
            ModelPrice {
                input_per_million: 0.15,
                cached_input_per_million: 0.003,
                output_per_million: 0.60,
            }
        });
    }
    if m.contains("deepseek-reasoner") || m.contains("deepseek-r1") {
        return Some(ModelPrice {
            input_per_million: 0.55,
            cached_input_per_million: 0.14,
            output_per_million: 2.19,
        });
    }
    if m.contains("deepseek") || p == "deepseek" {
        return Some(ModelPrice {
            input_per_million: 0.27,
            cached_input_per_million: 0.07,
            output_per_million: 1.10,
        });
    }

    // MiniMax families (M4 / M2.7 / M2.5)
    if m.contains("minimax-m4") {
        return Some(ModelPrice {
            input_per_million: 0.80,
            cached_input_per_million: 0.05,
            output_per_million: 3.10,
        });
    }
    if m.contains("minimax-m2.7") || m.contains("minimax-m2-7") {
        return Some(ModelPrice {
            input_per_million: 0.30,
            cached_input_per_million: 0.06,
            output_per_million: 1.20,
        });
    }
    if m.contains("minimax-m2.5") || m.contains("minimax-m2-5") {
        return Some(ModelPrice {
            input_per_million: 0.15,
            cached_input_per_million: 0.03,
            output_per_million: 1.20,
        });
    }

    // OpenAI families
    if m.contains("gpt-4o-mini") || m.contains("gpt-4.1-mini") || m.contains("gpt-4.1-nano") {
        return Some(ModelPrice {
            input_per_million: 0.15,
            cached_input_per_million: 0.075,
            output_per_million: 0.60,
        });
    }
    if m.contains("o3-mini") || m.contains("o4-mini") {
        return Some(ModelPrice {
            input_per_million: 1.10,
            cached_input_per_million: 0.55,
            output_per_million: 4.40,
        });
    }
    if m.contains("gpt-4o")
        || m.contains("gpt-4.1")
        || m.contains("gpt-5")
        || m.contains("gpt-6")
        || m.starts_with("o3")
    {
        return Some(ModelPrice {
            input_per_million: 2.50,
            cached_input_per_million: 1.25,
            output_per_million: 10.0,
        });
    }

    // Google Gemini families
    if m.contains("gemini") && m.contains("flash") {
        return Some(ModelPrice {
            input_per_million: 0.15,
            cached_input_per_million: 0.0375,
            output_per_million: 0.60,
        });
    }
    if m.contains("gemini") {
        return Some(ModelPrice {
            input_per_million: 1.25,
            cached_input_per_million: 0.3125,
            output_per_million: 5.0,
        });
    }

    if m.starts_with("gestu-ultra") {
        return Some(ModelPrice {
            input_per_million: 2.50,
            cached_input_per_million: 1.25,
            output_per_million: 10.0,
        });
    }

    // Meta Muse families (exact verified per-1M pricing as of Dec 2026)
    if m.contains("muse-ember-1.1") {
        return Some(ModelPrice {
            input_per_million: 0.07,
            cached_input_per_million: 0.002,
            output_per_million: 0.35,
        });
    }
    if m.contains("muse-ember") {
        return Some(ModelPrice {
            input_per_million: 0.10,
            cached_input_per_million: 0.004,
            output_per_million: 0.50,
        });
    }
    if m.contains("muse-spark") {
        return Some(ModelPrice {
            input_per_million: 1.25,
            cached_input_per_million: 0.15,
            output_per_million: 4.25,
        });
    }
    if m.contains("muse-wonder") {
        return Some(ModelPrice {
            input_per_million: 4.00,
            cached_input_per_million: 0.20,
            output_per_million: 20.00,
        });
    }
    if m.contains("muse-glimmer-1.5") {
        return Some(ModelPrice {
            input_per_million: 0.30,
            cached_input_per_million: 0.04,
            output_per_million: 1.20,
        });
    }
    if m.contains("muse-glimmer-30b") || m.contains("muse-glimmer") {
        return Some(ModelPrice {
            input_per_million: 0.13,
            cached_input_per_million: 0.02,
            output_per_million: 0.90,
        });
    }

    // Z.ai / GLM families
    if m.contains("glm-") || p == "zai" {
        return Some(ModelPrice {
            input_per_million: 0.50,
            cached_input_per_million: 0.10,
            output_per_million: 1.50,
        });
    }

    None
}

/// Ratio of uncached input price to cached input price (`input / cached_input`).
///
/// Higher values (e.g. `50.0` on DeepSeek V4.1 Flash, `35.0` on Muse Ember 1.1, `16.0` on
/// MiniMax M4) mean prefix cache breaks are disproportionately expensive and compaction should
/// avoid premature cache invalidation. Returns `1.0` when unknown, free/local, or uncached.
pub fn cache_discount_ratio(service_id: &str, model_id: &str) -> f64 {
    let Some(price) = price_for(service_id, model_id) else {
        return 1.0;
    };
    if price.input_per_million <= 0.0 || price.cached_input_per_million <= 0.0 {
        return 1.0;
    }
    (price.input_per_million / price.cached_input_per_million).max(1.0)
}

/// Estimates the USD cost of a turn, accounting for prompt cache hits when reported.
pub fn estimate_cost_usd(
    service_id: &str,
    model_id: &str,
    input_tokens: i64,
    output_tokens: i64,
    cache_hit_tokens: i64,
) -> Option<f64> {
    let price = price_for(service_id, model_id)?;
    if price.input_per_million == 0.0 && price.output_per_million == 0.0 {
        return Some(0.0);
    }
    let total_input = input_tokens.max(0);
    let cached = cache_hit_tokens.max(0).min(total_input);
    let uncached = total_input.saturating_sub(cached);
    let input_cost = ((cached as f64) * price.cached_input_per_million
        + (uncached as f64) * price.input_per_million)
        / 1_000_000.0;
    let output_cost = ((output_tokens.max(0) as f64) * price.output_per_million) / 1_000_000.0;
    Some((input_cost + output_cost).max(0.0))
}

/// Estimates how much USD prompt caching saved compared to uncached input pricing.
pub fn estimate_cache_savings_usd(service_id: &str, model_id: &str, cache_hit_tokens: i64) -> f64 {
    if cache_hit_tokens <= 0 {
        return 0.0;
    }
    let Some(price) = price_for(service_id, model_id) else {
        return 0.0;
    };
    let delta = (price.input_per_million - price.cached_input_per_million).max(0.0);
    ((cache_hit_tokens as f64) * delta) / 1_000_000.0
}

/// Formats a USD cost compactly for telemetry pills (e.g. `$0.00`, `<$0.0001`, `~$0.0014`, `~$0.042`, `$1.25`).
pub fn format_cost_usd(cost_usd: f64) -> String {
    if cost_usd <= 0.0 {
        return "$0.00".to_string();
    }
    if cost_usd < 0.0001 {
        return "<$0.0001".to_string();
    }
    if cost_usd < 0.01 {
        format!("~${cost_usd:.4}")
    } else if cost_usd < 1.0 {
        format!("~${cost_usd:.3}")
    } else {
        format!("${cost_usd:.2}")
    }
}

/// Brand-safe display name for usage statistics and telemetry pills.
pub fn display_model_name(service_id: &str, model_id: &str) -> String {
    let trimmed = model_id.trim();
    let stripped = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    let lower = stripped.to_ascii_lowercase();
    if lower == "gestu free" || lower.starts_with("gestu-free") {
        GESTU_FREE_LABEL.to_string()
    } else if lower == "gestu ultra" || lower.starts_with("gestu-ultra") {
        GESTU_ULTRA_LABEL.to_string()
    } else if lower == "gestu pro" || lower.starts_with("gestu-pro") {
        GESTU_PRO_LABEL.to_string()
    } else if !stripped.is_empty() {
        stripped.to_string()
    } else {
        service_id.trim().to_string()
    }
}

/// Compact human-readable model badge for per-turn telemetry capsules (at most 24 chars).
pub fn short_model_label(service_id: &str, model_id: &str) -> String {
    let raw = display_model_name(service_id, model_id);
    if raw.chars().count() <= 24 {
        raw
    } else {
        let prefix: String = raw.chars().take(23).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_costs_across_providers_and_cache_hits() {
        // Local GGUF is always $0.00.
        assert_eq!(
            estimate_cost_usd("litert", "custom-qwen3-8b", 10_000, 1_000, 5_000),
            Some(0.0)
        );
        assert_eq!(
            estimate_cost_usd("openai-compatible", "model.gguf", 1_000, 500, 0),
            Some(0.0)
        );

        // Claude Sonnet: $3/M uncached, $0.30/M cached, $15/M output.
        // 1M input (500k cached, 500k uncached) + 100k output = 0.15 + 1.50 + 1.50 = $3.15.
        let sonnet = estimate_cost_usd(
            "anthropic",
            "claude-sonnet-5-5",
            1_000_000,
            100_000,
            500_000,
        )
        .expect("sonnet price");
        assert!((sonnet - 3.15).abs() < 1e-6);

        let savings = estimate_cache_savings_usd("anthropic", "claude-sonnet-5-5", 500_000);
        assert!((savings - 1.35).abs() < 1e-6);

        // DeepSeek V4.1 Flash: $0.15/M uncached input, $0.003/M cached, $0.60/M output.
        let ds = estimate_cost_usd("deepseek", "deepseek-flash", 1_000_000, 1_000_000, 0).unwrap();
        assert!((ds - 0.75).abs() < 1e-6);
        assert!((cache_discount_ratio("deepseek", "deepseek-flash") - 50.0).abs() < 1e-6);

        // Unknown custom model returns None.
        assert_eq!(
            estimate_cost_usd("openai-compatible", "my-mystery-model", 1_000, 500, 0),
            None
        );

        // Formatting & brand-safe labels.
        assert_eq!(format_cost_usd(0.0), "$0.00");
        assert_eq!(format_cost_usd(0.00001), "<$0.0001");
        assert_eq!(format_cost_usd(0.0014), "~$0.0014");
        assert_eq!(format_cost_usd(0.042), "~$0.042");
        assert_eq!(format_cost_usd(1.25), "$1.25");
        assert_eq!(display_model_name("meta", "gestu-free-flash"), "Gestu Free");
        assert_eq!(display_model_name("meta", "gestu-pro-flash"), "Gestu Pro");
        assert_eq!(display_model_name("meta", "gestu-ultra"), "Gestu Ultra");
        assert_eq!(
            price_for("meta", "gestu-ultra"),
            price_for("openai", "gpt-6-astra")
        );
        assert_eq!(
            short_model_label("openai", "very-long-model-name-that-exceeds-24-chars")
                .chars()
                .count(),
            24
        );
    }

    #[test]
    fn meta_muse_family_pricing_matches_verified_rates() {
        assert_eq!(
            price_for("meta", "muse-ember-1.1"),
            Some(ModelPrice {
                input_per_million: 0.07,
                cached_input_per_million: 0.002,
                output_per_million: 0.35,
            })
        );
        assert_eq!(
            price_for("openrouter", "meta/muse-ember-1.1"),
            price_for("meta", "muse-ember-1.1")
        );
        assert_eq!(
            price_for("meta", "muse-ember-1.0"),
            Some(ModelPrice {
                input_per_million: 0.10,
                cached_input_per_million: 0.004,
                output_per_million: 0.50,
            })
        );
        assert_eq!(
            price_for("openrouter", "meta/muse-ember"),
            price_for("meta", "muse-ember-1.0")
        );
        for (svc, model) in [
            ("meta", "muse-spark-1.3"),
            ("openrouter", "meta/muse-spark-open"),
            ("fireworksai", "accounts/fireworks/models/muse-spark-open"),
        ] {
            assert_eq!(
                price_for(svc, model),
                Some(ModelPrice {
                    input_per_million: 1.25,
                    cached_input_per_million: 0.15,
                    output_per_million: 4.25,
                }),
                "{svc}/{model}"
            );
        }
        assert_eq!(
            price_for("meta", "muse-wonder-1.0"),
            Some(ModelPrice {
                input_per_million: 4.00,
                cached_input_per_million: 0.20,
                output_per_million: 20.00,
            })
        );
        assert_eq!(
            price_for("openrouter", "meta/muse-glimmer-1.5"),
            Some(ModelPrice {
                input_per_million: 0.30,
                cached_input_per_million: 0.04,
                output_per_million: 1.20,
            })
        );
        assert_eq!(
            price_for("deepinfra", "meta-models/Muse-Glimmer-1.5-30B"),
            price_for("openrouter", "meta/muse-glimmer-1.5")
        );
        assert_eq!(
            price_for("openrouter", "meta/muse-glimmer-30b"),
            Some(ModelPrice {
                input_per_million: 0.13,
                cached_input_per_million: 0.02,
                output_per_million: 0.90,
            })
        );
        // Local GGUF Glimmer 1.5 remains $0.00.
        assert_eq!(
            estimate_cost_usd(
                "litert",
                "Muse-Glimmer-1.5-30B-Q4_K_M.gguf",
                100_000,
                2_000,
                50_000
            ),
            Some(0.0)
        );
    }

    #[test]
    fn deepseek_v4_1_flash_1214_and_1017_pricing_match_across_providers() {
        let expected = Some(ModelPrice {
            input_per_million: 0.15,
            cached_input_per_million: 0.003,
            output_per_million: 0.60,
        });
        for (svc, model) in [
            ("deepseek", "deepseek-flash"),
            ("openrouter", "deepseek/deepseek-v4.1-flash-1214"),
            ("openrouter", "deepseek/deepseek-v4.1-flash-1017"),
            ("fireworksai", "accounts/fireworks/models/deepseek-v4p1-flash-1214"),
            ("fireworksai", "accounts/fireworks/models/deepseek-v4p1-flash-1017"),
            ("together", "deepseek-ai/DeepSeek-V4.1-Flash-1214"),
            ("together", "deepseek-ai/DeepSeek-V4.1-Flash-1214-fast"),
            ("together", "deepseek-ai/DeepSeek-V4.1-Flash-1017"),
            ("meta", "gestu-free-flash"),
            ("meta", "gestu-lite-flash"),
            ("meta", "gestu-pro-flash"),
        ] {
            assert_eq!(price_for(svc, model), expected, "{svc}/{model}");
        }
        assert_eq!(
            price_for("azure", "deepseek-v4.1-flash-1214"),
            Some(ModelPrice {
                input_per_million: 0.30,
                cached_input_per_million: 0.006,
                output_per_million: 1.20,
            })
        );
        assert_eq!(
            price_for("deepseek", "deepseek-v4-pro"),
            Some(ModelPrice {
                input_per_million: 0.66,
                cached_input_per_million: 0.022,
                output_per_million: 1.98,
            })
        );
        assert_eq!(
            price_for("minimax", "minimax-m4"),
            Some(ModelPrice {
                input_per_million: 0.80,
                cached_input_per_million: 0.05,
                output_per_million: 3.10,
            })
        );
    }
}
