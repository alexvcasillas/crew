use crew_core::usage::{CodexParser, TokenCounts, UsageEvent};

const FIXTURE: &str = include_str!("fixtures/usage/codex-rollout.jsonl");

fn all_events() -> Vec<UsageEvent> {
    let mut p = CodexParser::new();
    FIXTURE
        .lines()
        .filter_map(|l| p.consume(l.as_bytes()))
        .collect()
}

fn t(input: u64, cache_read: u64, cache_write_5m: u64, output: u64, reasoning: u64) -> TokenCounts {
    TokenCounts {
        input,
        cache_read,
        cache_write_5m,
        cache_write_1h: 0,
        output,
        reasoning,
    }
}

#[test]
fn records_take_the_model_of_the_latest_turn() {
    let events = all_events();
    let models: Vec<&str> = events.iter().map(|e| e.model.as_str()).collect();
    let keys: Vec<&str> = events.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        models,
        ["gpt-5.6-sol", "gpt-5.6-sol", "gpt-5.6-sol", "gpt-6.1-sol"]
    );
    assert_eq!(keys, ["resp_0", "resp_1", "resp_1", "resp_2"]);
}

#[test]
fn uncached_input_is_input_minus_cached() {
    let events = all_events();
    assert_eq!(events[0].tokens, t(8713, 7680, 0, 179, 16));
    assert_eq!(events[1].tokens, t(2056, 16256, 0, 272, 14));
    assert_eq!(events[3].tokens, t(8822, 18176, 0, 403, 111));
}

#[test]
fn the_session_comes_from_the_record() {
    for e in all_events() {
        assert_eq!(e.session, "00000000-0000-0000-0000-000000000007");
    }
}

#[test]
fn token_count_and_broken_lines_give_nothing() {
    let mut p = CodexParser::new();
    for l in FIXTURE.lines() {
        if l.contains("\"token_count\"") || !l.ends_with('}') {
            assert_eq!(p.consume(l.as_bytes()), None, "{l}");
        } else {
            p.consume(l.as_bytes());
        }
    }
    assert_eq!(p.consume(b"{nope"), None);
}

#[test]
fn context_survives_a_restart() {
    let lines: Vec<&str> = FIXTURE.lines().collect();
    let second_turn = lines
        .iter()
        .rposition(|l| l.contains("\"turn_context\""))
        .unwrap();
    let mut p = CodexParser::new();
    for l in &lines[..=second_turn] {
        p.consume(l.as_bytes());
    }
    let ctx = p.context();
    let mut restored = CodexParser::restore(&ctx);
    let e = restored.consume(lines[second_turn + 1].as_bytes()).unwrap();
    assert_eq!(e.key, "resp_2");
    assert_eq!(e.model, "gpt-6.1-sol");
    assert_eq!(
        CodexParser::restore("garbage").context(),
        CodexParser::new().context()
    );
}
