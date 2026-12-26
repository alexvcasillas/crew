use std::path::{Path, PathBuf};

use crew_core::attachment::Attachment;
use crew_core::ids::RunId;
use crew_proto::Request;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ClipboardEntry, ClipboardItem, Entity, Image, ImageFormat,
    TestAppContext,
};

use super::add_project_tests::drop_path;
use super::attach::{AttachedFile, middle, opens};
use super::pictures::{Look, decode, decoded_of};
use super::test_ui::{
    bounds_of, click, has, hover, label_of, open_channel, press, type_text, wait_until,
};
use super::thread_tests::{World, go_to, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

/// A file crewd can't read.
pub(super) fn gone(name: &str) -> AttachedFile {
    AttachedFile {
        path: Path::new("/nowhere").join(name),
        name: name.into(),
        size: 1,
        pasted: false,
    }
}

struct Setup {
    tmp: tempfile::TempDir,
    _home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

impl Setup {
    fn start(cx: &mut TestAppContext) -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let home = short_home();
        let claude = fake_claude(tmp.path(), "exec sleep 60");
        let daemon = Daemon::start_with(home.path().to_path_buf(), claude);
        let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
        let (window, ws) = open_thread(cx, home.path(), &w);
        Setup {
            tmp,
            _home: home,
            _daemon: daemon,
            w,
            window,
            ws,
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.tmp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn drop(&self, cx: &mut TestAppContext, path: &Path) {
        let at = bounds_of(cx, self.window, "composer").unwrap().center();
        drop_path(cx, self.window, path, at);
    }

    fn chips(&self, cx: &mut TestAppContext) -> Vec<String> {
        (0..10)
            .map_while(|i| label_of(cx, self.window, format!("composer-file-{i}")))
            .collect()
    }

    fn wait_chips(&self, cx: &mut TestAppContext, names: &[&str]) {
        wait_until(cx, &format!("the chips {names:?}"), |cx| {
            self.chips(cx) == names
        });
    }

    fn sent(&self, cx: &mut TestAppContext) -> Vec<Attachment> {
        self.ws.read_with(cx, |ws, _| {
            ws.nav
                .thread
                .and_then(|t| ws.state().messages(t).last())
                .map(|m| m.attachments.clone())
                .unwrap_or_default()
        })
    }

    fn paste(&self, cx: &mut TestAppContext, item: ClipboardItem) {
        cx.write_to_clipboard(item);
        cx.update_window(self.window, |_, window, cx| {
            let composer = self.ws.read(cx).composer.clone();
            composer.update(cx, |c, cx| c.focus(window, cx));
        })
        .unwrap();
        press(cx, self.window, "cmd-v");
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        self.ws
            .read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
    }

    fn file_path(&self, cx: &mut TestAppContext, i: usize) -> PathBuf {
        self.ws
            .read_with(cx, |ws, cx| ws.composer.read(cx).files()[i].path.clone())
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 10, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[gpui_kit::test]
fn dropped_files_are_sent_without_text_and_shown_on_the_message(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let shot = s.file("shot.png", &png(400, 300));
    s.drop(cx, &shot);
    s.wait_chips(cx, &["shot.png"]);
    let notes = s.file("notes.md", b"# Notes");
    s.drop(cx, &notes);
    s.wait_chips(cx, &["shot.png", "notes.md"]);

    click(cx, s.window, "composer-send");
    wait_until(cx, "the message with its files", |cx| s.sent(cx).len() == 2);
    s.wait_chips(cx, &[]);
    let sent = s.sent(cx);
    assert_eq!(
        label_of(cx, s.window, format!("message-file-{}", sent[0].id)).as_deref(),
        Some("Open shot.png")
    );
    assert_eq!(
        label_of(cx, s.window, format!("message-file-{}", sent[1].id)).as_deref(),
        Some("Open notes.md")
    );
    wait_until(cx, "the thumbnail", |cx| {
        cx.update(|cx| !decoded_of(&sent[0].path, cx).is_empty())
    });

    std::fs::remove_file(&sent[1].path).unwrap();
    cx.update(|cx| cx.refresh_windows());
    wait_until(cx, "the file gone", |cx| {
        label_of(cx, s.window, format!("message-file-{}", sent[1].id)).as_deref()
            == Some("notes.md No longer available")
    });
}

#[gpui_kit::test]
fn a_refused_file_says_why_in_the_hint_line(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let packed = s.file("logs.tar.gz", b"\x1f\x8b\x08\0\0\0\0\0");
    s.drop(cx, &packed);
    wait_until(cx, "the reason", |cx| {
        label_of(cx, s.window, "composer-hint").is_some_and(|l| l.starts_with("logs.tar.gz is"))
    });
    assert!(s.chips(cx).is_empty());

    let notes = s.file("notes.md", b"# Notes");
    s.drop(cx, &notes);
    s.wait_chips(cx, &["notes.md"]);
    assert!(
        !label_of(cx, s.window, "composer-hint")
            .unwrap_or_default()
            .contains("logs.tar.gz")
    );
}

#[gpui_kit::test]
fn a_pasted_image_is_attached_and_text_still_pastes_as_text(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let image = Image::from_bytes(ImageFormat::Png, png(20, 10));
    s.paste(cx, ClipboardItem::new_image(&image));
    s.wait_chips(cx, &["Pasted image.png"]);
    s.paste(cx, ClipboardItem::new_image(&image));
    s.wait_chips(cx, &["Pasted image.png", "Pasted image 2.png"]);

    let both = ClipboardItem {
        entries: vec![
            ClipboardEntry::Image(image),
            ClipboardEntry::from("words".to_string()),
        ],
    };
    s.paste(cx, both);
    wait_until(cx, "the text", |cx| s.text(cx) == "words");
    assert_eq!(s.chips(cx).len(), 2);

    let pasted = s.file_path(cx, 0);
    assert!(pasted.is_file());
    click(cx, s.window, "composer-file-remove-0");
    s.wait_chips(cx, &["Pasted image 2.png"]);
    wait_until(cx, "its copy removed", |_| !pasted.exists());
}

#[gpui_kit::test]
fn files_stay_with_their_draft_and_come_back_when_refused(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let notes = s.file("notes.md", b"# Notes");
    s.drop(cx, &notes);
    s.wait_chips(cx, &["notes.md"]);
    open_channel(cx, s.window, s.w.channel);
    s.wait_chips(cx, &[]);
    go_to(cx, s.window, &s.ws, s.w.channel, s.w.thread);
    s.wait_chips(cx, &["notes.md"]);

    std::fs::remove_file(&notes).unwrap();
    click(cx, s.window, "composer-send");
    wait_until(cx, "crewd's refusal", |cx| {
        s.ws.read_with(cx, |ws, _| ws.last_error.is_some())
    });
    s.wait_chips(cx, &["notes.md"]);
    assert_eq!(
        label_of(cx, s.window, "composer-hint").as_deref(),
        Some("Can't read notes.md.")
    );
}

#[gpui_kit::test]
fn two_quick_messages_each_keep_their_own_files(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let image = Image::from_bytes(ImageFormat::Png, png(20, 10));
    s.paste(cx, ClipboardItem::new_image(&image));
    s.wait_chips(cx, &["Pasted image.png"]);
    let composer = s.ws.read_with(cx, |ws, _| ws.composer.clone());
    let pasted = composer.read_with(cx, |c, _| c.files().to_vec());
    let gone = AttachedFile {
        path: s.tmp.path().join("gone.md"),
        name: "gone.md".into(),
        size: 1,
        pasted: false,
    };
    // Both leave before crewd answers the first, which it refuses.
    for files in [vec![gone], pasted.clone()] {
        cx.update_window(s.window, |_, window, cx| {
            composer.update(cx, |c, cx| {
                c.set_files(files, cx);
                c.send(window, cx);
            });
        })
        .unwrap();
    }
    wait_until(cx, "the second message", |cx| s.sent(cx).len() == 1);
    assert_eq!(s.sent(cx)[0].name, "Pasted image.png");
    s.wait_chips(cx, &["gone.md"]);
    wait_until(cx, "the pasted copy removed", |_| !pasted[0].path.exists());
}

#[gpui_kit::test]
fn a_new_thread_with_only_a_picked_file_is_named_after_it(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let brief = s.file("Brief.pdf", b"%PDF-1.7");
    open_channel(cx, s.window, s.w.channel);
    cx.update_window(s.window, |_, window, cx| {
        s.ws.update(cx, |ws, cx| ws.new_thread(window, cx));
    })
    .unwrap();
    click(cx, s.window, "composer-attach");
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![brief])
    });
    s.wait_chips(cx, &["Brief.pdf"]);
    click(cx, s.window, "new-thread-start");
    wait_until(cx, "the new thread", |cx| {
        s.ws.read_with(cx, |ws, _| {
            ws.nav
                .thread
                .and_then(|t| ws.state().thread(t))
                .is_some_and(|t| t.title == "Brief.pdf")
        }) && s.sent(cx).len() == 1
    });
}

#[gpui_kit::test]
fn a_message_taken_back_brings_its_files(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    s.w.post("@Forge wait");
    let notes = s.file("notes.md", b"# Notes");
    s.drop(cx, &notes);
    s.wait_chips(cx, &["notes.md"]);
    type_text(cx, s.window, "@Forge read ");
    click(cx, s.window, "composer-send");
    let mut queued: Option<RunId> = None;
    wait_until(cx, "the queued message", |cx| {
        queued = s.ws.read_with(cx, |ws, _| {
            let last = ws.state().messages(s.w.thread).last()?;
            (last.attachments.len() == 1).then_some(())?;
            let runs = ws.state().thread_runs(s.w.thread);
            runs.iter()
                .find(|r| r.message == Some(last.id))
                .map(|r| r.id)
        });
        queued.is_some_and(|run| has(cx, s.window, format!("queued-{run}")))
    });
    let run = queued.unwrap();
    hover(cx, s.window, format!("queued-{run}"));
    click(cx, s.window, format!("queued-take-back-{run}"));
    s.wait_chips(cx, &["notes.md"]);
    assert_eq!(s.text(cx), "@Forge read");
    let () = s.w.ask(Request::StopThread { thread: s.w.thread });
}

#[test]
fn only_pictures_pdfs_and_plain_documents_open() {
    for name in [
        "a.PNG", "a.heic", "a.pdf", "a.docx", "a.md", "a.csv", "a.txt",
    ] {
        assert!(opens(name), "{name}");
    }
    for name in [
        "a.sh",
        "a.command",
        "a.html",
        "a.svg",
        "a.py",
        "a.doc",
        "a.xlsm",
        "a.webloc",
        "a.zip",
        "Makefile",
    ] {
        assert!(!opens(name), "{name}");
    }
}

#[test]
fn a_long_name_is_cut_in_the_middle() {
    assert_eq!(middle("notes.md"), "notes.md");
    let cut = middle("a-really-long-name-for-a-screenshot-of-the-login.png");
    assert!(
        cut.starts_with("a-really") && cut.ends_with("login.png"),
        "{cut}"
    );
    assert!(cut.chars().count() <= 32, "{cut}");
}

#[test]
fn thumbnails_are_cut_to_size_and_never_decode_a_huge_image() {
    let tmp = tempfile::tempdir().unwrap();
    let cut = |path: &Path| decode(path, 80, 48, Look::Cut);
    let path = tmp.path().join("a.png");
    std::fs::write(&path, png(400, 300)).unwrap();
    assert_eq!(cut(&path).unwrap().0.dimensions(), (80, 48));

    // 10,000 × 10,000 by its header alone.
    let mut huge = png(1, 1);
    huge[16..20].copy_from_slice(&10_000u32.to_be_bytes());
    huge[20..24].copy_from_slice(&10_000u32.to_be_bytes());
    let mut crc = 0xffff_ffffu32;
    for byte in &huge[12..29] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    huge[29..33].copy_from_slice(&(!crc).to_be_bytes());
    std::fs::write(&path, &huge).unwrap();
    let why = cut(&path).unwrap_err();
    assert!(why.contains("too big"), "{why}");
}

#[gpui_kit::test]
fn past_ten_files_the_rest_are_refused_and_the_row_stays_short(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let paths: Vec<PathBuf> = (0..11)
        .map(|i| s.file(&format!("{i}.txt"), b"words"))
        .collect();
    click(cx, s.window, "composer-attach");
    cx.simulate_path_prompt_response(|_| Some(paths));
    wait_until(cx, "the short row", |cx| {
        label_of(cx, s.window, "composer-files-more").as_deref() == Some("7 more")
    });
    assert_eq!(s.chips(cx), ["0.txt", "1.txt", "2.txt"]);
    assert_eq!(
        label_of(cx, s.window, "composer-hint").as_deref(),
        Some("Up to 10 files per message.")
    );
    click(cx, s.window, "composer-files-more");
    wait_until(cx, "every chip", |cx| s.chips(cx).len() == 10);
}

#[gpui_kit::test]
fn files_that_come_back_all_stay_until_you_remove_some(cx: &mut TestAppContext) {
    let s = Setup::start(cx);
    let composer = s.ws.read_with(cx, |ws, _| ws.composer.clone());
    let six = |of: &str| -> Vec<_> { (0..6).map(|n| gone(&format!("{of}{n}.txt"))).collect() };
    let count = |cx: &mut TestAppContext| composer.read_with(cx, |c, _| c.files().len());
    let hint = |cx: &mut TestAppContext| label_of(cx, s.window, "composer-hint");
    let send = |cx: &mut TestAppContext| {
        cx.update_window(s.window, |_, window, cx| {
            composer.update(cx, |c, cx| c.send(window, cx));
            composer.read(cx).files().len()
        })
        .unwrap()
    };
    cx.update_window(s.window, |_, window, cx| {
        composer.update(cx, |c, cx| {
            c.set_files(six("a"), cx);
            c.send(window, cx);
            c.set_files(six("b"), cx);
        });
    })
    .unwrap();
    wait_until(cx, "crewd's refusal", |cx| {
        s.ws.read_with(cx, |ws, _| ws.last_error.is_some())
    });
    assert_eq!(count(cx), 12);
    assert_eq!(hint(cx).as_deref(), Some("Can't read a0.txt."));

    assert_eq!(send(cx), 12, "too many to send");
    cx.run_until_parked();
    assert_eq!(hint(cx).as_deref(), Some("Up to 10 files per message."));
    for _ in 0..2 {
        click(cx, s.window, "composer-file-remove-0");
    }
    assert_eq!(count(cx), 10);
    assert_eq!(send(cx), 0, "it goes");
}
