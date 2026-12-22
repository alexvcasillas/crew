use std::path::Path;

use chrono::NaiveTime;
use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, Spend};
use crew_core::ids::{AgentId, ChannelId, RunId, ThreadId};
use crew_core::schedule::Repeat;
use crew_core::store::{FileStat, Missed, NewJob, OnAsk, Store, Tell, UsageChunk};
use crew_core::usage::{
    CrewUsage, PriceTable, TokenCounts, Tool, UsageEvent, UsageQuery, UsageSummary,
};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const T0: i64 = 1_790_000_000_000 / DAY_MS * DAY_MS;

const PRICES: &str = r#"{"models": {
  "claude-opus-5": {"input": 5, "output": 25, "cacheRead": 0.5, "cacheWrite5m": 6.25, "cacheWrite1h": 10},
  "gpt-5.6-sol": {"input": 4, "output": 20, "cacheRead": 0.4, "cacheWrite5m": 4, "cacheWrite1h": 4}
}}"#;

fn spec(name: &str) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: "dev".into(),
        runtime: Runtime::ClaudeCode,
        model: "claude-opus-5".into(),
        instructions: String::new(),
        permission_mode: PermissionMode::ReadOnly,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 20,
        effort: None,
        compact_at: None,
    }
}

struct World {
    _dir: tempfile::TempDir,
    store: Store,
    raw: rusqlite::Connection,
    prices: PriceTable,
    channel: ChannelId,
    thread: ThreadId,
    ada: AgentId,
    bo: AgentId,
    next: u64,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crew.db");
        let store = Store::open(&path).unwrap();
        let raw = rusqlite::Connection::open(&path).unwrap();
        let p = store
            .create_project("demo", Path::new("/work/demo"), "main")
            .unwrap();
        let channel = store.create_channel(p, "general").unwrap();
        let thread = store.create_thread(channel, "fix it").unwrap();
        let ada = store.create_agent(&spec("Ada")).unwrap();
        let bo = store.create_agent(&spec("Bo")).unwrap();
        World {
            _dir: dir,
            store,
            raw,
            prices: PriceTable::from_json(PRICES).unwrap(),
            channel,
            thread,
            ada,
            bo,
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

    fn run_in(
        &self,
        thread: ThreadId,
        agent: AgentId,
        runtime: Runtime,
        session: &str,
        from: i64,
        to: Option<i64>,
    ) -> RunId {
        let r = self.store.create_run(thread, agent).unwrap();
        self.timed(r, runtime, session, from, to);
        r
    }

    fn run(&self, agent: AgentId, session: &str, from: i64, to: Option<i64>) -> RunId {
        self.run_in(self.thread, agent, Runtime::ClaudeCode, session, from, to)
    }

    fn timed(&self, r: RunId, runtime: Runtime, session: &str, from: i64, to: Option<i64>) {
        self.store.start_run(r, &runtime, session).unwrap();
        self.raw
            .execute(
                "UPDATE runs SET started_at = ?2, ended_at = ?3, status = ?4 WHERE id = ?1",
                rusqlite::params![
                    r.to_string(),
                    from,
                    to,
                    if to.is_some() { "done" } else { "working" }
                ],
            )
            .unwrap();
    }

    fn summary(&self, days: i64) -> UsageSummary {
        self.store
            .usage_summary(
                &UsageQuery {
                    day_starts_ms: (0..days).map(|i| T0 + i * DAY_MS).collect(),
                    until_ms: T0 + days * DAY_MS,
                },
                &self.prices,
            )
            .unwrap()
    }

    fn cost(&self, model: &str, tokens: TokenCounts) -> u64 {
        self.prices.cost(model, &tokens).unwrap().total_micros()
    }
}

fn input(n: u64) -> TokenCounts {
    TokenCounts {
        input: n,
        ..TokenCounts::default()
    }
}

fn mixed(n: u64) -> TokenCounts {
    TokenCounts {
        input: n,
        cache_read: 3 * n,
        cache_write_5m: n / 2,
        cache_write_1h: n / 3,
        output: n / 5,
        reasoning: 0,
    }
}

#[test]
fn a_run_gets_the_tokens_of_its_log_session() {
    let mut w = World::new();
    w.run(w.ada, "s1", T0, Some(T0 + 2 * HOUR_MS));
    w.put(Tool::Claude, "s1", "claude-opus-5", T0, mixed(1000));
    w.put(Tool::Claude, "s2", "claude-opus-5", T0, mixed(500));
    let s = w.summary(1);
    let s1 = w.cost("claude-opus-5", mixed(1000));
    let s2 = w.cost("claude-opus-5", mixed(500));
    assert_eq!(s.crew.cost_micros, s1);
    assert_eq!(s.crew.runs, 1);
    assert_eq!(s.crew.sessions, 1);
    assert_eq!(s.totals.cost_micros, s1 + s2);
    assert_eq!(s.agents.len(), 1);
    assert_eq!(s.agents[0].agent, w.ada);
    assert_eq!(s.agents[0].cost_micros, s1);
    assert_eq!(s.agents[0].runs, 1);
    assert!(!s.agents[0].from_record);
}

#[test]
fn crew_adds_up_everywhere() {
    let mut w = World::new();
    let other = w.store.create_thread(w.channel, "second").unwrap();
    let job = w
        .store
        .create_job(&NewJob {
            name: "nightly".into(),
            body: "Check".into(),
            skill: None,
            model_override: None,
            agent: w.bo,
            channel: w.channel,
            repeat: Repeat::Daily {
                at: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            },
            tell: Tell::Changes,
            on_ask: OnAsk::Wait,
            missed: Missed::OnceOnWake,
            enabled: true,
        })
        .unwrap();
    let job_thread = w.store.job(job).unwrap().thread;
    w.run(w.ada, "a", T0, Some(T0 + 3 * HOUR_MS));
    w.run_in(
        other,
        w.bo,
        Runtime::ClaudeCode,
        "b",
        T0 + DAY_MS,
        Some(T0 + DAY_MS + HOUR_MS),
    );
    let jr = w.store.create_job_run(job_thread, w.bo, job, 0).unwrap();
    w.timed(
        jr,
        Runtime::Codex,
        "j",
        T0 + DAY_MS,
        Some(T0 + DAY_MS + 2 * HOUR_MS),
    );
    w.put(Tool::Claude, "a", "claude-opus-5", T0 + HOUR_MS, mixed(777));
    w.put(
        Tool::Claude,
        "a",
        "claude-opus-5",
        T0 + 2 * HOUR_MS,
        mixed(333),
    );
    w.put(Tool::Claude, "b", "claude-opus-5", T0 + DAY_MS, mixed(1234));
    w.put(
        Tool::Codex,
        "j",
        "gpt-5.6-sol",
        T0 + DAY_MS + HOUR_MS,
        mixed(4321),
    );
    w.put(Tool::Claude, "terminal", "claude-opus-5", T0, mixed(99));
    let s = w.summary(2);

    let crew = s.crew.cost_micros;
    assert!(crew > 0);
    assert_eq!(s.crew.runs, 3);
    assert_eq!(s.agents.iter().map(|a| a.cost_micros).sum::<u64>(), crew);
    assert_eq!(s.projects.iter().map(|p| p.cost_micros).sum::<u64>(), crew);
    assert_eq!(
        s.projects[0]
            .channels
            .iter()
            .map(|c| c.cost_micros)
            .sum::<u64>(),
        crew
    );
    assert_eq!(s.threads.iter().map(|t| t.cost_micros).sum::<u64>(), crew);
    assert_eq!(s.days.iter().map(|d| d.crew.cost_micros).sum::<u64>(), crew);
    let runs: Vec<u32> = s.days.iter().map(|d| d.crew_runs).collect();
    assert_eq!(runs, [1, 2]);
    let job_cost = w.cost("gpt-5.6-sol", mixed(4321));
    assert_eq!(s.jobs.len(), 1);
    assert_eq!(s.jobs[0].job, job);
    assert_eq!(s.jobs[0].runs, 1);
    assert_eq!(s.jobs[0].cost_micros, job_cost);
    assert_eq!(s.jobs[0].per_day, [0, job_cost]);
    assert_eq!(
        s.totals.cost_micros,
        crew + w.cost("claude-opus-5", mixed(99))
    );
}

#[test]
fn a_resumed_session_splits_by_active_time() {
    let mut w = World::new();
    let a = w.run(w.ada, "s", T0 + 10 * HOUR_MS, Some(T0 + 11 * HOUR_MS));
    let b = w.run(w.bo, "s", T0 + 11 * HOUR_MS, Some(T0 + 12 * HOUR_MS));
    let _ = (a, b);
    w.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 10 * HOUR_MS,
        input(1000),
    );
    w.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 11 * HOUR_MS,
        input(1001),
    );
    let s = w.summary(1);
    let of = |id| s.agents.iter().find(|x| x.agent == id).unwrap().tokens;
    assert_eq!(of(w.ada), 1000);
    assert_eq!(of(w.bo), 1001);

    let mut w = World::new();
    let m = 60_000;
    w.run(
        w.ada,
        "s",
        T0 + 10 * HOUR_MS,
        Some(T0 + 10 * HOUR_MS + 5 * m),
    );
    w.run(
        w.bo,
        "s",
        T0 + 10 * HOUR_MS + 5 * m,
        Some(T0 + 10 * HOUR_MS + 15 * m),
    );
    w.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 10 * HOUR_MS,
        input(1000),
    );
    let s = w.summary(1);
    let of = |id| s.agents.iter().find(|x| x.agent == id).unwrap().tokens;
    assert_eq!(of(w.ada), 333);
    assert_eq!(of(w.bo), 667);
    assert_eq!(s.crew.tokens, 1000);
    assert_eq!(s.crew.sessions, 1);
}

#[test]
fn a_bucket_outside_every_run_goes_to_the_nearest() {
    let mut w = World::new();
    w.run(w.ada, "s", T0 + 10 * HOUR_MS, Some(T0 + 11 * HOUR_MS));
    w.run(w.bo, "s", T0 + 11 * HOUR_MS, Some(T0 + 12 * HOUR_MS));
    w.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + 14 * HOUR_MS,
        input(500),
    );
    let s = w.summary(1);
    assert_eq!(s.agents.len(), 1);
    assert_eq!(s.agents[0].agent, w.bo);
    assert_eq!(s.agents[0].tokens, 500);
    assert_eq!(s.crew.cost_micros, s.totals.cost_micros);
}

fn recorded(w: &World) -> RunId {
    let r = w.run(w.ada, "rec", T0 + HOUR_MS, Some(T0 + 2 * HOUR_MS));
    w.store
        .set_run_spend(
            r,
            &Spend {
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_micros: Some(250_000),
            },
        )
        .unwrap();
    r
}

#[test]
fn a_run_with_no_log_falls_back_to_its_record() {
    let mut w = World::new();
    recorded(&w);
    w.put(Tool::Codex, "terminal", "gpt-5.6-sol", T0, input(1_000_000));
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, 250_000);
    assert_eq!(s.crew.runs, 1);
    assert_eq!(s.crew.from_record_runs, 1);
    assert_eq!(s.crew.from_record_micros, 250_000);
    assert_eq!(s.totals.cost_micros, 250_000 + 4_000_000);
    assert_eq!(s.totals.tokens.input, 1_001_000);
    assert_eq!(s.totals.sessions, 2);
    assert!(s.agents[0].from_record);
    assert!(s.threads[0].from_record);
    assert_eq!(s.tools[0].cost_micros, 250_000);
    assert_eq!(s.tools[0].sessions, 1);
    assert_eq!(s.days[0].crew.cost_micros, 250_000);
    assert_eq!(s.days[0].claude.cost_micros, 250_000);
    assert!(s.models.iter().all(|m| m.tool == Tool::Codex));
}

#[test]
fn a_run_with_a_log_ignores_its_record() {
    let mut w = World::new();
    recorded(&w);
    w.put(
        Tool::Claude,
        "rec",
        "claude-opus-5",
        T0 + HOUR_MS,
        input(1000),
    );
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, 5_000);
    assert_eq!(s.crew.from_record_runs, 0);
    assert_eq!(s.crew.from_record_micros, 0);
    assert!(!s.agents[0].from_record);
}

#[test]
fn a_resumed_session_counts_once_from_its_records_or_its_log() {
    let mut w = World::new();
    let report = |r, n: u64| {
        let spend = Spend {
            input_tokens: 1000 * n,
            cost_micros: Some(5_000 * n),
            ..Spend::default()
        };
        w.store.save_reported_spend(r, &spend).unwrap();
        w.store.append_event(r, &Event::Spend { spend }).unwrap();
    };
    for n in 1..=3 {
        let start = T0 + n as i64 * HOUR_MS;
        report(w.run(w.ada, "s", start, Some(start + 1)), n);
    }
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, 15_000);
    assert_eq!(s.totals.cost_micros, 15_000);
    assert_eq!(s.totals.tokens.input, 3000);
    assert_eq!(s.totals.sessions, 1);
    assert_eq!(s.crew.from_record_runs, 3);

    w.put(
        Tool::Claude,
        "s",
        "claude-opus-5",
        T0 + HOUR_MS,
        input(3000),
    );
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, 15_000);
    assert_eq!(s.totals.cost_micros, 15_000);
    assert_eq!(s.totals.tokens.input, 3000);
    assert_eq!(s.totals.sessions, 1);
    assert_eq!(s.crew.from_record_runs, 0);
}

#[test]
fn a_codex_run_matches_only_codex_logs() {
    let mut w = World::new();
    w.run_in(
        w.thread,
        w.ada,
        Runtime::Codex,
        "same",
        T0,
        Some(T0 + 5 * HOUR_MS),
    );
    w.put(
        Tool::Claude,
        "same",
        "claude-opus-5",
        T0 + HOUR_MS,
        input(1000),
    );
    w.put(
        Tool::Codex,
        "same",
        "gpt-5.6-sol",
        T0 + HOUR_MS,
        input(1000),
    );
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, 4_000);
    assert_eq!(s.crew.tokens, 1000);
    assert_eq!(s.totals.cost_micros, 9_000);
}

#[test]
fn a_live_run_counts_until_now() {
    let mut w = World::new();
    w.run(w.ada, "early", T0, Some(T0 + HOUR_MS));
    w.run(w.bo, "early", T0 + 2 * HOUR_MS, None);
    w.put(
        Tool::Claude,
        "early",
        "claude-opus-5",
        T0 + 20 * HOUR_MS,
        input(1000),
    );
    let s = w.summary(1);
    assert_eq!(s.agents.len(), 1);
    assert_eq!(s.agents[0].agent, w.bo);
    assert_eq!(s.crew.tokens, 1000);
}

#[test]
fn crew_models_are_listed_on_the_thread() {
    let mut w = World::new();
    w.run(w.ada, "c", T0, Some(T0 + 3 * HOUR_MS));
    w.run_in(
        w.thread,
        w.bo,
        Runtime::Codex,
        "x",
        T0,
        Some(T0 + 3 * HOUR_MS),
    );
    w.put(
        Tool::Claude,
        "c",
        "claude-opus-5",
        T0 + HOUR_MS,
        input(1000),
    );
    w.put(Tool::Codex, "x", "gpt-5.6-sol", T0 + HOUR_MS, input(10));
    let s = w.summary(1);
    assert_eq!(s.threads.len(), 1);
    assert_eq!(s.threads[0].models, ["claude-opus-5", "gpt-5.6-sol"]);
    assert_eq!(s.threads[0].agent, w.ada);
}

#[test]
fn no_runs_means_an_empty_crew() {
    let mut w = World::new();
    w.put(Tool::Claude, "terminal", "claude-opus-5", T0, input(1000));
    let s = w.summary(7);
    assert_eq!(s.crew, CrewUsage::default());
    assert!(s.agents.is_empty() && s.projects.is_empty());
    assert!(s.threads.is_empty() && s.jobs.is_empty());
    assert!(s.days.iter().all(|d| d.crew.cost_micros == 0));
}

#[test]
fn a_split_bucket_never_rounds_crew_past_the_total() {
    let mut w = World::new();
    w.prices = PriceTable::from_json(
        r#"{"models": {"cheap": {"input": 1.25, "output": 1, "cacheRead": 1, "cacheWrite5m": 0.1, "cacheWrite1h": 1}}}"#,
    )
    .unwrap();
    let m = 60_000;
    w.run(w.ada, "s", T0, Some(T0 + 7 * m + 30_000));
    w.run(w.bo, "s", T0 + 7 * m + 30_000, Some(T0 + 15 * m));
    let tokens = TokenCounts {
        cache_write_5m: 10,
        ..TokenCounts::default()
    };
    w.put(Tool::Claude, "s", "cheap", T0, tokens);
    let s = w.summary(1);
    assert_eq!(s.crew.cost_micros, s.totals.cost_micros);
    assert_eq!(
        s.agents.iter().map(|a| a.cost_micros).sum::<u64>(),
        s.totals.cost_micros
    );
}

#[test]
fn all_starts_at_the_oldest_crew_run_when_its_logs_are_gone() {
    let mut w = World::new();
    recorded(&w);
    assert_eq!(w.store.usage_first_ms().unwrap(), Some(T0 + 2 * HOUR_MS));
    w.put(
        Tool::Codex,
        "terminal",
        "gpt-5.6-sol",
        T0 + 3 * DAY_MS,
        input(1_000),
    );
    assert_eq!(w.store.usage_first_ms().unwrap(), Some(T0 + 2 * HOUR_MS));
}

#[test]
fn a_log_older_than_every_run_still_comes_first() {
    let mut w = World::new();
    w.put(Tool::Codex, "terminal", "gpt-5.6-sol", T0, input(1_000));
    w.run(w.ada, "s", T0 + DAY_MS, Some(T0 + DAY_MS + HOUR_MS));
    assert_eq!(w.store.usage_first_ms().unwrap(), Some(T0));
}

fn spent(w: &World, runtime: Runtime, session: &str, at: i64, tokens: u64) -> RunId {
    let r = w.run_in(w.thread, w.ada, runtime, session, at, Some(at + HOUR_MS));
    w.store
        .set_run_spend(
            r,
            &Spend {
                input_tokens: tokens,
                output_tokens: tokens / 10,
                ..Spend::default()
            },
        )
        .unwrap();
    r
}

#[test]
fn cost_per_crew_run_counts_gemini_runs() {
    let w = World::new();
    for i in 0..4 {
        spent(
            &w,
            Runtime::Gemini,
            &format!("g{i}"),
            T0 + i * HOUR_MS,
            10_000,
        );
    }
    let s = w.summary(1);
    assert_eq!(s.crew.runs, 4);
    assert_eq!(s.crew.tokens, 44_000);
    assert_eq!(s.days[0].crew_runs, 4);
    let gemini = s.tools.iter().find(|t| t.tool == Tool::Gemini).unwrap();
    assert_eq!(gemini.tokens, 44_000);
    assert_eq!(gemini.sessions, 4);
    assert_eq!(s.totals.tokens.input, 40_000);
}

#[test]
fn tokens_per_day_has_a_series_per_runtime() {
    let mut w = World::new();
    w.put(Tool::Claude, "c", "claude-opus-5", T0, input(1000));
    w.put(Tool::Codex, "x", "gpt-5.6-sol", T0, input(2000));
    spent(&w, Runtime::Grok, "k", T0 + HOUR_MS, 3000);
    spent(&w, Runtime::Gemini, "g", T0 + 2 * HOUR_MS, 4000);
    let s = w.summary(1);
    let d = &s.days[0];
    assert_eq!(d.part(Tool::Claude).tokens, 1000);
    assert_eq!(d.part(Tool::Codex).tokens, 2000);
    assert_eq!(d.part(Tool::Grok).tokens, 3300);
    assert_eq!(d.part(Tool::Gemini).tokens, 4400);
    assert_eq!(d.all().tokens, 10_700);
    assert_eq!(
        s.tools.iter().map(|t| t.tool).collect::<Vec<_>>(),
        [Tool::Claude, Tool::Codex, Tool::Grok, Tool::Gemini]
    );
}

#[test]
fn claude_and_codex_usage_unchanged() {
    let mut w = World::new();
    w.run(w.ada, "s1", T0, Some(T0 + 2 * HOUR_MS));
    w.put(Tool::Claude, "s1", "claude-opus-5", T0, mixed(1000));
    w.put(Tool::Codex, "x", "gpt-5.6-sol", T0, input(2000));
    let s = w.summary(1);
    assert_eq!(
        s.tools.iter().map(|t| t.tool).collect::<Vec<_>>(),
        [Tool::Claude, Tool::Codex]
    );
    assert_eq!(s.days[0].grok, Default::default());
    assert_eq!(s.days[0].gemini, Default::default());
    let c = w.cost("claude-opus-5", mixed(1000));
    let x = w.cost("gpt-5.6-sol", input(2000));
    assert_eq!(s.totals.cost_micros, c + x);
    assert_eq!(s.crew.cost_micros, c);
    assert_eq!(s.days[0].all().cost_micros, c + x);
}
