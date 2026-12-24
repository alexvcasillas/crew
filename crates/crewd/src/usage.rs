use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crew_core::agent::Runtime;
use crew_core::store::{ScanProgress, Store};
use crew_core::usage::{
    LimitProblem, LimitSource, PriceTable, ProviderLimits, RefreshPolicy, Tool, UsageQuery,
    window_from_run,
};
use crew_proto::{Request, RuntimeLimits, ServerMsg, UsageLimitsView};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::Curl;
use crate::server::claude_home_from;
use crate::service::{Reply, Service, blocking, json, log, now_ms};
use crate::usage_index::{IndexOptions, StoreLock, UsageRoots, lower_priority, scan_pass};
use crate::usage_limits::{Credentials, HttpGet, LimitsPoller, SecurityCli};

/// The CLIs whose limits Crew asks for itself.
const POLLED: [Tool; 2] = [Tool::Claude, Tool::Codex];
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
/// A live reading older than this stops showing once fetching fails.
const LIVE_STALE_MS: i64 = 15 * 60 * 1000;

/// What crewd reads and calls for the Usage tab. The default reads no
/// folder and makes no call; only the `crewd` binary uses [`UsageOptions::from_env`].
#[derive(Clone, Debug)]
pub struct UsageOptions {
    /// Claude config homes, each holding `projects/`.
    pub claude_roots: Vec<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub credentials: Option<Arc<dyn Credentials>>,
    pub http: Option<Arc<dyn HttpGet>>,
    /// Whether to index the logs under the roots. `CREW_USAGE_SCAN=off`
    /// turns it off for the `crewd` binary.
    pub scan: bool,
    /// How long to wait between passes over the logs.
    pub rescan: Duration,
    pub index: IndexOptions,
    /// How often opening the tab may read a sign-in again.
    pub open_recheck: Duration,
}

impl Default for UsageOptions {
    fn default() -> Self {
        Self::off()
    }
}

impl UsageOptions {
    pub fn off() -> Self {
        UsageOptions {
            claude_roots: Vec::new(),
            codex_home: None,
            credentials: None,
            http: None,
            scan: true,
            rescan: Duration::from_secs(30),
            index: IndexOptions::default(),
            open_recheck: Duration::from_secs(RefreshPolicy::MIN_SECS),
        }
    }

    pub fn from_env(env: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let set = |k: &str| env(k).filter(|v| !v.is_empty());
        let home = set("HOME").map(PathBuf::from);
        let mut claude_roots: Vec<PathBuf> = claude_home_from(
            set("CREW_CLAUDE_HOME"),
            set("CLAUDE_CONFIG_DIR"),
            set("HOME"),
        )
        .into_iter()
        .collect();
        if let Some(default) = home.as_ref().map(|h| h.join(".claude"))
            && !claude_roots.contains(&default)
        {
            claude_roots.push(default);
        }
        let codex_home = set("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".codex")));
        let live = set("CREW_LIVE_LIMITS").is_none_or(|v| v != "off");
        let mut index = IndexOptions::default();
        if let Some(ms) = set("CREW_USAGE_SCAN_PAUSE_MS").and_then(|v| v.to_str()?.parse().ok()) {
            index.pause = Duration::from_millis(ms);
        }
        UsageOptions {
            claude_roots,
            codex_home,
            credentials: live.then(|| Arc::new(SecurityCli::default()) as Arc<dyn Credentials>),
            http: live.then(|| Arc::new(Curl::default()) as Arc<dyn HttpGet>),
            scan: set("CREW_USAGE_SCAN").is_none_or(|v| v != "off"),
            index,
            ..Self::off()
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Polled {
    live: Option<ProviderLimits>,
    problem: Option<LimitProblem>,
    last_fetch_ms: Option<i64>,
    last_attempt_ms: Option<i64>,
    /// No try starts before this, whatever wakes the poller.
    not_before_ms: Option<i64>,
    /// Whether the last try asked the provider.
    last_called: bool,
    /// The provider is never asked before this, even when a sign-in is read again.
    call_not_before_ms: Option<i64>,
}

/// Opening the tab reads a sign-in again when the last try never reached
/// the provider or needed a new sign-in, at most once per `every`.
fn open_recheck(p: &Polled, now: i64, every: Duration) -> bool {
    (!p.last_called || p.problem == Some(LimitProblem::SignInNeeded))
        && p.not_before_ms.is_some_and(|t| t > now)
        && p.last_attempt_ms
            .is_none_or(|at| now - at >= every.as_millis() as i64)
}

#[derive(Default)]
pub(crate) struct UsageState {
    prices: OnceLock<PriceTable>,
    scan: Mutex<Vec<ScanProgress>>,
    polled: Mutex<[Polled; 2]>,
    wake: [Notify; 2],
    shown: Mutex<Option<UsageLimitsView>>,
    /// When a Grok run last failed with its limit used up, until a Grok run works.
    grok_used_up: Mutex<Option<i64>>,
    poller: OnceLock<Arc<LimitsPoller>>,
    open_recheck: OnceLock<Duration>,
    rescan: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn index_of(tool: Tool) -> Option<usize> {
    POLLED.iter().position(|t| *t == tool)
}

fn runtime_of(tool: Tool) -> Runtime {
    match tool {
        Tool::Claude => Runtime::ClaudeCode,
        Tool::Codex => Runtime::Codex,
        Tool::Grok => Runtime::Grok,
        Tool::Gemini => Runtime::Gemini,
    }
}

fn merge(
    tool: Tool,
    live: bool,
    polled: &Polled,
    run: Option<&RuntimeLimits>,
    now: i64,
) -> ProviderLimits {
    let problem = if live { polled.problem } else { None };
    if live
        && let Some(l) = &polled.live
        && (problem.is_none() || now - l.at_ms.unwrap_or(0) <= LIVE_STALE_MS)
    {
        return ProviderLimits {
            problem,
            ..l.clone()
        };
    }
    match run.filter(|r| !r.windows.is_empty()) {
        Some(r) => ProviderLimits {
            tool,
            plan: None,
            windows: r.windows.iter().map(|w| window_from_run(w, tool)).collect(),
            source: LimitSource::Runs,
            at_ms: Some(r.at_ms),
            problem,
        },
        None => ProviderLimits {
            problem,
            ..ProviderLimits::none(tool)
        },
    }
}

impl StoreLock for Service {
    fn with<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R {
        f(&mut self.db().store)
    }
}

pub(crate) struct UsageTasks {
    stop: Arc<AtomicBool>,
    wake: Option<std::sync::mpsc::Sender<()>>,
    indexer: Option<JoinHandle<()>>,
    pollers: Vec<JoinHandle<()>>,
    credentials: Option<Arc<dyn Credentials>>,
}

impl UsageTasks {
    pub(crate) async fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
        }
        for p in &self.pollers {
            p.abort();
        }
        if let Some(c) = self.credentials.take() {
            c.stop();
        }
        if let Some(indexer) = self.indexer.take() {
            let _ = indexer.await;
        }
    }
}

// Without this, a server that ends by a panic leaves the indexer running, and the runtime waits for it.
impl Drop for UsageTasks {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
        }
    }
}

impl Service {
    fn prices(&self) -> &PriceTable {
        self.usage().prices.get_or_init(PriceTable::bundled)
    }

    fn live_limits_on(&self) -> bool {
        self.db().store.live_limits().unwrap_or(true)
    }

    pub(crate) fn start_usage(&self, opts: UsageOptions) -> UsageTasks {
        let stop = Arc::new(AtomicBool::new(false));
        let mut tasks = UsageTasks {
            stop: stop.clone(),
            wake: None,
            indexer: None,
            pollers: Vec::new(),
            credentials: opts.credentials.clone(),
        };
        let roots = UsageRoots {
            claude: opts.claude_roots,
            codex_home: opts.codex_home.clone(),
        };
        if opts.scan && (!roots.claude.is_empty() || roots.codex_home.is_some()) {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            *lock(&self.usage().rescan) = Some(tx.clone());
            tasks.wake = Some(tx);
            let svc = self.clone();
            let (index, rescan) = (opts.index, opts.rescan);
            tasks.indexer = Some(tokio::task::spawn_blocking(move || {
                let _band = index.background.then(lower_priority);
                loop {
                    svc.index_pass(&roots, &index, &stop);
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    match rx.recv_timeout(rescan) {
                        Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                }
            }));
        }
        if let (Some(credentials), Some(http)) = (opts.credentials, opts.http) {
            let codex_home = opts.codex_home.clone().unwrap_or_default();
            let poller = Arc::new(LimitsPoller::new(credentials, http, codex_home));
            let _ = self.usage().poller.set(poller.clone());
            let _ = self.usage().open_recheck.set(opts.open_recheck);
            // Without a Codex home there is no auth.json to read.
            let tools = if opts.codex_home.is_some() {
                &POLLED[..]
            } else {
                &POLLED[..1]
            };
            for &tool in tools {
                let svc = self.clone();
                let poller = poller.clone();
                tasks
                    .pollers
                    .push(tokio::spawn(async move { svc.poll(tool, poller).await }));
            }
        }
        tasks
    }

    fn index_pass(&self, roots: &UsageRoots, index: &IndexOptions, stop: &AtomicBool) {
        let mut scanning = false;
        let mut sent: Option<Instant> = None;
        let counted = scan_pass(roots, self, index, stop, &mut |progress| {
            scanning = true;
            *lock(&self.usage().scan) = progress.to_vec();
            if sent.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
                sent = Some(Instant::now());
                self.publish_usage(progress.to_vec());
            }
        });
        let counted = counted.unwrap_or_else(|e| {
            log(format!("couldn't read usage logs: {e:#}"));
            0
        });
        if scanning {
            lock(&self.usage().scan).clear();
        }
        if scanning || counted > 0 {
            self.publish_usage(Vec::new());
        }
    }

    /// Reads the logs again now, as when a run has just written its own.
    pub(crate) fn rescan_usage(&self) {
        if let Some(wake) = lock(&self.usage().rescan).as_ref() {
            let _ = wake.send(());
        }
    }

    fn publish_usage(&self, scan: Vec<ScanProgress>) {
        let mut db = self.db();
        self.publish_global(&mut db, ServerMsg::UsageChanged { scan });
    }

    async fn poll(&self, tool: Tool, poller: Arc<LimitsPoller>) {
        let Some(i) = index_of(tool) else { return };
        let mut delay = RefreshPolicy::MIN_SECS;
        let mut last_problem = None;
        loop {
            let mut wait = Duration::from_secs(RefreshPolicy::MIN_SECS);
            if self.live_limits_on() {
                let now = now_ms();
                let not_before = lock(&self.usage().polled)[i].not_before_ms;
                if not_before.is_none_or(|t| now >= t) {
                    let call_not_before = {
                        let mut all = lock(&self.usage().polled);
                        all[i].last_attempt_ms = Some(now);
                        all[i].call_not_before_ms
                    };
                    let may_call = call_not_before.is_none_or(|t| now >= t);
                    // Its own thread, not the blocking pool: a Keychain
                    // prompt or curl that hangs must not hold up shutdown.
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let p = poller.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(p.fetch_within(tool, now, may_call));
                    });
                    let fetched = rx.await.ok();
                    if fetched.as_ref().is_some_and(|f| f.waited) {
                        {
                            let mut all = lock(&self.usage().polled);
                            all[i].not_before_ms = call_not_before;
                            if all[i].problem == Some(LimitProblem::SignInNeeded) {
                                all[i].problem = None;
                            }
                        }
                        self.publish_usage_limits_if_changed();
                        continue;
                    }
                    let problem = fetched
                        .as_ref()
                        .map_or(Some(LimitProblem::Unreachable), |f| f.limits.problem);
                    let retry_after = fetched.as_ref().and_then(|f| f.retry_after_secs);
                    delay = RefreshPolicy::next_delay(problem, last_problem, delay, retry_after);
                    last_problem = problem;
                    {
                        let mut all = lock(&self.usage().polled);
                        let polled = &mut all[i];
                        polled.not_before_ms = Some(now + delay as i64 * 1000);
                        polled.last_called = fetched.as_ref().is_some_and(|f| f.called);
                        if polled.last_called {
                            polled.call_not_before_ms = polled.not_before_ms;
                        }
                        match fetched {
                            Some(f) if f.limits.source == LimitSource::Live => {
                                polled.live = Some(f.limits);
                                polled.problem = None;
                                polled.last_fetch_ms = Some(now);
                            }
                            _ if problem.is_some() => polled.problem = problem,
                            _ => {
                                polled.live = None;
                                polled.problem = None;
                            }
                        }
                    }
                    self.publish_usage_limits_if_changed();
                }
                let not_before = lock(&self.usage().polled)[i].not_before_ms.unwrap_or(0);
                wait = Duration::from_millis((not_before - now_ms()).max(0) as u64);
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.usage().wake[i].notified() => {}
            }
        }
    }

    fn usage_limits_view(&self) -> UsageLimitsView {
        let live = self.live_limits_on();
        let polling = live && self.usage().poller.get().is_some();
        let runs = self.plan_limits_now();
        let polled = lock(&self.usage().polled).clone();
        let now = now_ms();
        let providers = Tool::ALL
            .iter()
            .map(|&tool| {
                let run = runs.iter().find(|r| r.runtime == runtime_of(tool));
                let none = Polled::default();
                let polled = index_of(tool).map_or(&none, |i| &polled[i]);
                match *lock(&self.usage().grok_used_up) {
                    Some(at) if tool == Tool::Grok => ProviderLimits {
                        tool,
                        source: LimitSource::Runs,
                        at_ms: Some(at),
                        problem: Some(LimitProblem::UsedUp),
                        ..ProviderLimits::default()
                    },
                    _ => merge(tool, polling, polled, run, now),
                }
            })
            .collect();
        UsageLimitsView { live, providers }
    }

    /// A Grok run's end: one that said its limit is used up sets it, one that worked clears it.
    pub(crate) fn note_grok_limit(&self, used_up: bool) {
        *lock(&self.usage().grok_used_up) = used_up.then(now_ms);
        self.publish_usage_limits_if_changed();
    }

    pub(crate) fn publish_usage_limits_if_changed(&self) {
        let view = self.usage_limits_view();
        {
            let mut shown = lock(&self.usage().shown);
            if shown.as_ref() == Some(&view) {
                return;
            }
            *shown = Some(view.clone());
        }
        let mut db = self.db();
        self.publish_global(&mut db, ServerMsg::UsageLimitsChanged { limits: view });
    }

    pub(crate) async fn usage_request(&self, req: Request) -> Reply {
        match req {
            Request::UsageSummary {
                day_starts_ms,
                until_ms,
            } => {
                let svc = self.clone();
                let q = UsageQuery {
                    day_starts_ms,
                    until_ms,
                };
                let mut summary =
                    blocking(move || svc.db().store.usage_summary(&q, svc.prices())).await?;
                summary.scan = lock(&self.usage().scan).clone();
                json(summary)
            }
            Request::UsageFirst => json(
                self.db()
                    .store
                    .usage_first_ms()
                    .map_err(|e| e.to_string())?,
            ),
            Request::UsageLimits => {
                let view = self.usage_limits_view();
                if view.live && self.usage().poller.get().is_some() {
                    let every = *self
                        .usage()
                        .open_recheck
                        .get_or_init(|| Duration::from_secs(RefreshPolicy::MIN_SECS));
                    let now = now_ms();
                    let mut all = lock(&self.usage().polled);
                    for (i, p) in all.iter_mut().enumerate() {
                        let recheck = open_recheck(p, now, every);
                        if recheck {
                            p.not_before_ms = None;
                        }
                        if recheck
                            || RefreshPolicy::refresh_on_open(
                                p.last_fetch_ms,
                                p.last_attempt_ms,
                                now,
                            )
                        {
                            self.usage().wake[i].notify_one();
                        }
                    }
                }
                json(view)
            }
            Request::SetLiveLimits { on } => {
                self.db()
                    .store
                    .set_live_limits(on)
                    .map_err(|e| e.to_string())?;
                if on && let Some(poller) = self.usage().poller.get() {
                    // A try that never reached the provider may run again
                    // at once; a provider's own wait still holds.
                    poller.retry_denied();
                    for p in lock(&self.usage().polled).iter_mut() {
                        if !p.last_called {
                            p.not_before_ms = None;
                        }
                    }
                    for wake in &self.usage().wake {
                        wake.notify_one();
                    }
                }
                let view = self.usage_limits_view();
                *lock(&self.usage().shown) = Some(view.clone());
                let mut db = self.db();
                self.publish_global(&mut db, ServerMsg::UsageLimitsChanged { limits: view });
                Ok(serde_json::Value::Null)
            }
            _ => unreachable!("not a usage request"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crew_core::event::PlanWindow;
    use crew_core::usage::LimitWindow;

    fn live_at(at_ms: i64) -> ProviderLimits {
        ProviderLimits {
            tool: Tool::Claude,
            plan: Some("Team".into()),
            windows: vec![LimitWindow::default()],
            source: LimitSource::Live,
            at_ms: Some(at_ms),
            problem: None,
        }
    }

    fn run_limits() -> RuntimeLimits {
        RuntimeLimits {
            runtime: Runtime::ClaudeCode,
            windows: vec![PlanWindow {
                minutes: 300,
                used_percent: 40,
                resets_at_ms: None,
            }],
            at_ms: 5,
        }
    }

    #[test]
    fn a_stale_live_reading_with_a_problem_falls_back_to_runs() {
        let now = 100 * 60 * 1000;
        let polled = Polled {
            live: Some(live_at(now - 16 * 60 * 1000)),
            problem: Some(LimitProblem::Unreachable),
            ..Polled::default()
        };
        let got = merge(Tool::Claude, true, &polled, Some(&run_limits()), now);
        assert_eq!(got.source, LimitSource::Runs);
        assert_eq!(got.problem, Some(LimitProblem::Unreachable));
        assert_eq!(got.windows[0].used_percent, 40.0);

        let fresh = Polled {
            live: Some(live_at(now - 60_000)),
            ..polled
        };
        let got = merge(Tool::Claude, true, &fresh, Some(&run_limits()), now);
        assert_eq!(got.source, LimitSource::Live);
        assert_eq!(got.problem, Some(LimitProblem::Unreachable));
    }

    #[test]
    fn opening_the_tab_rechecks_a_sign_in_at_most_every_five_minutes() {
        let every = Duration::from_secs(300);
        let now = 1_000_000_000;
        let waiting = Polled {
            problem: Some(LimitProblem::SignInNeeded),
            last_called: true,
            last_attempt_ms: Some(now - 301_000),
            not_before_ms: Some(now + 900_000),
            ..Polled::default()
        };
        assert!(open_recheck(&waiting, now, every));
        let recent = Polled {
            last_attempt_ms: Some(now - 60_000),
            ..waiting.clone()
        };
        assert!(!open_recheck(&recent, now, every));
        let rate_limited = Polled {
            problem: Some(LimitProblem::RateLimited),
            ..waiting.clone()
        };
        assert!(!open_recheck(&rate_limited, now, every));
        let due = Polled {
            not_before_ms: Some(now - 1),
            ..waiting
        };
        assert!(!open_recheck(&due, now, every), "the poller runs anyway");
    }

    #[test]
    fn with_live_limits_off_only_runs_count() {
        let polled = Polled {
            live: Some(live_at(1)),
            problem: Some(LimitProblem::SignInNeeded),
            ..Polled::default()
        };
        let got = merge(Tool::Claude, false, &polled, None, 2);
        assert_eq!(got, ProviderLimits::none(Tool::Claude));
        let got = merge(Tool::Claude, false, &polled, Some(&run_limits()), 2);
        assert_eq!(got.source, LimitSource::Runs);
        assert_eq!(got.problem, None);
    }
}
