//! Bundled artwork and Finder app icons, rasterized off the UI thread by
//! Rune's image cache.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pinch_proto::{Harness, ProcessKind};
use rune::{Color, El, Image, ImageCache, OwnedIcon, SurfaceFit, el, icon};

pub const SETTINGS: &[u8] = include_bytes!("../assets/icons/settings.svg");
pub const X: &str = include_str!("../assets/icons/x.svg");
pub const UNDO: &str = include_str!("../assets/icons/undo.svg");
pub const CHECK: &str = include_str!("../assets/icons/check.svg");
pub const DAEMON: &[u8] = include_bytes!("../../../assets/brand/daemon.svg");
pub const WORDMARK: &[u8] = include_bytes!("../../../assets/brand/wordmark.svg");

/// Retina displays; the cache mips down for 1× screens.
const SCALE: f32 = 2.0;

/// A full-colour SVG drawn `size` points square.
pub fn svg(cache: &ImageCache, bytes: &'static [u8], size: f32) -> El {
    picture(&cache.svg(bytes, size, SCALE), size)
}

/// A one-colour SVG drawn in `color`.
pub fn tinted(cache: &ImageCache, bytes: &'static [u8], w: f32, h: f32, color: Color) -> El {
    let image = cache.svg(bytes, w.max(h), SCALE);
    el().size(w, h)
        .pixels_fit(image.pixels(), SurfaceFit::Fit)
        .pixels_tint(color)
}

/// A stroke icon that takes its colour from `.color()` and `group_color`.
pub fn glyph(svg: &'static str, size: f32) -> El {
    thread_local! {
        static ICONS: RefCell<HashMap<usize, Option<OwnedIcon>>> = RefCell::new(HashMap::new());
    }
    let owned = ICONS.with(|icons| {
        icons
            .borrow_mut()
            .entry(svg.as_ptr() as usize)
            .or_insert_with(|| OwnedIcon::from_restricted_svg("pinch-icon", svg).ok())
            .clone()
    });
    match owned {
        Some(owned) => icon(owned, size),
        None => el().size(size, size),
    }
}

fn picture(image: &Image, size: f32) -> El {
    // Draws once the cache finishes decoding, without re-running the view.
    el().size(size, size)
        .pixels_fit(image.pixels(), SurfaceFit::Fit)
}

pub fn runtime(cache: &ImageCache, kind: &ProcessKind) -> El {
    let bytes: &'static [u8] = match kind {
        ProcessKind::Node => include_bytes!("../assets/runtimes/node.svg"),
        ProcessKind::Python => include_bytes!("../assets/runtimes/python.svg"),
        ProcessKind::Npm => include_bytes!("../assets/runtimes/npm.svg"),
        ProcessKind::Pnpm => include_bytes!("../assets/runtimes/pnpm.svg"),
        ProcessKind::Yarn => include_bytes!("../assets/runtimes/yarn.svg"),
        ProcessKind::Bun => include_bytes!("../assets/runtimes/bun.svg"),
        ProcessKind::Cargo => include_bytes!("../assets/runtimes/rust.svg"),
        ProcessKind::Other(name) if name.eq_ignore_ascii_case("cloudflared") => {
            include_bytes!("../assets/runtimes/cloudflared.svg")
        }
        ProcessKind::Other(_) => return el().size(20.0, 20.0),
    };
    svg(cache, bytes, 20.0)
}

pub fn harness(cache: &ImageCache, harness: Option<Harness>, color: Color) -> El {
    let bytes: &'static [u8] = match harness {
        Some(Harness::ClaudeCode) => include_bytes!("../assets/harnesses/claude-mark.svg"),
        Some(Harness::Codex) => include_bytes!("../assets/harnesses/openai-mark.svg"),
        Some(Harness::Cursor) => include_bytes!("../assets/harnesses/cursor-mark.svg"),
        Some(Harness::OpenCode) => include_bytes!("../assets/harnesses/opencode-mark.svg"),
        Some(Harness::Zeron) => include_bytes!("../assets/harnesses/zeron-logo.svg"),
        Some(Harness::Terminal) | None => include_bytes!("../assets/harnesses/terminal.svg"),
        Some(Harness::GeminiCli | Harness::Copilot) => {
            include_bytes!("../assets/harnesses/file-code.svg")
        }
    };
    tinted(cache, bytes, 14.0, 14.0, color)
}

/// The icon Finder shows for an app bundle, falling back to the runtime
/// icon for process groups without one.
pub fn app(cache: &ImageCache, bundle: Option<&str>, name: &str) -> El {
    let Some(bundle) = bundle else {
        return runtime(cache, &ProcessKind::from_exe(name));
    };
    match app_icon_png(bundle) {
        Some(png) => picture(&cache.load(png), 20.0),
        None => el().size(20.0, 20.0),
    }
}

/// Finder icons rendered once per bundle, as PNG bytes.
type Png = Option<Arc<[u8]>>;
static APP_ICONS: Mutex<Option<HashMap<String, Png>>> = Mutex::new(None);

fn app_icon_png(bundle: &str) -> Png {
    let mut icons = APP_ICONS.lock().unwrap_or_else(|e| e.into_inner());
    icons
        .get_or_insert_with(HashMap::new)
        .entry(bundle.to_owned())
        .or_insert_with(|| render_app_icon(bundle, 64).map(Arc::from))
        .clone()
}

/// Render icons for `bundles` ahead of time, off the UI thread.
pub fn prepare_app_icons<'a>(bundles: impl IntoIterator<Item = &'a str>) {
    for bundle in bundles {
        app_icon_png(bundle);
    }
}

/// Render the bundle's Finder icon into a square PNG. AppKit allows this off
/// the main thread: the bitmap context is current only on this thread.
fn render_app_icon(bundle: &str, size: isize) -> Option<Vec<u8>> {
    use objc2::AllocAnyThread;
    use objc2_app_kit::{
        NSBitmapImageFileType, NSBitmapImageRep, NSCompositingOperation, NSDeviceRGBColorSpace,
        NSGraphicsContext, NSWorkspace,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

    // Finder's icon for a missing path is a blank document.
    if !std::path::Path::new(bundle).exists() {
        return None;
    }
    let image = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(bundle));
    // SAFETY: a null plane pointer asks AppKit to allocate the pixel buffer.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            size,
            size,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let side = size as f64;
    image.drawInRect_fromRect_operation_fraction(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side)),
        NSRect::ZERO,
        NSCompositingOperation::SourceOver,
        1.0,
    );
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    // SAFETY: an empty dictionary is valid PNG properties.
    let png = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}
