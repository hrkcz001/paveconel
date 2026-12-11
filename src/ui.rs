//! Tray icon + control window - the client half of paveconel.
//!
//! This process never touches the EC. It talks to the `paveconel` Windows service over a
//! named pipe ([`crate::ipc`]), which owns the EC and runs the control loop. A background
//! poller follows both the service state and the live telemetry.
//!
//! The tray icon is present **exactly while the service is running**: it is added when the
//! service is detected running and removed when it is not, so the icon means "the service
//! works" and its absence means it does not.
//!
//! The icon itself is one of three pre-rendered emoji (snowflake / steam / fire), picked
//! from the hottest sensor; see [`crate::icons`].

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::cell::Cell;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, ShellExecuteW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;

use crate::icons::{self, Band};
use crate::ipc::{IpcClient, Snapshot};
use crate::service::{self, SvcState};

#[path = "ui_panel.rs"]
mod panel;
#[path = "ui_theme.rs"]
mod theme;
#[path = "ui_widgets.rs"]
mod widgets;
#[path = "ui_chrome.rs"]
mod chrome;
#[path = "ui_overlay.rs"]
mod overlay;
#[path = "ui_history.rs"]
#[allow(unused_imports)] // Also compiled against an isolated host by the history tests.
mod history;
#[path = "ui_probe.rs"]
mod probe;

const CLASS_NAME: &str = "paveconel_main";
const WINDOW_TITLE: &str = "paveconel";
const TRAY_UID: u32 = 1;
const WM_TRAY: u32 = WM_APP + 1;
const TIMER_REFRESH: usize = 1;

/// Tray click notifications in `NOTIFYICON_VERSION_4`: the event arrives in the low word of
/// `lParam` (the high word carries the icon id), and a left click is `NIN_SELECT`
/// (`WM_USER`), not `WM_LBUTTONUP`.
const NIN_SELECT: u32 = 0x0400;

// Control IDs.
const ID_CPU: i32 = 101;
const ID_GPU: i32 = 102;
const ID_RPM: i32 = 103;
const ID_DUTY: i32 = 104;
const ID_MODE: i32 = 105;
const ID_CURVE: i32 = 201;
const ID_AUTO: i32 = 202;
const ID_EXIT: i32 = 203;
const ID_REG_LBL: i32 = 301;
const ID_REG_EDIT: i32 = 302;
const ID_VAL_EDIT: i32 = 303;
const ID_READ: i32 = 304;
const ID_WRITE: i32 = 305;
const ID_RESULT: i32 = 306;
const ID_FN_LBL: i32 = 404;
const ID_FN_EDIT: i32 = 401;
const ID_APPLY: i32 = 402;
const ID_FN_CUR: i32 = 403;
const ID_UNIFY: i32 = 501;
const ID_OVERLAY: i32 = 502;
const ID_KILL_SVC: i32 = 204;

// Menu command IDs.
const CMD_CURVE: usize = 1001;
const CMD_AUTO: usize = 1002;
const CMD_SHOW: usize = 1003;
const CMD_EXIT: usize = 1004;

// Shell_NotifyIcon / button bits kept explicit locally.
const NOTIFYICON_VERSION_4: u32 = 4;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;

static ICON_PRESENT: AtomicBool = AtomicBool::new(false);
static ICON_VERSION4: AtomicBool = AtomicBool::new(false);
/// Which emoji is currently installed, so the shell is only poked on a band change.
/// `0xFF` means "nothing installed yet".
static ICON_BAND: AtomicU8 = AtomicU8::new(0xFF);

#[cfg(test)]
thread_local! {
    static REFRESH_DEPTH: Cell<usize> = const { Cell::new(0) };
    static REFRESH_MAX_DEPTH: Cell<usize> = const { Cell::new(0) };
    static REFRESH_CALLS: Cell<usize> = const { Cell::new(0) };
    static REFRESH_EXCESS: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
struct RefreshProbe;

#[cfg(test)]
impl RefreshProbe {
    fn enter() -> Option<Self> {
        let mut allowed = true;
        REFRESH_DEPTH.with(|depth| {
            let next = depth.get() + 1;
            if next > 64 {
                allowed = false;
                REFRESH_EXCESS.with(|excess| excess.set(true));
            } else {
                depth.set(next);
                REFRESH_MAX_DEPTH.with(|max| max.set(max.get().max(next)));
            }
        });
        allowed.then_some(Self)
    }

    fn reset() {
        REFRESH_DEPTH.with(|v| v.set(0));
        REFRESH_MAX_DEPTH.with(|v| v.set(0));
        REFRESH_CALLS.with(|v| v.set(0));
        REFRESH_EXCESS.with(|v| v.set(false));
    }

    fn max_depth() -> usize {
        REFRESH_MAX_DEPTH.with(Cell::get)
    }

    fn excess() -> bool {
        REFRESH_EXCESS.with(Cell::get)
    }

    fn calls() -> usize {
        REFRESH_CALLS.with(Cell::get)
    }
}

#[cfg(test)]
impl Drop for RefreshProbe {
    fn drop(&mut self) {
        REFRESH_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Client-side state: the last telemetry snapshot plus the service state.
pub struct AppState {
    pub read_only: bool,
    pub snapshot: Mutex<Snapshot>,
    history: Mutex<history::History>,
    pub running: AtomicBool,
    pub telemetry_ready: AtomicBool,
    // Monotonic cache existence is independent of freshness and timestamp locking.
    snapshot_received: AtomicBool,
    // Presentation-only grace: STATUS freshness and history remain independent.
    missed_polls: AtomicU8,
    last_status_received: Mutex<Option<std::time::Instant>>,
    pub svc: AtomicU8,
    pub client: Mutex<Option<IpcClient>>,
    ramp_rate: Mutex<Result<f64, String>>,
    ramp_initialized: AtomicBool,
    editor_ramp: Mutex<Option<String>>,
    editor_curve: Mutex<Option<String>>,
}

impl AppState {
    pub fn new() -> Self {
        AppState {
            read_only: crate::READ_ONLY,
            snapshot: Mutex::new(Snapshot::default()),
            history: Mutex::new(history::History::new()),
            running: AtomicBool::new(false),
            telemetry_ready: AtomicBool::new(false),
            snapshot_received: AtomicBool::new(false),
            missed_polls: AtomicU8::new(2),
            last_status_received: Mutex::new(None),
            svc: AtomicU8::new(SvcState::Pending as u8),
            client: Mutex::new(None),
            ramp_rate: Mutex::new(Err("waiting for service support".into())),
            ramp_initialized: AtomicBool::new(false),
            editor_ramp: Mutex::new(None),
            editor_curve: Mutex::new(None),
        }
    }

    fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }

    fn svc_state(&self) -> SvcState {
        SvcState::from_u8(self.svc.load(Ordering::SeqCst))
    }

    fn display_available(&self) -> bool {
        self.running.load(Ordering::SeqCst)
            && (self.telemetry_ready.load(Ordering::SeqCst)
                || (self.missed_polls.load(Ordering::SeqCst) == 1
                    && self.last_status_received.try_lock().ok().is_some_and(|last|
                        last.is_some_and(|at| at.elapsed() < Duration::from_secs(3)))))
    }

    fn has_snapshot(&self) -> bool {
        self.snapshot_received.load(Ordering::SeqCst)
            || self.telemetry_ready.load(Ordering::SeqCst)
    }

    fn actions_available(&self) -> bool {
        self.running.load(Ordering::SeqCst) && self.telemetry_ready.load(Ordering::SeqCst)
    }

    fn holding_display(&self) -> bool {
        self.display_available() && !self.telemetry_ready.load(Ordering::SeqCst)
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

fn poll_control_settings(state: &AppState, observer_build: bool,
    request: impl FnOnce() -> std::io::Result<f64>) {
    if control_commands_read_only(state.read_only, observer_build) { return; }
    let result = request().map_err(|error| error.to_string());
    *state.ramp_rate.lock().unwrap() = result;
}

fn poll_settings_until_available(checked: bool, state: &AppState, observer_build: bool,
    request: impl FnOnce() -> std::io::Result<f64>) -> bool {
    if checked || control_commands_read_only(state.read_only, observer_build) { return true; }
    poll_control_settings(state, observer_build, request);
    state.ramp_rate.lock().unwrap().is_ok()
}

// Only the poller's successful STATUS reply is Some; never sample UI refresh/readback.
fn update_telemetry(app: &AppState, snapshot: Option<Snapshot>) {
    if let Some(snapshot) = snapshot {
        if !crate::READ_ONLY && !app.read_only {
            app.history.lock().unwrap().record(std::time::Instant::now(), snapshot.cpu_temp, snapshot.gpu_temp);
        }
        *app.snapshot.lock().unwrap() = snapshot;
        app.snapshot_received.store(true, Ordering::SeqCst);
        *app.last_status_received.lock().unwrap() = Some(std::time::Instant::now());
        app.missed_polls.store(0, Ordering::SeqCst);
        app.telemetry_ready.store(true, Ordering::SeqCst);
    } else {
        // The poller is the only writer; saturate so long outages never wrap to grace.
        let misses = app.missed_polls.load(Ordering::SeqCst);
        app.missed_polls.store(if app.running.load(Ordering::SeqCst) {
            misses.saturating_add(1).min(2)
        } else { 2 }, Ordering::SeqCst);
        app.telemetry_ready.store(false, Ordering::SeqCst);
        if !crate::READ_ONLY && !app.read_only {
            app.history.lock().unwrap().disconnect(std::time::Instant::now());
        }
    }
}

/// Follow the service: poll its state and pull live telemetry while it runs.
fn poll_loop(app: Arc<AppState>) {
    let mut settings_checked = false;
    loop {
        let st = service::query_state();
        app.svc.store(st as u8, Ordering::SeqCst);
        let running = st == SvcState::Running;
        app.running.store(running, Ordering::SeqCst);

        let mut guard = app.client.lock().unwrap();
        if running {
            if guard.is_none() {
                *guard = IpcClient::connect().ok();
                settings_checked = false;
            }
            if let Some(c) = guard.as_ref() {
                match c.status() {
                    Ok(s) => {
                        update_telemetry(&app, Some(s));
                        settings_checked = poll_settings_until_available(settings_checked, &app, crate::READ_ONLY,
                            || c.settings().map(|settings| settings.ramp_down_percent_per_second));
                    }
                    Err(_) => {
                        update_telemetry(&app, None);
                        settings_checked = false;
                        *guard = None;
                    }
                }
            } else {
                update_telemetry(&app, None);
            }
        } else {
            update_telemetry(&app, None);
            *app.ramp_rate.lock().unwrap() = Err("waiting for service support".into());
            settings_checked = false;
            *guard = None;
        }
        drop(guard);

        std::thread::sleep(Duration::from_millis(1000));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type AppPtr = *const Arc<AppState>;

unsafe fn app(hwnd: HWND) -> Option<&'static AppState> {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as AppPtr;
    if p.is_null() {
        None
    } else {
        Some(&*(p))
    }
}

fn set_label(hwnd: HWND, id: i32, text: &str) {
    let control = unsafe { GetDlgItem(hwnd, id) };
    if control != 0 as HWND {
        if get_text(hwnd, id) != text {
            let w = wide(text);
            unsafe { SetWindowTextW(control, w.as_ptr()) };
        }
    }
}

fn get_text(hwnd: HWND, id: i32) -> String {
    let control = unsafe { GetDlgItem(hwnd, id) };
    if control == 0 as HWND {
        return String::new();
    }
    let length = unsafe { GetWindowTextLengthW(control) };
    if length <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; length as usize + 1];
    let n = unsafe { GetWindowTextW(control, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn parse_hex_u8(s: &str) -> Option<u8> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u8::from_str_radix(t, 16).ok()
}

fn parse_ramp_rate(text: &str) -> Option<f64> {
    if text.chars().any(char::is_control) { return None; }
    let value = text.trim().parse::<f64>().ok()?;
    (value.is_finite() && (0.0..=300.0).contains(&value) && value == (value * 100.0).round() / 100.0).then_some(value)
}

fn svc_label(state: SvcState) -> &'static str {
    match state {
        SvcState::Running => "running",
        SvcState::Stopped => "stopped",
        SvcState::Failed => "FAILED - recovery required",
        SvcState::NotInstalled => "not installed",
        SvcState::Pending => "starting/stopping",
    }
}

fn duty_label(duty: u8) -> String {
    if duty <= 100 { format!("{duty}%") } else { "--".into() }
}

fn requested_duty_label(mode: u8, duty: u8) -> String {
    if mode == 0 || duty == u8::MAX {
        "--".into()
    } else {
        duty_label(duty)
    }
}

fn sync_autostart(hwnd: HWND, state: &AppState) {
    let child = unsafe { GetDlgItem(hwnd,panel::ID_AUTOSTART) };
    if child.is_null() || crate::READ_ONLY || state.read_only { return; }
    let actual = crate::startup::enabled();
    unsafe {
        EnableWindow(child,actual.is_ok() as i32);
        SendMessageW(child,BM_SETCHECK,if actual.unwrap_or(false) {BST_CHECKED} else {BST_UNCHECKED},0);
    }
}

fn refresh(hwnd: HWND, state: &AppState) {
    #[cfg(test)]
    let _refresh_probe = match RefreshProbe::enter() {
        Some(probe) => probe,
        None => return,
    };
    #[cfg(test)]
    REFRESH_CALLS.with(|calls| calls.set(calls.get() + 1));
    sync_autostart(hwnd,state);
    if !crate::READ_ONLY && !state.read_only { unsafe {
        if !history::is_inline_visible(hwnd) {history::set_inline_visible(hwnd,true).ok();}
        panel::select(hwnd,panel::ID_HISTORY,history::is_visible(hwnd));
        history::refresh_inline(hwnd);
    } }
    unsafe {probe::sync(hwnd);}
    let running = state.running.load(Ordering::SeqCst);
    let svc = state.svc_state();
    let connected = state.display_available();
    let cached = state.has_snapshot().then(|| state.snapshot());
    let last_control_on = cached.as_ref().is_some_and(|snapshot| snapshot.mode == 1);
    let actionable = state.actions_available();
    let control_on = actionable && last_control_on;
    let ramp = state.ramp_rate.lock().unwrap().clone();
    let can_save = actionable && !control_commands_read_only(state.read_only, crate::READ_ONLY && !cfg!(test))
        && ramp.is_ok();
    for id in [panel::ID_RAMP_RATE, panel::ID_RAMP_APPLY, panel::ID_SAVE] {
        unsafe { EnableWindow(GetDlgItem(hwnd, id), can_save as i32); }
    }
    // Keep decorative STATIC labels enabled: Win32 otherwise paints disabled static
    // text with a system color instead of the application's muted instrument palette.
    for id in [ID_UNIFY, ID_FN_EDIT, ID_APPLY, ID_FN_CUR, panel::ID_RAMP_DIAL] {
        unsafe { EnableWindow(GetDlgItem(hwnd,id),((control_on || (crate::READ_ONLY && id==ID_FN_CUR && connected)) &&
            (id != panel::ID_RAMP_DIAL || ramp.is_ok())) as i32); }
    }
    unsafe {
        EnableWindow(GetDlgItem(hwnd,panel::ID_CONTROL),actionable as i32);
        let switch = GetDlgItem(hwnd,panel::ID_CONTROL);
        let previous = SendMessageW(switch,BM_GETCHECK,0,0) as usize == BST_CHECKED;
        SendMessageW(switch,BM_SETCHECK,if last_control_on {BST_CHECKED} else {BST_UNCHECKED},0);
        if previous != last_control_on {
            for id in [711,714,715,ID_FN_LBL,panel::ID_RAMP_HINT] {
                let child = GetDlgItem(hwnd,id);
                if !child.is_null() {
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(child,std::ptr::null(),1);
                }
            }
        }
    }
    set_label(hwnd,panel::ID_CONTROL,if last_control_on {"&On"} else {"&Off"});
    if !actionable { unsafe {
        // Input was disabled on the first miss. Grace expiry/another miss does not
        // change WS_DISABLED again, so explicitly repaint the retained presentation.
        for id in [ID_CPU, ID_GPU, panel::ID_CONTROL, ID_UNIFY, ID_FN_EDIT,
            ID_FN_CUR, ID_APPLY, panel::ID_SAVE, panel::ID_RAMP_DIAL] {
            let child = GetDlgItem(hwnd, id);
            if !child.is_null() {
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(child, std::ptr::null(), 0);
            }
        }
    } }
    if !connected {
        // Disconnect invalidates freshness, not the editor's applied-value baseline.
        // Keep that baseline so reconnect can distinguish untouched text from a draft.
        set_label(hwnd, panel::ID_RAMP_HINT, "Offline");
    } else if let Err(reason) = &ramp {
        set_label(hwnd, panel::ID_RAMP_HINT, &format!("Unavailable · {reason}"));
    } else if let Ok(rate) = ramp {
        let text = rate.to_string();
        let draft = get_text(hwnd, panel::ID_RAMP_RATE);
        let replace = {
            let mut previous = state.editor_ramp.lock().unwrap();
            let replace = !state.ramp_initialized.swap(true, Ordering::SeqCst)
                || previous.as_ref().is_some_and(|old| draft == *old);
            *previous = Some(text.clone());
            replace
        };
        if replace {
            set_label(hwnd, panel::ID_RAMP_RATE, &text);
        }
        let hint = if rate == 0.0 { "Down: instant".into() }
            else { format!("Down: {rate} pp/s · up: instant") };
        set_label(hwnd, panel::ID_RAMP_HINT, &hint);
    }
    if connected {
        let text = get_text(hwnd, panel::ID_RAMP_RATE);
        let value = parse_ramp_rate(&text).unwrap_or_else(|| ramp.as_ref().copied().unwrap_or(0.0));
        let label=widgets::dial_label(value);
        set_label(hwnd, panel::ID_RAMP_DIAL, &format!("Ramp-down rate: {label}{}", if value == 0.0 { "" } else { " pp/s" }));
    }
    for id in [ID_CURVE, ID_AUTO, ID_REG_EDIT, ID_VAL_EDIT, ID_READ, ID_WRITE] {
        unsafe { EnableWindow(GetDlgItem(hwnd, id), actionable as i32); }
    }
    unsafe { EnableWindow(GetDlgItem(hwnd, ID_KILL_SVC),
        (svc != SvcState::Failed && svc != SvcState::Pending) as i32); }
    set_label(hwnd, ID_KILL_SVC, if running { "S&top service" } else { "S&tart service" });
    if !connected {
        let service_status = match (running, cached.is_some()) {
            (true, true) => "IPC OFFLINE · LAST SAMPLE",
            (false, true) => "SERVICE OFFLINE · LAST SAMPLE",
            (true, false) => "IPC OFFLINE",
            (false, false) => "SERVICE OFFLINE",
        };
        set_label(hwnd, panel::ID_SERVICE, service_status);
        if let Some(t) = cached.as_ref() {
            set_label(hwnd, ID_CPU, &format!("{} °C", t.cpu_temp));
            set_label(hwnd, ID_GPU, &if t.gpu_temp == 0 { "Asleep".to_owned() }
                else { format!("{} °C", t.gpu_temp) });
            set_label(hwnd, ID_RPM, &format!("{} rpm", t.cpu_rpm));
            set_label(hwnd, panel::ID_GPU_RPM, &format!("{} rpm", t.gpu_rpm));
            set_label(hwnd, ID_DUTY, &requested_duty_label(t.mode, t.cpu_set));
            set_label(hwnd, panel::ID_GPU_DUTY, &requested_duty_label(t.mode, t.gpu_set));
            set_label(hwnd, panel::ID_CPU_EC, &duty_label(t.cpu_duty));
            set_label(hwnd, panel::ID_GPU_EC, &duty_label(t.gpu_duty));
            set_label(hwnd, ID_MODE, &format!("{} · LAST SAMPLE",
                if t.unify { "Linked fans" } else { "Separate fans" }));
            set_label(hwnd, ID_FN_CUR, &t.curve);
            panel::select(hwnd, ID_CURVE, t.mode == 1);
            panel::select(hwnd, ID_AUTO, t.mode == 0);
            unsafe { SendMessageW(GetDlgItem(hwnd, ID_UNIFY), BM_SETCHECK,
                if t.unify { BST_CHECKED } else { BST_UNCHECKED }, 0); }
        } else {
            set_label(hwnd, ID_MODE, &format!("{} · waiting", svc_label(svc)));
            for id in [ID_CPU, ID_GPU, ID_RPM, ID_DUTY, panel::ID_GPU_RPM, panel::ID_GPU_DUTY,
                panel::ID_CPU_EC, panel::ID_GPU_EC] {
                set_label(hwnd, id, "--");
            }
            set_label(hwnd, ID_FN_CUR, "Unavailable");
            panel::select(hwnd, ID_CURVE, false);
            panel::select(hwnd, ID_AUTO, false);
        }
        return;
    }
    let t = state.snapshot();
    set_label(hwnd, panel::ID_SERVICE, if state.holding_display() { "HOLDING LAST SAMPLE" } else { "RUNNING" });
    set_label(hwnd, ID_CPU, &format!("{} °C", t.cpu_temp));
    set_label(hwnd, ID_GPU, &if t.gpu_temp == 0 { "Asleep".to_owned() }
        else { format!("{} °C", t.gpu_temp) });
    set_label(hwnd, ID_RPM, &format!("{} rpm", t.cpu_rpm));
    set_label(hwnd, panel::ID_GPU_RPM, &format!("{} rpm", t.gpu_rpm));
    set_label(hwnd, ID_DUTY, &requested_duty_label(t.mode, t.cpu_set));
    set_label(hwnd, panel::ID_GPU_DUTY, &requested_duty_label(t.mode, t.gpu_set));
    set_label(hwnd, panel::ID_CPU_EC, &duty_label(t.cpu_duty));
    set_label(hwnd, panel::ID_GPU_EC, &duty_label(t.gpu_duty));
    let fans = if t.unify { "Linked fans" } else { "Separate fans" };
    set_label(hwnd, ID_MODE, fans);
    // Active service readback is separate from the editable draft in both clients.
    set_label(hwnd, ID_FN_CUR, &t.curve);
    if !crate::READ_ONLY {
        let draft = get_text(hwnd, ID_FN_EDIT);
        let replace = {
            let mut previous = state.editor_curve.lock().unwrap();
            let replace = previous.as_ref().map_or(draft.is_empty(), |old| draft == *old);
            *previous = Some(t.curve.clone());
            replace
        };
        if replace { set_label(hwnd, ID_FN_EDIT, &t.curve); }
    }
    panel::select(hwnd, ID_CURVE, t.mode == 1);
    panel::select(hwnd, ID_AUTO, t.mode == 0);
    unsafe { SendMessageW(GetDlgItem(hwnd, ID_UNIFY), BM_SETCHECK,
        if t.unify { BST_CHECKED } else { BST_UNCHECKED }, 0); }
}

/// Which emoji the hottest sensor currently calls for.
fn current_band(state: &AppState) -> Band {
    if !state.display_available() {
        return Band::Cold;
    }
    let t = state.snapshot();
    Band::for_temps(t.cpu_temp, t.gpu_temp)
}

fn base_tray_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    data.uCallbackMessage = WM_TRAY;
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.hIcon = icon;
    data
}

fn set_tip(data: &mut NOTIFYICONDATAW, text: &str) {
    let t = wide(text);
    let n = t.len().min(127);
    data.szTip[..n].copy_from_slice(&t[..n]);
    for slot in data.szTip[n..].iter_mut() {
        *slot = 0;
    }
}

/// Add or remove the tray icon so that its presence tracks the service.
fn sync_tray_icon(hwnd: HWND, state: &AppState) {
    let running = state.running.load(Ordering::SeqCst);
    let present = ICON_PRESENT.load(Ordering::SeqCst);
    if running && !present {
        let band = current_band(state);
        let mut data = base_tray_data(hwnd, icons::icon(band));
        set_tip(&mut data, "paveconel - service running");
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if added == 0 {
            eprintln!(
                "paveconel: Shell_NotifyIcon NIM_ADD failed (win32 error {})",
                unsafe { GetLastError() }
            );
            return;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        ICON_VERSION4.store(unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } != 0, Ordering::SeqCst);
        ICON_BAND.store(band as u8, Ordering::SeqCst);
        ICON_PRESENT.store(true, Ordering::SeqCst);
    } else if !running && present {
        let data = base_tray_data(hwnd, std::ptr::null_mut());
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        ICON_BAND.store(0xFF, Ordering::SeqCst);
        ICON_PRESENT.store(false, Ordering::SeqCst);
        ICON_VERSION4.store(false, Ordering::SeqCst);
    }
}

/// Refresh the hover tooltip, switching the emoji when the temperature band changes.
fn update_tray_tooltip(hwnd: HWND, state: &AppState) {
    if !ICON_PRESENT.load(Ordering::SeqCst) {
        return;
    }
    if !state.display_available() {
        let mut data = base_tray_data(hwnd, icons::icon(Band::Cold));
        set_tip(&mut data, "paveconel - telemetry unavailable; check the service");
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        ICON_BAND.store(Band::Cold as u8, Ordering::SeqCst);
        return;
    }
    let t = state.snapshot();
    let gpu = if t.gpu_temp == 0 {
        "GPU --".to_string()
    } else {
        format!("GPU {} C", t.gpu_temp)
    };
    let text = format!(
        "CPU {} C | {} | fans {} / {} rpm",
        t.cpu_temp, gpu, t.cpu_rpm, t.gpu_rpm
    );
    // Re-apply the emoji only when the band changes; a plain tooltip refresh leaves the
    // icon alone (no NIF_ICON) so the shell is not asked to reload it every second.
    let band = current_band(state);
    let changed = ICON_BAND.load(Ordering::SeqCst) != band as u8;
    let mut data = base_tray_data(
        hwnd,
        if changed { icons::icon(band) } else { std::ptr::null_mut() },
    );
    if !changed {
        data.uFlags &= !NIF_ICON;
    }
    set_tip(&mut data, &text);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    if changed {
        ICON_BAND.store(band as u8, Ordering::SeqCst);
    }
}

fn tray_overlay_event(event: u32, version4: bool) -> bool {
    if version4 { event == WM_CONTEXTMENU } else { event == WM_RBUTTONUP }
}

/// Start the service through the SCM.
///
/// The tray is not elevated, so a plain `sc start` would be refused; ShellExecute with the
/// "runas" verb lets Windows decide whether to prompt.
fn start_service_elevated() -> bool {
    let verb = wide("runas");
    let file = wide("sc.exe");
    let args = wide(&format!("start {}", service::SERVICE_NAME));
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            args.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    rc as isize > 32
}

fn client_command<T>(state: &AppState, request: impl FnOnce(&IpcClient) -> std::io::Result<T>) -> std::io::Result<T> {
    let guard = state.client.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => std::io::Error::new(std::io::ErrorKind::WouldBlock,
            "service connection busy; retry after polling completes"),
        std::sync::TryLockError::Poisoned(_) => std::io::Error::other("service connection state unavailable"),
    })?;
    // Check after acquiring the poller's lock, so a missed poll cannot publish
    // between a successful freshness check and the command's transport access.
    if !state.actions_available() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotConnected,
            "fresh telemetry unavailable; wait for reconnection"));
    }
    match guard.as_ref() {
        Some(client) => request(client),
        None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected,
            "not connected to the service")),
    }
}

fn plain_status_message(message: &str) -> String {
    message.replace(" · ", ". ").replace('·', ".").replace('→', "->").replace('—', "-")
}

fn set_result_label(hwnd: HWND, message: &str) {
    let plain = plain_status_message(message);
    set_label(hwnd, ID_RESULT, &plain);
}

fn report_command_result(hwnd: HWND, action: &str, result: std::io::Result<String>) {
    let message = match result {
        Ok(message) => message,
        Err(error) => format!("{action} failed: {error}"),
    };
    set_result_label(hwnd, &message);
}

fn register_write_message(reg: u8, val: u8, result: std::io::Result<Option<u8>>) -> String {
    match result {
        Ok(Some(v)) => format!("wrote 0x{val:02X} → 0x{reg:02X}; read 0x{v:02X}"),
        Ok(None) => format!("Write 0x{reg:02X} failed: no register value"),
        Err(error) => format!("Write 0x{reg:02X} failed: {error}"),
    }
}

const fn control_commands_read_only(runtime_read_only: bool, observer_build: bool) -> bool {
    runtime_read_only || observer_build
}

fn handle_command(hwnd: HWND, cmd: usize) {
    // The Save button is the explicit consent; no secondary confirmation window.
    handle_command_with_review(hwnd, cmd, |_| Ok(true));
}

fn save_settings_with_review(state: &AppState, review: impl FnOnce(&str) -> std::io::Result<bool>) -> std::io::Result<String> {
    // Snapshot and commit are separate guarded operations. Polling may continue
    // between them; reject a changed connection or server revision.
    let (connection, revision, text) = client_command(state, |client| {
        let (revision, text) = client.settings_save_review()?;
        Ok((client.connection_id(), revision, text))
    })?;
    if !review(&text)? { return Ok("Save cancelled · defaults unchanged.".into()); }
    client_command(state, |client| {
        if client.connection_id() != connection {
            return Err(std::io::Error::other("connection changed before save; click Save settings to try again"));
        }
        client.save_settings_v1(revision).map_err(|error| std::io::Error::new(error.kind(), format!(
            "{error}; disk may already contain the captured snapshot; click Save settings to try again")))
    })?;
    Ok("Settings saved.".into())
}

fn handle_command_with_review(hwnd: HWND, cmd: usize, review: impl FnOnce(&str) -> std::io::Result<bool>) {
    let Some(state) = (unsafe { app(hwnd) }) else {
        return;
    };
    let id = cmd as i32;
    // Only unit-test fixtures may opt into full-client failure paths in the observer.
    // Every non-test build enforces the crate policy even if AppState is forged.
    let read_only = control_commands_read_only(state.read_only, crate::READ_ONLY && !cfg!(test));
    if read_only && (matches!(cmd, CMD_CURVE | CMD_AUTO)
        || matches!(id, ID_CURVE | ID_AUTO | panel::ID_CONTROL | ID_APPLY | ID_UNIFY
            | ID_READ | ID_WRITE | ID_KILL_SVC | panel::ID_RAMP_APPLY | panel::ID_SAVE | panel::ID_AUTOSTART)) {
        set_result_label(hwnd, "Read-only.");
        return;
    }
    let unify_checked = || unsafe {
        SendMessageW(GetDlgItem(hwnd, ID_UNIFY), BM_GETCHECK, 0, 0) as usize == BST_CHECKED
    };

    match cmd {
        _ if id == panel::ID_AUTOSTART => {
            let enabled = unsafe { SendMessageW(GetDlgItem(hwnd,id),BM_GETCHECK,0,0) as usize == BST_CHECKED };
            let result = crate::startup::set_enabled(enabled);
            sync_autostart(hwnd,state);
            report_command_result(hwnd,"Autostart",result.map(|_| if enabled {
                "Autostart on.".into()
            } else { "Autostart off.".into() }));
        }
        CMD_SHOW => unsafe {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        },
        CMD_EXIT => unsafe {
            DestroyWindow(hwnd);
        },
        CMD_CURVE | CMD_AUTO => {
            let result = client_command(state, |c| c.set_mode(cmd == CMD_CURVE));
            report_command_result(hwnd, "Mode", result.map(|_| "Mode updated".into()));
        }
        _ if id == ID_CURVE || id == ID_AUTO => {
            let result = client_command(state, |c| c.set_mode(id == ID_CURVE));
            report_command_result(hwnd, "Mode", result.map(|_| "Mode updated".into()));
        }
        _ if id == panel::ID_CONTROL => {
            let on=unsafe {SendMessageW(GetDlgItem(hwnd,panel::ID_CONTROL),BM_GETCHECK,0,0)!=0};
            let result=client_command(state,|c| {
                c.set_mode(on)?;
                let actual=c.status()?;
                if (actual.mode==1)!=on {
                    return Err(std::io::Error::other("service mode readback does not match the switch"));
                }
                Ok(actual)
            });
            if let Ok(actual)=&result { *state.snapshot.lock().unwrap()=actual.clone(); }
            report_command_result(hwnd,"Mode",result.map(|_|if on {
                "Curve requested; not verified".into()
            } else {"EC auto requested; not verified".into()}));
            unsafe {windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd,std::ptr::null(),0);}
        }
        _ if id == ID_EXIT => unsafe {
            DestroyWindow(hwnd);
        },
        _ if id == ID_OVERLAY => unsafe {
            let visible = SendMessageW(GetDlgItem(hwnd, ID_OVERLAY), BM_GETCHECK, 0, 0) as usize == BST_CHECKED;
            if let Err(error) = overlay::set_visible(hwnd, visible) {
                SendMessageW(GetDlgItem(hwnd, ID_OVERLAY), BM_SETCHECK, BST_UNCHECKED, 0);
                report_command_result(hwnd, "Overlay", Err(error));
            }
        },
        _ if id == panel::ID_VIEW_MAIN && !crate::READ_ONLY && !state.read_only => unsafe {
            if let Err(error)=history::set_inline_visible(hwnd,true) {
                report_command_result(hwnd,"Main",Err(error));
            }
        },
        _ if id == panel::ID_PROBE && !crate::READ_ONLY && !state.read_only => unsafe {
            if let Err(error)=probe::open(hwnd) {report_command_result(hwnd,"EC probe",Err(error));}
        },
        _ if id == panel::ID_HISTORY && !crate::READ_ONLY && !state.read_only => unsafe {
            if let Err(error)=history::set_visible(hwnd,true) {
                report_command_result(hwnd,"History",Err(error));
            }
        },
        _ if id == ID_KILL_SVC => {
            if state.svc_state() == SvcState::Failed {
                set_result_label(hwnd, "EC fault: recovery/reboot required; restart blocked");
                return;
            }
            if state.running.load(Ordering::SeqCst) {
                // The service stops itself through the SCM; the tray only asks.
                let result = client_command(state, |c| c.stop_service());
                report_command_result(hwnd, "Stop service", result.map(|_|
                    "Stopping · exit policy applies".into()));
            } else {
                let started = start_service_elevated();
                set_label(
                    hwnd,
                    ID_RESULT,
                    if started {
                        "Starting service"
                    } else {
                        "Service start failed"
                    },
                );
            }
        },
        _ if id == ID_APPLY => {
            let f = get_text(hwnd, ID_FN_EDIT);
            if f.trim().is_empty() {
                set_result_label(hwnd, "Curve is empty.");
            } else {
                let result = client_command(state, |c| {
                    c.set_curve(&f)?;
                    let actual = c.status()?;
                    if actual.curve.trim() != f.trim() {
                        return Err(std::io::Error::other("service readback does not match the requested curve"));
                    }
                    Ok(actual)
                });
                if let Ok(actual) = &result {
                    *state.snapshot.lock().unwrap() = actual.clone();
                }
                report_command_result(hwnd, "Apply curve", result.map(|_| "Curve accepted".into()));
            }
        }
        _ if id == ID_UNIFY => {
            let on = unify_checked();
            let result = client_command(state, |c| c.set_unify(on));
            report_command_result(hwnd, "Fan link", result.map(|_| "Fan link updated".into()));
        }
        _ if id == panel::ID_RAMP_APPLY => {
            let Some(rate) = parse_ramp_rate(&get_text(hwnd, panel::ID_RAMP_RATE)) else {
                set_result_label(hwnd, "Use 0 to 300 pp/s, max 2 decimals; 0 = instant.");
                return;
            };
            let result = client_command(state, |c| {
                c.set_ramp_rate(rate)?;
                let actual = c.settings()?.ramp_down_percent_per_second;
                if actual != rate {
                    return Err(std::io::Error::other("service readback does not match the requested ramp-down"));
                }
                Ok(actual)
            });
            if let Ok(actual) = &result {
                *state.ramp_rate.lock().unwrap() = Ok(*actual);
            }
            report_command_result(hwnd, "Ramp-down", result.map(|_| "Ramp-down accepted · not saved.".into()));
        }
        _ if id == panel::ID_SAVE => {
            let draft = get_text(hwnd, ID_FN_EDIT);
            if !draft.trim().is_empty() && draft.trim() != state.snapshot().curve.trim() {
                set_result_label(hwnd, "Apply curve edits first.");
                return;
            }
            let applied = state.ramp_rate.lock().unwrap().clone();
            match applied {
                Ok(rate) if parse_ramp_rate(&get_text(hwnd, panel::ID_RAMP_RATE)) == Some(rate) => {}
                Ok(_) => {
                    set_result_label(hwnd, "Apply ramp rate first.");
                    return;
                }
                Err(reason) => {
                    report_command_result(hwnd, "Save settings", Err(std::io::Error::other(
                        format!("settings unavailable: {reason}"))));
                    return;
                }
            }
            report_command_result(hwnd, "Save settings", save_settings_with_review(state, review));
        }
        _ if id == ID_READ => {
            if let Some(reg) = parse_hex_u8(&get_text(hwnd, ID_REG_EDIT)) {
                let result = client_command(state, |c| c.reg_read(reg)).and_then(|value|
                    value.ok_or_else(|| std::io::Error::other("service returned no register value")))
                    .map(|v| format!("0x{reg:02X} = 0x{v:02X} ({v})"));
                report_command_result(hwnd, &format!("Read 0x{reg:02X}"), result);
            } else {
                set_result_label(hwnd, "Register must be hex 00-FF.");
            }
        }
        _ if id == ID_WRITE => {
            let Some(reg) = parse_hex_u8(&get_text(hwnd, ID_REG_EDIT)) else {
                set_result_label(hwnd, "Register must be hex 00-FF.");
                return;
            };
            if let Some(val) = parse_hex_u8(&get_text(hwnd, ID_VAL_EDIT)) {
                let prompt = wide(&format!("Write 0x{val:02X} to EC register 0x{reg:02X}?\n\nThis changes hardware state. Only continue if you know this register's function."));
                if unsafe { MessageBoxW(hwnd, prompt.as_ptr(), wide("Confirm EC write").as_ptr(),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) } != IDYES {
                    set_result_label(hwnd, "Write cancelled · not sent.");
                    return;
                }
                let result = client_command(state, |c| c.reg_write(reg, val));
                let msg = register_write_message(reg, val, result);
                set_result_label(hwnd, &msg);
            } else {
                set_result_label(hwnd, "Value must be hex 00-FF.");
            }
        }
        _ => {}
    }
    refresh(hwnd, state);
}

const VK_MENU_KEY: usize = 0x12;

unsafe fn keyboard_cue_message(hwnd: HWND, message: &MSG) {
    let focus_action = match message.message {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN | WM_NCXBUTTONDOWN => Some(UIS_SET),
        WM_KEYDOWN if matches!(message.wParam, 0x09 | 0x21..=0x28) => Some(UIS_CLEAR),
        // Mnemonics are keyboard navigation too; a bare Alt only controls access-key cues.
        WM_SYSKEYDOWN if message.wParam != VK_MENU_KEY => Some(UIS_CLEAR),
        _ => None,
    };
    if let Some(action) = focus_action {
        SendMessageW(hwnd, WM_CHANGEUISTATE,
            (action | (UISF_HIDEFOCUS << 16)) as usize, 0);
    }
    if message.wParam != VK_MENU_KEY {
        return;
    }
    let action = match message.message {
        WM_SYSKEYDOWN => UIS_CLEAR,
        WM_SYSKEYUP => UIS_SET,
        _ => return,
    };
    SendMessageW(
        hwnd,
        WM_CHANGEUISTATE,
        (action | (UISF_HIDEACCEL << 16)) as usize,
        0,
    );
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => chrome::calculate_client(hwnd, wparam, lparam),
        WM_NCHITTEST => chrome::hit_test(hwnd, lparam, false),
        WM_NCACTIVATE => { windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd, std::ptr::null(), 0); 1 }
        WM_CREATE => {
            panel::create(hwnd);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icons::taskbar_icon(true) as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icons::taskbar_icon(false) as LPARAM);
            SendMessageW(hwnd, WM_CHANGEUISTATE, (UIS_SET | (UISF_HIDEACCEL | UISF_HIDEFOCUS) << 16) as usize, 0);
            0
        }
        WM_PAINT => { panel::paint(hwnd); 0 }
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            panel::colors(hwnd, msg, wparam as _, lparam as HWND)
        }
        WM_DRAWITEM => {
            panel::button(&*(lparam as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT));
            1
        }
        WM_DPICHANGED => {
            let r = &*(lparam as *const windows_sys::Win32::Foundation::RECT);
            panel::dpi_changed(hwnd, (wparam & 0xFFFF) as u32);
            SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right-r.left,
                r.bottom-r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            0
        }
        WM_TIMER => {
            if wparam == history::ANIMATION_TIMER {
                history::animate_inline(hwnd);
                return 0;
            }
            if let Some(state) = app(hwnd) {
                refresh(hwnd, state);
                sync_tray_icon(hwnd, state);
                update_tray_tooltip(hwnd, state);
            }
            0
        }
        WM_COMMAND => {
            // Menu commands and BN_CLICKED both have a zero notification code.
            // EN_CHANGE/EN_UPDATE and other edit notifications must not repaint the
            // whole window: active expressions can be longer than the old 255-char
            // scratch buffer, which otherwise re-entered refresh indefinitely.
            if (wparam >> 16) == 0 && !chrome::command(hwnd, wparam & 0xFFFF) {
                handle_command(hwnd, wparam & 0xFFFF);
            }
            0
        }
        WM_TRAY => {
            // v4 packs the icon id into the high word, so the event is the LOWORD only -
            // and a left click arrives as NIN_SELECT, never WM_LBUTTONUP.
            let event = (lparam as u32) & 0xFFFF;
            match event {
                NIN_SELECT | WM_LBUTTONUP => unsafe {
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                },
                _ if tray_overlay_event(event, ICON_VERSION4.load(Ordering::SeqCst)) => {
                    let visible = !overlay::is_visible(hwnd);
                    SendMessageW(GetDlgItem(hwnd, ID_OVERLAY), BM_SETCHECK,
                        if visible { BST_CHECKED } else { BST_UNCHECKED }, 0);
                    handle_command(hwnd, ID_OVERLAY as usize);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            // Closing the window hides it to the tray; the tray app exits via "Exit tray".
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_DESTROY => {
            probe::destroy(hwnd);
            if !crate::READ_ONLY {
                let _ = history::set_inline_visible(hwnd, false);
                history::destroy(hwnd);
            }
            overlay::destroy(hwnd);
            panel::destroy(hwnd);
            if ICON_PRESENT.swap(false, Ordering::SeqCst) {
                let data = base_tray_data(hwnd, std::ptr::null_mut());
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            }
            icons::destroy();
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
#[allow(unused_imports)] // The full binary owns the service-backed integration fixture.
pub(crate) use command_failure_tests::{exercise_ramp_save, exercise_curve_save, exercise_reviewed_save, exercise_native_save, exercise_autostart, exercise_fractional_inputs};

#[cfg(test)]
mod command_failure_tests {
    use super::*;

    // Hidden, ordinary controls only: no poller, IPC connection, service or EC access.
    struct CommandWindow {
        hwnd: HWND,
        state: Box<Arc<AppState>>,
    }

    impl CommandWindow {
        fn new() -> Self {
            // Exercise full-client error handling even when shared by observer tests.
            let mut inner = AppState::new();
            inner.read_only = false;
            let state = Box::new(Arc::new(inner));
            state.running.store(true, Ordering::SeqCst);
            state.telemetry_ready.store(true, Ordering::SeqCst);
            state.svc.store(SvcState::Running as u8, Ordering::SeqCst);
            state.snapshot.lock().unwrap().cpu_temp = 61;
            let hwnd = unsafe {
                unsafe extern "system" fn command_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                    if msg == WM_COMMAND { wndproc(hwnd,msg,w,l) } else { DefWindowProcW(hwnd,msg,w,l) }
                }
                let class=wide("paveconel_command_fixture");
                RegisterClassW(&WNDCLASSW { lpfnWndProc:Some(command_proc),
                    hInstance:GetModuleHandleW(std::ptr::null()), lpszClassName:class.as_ptr(), ..std::mem::zeroed() });
                CreateWindowExW(0, class.as_ptr(), wide("command-test").as_ptr(),
                    WS_OVERLAPPED, 0, 0, 100, 100, std::ptr::null_mut(),
                    std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null())
            };
            assert!(!hwnd.is_null());
            for id in [ID_CPU, ID_DUTY, ID_MODE, panel::ID_SERVICE, panel::ID_GPU_DUTY,
                panel::ID_CPU_EC, panel::ID_GPU_EC, ID_FN_CUR,
                ID_RESULT, ID_REG_EDIT, ID_VAL_EDIT, ID_READ, ID_WRITE, ID_FN_EDIT, ID_APPLY,
                ID_CURVE, ID_AUTO, ID_UNIFY, panel::ID_CONTROL, panel::ID_RAMP_RATE, panel::ID_RAMP_DIAL, panel::ID_RAMP_HINT,
                panel::ID_RAMP_APPLY, panel::ID_SAVE, panel::ID_AUTOSTART] {
                let child = unsafe {
                    CreateWindowExW(0, wide(if matches!(id,panel::ID_RAMP_DIAL|panel::ID_CONTROL|panel::ID_AUTOSTART) { "BUTTON" } else { "STATIC" }).as_ptr(),
                        wide("").as_ptr(), WS_CHILD | if id == panel::ID_RAMP_DIAL { BS_OWNERDRAW as u32 }
                            else if matches!(id,panel::ID_CONTROL|panel::ID_AUTOSTART) {BS_AUTOCHECKBOX as u32} else {0},
                        0, 0, 10, 10, hwnd, id as usize as HMENU,
                        GetModuleHandleW(std::ptr::null()), std::ptr::null())
                };
                assert!(!child.is_null());
                if id == panel::ID_RAMP_DIAL { unsafe { widgets::install(child); } }
            }
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize); }
            set_label(hwnd, ID_REG_EDIT, "5A");
            set_label(hwnd, ID_FN_EDIT, "");
            refresh(hwnd, &state);
            Self { hwnd, state }
        }
    }

    impl Drop for CommandWindow {
        fn drop(&mut self) {
            unsafe {
                probe::destroy(self.hwnd);
                if !crate::READ_ONLY { history::destroy(self.hwnd); }
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    #[allow(dead_code)] // The full-client startup module owns this integration test.
    pub(crate) fn exercise_autostart() -> (bool, bool, bool, String, String) {
        let window = CommandWindow::new();
        window.state.telemetry_ready.store(false,Ordering::SeqCst);
        window.state.running.store(false,Ordering::SeqCst);
        let child = unsafe {GetDlgItem(window.hwnd,panel::ID_AUTOSTART)};
        refresh(window.hwnd,&window.state);
        let actionable = unsafe {windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(child) != 0};
        // Startup is a local user preference, independent of polling and its lock.
        let _busy = window.state.client.lock().unwrap();
        unsafe { SendMessageW(child,BM_SETCHECK,BST_CHECKED,0); }
        handle_command(window.hwnd,panel::ID_AUTOSTART as usize);
        let on = crate::startup::enabled().unwrap();
        let on_result = get_text(window.hwnd,ID_RESULT);
        unsafe { SendMessageW(child,BM_SETCHECK,BST_UNCHECKED,0); }
        handle_command(window.hwnd,panel::ID_AUTOSTART as usize);
        let off = crate::startup::enabled().unwrap();
        (on,off,actionable,on_result,get_text(window.hwnd,ID_RESULT))
    }

    // No connect/poller: the caller supplies an isolated, already-connected fixture.
    #[allow(dead_code)]
    pub(crate) fn exercise_native_save(client: IpcClient) -> String {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(client.settings().unwrap().ramp_down_percent_per_second);
        *window.state.snapshot.lock().unwrap() = client.status().unwrap();
        *window.state.client.lock().unwrap() = Some(client);
        set_label(window.hwnd, ID_FN_EDIT, "");
        refresh(window.hwnd, &window.state);
        handle_command(window.hwnd, panel::ID_SAVE as usize);
        get_text(window.hwnd, ID_RESULT)
    }

    #[allow(dead_code)]
    pub(crate) fn exercise_reviewed_save(client: IpcClient,
        review: impl FnOnce(&str, &AppState) -> std::io::Result<bool>) -> String {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(client.settings().unwrap().ramp_down_percent_per_second);
        *window.state.snapshot.lock().unwrap() = client.status().unwrap();
        *window.state.client.lock().unwrap() = Some(client);
        set_label(window.hwnd, ID_FN_EDIT, "");
        refresh(window.hwnd, &window.state);
        handle_command_with_review(window.hwnd, panel::ID_SAVE as usize, |text| review(text, &window.state));
        get_text(window.hwnd, ID_RESULT)
    }

    #[allow(dead_code)] // Compiled but deliberately not exercised by the STATUS-only bin.
    pub(crate) fn exercise_ramp_save(client: IpcClient, rate: f64, before_save: impl FnOnce()) -> (String, String) {
        let window = CommandWindow::new();
        let settings = client.settings().unwrap();
        *window.state.ramp_rate.lock().unwrap() = Ok(settings.ramp_down_percent_per_second);
        *window.state.snapshot.lock().unwrap() = client.status().unwrap();
        *window.state.client.lock().unwrap() = Some(client);
        set_label(window.hwnd, ID_FN_EDIT, "");
        refresh(window.hwnd, &window.state);
        set_label(window.hwnd, panel::ID_RAMP_RATE, &rate.to_string());
        unsafe { SendMessageW(window.hwnd, WM_COMMAND, panel::ID_RAMP_APPLY as usize, 0); }
        let ramp_result = get_text(window.hwnd, ID_RESULT);
        before_save();
        handle_command_with_review(window.hwnd, panel::ID_SAVE as usize, |_| Ok(true));
        let save_result = get_text(window.hwnd, ID_RESULT);
        (ramp_result, save_result)
    }

    #[allow(dead_code)]
    pub(crate) fn exercise_fractional_inputs(client: IpcClient, check: impl Fn(f64)) {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(client.settings().unwrap().ramp_down_percent_per_second);
        *window.state.snapshot.lock().unwrap() = client.status().unwrap();
        *window.state.client.lock().unwrap() = Some(client);
        refresh(window.hwnd, &window.state);
        let dial = unsafe { GetDlgItem(window.hwnd, panel::ID_RAMP_DIAL) };
        let verify = |expected| {
            assert_eq!(parse_ramp_rate(&get_text(window.hwnd, panel::ID_RAMP_RATE)), Some(expected));
            assert_eq!(*window.state.ramp_rate.lock().unwrap(), Ok(expected));
            check(expected);
        };
        verify(1.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x27, 0); }
        verify(1.09);
        for _ in 0..8 {
            unsafe { SendMessageW(dial, WM_MOUSEWHEEL, 15usize << 16, 0); }
        }
        verify(1.18);
        for _ in 0..8 {
            unsafe { SendMessageW(dial, WM_MOUSEWHEEL, (-15i16 as u16 as usize) << 16, 0); }
        }
        verify(1.09);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x23, 0); }
        verify(0.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x25, 0); }
        verify(50.0);
        // Increasing past the finite maximum enters the separate Unlim detent.
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x27, 0); }
        verify(0.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x25, 0); }
        verify(50.0);
        unsafe { SendMessageW(dial, WM_MOUSEWHEEL, 120usize << 16, 0); }
        verify(0.0);
        unsafe { SendMessageW(dial, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16, 0); }
        verify(50.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x21, 0); }
        verify(0.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x22, 0); }
        verify(50.0);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x24, 0); }
        verify(0.01);
        unsafe { SendMessageW(dial, WM_KEYDOWN, 0x25, 0); }
        verify(0.01);
        // Real pointer callbacks on the same 120 logical-pixel dial as production.
        unsafe {
            SetWindowPos(dial, std::ptr::null_mut(), 0, 0, 120, 120, SWP_NOZORDER | SWP_NOACTIVATE);
            SendMessageW(dial, WM_LBUTTONDOWN, 1, 10 | (60 << 16));
        }
        check(0.01); // drag is a draft until release
        unsafe { SendMessageW(dial, WM_LBUTTONUP, 0, 10 | (60 << 16)); }
        let pointer = widgets::dial_label(parse_ramp_rate(&get_text(window.hwnd, panel::ID_RAMP_RATE)).unwrap());
        assert_eq!(pointer, "2.14");
        verify(2.14);
        unsafe { SendMessageW(window.hwnd, WM_COMMAND, panel::ID_SAVE as usize, 0); }
        assert!(get_text(window.hwnd, ID_RESULT).contains("Settings saved"));
    }

    #[allow(dead_code)]
    pub(crate) fn exercise_curve_save(client: IpcClient, expression: &str) -> (String, String) {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(client.settings().unwrap().ramp_down_percent_per_second);
        *window.state.snapshot.lock().unwrap() = client.status().unwrap();
        *window.state.client.lock().unwrap() = Some(client);
        refresh(window.hwnd, &window.state);
        set_label(window.hwnd, ID_FN_EDIT, expression);
        handle_command(window.hwnd, ID_APPLY as usize);
        let curve_result = get_text(window.hwnd, ID_RESULT);
        handle_command_with_review(window.hwnd, panel::ID_SAVE as usize, |_| Ok(true));
        (curve_result, get_text(window.hwnd, ID_RESULT))
    }

    #[test]
    fn native_commands_and_refresh_refuse_a_busy_client_without_waiting_for_polling() {
        let window = CommandWindow::new();
        let state = window.state.as_ref().clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard = state.client.lock().unwrap();
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_millis(500));
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = std::time::Instant::now();
        handle_command(window.hwnd, ID_AUTO as usize);
        let elapsed = start.elapsed();
        let _ = release_tx.send(());
        worker.join().unwrap();
        assert!(elapsed < Duration::from_millis(250), "command waited on polling for {elapsed:?}");
        let result = get_text(window.hwnd, ID_RESULT);
        assert!(result.contains("busy"), "{result}");
    }

    #[test]
    fn ec_probe_command_opens_an_owned_window_and_routes_read_failures() {
        if crate::READ_ONLY {return;}
        let window=CommandWindow::new();
        handle_command(window.hwnd,panel::ID_PROBE as usize);
        unsafe {
            let probe=GetPropW(window.hwnd,wide("paveconel.probe.window").as_ptr()) as HWND;
            assert!(!probe.is_null(),"EC probe must open in its own window");
            assert_eq!(GetWindow(probe,GW_OWNER),window.hwnd);
            set_label(probe,ID_REG_EDIT,"5A");
            SendMessageW(probe,WM_COMMAND,ID_READ as usize,0);
            let result=get_text(probe,ID_RESULT);
            assert!(result.contains("Read 0x5A failed"),"{result}");
            assert!(result.contains("not connected"),"{result}");
            SendMessageW(probe,WM_CLOSE,0,0);
            assert_eq!(IsWindow(probe),0);
            assert!(GetPropW(window.hwnd,wide("paveconel.probe.window").as_ptr()).is_null());
        }
    }
    #[test]
    fn live_curve_populates_the_editor_without_overwriting_a_draft() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        set_label(window.hwnd, ID_FN_EDIT, "");
        {
            let mut snapshot = window.state.snapshot.lock().unwrap();
            snapshot.mode = 1;
            snapshot.curve = "T * 2".into();
        }
        window.state.running.store(true, Ordering::SeqCst);
        window.state.telemetry_ready.store(true, Ordering::SeqCst);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "T * 2");
        set_label(window.hwnd, ID_FN_EDIT, "T + 5");
        window.state.snapshot.lock().unwrap().curve = "T * 3".into();
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "T + 5", "poll replaced user's draft");
        set_label(window.hwnd, ID_FN_EDIT, "T * 3");
        refresh(window.hwnd, &window.state);
        window.state.snapshot.lock().unwrap().curve = "T * 4".into();
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "T * 4", "unchanged editor stopped tracking service");
        set_label(window.hwnd, ID_FN_EDIT, "");
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "", "poll replaced a deliberately cleared draft");
    }

    #[test]
    fn formula_editor_starts_empty_and_poll_fills_only_an_untouched_draft() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "");
        set_label(window.hwnd, ID_FN_EDIT, "T + 5");
        let mut snapshot = window.state.snapshot.lock().unwrap();
        snapshot.mode = 1;
        snapshot.curve = "T * 2".into();
        drop(snapshot);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "T + 5");
    }

    #[test]
    fn off_mode_disables_the_whole_control_block_but_not_its_switch() {
        let window=CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap()=Ok(20.0);
        for mode in [0,1] {
            window.state.snapshot.lock().unwrap().mode=mode;
            refresh(window.hwnd,&window.state);
            for id in [ID_UNIFY,ID_FN_EDIT,ID_APPLY,panel::ID_RAMP_DIAL] {
                assert_eq!(unsafe {windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(GetDlgItem(window.hwnd,id))!=0},
                    mode==1,"control {id} is not dimmed in Off mode");
            }
            assert_ne!(unsafe {windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(GetDlgItem(window.hwnd,panel::ID_CONTROL))},0);
            assert_eq!(unsafe {SendMessageW(GetDlgItem(window.hwnd,panel::ID_CONTROL),BM_GETCHECK,0,0)},mode as isize);
        }
    }
    #[test]
    fn failed_on_off_command_reconciles_the_switch_with_actual_mode() {
        let window=CommandWindow::new();
        unsafe {SendMessageW(GetDlgItem(window.hwnd,panel::ID_CONTROL),BM_SETCHECK,BST_CHECKED,0);}
        handle_command(window.hwnd,panel::ID_CONTROL as usize);
        assert!(get_text(window.hwnd,ID_RESULT).contains("Mode failed"));
        assert_eq!(unsafe {SendMessageW(GetDlgItem(window.hwnd,panel::ID_CONTROL),BM_GETCHECK,0,0)},0);
    }
    #[test]
    fn refresh_uses_short_mode_and_service_status() {
        let window = CommandWindow::new();
        {
            let mut snapshot = window.state.snapshot.lock().unwrap();
            snapshot.mode = 1;
            snapshot.unify = true;
        }
        *window.state.ramp_rate.lock().unwrap() = Ok(0.0);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_MODE), "Linked fans");
        assert_eq!(get_text(window.hwnd, panel::ID_SERVICE), "RUNNING");
    }

    #[test]
    fn history_refresh_keeps_inline_and_separate_window_states_independent() {
        if crate::READ_ONLY {return;}
        let window=CommandWindow::new();
        unsafe {
            let button=CreateWindowExW(0,wide("BUTTON").as_ptr(),wide("Full history").as_ptr(),
                WS_CHILD|BS_OWNERDRAW as u32,0,0,148,28,window.hwnd,panel::ID_HISTORY as usize as HMENU,
                GetModuleHandleW(std::ptr::null()),std::ptr::null());
            refresh(window.hwnd,&window.state);
            assert!(history::is_inline_visible(window.hwnd));
            assert!(!history::is_visible(window.hwnd));
            assert!(GetPropW(button,wide("paveconel.selected").as_ptr()).is_null());
            handle_command(window.hwnd,panel::ID_HISTORY as usize);
            assert!(history::is_visible(window.hwnd));
            assert!(history::is_inline_visible(window.hwnd));
            assert!(!GetPropW(button,wide("paveconel.selected").as_ptr()).is_null());
            // Reopening focuses/reuses the same full window, never hides the main view.
            let full=GetPropW(window.hwnd,wide("paveconel.history.window").as_ptr()) as HWND;
            handle_command(window.hwnd,panel::ID_HISTORY as usize);
            assert_eq!(GetPropW(window.hwnd,wide("paveconel.history.window").as_ptr()) as HWND,full);
            SendMessageW(full,WM_CLOSE,0,0);
            refresh(window.hwnd,&window.state);
            assert!(!history::is_visible(window.hwnd));
            assert!(history::is_inline_visible(window.hwnd));
            assert!(GetPropW(button,wide("paveconel.selected").as_ptr()).is_null());
        }
        assert!(window.state.client.lock().unwrap().is_none());
    }

    #[test]
    fn history_observer_commands_do_not_query_or_control_history() {
        let mut window = CommandWindow::new();
        Arc::get_mut(&mut window.state).unwrap().read_only = !crate::READ_ONLY;
        // Runtime read-only in the full client, forged writable state in the observer.
        let _history = window.state.history.lock().unwrap();
        let _client = window.state.client.lock().unwrap();
        handle_command(window.hwnd, panel::ID_HISTORY as usize);
        assert!(unsafe { GetPropW(window.hwnd, wide("paveconel.history.window").as_ptr()).is_null() });
        assert!(unsafe { GetDlgItem(window.hwnd, panel::ID_HISTORY).is_null() });
    }

    #[test]
    fn history_main_teardown_destroys_the_optional_window_before_userdata_release() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        unsafe {
            history::set_visible(window.hwnd, true).unwrap();
            let property = wide("paveconel.history.window");
            let history = GetPropW(window.hwnd, property.as_ptr()) as HWND;
            assert!(!history.is_null());
            // Exercise the real teardown branch, not automatic OS owner destruction.
            wndproc(window.hwnd, WM_DESTROY, 0, 0);
            assert_eq!(IsWindow(history), 0, "main teardown left History alive");
            assert!(GetPropW(window.hwnd, property.as_ptr()).is_null());
            assert!(app(window.hwnd).is_some(), "History must close while AppState is still valid");
            let mut message: MSG = std::mem::zeroed();
            PeekMessageW(&mut message, std::ptr::null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE);
        }
    }

    #[test]
    fn history_disconnect_breaks_the_current_candle_without_reusing_cached_snapshot() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        window.state.history.lock().unwrap().record(
            std::time::Instant::now() - Duration::from_secs(11), 57, 67);
        update_telemetry(&window.state, Some(Snapshot {
            cpu_temp: 63, gpu_temp: 71, ..Snapshot::default()
        }));
        update_telemetry(&window.state, None);
        assert!(!window.state.telemetry_ready.load(Ordering::SeqCst));
        assert_eq!(window.state.snapshot().cpu_temp, 63, "last snapshot remains cached, not sampled");
        // Even forged availability cannot make the disconnected history claim it is live.
        window.state.telemetry_ready.store(true, Ordering::SeqCst);
        unsafe {
            history::set_visible(window.hwnd, true).unwrap();
            let history = GetPropW(window.hwnd, wide("paveconel.history.window").as_ptr()) as HWND;
            let status = get_text(history, 811);
            assert!(status.contains("Offline"), "{status}");
            let cpu = get_text(history, 813);
            assert!(cpu.contains("O 57  H 57  L 57  C 57"), "{cpu}");
            let gpu = get_text(history, 814);
            assert!(gpu.contains("O 67  H 67  L 67  C 67"), "{gpu}");
            history::destroy(window.hwnd);
        }
    }

    #[test]
    fn active_curve_readback_recovers_after_offline_without_overwriting_a_draft() {
        let window = CommandWindow::new();
        window.state.running.store(false, Ordering::SeqCst);
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_CUR), "Unavailable");
        window.state.running.store(true, Ordering::SeqCst);
        set_label(window.hwnd, ID_FN_EDIT, "T + 7");
        update_telemetry(&window.state, Some(Snapshot { curve: "T + 5".into(),
            ..Snapshot::default() }));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_FN_CUR), "T + 5");
        if !crate::READ_ONLY { assert_eq!(get_text(window.hwnd, ID_FN_EDIT), "T + 7"); }
    }

    #[test]
    fn reconnect_timestamp_contention_never_forgets_the_last_sample() {
        let window = CommandWindow::new();
        update_telemetry(&window.state, Some(Snapshot {
            cpu_temp: 88, mode: 1, ..Snapshot::default()
        }));
        update_telemetry(&window.state, None);
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        let _publishing = window.state.last_status_received.lock().unwrap();
        assert!(window.state.has_snapshot(), "publishing a timestamp erased cached availability");
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "88 °C");
        assert_eq!(get_text(window.hwnd, panel::ID_CONTROL), "&On");
        let overlay = unsafe { overlay::current_view_for_test(window.hwnd) };
        assert!(overlay.contains("CPU: 88 °C"), "{overlay}");
    }

    #[test]
    fn first_skipped_packet_disables_actions_without_forgetting_control_state() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(3.0);
        update_telemetry(&window.state, Some(Snapshot {
            cpu_temp: 88, mode: 1, curve: "T + 5".into(), ..Snapshot::default()
        }));
        refresh(window.hwnd, &window.state);
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "88 °C");
        assert_eq!(get_text(window.hwnd, panel::ID_CONTROL), "&On");
        for id in [panel::ID_CONTROL, ID_UNIFY, ID_FN_EDIT, ID_APPLY,
            panel::ID_RAMP_DIAL, panel::ID_RAMP_RATE, panel::ID_RAMP_APPLY, panel::ID_SAVE,
            ID_CURVE, ID_AUTO, ID_REG_EDIT, ID_VAL_EDIT, ID_READ, ID_WRITE] {
            let child = unsafe { GetDlgItem(window.hwnd, id) };
            assert!(!child.is_null(), "fixture omitted control {id}");
            assert_eq!(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(child) },
                0, "stale control {id} remains actionable");
        }
        let error = client_command::<()>(&window.state, |_| panic!("stale request reached transport"))
            .unwrap_err();
        assert!(error.to_string().contains("fresh telemetry"), "{error}");
        handle_command(window.hwnd, ID_APPLY as usize);
        assert!(get_text(window.hwnd, ID_RESULT).contains("fresh telemetry"));
        update_telemetry(&window.state, Some(Snapshot { mode: 1, ..Snapshot::default() }));
        refresh(window.hwnd, &window.state);
        assert_ne!(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(
            GetDlgItem(window.hwnd, panel::ID_CONTROL)) }, 0, "reconnect did not restore actions");
    }

    #[test]
    fn one_skipped_packet_keeps_last_visual_state_until_a_second_miss() {
        let window = CommandWindow::new();
        window.state.running.store(true, Ordering::SeqCst);
        *window.state.ramp_rate.lock().unwrap() = Ok(3.0);
        let sample = Snapshot { cpu_temp: 88, gpu_temp: 54, cpu_rpm: 3210,
            cpu_set: 75, gpu_set: 65, mode: 1, curve: "T + 5".into(),
            ..Snapshot::default() };
        update_telemetry(&window.state, Some(sample));
        refresh(window.hwnd, &window.state);
        let ids = [ID_CPU, ID_DUTY, ID_MODE, panel::ID_GPU_DUTY,
            panel::ID_CONTROL, panel::ID_RAMP_HINT];
        let before = ids.map(|id| get_text(window.hwnd, id));
        let band = current_band(&window.state) as u8;
        let overlay = unsafe { overlay::current_view_for_test(window.hwnd) };
        assert!(overlay.contains("LIVE / READ ONLY"), "{overlay}");
        update_telemetry(&window.state, None);
        assert!(!window.state.telemetry_ready.load(Ordering::SeqCst),
            "a retained display must not become a fresh sample");
        refresh(window.hwnd, &window.state);
        assert_eq!(ids.map(|id| get_text(window.hwnd, id)), before,
            "one missing STATUS packet must not blank readings or toggle controls");
        assert_eq!(get_text(window.hwnd, panel::ID_SERVICE), "HOLDING LAST SAMPLE");
        assert_eq!(current_band(&window.state) as u8, band);
        let held_overlay = unsafe { overlay::current_view_for_test(window.hwnd) };
        assert_ne!(held_overlay, overlay, "overlay freshness must be explicit");
        assert!(held_overlay.contains("IPC OFFLINE · LAST SAMPLE"), "{held_overlay}");
        assert!(held_overlay.contains("CPU: 88 °C, 3210 RPM"), "{held_overlay}");
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "88 °C",
            "a sustained outage must retain the last successful sample");
        assert!(get_text(window.hwnd, panel::ID_SERVICE).contains("OFFLINE"));
        assert!(get_text(window.hwnd, ID_MODE).contains("LAST SAMPLE"));
        assert_eq!(unsafe { SendMessageW(GetDlgItem(window.hwnd, panel::ID_CONTROL), BM_GETCHECK, 0, 0) }, 1,
            "the disabled switch must retain its last known mode");
        assert_eq!(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(
            GetDlgItem(window.hwnd, panel::ID_CONTROL)) }, 0,
            "a stale fan-control switch must not remain actionable");
        assert_eq!(get_text(window.hwnd, panel::ID_SERVICE), "IPC OFFLINE · LAST SAMPLE");
        let overlay = unsafe { overlay::current_view_for_test(window.hwnd) };
        assert!(overlay.contains("IPC OFFLINE · LAST SAMPLE"), "{overlay}");
        assert!(overlay.contains("CPU: 88 °C, 3210 RPM"), "{overlay}");
        update_telemetry(&window.state, Some(Snapshot { cpu_temp: 81, ..Snapshot::default() }));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "81 °C");
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "81 °C", "success resets the grace budget");
        window.state.running.store(false, Ordering::SeqCst);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "81 °C", "a confirmed service stop retains the last sample");
        assert!(get_text(window.hwnd, panel::ID_SERVICE).contains("OFFLINE"));
        assert_eq!(get_text(window.hwnd, panel::ID_SERVICE), "SERVICE OFFLINE · LAST SAMPLE");
    }

    #[test]
    fn skipped_packet_display_grace_expires_if_polling_stalls() {
        let window = CommandWindow::new();
        update_telemetry(&window.state, Some(Snapshot { cpu_temp: 88, ..Snapshot::default() }));
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "88 °C");
        std::thread::sleep(Duration::from_millis(3100));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_CPU), "88 °C",
            "the cached value remains visible after grace expires");
        assert!(get_text(window.hwnd, panel::ID_SERVICE).contains("OFFLINE"),
            "an expired sample must be visibly stale");
    }

    #[test]
    fn one_skipped_packet_does_not_flash_history_offline_or_fabricate_samples() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        update_telemetry(&window.state, Some(Snapshot {
            cpu_temp: 63, gpu_temp: 71, ..Snapshot::default()
        }));
        refresh(window.hwnd, &window.state);
        unsafe {
            history::set_visible(window.hwnd, true).unwrap();
            let full = GetPropW(window.hwnd, wide("paveconel.history.window").as_ptr()) as HWND;
            let before = [811, 813, 814].map(|id| get_text(full, id));
            assert_eq!(before[0], "Live");
            update_telemetry(&window.state, None);
            window.state.snapshot.lock().unwrap().cpu_temp = 100;
            refresh(window.hwnd, &window.state);
            SendMessageW(full, WM_TIMER, 1, 0);
            assert_eq!([811, 813, 814].map(|id| get_text(full, id)), before,
                "history must retain its last rendering through the single skipped poll");
            update_telemetry(&window.state, None);
            refresh(window.hwnd, &window.state);
            SendMessageW(full, WM_TIMER, 1, 0);
            assert!(get_text(full, 811).contains("Offline"));
            assert!(!get_text(full, 813).contains("100"), "cached values are never samples");
            history::destroy(window.hwnd);
        }
    }

    #[test]
    fn history_poll_records_only_successful_status_not_refresh() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        update_telemetry(&window.state, Some(Snapshot {
            cpu_temp: 63, gpu_temp: 71, ..Snapshot::default()
        }));
        assert!(window.state.telemetry_ready.load(Ordering::SeqCst));
        assert_eq!(window.state.snapshot().cpu_temp, 63);
        unsafe {
            history::set_visible(window.hwnd, true).unwrap();
            let history = GetPropW(window.hwnd, wide("paveconel.history.window").as_ptr()) as HWND;
            let cpu = get_text(history, 813);
            let gpu = get_text(history, 814);
            assert!(cpu.contains("O 63  H 63  L 63  C 63"), "{cpu}");
            assert!(gpu.contains("O 71  H 71  L 71  C 71"), "{gpu}");
            // Mutating the cached snapshot and repainting cannot fabricate poll samples.
            window.state.snapshot.lock().unwrap().cpu_temp = 100;
            refresh(window.hwnd, &window.state);
            handle_command(window.hwnd, ID_READ as usize); // No connected client.
            SendMessageW(history, WM_TIMER, 1, 0);
            assert_eq!(get_text(history, 813), cpu);
            assert_eq!(get_text(history, 814), gpu);
            history::destroy(window.hwnd);
        }
        assert!(window.state.client.lock().unwrap().is_none());
    }

    #[test]
    fn history_setup_failure_reports_reason_and_allows_retry() {
        if crate::READ_ONLY { return; }
        unsafe extern "system" fn reject_history(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
            if code == HCBT_CREATEWND as i32 {
                let mut name = [0u16; 64];
                let n = GetClassNameW(w as HWND, name.as_mut_ptr(), name.len() as i32);
                if String::from_utf16_lossy(&name[..n.max(0) as usize]) == "paveconel_temperature_history" {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 1;
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, w, l)
        }
        struct Hook(HHOOK);
        impl Drop for Hook {
            fn drop(&mut self) { unsafe { UnhookWindowsHookEx(self.0); } }
        }
        let window = CommandWindow::new();
        unsafe {
            let toggle = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("History").as_ptr(),
                WS_CHILD | BS_OWNERDRAW as u32, 0, 0, 100, 24, window.hwnd,
                506usize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!toggle.is_null());
            let hook = Hook(SetWindowsHookExW(WH_CBT, Some(reject_history), std::ptr::null_mut(),
                windows_sys::Win32::System::Threading::GetCurrentThreadId()));
            assert!(!hook.0.is_null());
            handle_command(window.hwnd, 506);
            drop(hook);
            assert!(GetPropW(window.hwnd, wide("paveconel.history.window").as_ptr()).is_null());
            assert!(GetPropW(toggle,wide("paveconel.selected").as_ptr()).is_null());
            let result = get_text(window.hwnd, ID_RESULT);
            assert!(result.contains("History failed"), "{result}");
            let reason = std::io::Error::from_raw_os_error(5).to_string();
            assert!(result.contains(&reason), "{result}");
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_RESULT), result);
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
            handle_command(window.hwnd, 506);
            assert!(history::is_visible(window.hwnd));
            let full=GetPropW(window.hwnd,wide("paveconel.history.window").as_ptr()) as HWND;
            SendMessageW(full,WM_CLOSE,0,0);
            assert!(!history::is_visible(window.hwnd));
            assert!(window.state.client.lock().unwrap().is_none());
        }
    }

    #[test]
    fn history_window_uses_only_cached_state_and_can_be_closed_and_reopened() {
        if crate::READ_ONLY { return; }
        let window = CommandWindow::new();
        unsafe {
            let toggle = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("History").as_ptr(),
                WS_CHILD | BS_OWNERDRAW as u32, 0, 0, 100, 24, window.hwnd,
                506usize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!toggle.is_null());
            handle_command(window.hwnd, 506);
            let property = wide("paveconel.history.window");
            let history = GetPropW(window.hwnd, property.as_ptr()) as HWND;
            assert!(!history.is_null(), "History command did not create a window");
            assert_eq!(get_text(history, 813), "CPU — no data",
                "the cached default snapshot must not become a history sample");
            assert!(window.state.client.lock().unwrap().is_none());
            SendMessageW(history, WM_CLOSE, 0, 0);
            assert_eq!(IsWindow(history), 0);
            refresh(window.hwnd,&window.state);
            assert!(GetPropW(toggle,wide("paveconel.selected").as_ptr()).is_null());
            handle_command(window.hwnd, 506);
            let reopened = GetPropW(window.hwnd, property.as_ptr()) as HWND;
            assert!(!reopened.is_null());
            SendMessageW(reopened,WM_CLOSE,0,0);
            assert_eq!(IsWindow(reopened), 0);
            assert!(GetPropW(window.hwnd, property.as_ptr()).is_null());
            assert!(window.state.client.lock().unwrap().is_none());
        }
    }

    #[test]
    fn overlay_setup_failure_unchecks_toggle_reports_reason_and_allows_retry() {
        let mut window = CommandWindow::new();
        Arc::get_mut(&mut window.state).unwrap().read_only = true;
        unsafe {
            let toggle = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("Overlay").as_ptr(),
                WS_CHILD | BS_AUTOCHECKBOX as u32, 0, 0, 100, 24, window.hwnd,
                ID_OVERLAY as usize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!toggle.is_null());
            overlay::fail_next_setup_for_test();
            SendMessageW(toggle, BM_SETCHECK, BST_CHECKED, 0);
            handle_command(window.hwnd, ID_OVERLAY as usize);
            let property = wide("paveconel.overlay.window");
            assert!(GetPropW(window.hwnd, property.as_ptr()).is_null());
            overlay::assert_failed_setup_cleaned_up();
            assert_eq!(SendMessageW(toggle, BM_GETCHECK, 0, 0) as usize, BST_UNCHECKED);
            let reason = std::io::Error::from_raw_os_error(5).to_string();
            let result = get_text(window.hwnd, ID_RESULT);
            assert!(result.contains("Overlay failed"), "{result}");
            assert!(result.contains(&reason), "{result}");
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_RESULT), result);
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
            SendMessageW(toggle, BM_SETCHECK, BST_CHECKED, 0);
            handle_command(window.hwnd, ID_OVERLAY as usize);
            let hwnd = GetPropW(window.hwnd, property.as_ptr()) as HWND;
            assert!(!hwnd.is_null());
            assert_eq!(SendMessageW(toggle, BM_GETCHECK, 0, 0) as usize, BST_CHECKED);
            SendMessageW(toggle, BM_SETCHECK, BST_UNCHECKED, 0);
            handle_command(window.hwnd, ID_OVERLAY as usize);
            assert_eq!(IsWindow(hwnd), 0);
            assert!(window.state.client.lock().unwrap().is_none());
        }
    }

    #[test]
    fn tray_right_click_toggles_overlay_and_syncs_checkbox_without_ipc() {
        let window = CommandWindow::new();
        unsafe {
            let toggle = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("Overlay").as_ptr(),
                WS_CHILD | BS_AUTOCHECKBOX as u32, 0, 0, 100, 24, window.hwnd,
                ID_OVERLAY as usize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!toggle.is_null());
            let previous = ICON_VERSION4.swap(true, Ordering::SeqCst);
            let event = WM_CONTEXTMENU as LPARAM;
            wndproc(window.hwnd, WM_TRAY, 0, event);
            assert!(overlay::is_visible(window.hwnd));
            assert_eq!(SendMessageW(toggle, BM_GETCHECK, 0, 0) as usize, BST_CHECKED);
            wndproc(window.hwnd, WM_TRAY, 0, WM_RBUTTONUP as LPARAM);
            assert!(overlay::is_visible(window.hwnd), "one physical click toggled twice");
            wndproc(window.hwnd, WM_TRAY, 0, event);
            assert!(!overlay::is_visible(window.hwnd));
            assert_eq!(SendMessageW(toggle, BM_GETCHECK, 0, 0) as usize, BST_UNCHECKED);
            overlay::fail_next_setup_for_test();
            wndproc(window.hwnd, WM_TRAY, 0, event);
            assert!(!overlay::is_visible(window.hwnd));
            assert_eq!(SendMessageW(toggle, BM_GETCHECK, 0, 0) as usize, BST_UNCHECKED);
            assert!(get_text(window.hwnd, ID_RESULT).contains("failed"));
            overlay::assert_failed_setup_cleaned_up();
            ICON_VERSION4.store(previous, Ordering::SeqCst);
        }
        assert!(window.state.client.lock().unwrap().is_none());
    }

    #[test]
    fn overlay_toggle_is_read_only_and_cleans_up_its_window() {
        let mut window = CommandWindow::new();
        Arc::get_mut(&mut window.state).unwrap().read_only = true;
        unsafe {
            let toggle = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("Overlay").as_ptr(),
                WS_CHILD | BS_AUTOCHECKBOX as u32, 0, 0, 100, 24, window.hwnd,
                502usize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!toggle.is_null());
            SendMessageW(toggle, BM_SETCHECK, BST_CHECKED, 0);
            handle_command(window.hwnd, 502);
            let property = wide("paveconel.overlay.window");
            let overlay = GetPropW(window.hwnd, property.as_ptr()) as HWND;
            assert!(!overlay.is_null(), "read-only overlay command did not create a window");
            assert!(window.state.client.lock().unwrap().is_none());
            SendMessageW(toggle, BM_SETCHECK, BST_UNCHECKED, 0);
            handle_command(window.hwnd, 502);
            assert_eq!(IsWindow(overlay), 0);
            assert!(GetPropW(window.hwnd, property.as_ptr()).is_null());
        }
    }

    #[test]
    fn status_feedback_is_plain_readable_text() {
        let window = CommandWindow::new();
        report_command_result(window.hwnd, "Curve", Ok("Curve accepted · save to keep it.".into()));
        assert_eq!(get_text(window.hwnd, ID_RESULT), "Curve accepted. save to keep it.");
    }

    #[test]
    fn mode_summary_describes_fan_routing_without_redundant_controller_claims() {
        let window = CommandWindow::new();
        for (mode, unify, expected) in [(0, false, "Separate fans"), (1, true, "Linked fans")] {
            let mut sample = window.state.snapshot();
            sample.mode = mode;
            sample.unify = unify;
            update_telemetry(&window.state, Some(sample));
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_MODE), expected);
        }
    }

    #[test]
    fn mode_summary_does_not_claim_requested_auto_is_effective() {
        let window = CommandWindow::new();
        {
            let mut t = window.state.snapshot.lock().unwrap();
            t.mode = 0;
            t.cpu_set = 100;
            t.gpu_set = 100;
        }
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_MODE), "Separate fans");
        assert_eq!(get_text(window.hwnd, ID_DUTY), "--");
    }

    #[test]
    fn native_auto_is_not_displayed_as_a_requested_percentage() {
        let window = CommandWindow::new();
        for (mode, cpu_set, gpu_set, cpu_text, gpu_text) in [
            (0, 61, 63, "--", "--"),
            (0, 255, 255, "--", "--"),
            (1, 255, 63, "--", "63%"),
            (1, 61, 255, "61%", "--"),
        ] {
            {
                let mut t = window.state.snapshot.lock().unwrap();
                t.mode = mode;
                t.cpu_set = cpu_set;
                t.gpu_set = gpu_set;
                t.cpu_duty = 42;
                t.gpu_duty = 40;
            }
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_DUTY), cpu_text);
            assert_eq!(get_text(window.hwnd, panel::ID_GPU_DUTY), gpu_text);
            assert_eq!(get_text(window.hwnd, panel::ID_CPU_EC), "42%");
            assert_eq!(get_text(window.hwnd, panel::ID_GPU_EC), "40%");
        }
    }

    #[test]
    fn out_of_range_duties_are_not_displayed_as_percentages() {
        let window = CommandWindow::new();
        for (duty, requested, readback) in [
            (0, "0%", "0%"), (100, "100%", "100%"),
            (101, "--", "--"), (128, "--", "--"),
            (254, "--", "--"), (255, "--", "--"),
        ] {
            {
                let mut t = window.state.snapshot.lock().unwrap();
                t.mode = 1;
                t.cpu_set = duty;
                t.gpu_set = duty;
                t.cpu_duty = duty;
                t.gpu_duty = duty;
            }
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_DUTY), requested);
            assert_eq!(get_text(window.hwnd, panel::ID_GPU_DUTY), requested);
            assert_eq!(get_text(window.hwnd, panel::ID_CPU_EC), readback);
            assert_eq!(get_text(window.hwnd, panel::ID_GPU_EC), readback);
        }
    }

    #[test]
    fn requested_duty_and_ec_readback_are_separate_readings() {
        let window = CommandWindow::new();
        {
            let mut t = window.state.snapshot.lock().unwrap();
            t.mode = 1;
            t.cpu_set = 61;
            t.cpu_duty = 42;
            t.gpu_set = 63;
            t.gpu_duty = 40;
        }
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_DUTY), "61%");
        assert_eq!(get_text(window.hwnd, panel::ID_CPU_EC), "42%");
        assert_eq!(get_text(window.hwnd, panel::ID_GPU_DUTY), "63%");
        assert_eq!(get_text(window.hwnd, panel::ID_GPU_EC), "40%");
        window.state.telemetry_ready.store(false, Ordering::SeqCst);
        refresh(window.hwnd, &window.state);
        for id in [ID_DUTY, panel::ID_CPU_EC, panel::ID_GPU_DUTY, panel::ID_GPU_EC] {
            assert_eq!(get_text(window.hwnd, id), "--");
        }
    }

    #[test]
    fn read_only_client_blocks_control_commands_before_accessing_the_connection() {
        let mut window = CommandWindow::new();
        Arc::get_mut(&mut window.state).unwrap().read_only = true;
        for command in [panel::ID_RAMP_APPLY as usize, panel::ID_SAVE as usize, panel::ID_AUTOSTART as usize] {
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, command);
            assert!(get_text(window.hwnd, ID_RESULT).contains("Read-only"),
                "settings control command {command} was not blocked");
        }
        // A denied command must return without either shared-state lock, including
        // the service-start branch. The bounded test runner catches a lock regression.
        let _client = window.state.client.lock().unwrap();
        let _snapshot = window.state.snapshot.lock().unwrap();
        for command in [CMD_CURVE, CMD_AUTO, ID_CURVE as usize, ID_AUTO as usize,
            ID_APPLY as usize, ID_UNIFY as usize, ID_READ as usize, ID_WRITE as usize,
            ID_KILL_SVC as usize, panel::ID_RAMP_APPLY as usize, panel::ID_SAVE as usize] {
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, command);
            assert!(get_text(window.hwnd, ID_RESULT).contains("Read-only"),
                "control command {command} was not blocked");
        }
        window.state.running.store(false, Ordering::SeqCst);
        handle_command(window.hwnd, ID_KILL_SVC as usize);
        assert!(get_text(window.hwnd, ID_RESULT).contains("Read-only"));
    }

    #[test]
    fn settings_controls_stay_disabled_until_service_support_is_known() {
        let window = CommandWindow::new();
        refresh(window.hwnd, &window.state);
        for id in [panel::ID_RAMP_RATE, panel::ID_RAMP_APPLY, panel::ID_SAVE] {
            assert_eq!(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(GetDlgItem(window.hwnd, id)) }, 0,
                "settings control {id} enabled before SETTINGS succeeded");
        }
        assert!(get_text(window.hwnd, panel::ID_RAMP_HINT).contains("Unavailable"));
    }

    #[test]
    fn reconnect_settings_reconcile_untouched_ramp_without_replacing_a_user_draft() {
        let window = CommandWindow::new();
        poll_control_settings(&window.state, false, || Ok(10.0));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "10");
        update_telemetry(&window.state, Some(window.state.snapshot()));
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        update_telemetry(&window.state, Some(window.state.snapshot()));
        poll_control_settings(&window.state, false, || Ok(30.0));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "30");
        set_label(window.hwnd, panel::ID_RAMP_RATE, "20");
        poll_control_settings(&window.state, false, || Ok(40.0));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "20", "actual user draft lost");
    }

    #[test]
    fn sustained_disconnect_preserves_ramp_draft_when_settings_return() {
        let window = CommandWindow::new();
        update_telemetry(&window.state, Some(Snapshot::default()));
        poll_control_settings(&window.state, false, || Ok(10.0));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "10");
        set_label(window.hwnd, panel::ID_RAMP_RATE, "20");
        update_telemetry(&window.state, None);
        update_telemetry(&window.state, None);
        refresh(window.hwnd, &window.state);
        update_telemetry(&window.state, Some(Snapshot::default()));
        poll_control_settings(&window.state, false, || Ok(30.0));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "20",
            "reconnecting after a sustained outage must preserve an actual draft");
        assert!(get_text(window.hwnd, panel::ID_RAMP_HINT).contains("30"),
            "the applied setting must still be reconciled separately");
    }

    #[test]
    fn service_ramp_settings_initialize_input_without_overwriting_a_draft() {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(10.0);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "10");
        assert_ne!(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(GetDlgItem(window.hwnd, panel::ID_SAVE)) }, 0);
        set_label(window.hwnd, panel::ID_RAMP_RATE, "20");
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "20");
        window.state.telemetry_ready.store(false, Ordering::SeqCst);
        refresh(window.hwnd, &window.state);
        window.state.telemetry_ready.store(true, Ordering::SeqCst);
        *window.state.ramp_rate.lock().unwrap() = Ok(30.0);
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, panel::ID_RAMP_RATE), "20", "reconnect replaced a user draft");
    }

    #[test]
    fn saving_refuses_curve_edits_that_have_not_been_applied() {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(0.0);
        refresh(window.hwnd, &window.state);
        set_label(window.hwnd, ID_FN_EDIT, "T * 2");
        set_label(window.hwnd, ID_RESULT, "previous result");
        handle_command(window.hwnd, panel::ID_SAVE as usize);
        assert!(get_text(window.hwnd, ID_RESULT).contains("Apply curve edits first"));
        assert!(window.state.client.lock().unwrap().is_none());
    }

    #[test]
    fn saving_refuses_ramp_down_edits_that_have_not_been_applied() {
        let window = CommandWindow::new();
        *window.state.ramp_rate.lock().unwrap() = Ok(10.0);
        window.state.snapshot.lock().unwrap().curve = "T * 2".into();
        refresh(window.hwnd, &window.state);
        set_label(window.hwnd, panel::ID_RAMP_RATE, "20");
        handle_command(window.hwnd, panel::ID_SAVE as usize);
        assert!(get_text(window.hwnd, ID_RESULT).contains("Apply ramp rate first"));
        assert!(window.state.client.lock().unwrap().is_none());
    }

    #[test]
    fn ramp_hint_is_one_line_with_rate_units_and_no_diagnostic_cycle() {
        let window = CommandWindow::new();
        for rate in [0.01, 0.25, 0.5, 1.25, 2.5, 50.0] {
            *window.state.ramp_rate.lock().unwrap() = Ok(rate);
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, panel::ID_RAMP_HINT), format!("Down: {rate} pp/s · up: instant"));
        }
    }

    #[test]
    fn ramp_down_rejects_invalid_rate_before_transport() {
        let window = CommandWindow::new();
        for value in ["", "NaN", "inf", "-1", "301", "0.001", "1.234", "12.345", "10 20", "10\nSAVE"] {
            set_label(window.hwnd, panel::ID_RAMP_RATE, value);
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, panel::ID_RAMP_APPLY as usize);
            assert!(get_text(window.hwnd, ID_RESULT).contains("0 to 300"), "{value:?}");
            assert!(window.state.client.lock().unwrap().is_none());
        }
    }

    #[test]
    fn command_errors_keep_the_service_reason_after_refresh() {
        let window = CommandWindow::new();
        for action in ["Mode change", "Apply curve", "Fan unification", "Read 0x5A", "Stop service"] {
            let detail = "ERR request rejected: EC fault latched";
            report_command_result(window.hwnd, action, Err(std::io::Error::other(detail)));
            refresh(window.hwnd, &window.state);
            assert_eq!(get_text(window.hwnd, ID_RESULT), format!("{action} failed: {detail}"));
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
        }
    }

    #[test]
    fn accepted_command_replaces_a_previous_failure() {
        let window = CommandWindow::new();
        set_label(window.hwnd, ID_RESULT, "previous failure");
        report_command_result(window.hwnd, "Apply curve", Ok("Curve accepted".into()));
        refresh(window.hwnd, &window.state);
        assert_eq!(get_text(window.hwnd, ID_RESULT), "Curve accepted");
        assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
    }

    #[test]
    fn register_write_formatting_distinguishes_zero_readback_from_no_value() {
        assert_eq!(register_write_message(0x2C, 0x32, Ok(Some(0))),
            "wrote 0x32 → 0x2C; read 0x00");
        let message = register_write_message(0x2C, 0x32, Ok(None));
        assert!(message.contains("no register value"), "{message}");
        assert!(!message.contains("wrote"), "{message}");
    }

    #[test]
    fn register_write_failure_preserves_the_real_error() {
        for (kind, detail) in [
            (std::io::ErrorKind::PermissionDenied, "EC register writes disabled; use fan controls"),
            (std::io::ErrorKind::TimedOut, "pipe timed out during reply"),
            (std::io::ErrorKind::NotConnected, "not connected to the service"),
        ] {
            // Formatting injected results never enters the confirmation or sends a write.
            let message = register_write_message(0x2C, 0x32, Err(std::io::Error::new(kind, detail)));
            assert!(message.contains(detail), "{message}");
            assert!(message.contains("0x2C"), "{message}");
            assert!(!message.contains("wrote"), "{message}");
        }
    }

    #[test]
    fn invalid_write_value_reports_validation_failure_without_confirmation() {
        let window = CommandWindow::new();
        for value in ["", "0x", "GG", "100", "-1"] {
            set_label(window.hwnd, ID_VAL_EDIT, value);
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, ID_WRITE as usize);
            let result = get_text(window.hwnd, ID_RESULT);
            assert!(result.contains("Value must be hex"), "{value:?}: {result:?}");
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
        }
    }

    #[test]
    fn invalid_register_reports_validation_failure_before_read_or_write() {
        let window = CommandWindow::new();
        set_label(window.hwnd, ID_VAL_EDIT, "2A");
        for register in ["", "0x", "GG", "100", "-1"] {
            for command in [ID_READ, ID_WRITE] {
                set_label(window.hwnd, ID_REG_EDIT, register);
                set_label(window.hwnd, ID_RESULT, "previous result");
                handle_command(window.hwnd, command as usize);
                let result = get_text(window.hwnd, ID_RESULT);
                assert!(result.contains("Register must be hex"), "{register:?}: {result:?}");
                assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
            }
        }
    }

    #[test]
    fn empty_curve_reports_validation_failure_without_a_request() {
        let window = CommandWindow::new();
        for expression in ["", "   ", "\t"] {
            set_label(window.hwnd, ID_FN_EDIT, expression);
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, ID_APPLY as usize);
            assert!(get_text(window.hwnd, ID_RESULT).contains("Curve is empty"), "{expression:?}");
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
        }
    }

    #[test]
    fn commands_report_a_missing_connection_in_the_result_field() {
        let window = CommandWindow::new();
        assert!(window.state.client.lock().unwrap().is_none());
        for command in [CMD_CURVE, CMD_AUTO, ID_CURVE as usize, ID_AUTO as usize,
            ID_APPLY as usize, ID_UNIFY as usize, ID_READ as usize, ID_KILL_SVC as usize,
            panel::ID_RAMP_APPLY as usize, panel::ID_SAVE as usize] {
            set_label(window.hwnd, ID_FN_EDIT, if command == panel::ID_SAVE as usize { "" } else { "T * 2" });
            *window.state.ramp_rate.lock().unwrap() = Ok(0.0);
            set_label(window.hwnd, panel::ID_RAMP_RATE, "0");
            set_label(window.hwnd, ID_RESULT, "previous result");
            handle_command(window.hwnd, command);
            let result = get_text(window.hwnd, ID_RESULT);
            assert!(result.contains("not connected"), "command {command}: {result:?}");
            assert_eq!(get_text(window.hwnd, ID_CPU), "61 °C");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alt_release_hides_access_key_underlines_again() {
        unsafe {
            let parent = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("alt-release-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 320, 120, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            let child = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("&Save").as_ptr(),
                WS_CHILD | BS_OWNERDRAW as u32, 10, 10, 100, 30, parent, 1usize as HMENU,
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!child.is_null());
            SendMessageW(parent, WM_CHANGEUISTATE,
                (UIS_SET | (UISF_HIDEACCEL << 16)) as usize, 0);
            assert_ne!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL, 0);

            let mut key = std::mem::zeroed::<MSG>();
            key.hwnd = child;
            key.message = WM_SYSKEYDOWN;
            key.wParam = VK_MENU_KEY;
            if IsDialogMessageW(parent, &key) == 0 {
                TranslateMessage(&key);
                DispatchMessageW(&key);
            }
            keyboard_cue_message(parent, &key);
            assert_eq!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL, 0,
                "Alt press should reveal the mnemonic");

            key.message = WM_SYSKEYUP;
            if IsDialogMessageW(parent, &key) == 0 {
                TranslateMessage(&key);
                DispatchMessageW(&key);
            }
            keyboard_cue_message(parent, &key);
            assert_ne!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL, 0,
                "Alt release should hide the mnemonic again");
            DestroyWindow(parent);
        }
    }

    #[test]
    fn mouse_focus_hides_focus_cues_until_keyboard_navigation_returns() {
        unsafe {
            let parent = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("focus-input-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 320, 120, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            let child = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("&Save").as_ptr(),
                WS_CHILD | BS_OWNERDRAW as u32, 10, 10, 100, 30, parent, 1usize as HMENU,
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!child.is_null());
            SendMessageW(parent, WM_CHANGEUISTATE,
                (UIS_CLEAR | UISF_HIDEFOCUS << 16) as usize, 0);
            assert_eq!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS, 0);

            let mouse = MSG { hwnd: child, message: WM_LBUTTONDOWN, ..std::mem::zeroed() };
            keyboard_cue_message(parent, &mouse);
            assert_ne!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS, 0,
                "a mouse click must hide the custom focus cue");

            let key = MSG { hwnd: child, message: WM_KEYDOWN, wParam: 0x09, ..std::mem::zeroed() };
            keyboard_cue_message(parent, &key);
            assert_eq!(SendMessageW(child, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS, 0,
                "keyboard navigation must reveal the focus cue");
            DestroyWindow(parent);
        }
    }

    #[test]
    fn service_refresh_keeps_alt_t_distinct_from_save_settings() {
        if crate::READ_ONLY { return; }
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("mnemonic-refresh").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            panel::create(hwnd);
            let state = AppState::new();
            let labels: Vec<_> = [false, true].into_iter().map(|running| {
                state.running.store(running, Ordering::SeqCst);
                refresh(hwnd, &state);
                get_text(hwnd, ID_KILL_SVC)
            }).collect();
            panel::destroy(hwnd);
            DestroyWindow(hwnd);
            assert_eq!(labels, ["S&tart service", "S&top service"]);
        }
    }

    #[test]
    fn main_window_has_no_system_frame_and_uses_client_chrome_buttons() {
        unsafe {
            let name = wide("paveconel_chrome_test");
            let class = WNDCLASSW { lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(std::ptr::null()), lpszClassName: name.as_ptr(),
                ..std::mem::zeroed() };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(0, name.as_ptr(), wide("chrome-test").as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                20, 20, 608, 648, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            let mut window = std::mem::zeroed();
            let mut client = std::mem::zeroed();
            GetWindowRect(hwnd, &mut window);
            GetClientRect(hwnd, &mut client);
            let dimensions = (window.right-window.left, window.bottom-window.top, client.right, client.bottom);
            let buttons = [730, 731].map(|id| !GetDlgItem(hwnd, id).is_null());
            DestroyWindow(hwnd);
            assert_eq!(dimensions.0, dimensions.2, "native side frame remains");
            assert_eq!(dimensions.1, dimensions.3, "native title bar remains");
            assert_eq!(buttons, [true, true], "custom minimize/close buttons missing");
        }
    }

    #[test]
    fn history_observer_poll_never_touches_history_even_with_forged_runtime_policy() {
        let mut state = AppState::new();
        state.read_only = !crate::READ_ONLY;
        // This would deadlock if STATUS-only polling queried or recorded history.
        let _history = state.history.lock().unwrap();
        update_telemetry(&state, Some(Snapshot { cpu_temp: 63, gpu_temp: 71, ..Snapshot::default() }));
        assert!(state.telemetry_ready.load(Ordering::SeqCst));
        assert_eq!(state.snapshot().cpu_temp, 63);
        update_telemetry(&state, None);
        assert!(!state.telemetry_ready.load(Ordering::SeqCst));
    }

    #[test]
    fn settings_poll_retries_transient_error_without_querying_observer() {
        let mut state = AppState::new();
        state.read_only = false;
        let calls = std::cell::Cell::new(0);
        let mut checked = poll_settings_until_available(false, &state, false, || {
            calls.set(calls.get() + 1);
            Err(std::io::Error::other("transient"))
        });
        assert!(!checked, "transient SETTINGS failure must be retried");
        checked = poll_settings_until_available(checked, &state, false, || {
            calls.set(calls.get() + 1);
            Ok(12.0)
        });
        assert!(checked);
        assert_eq!(calls.get(), 2);
        assert_eq!(*state.ramp_rate.lock().unwrap(), Ok(12.0));
        assert!(poll_settings_until_available(false, &state, true, || panic!("observer queried settings")));
    }

    #[test]
    fn observer_never_queries_control_settings_but_full_client_loads_them() {
        let state = AppState::new();
        let called = std::cell::Cell::new(false);
        poll_control_settings(&state, true, || {
            called.set(true);
            Ok(10.0)
        });
        assert!(!called.get());
        let mut full = AppState::new();
        full.read_only = false;
        poll_control_settings(&full, false, || Ok(10.0));
        assert_eq!(*full.ramp_rate.lock().unwrap(), Ok(10.0));
        poll_control_settings(&full, false, || Err(std::io::Error::other("ERR unknown command")));
        assert!(full.ramp_rate.lock().unwrap().as_ref().unwrap_err().contains("ERR unknown command"));
    }

    #[test]
    fn observer_build_cannot_be_made_writable_by_runtime_state() {
        assert!(!control_commands_read_only(false, false));
        assert!(control_commands_read_only(true, false));
        assert!(control_commands_read_only(false, true));
        assert!(control_commands_read_only(true, true));
    }

    #[test]
    fn tray_right_click_routes_once_for_each_shell_version() {
        assert!(tray_overlay_event(WM_CONTEXTMENU, true));
        assert!(!tray_overlay_event(WM_RBUTTONUP, true));
        assert!(tray_overlay_event(WM_RBUTTONUP, false));
        assert!(!tray_overlay_event(WM_CONTEXTMENU, false));
        assert!(!tray_overlay_event(NIN_SELECT, true));
    }


    #[test]
    fn tray_band_does_not_reuse_disconnected_telemetry() {
        let state = AppState::new();
        state.running.store(true, Ordering::SeqCst);
        state.snapshot.lock().unwrap().cpu_temp = 100;
        assert_eq!(current_band(&state) as u8, Band::Cold as u8);
    }

    #[test]
    fn control_window_exposes_keyboard_tab_stops() {
        unsafe {
            let class = wide("STATIC");
            let parent = CreateWindowExW(0, class.as_ptr(), wide("ui-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(),
                std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!parent.is_null());
            wndproc(parent, WM_CREATE, 0, 0);
            let expected: &[i32] = if crate::READ_ONLY {
                &[ID_OVERLAY, ID_FN_CUR, ID_EXIT]
            } else {
                &[ID_OVERLAY, panel::ID_AUTOSTART, panel::ID_HISTORY, ID_UNIFY, ID_FN_EDIT, ID_APPLY,
                    panel::ID_CONTROL, panel::ID_RAMP_DIAL, panel::ID_PROBE, ID_EXIT, ID_KILL_SVC]
            };
            let missing: Vec<_> = expected.iter().copied().filter(|id| {
                let control = GetDlgItem(parent, *id);
                control.is_null() || GetWindowLongW(control, GWL_STYLE) as u32 & WS_TABSTOP == 0
            }).collect();
            if crate::READ_ONLY { assert!(GetDlgItem(parent, panel::ID_HISTORY).is_null()); }
            else { assert_eq!(SendMessageW(GetDlgItem(parent, panel::ID_HISTORY), BM_GETCHECK, 0, 0), 0); }
            panel::destroy(parent);
            DestroyWindow(parent);
            assert!(missing.is_empty(), "controls missing keyboard tab stops: {missing:?}");
        }
    }

    #[test]
    fn main_teardown_releases_embedded_history_before_destroying_host() {
        if crate::READ_ONLY { return; }
        unsafe {
            let state = Box::new(Arc::new(AppState::new()));
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("inline-cleanup").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            panel::create(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize);
            history::set_inline_visible(hwnd, true).unwrap();
            assert!(history::is_inline_visible(hwnd));
            wndproc(hwnd, WM_DESTROY, 0, 0);
            let retained = history::is_inline_visible(hwnd);
            if retained { history::set_inline_visible(hwnd, false).unwrap(); }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DestroyWindow(hwnd);
            assert!(!retained, "inline chart remains allocated during host teardown");
        }
    }

    #[test]
    fn inline_history_animation_timer_does_not_run_full_telemetry_refresh() {
        if crate::READ_ONLY { return; }
        unsafe {
            let name = wide("paveconel_inline_timer_test");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(std::ptr::null()), lpszClassName: name.as_ptr(),
                ..std::mem::zeroed() });
            let state = Box::new(Arc::new(AppState::new()));
            let hwnd = CreateWindowExW(0, name.as_ptr(), wide("inline-timer").as_ptr(), WS_OVERLAPPED,
                0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize);
            history::set_inline_visible(hwnd, true).unwrap();
            RefreshProbe::reset();
            wndproc(hwnd, WM_TIMER, history::ANIMATION_TIMER, 0);
            let refresh_calls = RefreshProbe::calls();
            let refresh_excess = RefreshProbe::excess();
            history::set_inline_visible(hwnd, false).unwrap();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            panel::destroy(hwnd);
            DestroyWindow(hwnd);
            assert_eq!(refresh_calls, 0, "history animation must not run telemetry refresh");
            assert!(!refresh_excess, "history timer re-entered the regular refresh path");
        }
    }

    #[test]
    fn real_main_wndproc_does_not_reenter_refresh_for_a_long_active_curve() {
        unsafe {
            let class_name = wide("paveconel_ui_reentry_test");
            let class = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&class);
            let state = Box::new(Arc::new(AppState::new()));
            state.running.store(true, Ordering::SeqCst);
            state.telemetry_ready.store(true, Ordering::SeqCst);
            state.svc.store(SvcState::Running as u8, Ordering::SeqCst);
            state.snapshot.lock().unwrap().curve = "T".repeat(300);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("ui-reentry-test").as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                800,
                900,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as AppPtr as isize);
            RefreshProbe::reset();
            refresh(hwnd, &state);
            assert!(!RefreshProbe::excess(), "refresh re-entered beyond the bound");
            assert_eq!(RefreshProbe::calls(), 1, "display edits triggered another refresh");
            assert_eq!(RefreshProbe::max_depth(), 1);
            RefreshProbe::reset();
            wndproc(
                hwnd,
                WM_COMMAND,
                ((EN_CHANGE as usize) << 16) | ID_FN_CUR as usize,
                0,
            );
            assert!(!RefreshProbe::excess(), "edit notification caused unbounded refresh");
            assert_eq!(RefreshProbe::calls(), 0, "non-actionable edit notification refreshed the window");
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            panel::destroy(hwnd);
            DestroyWindow(hwnd);
        }
    }
}

/// Run the tray client. `start_hidden` keeps the control window out of the way when this
/// process is launched at logon.
pub fn run(app: Arc<AppState>, start_hidden: bool) -> ! {
    {
        let app = app.clone();
        std::thread::spawn(move || poll_loop(app));
    }

    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS_NAME);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icons::taskbar_icon(true),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = wide(WINDOW_TITLE);
        let ptr = Box::into_raw(Box::new(app));
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let dpi = GetDpiForSystem();
        let rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0,
            right: panel::WIDTH * dpi as i32 / 96, bottom: panel::HEIGHT * dpi as i32 / 96 };
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            ptr as *const core::ffi::c_void,
        );
        if hwnd.is_null() {
            eprintln!("paveconel: failed to create window");
            std::process::exit(1);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        refresh(hwnd, &*ptr);
        ShowWindow(hwnd, if start_hidden { SW_HIDE } else { SW_SHOW });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let root=GetAncestor(msg.hwnd,GA_ROOT);
            let dialog=if root==hwnd || GetWindow(root,GW_OWNER)==hwnd {root} else {hwnd};
            keyboard_cue_message(dialog, &msg);
            if IsDialogMessageW(dialog, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::process::exit(0);
    }
}
