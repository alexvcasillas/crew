//! `view_image`: the agent's own smaller copy of a picture. The person's
//! attachments stay full size.

use crew_core::attachment::MAX_PIXELS;
use crew_core::checks::{CheckRun, CheckRunKind, CheckState, Reading, image_tokens};
use crew_core::ids::{RunId, ThreadId};
use crew_core::text::base64;
use crew_proto::{ImageCrop, ViewedImage};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat};

use crate::service::{Service, log, now_ms};

const JPEG_QUALITY: u8 = 80;

/// Crops to `crop`, clamped to the picture, then fits the longest side in
/// `longest`. JPEG at quality 80 when `jpeg`, else PNG.
pub(crate) fn shrink(
    bytes: &[u8],
    crop: Option<ImageCrop>,
    longest: u32,
    jpeg: bool,
) -> Result<ViewedImage, String> {
    let unreadable = |e: image::ImageError| format!("Couldn't read the picture: {e}");
    let format = image::guess_format(bytes).map_err(unreadable)?;
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(unreadable)?;
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("The picture is too big to open: {w}×{h}."));
    }
    let mut img = image::load_from_memory_with_format(bytes, format).map_err(unreadable)?;
    let (ow, oh) = img.dimensions();
    if let Some(c) = crop {
        if c.x >= ow || c.y >= oh || c.w == 0 || c.h == 0 {
            return Err(format!(
                "That crop is outside the picture, which is {ow}×{oh}."
            ));
        }
        let (x, y) = (c.x, c.y);
        let w = c.w.min(ow - x);
        let h = c.h.min(oh - y);
        img = img.crop_imm(x, y, w, h);
    }
    let (w, h) = img.dimensions();
    // 0 is "Full size".
    let longest = if longest == 0 {
        u32::MAX
    } else {
        longest.max(64)
    };
    if w.max(h) > longest {
        let (nw, nh) = if w >= h {
            (
                longest,
                ((h as u64 * longest as u64) / w as u64).max(1) as u32,
            )
        } else {
            (
                ((w as u64 * longest as u64) / h as u64).max(1) as u32,
                longest,
            )
        };
        img = img.resize_exact(nw, nh, FilterType::CatmullRom);
    } else if crop.is_none() {
        // Small enough already: sent as it is.
        let mime = if format == ImageFormat::Png {
            "image/png"
        } else {
            "image/jpeg"
        };
        return Ok(ViewedImage {
            mime: mime.into(),
            data: base64(bytes),
            width: w,
            height: h,
            original_width: ow,
            original_height: oh,
        });
    }
    let (width, height) = img.dimensions();
    let mut out = Vec::new();
    let mime = if jpeg {
        let rgb = DynamicImage::ImageRgb8(img.to_rgb8());
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
        enc.encode_image(&rgb).map_err(|e| e.to_string())?;
        "image/jpeg"
    } else {
        img.write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        "image/png"
    };
    Ok(ViewedImage {
        mime: mime.into(),
        data: base64(&out),
        width,
        height,
        original_width: ow,
        original_height: oh,
    })
}

impl Service {
    pub(crate) async fn view_image(
        &self,
        run: RunId,
        path: &str,
        crop: Option<ImageCrop>,
    ) -> Result<ViewedImage, String> {
        let (_, bytes, _) = self.read_picture(run, path, "viewed")?;
        let stored = self.db().store.run(run).map_err(|e| e.to_string())?;
        let settings = self
            .db()
            .store
            .agent_checks(stored.agent)
            .unwrap_or_default();
        if crop.is_some() && !settings.crop {
            return Err("Cropping is off for this agent; ask without a crop.".into());
        }
        let viewed = tokio::task::spawn_blocking(move || {
            shrink(&bytes, crop, settings.screenshot_px, settings.jpeg)
        })
        .await
        .map_err(|e| e.to_string())??;
        self.keep_image_saving(run, stored.thread, &viewed);
        Ok(viewed)
    }

    /// One `image` row in check_runs, so Usage › Savings can count it.
    fn keep_image_saving(&self, run: RunId, thread: ThreadId, viewed: &ViewedImage) {
        let db = self.db();
        let Ok(project) = db.store.project_of_thread(thread) else {
            return;
        };
        let record = CheckRun {
            key: format!("image-{}", now_ms()),
            run,
            thread,
            project: project.id,
            check_id: "view_image".into(),
            name: "Screenshot".into(),
            tool: "view_image".into(),
            kind: CheckRunKind::Image,
            started_at_ms: now_ms(),
            secs: 0,
            state: CheckState::Passed,
            cached: false,
            timed_out: false,
            reading: Reading::Structured,
            tokens_full: image_tokens(viewed.original_width, viewed.original_height),
            tokens_summary: image_tokens(viewed.width, viewed.height),
            log: None,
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
        if let Err(e) = db.store.add_check_run(&record) {
            log(format!("couldn't keep a picture's saving: {e}"));
        }
    }
}
