//! The annotated screenshot of `Snapshot(use_vision=True)`: the display the snapshot is about, captured by the system's
//! `screencapture` tool and scaled down, a numbered box drawn over each element on it (ids match the snapshot's),
//! encoded as PNG off the event loop.
use crate::clipboard::{bitmap_context, encode_png};
use crate::displays::DisplayInfo;
use desktop_mcp_core::snapshot::{BoundingBox, TreeNode};
use objc2_core_foundation::{CFAttributedString, CFData, CFDictionary, CFRetained, CFString, CFType, CGAffineTransform, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGColor, CGContext, CGGetActiveDisplayList, CGImage, CGInterpolationQuality};
use objc2_core_text::{kCTFontAttributeName, kCTForegroundColorAttributeName, CTFont, CTLine};
use objc2_image_io::CGImageSource;
use std::collections::HashSet;
use std::time::Duration;

/// The longer side of the image at most. One display's 13 pt text is still readable at this size; three displays side
/// by side were not (2026-12-23), so only one is shown.
const MAX_SIDE: f64 = 1568.0;
/// The numbers' font size, in image pixels.
const LABEL_SIZE: f64 = 12.0;

/// An annotated screenshot, and how to turn its coordinates into the screen's.
pub struct Shot {
    pub png: Vec<u8>,
    pub note: String,
}

/// Asks for Screen Recording once when it is not granted; whether it is granted.
pub fn ensure_permission() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess() || objc2_core_graphics::CGRequestScreenCaptureAccess()
}

/// The displays' ids in the window server's order, which `screencapture -D` numbers from 1.
pub(crate) fn active_ids() -> Vec<u32> {
    let mut count = 0u32;
    unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
    let mut ids = vec![0u32; count as usize];
    unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) };
    ids.truncate(count as usize);
    ids
}

/// One display as TIFF bytes (uncompressed: 0.12 s, where PNG took 0.26 s to be compressed and then read back), or `None` when it could not be captured (no permission, display gone).
pub(crate) async fn capture(display: &DisplayInfo, ids: &[u32]) -> Option<Vec<u8>> {
    let number = ids.iter().position(|id| *id == display.id)? + 1;
    let path = std::env::temp_dir().join(format!("desktop-mcp-{}.tiff", uuid::Uuid::new_v4()));
    let argv = ["/usr/sbin/screencapture", "-x", "-D", &number.to_string(), "-t", "tiff", &path.to_string_lossy()].map(str::to_string).to_vec();
    let run = crate::process::run(argv, Duration::from_secs(10)).await;
    let bytes = std::fs::read(&path).ok();
    let _ = std::fs::remove_file(&path);
    bytes.filter(|_| run.is_ok_and(|run| run.status == 0))
}

/// The annotated screenshot of `display`; `None` when it could not be captured.
pub async fn annotated(nodes: Vec<TreeNode>, display: DisplayInfo) -> Option<Shot> {
    let image = capture(&display, &active_ids()).await?;
    crate::main_loop::offload(move || compose(&image, &display, &nodes)).await
}

fn decode(image: &[u8]) -> Option<CFRetained<CGImage>> {
    let source = unsafe { CGImageSource::with_data(&CFData::from_bytes(image), None) }?;
    unsafe { source.image_at_index(0, None) }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } }
}

/// `image`, a capture of `display`, at most one pixel per point and [`MAX_SIDE`] long, with the boxes of the `nodes` on
/// that display. Scaled first, so the numbers stay readable.
pub fn compose(image: &[u8], display: &DisplayInfo, nodes: &[TreeNode]) -> Option<Shot> {
    let frame = &display.logical;
    let scale = (MAX_SIDE / frame.width.max(frame.height)).min(1.0);
    let (width, height) = (((frame.width * scale).round() as usize).max(1), ((frame.height * scale).round() as usize).max(1));
    let context = bitmap_context(width, height)?;
    let c = Some(&*context);
    CGContext::set_interpolation_quality(c, CGInterpolationQuality::High);
    CGContext::draw_image(c, rect(0.0, 0.0, width as f64, height as f64), Some(&*decode(image)?));
    // Everything below is in top-left coordinates.
    CGContext::translate_ctm(c, 0.0, height as f64);
    CGContext::scale_ctm(c, 1.0, -1.0);
    CGContext::set_text_matrix(c, CGAffineTransform { a: 1.0, b: 0.0, c: 0.0, d: -1.0, tx: 0.0, ty: 0.0 });

    let font = unsafe { CTFont::with_name(&CFString::from_static_str("Helvetica"), LABEL_SIZE, std::ptr::null()) };
    let to_pixels = |x: i64, y: i64| (((x as f64 - frame.x) * scale) as i64, ((y as f64 - frame.y) * scale) as i64);

    let mut seen: HashSet<BoundingBox> = HashSet::new();
    for (label, node) in nodes.iter().enumerate() {
        let b = node.bounding_box;
        let (cx, cy) = ((b.left + b.right) as f64 / 2.0, (b.top + b.bottom) as f64 / 2.0);
        if b.width <= 0 || b.height <= 0 || !display.contains(cx, cy) || !seen.insert(b) {
            continue;
        }
        let ((x1, y1), (x2, y2)) = (to_pixels(b.left, b.top), to_pixels(b.right, b.bottom));
        let (r, g, bl) = label_color(label);
        CGContext::set_rgb_stroke_color(c, r, g, bl, 1.0);
        CGContext::set_line_width(c, 2.0);
        CGContext::stroke_rect(c, rect(x1 as f64 + 1.0, y1 as f64 + 1.0, (x2 - x1) as f64 - 2.0, (y2 - y1) as f64 - 2.0));

        let white = CGColor::new_srgb(1.0, 1.0, 1.0, 1.0);
        let keys: [&CFString; 2] = unsafe { [kCTFontAttributeName, kCTForegroundColorAttributeName] };
        let values: [&CFType; 2] = [&font, &white];
        let attributes = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        let text = unsafe { CFAttributedString::new(None, Some(&CFString::from_str(&label.to_string())), Some(attributes.as_opaque())) }?;
        let line = unsafe { CTLine::with_attributed_string(&text) };
        let (mut ascent, mut descent, mut leading) = (0.0, 0.0, 0.0);
        let text_width = unsafe { line.typographic_bounds(&mut ascent, &mut descent, &mut leading) }.ceil() as i64;
        let text_height = (ascent + descent).ceil() as i64;
        // The tag sits above the box's right edge, or below it when there is no room.
        let tag_x = x2 - text_width - 4;
        let mut tag_y = y1 - text_height - 4;
        if tag_y < 0 {
            tag_y = y2;
        }
        CGContext::set_rgb_fill_color(c, r, g, bl, 1.0);
        CGContext::fill_rect(c, rect(tag_x as f64, tag_y as f64, (text_width + 4) as f64, (text_height + 4) as f64));
        CGContext::set_text_position(c, (tag_x + 2) as f64, (tag_y + 2) as f64 + ascent);
        unsafe { line.draw(&context) };
    }
    let png = encode_png(&*CGBitmapContextCreateImage(Some(&context))?)?;
    let note = format!(
        "The image shows one display, at {width}x{height}: multiply image coordinates by {:.4} and add [{},{}] for screen coordinates.",
        frame.width / width as f64, frame.x as i64, frame.y as i64
    );
    Some(Shot { png, note })
}

/// A stable colour per label, dark enough for the white number (each channel 50 to 180): a splitmix sequence seeded by the label.
fn label_color(label: usize) -> (f64, f64, f64) {
    let mut state = (label as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut next = || {
        state = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        state = (state ^ (state >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        state ^= state >> 31;
        (50 + state % 131) as f64 / 255.0
    };
    (next(), next(), next())
}
