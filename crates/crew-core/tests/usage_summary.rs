use std::time::{Duration, Instant};

use chrono::{NaiveDate, TimeZone};
use chrono_tz::Tz;
use crew_core::store::{FileStat, Store, UsageChunk};
use crew_core::usage::{PriceTable, TokenCounts, Tool, UsageEvent, UsageQuery, UsageSummary};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

const PRICES: &str = r#"{"models": {
  "claude-opus-5": {"input": 5, "output": 25, "cacheRead": 0.5, "cacheWrite5m": 6.25, "cacheWrite1h": 10},
  "gpt-5.6-sol": {"input": 4, "output": 20, "cacheRead": 0.4, "cacheWrite5m": 4, "cacheWrite1h": 4}
}}"#;

struct Fixture {
    store: Store,
    prices: PriceTable,
    next: u64,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            store: Store::open_in_memory().unwrap(),
            prices: PriceTable::from_json(PRICES).unwrap(),
            next: 0,
        }
    }

    fn put(&mut self, tool: Tool, session: &str, model: &str, at_ms: i64, tokens: TokenCounts) {
        self.next += 1;
        let file = self
            .store
            .usage_sync_file(&FileStat {
                tool,
                path: format!("/{}.jsonl", tool.as_str()),
                inode: 1,
                size: u64::MAX >> 2,
                mtime_ms: 0,
            })
            .unwrap();
        self.store
            .usage_apply(&UsageChunk {
                file_id: file.id,
                offset: self.next,
                context: String::new(),
                events: vec![UsageEvent {
                    tool,
                    model: model.into(),
                    session: session.into(),
                    key: format!("k{}", self.next),
                    at_ms,
                    tokens,
                }],
            })
            .unwrap();
    }

    fn summary(&self, day_starts_ms: Vec<i64>, until_ms: i64) -> UsageSummary {
        self.store
            .usage_summary(
                &UsageQuery {
                    day_starts_ms,
                    until_ms,
                },
                &self.prices,
            )
            .unwrap()
    }
}

fn input(n: u64) -> TokenCounts {
    TokenCounts {
        input: n,
        ..TokenCounts::default()
    }
}

const T0: i64 = 1_790_000_000_000 / DAY_MS * DAY_MS;

fn utc_days(n: i64) -> (Vec<i64>, i64) {
    ((0..n).map(|i| T0 + i * DAY_MS).collect(), T0 + n * DAY_MS)
}

fn midnights(tz: Tz, from: NaiveDate, n: u64) -> (Vec<i64>, i64) {
    let at = |d: NaiveDate| {
        tz.from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
            .unwrap()
            .timestamp_millis()
    };
    let days: Vec<NaiveDate> = from.iter_days().take(n as usize + 1).collect();
    (
        days[..n as usize].iter().map(|d| at(*d)).collect(),
        at(days[n as usize]),
    )
}

#[test]
fn totals_cover_both_tools_and_every_token_type() {
    let mut f = Fixture::new();
    let claude = TokenCounts {
        input: 1_000_000,
        cache_read: 2_000_000,
        cache_write_5m: 1_000_000,
        cache_write_1h: 1_000_000,
        output: 100_000,
        reasoning: 0,
    };
    f.put(Tool::Claude, "s1", "claude-opus-5", T0 + HOUR_MS, claude);
    f.put(
        Tool::Codex,
        "c1",
        "gpt-5.6-sol",
        T0 + HOUR_MS,
        input(1_000_000),
    );
    let (days, until) = utc_days(1);
    let s = f.summary(days, until);
    assert_eq!(s.totals.cost_micros, 28_750_000);
    assert_eq!(s.totals.savings_micros, 9_000_000);
    assert_eq!(s.tools.len(), 2);
    assert_eq!(s.tools[0].tool, Tool::Claude);
    assert_eq!(s.tools[0].cost_micros, 24_750_000);
    assert_eq!(s.tools[1].tool, Tool::Codex);
    assert_eq!(s.tools[1].cost_micros, 4_000_000);
    let c = &s.cost_by_type;
    assert_eq!(c.input_micros, 9_000_000);
    assert_eq!(c.cache_read_micros, 1_000_000);
    assert_eq!(c.cache_write_micros, 16_250_000);
    assert_eq!(c.output_micros, 2_500_000);
    assert_eq!(
        c.input_micros + c.cache_read_micros + c.cache_write_micros + c.output_micros,
        s.totals.cost_micros
    );
    assert_eq!(s.totals.tokens.processed(), 5_100_000 + 1_000_000);
    assert_eq!(s.days[0].claude.cost_micros, 24_750_000);
    assert_eq!(s.days[0].codex.cost_micros, 4_000_000);
    assert_eq!(s.days[0].savings.cost_micros, 9_000_000);
    assert_eq!(s.days[0].savings.tokens, 2_000_000);
}

#[test]
fn days_come_from_the_local_midnights_given() {
    let mut f = Fixture::new();
    f.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 23 * HOUR_MS,
        input(1),
    );
    f.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + DAY_MS + HOUR_MS / 2,
        input(2),
    );
    f.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 2 * DAY_MS + 12 * HOUR_MS,
        input(4),
    );
    let (days, until) = utc_days(3);
    let s = f.summary(days, until);
    let tokens: Vec<u64> = s.days.iter().map(|d| d.claude.tokens).collect();
    assert_eq!(tokens, [1, 2, 4]);
    assert_eq!(s.days[1].start_ms, T0 + DAY_MS);
    assert!(s.days.iter().all(|d| d.sessions == 1));
}

fn last_hour_of_each_day(f: &mut Fixture, days: &[i64], until: i64) {
    let ends: Vec<i64> = days[1..].iter().copied().chain([until]).collect();
    for end in ends {
        f.put(
            Tool::Claude,
            "s",
            "claude-opus-5",
            end - HOUR_MS,
            input(1_000),
        );
    }
}

#[test]
fn a_23_hour_day_and_a_25_hour_day_are_whole_days() {
    let madrid: Tz = "Europe/Madrid".parse().unwrap();
    for from in [
        NaiveDate::from_ymd_opt(2026, 3, 28).unwrap(),
        NaiveDate::from_ymd_opt(2026, 10, 24).unwrap(),
    ] {
        let mut f = Fixture::new();
        let (days, until) = midnights(madrid, from, 3);
        last_hour_of_each_day(&mut f, &days, until);
        let s = f.summary(days.clone(), until);
        assert_eq!(s.days.len(), 3);
        for d in &s.days {
            assert_eq!(d.claude.tokens, 1_000, "{from}");
        }
        let day_cost: u64 = s.days.iter().map(|d| d.claude.cost_micros).sum();
        assert_eq!(day_cost, s.totals.cost_micros);
        assert_eq!(s.totals.tokens.input, 3_000);
    }
}

#[test]
fn a_half_hour_zone_gives_the_same_totals() {
    let kolkata: Tz = "Asia/Kolkata".parse().unwrap();
    let from = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
    let (k_days, k_until) = midnights(kolkata, from, 4);
    let (u_days, u_until) = midnights(chrono_tz::UTC, from, 3);
    let mut f = Fixture::new();
    for h in [0, 5, 6, 18, 19, 30, 47, 60] {
        f.put(
            Tool::Claude,
            "s",
            "claude-opus-5",
            u_days[0] + h * HOUR_MS,
            input(10 + h as u64),
        );
    }
    let k = f.summary(k_days.clone(), k_until);
    let u = f.summary(u_days, u_until);
    assert_eq!(k.totals, u.totals);
    let k_sum: u64 = k.days.iter().map(|d| d.claude.tokens).sum();
    assert_eq!(k_sum, k.totals.tokens.processed());
    // The 18:00 UTC hour starts before Kolkata's 18:30 UTC midnight, so it stays in day 0.
    assert_eq!(k.days[0].claude.tokens, 10 + 15 + 16 + 28);
    assert_eq!(k.days[1].claude.tokens, 29 + 40);
}

#[test]
fn an_unpriced_model_keeps_tokens_and_adds_no_cost() {
    let mut f = Fixture::new();
    f.put(Tool::Claude, "s", "claude-opus-5", T0, input(1_000_000));
    f.put(Tool::Claude, "s", "mystery", T0, input(5_000));
    let (days, until) = utc_days(1);
    let s = f.summary(days, until);
    let mystery = s.models.iter().find(|m| m.model == "mystery").unwrap();
    assert_eq!(mystery.cost_micros, None);
    assert_eq!(mystery.tokens.input, 5_000);
    assert_eq!(s.unpriced, ["mystery"]);
    assert_eq!(s.totals.tokens.input, 1_005_000);
    assert_eq!(s.totals.cost_micros, 5_000_000);
    assert_eq!(s.models[0].model, "claude-opus-5");
}

#[test]
fn sessions_are_distinct_per_tool_and_range() {
    let mut f = Fixture::new();
    f.put(Tool::Claude, "same", "claude-opus-5", T0, input(1));
    f.put(Tool::Claude, "same", "mystery", T0 + 3 * HOUR_MS, input(1));
    f.put(Tool::Codex, "same", "gpt-5.6-sol", T0, input(1));
    f.put(
        Tool::Claude,
        "out",
        "claude-opus-5",
        T0 + 2 * DAY_MS,
        input(1),
    );
    let (days, until) = utc_days(1);
    let s = f.summary(days, until);
    assert_eq!(s.totals.sessions, 2);
    assert_eq!(s.tools[0].sessions, 1);
    assert_eq!(s.tools[1].sessions, 1);
    assert_eq!(s.days[0].sessions, 2);
}

#[test]
fn nothing_in_range_is_all_zero_not_missing() {
    let f = Fixture::new();
    let (days, until) = utc_days(7);
    let s = f.summary(days, until);
    assert_eq!(s.days.len(), 7);
    assert!(
        s.days
            .iter()
            .all(|d| d.claude.cost_micros == 0 && d.sessions == 0)
    );
    assert_eq!(
        s.tools.iter().map(|t| t.tool).collect::<Vec<_>>(),
        [Tool::Claude, Tool::Codex]
    );
    assert_eq!(s.totals.cost_micros, 0);
    assert!(s.models.is_empty() && s.unpriced.is_empty());
}

#[test]
fn a_year_of_buckets_answers_quickly() {
    let mut store = Store::open_in_memory().unwrap();
    let file = store
        .usage_sync_file(&FileStat {
            tool: Tool::Claude,
            path: "/big.jsonl".into(),
            inode: 1,
            size: 1,
            mtime_ms: 0,
        })
        .unwrap();
    let models = ["claude-opus-5", "gpt-5.6-sol", "mystery"];
    let events: Vec<UsageEvent> = (0..120_000i64)
        .map(|i| UsageEvent {
            tool: Tool::Claude,
            model: models[(i % 3) as usize].into(),
            session: format!("s{}", i % 40),
            key: format!("k{i}"),
            at_ms: T0 + (i % (365 * 24)) * HOUR_MS,
            tokens: input(100),
        })
        .collect();
    store
        .usage_apply(&UsageChunk {
            file_id: file.id,
            offset: 1,
            context: String::new(),
            events,
        })
        .unwrap();
    let (days, until) = utc_days(365);
    let start = Instant::now();
    let s = store
        .usage_summary(
            &UsageQuery {
                day_starts_ms: days,
                until_ms: until,
            },
            &PriceTable::from_json(PRICES).unwrap(),
        )
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(s.totals.tokens.input, 12_000_000);
}

#[test]
fn a_quarter_past_midnight_in_india_is_that_day() {
    let kolkata: Tz = "Asia/Kolkata".parse().unwrap();
    let (days, until) = midnights(kolkata, NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(), 2);
    let quarter_past = kolkata
        .with_ymd_and_hms(2026, 6, 2, 0, 15, 0)
        .unwrap()
        .timestamp_millis();
    let mut f = Fixture::new();
    f.put(Tool::Claude, "s", "claude-opus-5", quarter_past, input(100));
    let s = f.summary(days, until);
    assert_eq!(s.days[0].claude.tokens, 0);
    assert_eq!(s.days[1].claude.tokens, 100);
}
