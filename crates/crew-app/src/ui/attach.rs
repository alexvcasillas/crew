//! Files on a message: chips in the composer, thumbnails and chips in the thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crew_core::attachment::{Attachment, AttachmentKind, MAX_FILES, MAX_PIXELS, size_text};
use crew_core::worktree::unique_suffix;
use crew_proto::{CheckedFile, Request};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::ImageDecoder as _;

use super::composer::{Composer, ComposerEvent};
use super::workspace::{DraftKey, Workspace};
use crate::theme::color;
use crate::theme::scale::{self, ui_px};

const TOO_MANY: &str = "Up to 10 files per message.";
const NAME_MAX: usize = 32;
const SHOWN_WHEN_MANY: usize = 3;
const COLLAPSE_OVER: usize = 5;
const PASTED_DIR: &str = "crew-pasted";

#[derive(Debug, Clone, PartialEq)]
pub struct AttachedFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Crew wrote it from the clipboard, and removes it.
    pub pasted: bool,
}

impl From<&Attachment> for AttachedFile {
    fn from(a: &Attachment) -> Self {
        Self {
            path: a.path.clone(),
            name: a.name.clone(),
            size: a.size,
            pasted: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Incoming {
    Path(PathBuf),
    /// From the clipboard, with its number in this message.
    Image(Arc<Image>, usize),
}

/// The files being written into a message.
#[derive(Default)]
pub(super) struct Files {
    list: Vec<AttachedFile>,
    pub error: Option<String>,
    pub checking: usize,
    pub send_when_checked: bool,
    pub dropping: bool,
    pastes: usize,
    show_all: bool,
}

pub(super) fn discard(files: Vec<AttachedFile>) {
    for file in files.into_iter().filter(|f| f.pasted) {
        std::fs::remove_file(&file.path).ok();
        if let Some(dir) = file.path.parent() {
            std::fs::remove_dir(dir).ok();
        }
    }
}

fn pasted_dir() -> PathBuf {
    std::env::temp_dir().join(PASTED_DIR)
}

/// Leftovers of a day or more: another Crew may still be using newer ones.
pub(super) fn clean_old_pastes() {
    let Ok(entries) = std::fs::read_dir(pasted_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
            t.elapsed()
                .is_ok_and(|age| age > Duration::from_secs(86_400))
        });
        if old {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits
}

fn read_image<R: std::io::BufRead + std::io::Seek>(
    reader: image::ImageReader<R>,
) -> Result<image::DynamicImage, String> {
    let mut reader = reader.with_guessed_format().map_err(|e| e.to_string())?;
    reader.limits(limits());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("{w} × {h} is too big"));
    }
    let turned = decoder.orientation().ok();
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(turned) = turned {
        image.apply_orientation(turned);
    }
    Ok(image)
}

/// The picture at `path`, cut to fill `w` × `h`.
pub(super) fn decode(path: &Path, w: u32, h: u32) -> Result<image::RgbaImage, String> {
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let image = read_image(reader)?;
    Ok(image
        .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
        .into_rgba8())
}

/// Formats agents read are kept; others become PNG.
fn write_pasted(image: &Image, n: usize) -> Result<PathBuf, String> {
    let kept = match image.format {
        ImageFormat::Png => Some("png"),
        ImageFormat::Jpeg => Some("jpg"),
        ImageFormat::Gif => Some("gif"),
        ImageFormat::Webp => Some("webp"),
        _ => None,
    };
    let failed = |_| "Can't read the pasted image.".to_string();
    let dir = pasted_dir().join(unique_suffix());
    let name = if n == 1 {
        "Pasted image".to_string()
    } else {
        format!("Pasted image {n}")
    };
    let path = dir.join(format!("{name}.{}", kept.unwrap_or("png")));
    let write = |bytes: &[u8]| {
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, bytes))
            .map_err(|e| format!("Can't keep the pasted image: {e}"))
    };
    if kept.is_some() {
        write(&image.bytes)?;
    } else {
        let decoded = read_image(image::ImageReader::new(std::io::Cursor::new(
            image.bytes.as_slice(),
        )))
        .map_err(failed)?;
        let mut png = std::io::Cursor::new(Vec::new());
        decoded
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| failed(e.to_string()))?;
        write(png.get_ref())?;
    }
    Ok(path)
}

/// A long name loses its middle, so its extension stays.
pub(super) fn middle(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= NAME_MAX {
        return name.to_string();
    }
    let tail = NAME_MAX / 2;
    let head = NAME_MAX - tail - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// Whether a click may open the file in its default app. Anything that could
/// run, or isn't known, is shown in Finder instead.
pub(super) fn opens(name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    AttachmentKind::of(name) == AttachmentKind::Image
        || matches!(
            ext.as_str(),
            "pdf"
                | "docx"
                | "xlsx"
                | "pptx"
                | "pages"
                | "numbers"
                | "key"
                | "rtf"
                | "odt"
                | "txt"
                | "md"
                | "csv"
        )
}

type ThumbKey = (PathBuf, u32, u32);

const THUMBS_KEPT: usize = 60;
const THUMBS_WAITING: usize = 30;

/// Thumbnails at the size shown. Full pictures aren't kept.
#[derive(Default)]
struct Thumbs {
    ready: HashMap<ThumbKey, (Arc<RenderImage>, Instant)>,
    failed: HashSet<PathBuf>,
    /// The last is decoded next: it is what you scrolled to.
    waiting: Vec<ThumbKey>,
    decoding: Option<ThumbKey>,
}

impl Global for Thumbs {}

fn thumb(key: ThumbKey, cx: &mut App) -> Option<Arc<RenderImage>> {
    let thumbs = cx.default_global::<Thumbs>();
    if let Some((image, used)) = thumbs.ready.get_mut(&key) {
        *used = Instant::now();
        return Some(image.clone());
    }
    if thumbs.failed.contains(&key.0)
        || thumbs.decoding.as_ref() == Some(&key)
        || thumbs.waiting.contains(&key)
    {
        return None;
    }
    thumbs.waiting.push(key);
    if thumbs.waiting.len() > THUMBS_WAITING {
        thumbs.waiting.remove(0);
    }
    decode_next(cx);
    None
}

fn decode_next(cx: &mut App) {
    let thumbs = cx.default_global::<Thumbs>();
    if thumbs.decoding.is_some() {
        return;
    }
    let Some(key) = thumbs.waiting.pop() else {
        return;
    };
    thumbs.decoding = Some(key.clone());
    cx.spawn(async move |cx| {
        let (path, w, h) = key.clone();
        let decoded = cx
            .background_executor()
            .spawn(async move {
                let mut image = decode(&path, w, h)?;
                for pixel in image.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                Ok::<_, String>(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
            })
            .await;
        cx.update(|cx| {
            let thumbs = cx.default_global::<Thumbs>();
            thumbs.decoding = None;
            match decoded {
                Ok(image) => {
                    thumbs.ready.insert(key, (image, Instant::now()));
                }
                Err(_) => {
                    thumbs.failed.insert(key.0);
                }
            }
            drop_unused(cx);
            decode_next(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn drop_unused(cx: &mut App) {
    loop {
        let thumbs = cx.default_global::<Thumbs>();
        if thumbs.ready.len() <= THUMBS_KEPT {
            return;
        }
        let oldest = thumbs
            .ready
            .iter()
            .filter(|(_, (_, used))| used.elapsed() > Duration::from_secs(1))
            .min_by_key(|(_, (_, used))| *used)
            .map(|(key, _)| key.clone());
        let Some((image, _)) = oldest.and_then(|key| thumbs.ready.remove(&key)) else {
            return;
        };
        cx.drop_image(image, None);
    }
}

/// The file may have changed since it was last attached.
fn forget_thumb(path: &Path, cx: &mut App) {
    let thumbs = cx.default_global::<Thumbs>();
    thumbs.failed.remove(path);
    let old: Vec<ThumbKey> = thumbs
        .ready
        .keys()
        .filter(|k| k.0 == path)
        .cloned()
        .collect();
    let images: Vec<_> = old.iter().filter_map(|k| thumbs.ready.remove(k)).collect();
    for (image, _) in images {
        cx.drop_image(image, None);
    }
}

fn has_thumb(name: &str, path: &Path, cx: &App) -> bool {
    AttachmentKind::of(name) == AttachmentKind::Image
        && !cx
            .try_global::<Thumbs>()
            .is_some_and(|t| t.failed.contains(path))
}

#[cfg(test)]
pub(super) fn thumb_shown(path: &Path, cx: &App) -> bool {
    cx.try_global::<Thumbs>()
        .is_some_and(|t| t.ready.keys().any(|k| k.0 == path))
}

/// Decoded only once it is on screen: a thread lays out every message.
fn thumb_box(path: PathBuf, w: f32, h: f32, radius: f32) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if !window.content_mask().bounds.intersects(&bounds) {
                return None;
            }
            let scale = window.scale_factor();
            let px = |side: Pixels| ((side.as_f32() * scale).round() as u32).max(1);
            let key = (path, px(bounds.size.width), px(bounds.size.height));
            thumb(key, cx)
        },
        move |bounds, image, window, _| {
            if let Some(image) = image {
                let corners = Corners::all(ui_px(radius));
                window
                    .paint_image(bounds, bounds, corners, image, 0, false)
                    .ok();
            }
        },
    )
    .w(ui_px(w))
    .h(ui_px(h))
    .flex_none()
}

fn chip(id: impl Into<ElementId>, thumb: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_px(8.))
        .h(scale::row(40.))
        .pl(ui_px(if thumb { 6. } else { 10. }))
        .pr(ui_px(10.))
        .border_1()
        .border_color(color("border-200"))
        .rounded(ui_px(8.))
        .bg(color("surface-100"))
        .text_size(scale::text(13.))
        .whitespace_nowrap()
}

fn file_icon() -> Icon {
    Icon::new(IconName::File)
        .size(ui_px(16.))
        .text_color(color("text-secondary"))
}

fn quiet(text: String) -> Div {
    div()
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .child(text)
}

impl Composer {
    pub fn files(&self) -> &[AttachedFile] {
        &self.files.list
    }

    /// Replaces them: another draft is shown, or none.
    pub fn set_files(&mut self, files: Vec<AttachedFile>, cx: &mut Context<Self>) {
        self.files = Files {
            pastes: files.iter().filter(|f| f.pasted).count(),
            list: files,
            ..Files::default()
        };
        cx.notify();
    }

    pub fn add_files(&mut self, files: Vec<AttachedFile>, cx: &mut Context<Self>) {
        for file in files {
            if self.files.list.len() < MAX_FILES {
                self.files.list.push(file);
            } else {
                self.files.error = Some(TOO_MANY.into());
            }
        }
        cx.notify();
    }

    pub(super) fn take_files(&mut self) -> Vec<AttachedFile> {
        std::mem::take(&mut self.files).list
    }

    pub fn set_file_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        if self.files.error != error {
            self.files.error = error;
            cx.notify();
        }
    }

    pub(super) fn attach(&mut self, mut files: Vec<Incoming>, cx: &mut Context<Self>) {
        self.files.dropping = false;
        self.files.error = None;
        cx.notify();
        if self.reviewing() {
            self.files.error = Some("A review can't take files.".into());
            return;
        }
        if self.busy() {
            return;
        }
        let room = MAX_FILES.saturating_sub(self.files.list.len() + self.files.checking);
        if files.len() > room {
            files.truncate(room);
            self.files.error = Some(TOO_MANY.into());
        }
        if !files.is_empty() {
            self.files.checking += files.len();
            cx.emit(ComposerEvent::Attach(files));
        }
    }

    /// What crewd said of one of the files.
    pub(super) fn checked(
        &mut self,
        answer: Result<AttachedFile, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files.checking = self.files.checking.saturating_sub(1);
        match answer {
            Ok(file) => {
                forget_thumb(&file.path, cx);
                self.add_files(vec![file], cx);
            }
            Err(why) => {
                self.files.error = Some(why);
                self.files.send_when_checked = false;
            }
        }
        cx.notify();
        if self.files.checking == 0 && std::mem::take(&mut self.files.send_when_checked) {
            self.send(window, cx);
        }
    }

    /// Whether the paste was taken as files. Text always pastes as text.
    pub(super) fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let entries = item.entries();
        let text = |e: &ClipboardEntry| match e {
            ClipboardEntry::String(s) => !s.text().is_empty(),
            _ => false,
        };
        if entries.iter().any(text) {
            return false;
        }
        let mut files = Vec::new();
        for entry in entries {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    files.extend(paths.paths().iter().cloned().map(Incoming::Path));
                }
                ClipboardEntry::Image(image) => {
                    if self.files.list.is_empty() && self.files.checking == 0 {
                        self.files.pastes = 0;
                    }
                    self.files.pastes += 1;
                    files.push(Incoming::Image(Arc::new(image.clone()), self.files.pastes));
                }
                ClipboardEntry::String(_) => {}
            }
        }
        let taken = !files.is_empty();
        if taken {
            self.attach(files, cx);
        }
        taken
    }

    fn remove_file(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.files.list.len() {
            discard(vec![self.files.list.remove(i)]);
            self.files.error = None;
            cx.notify();
        }
    }

    pub(super) fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.attach(paths.into_iter().map(Incoming::Path).collect(), cx);
                this.focus(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// In place of the hint.
    pub(super) fn render_file_error(&self) -> Option<AnyElement> {
        let error = self.files.error.clone()?;
        Some(
            div()
                .id("composer-hint")
                .flex_1()
                .min_w_0()
                .ml(ui_px(4.))
                .text_size(scale::text(12.))
                .text_color(color("danger"))
                .aria_label(error.clone())
                .child(error)
                .test_support()
                .into_any_element(),
        )
    }

    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = &self.files.list;
        if files.is_empty() {
            return None;
        }
        let shown = if files.len() > COLLAPSE_OVER && !self.files.show_all {
            SHOWN_WHEN_MANY
        } else {
            files.len()
        };
        let chips: Vec<AnyElement> = files[..shown]
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let thumb = has_thumb(&file.name, &file.path, cx);
                chip(format!("composer-file-{i}"), thumb)
                    .aria_label(file.name.clone())
                    .map(|c| {
                        if thumb {
                            c.child(thumb_box(file.path.clone(), 28., 28., 6.))
                        } else {
                            c.child(file_icon())
                        }
                    })
                    .child(middle(&file.name))
                    .child(quiet(size_text(file.size)))
                    .child(
                        div()
                            .id(format!("composer-file-remove-{i}"))
                            .role(Role::Button)
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(ui_px(20.))
                            .rounded(ui_px(4.))
                            .cursor_pointer()
                            .hover(|d| d.bg(color("surface-300")))
                            .aria_label(format!("Remove {}", file.name))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_file(i, cx)))
                            .child(
                                Icon::new(IconName::Close)
                                    .size(ui_px(12.))
                                    .text_color(color("text-tertiary")),
                            )
                            .test_support(),
                    )
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let more = files.len() - shown;
        Some(
            div()
                .id("composer-files")
                .flex()
                .flex_wrap()
                .gap(ui_px(8.))
                .px(ui_px(12.))
                .pt(scale::row(10.))
                .children(chips)
                .when(more > 0, |row| {
                    row.child(
                        chip("composer-files-more", false)
                            .cursor_pointer()
                            .hover(|c| c.border_color(color("text-tertiary")))
                            .aria_label(format!("{more} more"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files.show_all = true;
                                cx.notify();
                            }))
                            .child(file_icon())
                            .child(format!("{more} more"))
                            .test_support(),
                    )
                })
                .test_support()
                .into_any_element(),
        )
    }
}

impl Workspace {
    /// Asks crewd about each file; those it takes join the draft they were added to.
    pub(super) fn attach_files(
        &mut self,
        files: Vec<Incoming>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.draft_key() else {
            return;
        };
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        let client = self.client.clone();
        let (windows, kind) = (self.windows.clone(), self.kind);
        self.spawn_request(window, cx, async move |_, cx| {
            for file in files {
                let (path, pasted) = match file {
                    Incoming::Path(path) => (Ok(path), false),
                    Incoming::Image(image, n) => (
                        cx.background_executor()
                            .spawn(async move { write_pasted(&image, n) })
                            .await,
                        true,
                    ),
                };
                let answer = match path {
                    Ok(path) => client
                        .request(Request::CheckFile { path: path.clone() })
                        .await
                        .and_then(|v| {
                            serde_json::from_value::<CheckedFile>(v).map_err(|e| e.to_string())
                        })
                        .map(|c| AttachedFile {
                            path,
                            name: c.name,
                            size: c.size,
                            pasted,
                        }),
                    Err(why) => Err(why),
                };
                windows.answer(kind, cx, move |this, window, cx| {
                    let closed = this.kind != kind && this.draft_key() != Some(key);
                    match answer {
                        Err(e) if closed => this.show_error(e, window, cx),
                        answer => this.file_checked(key, answer, window, cx),
                    }
                });
            }
            Ok(())
        });
    }

    fn file_checked(
        &mut self,
        key: DraftKey,
        answer: Result<AttachedFile, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let DraftKey::Thread(thread) = key
            && self.windows.of(thread).is_some()
            && self.own_thread() != Some(thread)
        {
            self.with_window_of(thread, cx, move |ws, window, cx| {
                ws.file_checked(key, answer, window, cx);
            });
        } else if self.draft_key() == Some(key) {
            self.composer
                .update(cx, |composer, cx| composer.checked(answer, window, cx));
        } else if let Ok(file) = answer {
            let files = self.draft_files.entry(key).or_default();
            if files.len() < MAX_FILES {
                files.push(file);
            }
        }
    }
}

/// A sent message's files: pictures first, then the rest as chips.
pub(super) fn render_sent_files(files: &[Attachment], cx: &App) -> AnyElement {
    let (pictures, others): (Vec<_>, Vec<_>) = files
        .iter()
        .partition(|f| f.path.is_file() && has_thumb(&f.name, &f.path, cx));
    let row = || div().flex().flex_wrap().gap(ui_px(8.));
    let click = |file: &Attachment| {
        let (path, opens) = (file.path.clone(), opens(&file.name));
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if opens {
                cx.open_with_system(&path);
            } else {
                cx.reveal_path(&path);
            }
        }
    };
    let id = |file: &Attachment| SharedString::from(format!("message-file-{}", file.id));
    div()
        .flex()
        .flex_col()
        .gap(ui_px(8.))
        .mt(scale::row(8.))
        .mb(scale::row(6.))
        .when(!pictures.is_empty(), |all| {
            all.child(row().children(pictures.into_iter().map(|file| {
                div()
                    .id(id(file))
                    .flex_none()
                    .border_1()
                    .border_color(color("border-200"))
                    .rounded(ui_px(8.))
                    .bg(color("surface-100"))
                    .cursor_pointer()
                    .hover(|d| d.border_color(color("text-tertiary")))
                    .aria_label(format!("Open {}", file.name))
                    .on_click(click(file))
                    .child(thumb_box(file.path.clone(), 160., 96., 7.))
                    .test_support()
            })))
        })
        .when(!others.is_empty(), |all| {
            all.child(row().children(others.into_iter().map(|file| {
                let there = file.path.is_file();
                let size = if there {
                    size_text(file.size)
                } else {
                    "No longer available".to_string()
                };
                let label = match (there, opens(&file.name)) {
                    (false, _) => format!("{} {size}", file.name),
                    (true, true) => format!("Open {}", file.name),
                    (true, false) => format!("Show {} in Finder", file.name),
                };
                chip(id(file), false)
                    .aria_label(label)
                    .map(|c| {
                        if there {
                            c.cursor_pointer()
                                .hover(|c| c.border_color(color("text-tertiary")))
                                .on_click(click(file))
                        } else {
                            c.opacity(0.5)
                        }
                    })
                    .child(file_icon())
                    .child(middle(&file.name))
                    .child(quiet(size))
                    .test_support()
            })))
        })
        .into_any_element()
}
