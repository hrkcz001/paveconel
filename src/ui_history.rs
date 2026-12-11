//! Read-only, observed-sample temperature history. No IPC or hardware access.
use super::*;
use std::collections::VecDeque;
use std::time::Instant;
use std::io;
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PROP: &str = "paveconel.history.window";
const INLINE_PROP: &str = "paveconel.history.inline";
const TIMER: usize = 1;
/// Route this WM_TIMER id to `animate_inline` in the main window procedure.
pub(super) const ANIMATION_TIMER: usize = 42;
const MIN_AXIS_SPAN: i32 = 20;
const ANIMATION_DURATION: std::time::Duration = std::time::Duration::from_millis(350);
const LABEL_STATE: i32 = 811;
const LABEL_CPU: i32 = 813;
const LABEL_GPU: i32 = 814;
const CLASS: &str = "paveconel_temperature_history";
use super::theme::{ACCENT, BG, EDGE, TEXT, MUTED};
const LEGEND: &str = "5 s candles / open-high-low-close   |   Filled: close >= open; hollow: close < open";
#[cfg(test)]
std::thread_local! {
    static FAIL_SETUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAILED_HANDLES: std::cell::Cell<[usize; 4]> = const { std::cell::Cell::new([0; 4]) };
}

fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi.clamp(96, 768) as i64 + 48) / 96) as i32
}
fn visible_bucket_time(view: &View, bucket: &Bucket) -> Option<(f64, f64)> {
    let elapsed = view.now.checked_duration_since(view.origin?)?.as_secs_f64();
    let start = bucket.index as f64 * 5.0;
    if start > elapsed || elapsed - start >= 300.0 { return None; }
    Some((elapsed, start))
}
fn candle_x(view: &View, bucket: &Bucket, plot: &RECT) -> Option<i32> {
    let (elapsed, start) = visible_bucket_time(view, bucket)?;
    // Use actual elapsed positions, never the ordinal of retained buckets.
    let center = (start + (start + 5.0).min(elapsed)) / 2.0;
    let x = plot.right as f64 - (elapsed - center) / 300.0 * (plot.right-plot.left) as f64;
    Some(x.round() as i32)
}
unsafe fn draw_text(dc: HDC, text: &str, mut rect: RECT, format: u32) {
    let text = wide(text);
    DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut rect, format | DT_NOPREFIX | DT_SINGLELINE);
}
fn plot_rect(client: RECT, dpi: u32, channel: usize) -> RECT {
    let half = (client.bottom - scale(150, dpi)).max(2) / 2;
    let base = scale(116, dpi) + channel as i32 * half;
    RECT { left: scale(64, dpi), right: client.right-scale(24, dpi),
        top: base+scale(30, dpi), bottom: base+half-scale(28, dpi) }
}
fn inline_bounds(dpi: u32) -> RECT {
    RECT { left: scale(20, dpi), top: scale(248, dpi),
        right: scale(732, dpi), bottom: scale(420, dpi) }
}
fn compact_plot_rect(dpi: u32, channel: usize) -> RECT {
    let top = 260 + channel as i32 * 88;
    RECT { left: scale(92, dpi), top: scale(top, dpi),
        right: scale(728, dpi), bottom: scale(top+48, dpi) }
}
fn compact_separator_y(dpi: u32) -> i32 { scale(332, dpi) }
fn empty_plot_label(view: &View) -> &str {
    if view.cache_available { "No valid samples in the last 5 min" } else { "History cache unavailable" }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TemperatureAxis { min: i32, max: i32, step: usize }
impl TemperatureAxis {
    #[cfg(test)]
    fn y(self, temperature: u8, plot: &RECT) -> i32 {
        let value = i32::from(temperature).clamp(self.min, self.max);
        plot.bottom - (value-self.min) * (plot.bottom-plot.top) / (self.max-self.min)
    }
    fn ticks(self) -> Vec<i32> {
        let mut ticks: Vec<_> = (self.min..=self.max).step_by(self.step).collect();
        if ticks.last() != Some(&self.max) { ticks.push(self.max); }
        ticks
    }
}
fn temperature_axis(view: &View, channel: usize) -> TemperatureAxis {
    let mut extrema: Option<(u8, u8)> = None;
    for bucket in &view.buckets {
        if visible_bucket_time(view, bucket).is_none() { continue; }
        let Some(candle) = bucket.channels[channel] else { continue; };
        if !(1..=125).contains(&candle.low) || !(candle.low..=125).contains(&candle.high) { continue; }
        extrema = Some(match extrema {
            Some((low, high)) => (low.min(candle.low), high.max(candle.high)),
            None => (candle.low, candle.high),
        });
    }
    let Some((low, high)) = extrema else { return TemperatureAxis { min: 0, max: 125, step: 25 }; };
    let mut low = (i32::from(low)-5).max(0);
    let mut high = (i32::from(high)+5).min(125);
    // A one-degree GPU fluctuation must not fill the plot. Preserve context even
    // against the physical endpoints, where symmetric padding is impossible.
    if high-low < MIN_AXIS_SPAN {
        low = ((low+high)/2-MIN_AXIS_SPAN/2).clamp(0, 125-MIN_AXIS_SPAN);
        high = low+MIN_AXIS_SPAN;
    }
    // Rounded bounds avoid one-degree jitter. At most six labels fit the minimum window.
    for step in [5, 10, 25] {
        let min = low / step * step;
        let max = ((high+step-1) / step * step).min(125);
        if (max-min) % step == 0 && (max-min) / step <= 5 {
            return TemperatureAxis { min, max, step: step as usize };
        }
    }
    TemperatureAxis { min: 0, max: 125, step: 25 }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayAxis { min: f64, max: f64, divisions: usize }
impl From<TemperatureAxis> for DisplayAxis {
    fn from(axis: TemperatureAxis) -> Self {
        Self { min: axis.min as f64, max: axis.max as f64, divisions: axis.ticks().len()-1 }
    }
}
impl DisplayAxis {
    fn y(self, temperature: f64, plot: &RECT) -> i32 {
        let value = temperature.clamp(self.min, self.max);
        plot.bottom - ((value-self.min) * (plot.bottom-plot.top) as f64 / (self.max-self.min)) as i32
    }
}
#[derive(Clone, Copy)]
struct AxisMotion { from: DisplayAxis, target: DisplayAxis, started: Instant }
impl AxisMotion {
    fn new(axis: TemperatureAxis, now: Instant) -> Self {
        Self { from: axis.into(), target: axis.into(), started: now }
    }
    fn active(self, now: Instant) -> bool {
        self.from != self.target && now.saturating_duration_since(self.started) < ANIMATION_DURATION
    }
    fn sample(self, now: Instant) -> DisplayAxis {
        if !self.active(now) { return self.target; }
        let t = (now.saturating_duration_since(self.started).as_secs_f64()
            / ANIMATION_DURATION.as_secs_f64()).clamp(0.0, 1.0);
        let ease = t*t*(3.0-2.0*t);
        DisplayAxis { min: self.from.min+(self.target.min-self.from.min)*ease,
            max: self.from.max+(self.target.max-self.from.max)*ease, divisions: self.target.divisions }
    }
    fn retarget(&mut self, axis: TemperatureAxis, now: Instant) {
        let target = axis.into();
        if self.target == target { return; }
        self.from = self.sample(now);
        self.target = target;
        self.started = now;
    }
}
struct Chart { view: View, axes: [AxisMotion; 2] }
impl Chart {
    fn new(view: View) -> Self {
        let axes = std::array::from_fn(|channel| AxisMotion::new(temperature_axis(&view, channel), view.now));
        Self { view, axes }
    }
    fn update(&mut self, view: View) {
        for channel in 0..2 { self.axes[channel].retarget(temperature_axis(&view, channel), view.now); }
        self.view = view;
    }
    fn active(&self, now: Instant) -> bool { self.axes.iter().any(|axis| axis.active(now)) }
    fn displayed(&self, now: Instant) -> [DisplayAxis; 2] { self.axes.map(|axis| axis.sample(now)) }
    fn settle(&mut self) { for axis in &mut self.axes { axis.from = axis.target; } }
}
#[cfg(test)]
unsafe fn draw_plots(dc: HDC, rect: RECT, dpi: u32, view: &View, font: HFONT, background: HBRUSH) {
    let axes = std::array::from_fn(|channel| temperature_axis(view, channel).into());
    draw_history(dc, rect, dpi, view, font, background, false, axes);
}
unsafe fn draw_history(dc: HDC, rect: RECT, dpi: u32, view: &View, font: HFONT, background: HBRUSH, compact: bool, axes: [DisplayAxis; 2]) {
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    if compact {
        let bounds = inline_bounds(dpi);
        IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
    }
    SelectObject(dc, font);
    SelectObject(dc, GetStockObject(DC_PEN));
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, MUTED);
    for channel in 0..2 {
        let plot = if compact { compact_plot_rect(dpi, channel) } else { plot_rect(rect, dpi, channel) };
        if plot.right <= plot.left || plot.bottom <= plot.top { continue; }
        let axis = axes[channel];
        let y = |temperature: u8| axis.y(f64::from(temperature), &plot);
        SetDCPenColor(dc, 55 | 48 << 8 | 38 << 16);
        let divisions = if compact { 2 } else { axis.divisions };
        for index in 0..=divisions {
            let tick = axis.min+(axis.max-axis.min)*index as f64/divisions as f64;
            let yy = axis.y(tick, &plot);
            MoveToEx(dc, plot.left, yy, std::ptr::null_mut());
            LineTo(dc, plot.right, yy);
            let endpoint = index == 0 || index == divisions;
            if !compact || endpoint {
                SetTextColor(dc, if endpoint { ACCENT } else { MUTED });
                // Labels follow the very same fractional bounds as the candles,
                // never the future target while the geometry is still moving.
                let label = if endpoint { format!("{tick:.1} °C") } else { format!("{tick:.0}") };
                draw_text(dc, &label, RECT { left: scale(if compact { 20 } else { 4 }, dpi), right: plot.left-scale(8, dpi),
                    top: yy-scale(8, dpi), bottom: yy+scale(10, dpi) }, DT_RIGHT | DT_VCENTER);
            }
        }
        SetTextColor(dc, MUTED);
        if compact {
            draw_text(dc, if channel == 0 { "CPU" } else { "GPU" },
                RECT { left: scale(20, dpi), right: scale(80, dpi), top: plot.top, bottom: plot.bottom },
                DT_LEFT | DT_VCENTER);
        }
        // The fixed five-minute axis also applies when no samples exist.
        for minute in 0..=5 {
            if compact && minute != 0 && minute != 5 { continue; }
            let x = plot.left + minute * (plot.right-plot.left) / 5;
            let (left, right, alignment) = if minute == 0 {
                (x, x+scale(64, dpi), DT_LEFT)
            } else if minute == 5 {
                (x-scale(64, dpi), x, DT_RIGHT)
            } else { (x-scale(32, dpi), x+scale(32, dpi), DT_CENTER) };
            let label = if minute == 5 { "now".into() } else { format!("-{} min", 5-minute) };
            draw_text(dc, &label, RECT { left, right, top: plot.bottom+scale(5, dpi),
                bottom: plot.bottom+scale(23, dpi) }, alignment);
        }
        let clip = SaveDC(dc);
        if clip == 0 { continue; }
        IntersectClipRect(dc, plot.left, plot.top, plot.right+1, plot.bottom+1);
        let half_width = ((plot.right-plot.left) / 240).max(1);
        let mut count = 0;
        for bucket in &view.buckets {
            let Some(candle) = bucket.channels[channel] else { continue; };
            let Some(x) = candle_x(view, bucket, &plot) else { continue; };
            count += 1;
            let color = panel::temperature_color(candle.close, channel == 1);
            SetDCPenColor(dc, color);
            SetDCBrushColor(dc, color);
            SelectObject(dc, if candle.close >= candle.open { GetStockObject(DC_BRUSH) } else { background });
            MoveToEx(dc, x, y(candle.high), std::ptr::null_mut());
            LineTo(dc, x, y(candle.low)+1);
            let top = y(candle.open.max(candle.close));
            let bottom = y(candle.open.min(candle.close));
            if top == bottom {
                MoveToEx(dc, x-half_width, top, std::ptr::null_mut());
                LineTo(dc, x+half_width+1, top);
            } else {
                Rectangle(dc, x-half_width, top, x+half_width+1, bottom+1);
            }
        }
        RestoreDC(dc, clip);
        if count == 0 {
            draw_text(dc, empty_plot_label(view), plot, DT_CENTER | DT_VCENTER);
        }
    }
    if compact {
        let separator = compact_separator_y(dpi);
        SetDCPenColor(dc, EDGE);
        MoveToEx(dc, scale(20, dpi), separator, std::ptr::null_mut());
        LineTo(dc, scale(732, dpi), separator);
        SetDCPenColor(dc, MUTED);
        MoveToEx(dc, scale(84, dpi), separator, std::ptr::null_mut());
        LineTo(dc, scale(92, dpi), separator);
        MoveToEx(dc, scale(728, dpi), separator, std::ptr::null_mut());
        LineTo(dc, scale(736, dpi), separator);
    }
    RestoreDC(dc, saved);
}
struct Assets { background: HBRUSH, fonts: [HFONT; 2] }
impl Assets {
    unsafe fn new(dpi: u32) -> Option<Self> {
        let font = |size, _weight| super::theme::font(size, dpi);
        let assets = Self { background: CreateSolidBrush(BG), fonts: [font(15, 600), font(12, 400)] };
        if assets.background.is_null() || assets.fonts.iter().any(|f| f.is_null()) { None }
        else { Some(assets) }
    }
}
impl Drop for Assets {
    fn drop(&mut self) { unsafe {
        if !self.background.is_null() { DeleteObject(self.background); }
        for font in self.fonts { if !font.is_null() { DeleteObject(font); } }
    } }
}
struct WindowState { main: HWND, dpi: u32, assets: Assets, chart: Chart }
unsafe fn state(hwnd: HWND) -> *mut WindowState {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState
}
fn unavailable(at: Instant) -> View {
    View { now: at, origin: None, buckets: Vec::new(), cache_available: false,
        status: "History cache unavailable — no current view".into(),
        rows: ["CPU — history unavailable".into(), "GPU — history unavailable".into()] }
}
unsafe fn inline_chart(main: HWND) -> *mut Chart {
    GetPropW(main, wide(INLINE_PROP).as_ptr()) as *mut Chart
}
pub(super) unsafe fn is_inline_visible(main: HWND) -> bool { !inline_chart(main).is_null() }

/// Enable the permanently embedded, cache-only plots without changing panel controls.
/// Disable before the host's AppState is released; the full history window is independent.
pub(super) unsafe fn set_inline_visible(main: HWND, visible: bool) -> io::Result<()> {
    if IsWindow(main) == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "History host is unavailable"));
    }
    if !visible {
        KillTimer(main, ANIMATION_TIMER);
        let chart = RemovePropW(main, wide(INLINE_PROP).as_ptr()) as *mut Chart;
        if !chart.is_null() { drop(Box::from_raw(chart)); }
        InvalidateRect(main, &inline_bounds(GetDpiForWindow(main).max(96)), 0);
        return Ok(());
    }
    if app(main).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "History host is unavailable"));
    }
    if !is_inline_visible(main) {
        let chart = Box::into_raw(Box::new(Chart::new(cached_view(main))));
        if SetPropW(main, wide(INLINE_PROP).as_ptr(), chart.cast()) == 0 {
            let error = io::Error::last_os_error();
            drop(Box::from_raw(chart));
            return Err(error);
        }
    }
    refresh_inline(main);
    Ok(())
}

/// UI-thread only. Reads the cache once per telemetry tick, never per animation frame.
pub(super) unsafe fn refresh_inline(main: HWND) {
    let chart = inline_chart(main);
    if chart.is_null() { return; }
    if app(main).is_some_and(|app| app.holding_display()) { return; }
    let view = cached_view(main);
    let status = view.status.clone();
    (*chart).update(view);
    if (*chart).active(Instant::now()) {
        if SetTimer(main, ANIMATION_TIMER, 33, None) == 0 { (*chart).settle(); }
    } else { KillTimer(main, ANIMATION_TIMER); }
    // Release all Rust borrows before native messages can reenter the host.
    let label = GetDlgItem(main, super::panel::ID_HISTORY_STATUS);
    if !label.is_null() { SetWindowTextW(label, wide(&status).as_ptr()); }
    InvalidateRect(main, &inline_bounds(GetDpiForWindow(main).max(96)), 0);
}

/// Handle ANIMATION_TIMER in the main WM_TIMER branch. No cache lock or I/O.
pub(super) unsafe fn animate_inline(main: HWND) {
    let chart = inline_chart(main);
    if chart.is_null() || !(*chart).active(Instant::now()) { KillTimer(main, ANIMATION_TIMER); }
    if !chart.is_null() { InvalidateRect(main, &inline_bounds(GetDpiForWindow(main).max(96)), 0); }
}

pub(super) unsafe fn paint_inline(main: HWND, dc: HDC, font: HFONT, background: HBRUSH) {
    let chart = inline_chart(main);
    if chart.is_null() { return; }
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(main, &mut client);
    let dpi = GetDpiForWindow(main).max(96);
    draw_history(dc, client, dpi, &(*chart).view, font, background, true, (*chart).displayed(Instant::now()));
}

pub(super) unsafe fn layout_child(_main: HWND) {}
pub(super) unsafe fn change_dpi_for_main(_main: HWND,_dpi:u32) {}

unsafe fn cached_view(main: HWND) -> View {
    let now = Instant::now();
    let Some(app) = app(main) else { return unavailable(now); };
    // A newly opened history window shares the retained inline rendering, not
    // fabricated samples. The history cache itself still records the gap.
    let retained = inline_chart(main);
    if app.holding_display() && !retained.is_null() { return (*retained).view.clone(); }
    let available = app.running.load(Ordering::SeqCst) && app.telemetry_ready.load(Ordering::SeqCst);
    let Ok(mut history) = app.history.try_lock() else { return unavailable(now); };
    history.view(now, available && app.running.load(Ordering::SeqCst)
        && app.telemetry_ready.load(Ordering::SeqCst))
}
unsafe fn refresh(hwnd: HWND, invalidate: bool) {
    let p = state(hwnd);
    if p.is_null() { return; }
    let main = (*p).main;
    if IsWindow(main) == 0 || app(main).is_none() { DestroyWindow(hwnd); return; }
    if app(main).is_some_and(|app| app.holding_display()) { return; }
    let view = cached_view(main);
    let labels = [(LABEL_STATE, view.status.clone()), (LABEL_CPU, view.rows[0].clone()),
        (LABEL_GPU, view.rows[1].clone())];
    (*p).chart.update(view);
    if (*p).chart.active(Instant::now()) {
        if SetTimer(hwnd, ANIMATION_TIMER, 33, None) == 0 { (*p).chart.settle(); }
    } else { KillTimer(hwnd, ANIMATION_TIMER); }
    // Do not keep a Rust mutable reference over synchronous native messages.
    for (id, text) in labels {
        SetWindowTextW(GetDlgItem(hwnd, id), wide(&text).as_ptr());
    }
    if invalidate { InvalidateRect(hwnd, std::ptr::null(), 0); }
}
unsafe fn layout(hwnd: HWND) {
    let p = state(hwnd);
    if p.is_null() { return; }
    let dpi = (*p).dpi;
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let width = (rect.right - scale(40, dpi)).max(1);
    let half = (rect.bottom - scale(150, dpi)).max(2) / 2;
    for (id, y, height) in [(810, scale(16, dpi), scale(26, dpi)),
        (LABEL_STATE, scale(48, dpi), scale(22, dpi)), (812, scale(74, dpi), scale(34, dpi)),
        (LABEL_CPU, scale(116, dpi), scale(22, dpi)),
        (LABEL_GPU, scale(116, dpi) + half, scale(22, dpi))] {
        SetWindowPos(GetDlgItem(hwnd, id), std::ptr::null_mut(), scale(20, dpi), y,
            if id == 810 { (width-scale(112, dpi)).max(1) } else { width }, height,
            SWP_NOZORDER | SWP_NOACTIVATE);
    }
    super::chrome::layout_buttons(hwnd);
}
unsafe fn install_fonts(hwnd: HWND) {
    let p = state(hwnd);
    if p.is_null() { return; }
    let fonts = (*p).assets.fonts;
    for id in [810, LABEL_STATE, 812, LABEL_CPU, LABEL_GPU] {
        SendMessageW(GetDlgItem(hwnd, id), WM_SETFONT, fonts[if id == 810 { 0 } else { 1 }] as usize, 1);
    }
}
unsafe fn change_dpi(hwnd: HWND, dpi: u32) {
    let p = state(hwnd);
    if p.is_null() { return; }
    let dpi = dpi.clamp(96, 768);
    if (*p).dpi == dpi { return; }
    if let Some(assets) = Assets::new(dpi) {
        let old = std::mem::replace(&mut (*p).assets, assets);
        (*p).dpi = dpi;
        install_fonts(hwnd); // Children must release the old fonts before deletion.
        drop(old);
        layout(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}
unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let p = state(hwnd);
    if !dc.is_null() && !p.is_null() {
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        FillRect(dc, &rect, (*p).assets.background);
        super::chrome::paint_frame(hwnd, dc);
        draw_history(dc, rect, (*p).dpi, &(*p).chart.view, (*p).assets.fonts[1],
            (*p).assets.background, false, (*p).chart.displayed(Instant::now()));
    }
    EndPaint(hwnd, &ps);
}
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => super::chrome::calculate_client(hwnd, w, l),
        WM_NCHITTEST => super::chrome::hit_test(hwnd, l, true),
        WM_NCACTIVATE => { InvalidateRect(hwnd, std::ptr::null(), 0); 1 }
        WM_COMMAND if w >> 16 == 0 && super::chrome::command(hwnd, w & 0xffff) => 0,
        WM_DRAWITEM => { super::panel::button(&*(l as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT)); 1 }
        WM_PAINT => { paint(hwnd); 0 }
        WM_ERASEBKGND => 1,
        WM_TIMER if w == TIMER => { refresh(hwnd, true); 0 }
        WM_TIMER if w == ANIMATION_TIMER => {
            let p = state(hwnd);
            if p.is_null() || !(*p).chart.active(Instant::now()) { KillTimer(hwnd, ANIMATION_TIMER); }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_SIZE => { layout(hwnd); InvalidateRect(hwnd, std::ptr::null(), 0); 0 }
        WM_CTLCOLORSTATIC => {
            let p = state(hwnd);
            if p.is_null() { return DefWindowProcW(hwnd, msg, w, l); }
            SetTextColor(w as HDC, if GetDlgCtrlID(l as HWND) == 810 { TEXT } else { MUTED });
            SetBkColor(w as HDC, BG);
            (*p).assets.background as LRESULT
        }
        WM_GETMINMAXINFO => {
            let p = state(hwnd);
            let dpi = if p.is_null() { 96 } else { (*p).dpi };
            let info = &mut *(l as *mut MINMAXINFO);
            info.ptMinTrackSize.x = scale(640, dpi);
            info.ptMinTrackSize.y = scale(480, dpi);
            0
        }
        WM_DPICHANGED => {
            change_dpi(hwnd, (w & 0xffff) as u32);
            let r = &*(l as *const RECT);
            SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right-r.left, r.bottom-r.top,
                SWP_NOACTIVATE | SWP_NOZORDER);
            0
        }
        WM_KEYDOWN if w == 27 => { DestroyWindow(hwnd); 0 }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_NCDESTROY => {
            KillTimer(hwnd, TIMER);
            KillTimer(hwnd, ANIMATION_TIMER);
            let p = state(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if !p.is_null() {
                let state = Box::from_raw(p);
                if GetPropW(state.main, wide(PROP).as_ptr()) as HWND == hwnd {
                    RemovePropW(state.main, wide(PROP).as_ptr());
                }
                // This window owns no inline visibility or main-panel controls.
                drop(state);
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
/// Show a normal, read-only secondary window without stealing activation.
/// # Safety
/// UI thread only. `main` must hold live AppState userdata until `destroy(main)`.
pub(super) unsafe fn set_visible(main: HWND, visible: bool) -> io::Result<()> {
    if !visible { destroy(main); return Ok(()); }
    if IsWindow(main) == 0 || app(main).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "History host is unavailable"));
    }
    let existing = GetPropW(main, wide(PROP).as_ptr()) as HWND;
    if !existing.is_null() && IsWindow(existing) != 0 {
        refresh(existing, true);
        ShowWindow(existing, SW_SHOWNOACTIVATE);
        return Ok(());
    }
    let class = wide(CLASS);
    let instance = GetModuleHandleW(std::ptr::null());
    let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance,
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(),
        ..std::mem::zeroed() };
    if RegisterClassW(&wc) == 0 && windows_sys::Win32::Foundation::GetLastError()
        != windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
        return Err(io::Error::last_os_error());
    }
    let dpi = GetDpiForWindow(main).clamp(96, 768);
    let assets = Assets::new(dpi).ok_or_else(|| io::Error::other("History GDI allocation failed"))?;
    let bounds = RECT { left: 0, top: 0, right: scale(760, dpi), bottom: scale(540, dpi) };
    let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Temperature history").as_ptr(),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT,
        bounds.right-bounds.left, bounds.bottom-bounds.top, main, std::ptr::null_mut(), instance,
        std::ptr::null());
    if hwnd.is_null() { return Err(io::Error::last_os_error()); }
    let view = cached_view(main);
    // Initialize native labels from the same retained view even when grace skips refresh.
    let status = view.status.clone();
    let rows = view.rows.clone();
    let data = Box::into_raw(Box::new(WindowState { main, dpi, assets, chart: Chart::new(view) }));
    windows_sys::Win32::Foundation::SetLastError(0);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
    if windows_sys::Win32::Foundation::GetLastError() != 0 {
        let error = io::Error::last_os_error();
        drop(Box::from_raw(data));
        DestroyWindow(hwnd);
        return Err(error);
    }
    for (id, title) in [(810, "Temperature history"), (LABEL_STATE, status.as_str()), (812, LEGEND),
        (LABEL_CPU, rows[0].as_str()), (LABEL_GPU, rows[1].as_str())] {
        let child = CreateWindowExW(0, wide("STATIC").as_ptr(), wide(title).as_ptr(),
            WS_CHILD | WS_VISIBLE | 0x80 /* SS_NOPREFIX */, 0, 0, 1, 1, hwnd, id as usize as HMENU, instance,
            std::ptr::null());
        if child.is_null() { let error = io::Error::last_os_error(); DestroyWindow(hwnd); return Err(error); }
    }
    install_fonts(hwnd);
    if !super::chrome::create_buttons(hwnd) {
        let error = io::Error::last_os_error(); DestroyWindow(hwnd); return Err(error);
    }
    layout(hwnd);
    if SetPropW(main, wide(PROP).as_ptr(), hwnd) == 0 || SetTimer(hwnd, TIMER, 1000, None) == 0 {
        let error = io::Error::last_os_error();
        DestroyWindow(hwnd);
        return Err(error);
    }
    #[cfg(test)]
    if FAIL_SETUP.with(|fail| fail.replace(false)) {
        let p = state(hwnd);
        FAILED_HANDLES.with(|handles| handles.set([hwnd as usize, (*p).assets.background as usize,
            (*p).assets.fonts[0] as usize, (*p).assets.fonts[1] as usize]));
        DestroyWindow(hwnd);
        return Err(io::Error::from_raw_os_error(5));
    }
    refresh(hwnd, true);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    Ok(())
}
/// Release only this optional window. History cache and telemetry are unchanged.
/// # Safety
/// UI thread only; call before releasing the main window's AppState userdata.
pub(super) unsafe fn destroy(main: HWND) {
    let hwnd = RemovePropW(main, wide(PROP).as_ptr()) as HWND;
    if !hwnd.is_null() && IsWindow(hwnd) != 0 { DestroyWindow(hwnd); }
}
/// # Safety
/// Call on the host UI thread while `main` is valid.
pub(super) unsafe fn is_visible(main: HWND) -> bool {
    let hwnd = GetPropW(main, wide(PROP).as_ptr()) as HWND;
    !hwnd.is_null() && IsWindowVisible(hwnd) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candle { open: u8, high: u8, low: u8, close: u8 }
#[derive(Clone, Debug)]
struct Bucket { index: u64, channels: [Option<Candle>; 2] }
pub(super) struct History {
    origin: Option<Instant>,
    buckets: VecDeque<Bucket>,
    interrupted: [Option<u64>; 2],
    last_event: Option<Instant>,
    last_sample: Option<Instant>,
    connected: bool,
}
impl History {
    pub(super) fn new() -> Self { Self { origin: None, buckets: VecDeque::new(), interrupted: [None; 2], last_event: None, last_sample: None, connected: false } }
    fn prune(&mut self, at: Instant) {
        let Some(origin) = self.origin else { return; };
        let index = at.saturating_duration_since(origin).as_secs() / 5;
        while self.buckets.front().is_some_and(|b| index.saturating_sub(b.index) >= 60) {
            self.buckets.pop_front();
        }
    }
    /// Break both channels; an interrupted five-second bucket is omitted entirely.
    pub(super) fn disconnect(&mut self, at: Instant) {
        if self.last_event.is_some_and(|last| at < last) { return; }
        self.last_event = Some(at);
        self.connected = false;
        self.prune(at);
        let Some(origin) = self.origin else { return; };
        let index = at.saturating_duration_since(origin).as_secs() / 5;
        self.interrupted = [Some(index); 2];
        if let Some(bucket) = self.buckets.back_mut().filter(|b| b.index == index) {
            bucket.channels = [None; 2];
        }
    }
    /// Successful STATUS samples only, in monotonic order. No resampling or fill.
    /// Each channel accepts 1..=125 degrees; 0, asleep and sentinels are omitted.
    /// At most 60 five-second slots are retained, including the partial current slot.
    pub(super) fn record(&mut self, at: Instant, cpu: u8, gpu: u8) {
        if self.last_event.is_some_and(|last| at < last) { return; }
        self.last_event = Some(at);
        self.last_sample = Some(at);
        self.connected = true;
        self.prune(at);
        let origin = *self.origin.get_or_insert(at);
        let index = at.saturating_duration_since(origin).as_secs() / 5;
        if self.buckets.back().is_none_or(|b| b.index != index) {
            self.buckets.push_back(Bucket { index, channels: [None; 2] });
        }
        let bucket = self.buckets.back_mut().unwrap();
        for (channel, value) in [cpu, gpu].into_iter().enumerate() {
            // 0 is asleep/unavailable; >125 is not a plausible CPU/GPU reading.
            // Omit an interrupted channel's entire partial bucket, including a same-
            // bucket recovery. This leaves an honest gap instead of merging segments.
            if !(1..=125).contains(&value) {
                self.interrupted[channel] = Some(index);
                bucket.channels[channel] = None;
            }
            if self.interrupted[channel] == Some(index) { continue; }
            match &mut bucket.channels[channel] {
                Some(c) => { c.high = c.high.max(value); c.low = c.low.min(value); c.close = value; }
                slot @ None => *slot = Some(Candle {open:value, high:value, low:value, close:value}),
            }
        }
    }
}

#[derive(Clone, Debug)]
struct View {
    now: Instant,
    origin: Option<Instant>,
    buckets: Vec<Bucket>,
    status: String,
    rows: [String; 2],
    cache_available: bool,
}
impl History {
    fn view(&mut self, at: Instant, available: bool) -> View {
        self.prune(at);
        let status = if !available || (self.last_event.is_some() && !self.connected) {
            "Offline — retained history only".into()
        } else if let Some(last) = self.last_sample {
            let age = at.saturating_duration_since(last).as_secs();
            if age >= 5 { "No recent samples".into() }
            else { "Receiving samples".into() }
        } else { "Collecting — waiting for actual samples".into() };
        let rows = std::array::from_fn(|channel| {
            let name = if channel == 0 { "CPU" } else { "GPU" };
            match self.buckets.iter().rev().find_map(|b| b.channels[channel]) {
                Some(c) => format!("{name} — latest retained candle: O {}  H {}  L {}  C {} °C", c.open, c.high, c.low, c.close),
                None => format!("{name} — no valid candles"),
            }
        });
        View { now: at, origin: self.origin, buckets: self.buckets.iter().cloned().collect(), status, rows, cache_available: true }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;
    #[test]
    fn quiet_channels_have_at_least_twenty_degrees_of_context() {
        let at = Instant::now();
        for temperature in 1..=125 {
            let mut history = History::new();
            history.record(at, temperature, temperature);
            let view = history.view(at, true);
            for channel in 0..2 {
                let axis = temperature_axis(&view, channel);
                assert!(axis.max - axis.min >= 20,
                    "a quiet {temperature} °C channel must not exaggerate tiny fluctuations: {axis:?}");
                assert!(axis.min <= i32::from(temperature) && axis.max >= i32::from(temperature));
            }
        }
    }
    #[test]
    fn dynamic_axes_fit_channels_independently_and_ignore_sleeping_gpu() {
        let at = Instant::now();
        let mut history = History::new();
        history.record(at, 60, 0);
        let view = history.view(at, true);
        assert_eq!(temperature_axis(&view, 0), TemperatureAxis { min: 50, max: 70, step: 5 });
        assert_eq!(temperature_axis(&view, 1), TemperatureAxis { min: 0, max: 125, step: 25 });
        history.record(at + Duration::from_secs(5), 60, 85);
        let view = history.view(at + Duration::from_secs(6), true);
        assert_eq!(temperature_axis(&view, 0), TemperatureAxis { min: 50, max: 70, step: 5 });
        assert_eq!(temperature_axis(&view, 1), TemperatureAxis { min: 75, max: 95, step: 5 });
    }
    #[test]
    fn dynamic_axis_shrinks_after_a_spike_leaves_the_visible_time_window() {
        let at = Instant::now();
        let mut history = History::new();
        history.record(at, 100, 90);
        history.record(at + Duration::from_secs(5), 60, 50);
        let early = history.view(at + Duration::from_secs(6), true);
        assert!(temperature_axis(&early, 0).max >= 100);
        // Use the same retained view to prove off-axis data do not affect its scale.
        let later = View { now: at + Duration::from_secs(301), ..early.clone() };
        assert_eq!(temperature_axis(&later, 0), TemperatureAxis { min: 50, max: 70, step: 5 });
        assert_eq!(temperature_axis(&later, 1), TemperatureAxis { min: 40, max: 60, step: 5 });
        let future = View { now: at, buckets: vec![early.buckets[1].clone()], ..early };
        assert_eq!(temperature_axis(&future, 0), TemperatureAxis { min: 0, max: 125, step: 25 });
    }
    #[test]
    fn dynamic_axes_keep_every_valid_extreme_visible_with_nonoverlapping_ticks() {
        let at = Instant::now();
        let plot = RECT { left: 0, top: 10, right: 600, bottom: 210 };
        for low in 1..=125 {
            for high in low..=125 {
                let mut history = History::new();
                history.record(at, low, 0);
                history.record(at + Duration::from_secs(1), high, 0);
                let axis = temperature_axis(&history.view(at + Duration::from_secs(2), true), 0);
                assert!(axis.min >= 0 && axis.min < axis.max && axis.max <= 125);
                assert!(axis.max-axis.min >= 20);
                assert!(axis.min <= i32::from(low) && axis.max >= i32::from(high));
                let ticks = axis.ticks();
                assert!((2..=6).contains(&ticks.len()));
                assert_eq!(ticks.first(), Some(&axis.min));
                assert_eq!(ticks.last(), Some(&axis.max));
                assert!(ticks.windows(2).all(|pair| pair[1] - pair[0] == axis.step as i32),
                    "axis must not squeeze a short extra tick against the top label: {axis:?}");
                assert!(axis.y(high, &plot) >= plot.top && axis.y(low, &plot) <= plot.bottom);
                assert!(axis.y(high, &plot) <= axis.y(low, &plot));
            }
        }
    }
    #[test]
    fn native_minimum_size_and_dpi_keep_ticks_and_accessible_labels_unclipped() {
        unsafe {
            let host = Host::new();
            host.state.history.lock().unwrap().record(Instant::now(), 125, 125);
            set_visible(host.hwnd, true).unwrap();
            let hwnd = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            for dpi in [96u32, 120, 144, 192] {
                change_dpi(hwnd, dpi);
                let mut info: MINMAXINFO = std::mem::zeroed();
                SendMessageW(hwnd, WM_GETMINMAXINFO, 0, &mut info as *mut _ as isize);
                let bounds = RECT { left: 0, top: 0, right: info.ptMinTrackSize.x, bottom: info.ptMinTrackSize.y };
                SendMessageW(hwnd, WM_DPICHANGED, (dpi | dpi << 16) as usize, &bounds as *const _ as isize);
                let mut client: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut client);
                let plot = plot_rect(client, dpi, 0);
                let font = (*state(hwnd)).assets.fonts[1];
                let old = SelectObject(dc, font);
                let mut metrics: TEXTMETRICW = std::mem::zeroed();
                assert_ne!(GetTextMetricsW(dc, &mut metrics), 0);
                assert!((plot.bottom-plot.top) / 5 >= metrics.tmHeight,
                    "temperature ticks overlap at dpi {dpi}");
                for id in [810, LABEL_STATE, 812, LABEL_CPU, LABEL_GPU] {
                    let child = GetDlgItem(hwnd, id);
                    let mut size: RECT = std::mem::zeroed();
                    GetClientRect(child, &mut size);
                    let mut measured = size;
                    SelectObject(dc, SendMessageW(child, WM_GETFONT, 0, 0) as HFONT);
                    let text = wide(&window_text(child));
                    DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut measured,
                        DT_CALCRECT | DT_NOPREFIX | if id == 812 { DT_WORDBREAK } else { DT_SINGLELINE });
                    assert!(measured.right <= size.right && measured.bottom <= size.bottom,
                        "native label {id} clips at dpi {dpi}");
                }
                SelectObject(dc, old);
            }
            assert_ne!(DeleteDC(dc), 0);
        }
    }
    #[test]
    fn busy_cache_cannot_be_described_as_a_known_empty_history() {
        let busy = unavailable(Instant::now());
        assert_eq!(empty_plot_label(&busy), "History cache unavailable");
        let empty = History::new().view(Instant::now(), true);
        assert_eq!(empty_plot_label(&empty), "No valid samples in the last 5 min");
    }
    #[test]
    fn candle_positions_preserve_elapsed_gaps_and_expire_off_axis() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.record(at + Duration::from_secs(100), 80, 90);
        let view = h.view(at + Duration::from_secs(105), true);
        let plot = RECT { left: 0, top: 0, right: 600, bottom: 250 };
        let x0 = candle_x(&view, &view.buckets[0], &plot).unwrap();
        let x1 = candle_x(&view, &view.buckets[1], &plot).unwrap();
        assert_eq!(x1 - x0, 200, "100 seconds must not compress into adjacent slots");
        let future = Bucket { index: 30, channels: [None; 2] };
        assert_eq!(candle_x(&view, &future, &plot), None);
        let late = View { now: at + Duration::from_secs(306), ..view.clone() };
        assert_eq!(candle_x(&late, &view.buckets[0], &plot), None);
    }
    #[test]
    fn native_gdi_renders_filled_hollow_and_heat_colors_into_memory_only() {
        unsafe {
            let at = Instant::now();
            let mut h = History::new();
            h.record(at, 60, 65);
            h.record(at + Duration::from_secs(1), 80, 70);
            h.record(at + Duration::from_secs(5), 90, 80);
            h.record(at + Duration::from_secs(6), 60, 60);
            let view = h.view(at + Duration::from_secs(10), true);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 760;
            info.bmiHeader.biHeight = -540;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            assert!(!bitmap.is_null());
            let old = SelectObject(dc, bitmap);
            let assets = Assets::new(96).unwrap();
            let rect = RECT { left: 0, top: 0, right: 760, bottom: 540 };
            FillRect(dc, &rect, assets.background);
            draw_plots(dc, rect, 96, &view, assets.fonts[1], assets.background);
            // CPU plot leaves space below its ticks for the next native heading.
            let plot = plot_rect(rect, 96, 0);
            let a = candle_x(&view, &view.buckets[0], &plot).unwrap();
            let b = candle_x(&view, &view.buckets[1], &plot).unwrap();
            // Visible CPU extrema 60..90 receive padding and a readable 50..100 axis.
            let y = plot.bottom - (70 - 50) * (plot.bottom-plot.top) / 50;
            assert_eq!(GetPixel(dc, a, y), panel::temperature_color(80, false), "rising body must follow the dynamic temperature axis");
            assert_eq!(GetPixel(dc, b, y), BG, "falling body must be hollow, not green");
            assert_eq!(GetPixel(dc, b, plot.bottom - (90 - 50) * (plot.bottom-plot.top) / 50), panel::temperature_color(60, false));
            SelectObject(dc, old);
            assert_ne!(DeleteObject(bitmap), 0);
            assert_ne!(DeleteDC(dc), 0);
        }
    }

    struct Host { hwnd: HWND, state: Box<Arc<AppState>> }
    impl Host {
        unsafe fn new() -> Self {
            let state = Box::new(Arc::new(AppState::new()));
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("history test host").as_ptr(),
                WS_OVERLAPPED, 0, 0, 640, 480, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize);
            Self { hwnd, state }
        }
    }
    impl Drop for Host {
        fn drop(&mut self) { unsafe {
            set_inline_visible(self.hwnd, false).unwrap();
            destroy(self.hwnd);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        } }
    }
    unsafe fn window_text(hwnd: HWND) -> String {
        let mut buffer = [0u16; 1024];
        let n = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..n.max(0) as usize])
    }
    unsafe fn object_exists(object: HGDIOBJ) -> bool {
        let mut data: LOGFONTW = std::mem::zeroed();
        GetObjectW(object, std::mem::size_of::<LOGFONTW>() as i32, &mut data as *mut _ as *mut _) != 0
    }
    #[test]
    fn full_history_opened_during_display_grace_initializes_retained_labels() {
        unsafe {
            let host = Host::new();
            let at = Instant::now() - Duration::from_secs(6);
            host.state.running.store(true, Ordering::SeqCst);
            host.state.telemetry_ready.store(true, Ordering::SeqCst);
            {
                let mut history = host.state.history.lock().unwrap();
                history.record(at, 60, 70);
                history.record(at + Duration::from_secs(5), 63, 73);
            }
            set_inline_visible(host.hwnd, true).unwrap();
            let retained = (*inline_chart(host.hwnd)).view.clone();
            host.state.history.lock().unwrap().disconnect(Instant::now());
            host.state.telemetry_ready.store(false, Ordering::SeqCst);
            host.state.missed_polls.store(1, Ordering::SeqCst);
            *host.state.last_status_received.lock().unwrap() = Some(Instant::now());
            assert!(host.state.holding_display());
            // Opening must use the published inline view even while the cache is busy.
            let history = host.state.history.lock().unwrap();
            let before: Vec<_> = history.buckets.iter().map(|b| (b.index, b.channels)).collect();
            let last_event = history.last_event;
            set_visible(host.hwnd, true).unwrap();
            let full = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            assert!(!full.is_null());
            for (id, expected) in [(LABEL_STATE, retained.status.as_str()),
                (LABEL_CPU, retained.rows[0].as_str()), (LABEL_GPU, retained.rows[1].as_str())] {
                assert_eq!(window_text(GetDlgItem(full, id)), expected,
                    "new full-history labels must match the retained inline view during display grace");
            }
            assert_eq!((*state(full)).chart.view.now, retained.now,
                "opening during grace must not refresh the retained history view");
            assert_eq!((*inline_chart(host.hwnd)).view.now, retained.now);
            assert_eq!(history.last_event, last_event);
            assert_eq!(history.buckets.iter().map(|b| (b.index, b.channels)).collect::<Vec<_>>(), before,
                "opening history must not invent or alter observed samples");
            assert_eq!((*state(full)).chart.view.buckets.iter().map(|b| (b.index, b.channels)).collect::<Vec<_>>(),
                retained.buckets.iter().map(|b| (b.index, b.channels)).collect::<Vec<_>>());
        }
    }

    #[test]
    fn full_history_is_an_independent_owned_window() {
        unsafe {
            let host = Host::new();
            set_visible(host.hwnd, true).unwrap();
            let hwnd = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            assert!(!hwnd.is_null());
            assert_eq!(GetWindow(hwnd, GW_OWNER), host.hwnd);
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD, 0,
                "the full history must remain a separate owned window");
        }
    }

    fn style_visible(hwnd: HWND, id: i32) -> bool {
        unsafe { GetWindowLongW(GetDlgItem(hwnd,id),GWL_STYLE) as u32 & WS_VISIBLE != 0 }
    }
    #[test]
    fn embedded_history_does_not_replace_main_panel_controls() {
        unsafe {
            let host = Host::new();
            super::panel::create(host.hwnd);
            set_inline_visible(host.hwnd,true).unwrap();
            assert!(is_inline_visible(host.hwnd));
            assert!(GetPropW(host.hwnd,wide(PROP).as_ptr()).is_null());
            let persistent_control = if crate::READ_ONLY { super::ID_EXIT } else { super::panel::ID_SAVE };
            assert!(style_visible(host.hwnd,persistent_control),
                "embedding history must leave the main controls visible");
            set_inline_visible(host.hwnd,false).unwrap();
            assert!(!is_inline_visible(host.hwnd));
            assert!(style_visible(host.hwnd,persistent_control));
            super::panel::destroy(host.hwnd);
        }
    }

    struct Canvas { dc: HDC, bitmap: HBITMAP, old: HGDIOBJ }
    impl Canvas {
        unsafe fn new(width: i32, height: i32) -> Self {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            assert!(!bitmap.is_null());
            let old = SelectObject(dc, bitmap);
            Self { dc, bitmap, old }
        }
        unsafe fn pixels(&self, rect: RECT) -> Vec<u32> {
            (rect.top..rect.bottom).flat_map(|y| (rect.left..rect.right)
                .map(move |x| GetPixel(self.dc, x, y))).collect()
        }
    }
    impl Drop for Canvas {
        fn drop(&mut self) { unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        } }
    }
    #[test]
    fn embedded_plots_stay_inside_compact_area_and_color_both_axis_endpoints() {
        unsafe {
            let host = Host::new();
            host.state.history.lock().unwrap().record(Instant::now(), 60, 85);
            set_inline_visible(host.hwnd, true).unwrap();
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(752, 738);
            FillRect(canvas.dc, &RECT { left: 0, top: 0, right: 752, bottom: 738 }, assets.background);
            paint_inline(host.hwnd, canvas.dc, assets.fonts[1], assets.background);
            for rect in [
                RECT { left: 0, top: 0, right: 752, bottom: 248 },
                RECT { left: 0, top: 420, right: 752, bottom: 738 },
            ] {
                assert!(canvas.pixels(rect).iter().all(|pixel| *pixel == BG),
                    "inline history must not paint over the controls or footer");
            }
            for (top, bottom) in [(252, 270), (300, 318), (340, 358), (388, 406)] {
                let pixels = canvas.pixels(RECT { left: 20, top, right: 84, bottom });
                assert!(pixels.contains(&super::theme::ACCENT),
                    "each compact plot needs visible colored maximum and minimum labels");
            }
        }
    }

    #[test]
    fn compact_history_draws_a_clear_divider_between_cpu_and_gpu_plots() {
        unsafe {
            let host = Host::new();
            host.state.history.lock().unwrap().record(Instant::now(), 60, 85);
            set_inline_visible(host.hwnd, true).unwrap();
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(752, 738);
            FillRect(canvas.dc, &RECT { left: 0, top: 0, right: 752, bottom: 738 }, assets.background);
            paint_inline(host.hwnd, canvas.dc, assets.fonts[1], assets.background);
            assert_eq!(GetPixel(canvas.dc, 24, scale(332, 96)), super::theme::EDGE);
            assert_eq!(GetPixel(canvas.dc, 24, scale(332, 96) - 1), BG);
            assert_eq!(GetPixel(canvas.dc, 24, compact_plot_rect(96, 0).bottom), BG);
            assert_eq!(GetPixel(canvas.dc, 24, compact_plot_rect(96, 1).top), BG);
        }
    }

    #[test]
    fn compact_labels_fit_their_gutters_and_stacked_rows_at_supported_dpis() {
        unsafe {
            let at = Instant::now();
            let mut history = History::new();
            history.record(at, 125, 1);
            let view = history.view(at, true);
            for dpi in [96, 120, 144, 192] {
                let assets = Assets::new(dpi).unwrap();
                let canvas = Canvas::new(scale(752, dpi), scale(738, dpi));
                let bounds = inline_bounds(dpi);
                let old = SelectObject(canvas.dc, assets.fonts[1]);
                let mut face = [0u16; 64];
                let length = GetTextFaceW(canvas.dc, face.len() as i32, face.as_mut_ptr());
                assert_eq!(String::from_utf16_lossy(&face[..length.saturating_sub(1) as usize]), "Share Tech Mono");
                for channel in 0..2 {
                    let plot = compact_plot_rect(dpi, channel);
                    let axis = temperature_axis(&view, channel);
                    for (value, y) in [(axis.min, plot.bottom), (axis.max, plot.top)] {
                        let label = RECT { left: scale(20, dpi), right: plot.left-scale(8, dpi),
                            top: y-scale(8, dpi), bottom: y+scale(10, dpi) };
                        assert!(label.top >= bounds.top && label.bottom <= bounds.bottom);
                        let text = wide(&format!("{value:.1} °C", value = value as f64));
                        let mut measured = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                        DrawTextW(canvas.dc, text.as_ptr(), text.len() as i32-1, &mut measured,
                            DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE);
                        assert!(measured.right <= label.right-label.left && measured.bottom <= label.bottom-label.top,
                            "temperature label clips at dpi {dpi}");
                    }
                    let mut metrics: TEXTMETRICW = std::mem::zeroed();
                    assert_ne!(GetTextMetricsW(canvas.dc, &mut metrics), 0);
                    assert!(plot.bottom-plot.top >= metrics.tmHeight*3,
                        "channel name must fit between the maximum and minimum labels at dpi {dpi}");
                    assert!(plot.bottom+scale(23, dpi) <= bounds.bottom);
                    if channel == 0 {
                        assert!(plot.bottom+scale(23, dpi) < compact_plot_rect(dpi, 1).top-scale(8, dpi));
                    }
                }
                SelectObject(canvas.dc, old);
            }
        }
    }

    #[test]
    fn embedded_axis_endpoints_do_not_jump_when_a_new_extreme_arrives() {
        unsafe {
            let host = Host::new();
            let at = Instant::now();
            host.state.history.lock().unwrap().record(at, 60, 85);
            set_inline_visible(host.hwnd, true).unwrap();
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(752, 738);
            let client = RECT { left: 0, top: 0, right: 752, bottom: 738 };
            let max_label = RECT { left: 20, top: 252, right: 84, bottom: 270 };
            FillRect(canvas.dc, &client, assets.background);
            paint_inline(host.hwnd, canvas.dc, assets.fonts[1], assets.background);
            let before = canvas.pixels(max_label);
            host.state.history.lock().unwrap().record(at + Duration::from_millis(1), 95, 85);
            refresh_inline(host.hwnd);
            FillRect(canvas.dc, &client, assets.background);
            paint_inline(host.hwnd, canvas.dc, assets.fonts[1], assets.background);
            assert!(canvas.pixels(max_label) == before,
                "the visible maximum must start at the old bound, not jump straight to its target");
            assert_ne!(KillTimer(host.hwnd, 42), 0,
                "an axis transition must schedule animation frames on the main HWND");
        }
    }
    #[test]
    fn full_history_schedules_its_own_axis_animation_without_changing_samples() {
        unsafe {
            let host = Host::new();
            let at = Instant::now();
            host.state.history.lock().unwrap().record(at, 60, 85);
            set_visible(host.hwnd, true).unwrap();
            let hwnd = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            assert_eq!(KillTimer(hwnd, 42), 0, "a settled chart should not have a frame timer");
            host.state.history.lock().unwrap().record(at + Duration::from_millis(1), 95, 85);
            SendMessageW(hwnd, WM_TIMER, TIMER, 0);
            assert_ne!(KillTimer(hwnd, 42), 0, "the full chart must animate independently of the inline chart");
            assert!(!is_inline_visible(host.hwnd));
            let history = host.state.history.lock().unwrap();
            assert_eq!(history.buckets.len(), 1);
            assert_eq!(history.buckets[0].channels[0].unwrap(), Candle { open: 60, high: 95, low: 60, close: 95 });
        }
    }

    #[test]
    fn axis_animation_interpolates_retargets_continuously_and_preserves_twenty_degree_span() {
        let at = Instant::now();
        let mut motion = AxisMotion::new(TemperatureAxis { min: 50, max: 70, step: 5 }, at);
        motion.retarget(TemperatureAxis { min: 70, max: 110, step: 10 }, at);
        assert_eq!(motion.sample(at).min, 50.0);
        assert_eq!(motion.sample(at).max, 70.0);
        let halfway = at + ANIMATION_DURATION/2;
        let middle = motion.sample(halfway);
        assert_eq!((middle.min, middle.max), (60.0, 90.0));
        assert!(motion.active(halfway));
        motion.retarget(TemperatureAxis { min: 0, max: 20, step: 5 }, halfway);
        let retargeted = motion.sample(halfway);
        assert_eq!((retargeted.min, retargeted.max), (middle.min, middle.max));
        for millis in 0..=350 {
            let axis = motion.sample(halfway + Duration::from_millis(millis));
            assert!(axis.max-axis.min >= 20.0);
            assert!(axis.min >= 0.0 && axis.max <= 125.0);
        }
        let finished = halfway + ANIMATION_DURATION;
        assert!(!motion.active(finished));
        assert_eq!((motion.sample(finished).min, motion.sample(finished).max), (0.0, 20.0));
        motion.retarget(TemperatureAxis { min: 0, max: 20, step: 5 }, finished);
        assert!(!motion.active(finished), "unchanged targets must not restart the frame timer");
    }
    #[test]
    fn animation_ticks_use_only_the_published_view_and_stop_when_settled() {
        unsafe {
            let host = Host::new();
            let at = Instant::now();
            host.state.history.lock().unwrap().record(at, 60, 85);
            set_inline_visible(host.hwnd, true).unwrap();
            set_visible(host.hwnd, true).unwrap();
            let full = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            host.state.history.lock().unwrap().record(at + Duration::from_millis(1), 95, 85);
            refresh_inline(host.hwnd);
            SendMessageW(full, WM_TIMER, TIMER, 0);
            let inline = inline_chart(host.hwnd);
            let original_view = (*inline).view.status.clone();
            let published_at = (*inline).view.now;
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(752, 738);
            {
                let _busy = host.state.history.lock().unwrap();
                animate_inline(host.hwnd);
                paint_inline(host.hwnd, canvas.dc, assets.fonts[1], assets.background);
                SendMessageW(full, WM_TIMER, ANIMATION_TIMER, 0);
                UpdateWindow(full);
                assert_eq!((*inline).view.status, original_view);
                assert_eq!((*inline).view.now, published_at);
                assert!((*state(full)).chart.view.cache_available);
            }
            for axis in &mut (*inline).axes { axis.started = Instant::now()-ANIMATION_DURATION; }
            for axis in &mut (*state(full)).chart.axes { axis.started = Instant::now()-ANIMATION_DURATION; }
            animate_inline(host.hwnd);
            SendMessageW(full, WM_TIMER, ANIMATION_TIMER, 0);
            assert_eq!(KillTimer(host.hwnd, ANIMATION_TIMER), 0);
            assert_eq!(KillTimer(full, ANIMATION_TIMER), 0);
            assert_ne!(KillTimer(full, TIMER), 0, "the independent sample refresh must stay alive");
            SendMessageW(full, WM_CLOSE, 0, 0);
            assert!(is_inline_visible(host.hwnd), "closing full history must not remove embedded plots");
            set_visible(host.hwnd, true).unwrap();
            set_inline_visible(host.hwnd, false).unwrap();
            assert!(is_visible(host.hwnd), "removing inline history must not close full history");
            assert_eq!(KillTimer(host.hwnd, ANIMATION_TIMER), 0);
        }
    }
    #[test]
    fn animated_axis_endpoint_labels_match_the_current_fractional_geometry() {
        unsafe {
            let at = Instant::now();
            let mut history = History::new();
            history.record(at, 60, 85);
            let mut chart = Chart::new(history.view(at, true));
            history.record(at + Duration::from_millis(1), 95, 85);
            chart.update(history.view(at + Duration::from_millis(1), true));
            let axes = chart.displayed(at + Duration::from_millis(176));
            assert_eq!(axes[0].max, 85.0);
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(752, 738);
            let reference = Canvas::new(752, 738);
            let client = RECT { left: 0, top: 0, right: 752, bottom: 738 };
            let label = RECT { left: 20, top: 252, right: 84, bottom: 270 };
            FillRect(canvas.dc, &client, assets.background);
            FillRect(reference.dc, &client, assets.background);
            draw_history(canvas.dc, client, 96, &chart.view, assets.fonts[1], assets.background, true, axes);
            let old = SelectObject(reference.dc, assets.fonts[1]);
            SetBkMode(reference.dc, TRANSPARENT as i32);
            SetTextColor(reference.dc, ACCENT);
            draw_text(reference.dc, "85.0 °C", label, DT_RIGHT | DT_VCENTER);
            assert!(canvas.pixels(label) == reference.pixels(label),
                "colored endpoint text must show the live bound, not the 100 °C target");
            SelectObject(reference.dc, old);
        }
    }

    #[test]
    fn full_plot_endpoint_labels_show_the_same_live_bounds_as_the_embedded_plot() {
        unsafe {
            let at = Instant::now();
            let mut history = History::new();
            history.record(at, 60, 85);
            let mut chart = Chart::new(history.view(at, true));
            history.record(at + Duration::from_millis(1), 95, 85);
            chart.update(history.view(at + Duration::from_millis(1), true));
            let axes = chart.displayed(at + Duration::from_millis(176));
            let assets = Assets::new(96).unwrap();
            let canvas = Canvas::new(760, 540);
            let reference = Canvas::new(760, 540);
            let client = RECT { left: 0, top: 0, right: 760, bottom: 540 };
            let plot = plot_rect(client, 96, 0);
            let label = RECT { left: 4, right: plot.left-8, top: plot.top-8, bottom: plot.top+10 };
            FillRect(canvas.dc, &client, assets.background);
            FillRect(reference.dc, &client, assets.background);
            draw_history(canvas.dc, client, 96, &chart.view, assets.fonts[1], assets.background, false, axes);
            let old = SelectObject(reference.dc, assets.fonts[1]);
            SetBkMode(reference.dc, TRANSPARENT as i32);
            SetTextColor(reference.dc, ACCENT);
            draw_text(reference.dc, "85.0 °C", label, DT_RIGHT | DT_VCENTER);
            assert!(canvas.pixels(label).contains(&ACCENT));
            assert!(canvas.pixels(label) == reference.pixels(label),
                "the full chart must label the live 85 °C bound, not its 100 °C target");
            SelectObject(reference.dc, old);
        }
    }

    #[test]
    fn native_setup_failure_cleans_timer_property_and_gdi_then_allows_retry() {
        unsafe {
            let host = Host::new();
            assert_eq!(set_visible(std::ptr::null_mut(), true).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            FAIL_SETUP.with(|fail| fail.set(true));
            let error = set_visible(host.hwnd, true).expect_err("setup failure seam not reached");
            assert_eq!(error.raw_os_error(), Some(5));
            assert!(GetPropW(host.hwnd, wide(PROP).as_ptr()).is_null());
            let [hwnd, bg, a, b] = FAILED_HANDLES.with(|h| h.replace([0; 4]));
            assert_ne!(hwnd, 0);
            assert_eq!(IsWindow(hwnd as HWND), 0);
            assert_eq!(KillTimer(hwnd as HWND, TIMER), 0);
            for object in [bg, a, b] { assert!(!object_exists(object as HGDIOBJ)); }
            set_visible(host.hwnd, true).unwrap();
            let hwnd = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            let old = (*state(hwnd)).assets.fonts;
            change_dpi(hwnd, 192);
            assert_eq!((*state(hwnd)).dpi, 192);
            for font in old { assert!(!object_exists(font)); }
            let fonts = (*state(hwnd)).assets.fonts;
            let bg = (*state(hwnd)).assets.background;
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
            for font in fonts { assert!(!object_exists(font)); }
            assert!(!object_exists(bg));
            assert!(GetPropW(host.hwnd, wide(PROP).as_ptr()).is_null());
            assert!(!is_visible(host.hwnd));
        }
    }
    #[test]
    fn native_window_uses_cached_history_without_activation_or_capture_and_closes() {
        unsafe {
            let host = Host::new();
            let foreground = GetForegroundWindow();
            let capture = GetCapture();
            set_visible(host.hwnd, true).unwrap();
            let hwnd = GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND;
            assert!(!hwnd.is_null(), "History window was not created");
            assert!(is_visible(host.hwnd));
            assert_eq!(GetForegroundWindow(), foreground);
            assert_eq!(GetCapture(), capture);
            assert_eq!(window_text(hwnd), "Temperature history");
            assert!(window_text(GetDlgItem(hwnd, LABEL_STATE)).contains("Offline"));
            assert!(window_text(GetDlgItem(hwnd, LABEL_CPU)).contains("no valid candles"));
            host.state.running.store(true, Ordering::SeqCst);
            host.state.telemetry_ready.store(true, Ordering::SeqCst);
            host.state.history.lock().unwrap().record(Instant::now(), 63, 0);
            SendMessageW(hwnd, WM_TIMER, TIMER, 0);
            assert!(window_text(GetDlgItem(hwnd, LABEL_CPU)).contains("O 63"));
            assert!(window_text(GetDlgItem(hwnd, LABEL_GPU)).contains("no valid candles"));
            {
                let _busy = host.state.history.lock().unwrap();
                SendMessageW(hwnd, WM_TIMER, TIMER, 0);
                assert!(window_text(GetDlgItem(hwnd, LABEL_STATE)).contains("cache unavailable"));
            }
            set_visible(host.hwnd, true).unwrap();
            assert_eq!(GetPropW(host.hwnd, wide(PROP).as_ptr()) as HWND, hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
            UpdateWindow(hwnd);
            SendMessageW(hwnd, WM_KEYDOWN, 27, 0);
            assert_eq!(IsWindow(hwnd), 0);
            assert!(!is_visible(host.hwnd));
            assert!(GetPropW(host.hwnd, wide(PROP).as_ptr()).is_null());
            assert_eq!(KillTimer(hwnd, TIMER), 0);
            set_visible(host.hwnd, true).unwrap();
            assert!(is_visible(host.hwnd));
            set_visible(host.hwnd, false).unwrap();
            destroy(host.hwnd);
        }
    }
    #[test]
    fn view_distinguishes_empty_receiving_stale_and_offline_without_invented_values() {
        let at = Instant::now();
        let mut h = History::new();
        let empty = h.view(at, true);
        assert!(empty.status.contains("Collecting"));
        assert_eq!(empty.rows, ["CPU — no valid candles", "GPU — no valid candles"]);
        assert!(empty.buckets.is_empty());
        h.record(at, 60, 0);
        let receiving = h.view(at + Duration::from_secs(1), true);
        assert_eq!(receiving.status, "Receiving samples");
        for seconds in [0, 2, 4] {
            assert_eq!(h.view(at + Duration::from_secs(seconds), true).status, "Receiving samples",
                "fresh history status must not expose an elapsed-second counter");
        }
        assert_eq!(receiving.rows[0], "CPU — latest retained candle: O 60  H 60  L 60  C 60 °C");
        assert_eq!(receiving.rows[1], "GPU — no valid candles");
        for seconds in [5, 6, 299] {
            assert_eq!(h.view(at + Duration::from_secs(seconds), true).status, "No recent samples",
                "stale history must remain distinct without an elapsed-second counter");
        }
        assert!(h.view(at + Duration::from_secs(7), false).status.contains("Offline"));
        h.disconnect(at + Duration::from_secs(8));
        assert!(h.view(at + Duration::from_secs(9), true).status.contains("Offline"));
        let expired = h.view(at + Duration::from_secs(301), false);
        assert!(expired.buckets.is_empty());
        assert!(!expired.rows[0].contains("60"));
    }
    #[test]
    fn out_of_order_events_cannot_rewrite_close_or_resurrect_expired_samples() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.record(at + Duration::from_secs(4), 80, 90);
        h.record(at + Duration::from_secs(1), 20, 30);
        assert_eq!(h.buckets[0].channels[0].unwrap().close, 80);
        h.disconnect(at + Duration::from_secs(600));
        h.record(at + Duration::from_secs(2), 60, 70);
        assert!(h.buckets.is_empty());
    }
    #[test]
    fn retention_is_sixty_real_time_slots_even_during_a_long_disconnect() {
        let at = Instant::now();
        let mut h = History::new();
        for second in 0..7200 {
            h.record(at + Duration::from_secs(second), 60, 70);
            assert!(h.buckets.len() <= 60, "unbounded at second {second}");
        }
        assert_eq!(h.buckets.front().unwrap().index, 1380);
        h.prune(at + Duration::from_secs(7500));
        assert!(h.buckets.is_empty());
        h.record(at + Duration::from_secs(9000), 80, 85);
        assert_eq!(h.buckets.len(), 1);
        h.disconnect(at + Duration::from_secs(9400));
        assert!(h.buckets.is_empty(), "disconnect must expire old storage too");
    }
    #[test]
    fn disconnect_discards_interrupted_bucket_and_reconnect_never_merges() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.record(at + Duration::from_secs(5), 80, 90);
        h.disconnect(at + Duration::from_secs(6));
        h.record(at + Duration::from_secs(7), 50, 55);
        assert_eq!(h.buckets[0].channels[0].unwrap().open, 60);
        assert_eq!(h.buckets[1].channels, [None; 2]);
        h.record(at + Duration::from_secs(20), 65, 75);
        assert_eq!(h.buckets.back().unwrap().index, 4);
        assert_eq!(h.buckets.len(), 3, "no buckets fabricated across missing time");
        assert_eq!(h.buckets.back().unwrap().channels[0].unwrap().open, 65);
    }
    #[test]
    fn disconnect_at_bucket_boundary_discards_the_next_slot_before_reconnect() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.disconnect(at + Duration::from_secs(5));
        h.record(at + Duration::from_secs(6), 80, 90);
        assert_eq!(h.buckets.len(), 2);
        assert_eq!(h.buckets[0].channels[0].unwrap().close, 60);
        assert_eq!(h.buckets[1].channels, [None; 2], "the interrupted boundary slot stays a gap");
        h.record(at + Duration::from_secs(10), 65, 75);
        assert_eq!(h.buckets.len(), 3);
        assert_eq!(h.buckets[2].channels[0].unwrap().open, 65);
        assert_eq!(h.buckets[2].channels[1].unwrap().open, 75);
    }
    #[test]
    fn invalid_samples_omit_only_the_affected_channel_and_do_not_bridge_asleep() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.record(at + Duration::from_secs(1), 61, 0);
        h.record(at + Duration::from_secs(2), 62, 71);
        assert_eq!(h.buckets[0].channels[0].unwrap().close, 62);
        assert_eq!(h.buckets[0].channels[1], None, "interrupted bucket must be omitted");
        h.record(at + Duration::from_secs(5), 255, 72);
        assert_eq!(h.buckets[1].channels[0], None);
        assert_eq!(h.buckets[1].channels[1].unwrap().close, 72);
        for value in [0, 126, 254, 255] {
            let mut h = History::new();
            h.record(at, value, value);
            assert!(h.buckets.iter().all(|b| b.channels == [None; 2]));
        }
    }
    #[test]
    fn observed_samples_form_independent_ohlc_in_five_second_buckets() {
        let at = Instant::now();
        let mut h = History::new();
        h.record(at, 60, 70);
        h.record(at + Duration::from_secs(1), 80, 65);
        h.record(at + Duration::from_secs(4), 50, 75);
        h.record(at + Duration::from_secs(5), 62, 72);
        assert_eq!(h.buckets.len(), 2);
        assert_eq!(h.buckets[0].channels, [Some(Candle {open:60, high:80, low:50, close:50}), Some(Candle {open:70, high:75, low:65, close:75})]);
        assert_eq!(h.buckets[1].index, 1);
    }
}
