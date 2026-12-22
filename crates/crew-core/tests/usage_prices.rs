use crew_core::usage::{PriceTable, TokenCounts, Tool, dedupe_hash};

const TABLE: &str = r#"{
  "models": {
    "claude-opus-5": {"input": 5, "output": 25, "cacheRead": 0.5, "cacheWrite5m": 6.25, "cacheWrite1h": 10, "source": "test", "asOf": "2026-10-29"},
    "proxy-model": {"input": 5, "output": 25, "cacheRead": 0.5, "cacheWrite5m": 6.25, "cacheWrite1h": 10, "source": "test", "asOf": "2026-10-29", "proxyFor": "claude-opus-5"}
  }
}"#;

fn table() -> PriceTable {
    PriceTable::from_json(TABLE).unwrap()
}

fn tokens() -> TokenCounts {
    TokenCounts {
        input: 1_000_000,
        cache_read: 2_000_000,
        cache_write_5m: 1_000_000,
        cache_write_1h: 1_000_000,
        output: 100_000,
        reasoning: 0,
    }
}

#[test]
fn cost_is_priced_per_token_type() {
    let p = table().cost("claude-opus-5", &tokens()).unwrap();
    assert_eq!(p.input_micros, 5_000_000);
    assert_eq!(p.cache_read_micros, 1_000_000);
    assert_eq!(p.cache_write_micros, 16_250_000);
    assert_eq!(p.output_micros, 2_500_000);
    assert_eq!(p.total_micros(), 24_750_000);
    assert_eq!(p.savings_micros, 9_000_000);
    assert!(!p.approximate);
}

#[test]
fn a_dated_id_finds_its_base_price() {
    let t = table();
    let base = t.price("claude-opus-5").unwrap();
    assert_eq!(t.price("claude-opus-5-20261001"), Some(base));
    assert_eq!(t.price("claude-opus-5-5-preview"), None);
}

#[test]
fn an_unknown_model_has_no_cost() {
    assert_eq!(table().cost("mystery", &tokens()), None);
}

#[test]
fn a_proxy_row_is_approximate() {
    assert!(table().cost("proxy-model", &tokens()).unwrap().approximate);
}

#[test]
fn the_bundled_table_loads() {
    let t = PriceTable::bundled();
    assert!(t.price("claude-opus-5").is_some());
    assert!(t.price("gpt-5.6-sol").is_some());
    assert!(t.price("claude-opus-5-6").is_some());
    assert!(t.price("claude-sonnet-5-6").is_some());
}

#[test]
fn dedupe_hash_is_stable() {
    assert_eq!(
        dedupe_hash(Tool::Claude, "msg_1"),
        dedupe_hash(Tool::Claude, "msg_1")
    );
    assert_ne!(
        dedupe_hash(Tool::Claude, "msg_1"),
        dedupe_hash(Tool::Codex, "msg_1")
    );
    assert_eq!(dedupe_hash(Tool::Claude, "msg_1"), -3340960669985078828);
}

#[test]
fn the_models_in_use_have_a_price() {
    let t = PriceTable::bundled();
    for model in [
        "claude-fable-5-2",
        "claude-haiku-5-5",
        "claude-sonnet-5",
        "gpt-6.2-sol",
    ] {
        let cost = t.cost(model, &tokens()).map(|p| p.total_micros());
        assert!(cost.is_some_and(|c| c > 0), "{model}: {cost:?}");
    }
}
