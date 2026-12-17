use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::agent::Runtime;
use crew_proto::UpdateState;
use crewd::cli_updates::{check, every, merge};
use crewd::runtimes::{detect, spec};
use crewd::service::CliBins;

/// Copies the fake `name` into a folder of its own, so its state is the test's alone.
fn fake(dir: &Path, name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fake/{name}.sh"));
    let folder = dir.join(name);
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let bin = folder.join(name);
    std::fs::copy(src, &bin).unwrap();
    bin
}

fn state(bin: &Path, file: &str, body: &str) {
    std::fs::write(bin.parent().unwrap().join("state").join(file), body).unwrap();
}

fn bins(dir: &Path) -> CliBins {
    CliBins {
        claude: Some(dir.join("no-claude")),
        codex: Some(dir.join("no-codex")),
        grok: Some(fake(dir, "grok")),
        agy: Some(fake(dir, "agy")),
        ..CliBins::default()
    }
}

#[tokio::test]
async fn detects_four_runtimes_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let found = detect(&bins(tmp.path())).await;
    let order: Vec<Runtime> = found.iter().map(|r| r.runtime.clone()).collect();
    assert_eq!(order, Runtime::ALL.to_vec());
    let grok = &found[2];
    assert!(grok.installed);
    assert_eq!(grok.version.as_deref(), Some("1.0.104"));
    assert_eq!(grok.signed_in, Some(true));
    let ids: Vec<&str> = grok.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["grok-4.7", "grok-4.7-build-fast", "grok-4.6"]);
    assert_eq!(found[3].version.as_deref(), Some("1.5.32"));
    assert_eq!(found[3].signed_in, Some(true));
    assert!(found.iter().all(|r| !r.install_url.is_empty()));
}

#[tokio::test]
async fn grok_signed_out_reads_not_authenticated() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = bins(tmp.path());
    state(bins.grok.as_ref().unwrap(), "signed_out", "");
    let grok = &detect(&bins).await[2];
    assert_eq!(grok.signed_in, Some(false));
    assert!(grok.models.is_empty());
}

#[tokio::test]
async fn gemini_models_parse() {
    let tmp = tempfile::tempdir().unwrap();
    let gemini = &detect(&bins(tmp.path())).await[3];
    assert_eq!(gemini.models.len(), 4);
    assert_eq!(gemini.models[0].id, "gemini-4-hydrogen-high");
    assert_eq!(gemini.models[0].label, "Gemini 4 Hydrogen (High)");
}

#[tokio::test]
async fn gemini_signed_out_skips_models() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = bins(tmp.path());
    state(bins.agy.as_ref().unwrap(), "signed_out", "");
    let gemini = &detect(&bins).await[3];
    assert_eq!(gemini.signed_in, Some(false));
    let calls = std::fs::read_to_string(tmp.path().join("agy/state/calls")).unwrap();
    assert!(!calls.contains("models"), "{calls}");
}

#[tokio::test]
async fn missing_cli_is_not_installed_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = CliBins {
        claude: Some(tmp.path().join("a")),
        codex: Some(tmp.path().join("b")),
        grok: Some(tmp.path().join("c")),
        agy: Some(tmp.path().join("d")),
        ..CliBins::default()
    };
    let start = Instant::now();
    let found = detect(&bins).await;
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(found.len(), 4);
    assert!(found.iter().all(|r| !r.installed));
    assert_eq!(found[2].install_url, "https://x.ai/cli");
}

#[tokio::test]
async fn grok_update_available_parses() {
    let tmp = tempfile::tempdir().unwrap();
    let grok = fake(tmp.path(), "grok");
    let state = check(spec(&Runtime::Grok), &grok).await;
    assert_eq!(
        state,
        UpdateState::Available {
            to: Some("1.0.112".into())
        }
    );
}

#[tokio::test]
async fn offline_update_is_couldnt_check() {
    let tmp = tempfile::tempdir().unwrap();
    let grok = fake(tmp.path(), "grok");
    state(&grok, "offline", "");
    let state = check(spec(&Runtime::Grok), &grok).await;
    assert_eq!(state, UpdateState::CouldntCheck);
    // A known upgrade isn't forgotten over a failed check.
    let known = UpdateState::Available {
        to: Some("1.0.112".into()),
    };
    assert_eq!(merge(Some(&known), state.clone()), known);
    assert_eq!(
        merge(Some(&UpdateState::UpToDate), state),
        UpdateState::CouldntCheck
    );
}

#[tokio::test]
async fn a_cli_without_a_check_is_never_run_to_check() {
    let tmp = tempfile::tempdir().unwrap();
    let agy = fake(tmp.path(), "agy");
    let state = check(spec(&Runtime::Gemini), &agy).await;
    assert_eq!(state, UpdateState::CouldntCheck);
    assert!(!tmp.path().join("agy/state/calls").exists());
}

#[tokio::test(start_paused = true)]
async fn update_checks_run_every_six_hours() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let task = tokio::spawn(every(Duration::from_secs(6 * 3600), move || {
        let c = c.clone();
        async move {
            c.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let hour = Duration::from_secs(3600);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(count.load(Ordering::SeqCst), 1, "at launch");
    tokio::time::sleep(3 * hour).await;
    assert_eq!(count.load(Ordering::SeqCst), 1, "not at 3 h");
    tokio::time::sleep(3 * hour).await;
    assert_eq!(count.load(Ordering::SeqCst), 2, "at 6 h");
    task.abort();
}
