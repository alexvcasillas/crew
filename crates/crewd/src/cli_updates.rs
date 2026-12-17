//! Update checks and upgrades of the agent CLIs, through each CLI's own commands.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use crew_core::agent::Runtime;
use crew_core::ids::RunId;
use crew_core::scheduler::Job;
use crew_core::store::Author;
use crew_proto::{RuntimeInfo, ServerMsg, UpdateState, UpgradeAnswer};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::runtimes::{
    CliSpec, FeedVersion, UpdateCheck, bin_of, find_bin, probe_one, run_cmd, spec, version_of,
};
use crate::service::{Db, Reply, Service, State, json, log};

pub const EVERY: Duration = Duration::from_secs(6 * 3600);
/// An updater that hasn't ended by then is stopped.
const UPGRADE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How long output may still arrive after the updater exits.
const DRAIN: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waits for the runs that use the CLI to end.
    Queued,
    Running,
}

/// Where feed checks read from. Off unless crewd's `main` says otherwise,
/// so tests never reach the network.
#[derive(Debug, Clone, Default)]
pub enum Latest {
    #[default]
    Off,
    Web,
    /// For tests: `<folder>/<cli>` stands in for each CLI's feed.
    Folder(PathBuf),
}

/// Asks without installing: the CLI's own check command, or the public
/// feed its updater reads, against `installed` or else its `--version`.
pub async fn check(
    spec: &CliSpec,
    bin: &Path,
    installed: Option<&str>,
    latest: &Latest,
) -> UpdateState {
    let (url, read) = match spec.update_check {
        None => return UpdateState::CouldntCheck,
        Some(UpdateCheck::Command(args)) => {
            return match run_cmd(bin, args).await {
                Some((true, out)) => parse_check(&out),
                _ => UpdateState::CouldntCheck,
            };
        }
        Some(UpdateCheck::Feed { url, read }) => match latest {
            Latest::Off => return UpdateState::CouldntCheck,
            Latest::Web => (url.to_string(), read),
            Latest::Folder(dir) => (format!("file://{}", dir.join(spec.bin).display()), read),
        },
    };
    let installed = match installed {
        Some(v) => Some(v.to_string()),
        None => version_of(spec, bin).await,
    };
    let Some(installed) = installed else {
        return UpdateState::CouldntCheck;
    };
    let args = curl_args(&url);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let newest = match run_cmd(Path::new("/usr/bin/curl"), &args).await {
        Some((true, body)) => feed_version(&body, read),
        _ => None,
    };
    match (newest, dotted(&installed)) {
        (Some(newest), Some(have)) if dotted(&newest).is_some_and(|n| n > have) => {
            UpdateState::Available { to: Some(newest) }
        }
        (Some(_), Some(_)) => UpdateState::UpToDate,
        _ => UpdateState::CouldntCheck,
    }
}

/// A plain GET: no cookies, no identifiers, nothing but the address.
/// `-q` comes first so no `~/.curlrc` adds to it.
pub fn curl_args(url: &str) -> Vec<String> {
    [
        "-q",
        "-fsS",
        "--max-time",
        "5",
        "--max-filesize",
        "2000000",
        "--proto",
        "=https,file",
        url,
    ]
    .map(String::from)
    .to_vec()
}

/// No upgrade to offer once the installed version reached the one found.
fn caught_up(state: &UpdateState, installed: Option<&str>) -> UpdateState {
    match (state, installed.and_then(dotted)) {
        (UpdateState::Available { to: Some(to) }, Some(have))
            if dotted(to).is_some_and(|to| have >= to) =>
        {
            UpdateState::UpToDate
        }
        _ => state.clone(),
    }
}

fn feed_version(body: &str, read: FeedVersion) -> Option<String> {
    let v = match read {
        FeedVersion::Text => body.trim().to_string(),
        FeedVersion::Json(path) => {
            let json: serde_json::Value = serde_json::from_str(body).ok()?;
            path.iter()
                .try_fold(&json, |v, key| v.get(key))?
                .as_str()?
                .to_string()
        }
    };
    dotted(&v).map(|_| v)
}

/// `2.1.348` as numbers, so 1.10 sorts after 1.9. A `v` before it and
/// anything after the numbers, as in `1.0.0-beta`, are left out.
fn dotted(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches('v');
    let end = v
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(v.len());
    let parts: Option<Vec<u64>> = v[..end].split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// `A new version of Grok Build is available: 1.0.104 -> 1.0.112 [stable]`,
/// or its `--json` form. Anything else from a check that succeeded is up to date.
fn parse_check(out: &str) -> UpdateState {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(out.trim()) {
        return match json.get("updateAvailable").and_then(|v| v.as_bool()) {
            Some(true) => UpdateState::Available {
                to: json
                    .get("latestVersion")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            },
            Some(false) => UpdateState::UpToDate,
            None => UpdateState::CouldntCheck,
        };
    }
    let Some(line) = out
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("available"))
    else {
        return UpdateState::UpToDate;
    };
    let to = line
        .split("->")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_string);
    UpdateState::Available { to }
}

/// A failed check keeps a known upgrade, so its button stays.
pub fn merge(prev: Option<&UpdateState>, new: UpdateState) -> UpdateState {
    match (prev, new) {
        (Some(known @ UpdateState::Available { .. }), UpdateState::CouldntCheck) => known.clone(),
        (_, new) => new,
    }
}

/// What is left of six hours since `last`, so a restart doesn't check
/// again early. At once if there was no check, a full period if the
/// clock went back.
pub fn first_wait(last: Option<i64>, now: i64) -> Duration {
    match last {
        None => Duration::ZERO,
        Some(last) if last > now => EVERY,
        Some(last) => EVERY.saturating_sub(Duration::from_millis((now - last) as u64)),
    }
}

/// Waits `first`, then calls `tick` every `period`. `sleep` is
/// `tokio::time::sleep` outside tests.
pub async fn every_on<S, SF, F, Fut>(period: Duration, first: Duration, mut sleep: S, mut tick: F)
where
    S: FnMut(Duration) -> SF,
    SF: Future<Output = ()>,
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    sleep(first).await;
    loop {
        tick().await;
        sleep(period).await;
    }
}

/// What the last checks found, by runtime, with when each last succeeded.
#[derive(Default)]
pub struct Updates {
    found: Mutex<HashMap<String, (UpdateState, Option<i64>)>>,
    /// The last check before crewd started, from the database.
    seeded: Mutex<Option<i64>>,
    upgrades: Mutex<Vec<(Runtime, Phase)>>,
    /// Runs told they wait for an upgrade, so they're told once.
    told: Mutex<HashMap<RunId, Runtime>>,
}

impl Updates {
    pub fn record(&self, r: &Runtime, state: UpdateState, now: i64) {
        let mut found = self.found.lock().unwrap();
        let key = key(r);
        let (prev, at) = found.get(&key).cloned().unzip();
        let ok = state != UpdateState::CouldntCheck;
        let state = merge(prev.as_ref(), state);
        let at = if ok { Some(now) } else { at.flatten() };
        found.insert(key, (state, at));
    }

    /// What the checks found, to keep across a restart.
    pub fn saved(&self) -> String {
        serde_json::to_string(&*self.found.lock().unwrap()).unwrap_or_default()
    }

    /// Takes back what [`Updates::saved`] gave. Anything else is ignored.
    pub fn restore(&self, saved: &str) {
        if let Ok(found) = serde_json::from_str(saved) {
            *self.found.lock().unwrap() = found;
        }
    }

    pub fn seed(&self, at: i64) {
        *self.seeded.lock().unwrap() = Some(at);
    }

    /// Fills in `update` and `checked_at`.
    pub fn apply(&self, infos: &mut [RuntimeInfo]) {
        let found = self.found.lock().unwrap();
        let seeded = *self.seeded.lock().unwrap();
        for info in infos {
            match found.get(&key(&info.runtime)) {
                Some((state, at)) => {
                    info.update = Some(caught_up(state, info.version.as_deref()));
                    info.checked_at = *at;
                }
                None if info.checks_updates => info.checked_at = seeded,
                None => {}
            }
        }
    }

    /// The newest successful check of any CLI.
    pub fn last_checked(&self) -> Option<i64> {
        let found = self.found.lock().unwrap();
        found
            .values()
            .filter_map(|(_, at)| *at)
            .max()
            .or(*self.seeded.lock().unwrap())
    }
}

impl Updates {
    fn upgrading(&self, r: &Runtime) -> bool {
        self.upgrades.lock().unwrap().iter().any(|(u, _)| u == r)
    }
}

impl Service {
    /// Starts the CLI's own updater, or queues it while runs use the CLI.
    pub(crate) fn upgrade_cli(&self, runtime: Runtime) -> Reply {
        let state = self.state();
        let mut upgrades = self.updates().upgrades.lock().unwrap();
        if upgrades.iter().any(|(r, _)| *r == runtime) {
            return json(UpgradeAnswer::AlreadyPending);
        }
        let busy = self.agents_using(&state, &runtime);
        if !busy.is_empty() {
            upgrades.push((runtime, Phase::Queued));
            return json(UpgradeAnswer::UpgradeQueued { waiting_on: busy });
        }
        upgrades.push((runtime.clone(), Phase::Running));
        tokio::spawn(self.clone().run_upgrade(runtime));
        json(UpgradeAnswer::UpgradeStarted)
    }

    fn agents_using(&self, state: &State, runtime: &Runtime) -> Vec<String> {
        let db = self.db();
        let mut names: Vec<String> = Vec::new();
        for run in state.live.keys() {
            let Ok(agent) = db.store.run(*run).and_then(|r| db.store.agent(r.agent)) else {
                continue;
            };
            if agent.spec.runtime == *runtime && !names.contains(&agent.spec.name) {
                names.push(agent.spec.name);
            }
        }
        names
    }

    /// Starts each queued upgrade whose CLI no run uses any more. The
    /// caller holds the state lock.
    pub(crate) fn start_due_upgrades(&self, state: &State) {
        let mut upgrades = self.updates().upgrades.lock().unwrap();
        for (runtime, phase) in upgrades.iter_mut() {
            if *phase == Phase::Queued && self.agents_using(state, runtime).is_empty() {
                *phase = Phase::Running;
                tokio::spawn(self.clone().run_upgrade(runtime.clone()));
            }
        }
    }

    /// Whether the job's CLI is being upgraded or waits to be.
    pub(crate) fn held_for_upgrade(&self, db: &Db, job: &Job) -> Option<Runtime> {
        let runtime = db.store.agent(job.agent).ok()?.spec.runtime;
        self.updates().upgrading(&runtime).then_some(runtime)
    }

    /// Says once in each held run's thread why it waits.
    pub(crate) fn tell_held(&self, db: &mut Db, held: Vec<(Job, Runtime)>) {
        let mut told = self.updates().told.lock().unwrap();
        for (job, runtime) in held {
            if told.insert(job.run, runtime.clone()).is_some() {
                continue;
            }
            let body = format!("Waiting for the {} upgrade.", runtime.label());
            if let Err(e) = self.add_message(db, job.thread, Author::System, &body, Some(job.run)) {
                log(e);
            }
        }
    }

    async fn run_upgrade(self, runtime: Runtime) {
        let ok = self.upgrade(&runtime).await;
        let info = probe_one(&runtime, self.bins()).await;
        if ok {
            let now = chrono::Utc::now().timestamp_millis();
            self.updates().record(&runtime, UpdateState::UpToDate, now);
            self.save_updates();
        }
        let mut infos = self.known_runtimes();
        match infos.iter_mut().find(|i| i.runtime == runtime) {
            Some(slot) => *slot = info.clone(),
            None => infos.push(info.clone()),
        }
        let infos = self.remember_runtimes(infos);
        {
            let mut db = self.db();
            self.publish_global(
                &mut db,
                ServerMsg::UpgradeDone {
                    runtime: runtime.clone(),
                    ok,
                    version: info.version,
                },
            );
            self.publish_global(&mut db, ServerMsg::RuntimesChanged { runtimes: infos });
        }
        let updates = self.updates();
        updates
            .upgrades
            .lock()
            .unwrap()
            .retain(|(r, _)| *r != runtime);
        updates.told.lock().unwrap().retain(|_, r| *r != runtime);
        self.start_ready();
    }

    /// At normal priority, since someone waits for it. Every line it
    /// prints goes to clients.
    async fn upgrade(&self, runtime: &Runtime) -> bool {
        let spec = spec(runtime);
        let say = |line: String| {
            let mut db = self.db();
            self.publish_global(
                &mut db,
                ServerMsg::UpgradeOutput {
                    runtime: runtime.clone(),
                    line,
                },
            );
        };
        let Some(bin) = find_bin(&bin_of(runtime, self.bins())) else {
            say(format!("{} isn't installed.", spec.bin));
            return false;
        };
        let child = Command::new(&bin)
            .args(spec.upgrade)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                say(format!("Couldn't start {}: {e}", spec.bin));
                return false;
            }
        };
        let mut out = child.stdout.take().map(|o| BufReader::new(o).lines());
        let mut err = child.stderr.take().map(|e| BufReader::new(e).lines());
        // Children it leaves behind can hold the pipes open, so its exit
        // ends the upgrade, and the whole group goes with it.
        let group = child.id().map(|p| nix::unistd::Pid::from_raw(p as i32));
        let read = async {
            let mut ok = None;
            loop {
                let line = tokio::select! {
                    s = child.wait(), if ok.is_none() => {
                        ok = Some(s.is_ok_and(|s| s.success()));
                        None
                    }
                    l = async { out.as_mut().unwrap().next_line().await }, if out.is_some() => {
                        l.ok().flatten().or_else(|| { out = None; None })
                    }
                    l = async { err.as_mut().unwrap().next_line().await }, if err.is_some() => {
                        l.ok().flatten().or_else(|| { err = None; None })
                    }
                    _ = tokio::time::sleep(DRAIN), if ok.is_some() => break,
                };
                if let Some(line) = line.filter(|l| !l.trim().is_empty()) {
                    say(line);
                }
                if ok.is_some() && out.is_none() && err.is_none() {
                    break;
                }
            }
            ok.unwrap_or(false)
        };
        let done = tokio::time::timeout(UPGRADE_LIMIT, read).await;
        if let Some(group) = group {
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        }
        match done {
            Ok(ok) => ok,
            Err(_) => {
                say(format!(
                    "{} didn't finish within {} minutes and was stopped.",
                    spec.bin,
                    UPGRADE_LIMIT.as_secs() / 60
                ));
                false
            }
        }
    }
}

fn key(r: &Runtime) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_output_is_read() {
        assert_eq!(
            parse_check(
                r#"{"currentVersion":"1.0.104","latestVersion":"1.0.112","updateAvailable":true}"#
            ),
            UpdateState::Available {
                to: Some("1.0.112".into())
            }
        );
        assert_eq!(
            parse_check(r#"{"updateAvailable":false}"#),
            UpdateState::UpToDate
        );
        assert_eq!(
            parse_check("Grok Build is up to date."),
            UpdateState::UpToDate
        );
    }

    #[test]
    fn a_failed_check_keeps_the_last_good_time() {
        let u = Updates::default();
        u.record(&Runtime::Grok, UpdateState::UpToDate, 10);
        u.record(&Runtime::Grok, UpdateState::CouldntCheck, 20);
        let mut infos = vec![RuntimeInfo::missing(Runtime::Grok)];
        u.apply(&mut infos);
        assert_eq!(infos[0].update, Some(UpdateState::CouldntCheck));
        assert_eq!(infos[0].checked_at, Some(10));
        assert_eq!(u.last_checked(), Some(10));
    }
}
