//! Pictures decoded at the size they show, one at a time, and freed in every
//! window once none shows them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

use crew_core::attachment::MAX_PIXELS;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::*;
use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder as _};

use crate::theme::scale::ui_px;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Look {
    /// Cut to fill its box.
    Cut,
    /// All of it, inside its box.
    Whole,
    /// As `Whole`, but freed as soon as no window shows it.
    Viewer,
}

/// Decoded previews no window shows, kept for when you come back.
const KEPT_BYTES: usize = 8 * 1024 * 1024;

const MB: u64 = 1024 * 1024;

fn open<'a, R: std::io::BufRead + std::io::Seek + 'a>(
    reader: image::ImageReader<R>,
    max_pixels: u64,
    max_alloc: u64,
) -> Result<(impl image::ImageDecoder + 'a, Orientation), String> {
    let mut reader = reader.with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > max_pixels || decoder.total_bytes() > max_alloc {
        return Err(format!("{w} × {h} is too big"));
    }
    let turned = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Ok((decoder, turned))
}

/// A file you attach, within the size crewd takes.
pub(super) fn read_attached<R: std::io::BufRead + std::io::Seek>(
    reader: image::ImageReader<R>,
) -> Result<DynamicImage, String> {
    let (decoder, turned) = open(reader, MAX_PIXELS, 256 * MB)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    image.apply_orientation(turned);
    Ok(image)
}

/// The picture at `path` for a box of `w` × `h`, and its own size.
pub(super) fn decode(
    path: &Path,
    w: u32,
    h: u32,
    look: Look,
) -> Result<(image::RgbaImage, (u32, u32)), String> {
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let (decoder, turned) = match look {
        Look::Cut => open(reader, MAX_PIXELS, 256 * MB)?,
        // crewd limits an agent's picture by its file size only.
        Look::Whole | Look::Viewer => open(reader, u64::MAX, 512 * MB)?,
    };
    let own = decoder.dimensions();
    let on_side = matches!(
        turned,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let turn = |(w, h)| if on_side { (h, w) } else { (w, h) };
    let to = fitted(own, turn((w, h)), look);
    let channels = match decoder.color_type() {
        ColorType::L8 => 1,
        ColorType::La8 => 2,
        ColorType::Rgb8 => 3,
        ColorType::Rgba8 => 4,
        _ => 0,
    };
    let sized = if channels == 0 {
        let image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
        shrink(&image.into_rgba8(), 4, own, to)
    } else {
        // Not on the heap: the allocator keeps a freed block this big.
        let bytes = usize::try_from(decoder.total_bytes()).map_err(|e| e.to_string())?;
        let mut whole = memmap2::MmapMut::map_anon(bytes).map_err(|e| e.to_string())?;
        decoder.read_image(&mut whole).map_err(|e| e.to_string())?;
        shrink(&whole, channels, own, to)
    };
    let mut image = DynamicImage::ImageRgba8(sized);
    image.apply_orientation(turned);
    let mut image = image.into_rgba8();
    if look == Look::Cut {
        let (x, y) = ((image.width() - w) / 2, (image.height() - h) / 2);
        image = image::imageops::crop_imm(&image, x, y, w, h).to_image();
    }
    Ok((image, turn(own)))
}

/// Covers the box to be cut, else fits inside it and never grows.
fn fitted(own: (u32, u32), to: (u32, u32), look: Look) -> (u32, u32) {
    let (x, y) = (
        f64::from(to.0) / f64::from(own.0),
        f64::from(to.1) / f64::from(own.1),
    );
    let by = match look {
        Look::Cut => x.max(y),
        Look::Whole | Look::Viewer => x.min(y).min(1.),
    };
    let side = |side: u32| ((f64::from(side) * by).round() as u32).max(1);
    (side(own.0), side(own.1))
}

/// Which pixels of a side of `from` make each pixel of one of `to`, and how
/// much of each: the triangle filter of `image`.
fn weights(from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
    let ratio = from as f32 / to as f32;
    let reach = ratio.max(1.);
    let one = |i| {
        let centre = (i as f32 + 0.5) * ratio;
        let first = ((centre - reach).floor().max(0.) as u32).min(from - 1);
        let end = ((centre + reach).ceil() as u32).clamp(first + 1, from);
        let far = |p: u32| ((p as f32 + 0.5 - centre) / reach).abs();
        let raw: Vec<f32> = (first..end).map(|p| (1. - far(p)).max(0.)).collect();
        let sum: f32 = raw.iter().sum();
        (first as usize, raw.iter().map(|w| w / sum).collect())
    };
    (0..to).map(one).collect()
}

/// As `image` resizes, which would copy the whole picture as floats first.
pub(super) fn shrink(
    pixels: &[u8],
    channels: usize,
    from: (u32, u32),
    to: (u32, u32),
) -> image::RgbaImage {
    let row = from.0 as usize * channels;
    let across = weights(from.0, to.0);
    let mut out = image::RgbaImage::new(to.0, to.1);
    let mut line = vec![0f32; row];
    for (y, (top, down)) in weights(from.1, to.1).into_iter().enumerate() {
        line.fill(0.);
        for (source, w) in pixels[top * row..].chunks_exact(row).zip(&down) {
            for (sum, value) in line.iter_mut().zip(source) {
                *sum += f32::from(*value) * w;
            }
        }
        for (x, (left, weights)) in across.iter().enumerate() {
            let mut sums = [0f32; 4];
            for (pixel, w) in line[left * channels..].chunks_exact(channels).zip(weights) {
                for (sum, value) in sums.iter_mut().zip(pixel) {
                    *sum += value * w;
                }
            }
            let [a, b, c, d] = sums.map(|v| v.round() as u8);
            out.put_pixel(
                x as u32,
                y as u32,
                image::Rgba(match channels {
                    1 => [a, a, a, 255],
                    2 => [a, a, a, b],
                    3 => [a, b, c, 255],
                    _ => [a, b, c, d],
                }),
            );
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    w: u32,
    h: u32,
    look: Look,
}

#[derive(Clone)]
struct Decoded {
    image: Arc<RenderImage>,
    full: Size<DevicePixels>,
}

impl Decoded {
    fn bytes(&self) -> usize {
        self.image.as_bytes(0).map_or(0, <[u8]>::len)
    }
}

/// Lives in the state of each element that shows the picture, which GPUI drops
/// when the element is no longer drawn or its window closes.
struct Held(mpsc::UnboundedSender<()>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.unbounded_send(()).ok();
    }
}

struct Entry {
    held: Weak<Held>,
    decoded: Option<Decoded>,
    used: Instant,
}

struct Pictures {
    entries: HashMap<Key, Entry>,
    failed: HashSet<PathBuf>,
    /// The last is decoded next: it is what you scrolled to.
    waiting: Vec<Key>,
    decoding: bool,
    let_go: mpsc::UnboundedSender<()>,
    _freeing: Task<()>,
}

impl Global for Pictures {}

fn pictures(cx: &mut App) -> &mut Pictures {
    if !cx.has_global::<Pictures>() {
        let (let_go, mut gone) = mpsc::unbounded();
        let freeing = cx.spawn(async move |cx| {
            while gone.next().await.is_some() {
                cx.update(free_unshown);
            }
        });
        cx.set_global(Pictures {
            entries: HashMap::new(),
            failed: HashSet::new(),
            waiting: Vec::new(),
            decoding: false,
            let_go,
            _freeing: freeing,
        });
    }
    cx.global_mut()
}

/// Asks for the picture if it isn't there yet.
fn show(key: &Key, cx: &mut App) -> (Option<Rc<Held>>, Option<Decoded>) {
    let all = pictures(cx);
    if all.failed.contains(&key.path) {
        return (None, None);
    }
    let entry = all.entries.entry(key.clone()).or_insert_with(|| Entry {
        held: Weak::new(),
        decoded: None,
        used: Instant::now(),
    });
    entry.used = Instant::now();
    let held = entry.held.upgrade().unwrap_or_else(|| {
        let held = Rc::new(Held(all.let_go.clone()));
        entry.held = Rc::downgrade(&held);
        if entry.decoded.is_none() && !all.waiting.contains(key) {
            all.waiting.push(key.clone());
        }
        held
    });
    let decoded = entry.decoded.clone();
    decode_next(cx);
    (Some(held), decoded)
}

fn decode_next(cx: &mut App) {
    let all = pictures(cx);
    if all.decoding {
        return;
    }
    let key = loop {
        let Some(key) = all.waiting.pop() else {
            return;
        };
        match all.entries.get(&key) {
            Some(entry) if entry.decoded.is_some() => {}
            Some(entry) if entry.held.strong_count() > 0 => break key,
            _ => {
                all.entries.remove(&key);
            }
        }
    };
    all.decoding = true;
    cx.spawn(async move |cx| {
        let wanted = key.clone();
        let decoded = cx
            .background_executor()
            .spawn(async move {
                let (mut image, (w, h)) = decode(&wanted.path, wanted.w, wanted.h, wanted.look)?;
                for pixel in image.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                Ok::<_, String>(Decoded {
                    image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
                    full: size(w.into(), h.into()),
                })
            })
            .await;
        cx.update(|cx| {
            let all = pictures(cx);
            all.decoding = false;
            let mut old = None;
            match decoded {
                Ok(decoded) => {
                    if let Some(entry) = all.entries.get_mut(&key) {
                        old = entry.decoded.replace(decoded);
                    }
                }
                Err(_) => {
                    old = all.entries.remove(&key).and_then(|e| e.decoded);
                    all.failed.insert(key.path);
                }
            }
            free(old, cx);
            free_unshown(cx);
            decode_next(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn free_unshown(cx: &mut App) {
    let all = pictures(cx);
    let mut unshown: Vec<(Key, Instant, usize)> = all
        .entries
        .iter()
        .filter(|(_, e)| e.held.strong_count() == 0)
        .filter_map(|(k, e)| Some((k.clone(), e.used, e.decoded.as_ref()?.bytes())))
        .collect();
    unshown.sort_by_key(|(_, used, _)| std::cmp::Reverse(*used));
    let mut kept = 0;
    let mut gone = Vec::new();
    for (key, _, bytes) in unshown {
        if key.look != Look::Viewer && kept + bytes <= KEPT_BYTES {
            kept += bytes;
        } else {
            gone.extend(all.entries.remove(&key).and_then(|e| e.decoded));
        }
    }
    free(gone, cx);
}

/// Later, as `drop_image` misses a window that is being updated.
fn free(gone: impl IntoIterator<Item = Decoded>, cx: &mut App) {
    for decoded in gone {
        cx.defer(move |cx| cx.drop_image(decoded.image, None));
    }
}

/// The file may have changed since it was last shown.
pub(super) fn forget(path: &Path, cx: &mut App) {
    let all = pictures(cx);
    all.failed.remove(path);
    let old: Vec<Key> = all
        .entries
        .keys()
        .filter(|k| k.path == path)
        .cloned()
        .collect();
    let gone: Vec<_> = old
        .iter()
        .filter_map(|k| all.entries.remove(k)?.decoded)
        .collect();
    if !gone.is_empty() {
        cx.refresh_windows();
    }
    free(gone, cx);
}

pub(super) fn is_broken(path: &Path, cx: &App) -> bool {
    cx.try_global::<Pictures>()
        .is_some_and(|all| all.failed.contains(path))
}

/// Decoded only once it is on screen: a thread lays out every message.
/// Give the element around it an id of its own.
pub(super) fn picture(path: PathBuf, w: f32, h: f32, radius: f32, look: Look) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if !window.content_mask().bounds.intersects(&bounds) {
                return None;
            }
            let scale = window.scale_factor();
            let px = |side: Pixels| ((side.as_f32() * scale).round() as u32).max(1);
            let key = Key {
                path,
                w: px(bounds.size.width),
                h: px(bounds.size.height),
                look,
            };
            window.with_global_id("picture".into(), |id, window| {
                window.with_element_state(id, |_: Option<Option<Rc<Held>>>, _| {
                    let (held, decoded) = show(&key, cx);
                    (decoded, held)
                })
            })
        },
        move |bounds, decoded, window, _| {
            if let Some(Decoded { image, full }) = decoded {
                let at = match look {
                    Look::Cut => bounds,
                    Look::Whole | Look::Viewer => ObjectFit::Contain.get_bounds(bounds, full),
                };
                let corners = Corners::all(ui_px(radius));
                window
                    .paint_image(bounds, at, corners, image, 0, false)
                    .ok();
            }
        },
    )
    .w(ui_px(w))
    .h(ui_px(h))
    .flex_none()
}

/// The decoded pictures of `path`: how each shows, and its image.
#[cfg(test)]
pub(super) fn decoded_of(path: &Path, cx: &App) -> Vec<(Look, Arc<RenderImage>)> {
    let Some(all) = cx.try_global::<Pictures>() else {
        return Vec::new();
    };
    let of_path = all.entries.iter().filter(|(k, _)| k.path == path);
    of_path
        .filter_map(|(k, e)| Some((k.look, e.decoded.as_ref()?.image.clone())))
        .collect()
}
