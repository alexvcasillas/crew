//! `view_image`: the agent's own smaller copy of a picture. The person's
//! attachments stay full size.

use crew_core::ids::RunId;
use crew_core::text::base64;
use crew_proto::{ImageCrop, ViewedImage};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat};

use crate::service::Service;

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
    let longest = longest.max(64);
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
        let agent = self.db().store.run(run).map_err(|e| e.to_string())?.agent;
        let settings = self.db().store.agent_checks(agent).unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            shrink(&bytes, crop, settings.screenshot_px, settings.jpeg)
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
