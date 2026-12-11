//! Paint native buttons without replacing their check state, UIA roles or keyboard input.
use super::{theme, wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, IsWindowEnabled, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
const HOT: &str = "paveconel.widget.hot";
const WHEEL_REMAINDER: &str = "paveconel.widget.wheel.remainder";
const SUBCLASS: usize = 1;

pub(super) unsafe fn text_flags(hwnd: HWND) -> u32 {
    if SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL != 0 { DT_HIDEPREFIX } else { 0 }
}
pub(super) unsafe fn install(hwnd: HWND) {
    SetWindowSubclass(hwnd, Some(procedure), SUBCLASS, 0);
}
// Separate from button/dial theming: leave all EDIT behavior native.
const CURVE_PLACEHOLDER_SUBCLASS: usize = 2;
pub(super) unsafe fn install_curve_placeholder(hwnd: HWND) {
    SetWindowSubclass(hwnd, Some(curve_placeholder_procedure), CURVE_PLACEHOLDER_SUBCLASS, 0);
    InvalidateRect(hwnd, std::ptr::null(), 1);
}

unsafe fn paint_curve_placeholder(hwnd: HWND, dc: HDC) {
    if dc.is_null() || GetFocus() == hwnd || GetWindowTextLengthW(hwnd) != 0 { return; }
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    // Native formatting rectangle and font keep margins/DPI aligned with real input.
    // Transparent ink preserves the parent's existing EDIT background brush.
    let mut rect: RECT = std::mem::zeroed();
    SendMessageW(hwnd, EM_GETRECT, 0, &mut rect as *mut RECT as LPARAM);
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() { SelectObject(dc, font); }
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, theme::MUTED);
    let cue = wide("Enter fan curve");
    DrawTextW(dc, cue.as_ptr(), (cue.len() - 1) as i32, &mut rect,
        DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
    RestoreDC(dc, saved);
}

unsafe fn paint_retained_curve(hwnd: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    let mut rect: RECT = std::mem::zeroed();
    SendMessageW(hwnd, EM_GETRECT, 0, &mut rect as *mut RECT as LPARAM);
    let brush = SendMessageW(GetParent(hwnd), WM_CTLCOLOREDIT, dc as usize, hwnd as LPARAM) as HBRUSH;
    FillRect(dc, &rect, brush);
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() { SelectObject(dc, font); }
    IntersectClipRect(dc, rect.left, rect.top, rect.right, rect.bottom);
    let mut text = vec![0u16; GetWindowTextLengthW(hwnd) as usize + 1];
    let length = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) as usize;
    let first = (SendMessageW(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0) as usize).min(length);
    let point = SendMessageW(hwnd, EM_POSFROMCHAR, first, 0) as u32;
    let (x, y) = if point == u32::MAX { (rect.left, rect.top) }
        else { ((point as u16 as i16) as i32, ((point >> 16) as u16 as i16) as i32) };
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, theme::TEXT);
    TextOutW(dc, x, rect.top + y, text[first..].as_ptr(), (length - first) as i32);
    paint_curve_placeholder(hwnd, dc);
    RestoreDC(dc, saved);
}

unsafe extern "system" fn curve_placeholder_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(curve_placeholder_procedure), id);
        return DefSubclassProc(hwnd, message, w, l);
    }
    // Disabled EDIT ignores WM_CTLCOLORSTATIC text ink. Paint only its client
    // surface during one-miss grace; never toggle WS_DISABLED to obtain live ink.
    if matches!(message, WM_PAINT | WM_PRINTCLIENT) && IsWindowEnabled(hwnd) == 0
        && super::panel::retains_control_paint(hwnd) {
        let result = DefSubclassProc(hwnd, message, w, l);
        if message == WM_PRINTCLIENT || w != 0 { paint_retained_curve(hwnd, w as HDC); }
        else {
            let dc = GetDC(hwnd);
            if !dc.is_null() { paint_retained_curve(hwnd, dc); }
            ReleaseDC(hwnd, dc);
        }
        return result;
    }
    // EDIT always paints and processes text, selection, caret, undo and input first.
    let result = DefSubclassProc(hwnd, message, w, l);
    match message {
        WM_PRINTCLIENT => paint_curve_placeholder(hwnd, w as HDC),
        WM_PAINT => {
            let dc = if w != 0 { w as HDC } else { GetDC(hwnd) };
            if !dc.is_null() {
                paint_curve_placeholder(hwnd, dc);
                if w == 0 { ReleaseDC(hwnd, dc); }
            }
        }
        WM_SETFOCUS | WM_KILLFOCUS | WM_SETTEXT | WM_CHAR | WM_KEYDOWN |
        WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO | EM_UNDO | EM_REPLACESEL |
        WM_SETFONT | WM_ENABLE | WM_SIZE | EM_SETMARGINS => {
            InvalidateRect(hwnd, std::ptr::null(), 1);
        }
        _ => {}
    }
    result
}

pub(super) unsafe fn hot(hwnd: HWND) -> bool { !GetPropW(hwnd, wide(HOT).as_ptr()).is_null() }
pub(super) unsafe fn focus_outline(dc: HDC, rect: &RECT) {
    let brush=CreateSolidBrush(theme::ACCENT);
    FrameRect(dc,rect,brush);
    DeleteObject(brush);
}
fn scale(value: i32, dpi: u32) -> i32 { ((value as i64 * dpi as i64 + 48) / 96) as i32 }
const VK_PRIOR_KEY: usize = 0x21;
const VK_NEXT_KEY: usize = 0x22;
const VK_HOME_KEY: usize = 0x24;
const VK_END_KEY: usize = 0x23;
const VK_LEFT_KEY: usize = 0x25;
const VK_UP_KEY: usize = 0x26;
const VK_RIGHT_KEY: usize = 0x27;
const VK_DOWN_KEY: usize = 0x28;

fn format_rate(rate: f64) -> String {
    if rate.fract() == 0.0 { format!("{rate:.0}") } else { rate.to_string() }
}
// The finite arc is 1..=49; a separate final detent is unlimited, wire value 0.
// A convex curve with zero initial slope: half = 15, three quarters = 30, full = 50.
fn arc_rate(x: f64) -> f64 { x * x * (250.0 / 3.0 + x * (-60.0 + x * 80.0 / 3.0)) }
pub(super) fn dial_position(rate: f64) -> f64 {
    if rate == 0.0 { return 50.0; }
    if rate >= 50.0 { return 49.0; }
    let target = rate.clamp(0.01, 50.0);
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..48 {
        let mid = (low + high) / 2.0;
        if arc_rate(mid) < target { low = mid; } else { high = mid; }
    }
    1.0 + 48.0 * (low + high) / 2.0
}
fn position_rate(position: f64) -> f64 {
    if position >= 49.5 { 0.0 }
    else {
        let x = ((position - 1.0) / 48.0).clamp(0.0, 1.0);
        (arc_rate(x) * 100.0).round().max(1.0) / 100.0
    }
}
pub(super) fn dial_label(rate: f64) -> String {
    if rate == 0.0 { "Unlim".into() } else { format_rate(rate) }
}
unsafe fn dial_value(hwnd: HWND) -> f64 {
    super::parse_ramp_rate(&super::get_text(GetParent(hwnd), super::panel::ID_RAMP_RATE)).unwrap_or(0.0)
}
unsafe fn set_dial_value(hwnd: HWND, value: f64) {
    let rate = value.clamp(0.0, 300.0);
    let text = format_rate(rate);
    let parent = GetParent(hwnd);
    super::set_label(parent, super::panel::ID_RAMP_RATE, &text);
    let caption = wide(&format!("Ramp-down rate: {}{}", dial_label(rate), if rate == 0.0 { "" } else { " pp/s" }));
    SetWindowTextW(hwnd, caption.as_ptr());
    InvalidateRect(hwnd, std::ptr::null(), 0);
}
unsafe fn commit_dial(hwnd: HWND) {
    SendMessageW(GetParent(hwnd), WM_COMMAND, super::panel::ID_RAMP_APPLY as usize, 0);
}
fn rate_at_point(x: i32, y: i32, width: i32, height: i32) -> Option<f64> {
    let dx = x as f64 - width as f64 / 2.0;
    let dy = y as f64 - height as f64 / 2.0;
    if dx * dx + dy * dy < (width.min(height) as f64 * 0.20).powi(2) { return None; }
    let angle = dy.atan2(dx).to_degrees().rem_euclid(360.0);
    let offset = if angle >= 135.0 { angle - 135.0 }
        else if angle <= 45.0 { angle + 225.0 }
        else { return None; };
    Some(position_rate((1.0 + offset / 270.0 * 49.0).clamp(1.0, 50.0)))
}
unsafe fn dial_pointer_rate(hwnd: HWND, l: LPARAM) {
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let x = (l as u32 & 0xffff) as i16 as i32;
    let y = ((l as u32 >> 16) & 0xffff) as i16 as i32;
    if let Some(rate) = rate_at_point(x, y, rect.right, rect.bottom) {
        set_dial_value(hwnd, rate);
    }
}
unsafe fn dial_key(hwnd: HWND, key: usize) -> bool {
    let current = dial_value(hwnd);
    let next = match key {
        VK_LEFT_KEY | VK_DOWN_KEY => adjusted_rate(current, -0.25),
        VK_RIGHT_KEY | VK_UP_KEY => adjusted_rate(current, 0.25),
        VK_PRIOR_KEY => adjusted_rate(current, 5.0),
        VK_NEXT_KEY => adjusted_rate(current, -5.0),
        VK_HOME_KEY => 0.01,
        VK_END_KEY => 0.0,
        _ => return false,
    };
    set_dial_value(hwnd, next);
    commit_dial(hwnd);
    true
}

unsafe fn wheel_remainder(hwnd: HWND) -> i32 {
    GetPropW(hwnd, wide(WHEEL_REMAINDER).as_ptr()) as isize as i32
}
unsafe fn set_wheel_remainder(hwnd: HWND, remainder: i32) {
    SetPropW(hwnd, wide(WHEEL_REMAINDER).as_ptr(), remainder as isize as _);
}
unsafe fn take_wheel_notches(hwnd: HWND, delta: i16) -> i32 {
    let total = wheel_remainder(hwnd).saturating_add(i32::from(delta));
    let notches = total / 120;
    set_wheel_remainder(hwnd, total % 120);
    notches
}

fn adjusted_rate(rate: f64, delta: f64) -> f64 {
    if rate == 0.0 { return if delta < 0.0 { 50.0 } else { 0.0 }; }
    let next = dial_position(rate) + delta;
    if next > 49.0 { 0.0 } else { position_rate(next.max(1.0)) }
}

fn adjusted_wheel_rate(rate: f64, notches: i32) -> f64 {
    // A batched message must preserve the existing one-detent transition at each notch.
    let direction = f64::from(notches.signum()) * 0.25;
    (0..notches.unsigned_abs()).fold(rate, |rate, _| adjusted_rate(rate, direction))
}
#[cfg(test)]
mod ramp_tests {
    use super::*;
    use std::{cell::Cell, ptr::{null, null_mut}};

    struct WheelFixture { host: HWND, dial: HWND, commits: Box<Cell<usize>> }
    impl WheelFixture {
        unsafe fn new() -> Self {
            unsafe extern "system" fn host_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                if message == WM_COMMAND && w == super::super::panel::ID_RAMP_APPLY as usize {
                    let commits = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Cell<usize>;
                    if !commits.is_null() { (*commits).set((*commits).get() + 1); }
                    return 0;
                }
                DefWindowProcW(hwnd, message, w, l)
            }
            let class = wide("Paveconel.IsolatedWheelBatchTest");
            let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(host_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            assert_ne!(RegisterClassW(&wc), 0);
            // Never shown: only this host counts commits; no application callback runs.
            let host = CreateWindowExW(0, class.as_ptr(), wide("").as_ptr(), WS_POPUP,
                0, 0, 120, 120, null_mut(), null_mut(), instance, null());
            assert!(!host.is_null());
            let commits = Box::new(Cell::new(0));
            SetWindowLongPtrW(host, GWLP_USERDATA, &*commits as *const Cell<usize> as isize);
            let edit = CreateWindowExW(0, wide("EDIT").as_ptr(), wide("0").as_ptr(), WS_CHILD,
                0, 0, 1, 1, host, super::super::panel::ID_RAMP_RATE as usize as _, instance, null());
            assert!(!edit.is_null());
            let dial = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("").as_ptr(), WS_CHILD,
                0, 0, 120, 120, host, super::super::panel::ID_RAMP_DIAL as usize as _, instance, null());
            assert!(!dial.is_null());
            install(dial);
            Self { host, dial, commits }
        }
        unsafe fn reset(&self, rate: f64) {
            set_dial_value(self.dial, rate);
            set_wheel_remainder(self.dial, 0);
            self.commits.set(0);
        }
        unsafe fn wheel(&self, delta: i16) {
            SendMessageW(self.dial, WM_MOUSEWHEEL, usize::from(delta as u16) << 16, 0);
        }
    }
    impl Drop for WheelFixture {
        fn drop(&mut self) { unsafe {
            DestroyWindow(self.host);
            UnregisterClassW(wide("Paveconel.IsolatedWheelBatchTest").as_ptr(),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()));
        } }
    }

    #[test]
    fn wheel_batches_match_successive_single_notches() { unsafe {
        let fixture = WheelFixture::new();
        fixture.reset(0.0);
        fixture.wheel(-120);
        assert_eq!(dial_value(fixture.dial), 50.0);
        fixture.wheel(-120);
        let successive = dial_value(fixture.dial);
        assert_eq!(successive, 49.52);
        assert_eq!(adjusted_wheel_rate(0.0, -2), successive);
        assert_eq!(fixture.commits.get(), 2);
        fixture.reset(0.0);
        fixture.wheel(-240);
        assert_eq!(dial_value(fixture.dial), successive,
            "two batched negative notches must leave Unlim at 49.52, just like separate messages");
        assert_eq!(fixture.commits.get(), 1);

        for (start, delta, expected) in [
            (0.0, -360, 49.04), (0.0, 240, 0.0),
            (15.25, -240, 14.71), (15.25, 240, 15.79),
            (0.01, -240, 0.01), (0.01, 240, 0.04),
            (49.75, 240, 0.0), (50.0, 240, 0.0),
            (0.0, i16::MIN, 0.01), (0.01, i16::MAX, 0.0),
        ] {
            fixture.reset(start);
            fixture.wheel(delta);
            assert_eq!(dial_value(fixture.dial), expected, "start={start}, delta={delta}");
            assert_eq!(fixture.commits.get(), 1);
            assert_eq!(wheel_remainder(fixture.dial), i32::from(delta) % 120);
        }
        for start in (0..=500).map(|tenth| f64::from(tenth) / 10.0) {
            for delta in [-360i16, -240, -120, 120, 240, 360] {
                fixture.reset(start);
                for _ in 0..(i32::from(delta) / 120).abs() {
                    fixture.wheel(delta.signum() * 120);
                }
                let successive = dial_value(fixture.dial);
                fixture.reset(start);
                fixture.wheel(delta);
                assert_eq!(dial_value(fixture.dial), successive, "start={start}, delta={delta}");
                assert_eq!(fixture.commits.get(), 1);
            }
        }
        for (start, first, second, expected) in [
            (0.0, -60i16, -180i16, 49.52), (15.25, 60, 180, 15.79),
            (0.0, -119, i16::MIN, 0.01), (0.01, 119, i16::MAX, 0.0),
        ] {
            fixture.reset(start);
            fixture.wheel(first);
            assert_eq!(dial_value(fixture.dial), start);
            assert_eq!(fixture.commits.get(), 0, "partial messages must not commit");
            fixture.wheel(second);
            assert_eq!(dial_value(fixture.dial), expected);
            assert_eq!(fixture.commits.get(), 1);
            assert_eq!(wheel_remainder(fixture.dial), (i32::from(first) + i32::from(second)) % 120);
        }
        for (start, key, expected) in [
            (0.0, VK_NEXT_KEY, 50.0), (0.0, VK_DOWN_KEY, 50.0),
            (15.25, VK_LEFT_KEY, 14.98), (15.25, VK_RIGHT_KEY, 15.52),
            (15.25, VK_PRIOR_KEY, 21.02), (15.25, VK_NEXT_KEY, 10.21),
            (0.0, VK_HOME_KEY, 0.01), (0.01, VK_RIGHT_KEY, 0.02),
        ] {
            fixture.reset(start);
            SendMessageW(fixture.dial, WM_KEYDOWN, key, 0);
            assert_eq!(dial_value(fixture.dial), expected);
            assert_eq!(fixture.commits.get(), 1);
        }
    } }

    #[test]
    fn dial_steps_grow_with_value_and_start_well_below_a_quarter() {
        let first = adjusted_rate(0.01, 0.25);
        assert!(first > 0.01 && first - 0.01 < 0.05, "first step: {first}");
        let steps: Vec<_> = [0.01, 1.0, 15.0, 30.0, 45.0].into_iter()
            .map(|rate| adjusted_rate(rate, 0.25) - rate).collect();
        assert!(steps.windows(2).all(|pair| pair[1] > pair[0]), "{steps:?}");
    }

    #[test]
    fn nonlinear_dial_hits_the_requested_landmarks_without_long_decimals() {
        assert_eq!(position_rate(1.0), 0.01);
        assert_eq!(position_rate(25.0), 15.0);
        assert_eq!(position_rate(37.0), 30.0);
        assert_eq!(position_rate(49.0), 50.0);
        assert_eq!(position_rate(50.0), 0.0);
        for rate in (1..=5000).map(|hundredth| hundredth as f64 / 100.0) {
            assert_eq!(position_rate(dial_position(rate)), rate);
        }
        let values: Vec<_> = (0..=4800).map(|n| position_rate(1.0 + n as f64 / 100.0)).collect();
        assert!(values.windows(2).all(|pair| pair[1] >= pair[0] && pair[1] - pair[0] <= 0.25));
        assert!(values.iter().all(|rate| *rate == (rate * 100.0).round() / 100.0));
    }

    #[test]
    fn pointer_and_keyboard_scale_have_distinct_unlimited_endpoint() {
        assert_eq!(rate_at_point(25, 95, 120, 120), Some(0.01));
        assert_eq!(rate_at_point(95, 95, 120, 120), Some(0.0));
        assert_eq!(position_rate(49.0), 50.0);
        assert_eq!(position_rate(50.0), 0.0);
        assert_eq!(dial_position(0.0), 50.0);
        assert_eq!(dial_label(0.0), "Unlim");
    }

    #[test]
    fn custom_existing_rates_are_not_relabelled_as_unlimited() {
        assert_eq!(dial_label(150.0), "150");
        assert_eq!(dial_position(150.0), 49.0);
        assert_eq!(dial_label(0.5), "0.5");
    }
}

#[cfg(test)]
mod curve_placeholder_tests {
    use super::*;
    use windows_sys::Win32::UI::Shell::GetWindowSubclass;
    use std::{cell::Cell, ptr::{null, null_mut}};

    const WIDTH: i32 = 360;
    const HEIGHT: i32 = 32;

    unsafe extern "system" fn host_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if matches!(message, WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC) {
            let dc = w as HDC;
            SetTextColor(dc, theme::TEXT);
            SetBkColor(dc, theme::FACE);
            SetDCBrushColor(dc, theme::FACE);
            return GetStockObject(DC_BRUSH) as LRESULT;
        }
        DefWindowProcW(hwnd, message, w, l)
    }

    unsafe extern "system" fn observe_destroy(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, data: usize) -> LRESULT {
        let result = DefSubclassProc(hwnd, message, w, l);
        if message == WM_NCDESTROY {
            let mut reference = 0;
            let removed = GetWindowSubclass(hwnd, Some(curve_placeholder_procedure), CURVE_PLACEHOLDER_SUBCLASS, &mut reference) == 0;
            (*(data as *const Cell<bool>)).set(removed);
            RemoveWindowSubclass(hwnd, Some(observe_destroy), id);
        }
        result
    }

    struct Bitmap { dc: HDC, bitmap: HBITMAP, previous: HGDIOBJ, bits: *mut u32 }
    impl Bitmap {
        unsafe fn new() -> Self {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = WIDTH;
            info.bmiHeader.biHeight = -HEIGHT;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bitmap.is_null() && !bits.is_null());
            let previous = SelectObject(dc, bitmap);
            Self { dc, bitmap, previous, bits: bits.cast() }
        }
        unsafe fn pixels(&self) -> Vec<u32> {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, (WIDTH * HEIGHT) as usize).iter().map(|pixel| pixel & 0xffffff).collect()
        }
    }
    impl Drop for Bitmap {
        fn drop(&mut self) { unsafe {
            SelectObject(self.dc, self.previous);
            assert_ne!(DeleteObject(self.bitmap), 0);
            assert_ne!(DeleteDC(self.dc), 0);
        } }
    }

    struct Fixture { host: HWND, edit: HWND, font: HFONT, cleaned: Box<Cell<bool>> }
    impl Fixture {
        unsafe fn new() -> Self {
            let class = wide("Paveconel.IsolatedCurvePlaceholderTest");
            let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(host_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            assert_ne!(RegisterClassW(&wc), 0);
            // Never shown, never activated; no application state, pipe or hardware.
            let host = CreateWindowExW(0, class.as_ptr(), wide("").as_ptr(), WS_POPUP,
                0, 0, WIDTH, HEIGHT, null_mut(), null_mut(), instance, null());
            assert!(!host.is_null());
            let edit = CreateWindowExW(0, wide("EDIT").as_ptr(), wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32, 0, 0, WIDTH, HEIGHT,
                host, 701usize as _, instance, null());
            assert!(!edit.is_null());
            let font = CreateFontW(-18, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32,
                0, 0, NONANTIALIASED_QUALITY as u32, 0, wide("Consolas").as_ptr());
            assert!(!font.is_null());
            SendMessageW(edit, WM_SETFONT, font as usize, 0);
            let cleaned = Box::new(Cell::new(false));
            Self { host, edit, font, cleaned }
        }
        unsafe fn render(&self) -> Vec<u32> {
            let bitmap = Bitmap::new();
            SendMessageW(self.edit, WM_PRINTCLIENT, bitmap.dc as usize, PRF_CLIENT as isize);
            bitmap.pixels()
        }
        unsafe fn native_pixels(&self) -> Vec<u32> {
            RemoveWindowSubclass(self.edit, Some(curve_placeholder_procedure), CURVE_PLACEHOLDER_SUBCLASS);
            let pixels = self.render();
            install_curve_placeholder(self.edit);
            pixels
        }
        unsafe fn text(&self) -> String {
            let mut buffer = [0u16; 256];
            let count = GetWindowTextW(self.edit, buffer.as_mut_ptr(), buffer.len() as i32);
            String::from_utf16_lossy(&buffer[..count as usize])
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { unsafe {
            if !self.host.is_null() { DestroyWindow(self.host); }
            DeleteObject(self.font);
            UnregisterClassW(wide("Paveconel.IsolatedCurvePlaceholderTest").as_ptr(),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()));
        } }
    }

    #[test]
    fn curve_placeholder_renders_muted_cue_without_changing_native_edit_state() { unsafe {
        let mut fixture = Fixture::new();
        let native_empty = fixture.render();
        let dialog_code = SendMessageW(fixture.edit, WM_GETDLGCODE, 0, 0);
        install_curve_placeholder(fixture.edit);
        install_curve_placeholder(fixture.edit); // Installation is idempotent.
        let cue = fixture.render();
        let muted_pixel = ((theme::MUTED & 0xff) << 16) | (theme::MUTED & 0xff00) | ((theme::MUTED >> 16) & 0xff);
        assert!(cue.iter().filter(|&&pixel| pixel == muted_pixel).count() > 20,
            "empty unfocused EDIT must render palette MUTED cue ink");
        assert_ne!(cue, native_empty);
        assert_eq!(fixture.text(), "", "cue must not enter the native text value");
        assert_eq!(GetWindowTextLengthW(fixture.edit), 0);
        assert_eq!(SendMessageW(fixture.edit, WM_GETDLGCODE, 0, 0), dialog_code);

        // Pixel oracle checks the actual wording, font, position and existing background.
        let expected = Bitmap::new();
        RemoveWindowSubclass(fixture.edit, Some(curve_placeholder_procedure), CURVE_PLACEHOLDER_SUBCLASS);
        SendMessageW(fixture.edit, WM_PRINTCLIENT, expected.dc as usize, PRF_CLIENT as isize);
        install_curve_placeholder(fixture.edit);
        let mut rect: RECT = std::mem::zeroed();
        SendMessageW(fixture.edit, EM_GETRECT, 0, &mut rect as *mut RECT as isize);
        SelectObject(expected.dc, fixture.font);
        SetBkMode(expected.dc, TRANSPARENT as i32);
        SetTextColor(expected.dc, theme::MUTED);
        let caption = wide("Enter fan curve");
        DrawTextW(expected.dc, caption.as_ptr(), (caption.len() - 1) as i32, &mut rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
        assert_eq!(cue, expected.pixels(), "only the requested cue may be drawn over the native background");

        SetFocus(fixture.edit);
        assert_eq!(GetFocus(), fixture.edit);
        assert_eq!(fixture.render(), fixture.native_pixels(), "focus hides the cue");
        assert_eq!(fixture.text(), "");
        SendMessageW(fixture.edit, WM_CHAR, '4' as usize, 0);
        assert_eq!(fixture.text(), "4", "native typing remains functional");
        SendMessageW(fixture.edit, EM_SETSEL, 0, -1);
        SendMessageW(fixture.edit, EM_REPLACESEL, 1, wide("min(100, 2*t)").as_ptr() as isize);
        assert_eq!(fixture.text(), "min(100, 2*t)");
        SetFocus(fixture.host);
        assert_ne!(GetFocus(), fixture.edit);
        assert_eq!(fixture.render(), fixture.native_pixels(), "real input suppresses cue even when unfocused");
        SetWindowTextW(fixture.edit, wide("").as_ptr());
        assert_eq!(fixture.text(), "");
        assert_eq!(fixture.render(), cue, "clearing restores the cue after focus leaves");
        SetFocus(fixture.edit);
        SetWindowTextW(fixture.edit, wide("t * 3").as_ptr());
        SendMessageW(fixture.edit, EM_SETSEL, 0, -1);
        SendMessageW(fixture.edit, WM_CLEAR, 0, 0);
        assert_eq!(fixture.text(), "");
        assert_eq!(fixture.render(), fixture.native_pixels(), "clearing while focused must not expose cue");
        SetFocus(fixture.host);
        assert_eq!(fixture.render(), cue);

        SetWindowSubclass(fixture.edit, Some(observe_destroy), 99,
            &*fixture.cleaned as *const Cell<bool> as usize);
        assert_ne!(DestroyWindow(fixture.host), 0);
        fixture.host = null_mut();
        assert!(fixture.cleaned.get(), "production subclass must be removed during WM_NCDESTROY");
        assert_eq!(IsWindow(fixture.edit), 0);
    } }
}

unsafe fn paint_checkbox(hwnd: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let checked = SendMessageW(hwnd, BM_GETCHECK, 0, 0) != 0;
    let enabled = IsWindowEnabled(hwnd) != 0 || super::panel::retains_control_paint(hwnd);
    let down = SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32 & BST_PUSHED != 0;
    let text = if enabled { theme::TEXT } else { theme::DISABLED };
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, if enabled {theme::BG} else {theme::DISABLED_FACE});
    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    let switch=GetDlgCtrlID(hwnd)==super::panel::ID_CONTROL;
    let size = scale(if switch {38} else {14}, dpi);
    let mut box_rect = RECT { left: 0, top: (rect.bottom-size)/2, right: size, bottom: (rect.bottom+size)/2 };
    if switch {
        box_rect.top=(rect.bottom-scale(18,dpi))/2;box_rect.bottom=box_rect.top+scale(18,dpi);
        SelectObject(dc,GetStockObject(DC_PEN));
        SetDCPenColor(dc,if enabled && checked {theme::ACCENT}else{theme::DISABLED});
        SetDCBrushColor(dc,if down {theme::EDGE}else{theme::FACE});
        RoundRect(dc,box_rect.left,box_rect.top,box_rect.right,box_rect.bottom,scale(18,dpi),scale(18,dpi));
        let radius=scale(6,dpi);
        let cx=if checked {box_rect.right-scale(9,dpi)}else{box_rect.left+scale(9,dpi)};
        let cy=rect.bottom/2;
        SetDCBrushColor(dc,if enabled && checked {theme::ACCENT}else{theme::DISABLED});
        Ellipse(dc,cx-radius,cy-radius,cx+radius+1,cy+radius+1);
    } else {
        SetDCBrushColor(dc, if down { theme::EDGE } else { theme::FACE });
        FillRect(dc, &box_rect, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, if enabled && (checked || hot(hwnd)) { theme::ACCENT } else { theme::MUTED });
        FrameRect(dc, &box_rect, GetStockObject(DC_BRUSH));
    }
    if checked && !switch {
        InflateRect(&mut box_rect, -scale(4, dpi), -scale(4, dpi));
        SetDCBrushColor(dc, if enabled { theme::ACCENT } else { theme::MUTED });
        FillRect(dc, &box_rect, GetStockObject(DC_BRUSH));
    }
    let mut label = [0u16; 256];
    let length = GetWindowTextW(hwnd, label.as_mut_ptr(), label.len() as i32);
    rect.left = size + scale(8, dpi);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, text);
    SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as _);
    DrawTextW(dc, label.as_ptr(), length, &mut rect, DT_LEFT | DT_VCENTER | DT_SINGLELINE | text_flags(hwnd));
    if GetFocus() == hwnd && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0 {
        rect.left = 0;
        InflateRect(&mut rect, -1, -1);
        focus_outline(dc, &rect);
    }
    RestoreDC(dc, saved);
}
unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    let checkbox = GetWindowLongW(hwnd, GWL_STYLE) as u32 & 0xf == BS_AUTOCHECKBOX as u32;
    let dial = GetDlgCtrlID(hwnd) == super::panel::ID_RAMP_DIAL;
    match message {
        WM_PAINT if checkbox => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() { paint_checkbox(hwnd, dc); }
            EndPaint(hwnd, &paint);
            return 0;
        }
        WM_PRINTCLIENT if checkbox => { paint_checkbox(hwnd, w as HDC); return 0; }
        WM_ERASEBKGND if checkbox => return 1,
        WM_GETDLGCODE if dial => return DefSubclassProc(hwnd, message, w, l) | 1,
        WM_KEYDOWN if dial => if dial_key(hwnd, w) { return 0; },
        WM_LBUTTONDOWN if dial => {
            SetFocus(hwnd);
            SetCapture(hwnd);
            dial_pointer_rate(hwnd, l);
            return 0;
        }
        WM_MOUSEMOVE if dial && GetCapture() == hwnd && w & 1 != 0 => {
            dial_pointer_rate(hwnd, l);
            return 0;
        }
        WM_LBUTTONUP if dial => {
            dial_pointer_rate(hwnd, l);
            if GetCapture() == hwnd { ReleaseCapture(); }
            commit_dial(hwnd);
            return 0;
        }
        WM_MOUSEWHEEL if dial => {
            let delta = ((w >> 16) as u16) as i16;
            let notches = take_wheel_notches(hwnd, delta);
            if notches != 0 {
                set_dial_value(hwnd, adjusted_wheel_rate(dial_value(hwnd), notches));
                commit_dial(hwnd);
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            if !hot(hwnd) {
                SetPropW(hwnd, wide(HOT).as_ptr(), 1usize as _);
                let mut tracking = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tracking);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        WM_MOUSELEAVE => { RemovePropW(hwnd, wide(HOT).as_ptr()); InvalidateRect(hwnd, std::ptr::null(), 0); }
        WM_NCDESTROY => {
            RemovePropW(hwnd, wide(HOT).as_ptr());
            RemovePropW(hwnd, wide(WHEEL_REMAINDER).as_ptr());
            RemoveWindowSubclass(hwnd, Some(procedure), id);
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    if matches!(message, WM_UPDATEUISTATE | WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE | BM_SETCHECK | BM_SETSTATE) {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    result
}
