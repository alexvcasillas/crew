use crew_core::usage::{TokenCounts, parse_claude_line};

const FIXTURE: &str = include_str!("fixtures/usage/claude-session.jsonl");

fn line(model: &str, usage: &str) -> String {
    format!(
        r#"{{"type":"assistant","requestId":"req_9","sessionId":"s","timestamp":"2026-10-20T09:00:01Z","message":{{"id":"msg_9","model":"{model}","usage":{usage}}}}}"#
    )
}

#[test]
fn the_fixture_yields_two_distinct_messages() {
    let lines: Vec<&str> = FIXTURE.lines().collect();
    assert_eq!(parse_claude_line(lines[0].as_bytes()), None);
    assert_eq!(parse_claude_line(lines[3].as_bytes()), None);
    let a = parse_claude_line(lines[1].as_bytes()).unwrap();
    let b = parse_claude_line(lines[2].as_bytes()).unwrap();
    assert_eq!(a.key, "msg_0001");
    assert_eq!(b.key, "msg_0001");
    assert_eq!(a.model, "claude-opus-4-1");
    assert_eq!(a.session, "sess-0001");
    assert_eq!(a.at_ms, 1_792_486_801_250);
    assert_eq!(
        a.tokens,
        TokenCounts {
            input: 6,
            cache_read: 3400,
            cache_write_5m: 1200,
            cache_write_1h: 0,
            output: 45,
            reasoning: 20,
        }
    );
    let last = parse_claude_line(lines[4].as_bytes()).unwrap();
    assert_eq!(
        last.tokens,
        TokenCounts {
            input: 3,
            cache_read: 100,
            cache_write_5m: 2000,
            cache_write_1h: 3000,
            output: 10,
            reasoning: 0,
        }
    );
}

#[test]
fn a_synthetic_message_is_skipped() {
    let l = line("<synthetic>", r#"{"input_tokens":5,"output_tokens":5}"#);
    assert_eq!(parse_claude_line(l.as_bytes()), None);
}

#[test]
fn a_line_with_no_tokens_is_skipped() {
    let l = line(
        "claude-opus-5",
        r#"{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0}"#,
    );
    assert_eq!(parse_claude_line(l.as_bytes()), None);
}

#[test]
fn a_line_without_message_id_falls_back_to_request_id() {
    let l = line(
        "claude-opus-5",
        r#"{"input_tokens":5,"cache_creation_input_tokens":7,"output_tokens":5}"#,
    )
    .replace(r#""id":"msg_9","#, "");
    let e = parse_claude_line(l.as_bytes()).unwrap();
    assert_eq!(e.key, "req_9");
    assert_eq!(e.tokens.cache_write_5m, 7);
}

#[test]
fn a_line_with_a_bad_timestamp_is_skipped() {
    let l = line("claude-opus-5", r#"{"input_tokens":5,"output_tokens":5}"#)
        .replace("2026-10-20T09:00:01Z", "yesterday");
    assert_eq!(parse_claude_line(l.as_bytes()), None);
}

#[test]
fn huge_token_counts_never_panic() {
    let l = line(
        "claude-opus-5",
        r#"{"input_tokens":18446744073709551615,"cache_read_input_tokens":18446744073709551615,"output_tokens":1}"#,
    );
    let _ = parse_claude_line(l.as_bytes());
    let mut t = TokenCounts {
        input: u64::MAX,
        ..TokenCounts::default()
    };
    t.add(&t.clone());
    assert_eq!(t.input, u64::MAX);
}
