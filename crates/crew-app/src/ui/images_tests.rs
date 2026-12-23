use crew_core::event::RunStatus;
use crew_core::store::Author;
use crew_proto::Request;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crew_core::ids::RunId;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, ImageSource, IntoElement, Render, RenderImage,
    TestAppContext, Window,
};

use super::pictures::{
    Look, decode, decoded_of, is_broken, or_broken, picture, read_attached, shrink,
};
use super::test_ui::{click, has, label_of, press, wait_until};
use super::thread_tests::{open_thread, world};
use super::thread_window_tests::{Try, two_threads_with_pictures};
use crate::test_support::{Daemon, fake_claude, fixture, short_home};

/// A real 1×1 PNG, so the window can draw it.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[gpui_kit::test]
fn pictures_an_agent_attaches_show_under_its_reply(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = fake_claude(
        tmp.path(),
        &format!("cat '{}'", fixture("usage.jsonl").display()),
    );
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge build it");
    let mut run = None;
    wait_until(cx, "a finished run", |cx| {
        run = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .into_iter()
                .find(|r| r.status == RunStatus::Done)
                .map(|r| r.id)
        });
        run.is_some()
    });
    let run = run.unwrap();
    for (name, caption) in [("a.png", "Running now"), ("b.png", "The Usage tab")] {
        let path = tmp.path().join(name);
        std::fs::write(&path, PNG).unwrap();
        let _: String = w.ask(Request::AttachImage {
            run,
            path: path.to_string_lossy().into_owned(),
            caption: caption.into(),
        });
    }

    let strip = format!("run-images-{run}");
    wait_until(cx, "the pictures", |cx| has(cx, window, strip.clone()));
    assert_eq!(
        label_of(cx, window, strip.clone()).as_deref(),
        Some("Checked by eye · 2 screenshots")
    );
    assert_eq!(
        label_of(cx, window, format!("run-image-{run}-1")).as_deref(),
        Some("The Usage tab")
    );
    // Under Forge's reply, not somewhere else in the thread.
    let reply_has_strip = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .any(|m| m.run == Some(run) && matches!(m.author, Author::Agent(_)))
    });
    assert!(reply_has_strip);

    click(cx, window, format!("run-image-{run}-1"));
    wait_until(cx, "the viewer", |cx| has(cx, window, "image-viewer"));
    assert_eq!(
        label_of(cx, window, "image-viewer-caption").as_deref(),
        Some("The Usage tab · 2 of 2")
    );
    click(cx, window, "image-viewer-prev");
    wait_until(cx, "the first picture", |cx| {
        label_of(cx, window, "image-viewer-caption").as_deref() == Some("Running now · 1 of 2")
    });
    press(cx, window, "escape");
    wait_until(cx, "the viewer to close", |cx| {
        !has(cx, window, "image-viewer")
    });
}

/// Kept by GPUI at full size, for good.
fn kept_whole(cx: &mut TestAppContext, path: &Path) -> bool {
    cx.update(|cx| ImageSource::from(path.to_path_buf()).is_asset_cached(cx))
}

/// The main window's thread with `n` finished pictures of 600 × 400.
fn with_pictures(cx: &mut TestAppContext, n: usize) -> (Try, RunId, Vec<PathBuf>) {
    let t = two_threads_with_pictures(cx);
    t.w.post("@Forge build it");
    let mut run = None;
    wait_until(cx, "a finished run", |cx| {
        run = t.ws.read_with(cx, |ws, _| {
            let runs = ws.state().thread_runs(t.w.thread);
            let done = runs.iter().find(|r| r.status == RunStatus::Done);
            done.map(|r| r.id)
        });
        run.is_some()
    });
    let run = run.unwrap();
    for i in 0..n {
        let path = t.file(&format!("{i}.png"));
        image::RgbImage::from_pixel(600, 400, image::Rgb([i as u8, 90, 200]))
            .save(&path)
            .unwrap();
        let _: String = t.w.ask(Request::AttachImage {
            run,
            path: path.to_string_lossy().into_owned(),
            caption: format!("Picture {i}"),
        });
    }
    let mut paths = Vec::new();
    wait_until(cx, "every picture", |cx| {
        paths = t.ws.read_with(cx, |ws, _| {
            super::images::pictures_of(ws.state().events(t.w.thread), run)
                .into_iter()
                .map(|p| PathBuf::from(p.path))
                .collect()
        });
        paths.len() == n && has(cx, t.main, format!("run-image-{run}-{}", n - 1))
    });
    (t, run, paths)
}

#[gpui_kit::test]
fn a_full_picture_is_not_kept_for_its_preview_or_after_the_viewer(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 2);
    assert!(!kept_whole(cx, &paths[0]), "kept for its preview");
    click(cx, t.main, format!("run-image-{run}-0"));
    wait_until(cx, "the viewer", |cx| has(cx, t.main, "image-viewer"));
    press(cx, t.main, "escape");
    wait_until(cx, "the viewer to close", |cx| {
        !has(cx, t.main, "image-viewer")
    });
    assert!(!kept_whole(cx, &paths[0]), "kept after the viewer");
}

fn decoded(cx: &mut TestAppContext, path: &Path, look: Look) -> Option<Arc<RenderImage>> {
    let all = cx.update(|cx| decoded_of(path, cx));
    all.into_iter().find(|(l, _)| *l == look).map(|(_, i)| i)
}

fn wait_decoded(cx: &mut TestAppContext, path: &Path, look: Look) -> Arc<RenderImage> {
    let mut image = None;
    wait_until(cx, "the picture decoded", |cx| {
        image = decoded(cx, path, look);
        image.is_some()
    });
    image.unwrap()
}

fn in_graphics(cx: &mut TestAppContext, window: AnyWindowHandle, image: &RenderImage) -> bool {
    cx.update_window(window, |_, window, _| window.has_image_atlas_entry(image))
        .unwrap()
}

#[gpui_kit::test]
fn a_preview_is_decoded_at_the_size_it_shows_and_shared_by_windows(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 1);
    let small = wait_decoded(cx, &paths[0], Look::Whole);
    let scale = cx
        .update_window(t.main, |_, window, _| window.scale_factor())
        .unwrap();
    // 600 × 400 in a box of 198 × 123.
    let size = small.size(0);
    assert_eq!(i32::from(size.height), (123. * scale).round() as i32);
    assert!(i32::from(size.width) < (198. * scale) as i32);

    let (own, _) = t.move_out(cx, t.w.thread);
    wait_until(cx, "the preview in the new window", |cx| {
        has(cx, own, format!("run-image-{run}-0")) && in_graphics(cx, own, &small)
    });
    assert_eq!(cx.update(|cx| decoded_of(&paths[0], cx)).len(), 1);
}

#[gpui_kit::test]
fn the_viewer_frees_a_picture_when_it_moves_on_and_when_it_closes(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 2);
    click(cx, t.main, format!("run-image-{run}-0"));
    let first = wait_decoded(cx, &paths[0], Look::Viewer);
    wait_until(cx, "the first drawn", |cx| in_graphics(cx, t.main, &first));

    click(cx, t.main, "image-viewer-next");
    let second = wait_decoded(cx, &paths[1], Look::Viewer);
    wait_until(cx, "the second drawn", |cx| {
        in_graphics(cx, t.main, &second)
    });
    assert!(decoded(cx, &paths[0], Look::Viewer).is_none());
    assert!(!in_graphics(cx, t.main, &first));
    assert_eq!(Arc::strong_count(&first), 1, "still in memory");

    press(cx, t.main, "escape");
    wait_until(cx, "the second freed", |cx| {
        decoded(cx, &paths[1], Look::Viewer).is_none()
    });
    assert!(!in_graphics(cx, t.main, &second));
    assert_eq!(Arc::strong_count(&second), 1, "still in memory");
    assert!(decoded(cx, &paths[0], Look::Whole).is_some(), "the preview");
}

#[gpui_kit::test]
fn closing_a_window_frees_the_picture_open_in_it(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 1);
    let (own, _) = t.move_out(cx, t.w.thread);
    wait_until(cx, "the thread", |cx| {
        has(cx, own, format!("run-image-{run}-0"))
    });
    click(cx, own, format!("run-image-{run}-0"));
    let big = wait_decoded(cx, &paths[0], Look::Viewer);
    wait_until(cx, "it drawn", |cx| in_graphics(cx, own, &big));
    cx.update_window(own, |_, window, _| window.remove_window())
        .unwrap();
    wait_until(cx, "it freed", |cx| {
        decoded(cx, &paths[0], Look::Viewer).is_none()
    });
}

struct OnePicture(PathBuf);

impl Render for OnePicture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        picture(self.0.clone(), 400., 300., 0., Look::Whole)
    }
}

#[gpui_kit::test]
fn previews_no_window_shows_are_freed_past_a_limit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let tmp = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (0..8)
        .map(|i| {
            let path = tmp.path().join(format!("{i}.png"));
            image::RgbImage::new(1000, 750).save(&path).unwrap();
            path
        })
        .collect();
    let window = cx.add_window(|_, _| OnePicture(paths[0].clone()));
    let mut images = Vec::new();
    for path in &paths {
        window
            .update(cx, |view, _, cx| {
                view.0 = path.clone();
                cx.notify();
            })
            .unwrap();
        images.push(wait_decoded(cx, path, Look::Whole));
        cx.run_until_parked();
    }
    let bytes = images[0].as_bytes(0).unwrap().len();
    let limit = 8 * 1024 * 1024 / bytes;
    assert!(
        limit < paths.len() - 1,
        "too few pictures to pass the limit"
    );
    let there: Vec<bool> = images
        .iter()
        .map(|i| in_graphics(cx, window.into(), i))
        .collect();
    // The one that shows, and the newest up to the limit.
    let freed = paths.len() - 1 - limit;
    let want: Vec<bool> = (0..paths.len()).map(|i| i >= freed).collect();
    assert_eq!(there, want);
    for (path, there) in paths.iter().zip(want) {
        assert_eq!(decoded(cx, path, Look::Whole).is_some(), there);
    }
}

#[test]
fn a_picture_shrinks_as_the_image_crate_does_it() {
    let own = image::RgbaImage::from_fn(601, 397, |x, y| {
        let line = if x % 7 == 0 || y % 11 == 0 { 0 } else { 255 };
        image::Rgba([(x * 5) as u8, line, (y * 3) as u8, 255])
    });
    let whole = image::DynamicImage::ImageRgba8(own);
    let filter = image::imageops::FilterType::Triangle;
    for to in [(396, 262), (90, 59), (900, 594)] {
        for (channels, whole) in [
            (1, image::DynamicImage::from(whole.to_luma8())),
            (2, whole.to_luma_alpha8().into()),
            (3, whole.to_rgb8().into()),
            (4, whole.clone()),
        ] {
            let ours = shrink(
                whole.as_bytes(),
                channels,
                (601, 397),
                to,
                (0, 0, to.0, to.1),
            );
            let theirs = whole.resize_exact(to.0, to.1, filter).to_rgba8();
            let off = ours.iter().zip(theirs.iter()).map(|(a, b)| a.abs_diff(*b));
            assert!(off.max() <= Some(1), "{channels} channels to {to:?}");
        }
    }
}

#[test]
fn a_photo_taken_on_its_side_is_turned() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("side.jpg");
    let photo = image::RgbImage::from_fn(400, 200, |x, _| {
        image::Rgb(if x < 200 { [250, 0, 0] } else { [0, 0, 250] })
    });
    let mut out = std::fs::File::create(&path).unwrap();
    let mut jpeg = image::codecs::jpeg::JpegEncoder::new(&mut out);
    // EXIF with only an orientation: turn it a quarter clockwise.
    let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend([6, 0, 0, 0, 0, 0, 0, 0]);
    image::ImageEncoder::set_exif_metadata(&mut jpeg, exif).unwrap();
    jpeg.encode_image(&photo).unwrap();

    let (whole, own) = decode(&path, 100, 100, Look::Whole).unwrap();
    assert_eq!((whole.dimensions(), own), ((50, 100), (200, 400)));
    assert!(whole.get_pixel(25, 10)[0] > 200, "red on top");
    assert!(whole.get_pixel(25, 90)[2] > 200, "blue below");
    let (cut, _) = decode(&path, 60, 40, Look::Cut).unwrap();
    assert_eq!(cut.dimensions(), (60, 40));
    assert!(cut.get_pixel(30, 2)[0] > 200 && cut.get_pixel(30, 38)[2] > 200);
}

#[test]
fn a_small_picture_keeps_its_pixels_and_a_big_one_fits_its_box() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.png");
    image::RgbImage::new(100, 50).save(&path).unwrap();
    let (image, full) = decode(&path, 396, 246, Look::Whole).unwrap();
    assert_eq!((image.dimensions(), full), ((100, 50), (100, 50)));
    image::RgbImage::new(2880, 1800).save(&path).unwrap();
    let (image, full) = decode(&path, 396, 246, Look::Whole).unwrap();
    assert_eq!((image.dimensions(), full), ((394, 246), (2880, 1800)));
}

#[gpui_kit::test]
fn a_broken_picture_keeps_its_place_and_caption(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 1);
    wait_decoded(cx, &paths[0], Look::Whole);
    std::fs::write(&paths[0], b"not a picture").unwrap();
    cx.update(|cx| super::pictures::forget(&paths[0], cx));
    wait_until(cx, "it found broken", |cx| {
        cx.update(|cx| is_broken(&paths[0], cx))
    });
    let tile = format!("run-image-{run}-0");
    assert_eq!(label_of(cx, t.main, tile).as_deref(), Some("Picture 0"));
}

/// A 1 × 1 frame in a GIF that says it is `w` × `h`.
fn gif(w: u16, h: u16) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend([w.to_le_bytes(), h.to_le_bytes()].concat());
    gif.extend(b"\x80\0\0\0\0\0\xff\xff\xff");
    gif.extend(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b");
    gif
}

#[test]
fn a_gif_without_a_width_or_height_is_broken() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.gif");
    std::fs::write(&path, gif(1, 1)).unwrap();
    assert!(decode(&path, 80, 48, Look::Cut).is_ok());
    for (w, h) in [(0, 5), (0, 0), (5, 0)] {
        std::fs::write(&path, gif(w, h)).unwrap();
        for look in [Look::Whole, Look::Viewer, Look::Cut] {
            let said = decode(&path, 80, 48, look).map(|_| ());
            assert!(said.is_err(), "{w} × {h} as {look:?}");
        }
        let pasted = image::ImageReader::new(std::io::Cursor::new(gif(w, h)));
        assert!(read_attached(pasted).is_err(), "{w} × {h} pasted");
    }
}

#[test]
fn a_transparent_edge_keeps_its_colour() {
    let white = image::RgbaImage::from_fn(70, 70, |x, y| {
        let inside = (x as i32 - 35).pow(2) + (y as i32 - 35).pow(2) < 900;
        image::Rgba(if inside { [255; 4] } else { [0; 4] })
    });
    let small = shrink(&white, 4, (70, 70), (10, 10), (0, 0, 10, 10));
    let edge = small.pixels().filter(|p| (1..255).contains(&p[3]));
    assert!(edge.clone().count() > 8);
    assert!(edge.clone().all(|p| p.0[..3] == [255; 3]), "{small:?}");
    assert_eq!(small.get_pixel(0, 0).0, [0; 4]);

    let grey = image::DynamicImage::from(white).into_luma_alpha8();
    let small_grey = shrink(&grey, 2, (70, 70), (10, 10), (0, 0, 10, 10));
    assert_eq!(small_grey, small);
}

#[test]
fn a_long_thin_picture_is_cut_before_it_is_enlarged() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("line.png");
    // Enlarged to cover the box in full, this is 1.5 TB.
    let line = image::GrayImage::from_fn(2_000_000, 1, |x, _| {
        image::Luma([if x < 1_000_000 { 0 } else { 255 }])
    });
    line.save(&path).unwrap();
    let (cut, full) = decode(&path, 320, 192, Look::Cut).unwrap();
    assert_eq!((cut.dimensions(), full), ((320, 192), (2_000_000, 1)));
    assert_eq!(cut.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(cut.get_pixel(319, 191).0, [255; 4]);
}

#[test]
fn a_cut_picture_shows_its_middle_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.png");
    let own = image::RgbImage::from_fn(300, 90, |x, y| {
        image::Rgb([(x * 7) as u8, (y * 5) as u8, (x + y) as u8])
    });
    own.save(&path).unwrap();
    let (cut, _) = decode(&path, 80, 48, Look::Cut).unwrap();
    let filter = image::imageops::FilterType::Triangle;
    let all = image::DynamicImage::from(own).resize_exact(160, 48, filter);
    let want = all.crop_imm(40, 0, 80, 48).into_rgba8();
    let off = cut.iter().zip(want.iter()).map(|(a, b)| a.abs_diff(*b));
    assert!(off.max() <= Some(1));
}

#[test]
fn a_decoder_that_panics_means_a_broken_picture() {
    let said: Result<(), String> = or_broken(|| panic!("from a test"));
    assert!(said.is_err());
    assert_eq!(or_broken(|| Ok(1)), Ok(1));
}

#[gpui_kit::test]
fn a_failed_read_leaves_the_preview_and_is_tried_again_on_reopening(cx: &mut TestAppContext) {
    let (t, run, paths) = with_pictures(cx, 1);
    let small = wait_decoded(cx, &paths[0], Look::Whole);
    let good = std::fs::read(&paths[0]).unwrap();
    std::fs::write(&paths[0], b"not a picture").unwrap();

    click(cx, t.main, format!("run-image-{run}-0"));
    wait_until(cx, "it found broken", |cx| {
        cx.update(|cx| is_broken(&paths[0], cx))
    });
    std::fs::write(&paths[0], &good).unwrap();
    // Drawn again and again, it isn't read again.
    for _ in 0..5 {
        cx.update(|cx| cx.refresh_windows());
        cx.run_until_parked();
    }
    assert!(decoded(cx, &paths[0], Look::Viewer).is_none(), "read again");
    let preview = decoded(cx, &paths[0], Look::Whole).expect("the preview");
    assert!(Arc::ptr_eq(&preview, &small));

    press(cx, t.main, "escape");
    wait_until(cx, "the viewer to close", |cx| {
        !has(cx, t.main, "image-viewer")
    });
    assert!(in_graphics(cx, t.main, &small), "the preview went blank");
    click(cx, t.main, format!("run-image-{run}-0"));
    wait_decoded(cx, &paths[0], Look::Viewer);
}
