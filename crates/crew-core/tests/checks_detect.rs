use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::time::Instant;

use crew_core::checks::{
    Change, Check, CheckKind, REPORT, Reading, Runner, detect, detect_in, reconcile,
};

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn node(root: &Path, scripts: &str, dev: &str) {
    write(
        root,
        "package.json",
        &format!(r#"{{"name":"web","scripts":{{{scripts}}},"devDependencies":{{{dev}}}}}"#),
    );
}

fn by_id<'a>(checks: &'a [Check], id: &str) -> &'a Check {
    checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("no check {id} in {:?}", ids(checks)))
}

fn ids(checks: &[Check]) -> Vec<&str> {
    checks.iter().map(|c| c.id.as_str()).collect()
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

const WEB_SCRIPTS: &str = r#""test":"jest","build":"tsc && vite build","lint":"eslint .","typecheck":"tsc --noEmit","dev":"vite""#;

#[test]
fn pnpm_scripts_become_checks() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, r#""jest":"30.0.0""#);
    write(tmp.path(), "pnpm-lock.yaml", "");
    let found = detect(tmp.path());
    assert_eq!(ids(&found.checks), ["tests", "build", "lint", "typecheck"]);
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.command, argv(&["pnpm", "run", "test"]));
    assert_eq!(tests.kind, CheckKind::Tests);
    assert_eq!(tests.runner, Some(Runner::Jest));
    assert_eq!(tests.reading, Reading::Text);
    assert!(tests.allow_filter);
    assert_eq!(tests.timeout_secs, 600);
    assert!(tests.on && tests.cache);
    for id in ["build", "lint", "typecheck"] {
        let check = by_id(&found.checks, id);
        assert_eq!(check.reading, Reading::Structured, "{id}");
        assert!(!check.allow_filter, "{id}");
    }
    assert_eq!(
        by_id(&found.checks, "build").command,
        argv(&["pnpm", "run", "build"])
    );
    assert_eq!(by_id(&found.checks, "build").runner, Some(Runner::Tsc));
    assert_eq!(by_id(&found.checks, "lint").runner, Some(Runner::Eslint));
    assert_eq!(
        by_id(&found.checks, "lint").report_flags,
        argv(&["--format", "json", "--output-file", REPORT])
    );
    assert_eq!(by_id(&found.checks, "lint").kind, CheckKind::Lint);
    assert_eq!(by_id(&found.checks, "typecheck").kind, CheckKind::Typecheck);
    assert!(
        found
            .manifests
            .iter()
            .any(|(p, _)| p.ends_with("package.json"))
    );
}

#[test]
fn package_manager_comes_from_the_lockfile() {
    for (lock, pm) in [
        (Some("pnpm-lock.yaml"), "pnpm"),
        (Some("yarn.lock"), "yarn"),
        (Some("bun.lockb"), "bun"),
        (None, "npm"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        node(tmp.path(), r#""test":"jest""#, "");
        if let Some(lock) = lock {
            write(tmp.path(), lock, "");
        }
        let found = detect(tmp.path());
        assert_eq!(
            found.checks[0].command,
            argv(&[pm, "run", "test"]),
            "{lock:?}"
        );
    }
}

#[test]
fn tool_names_follow_the_kind() {
    assert_eq!(CheckKind::Tests.tool(), "run_tests");
    assert_eq!(CheckKind::Build.tool(), "run_build");
    for kind in [CheckKind::Lint, CheckKind::Typecheck, CheckKind::Other] {
        assert_eq!(kind.tool(), "run_check");
    }
}

#[test]
fn jest_without_junit_suggests_it() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, r#""jest":"30.0.0""#);
    write(tmp.path(), "pnpm-lock.yaml", "");
    let found = detect(tmp.path());
    assert_eq!(found.suggestions.len(), 1, "{:?}", found.suggestions);
    let s = &found.suggestions[0];
    assert_eq!(s.check_id, "tests");
    assert_eq!(s.command, argv(&["pnpm", "add", "-D", "jest-junit"]));
    assert_eq!(s.reading_after, Reading::Structured);
    assert_eq!(
        s.text,
        "Install `jest-junit` to get exact test names and summaries about 40% smaller. It's a dev dependency, about 30 KB."
    );
    assert_eq!(s.changes, argv(&["package.json", "pnpm-lock.yaml"]));

    let tmp = tempfile::tempdir().unwrap();
    node(
        tmp.path(),
        WEB_SCRIPTS,
        r#""jest":"30.0.0","jest-junit":"16.0.0""#,
    );
    write(tmp.path(), "pnpm-lock.yaml", "");
    let found = detect(tmp.path());
    assert!(found.suggestions.is_empty(), "{:?}", found.suggestions);
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.reading, Reading::Structured);
    assert!(!tests.report_flags.is_empty());
}

#[test]
fn a_compound_jest_script_gets_no_reporter_flags() {
    for deps in [
        r#""jest":"30.0.0","jest-junit":"16.0.0""#,
        r#""jest":"30.0.0""#,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        node(tmp.path(), r#""test":"jest --ci && node after.js""#, deps);
        write(tmp.path(), "pnpm-lock.yaml", "");
        let found = detect(tmp.path());
        let tests = by_id(&found.checks, "tests");
        assert_eq!(tests.runner, Some(Runner::Jest));
        assert_eq!(tests.reading, Reading::Text);
        assert!(tests.report_flags.is_empty(), "{:?}", tests.report_flags);
        assert!(found.suggestions.is_empty(), "{:?}", found.suggestions);
    }
}

#[test]
fn vitest_uses_its_junit_reporter() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), r#""test":"vitest run""#, r#""vitest":"3.0.0""#);
    let found = detect(tmp.path());
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.runner, Some(Runner::Vitest));
    assert_eq!(
        tests.report_flags,
        argv(&["--reporter=junit", &format!("--outputFile={REPORT}")])
    );
    assert_eq!(tests.reading, Reading::Structured);
    assert!(found.suggestions.is_empty());
}

#[test]
fn test_runner_falls_back_to_dev_dependencies() {
    let tmp = tempfile::tempdir().unwrap();
    node(
        tmp.path(),
        r#""test":"node scripts/test.js""#,
        r#""vitest":"3.0.0""#,
    );
    let found = detect(tmp.path());
    assert_eq!(by_id(&found.checks, "tests").runner, Some(Runner::Vitest));
}

fn cargo_root() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Cargo.toml", "[package]\nname = \"app\"\n");
    tmp
}

#[test]
fn cargo_project() {
    let tmp = cargo_root();
    let no_nextest = OsStr::new("");
    let found = detect_in(tmp.path(), no_nextest);
    assert_eq!(ids(&found.checks), ["tests", "build", "clippy"]);
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.command, argv(&["cargo", "test"]));
    assert_eq!(tests.runner, Some(Runner::CargoTest));
    assert_eq!(tests.reading, Reading::Text);
    assert!(tests.allow_filter);
    for id in ["build", "clippy"] {
        let check = by_id(&found.checks, id);
        assert_eq!(check.report_flags, argv(&["--message-format=json"]), "{id}");
        assert_eq!(check.reading, Reading::Structured, "{id}");
    }
    assert_eq!(by_id(&found.checks, "clippy").kind, CheckKind::Lint);
    assert_eq!(
        by_id(&found.checks, "clippy").command,
        argv(&["cargo", "clippy"])
    );
    assert_eq!(found.suggestions.len(), 1);
    assert_eq!(
        found.suggestions[0].command,
        argv(&["cargo", "install", "cargo-nextest", "--locked"])
    );
    assert!(found.suggestions[0].changes.is_empty());

    let bin = tempfile::tempdir().unwrap();
    let nextest = bin.path().join("cargo-nextest");
    fs::write(&nextest, "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&nextest, fs::Permissions::from_mode(0o755)).unwrap();
    let found = detect_in(tmp.path(), bin.path().as_os_str());
    assert!(found.suggestions.is_empty());
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.runner, Some(Runner::CargoNextest));
    assert_eq!(tests.command, argv(&["cargo", "nextest", "run"]));
    assert_eq!(tests.reading, Reading::Structured);
}

#[test]
fn pyproject_pytest() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "pyproject.toml",
        "[project]\nname = \"api\"\n[dependency-groups]\ndev = [\"pytest>=8\"]\n",
    );
    write(tmp.path(), "uv.lock", "");
    let found = detect(tmp.path());
    assert_eq!(ids(&found.checks), ["tests"]);
    let tests = &found.checks[0];
    assert_eq!(tests.command, argv(&["uv", "run", "pytest"]));
    assert_eq!(tests.runner, Some(Runner::Pytest));
    assert_eq!(tests.report_flags, argv(&[&format!("--junitxml={REPORT}")]));
    assert_eq!(tests.reading, Reading::Structured);
}

#[test]
fn a_missing_pytest_is_added_with_the_projects_own_tool() {
    let bin = tempfile::tempdir().unwrap();
    for tool in ["uv", "poetry"] {
        let p = bin.path().join(tool);
        fs::write(&p, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let path = bin.path().as_os_str();
    let base = "[project]\nname = \"api\"\ndependencies = [\"pytest\"]\n";
    for (extra, want) in [
        (
            "[tool.uv]\n",
            Some(("uv add --dev pytest", "pyproject.toml uv.lock")),
        ),
        (
            "[tool.poetry]\nname = \"api\"\n",
            Some((
                "poetry add --group dev pytest",
                "pyproject.toml poetry.lock",
            )),
        ),
        ("", None),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "pyproject.toml", &format!("{base}{extra}"));
        let found = detect_in(tmp.path(), path);
        let tests = by_id(&found.checks, "tests");
        assert!(!tests.on, "off until pytest is found");
        let got = found
            .suggestions
            .first()
            .map(|s| (s.command.join(" "), s.changes.join(" ")));
        assert_eq!(
            got,
            want.map(|(c, f)| (c.to_string(), f.to_string())),
            "{extra:?}"
        );
        assert!(
            found
                .suggestions
                .iter()
                .all(|s| !s.command.contains(&"pip".to_string()))
        );
    }
}

#[test]
fn go_mod() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "go.mod", "module example.com/app\n");
    let found = detect(tmp.path());
    assert_eq!(ids(&found.checks), ["tests", "build"]);
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.command, argv(&["go", "test", "./..."]));
    assert_eq!(tests.report_flags, argv(&["-json"]));
    assert_eq!(tests.reading, Reading::Structured);
    assert_eq!(
        by_id(&found.checks, "build").command,
        argv(&["go", "build", "./..."])
    );
}

#[test]
fn makefile_targets() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Makefile",
        ".PHONY: test check\nCC := cc\ntest: build\n\t./run-tests\ncheck:\n\t./lint\ne2e:\n\tnpx playwright test\n%.o: %.c\n\t$(CC) -c $<\n",
    );
    let found = detect(tmp.path());
    assert_eq!(ids(&found.checks), ["tests", "check", "e2e"]);
    let tests = by_id(&found.checks, "tests");
    assert_eq!(tests.kind, CheckKind::Tests);
    assert_eq!(tests.command, argv(&["make", "test"]));
    assert_eq!(tests.reading, Reading::Basic);
    assert!(!tests.allow_filter);
    assert_eq!(by_id(&found.checks, "check").kind, CheckKind::Other);
    assert_eq!(by_id(&found.checks, "e2e").name, "E2E tests");
}

#[test]
fn makefile_does_not_repeat_a_manifest_check() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), r#""test":"jest""#, "");
    write(tmp.path(), "Makefile", "test:\n\tnpm test\n");
    let found = detect(tmp.path());
    assert_eq!(ids(&found.checks), ["tests"]);
    assert_eq!(found.checks[0].command, argv(&["npm", "run", "test"]));
}

#[test]
fn pnpm_workspace_lists_packages() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "pnpm-lock.yaml", "");
    write(
        tmp.path(),
        "pnpm-workspace.yaml",
        "packages:\n  - 'apps/*'\n  - \"packages/ui\"\n",
    );
    node(
        tmp.path(),
        r#""test":"turbo run test","lint":"turbo run lint""#,
        "",
    );
    for (pkg, scripts) in [
        ("apps/web", r#""test":"vitest run","build":"vite build""#),
        ("apps/api", r#""test":"jest""#),
        ("packages/ui", r#""lint":"eslint src""#),
    ] {
        write(
            tmp.path(),
            &format!("{pkg}/package.json"),
            &format!(r#"{{"scripts":{{{scripts}}}}}"#),
        );
    }
    let found = detect(tmp.path());
    assert_eq!(
        ids(&found.checks),
        [
            "tests",
            "lint",
            "apps-api.tests",
            "apps-web.tests",
            "apps-web.build",
            "packages-ui.lint"
        ]
    );
    let web = by_id(&found.checks, "apps-web.tests");
    assert_eq!(web.package.as_deref(), Some("apps/web"));
    assert_eq!(web.command, argv(&["pnpm", "run", "test"]));
    assert_eq!(by_id(&found.checks, "tests").package, None);
    let jest = found
        .suggestions
        .iter()
        .find(|s| s.check_id == "apps-api.tests")
        .expect("jest-junit for apps/api");
    assert_eq!(
        jest.command,
        argv(&["pnpm", "--dir", "apps/api", "add", "-D", "jest-junit"])
    );
    assert_eq!(
        jest.changes,
        argv(&["apps/api/package.json", "pnpm-lock.yaml"])
    );
}

#[test]
fn empty_folder_has_no_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let found = detect(tmp.path());
    assert!(found.checks.is_empty());
    assert!(found.suggestions.is_empty());
    assert!(found.manifests.is_empty());
}

#[test]
fn broken_package_json_has_no_checks() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "package.json", "{ not json");
    assert!(detect(tmp.path()).checks.is_empty());
}

#[test]
fn reconcile_reports_added_removed_and_runner_changes() {
    let old = tempfile::tempdir().unwrap();
    node(old.path(), WEB_SCRIPTS, "");
    let stored = detect(old.path()).checks;

    let new = tempfile::tempdir().unwrap();
    node(
        new.path(),
        r#""test":"vitest run","build":"tsc && vite build","lint":"eslint .","e2e":"playwright test""#,
        "",
    );
    let fresh = detect(new.path());
    let mut changes = reconcile(&stored, &fresh);
    changes.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(changes.len(), 3, "{changes:?}");
    assert!(changes.contains(&Change::RunnerChanged {
        id: "tests".into(),
        from: Runner::Jest,
        to: Runner::Vitest,
    }));
    assert!(changes.contains(&Change::Removed("typecheck".into())));
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, Change::Added(check) if check.id == "e2e"))
    );
}

#[test]
fn reconcile_keeps_checks_the_person_added() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), r#""test":"jest""#, "");
    let fresh = detect(tmp.path());
    let mut stored = fresh.checks.clone();
    let mut custom = stored[0].clone();
    custom.id = "custom.smoke".into();
    stored.push(custom);
    assert!(reconcile(&stored, &fresh).is_empty());
}

#[test]
fn detection_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, r#""jest":"30.0.0""#);
    write(tmp.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    write(tmp.path(), "go.mod", "module x\n");
    let empty = tempfile::tempdir().unwrap();
    let found = detect_in(tmp.path(), empty.path().as_os_str());
    assert!(
        found
            .checks
            .iter()
            .any(|c| c.runner == Some(Runner::CargoClippy))
    );
    assert!(
        !found
            .checks
            .iter()
            .any(|c| c.runner == Some(Runner::CargoNextest))
    );
    assert_eq!(by_id(&found.checks, "tests").runner, Some(Runner::Jest));
}

#[test]
fn detection_is_fast() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, "");
    write(tmp.path(), "Cargo.toml", "[package]\n");
    write(tmp.path(), "Makefile", "test:\n\ttrue\n");
    detect(tmp.path());
    // The fastest of a few rounds, so other work on the machine doesn't count.
    let took = (0..5).map(|_| {
        let start = Instant::now();
        for _ in 0..10 {
            detect(tmp.path());
        }
        start.elapsed()
    });
    let took = took.min().unwrap();
    assert!(took.as_millis() < 200, "{took:?}");
}

#[test]
fn checks_round_trip_through_json() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, "");
    let checks = detect(tmp.path()).checks;
    let json = serde_json::to_string(&checks).unwrap();
    let back: Vec<Check> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, checks);
}

#[test]
fn argv_adds_report_flags_then_one_filter_element() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), r#""test":"vitest run""#, "");
    let tests = detect(tmp.path()).checks.remove(0);
    assert_eq!(
        tests.argv("/s/test-1.xml", Some("auth; rm -rf ~")),
        argv(&[
            "npm",
            "run",
            "test",
            "--",
            "--reporter=junit",
            "--outputFile=/s/test-1.xml",
            "auth; rm -rf ~"
        ])
    );
    assert!(tests.writes_report());

    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "go.mod", "module x\n");
    let go = detect(tmp.path()).checks.remove(0);
    assert_eq!(
        go.argv("r", Some("TestLogin")),
        argv(&["go", "test", "./...", "-json", "-run", "TestLogin"])
    );
    assert!(!go.writes_report());
}

#[test]
fn store_keeps_checks_and_dismissed_suggestions() {
    use crew_core::store::Store;
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project("web", Path::new("/work/web"), "main")
        .unwrap();
    assert_eq!(store.checks(project).unwrap(), None);
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, "");
    let checks = detect(tmp.path()).checks;
    store.set_checks(project, Some(&checks)).unwrap();
    assert_eq!(store.checks(project).unwrap(), Some(checks));
    store.set_checks(project, None).unwrap();
    assert_eq!(store.checks(project).unwrap(), None);

    assert!(store.dismissed_suggestions(project).unwrap().is_empty());
    store
        .dismiss_suggestion(project, "tests:jest-junit")
        .unwrap();
    store
        .dismiss_suggestion(project, "tests:jest-junit")
        .unwrap();
    assert_eq!(
        store.dismissed_suggestions(project).unwrap(),
        ["tests:jest-junit"]
    );
    store
        .undismiss_suggestion(project, "tests:jest-junit")
        .unwrap();
    assert!(store.dismissed_suggestions(project).unwrap().is_empty());
    store.dismiss_suggestion(project, "a").unwrap();
    store.clear_dismissed(project).unwrap();
    assert!(store.dismissed_suggestions(project).unwrap().is_empty());
}

#[test]
fn check_runs_are_kept_and_totalled_in_one_query() {
    use crew_core::checks::{CheckRun, CheckRunKind, CheckState};
    use crew_core::ids::{RunId, ThreadId};
    use crew_core::store::Store;
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project("web", Path::new("/work/web"), "main")
        .unwrap();
    let thread = ThreadId::new();
    let row = |at: i64, kind: CheckRunKind, cached: bool, full: u64, summary: u64| CheckRun {
        key: "test-1".into(),
        run: RunId::new(),
        thread,
        project,
        check_id: "tests".into(),
        name: "Tests".into(),
        tool: "run_tests".into(),
        kind,
        started_at_ms: at,
        secs: 3,
        state: CheckState::Failed,
        cached,
        timed_out: false,
        reading: Reading::Text,
        tokens_full: full,
        tokens_summary: summary,
        log: Some("/s/test-1.log".into()),
        summary: String::new(),
        failures: 0,
        total: 0,
        cant_start: None,
        reminded: false,
        command: String::new(),
        filter: None,
        log_lines: 0,
        warnings: 0,
    };
    store
        .add_check_run(&row(100, CheckRunKind::Check, false, 18_000, 300))
        .unwrap();
    store
        .add_check_run(&row(200, CheckRunKind::Check, true, 18_000, 40))
        .unwrap();
    store
        .add_check_run(&row(300, CheckRunKind::Shell, false, 9_000, 9_000))
        .unwrap();
    store
        .add_check_run(&row(5_000, CheckRunKind::Check, false, 1_000, 10))
        .unwrap();
    let s = store.check_savings(Some(project), 0, 1_000).unwrap();
    assert_eq!((s.checks, s.cached), (2, 1));
    assert_eq!(s.tokens_full - s.tokens_summary, 18_000 - 300 + 18_000 - 40);
    assert_eq!((s.shell_runs, s.shell_tokens), (1, 9_000));
    assert_eq!(store.check_savings(None, 0, 10_000).unwrap().checks, 3);
    let rows = store.check_runs_of_thread(thread).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].1.state, CheckState::Failed);
    assert_eq!(rows[2].1.kind, CheckRunKind::Shell);
    assert_eq!(store.check_runs_of_project(project, 250).unwrap().len(), 2);
    // A cache hit made no log, so the table's last run stays the real one.
    store
        .add_check_run(&row(6_000, CheckRunKind::Check, true, 0, 40))
        .unwrap();
    let last = store.last_check_runs(project).unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].started_at_ms, 5_000);
}

#[test]
fn block_covers_each_package_managers_short_form() {
    let tmp = tempfile::tempdir().unwrap();
    node(tmp.path(), WEB_SCRIPTS, r#""jest":"30.0.0""#);
    let found = detect(tmp.path());
    let mut tests = by_id(&found.checks, "tests").clone();
    for (pm, short) in [
        ("pnpm", Some("pnpm test")),
        ("npm", Some("npm test")),
        ("yarn", Some("yarn test")),
        ("bun", Some("bun test")),
        ("make", None),
    ] {
        tests.command = argv(&[pm, "run", "test"]);
        let mut want = vec![format!("{pm} run test")];
        want.extend(short.map(str::to_string));
        assert_eq!(tests.block_forms(), want);
    }
    tests.command = argv(&["npm", "run", "lint"]);
    assert_eq!(tests.block_forms(), argv(&["npm run lint"]));
    tests.command = argv(&["pnpm", "run", "lint"]);
    assert_eq!(tests.block_forms(), argv(&["pnpm run lint", "pnpm lint"]));
}

#[test]
fn cargo_workspace_gets_a_check_per_member() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\n  \"crates/*\",\n  \"tools/gen\",\n]\nexclude = [\"crates/old\"]\n\n[workspace.dependencies]\nserde = \"1\"\n",
    );
    write(
        tmp.path(),
        "crates/core/Cargo.toml",
        "[package]\nname = \"app-core\"\nversion = \"0.1.0\"\n\n[dependencies]\nname = \"x\"\n",
    );
    write(
        tmp.path(),
        "crates/cli/Cargo.toml",
        "[package]\nname = \"app-cli\"\n",
    );
    write(
        tmp.path(),
        "crates/old/Cargo.toml",
        "[package]\nname = \"old\"\n",
    );
    write(tmp.path(), "crates/notes/README.md", "no crate here");
    write(
        tmp.path(),
        "tools/gen/Cargo.toml",
        "[package]\nname = \"gen\"\n",
    );
    let found = detect_in(tmp.path(), OsStr::new(""));
    let tests: Vec<(&str, Option<&str>, Vec<String>)> = found
        .checks
        .iter()
        .filter(|c| c.kind == CheckKind::Tests)
        .map(|c| (c.id.as_str(), c.package.as_deref(), c.command.clone()))
        .collect();
    assert_eq!(
        tests,
        [
            ("tests", None, argv(&["cargo", "test"])),
            (
                "crates-cli.tests",
                Some("crates/cli"),
                argv(&["cargo", "test", "-p", "app-cli"])
            ),
            (
                "crates-core.tests",
                Some("crates/core"),
                argv(&["cargo", "test", "-p", "app-core"])
            ),
            (
                "tools-gen.tests",
                Some("tools/gen"),
                argv(&["cargo", "test", "-p", "gen"])
            ),
        ]
    );
    let cli: Vec<&Check> = found
        .checks
        .iter()
        .filter(|c| c.package.as_deref() == Some("crates/cli"))
        .collect();
    assert_eq!(cli.len(), 3, "tests, build and clippy");
    assert_eq!(cli[1].command, argv(&["cargo", "build", "-p", "app-cli"]));
    assert_eq!(cli[1].report_flags, argv(&["--message-format=json"]));
    assert_eq!(cli[2].command, argv(&["cargo", "clippy", "-p", "app-cli"]));
    assert!(cli[0].allow_filter);
    assert_eq!(found.suggestions.len(), 1, "one nextest suggestion");

    let single = cargo_root();
    let found = detect_in(single.path(), OsStr::new(""));
    assert!(found.checks.iter().all(|c| c.package.is_none()));
}
