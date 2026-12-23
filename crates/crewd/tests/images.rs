use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_core::store::StoredRun;
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use crewd::{ServeOptions, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

fn fake_claude(dir: &Path) -> PathBuf {
    let path = dir.join("claude-fake.sh");
    let script = String::from(
        r#"#!/bin/sh
printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}\n'
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":400,"cache_read_input_tokens":89100,"cache_creation_input_tokens":500,"output_tokens":7}}}\n'
printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"total_cost_usd":0.25,"modelUsage":{"m":{"inputTokens":400,"outputTokens":70,"cacheReadInputTokens":89100,"cacheCreationInputTokens":500,"contextWindow":200000},"small":{"inputTokens":100,"outputTokens":30}},"session_id":"s"}\n'
"#,
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start() -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let claude = fake_claude(tmp.path());
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(claude),
                crew_mcp_bin: None,
                ..Default::default()
            };
            if let Err(e) = serve(&path, opts).await {
                panic!("serve failed: {e:#}");
            }
        });
        let sock = home.join("crewd.sock");
        timeout(WAIT, async {
            while UnixStream::connect(&sock).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crewd did not start");
        Daemon { tmp, home }
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    async fn client(&self) -> Client {
        let mut c = Client {
            stream: UnixStream::connect(self.home.join("crewd.sock"))
                .await
                .unwrap(),
            next_id: 1,
            pending: Vec::new(),
        };
        c.call(Request::Hello {
            version: PROTO_VERSION,
        })
        .await
        .unwrap();
        c
    }
}

struct Client {
    stream: UnixStream,
    next_id: u64,
    pending: Vec<ServerMsg>,
}

impl Client {
    async fn read(&mut self) -> ServerMsg {
        timeout(WAIT, read_frame(&mut self.stream))
            .await
            .expect("timed out waiting for crewd")
            .unwrap()
            .expect("connection closed")
    }

    async fn call(&mut self, req: Request) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        loop {
            match self.read().await {
                ServerMsg::Response { id: got, result } if got == id => return result,
                other => self.pending.push(other),
            }
        }
    }

    async fn ok<T: serde::de::DeserializeOwned>(&mut self, req: Request) -> T {
        serde_json::from_value(self.call(req).await.unwrap()).unwrap()
    }

    async fn runs(&mut self, thread: ThreadId) -> Vec<StoredRun> {
        let runs: Vec<StoredRun> = self.ok(Request::ListRuns { status: None }).await;
        runs.into_iter().filter(|r| r.thread == thread).collect()
    }
}

fn agent(name: &str, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: String::new(),
        runtime: Runtime::ClaudeCode,
        model: "claude-sonnet-4-6".into(),
        instructions: String::new(),
        permission_mode: mode,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 0,
        effort: None,
        compact_at: None,
    }
}

fn git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    }
}

async fn setup(d: &Daemon, c: &mut Client) -> ThreadId {
    let root = d.dir().join("repo");
    git_repo(&root);
    let project: ProjectId = c
        .ok(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let channel: ChannelId = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    for name in ["Forge", "Scout"] {
        let spec = agent(name, PermissionMode::EditFiles);
        let _: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec }).await;
    }
    let thread = c
        .ok(Request::CreateThread {
            channel,
            title: "work".into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();
    thread
}

async fn post(c: &mut Client, thread: ThreadId, body: &str, n: usize) {
    c.call(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    timeout(WAIT, async {
        loop {
            let runs = c.runs(thread).await;
            if runs.len() == n && runs.iter().all(|r| r.status == RunStatus::Done) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run did not end");
}

/// The first bytes of a PNG, which is all crewd looks at.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000IHDRfake";

async fn attach(
    c: &mut Client,
    thread: ThreadId,
    path: &Path,
    caption: &str,
) -> Result<serde_json::Value, String> {
    let run = c.runs(thread).await[0].id;
    c.call(Request::AttachImage {
        run,
        path: path.to_string_lossy().into_owned(),
        caption: caption.into(),
    })
    .await
}

#[tokio::test]
async fn a_screenshot_is_copied_and_kept_with_its_run() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("shot.png");
    std::fs::write(&shot, PNG).unwrap();

    let said = attach(&mut c, thread, &shot, "The Usage tab")
        .await
        .unwrap();
    assert_eq!(said, serde_json::json!("Attached."));
    std::fs::remove_file(&shot).unwrap();

    let image = timeout(WAIT, async {
        loop {
            if let Some(i) = c.pending.iter().find_map(|m| match m {
                ServerMsg::Event {
                    event: Event::Image { path, caption },
                    ..
                } => Some((path.clone(), caption.clone())),
                _ => None,
            }) {
                return i;
            }
            let m = c.read().await;
            c.pending.push(m);
        }
    })
    .await
    .expect("no image event");
    assert_eq!(image.1, "The Usage tab");
    let kept = PathBuf::from(&image.0);
    assert!(
        kept.starts_with(std::fs::canonicalize(&d.home).unwrap().join("images")),
        "{kept:?}"
    );
    assert_eq!(std::fs::read(&kept).unwrap(), PNG);
}

#[tokio::test]
async fn only_pictures_that_exist_are_attached() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let text = d.dir().join("notes.png");
    std::fs::write(&text, "not a picture").unwrap();

    let err = attach(&mut c, thread, &text, "x").await.unwrap_err();
    assert_eq!(err, "Only PNG and JPEG pictures can be attached.");
    // 0 × 5.
    std::fs::write(&text, b"GIF89a\0\0\x05\0\0\0\0").unwrap();
    let err = attach(&mut c, thread, &text, "x").await.unwrap_err();
    assert_eq!(err, "Only PNG and JPEG pictures can be attached.");
    let err = attach(&mut c, thread, &d.dir().join("gone.png"), "x")
        .await
        .unwrap_err();
    assert!(err.starts_with("Couldn't read "), "{err}");
}

#[tokio::test]
async fn a_run_attaches_twenty_pictures_at_most() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("shot.png");
    std::fs::write(&shot, PNG).unwrap();
    for _ in 0..20 {
        attach(&mut c, thread, &shot, "x").await.unwrap();
    }
    let err = attach(&mut c, thread, &shot, "x").await.unwrap_err();
    assert_eq!(err, "This run already has 20 pictures.");
}

#[tokio::test(flavor = "multi_thread")]
async fn special_files_are_refused_without_reading_them() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let fifo = d.dir().join("pipe.png");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let zero = d.dir().join("zero.png");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
    for path in [Path::new("/dev/zero"), &fifo, &zero] {
        let err = timeout(Duration::from_secs(5), attach(&mut c, thread, path, "x"))
            .await
            .unwrap_or_else(|_| panic!("attaching {path:?} hung"))
            .unwrap_err();
        assert_eq!(
            err, "Only PNG and JPEG pictures can be attached.",
            "{path:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_attaches_each_keep_their_picture() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let run = c.runs(thread).await[0].id;
    let mut shots = Vec::new();
    for i in 0..30 {
        let shot = d.dir().join(format!("shot-{i}.png"));
        std::fs::write(&shot, [PNG, format!("{i}").as_bytes()].concat()).unwrap();
        shots.push(shot);
    }
    let mut tasks = Vec::new();
    for shot in shots {
        let mut c = d.client().await;
        tasks.push(tokio::spawn(async move {
            c.call(Request::AttachImage {
                run,
                path: shot.to_string_lossy().into_owned(),
                caption: "x".into(),
            })
            .await
        }));
    }
    let mut attached = 0;
    for t in tasks {
        if t.await.unwrap().is_ok() {
            attached += 1;
        }
    }
    assert_eq!(attached, 20);
    let kept: std::collections::HashSet<Vec<u8>> =
        std::fs::read_dir(d.home.join("images").join(run.to_string()))
            .unwrap()
            .map(|e| std::fs::read(e.unwrap().path()).unwrap())
            .collect();
    assert_eq!(kept.len(), 20, "every attached picture is kept apart");
}

#[tokio::test]
async fn a_relative_path_is_read_from_the_agents_folder() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let folder = d.home.join("worktrees/demo/work");
    assert!(folder.is_dir(), "{folder:?}");
    std::fs::write(folder.join("shot.png"), PNG).unwrap();
    let said = attach(&mut c, thread, Path::new("shot.png"), "x").await;
    assert_eq!(said, Ok(serde_json::json!("Attached.")));
}

fn real_png(path: &Path, w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    });
    img.save_with_format(path, image::ImageFormat::Png).unwrap();
    std::fs::read(path).unwrap()
}

async fn view(
    c: &mut Client,
    thread: ThreadId,
    path: &Path,
    crop: Option<crew_proto::ImageCrop>,
) -> Result<crew_proto::ViewedImage, String> {
    let run = c.runs(thread).await[0].id;
    c.call(Request::ViewImage {
        run,
        path: path.to_string_lossy().into_owned(),
        crop,
    })
    .await
    .map(|v| serde_json::from_value(v).unwrap())
}

#[tokio::test]
async fn view_image_downscales_to_agent_size() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("big.png");
    real_png(&shot, 2880, 1800);

    let img = view(&mut c, thread, &shot, None).await.unwrap();
    assert_eq!((img.width, img.height), (1280, 800));
    assert_eq!((img.original_width, img.original_height), (2880, 1800));
    assert_eq!(img.mime, "image/jpeg");
    assert!(img.data.starts_with("/9j/"), "{}", &img.data[..8]);
}

#[tokio::test]
async fn view_image_crops_then_scales() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("big.png");
    real_png(&shot, 2880, 1800);

    let crop = crew_proto::ImageCrop {
        x: 100,
        y: 100,
        w: 2000,
        h: 1000,
    };
    let img = view(&mut c, thread, &shot, Some(crop)).await.unwrap();
    assert_eq!((img.width, img.height), (1280, 640));
    let outside = crew_proto::ImageCrop {
        x: 5000,
        y: 5000,
        w: 10,
        h: 10,
    };
    let err = view(&mut c, thread, &shot, Some(outside))
        .await
        .unwrap_err();
    assert_eq!(err, "That crop is outside the picture, which is 2880×1800.");
}

#[tokio::test]
async fn view_image_refuses_non_pictures() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let text = d.dir().join("notes.png");
    std::fs::write(&text, "not a picture").unwrap();

    let err = view(&mut c, thread, &text, None).await.unwrap_err();
    assert_eq!(err, "Only PNG and JPEG pictures can be viewed.");
}

#[tokio::test]
async fn attach_image_still_full_size() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("big.png");
    let bytes = real_png(&shot, 2880, 1800);

    attach(&mut c, thread, &shot, "big").await.unwrap();
    let kept = timeout(WAIT, async {
        loop {
            if let Some(p) = c.pending.iter().find_map(|m| match m {
                ServerMsg::Event {
                    event: Event::Image { path, .. },
                    ..
                } => Some(PathBuf::from(path)),
                _ => None,
            }) {
                return p;
            }
            let m = c.read().await;
            c.pending.push(m);
        }
    })
    .await
    .expect("no image event");
    assert_eq!(std::fs::read(kept).unwrap(), bytes);
}

#[tokio::test]
async fn view_image_keeps_its_saving_and_follows_agent_settings() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    let shot = d.dir().join("big.png");
    real_png(&shot, 2880, 1800);
    view(&mut c, thread, &shot, None).await.unwrap();
    {
        let store = crew_core::store::Store::open(&d.home.join("crew.db")).unwrap();
        let savings = store.check_savings(None, 0, i64::MAX).unwrap();
        assert_eq!(savings.images, 1);
        assert_eq!(
            savings.image_tokens_saved,
            crew_core::checks::image_tokens(2880, 1800)
                - crew_core::checks::image_tokens(1280, 800)
        );
    }

    let agent = c.runs(thread).await[0].agent;
    let settings = crew_core::checks::AgentChecks {
        screenshot_px: 0,
        crop: false,
        ..Default::default()
    };
    c.call(Request::SetAgentChecks {
        agent,
        checks: settings,
    })
    .await
    .unwrap();
    let full = view(&mut c, thread, &shot, None).await.unwrap();
    assert_eq!((full.width, full.height), (2880, 1800));
    let crop = crew_proto::ImageCrop {
        x: 0,
        y: 0,
        w: 10,
        h: 10,
    };
    let err = view(&mut c, thread, &shot, Some(crop)).await.unwrap_err();
    assert_eq!(err, "Cropping is off for this agent; ask without a crop.");
}
