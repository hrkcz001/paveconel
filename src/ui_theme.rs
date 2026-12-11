//! Process-private instrument typography and color roles. No system font installation.
use std::sync::OnceLock;
use windows_sys::Win32::Graphics::Gdi::*;

pub(super) const fn rgb(r: u32, g: u32, b: u32) -> u32 { r | (g << 8) | (b << 16) }
pub(super) const BG: u32 = rgb(18, 14, 9);
pub(super) const FACE: u32 = rgb(32, 24, 13);
pub(super) const EDGE: u32 = rgb(116, 84, 32);
pub(super) const TEXT: u32 = rgb(244, 207, 82);
pub(super) const MUTED: u32 = rgb(177, 142, 76);
pub(super) const DISABLED: u32 = rgb(137, 134, 127);
pub(super) const DISABLED_FACE: u32 = rgb(29, 28, 26);
pub(super) const ACCENT: u32 = rgb(244, 208, 77);
pub(super) const WARNING: u32 = rgb(255, 164, 31);
pub(super) const HOT: u32 = rgb(255, 104, 63);
/// Static industrial mark, not a meter and deliberately not telemetry-derived.
/// Alternating narrow/wide bars occupy 88 by 10 logical pixels without a frame.
pub(super) unsafe fn barcode(dc: HDC, x: i32, y: i32, dpi: u32) {
    let scale = |v: i32| ((i64::from(v) * i64::from(dpi.clamp(96, 768)) + 48) / 96) as i32;
    let background_brush = CreateSolidBrush(BG);
    let background = windows_sys::Win32::Foundation::RECT {
        left: scale(x), top: scale(y), right: scale(x + 88), bottom: scale(y + 10),
    };
    FillRect(dc, &background, background_brush);
    DeleteObject(background_brush);
    let brush = CreateSolidBrush(MUTED);
    let mut offset = 0;
    for (index, width) in [2, 1, 3, 1, 1, 4, 2, 1, 3, 2, 1, 1, 3, 1, 2, 4, 1, 2, 1, 3].into_iter().enumerate() {
        let height = if index % 7 == 0 { 10 } else { 8 };
        let rect = windows_sys::Win32::Foundation::RECT {
            left: scale(x + offset), top: scale(y),
            right: scale(x + offset + width), bottom: scale(y + height),
        };
        FillRect(dc, &rect, brush);
        offset += width + if index % 3 == 0 { 3 } else { 2 };
    }
    DeleteObject(brush);
}

const FONT: &[u8] = include_bytes!("../assets/ShareTechMono-Regular.ttf");
static PRIVATE_FONT: OnceLock<usize> = OnceLock::new();

pub(super) unsafe fn font(size: i32, dpi: u32) -> HFONT {
    weighted_font(size, dpi, 400)
}

pub(super) unsafe fn weighted_font(size: i32, dpi: u32, weight: i32) -> HFONT {
    // GDI copies the embedded bytes. Keep this private resource for the process
    // lifetime, including secondary windows and fonts recreated during DPI changes.
    let handle = *PRIVATE_FONT.get_or_init(|| {
        let mut count = 0u32;
        AddFontMemResourceEx(FONT.as_ptr().cast(), FONT.len() as u32,
            std::ptr::null(), &mut count) as usize
    });
    let face: Vec<u16> = if handle != 0 { "Share Tech Mono" } else { "Consolas" }
        .encode_utf16().chain(Some(0)).collect();
    CreateFontW(-((size as i64 * dpi.clamp(96, 768) as i64 + 48) / 96) as i32,
        0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0,
        CLEARTYPE_QUALITY as u32, 0, face.as_ptr())
}
