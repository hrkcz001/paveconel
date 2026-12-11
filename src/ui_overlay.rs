//! Read-only native telemetry overlay, hosted as a child module of `ui`.
//! Native topmost windows cover ordinary/borderless windows, not guaranteed exclusive
//! DirectX/Vulkan fullscreen. No game injection or additional telemetry connection.

use super::{app, wide, Snapshot};
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PROP: &str = "paveconel.overlay.window";
const TIMER_REFRESH: usize = 1;

pub(super) unsafe fn is_visible(main: HWND) -> bool {
    let hwnd = GetPropW(main, wide(PROP).as_ptr()) as HWND;
    !hwnd.is_null() && IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0
}

#[cfg(test)]
std::thread_local! {
    static FAIL_SETUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAILED_HANDLES: std::cell::Cell<[usize; 7]> = const { std::cell::Cell::new([0; 7]) };
}

#[cfg(test)]
pub(super) fn fail_next_setup_for_test() {
    FAIL_SETUP.with(|fail| fail.set(true));
}

#[cfg(test)]
pub(super) unsafe fn assert_failed_setup_cleaned_up() {
    let [hwnd, translucent_background, background_brush, accent, a, b, c] =
        FAILED_HANDLES.with(|handles| handles.replace([0; 7]));
    assert_ne!(hwnd, 0, "failure seam was not reached");
    assert_eq!(IsWindow(hwnd as HWND), 0);
    assert_ne!(translucent_background, 0, "failure seam did not capture the backing HWND");
    assert_eq!(IsWindow(translucent_background as HWND), 0,
        "translucent background window leaked after failed setup");
    assert_eq!(KillTimer(hwnd as HWND, TIMER_REFRESH), 0);
    for object in [background_brush, accent, a, b, c] {
        let mut data: LOGFONTW = std::mem::zeroed();
        assert_eq!(GetObjectW(object as HGDIOBJ, std::mem::size_of::<LOGFONTW>() as i32,
            &mut data as *mut LOGFONTW as *mut _), 0, "GDI object leaked");
    }
}

const CLASS_NAME: &str = "paveconel_telemetry_overlay";
const BACKGROUND_CLASS: &str = "paveconel_telemetry_overlay_background";
const BACKGROUND_OPACITY: u8 = 176;
use super::theme::{BG, TEXT, ACCENT, MUTED};

struct Assets {
    background: HBRUSH,
    accent: HBRUSH,
    fonts: [HFONT; 3],
}

impl Assets {
    unsafe fn new(dpi: u32) -> Option<Self> {
        let make_font = |size, weight| {
            // Start with the shared factory so its process-private embedded face is
            // registered, then retain that exact LOGFONT while increasing weight.
            let base = super::theme::font(size, dpi);
            let mut logical: LOGFONTW = std::mem::zeroed();
            let copied = GetObjectW(base, std::mem::size_of::<LOGFONTW>() as i32,
                &mut logical as *mut LOGFONTW as *mut _);
            if !base.is_null() {
                DeleteObject(base);
            }
            if copied == 0 {
                return std::ptr::null_mut();
            }
            logical.lfWeight = weight;
            CreateFontIndirectW(&logical)
        };
        let assets = Self {
            background: CreateSolidBrush(BG),
            accent: CreateSolidBrush(ACCENT),
            fonts: [make_font(14, 700), make_font(14, 700), make_font(11, 600)],
        };
        if assets.background.is_null() || assets.accent.is_null()
            || assets.fonts.iter().any(|font| font.is_null())
        {
            None
        } else {
            Some(assets)
        }
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        unsafe {
            if !self.background.is_null() {
                DeleteObject(self.background);
            }
            if !self.accent.is_null() {
                DeleteObject(self.accent);
            }
            for font in self.fonts {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }
}

struct OverlayState {
    main: HWND,
    background: HWND,
    dpi: u32,
    assets: Assets,
    view: View,
}

struct Creation {
    main: HWND,
    background: HWND,
    dpi: u32,
}

unsafe fn state_ptr(hwnd: HWND) -> *mut OverlayState {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState
}

unsafe extern "system" fn background_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(BG);
            if !brush.is_null() {
                FillRect(dc, &rect, brush);
                DeleteObject(brush);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn try_current_view(main: HWND) -> Option<View> {
    let state = app(main)?;
    let running = state.running.load(Ordering::SeqCst);
    let ready = state.telemetry_ready.load(Ordering::SeqCst);
    // Never create an IPC client or wait for the poller here. A contended/poisoned cache
    // is unavailable, not a reason to block or unwind through a native window procedure.
    // Returning None lets the overlay retain its already-painted view for this tick instead
    // of replacing good telemetry with a transient row of dashes.
    let snapshot = if state.has_snapshot() {
        Some(state.snapshot.try_lock().ok()?.clone())
    } else {
        None
    };
    Some(format_snapshot(running, ready, snapshot.as_ref()))
}

unsafe fn current_view(main: HWND) -> View {
    try_current_view(main).unwrap_or_else(|| {
        let running = app(main).is_some_and(|state| state.running.load(Ordering::SeqCst));
        format_snapshot(running, false, None)
    })
}

#[cfg(test)]
pub(super) unsafe fn current_view_for_test(main: HWND) -> String {
    current_view(main).accessible
}

unsafe fn refresh(hwnd: HWND) {
    let p = state_ptr(hwnd);
    if p.is_null() {
        return;
    }
    let main = (*p).main;
    if IsWindow(main) == 0 || app(main).is_none() {
        DestroyWindow(hwnd);
        return;
    }
    let Some(view) = try_current_view(main) else {
        // The poller owns the cache lock briefly while publishing a sample. Keep the
        // previous painted view until that publication completes.
        return;
    };
    let title = {
        let state = &mut *p;
        if state.view == view {
            return;
        }
        let title = wide(&view.accessible);
        state.view = view;
        title
    };
    // Do not hold a mutable Rust reference over synchronous/reentrant window messages.
    SetWindowTextW(hwnd, title.as_ptr());
    InvalidateRect(hwnd, std::ptr::null(), 0);
}

unsafe fn set_dpi(hwnd: HWND, dpi: u32) {
    let p = state_ptr(hwnd);
    if p.is_null() {
        return;
    }
    let dpi = dpi.clamp(96, 768);
    if (*p).dpi == dpi {
        return;
    }
    if let Some(assets) = Assets::new(dpi) {
        let previous = {
            let state = &mut *p;
            state.dpi = dpi;
            std::mem::replace(&mut state.assets, assets)
        };
        drop(previous);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

unsafe fn position(hwnd: HWND, show: bool) {
    let p = state_ptr(hwnd);
    if p.is_null() {
        return;
    }
    let main = (*p).main;
    let background = (*p).background;
    // Follow the current foreground application's monitor even when the control panel
    // is hidden. Never activate the overlay to discover its monitor.
    let foreground = GetForegroundWindow();
    let anchor = if foreground.is_null() || foreground == hwnd {
        main
    } else {
        foreground
    };
    let monitor = MonitorFromWindow(anchor, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return;
    }
    // A DPI-unaware foreground game reports 96, not its monitor's DPI. Read our own
    // per-monitor-aware HWND; WM_DPICHANGED updates it when moving to another monitor.
    let dpi = GetDpiForWindow(hwnd).clamp(96, 768);
    set_dpi(hwnd, dpi);
    let r = info.rcWork;
    if let Some([x, y, width, height]) = placement([r.left, r.top, r.right, r.bottom], dpi) {
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | if show { SWP_SHOWWINDOW } else { 0 };
        // Keep the translucent backing immediately beneath the opaque text layer.
        SetWindowPos(background, HWND_TOPMOST, x, y, width, height, flags);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, width, height, flags);
    }
}

unsafe fn text(
    dc: HDC,
    font: HFONT,
    color: u32,
    rect: [i32; 4],
    dpi: u32,
    value: &str,
    right: bool,
) {
    let [x, y, width, height] = rect;
    let mut rect = RECT {
        left: scale(x, dpi),
        top: scale(y, dpi),
        right: scale(x + width, dpi),
        bottom: scale(y + height, dpi),
    };
    let previous = SelectObject(dc, font);
    SetTextColor(dc, color);
    let value = wide(value);
    DrawTextW(
        dc,
        value.as_ptr(),
        (value.len() - 1) as i32,
        &mut rect,
        DT_SINGLELINE
            | DT_VCENTER
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if right { DT_RIGHT } else { DT_LEFT },
    );
    SelectObject(dc, previous);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let p = state_ptr(hwnd);
    if !dc.is_null() && !p.is_null() {
        let state = &*p;
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        paint_contents(dc, state.dpi, &state.assets, &state.view, rect);
    }
    EndPaint(hwnd, &ps);
}

// Keep the window and memory-DC paths identical for native rendering regressions.
unsafe fn paint_contents(dc: HDC, dpi: u32, assets: &Assets, view: &View, rect: RECT) {
    // The foreground layer's exact key color is transparent; the backing HWND
    // supplies the visible translucent fill underneath it.
    FillRect(dc, &rect, assets.background);
    let stripe = RECT {
        right: scale(2, dpi),
        ..rect
    };
    FillRect(dc, &stripe, assets.accent);
    SetBkMode(dc, TRANSPARENT as i32);
    let [title, value, small] = assets.fonts;
    text(dc, title, TEXT, [16, 10, 118, 22], dpi, "paveconel", false);
    text(
        dc,
        small,
        MUTED,
        [136, 10, 260, 22],
        dpi,
        view.status,
        true,
    );
    for (label, x, width) in [
        ("UNIT", 16, 40),
        ("TEMP", 58, 78),
        ("FAN RPM", 148, 100),
        ("SET / EC", 260, 136),
    ] {
        text(dc, small, MUTED, [x, 38, width, 18], dpi, label, false);
    }
    for (index, row) in view.rows.iter().enumerate() {
        let y = 62 + index as i32 * 30;
        text(
            dc,
            value,
            TEXT,
            [16, y, 40, 26],
            dpi,
            if index == 0 { "CPU" } else { "GPU" },
            false,
        );
        // Shared presentation thresholds, not controller/safety thresholds.
        let color = super::panel::temperature_color(row.temperature, index == 1);
        text(dc, value, color, [58, y, 78, 26], dpi, &row.temp, false);
        text(dc, value, TEXT, [148, y, 100, 26], dpi, &row.rpm, false);
        text(dc, value, TEXT, [260, y, 136, 26], dpi, &row.duty, false);
    }
    super::theme::barcode(dc, 16, 128, dpi);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let create = &*(lparam as *const CREATESTRUCTW);
            let create = &*(create.lpCreateParams as *const Creation);
            let Some(assets) = Assets::new(create.dpi) else {
                return -1;
            };
            let state = Box::new(OverlayState {
                main: create.main,
                background: create.background,
                dpi: create.dpi,
                assets,
                view: current_view(create.main),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_TIMER if wparam == TIMER_REFRESH => {
            refresh(hwnd);
            if IsWindow(hwnd) != 0 {
                position(hwnd, false);
            }
            0
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            position(hwnd, false);
            0
        }
        WM_DPICHANGED => {
            set_dpi(hwnd, (wparam & 0xFFFF) as u32);
            // Windows supplies a rectangle on the new monitor. A later tick reanchors
            // to its upper-right work area without recursively recalculating DPI here.
            let r = &*(lparam as *const RECT);
            let p = state_ptr(hwnd);
            if !p.is_null() {
                SetWindowPos((*p).background, HWND_TOPMOST, r.left, r.top,
                    r.right-r.left, r.bottom-r.top, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, TIMER_REFRESH);
            let p = state_ptr(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if !p.is_null() {
                let state = Box::from_raw(p);
                let background = state.background;
                if GetPropW(state.main, wide(PROP).as_ptr()) as HWND == hwnd {
                    RemovePropW(state.main, wide(PROP).as_ptr());
                }
                drop(state); // All owned brushes/fonts, including after failed creation.
                if IsWindow(background) != 0 {
                    DestroyWindow(background);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Enable/disable the independent, click-through telemetry overlay.
///
/// # Safety
/// Call only on the main window's UI thread after its `GWLP_USERDATA` AppState is set.
/// `main` must be the control-panel HWND. Call [`destroy`] before freeing its userdata.
/// Hiding/minimizing the control panel must NOT disable the overlay.
///
/// This is not an injected game OSD: native topmost covers desktop/borderless fullscreen,
/// but cannot guarantee visibility over exclusive DirectX/Vulkan fullscreen or secure UI.
/// Creation errors are returned and leave no active timer or partially constructed window.
pub unsafe fn set_visible(main: HWND, visible: bool) -> std::io::Result<()> {
    if !visible {
        destroy(main);
        return Ok(());
    }
    if IsWindow(main) == 0 || app(main).is_none() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
            "overlay host window is unavailable"));
    }
    let existing = GetPropW(main, wide(PROP).as_ptr()) as HWND;
    if !existing.is_null() && IsWindow(existing) != 0 {
        refresh(existing);
        position(existing, true);
        return Ok(());
    }
    let class = wide(CLASS_NAME);
    let instance = GetModuleHandleW(std::ptr::null());
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        ..std::mem::zeroed()
    };
    if RegisterClassW(&wc) == 0
        && windows_sys::Win32::Foundation::GetLastError()
            != windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(std::io::Error::last_os_error());
    }
    let background_class = wide(BACKGROUND_CLASS);
    let background_wc = WNDCLASSW {
        lpfnWndProc: Some(background_wndproc),
        hInstance: instance,
        lpszClassName: background_class.as_ptr(),
        ..std::mem::zeroed()
    };
    if RegisterClassW(&background_wc) == 0
        && windows_sys::Win32::Foundation::GetLastError()
            != windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(std::io::Error::last_os_error());
    }
    let click_through = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        | WS_EX_TRANSPARENT | WS_EX_LAYERED;
    let background = CreateWindowExW(
        click_through,
        background_class.as_ptr(),
        wide("").as_ptr(),
        WS_POPUP,
        0, 0, scale(WIDTH, GetDpiForWindow(main)), scale(HEIGHT, GetDpiForWindow(main)),
        std::ptr::null_mut(), std::ptr::null_mut(), instance, std::ptr::null(),
    );
    if background.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    if SetLayeredWindowAttributes(background, 0, BACKGROUND_OPACITY, LWA_ALPHA) == 0 {
        let error = std::io::Error::last_os_error();
        DestroyWindow(background);
        return Err(error);
    }
    let create = Creation {
        main,
        background,
        dpi: GetDpiForWindow(main).clamp(96, 768),
    };
    let title = wide(&current_view(main).accessible);
    // A NULL owner is intentional: an owned popup follows its owner when minimized.
    // The main window property is an association, not Win32 ownership.
    let hwnd = CreateWindowExW(
        click_through,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP,
        0,
        0,
        scale(WIDTH, create.dpi),
        scale(HEIGHT, create.dpi),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        instance,
        &create as *const Creation as *const _,
    );
    if hwnd.is_null() {
        let error = std::io::Error::last_os_error();
        DestroyWindow(background);
        return Err(error);
    }
    // Creation and the title must refer to the same cached view even if the poller
    // publishes a new snapshot between CreateWindowExW and WM_CREATE.
    let title = wide(&(*state_ptr(hwnd)).view.accessible);
    SetWindowTextW(hwnd, title.as_ptr());
    // The opaque foreground layer color-keys only its background. A separate backing HWND
    // carries the partial alpha, so labels and the accent stripe stay fully opaque.
    if SetPropW(main, wide(PROP).as_ptr(), hwnd) == 0
        || SetLayeredWindowAttributes(hwnd, BG, 255, LWA_COLORKEY) == 0
        || SetTimer(hwnd, TIMER_REFRESH, 1000, None) == 0
        || {
            #[cfg(test)]
            {
                FAIL_SETUP.with(|fail| {
                    if !fail.replace(false) { return false; }
                    let assets = &(*state_ptr(hwnd)).assets;
                    FAILED_HANDLES.with(|handles| handles.set([hwnd as usize,
                        (*state_ptr(hwnd)).background as usize, assets.background as usize,
                        assets.accent as usize, assets.fonts[0] as usize,
                        assets.fonts[1] as usize, assets.fonts[2] as usize]));
                    windows_sys::Win32::Foundation::SetLastError(
                        windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED);
                    true
                })
            }
            #[cfg(not(test))]
            { false }
        }
    {
        // Destruction sends messages and can overwrite the actual setup error.
        let error = std::io::Error::last_os_error();
        DestroyWindow(hwnd);
        return Err(error);
    }
    position(hwnd, true);
    InvalidateRect(hwnd, std::ptr::null(), 0);
    Ok(())
}

/// Destroy the overlay and release its timer, brushes, fonts and main-window property.
/// Idempotent; no service, IPC, fan-control or hardware operations are performed.
///
/// # Safety
/// Call on the main window's UI thread, before its AppState userdata is freed.
pub unsafe fn destroy(main: HWND) {
    let hwnd = RemovePropW(main, wide(PROP).as_ptr()) as HWND;
    if !hwnd.is_null() && IsWindow(hwnd) != 0 {
        DestroyWindow(hwnd);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    temperature: u8,
    temp: String,
    rpm: String,
    duty: String,
}

#[derive(Debug, PartialEq, Eq)]
struct View {
    status: &'static str,
    rows: [Row; 2],
    accessible: String,
}

fn percent(value: u8) -> String {
    if value <= 100 {
        format!("{value}%")
    } else {
        "--".into()
    }
}

fn duty(set: u8, readback: u8, automatic: bool) -> String {
    let requested = if automatic || set == 255 {
        "--".into()
    } else {
        percent(set)
    };
    format!("{requested} / {}", percent(readback))
}

fn format_snapshot(running: bool, ready: bool, snapshot: Option<&Snapshot>) -> View {
    if let Some(t) = snapshot {
        let rows = [
            Row {
                temperature: t.cpu_temp,
                temp: format!("{} °C", t.cpu_temp),
                rpm: t.cpu_rpm.to_string(),
                duty: duty(t.cpu_set, t.cpu_duty, t.mode == 0),
            },
            Row {
                temperature: t.gpu_temp,
                temp: if t.gpu_temp == 0 {
                    "Asleep".into()
                } else {
                    format!("{} °C", t.gpu_temp)
                },
                rpm: t.gpu_rpm.to_string(),
                duty: duty(t.gpu_set, t.gpu_duty, t.mode == 0),
            },
        ];
        let status = if running && ready {
            "LIVE / READ ONLY"
        } else if running {
            "IPC OFFLINE · LAST SAMPLE"
        } else {
            "SERVICE OFFLINE · LAST SAMPLE"
        };
        let accessible = format!("paveconel telemetry overlay. {status}. CPU: {}, {} RPM, duty set / EC readback {}. GPU: {}, {} RPM, duty set / EC readback {}.",
            rows[0].temp, rows[0].rpm, rows[0].duty, rows[1].temp, rows[1].rpm, rows[1].duty);
        return View {
            status,
            rows,
            accessible,
        };
    }
    let status = if !running {
        "SERVICE OFFLINE"
    } else if !ready {
        "IPC DISCONNECTED"
    } else {
        "TELEMETRY UNAVAILABLE"
    };
    View { status, rows: std::array::from_fn(|_| Row {
        temperature: 0, temp: "--".into(), rpm: "--".into(), duty: "--".into(),
    }), accessible: format!("paveconel telemetry overlay — {status}. CPU and GPU temperatures, fan speeds and duties unavailable.") }
}

const WIDTH: i32 = 414;
const HEIGHT: i32 = 154;

fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi.clamp(96, 768) as i64 + 48) / 96) as i32
}

fn placement(work: [i32; 4], dpi: u32) -> Option<[i32; 4]> {
    let [left, top, right, bottom] = work;
    let available_w = right.checked_sub(left)?;
    let available_h = bottom.checked_sub(top)?;
    if available_w <= 0 || available_h <= 0 {
        return None;
    }
    let margin = scale(16, dpi).min(available_w / 4).min(available_h / 4);
    let width = scale(WIDTH, dpi).min(available_w - 2 * margin);
    let height = scale(HEIGHT, dpi).min(available_h - 2 * margin);
    Some([right - margin - width, top + margin, width, height])
}

#[cfg(test)]
mod tests {
    use super::super::{AppPtr, AppState};
    use super::*;
    use std::sync::Arc;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;

    struct TestMain {
        hwnd: HWND,
        state: Box<Arc<AppState>>,
    }

    impl TestMain {
        unsafe fn new() -> Self {
            let state = Box::new(Arc::new(AppState::new()));
            let hwnd = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("overlay test host").as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                640,
                480,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize);
            Self { hwnd, state }
        }
    }

    impl Drop for TestMain {
        fn drop(&mut self) {
            unsafe {
                destroy(self.hwnd);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    unsafe fn window_text(hwnd: HWND) -> String {
        let mut buffer = [0u16; 1024];
        let n = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..n.max(0) as usize])
    }

    unsafe fn gdi_object_exists(object: HGDIOBJ) -> bool {
        let mut data: LOGFONTW = std::mem::zeroed();
        // GetObjectType can retain a deleted handle's old type on Windows. GetObjectW
        // validates the underlying object instead; LOGFONTW also holds a LOGBRUSH.
        GetObjectW(
            object,
            std::mem::size_of::<LOGFONTW>() as i32,
            &mut data as *mut LOGFONTW as *mut _,
        ) != 0
    }

    #[test]
    fn native_overlay_fonts_are_heavier_without_substituting_the_embedded_face() {
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            for dpi in [96, 120, 144, 192] {
                let assets = Assets::new(dpi).expect("overlay assets");
                for font in assets.fonts {
                    let mut logical: LOGFONTW = std::mem::zeroed();
                    assert_ne!(GetObjectW(font, std::mem::size_of::<LOGFONTW>() as i32,
                        &mut logical as *mut LOGFONTW as *mut _), 0);
                    assert!(logical.lfWeight >= 600,
                        "overlay font at {dpi} DPI still requests weight {}", logical.lfWeight);
                    let previous = SelectObject(dc, font);
                    let mut face = [0u16; 64];
                    let count = GetTextFaceW(dc, face.len() as i32, face.as_mut_ptr());
                    let mut metrics: TEXTMETRICW = std::mem::zeroed();
                    let measured = GetTextMetricsW(dc, &mut metrics);
                    SelectObject(dc, previous);
                    assert!(count > 0);
                    assert_eq!(String::from_utf16_lossy(&face[..count as usize - 1]),
                        "Share Tech Mono");
                    assert_ne!(measured, 0);
                    assert!(metrics.tmWeight >= 600,
                        "GDI realized an unweighted font at {dpi} DPI: {}", metrics.tmWeight);
                }
            }
            DeleteDC(dc);
        }
    }

    struct MemoryCanvas {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        rect: RECT,
    }

    impl MemoryCanvas {
        unsafe fn new(dpi: u32) -> Self {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            let rect = RECT { left: 0, top: 0, right: scale(WIDTH, dpi), bottom: scale(HEIGHT, dpi) };
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = rect.right;
            info.bmiHeader.biHeight = -rect.bottom;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            assert!(!bitmap.is_null());
            let previous = SelectObject(dc, bitmap);
            Self { dc, bitmap, previous, rect }
        }

        unsafe fn paint(&self, dpi: u32, assets: &Assets, view: &View) {
            paint_contents(self.dc, dpi, assets, view, self.rect);
        }
    }

    impl Drop for MemoryCanvas {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.dc, self.previous);
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    #[test]
    fn memory_gdi_weighted_fonts_render_more_ink_than_the_shared_regular_font() {
        unsafe {
            for dpi in [96, 120, 144, 192] {
                let canvas = MemoryCanvas::new(dpi);
                let assets = Assets::new(dpi).unwrap();
                let ink = |font| {
                    FillRect(canvas.dc, &canvas.rect, assets.background);
                    SetBkMode(canvas.dc, TRANSPARENT as i32);
                    text(canvas.dc, font, TEXT, [16, 0, 380, 40], dpi,
                        "paveconel 86 3550 100 / 74", false);
                    let mut pixels = 0;
                    for y in 0..scale(40, dpi) {
                        for x in scale(16, dpi)..scale(396, dpi) {
                            if GetPixel(canvas.dc, x, y) != BG {
                                pixels += 1;
                            }
                        }
                    }
                    pixels
                };
                for (font, size) in assets.fonts.into_iter().zip([14, 14, 11]) {
                    let regular = super::super::theme::font(size, dpi);
                    assert!(!regular.is_null());
                    let regular_ink = ink(regular);
                    let weighted_ink = ink(font);
                    DeleteObject(regular);
                    assert!(regular_ink > 0);
                    assert!(weighted_ink > regular_ink,
                        "weight is not visible at {dpi} DPI, size {size}: {weighted_ink} <= {regular_ink}");
                }
            }
        }
    }

    #[test]
    fn compact_barcode_is_static_and_leaves_most_of_the_footer_empty() {
        unsafe {
            for dpi in [96, 120, 144, 192] {
                let canvas = MemoryCanvas::new(dpi);
                let assets = Assets::new(dpi).unwrap();
                let mut reference = Vec::new();
                for duty in [0, 25, 73, 100, 255] {
                    let view = format_snapshot(true, true, Some(&Snapshot {
                        cpu_duty: duty, gpu_duty: duty, ..Snapshot::default()
                    }));
                    canvas.paint(dpi, &assets, &view);
                    let pixels: Vec<_> = (scale(126, dpi)..scale(144, dpi)).flat_map(|y|
                        (scale(16, dpi)..scale(396, dpi)).map(move |x| GetPixel(canvas.dc, x, y))).collect();
                    if reference.is_empty() { reference = pixels; }
                    else { assert_eq!(pixels, reference, "decoration must not encode duty"); }
                    let ink = (scale(16, dpi)..scale(112, dpi)).filter(|&x|
                        GetPixel(canvas.dc, x, scale(132, dpi)) != BG).count();
                    assert!(ink > 5, "barcode disappeared");
                    for y in scale(126, dpi)..scale(144, dpi) {
                        for x in scale(112, dpi)..scale(396, dpi) {
                            assert_eq!(GetPixel(canvas.dc, x, y), BG, "oversized HP bar remains");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn native_overlay_is_independent_click_through_and_tracks_hidden_parent_state() {
        unsafe {
            let main = TestMain::new();
            let foreground = GetForegroundWindow();
            let capture = GetCapture();
            set_visible(main.hwnd, true).unwrap();
            let hwnd = GetPropW(main.hwnd, wide(PROP).as_ptr()) as HWND;
            assert!(!hwnd.is_null(), "overlay was not created");
            assert_eq!(
                GetForegroundWindow(),
                foreground,
                "overlay stole foreground"
            );
            assert_eq!(GetCapture(), capture, "overlay captured mouse");
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_POPUP, WS_POPUP);
            let flags = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT
                | WS_EX_LAYERED;
            assert_eq!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & flags, flags);
            let mut color_key = 0;
            let mut alpha = 0;
            let mut layered_flags = 0;
            assert_ne!(GetLayeredWindowAttributes(hwnd, &mut color_key, &mut alpha, &mut layered_flags), 0);
            assert_eq!(layered_flags, LWA_COLORKEY);
            assert_eq!(color_key, BG);
            assert_eq!(alpha, 0, "global alpha must not dim the text layer");
            let translucent_background = (*state_ptr(hwnd)).background;
            assert!(!translucent_background.is_null());
            assert_ne!(IsWindowVisible(translucent_background), 0);
            let mut background_color_key = 0;
            let mut background_alpha = 0;
            let mut background_flags = 0;
            assert_ne!(GetLayeredWindowAttributes(translucent_background, &mut background_color_key,
                &mut background_alpha, &mut background_flags), 0);
            assert_eq!(background_flags, LWA_ALPHA);
            assert_eq!(background_alpha, BACKGROUND_OPACITY);
            assert!(
                GetWindow(hwnd, GW_OWNER).is_null(),
                "must not hide/minimize with its owner"
            );
            assert!(window_text(hwnd).contains("SERVICE OFFLINE"));
            assert!(!window_text(hwnd).contains("0 °C"));
            assert_eq!(
                SendMessageW(hwnd, WM_NCHITTEST, 0, 0),
                HTTRANSPARENT as isize
            );
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0),
                MA_NOACTIVATE as isize
            );
            let mut rect: RECT = std::mem::zeroed();
            let mut background_rect: RECT = std::mem::zeroed();
            GetWindowRect(hwnd, &mut rect);
            GetWindowRect(translucent_background, &mut background_rect);
            assert_eq!((rect.left, rect.top, rect.right, rect.bottom),
                (background_rect.left, background_rect.top, background_rect.right, background_rect.bottom));
            let point = windows_sys::Win32::Foundation::POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            };
            assert_ne!(
                WindowFromPoint(point),
                hwnd,
                "layered window intercepted hit testing"
            );
            assert_ne!(WindowFromPoint(point), translucent_background,
                "translucent backing intercepted hit testing");
            set_visible(main.hwnd, true).unwrap();
            assert_eq!(GetPropW(main.hwnd, wide(PROP).as_ptr()) as HWND, hwnd);
            ShowWindow(main.hwnd, SW_HIDE);
            assert_ne!(IsWindowVisible(hwnd), 0);
            main.state.running.store(true, Ordering::SeqCst);
            super::super::update_telemetry(&main.state, Some(Snapshot {
                cpu_temp: 88,
                gpu_temp: 77,
                cpu_rpm: 3333,
                gpu_rpm: 3111,
                cpu_set: 95,
                gpu_set: 85,
                cpu_duty: 73,
                gpu_duty: 70,
                mode: 1,
                ..Snapshot::default()
            }));
            {
                let before = window_text(hwnd);
                let _cache_busy = main.state.snapshot.lock().unwrap();
                SendMessageW(hwnd, WM_TIMER, TIMER_REFRESH, 0);
                assert_eq!(window_text(hwnd), before, "cache publication must not blank the view");
            }
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
            // No parent refresh/poller: dispatch the overlay's actual independent timer.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let mut timer: MSG = std::mem::zeroed();
            assert_ne!(
                PeekMessageW(&mut timer, hwnd, WM_TIMER, WM_TIMER, PM_REMOVE),
                0
            );
            assert_eq!(timer.wParam, TIMER_REFRESH);
            DispatchMessageW(&timer);
            assert_ne!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST, 0);
            assert!(window_text(hwnd).contains("CPU: 88 °C, 3333 RPM"));
            assert!(window_text(hwnd).contains("95% / 73%"));
            super::super::update_telemetry(&main.state, None);
            SendMessageW(hwnd, WM_TIMER, TIMER_REFRESH, 0);
            assert!(window_text(hwnd).contains("IPC OFFLINE · LAST SAMPLE"));
            assert!(window_text(hwnd).contains("3333"), "offline overlay lost its last sample");
            let initial_fonts = (*state_ptr(hwnd)).assets.fonts;
            for font in initial_fonts {
                assert!(gdi_object_exists(font));
            }
            set_dpi(
                hwnd,
                if (*state_ptr(hwnd)).dpi == 144 {
                    192
                } else {
                    144
                },
            );
            for font in initial_fonts {
                assert!(!gdi_object_exists(font), "old DPI font leaked");
            }
            let fonts = (*state_ptr(hwnd)).assets.fonts;
            let translucent_background = (*state_ptr(hwnd)).background;
            let background_brush = (*state_ptr(hwnd)).assets.background;
            let accent = (*state_ptr(hwnd)).assets.accent;
            UpdateWindow(hwnd); // Exercise the real GDI paint path and font deselection.
            set_visible(main.hwnd, false).unwrap();
            assert_eq!(IsWindow(hwnd), 0);
            assert_eq!(IsWindow(translucent_background), 0, "translucent background window leaked");
            for font in fonts {
                assert!(!gdi_object_exists(font), "overlay font leaked");
            }
            assert!(!gdi_object_exists(background_brush), "background brush leaked");
            assert!(!gdi_object_exists(accent), "accent brush leaked");
            assert!(GetPropW(main.hwnd, wide(PROP).as_ptr()).is_null());
            destroy(main.hwnd);
        }
    }

    #[test]
    fn overlay_keeps_last_rendered_sample_when_snapshot_is_temporarily_locked() {
        unsafe {
            let main = TestMain::new();
            main.state.running.store(true, Ordering::SeqCst);
            super::super::update_telemetry(&main.state, Some(Snapshot {
                cpu_temp: 82,
                gpu_temp: 71,
                cpu_rpm: 3120,
                gpu_rpm: 2980,
                cpu_set: 68,
                gpu_set: 61,
                cpu_duty: 64,
                gpu_duty: 58,
                mode: 1,
                ..Snapshot::default()
            }));
            set_visible(main.hwnd, true).unwrap();
            let hwnd = GetPropW(main.hwnd, wide(PROP).as_ptr()) as HWND;
            let before = window_text(hwnd);
            let _snapshot = main.state.snapshot.lock().unwrap();
            refresh(hwnd);
            assert_eq!(window_text(hwnd), before,
                "a contended cache must not replace the last rendered overlay with dashes");
        }
    }

    #[test]
    fn top_right_placement_scales_and_stays_inside_any_monitor() {
        assert_eq!(
            placement([0, 0, 1920, 1040], 96),
            Some([1490, 16, 414, 154])
        );
        assert_eq!(
            placement([-2560, -200, 0, 1240], 144),
            Some([-645, -176, 621, 231])
        );
        for work in [[-100, -100, 20, 20], [0, 40, 400, 300], [0, 0, 1, 1]] {
            let [x, y, w, h] = placement(work, 192).unwrap();
            assert!(w > 0 && h > 0);
            assert!(x >= work[0] && y >= work[1]);
            assert!(x + w <= work[2] && y + h <= work[3]);
        }
        assert!(placement([0, 0, 0, 100], 96).is_none());
        assert!(placement([0, 0, 100, -1], 96).is_none());
    }

    #[test]
    fn asleep_gpu_and_auto_sentinels_are_not_reported_as_measurements() {
        let mut snapshot = Snapshot {
            cpu_set: 255,
            gpu_set: 255,
            cpu_duty: 74,
            gpu_duty: 255,
            ..Snapshot::default()
        };
        let view = format_snapshot(true, true, Some(&snapshot));
        assert_eq!(view.rows[1].temp, "Asleep");
        assert_eq!(view.rows[0].duty, "-- / 74%");
        assert_eq!(view.rows[1].duty, "-- / --");
        assert!(!view.accessible.contains("255%"));
        snapshot.mode = 1;
        snapshot.cpu_set = 101;
        snapshot.gpu_set = 255;
        let view = format_snapshot(true, true, Some(&snapshot));
        assert_eq!(view.rows[0].duty, "-- / 74%");
        assert_eq!(view.rows[1].duty, "-- / --");
        let missing = format_snapshot(true, true, None);
        assert_eq!(missing.status, "TELEMETRY UNAVAILABLE");
        assert_eq!(missing.rows[0].temp, "--");
    }

    #[test]
    fn live_rows_preserve_requested_duty_and_ec_readback_separately() {
        let snapshot = Snapshot {
            cpu_temp: 86,
            gpu_temp: 76,
            cpu_rpm: 3550,
            gpu_rpm: 3400,
            cpu_set: 100,
            gpu_set: 90,
            cpu_duty: 74,
            gpu_duty: 72,
            mode: 1,
            ..Snapshot::default()
        };
        let view = format_snapshot(true, true, Some(&snapshot));
        assert_eq!(view.status, "LIVE / READ ONLY");
        assert_eq!(
            (&*view.rows[0].temp, &*view.rows[0].rpm, &*view.rows[0].duty),
            ("86 °C", "3550", "100% / 74%")
        );
        assert_eq!(
            (&*view.rows[1].temp, &*view.rows[1].rpm, &*view.rows[1].duty),
            ("76 °C", "3400", "90% / 72%")
        );
        assert!(view
            .accessible
            .contains("CPU: 86 °C, 3550 RPM, duty set / EC readback 100% / 74%"));
        assert!(view.accessible.contains("GPU: 76 °C, 3400 RPM"));
    }

    #[test]
    fn offline_overlay_marks_cached_numbers_as_the_last_sample() {
        let cached = Snapshot {
            cpu_temp: 99,
            cpu_rpm: 4321,
            cpu_set: 100,
            cpu_duty: 74,
            mode: 1,
            ..Snapshot::default()
        };
        for (running, ready, expected) in [
            (false, false, "SERVICE OFFLINE · LAST SAMPLE"),
            (false, true, "SERVICE OFFLINE · LAST SAMPLE"),
            (true, false, "IPC OFFLINE · LAST SAMPLE"),
        ] {
            let view = format_snapshot(running, ready, Some(&cached));
            assert_eq!(view.status, expected);
            assert_eq!((&*view.rows[0].temp, &*view.rows[0].rpm, &*view.rows[0].duty),
                ("99 °C", "4321", "100% / 74%"));
            assert!(view.accessible.contains("99 °C"));
            assert!(view.accessible.contains("4321 RPM"));
            if !ready {
                assert!(view.accessible.to_ascii_lowercase().contains("sample"));
                assert!(!view.accessible.contains("LIVE"));
            }
        }
        let missing = format_snapshot(false, false, None);
        assert_eq!(missing.status, "SERVICE OFFLINE");
        assert_eq!((&*missing.rows[0].temp, &*missing.rows[0].rpm), ("--", "--"));
        assert!(missing.accessible.contains("unavailable"));
    }

    #[test]
    fn overlay_keeps_the_last_successful_sample_through_disconnect_and_service_stop() {
        unsafe {
            let main = TestMain::new();
            main.state.running.store(true, Ordering::SeqCst);
            super::super::update_telemetry(&main.state, Some(Snapshot {
                cpu_temp: 91, cpu_rpm: 4200, cpu_set: 90, cpu_duty: 80,
                mode: 1, ..Snapshot::default()
            }));
            let live = current_view(main.hwnd);
            assert_eq!(live.status, "LIVE / READ ONLY");
            super::super::update_telemetry(&main.state, None);
            let offline = current_view(main.hwnd);
            assert_eq!(offline.status, "IPC OFFLINE · LAST SAMPLE");
            assert!(offline.accessible.contains("CPU: 91 °C, 4200 RPM"), "{}", offline.accessible);
            assert!(!offline.accessible.contains("LIVE"));
            set_visible(main.hwnd, true).unwrap();
            let overlay = GetPropW(main.hwnd, wide(PROP).as_ptr()) as HWND;
            assert!(!overlay.is_null(), "overlay was not created during telemetry grace");
            assert_ne!(IsWindowVisible(overlay), 0);
            let title = window_text(overlay);
            assert!(title.contains("IPC OFFLINE · LAST SAMPLE"), "{title}");
            assert!(title.contains("CPU: 91 °C, 4200 RPM"), "{title}");
            main.state.running.store(false, Ordering::SeqCst);
            super::super::update_telemetry(&main.state, None);
            SendMessageW(overlay, WM_TIMER, TIMER_REFRESH, 0);
            let stopped = current_view(main.hwnd);
            assert_eq!(stopped.status, "SERVICE OFFLINE · LAST SAMPLE");
            assert!(stopped.accessible.contains("CPU: 91 °C, 4200 RPM"), "{}", stopped.accessible);
            let title = window_text(overlay);
            assert!(title.contains("SERVICE OFFLINE · LAST SAMPLE"), "{title}");
            assert!(title.contains("CPU: 91 °C, 4200 RPM"), "{title}");
            assert_ne!(IsWindowVisible(overlay), 0, "telemetry loss must not close the overlay");
        }
    }
}
