use gestu_llm::catalog::{model_supports_images, service_by_id};
use gestu_llm::engine::{FULL_ACCESS_MAX_TOOL_ITERATIONS, MAX_TOOL_ITERATIONS};
use gestu_llm::pricing::{ModelPrice, price_for};
use gestu_llm::stream::{
    FREE_MONTHLY_INPUT_TOKENS, FREE_MONTHLY_OUTPUT_TOKENS, FREE_THINKING_INPUT_CAP_TOKENS,
    FREE_THINKING_OUTPUT_CAP_TOKENS, LITE_MONTHLY_INPUT_TOKENS, LITE_MONTHLY_OUTPUT_TOKENS,
    PRO_MONTHLY_INCLUDED_TOKENS, PRO_MONTHLY_INPUT_TOKENS, PRO_MONTHLY_OUTPUT_TOKENS,
};
use serde_json::Value;

fn load_contract() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../parity-contract.json"
    )))
    .expect("parity-contract.json parses")
}

fn assert_price_matches(service_id: &str, model_id: &str, expected: &Value) {
    let actual = price_for(service_id, model_id)
        .unwrap_or_else(|| panic!("missing price for ({service_id}, {model_id})"));
    let want = ModelPrice {
        input_per_million: expected["input"].as_f64().unwrap(),
        cached_input_per_million: expected["cached_input"].as_f64().unwrap(),
        output_per_million: expected["output"].as_f64().unwrap(),
    };
    assert!(
        (actual.input_per_million - want.input_per_million).abs() < 1e-9
            && (actual.cached_input_per_million - want.cached_input_per_million).abs() < 1e-9
            && (actual.output_per_million - want.output_per_million).abs() < 1e-9,
        "price mismatch for ({service_id}, {model_id}): actual={actual:?} expected={want:?}"
    );
}

#[test]
fn windows_matches_shared_parity_contract() {
    let c = load_contract();

    // 1. Pricing
    let p = &c["pricing_per_million_usd"];
    for m in p["deepseek_v4_1_flash"]["sample_models"]
        .as_array()
        .unwrap()
    {
        assert_price_matches("deepseek", m.as_str().unwrap(), &p["deepseek_v4_1_flash"]);
    }
    assert_price_matches(
        "azure",
        "deepseek-v4.1-flash-1214",
        &p["deepseek_v4_1_flash_azure"],
    );
    for m in p["deepseek_v4_pro"]["sample_models"].as_array().unwrap() {
        assert_price_matches("deepseek", m.as_str().unwrap(), &p["deepseek_v4_pro"]);
    }
    assert_price_matches("deepseek", "deepseek-reasoner", &p["deepseek_reasoner"]);
    assert_price_matches("deepseek", "deepseek-chat", &p["deepseek_legacy"]);
    assert_price_matches("minimax", "minimax-m4", &p["minimax_m4"]);
    assert_price_matches("minimax", "minimax-m2.7", &p["minimax_m2_7"]);
    assert_price_matches("minimax", "minimax-m2.5", &p["minimax_m2_5"]);
    for m in p["openai_frontier"]["sample_models"].as_array().unwrap() {
        assert_price_matches("openai", m.as_str().unwrap(), &p["openai_frontier"]);
    }
    assert_price_matches("meta", "muse-ember-1.1", &p["muse_ember_1_1"]);
    assert_price_matches("meta", "muse-ember-1.0", &p["muse_ember_1_0"]);
    assert_price_matches("meta", "muse-spark-1.3", &p["muse_spark"]);
    assert_price_matches("meta", "muse-wonder-1.0", &p["muse_wonder"]);
    assert_price_matches("meta", "muse-glimmer-1.5", &p["muse_glimmer_1_5"]);
    assert_price_matches("openrouter", "meta/muse-glimmer-30b", &p["muse_glimmer_30b"]);
    assert_price_matches("anthropic", "claude-opus-4-6", &p["claude_opus"]);
    assert_price_matches("anthropic", "claude-sonnet-4-5", &p["claude_sonnet"]);
    assert_price_matches("anthropic", "claude-haiku-4-5", &p["claude_haiku"]);
    assert_price_matches("gemini", "gemini-2.5-flash", &p["gemini_flash"]);
    assert_price_matches("gemini", "gemini-2.5-pro", &p["gemini_pro"]);
    assert_price_matches("zai", "glm-5.3", &p["glm"]);

    // 2. Provider defaults and wire flags
    let providers = &c["providers"];
    let ds = service_by_id("deepseek");
    assert_eq!(
        ds.default_model,
        providers["deepseek"]["default_model"].as_str()
    );
    assert_eq!(
        ds.reasoning_summaries,
        providers["deepseek"]["reasoning_summaries"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        ds.reasoning_off_effort,
        providers["deepseek"]["reasoning_off_effort"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        ds.accepts_reasoning_effort,
        providers["deepseek"]["accepts_reasoning_effort"]
            .as_bool()
            .unwrap()
    );

    let fw = service_by_id("fireworksai");
    assert_eq!(
        fw.default_model,
        providers["fireworksai"]["default_model"].as_str()
    );

    let tg = service_by_id("together");
    for required in providers["together"]["required_responses_models"]
        .as_array()
        .unwrap()
    {
        let id = required.as_str().unwrap();
        assert!(
            tg.responses_models.contains(&id),
            "together missing responses model {id}"
        );
    }

    let meta = service_by_id("meta");
    for required in providers["meta"]["required_default_models"]
        .as_array()
        .unwrap()
    {
        let id = required.as_str().unwrap();
        assert!(
            meta.default_models.iter().any(|m| m.id == id),
            "meta missing default model {id}"
        );
    }

    let openrouter = service_by_id("openrouter");
    assert_eq!(
        openrouter.accepts_reasoning_effort,
        providers["openrouter"]["accepts_reasoning_effort"]
            .as_bool()
            .unwrap()
    );

    // 3. Quotas & iteration caps
    let q = &c["quotas_and_limits"];
    assert_eq!(
        FREE_MONTHLY_OUTPUT_TOKENS,
        q["free_monthly_output_tokens_client_fallback"]
            .as_i64()
            .unwrap()
    );
    assert_eq!(
        FREE_MONTHLY_INPUT_TOKENS,
        q["free_monthly_input_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        FREE_THINKING_INPUT_CAP_TOKENS,
        q["free_thinking_input_cap_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        FREE_THINKING_OUTPUT_CAP_TOKENS,
        q["free_thinking_output_cap_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        LITE_MONTHLY_OUTPUT_TOKENS,
        q["lite_monthly_output_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        LITE_MONTHLY_INPUT_TOKENS,
        q["lite_monthly_input_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        PRO_MONTHLY_OUTPUT_TOKENS,
        q["pro_monthly_output_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        PRO_MONTHLY_INCLUDED_TOKENS,
        q["pro_monthly_output_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        PRO_MONTHLY_INPUT_TOKENS,
        q["pro_monthly_input_tokens"].as_i64().unwrap()
    );
    assert_eq!(
        MAX_TOOL_ITERATIONS as i64,
        q["standard_max_tool_iterations"].as_i64().unwrap()
    );
    assert_eq!(
        FULL_ACCESS_MAX_TOOL_ITERATIONS as i64,
        q["full_access_max_tool_iterations"].as_i64().unwrap()
    );

    // 4. Text-only vision filtering
    for m in c["text_only_image_models"].as_array().unwrap() {
        let id = m.as_str().unwrap();
        assert!(
            !model_supports_images(id),
            "{id} must be treated as text-only"
        );
        assert!(
            !model_supports_images(&format!("zai/{id}")),
            "zai/{id} must be treated as text-only"
        );
    }
    for prefix in c["deepseek_vision_prefixes"].as_array().unwrap() {
        let pfx = prefix.as_str().unwrap();
        assert!(
            model_supports_images(&format!("{pfx}-1214")),
            "{pfx}-1214 must support images"
        );
    }
    assert!(model_supports_images("glm-4.6v"));
}
