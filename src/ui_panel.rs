//! Native HWND presentation for the fan-control instrument panel.
use super::*;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::SystemServices::SS_RIGHT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

pub const WIDTH: i32 = if crate::READ_ONLY { 608 } else { 752 };
pub const HEIGHT: i32 = if crate::READ_ONLY { 396 } else { 764 };
pub const ID_SERVICE: i32 = 601;
pub const ID_GPU_RPM: i32 = 602;
pub const ID_GPU_DUTY: i32 = 603;
pub const ID_CPU_EC: i32 = 604;
pub const ID_GPU_EC: i32 = 605;
pub const ID_RAMP_RATE: i32 = 503;
pub const ID_RAMP_APPLY: i32 = 504;
pub const ID_SAVE: i32 = 505;
pub const ID_HISTORY: i32 = 506;
pub const ID_RAMP_HINT: i32 = 713;
pub const ID_RAMP_DIAL: i32 = 716;
pub const ID_VIEW_MAIN: i32 = 517;
pub const ID_PROBE: i32 = 518;
pub const ID_CONTROL: i32 = 519;
pub const ID_AUTOSTART: i32 = 520;
pub const ID_HISTORY_TITLE: i32 = 817;
pub const ID_HISTORY_STATUS: i32 = 818;
pub const ID_HISTORY_CPU: i32 = 819;
pub const ID_HISTORY_GPU: i32 = 820;
const PROP: &str = "paveconel.panel";
const SELECTED: &str = "paveconel.selected";
use super::theme::{BG, FACE, EDGE, TEXT, MUTED, ACCENT, WARNING, HOT};
#[cfg(test)]
use super::theme::rgb;

/// Visual heat bands only; these do not change the service's configured safety policy.
pub(super) fn temperature_color(temperature: u8, gpu: bool) -> u32 {
    let (warm, hot) = if gpu { (65, 80) } else { (70, 85) };
    if temperature == 0 { MUTED }
    else if temperature >= hot { HOT }
    else if temperature >= warm { WARNING }
    else { ACCENT }
}

#[link(name = "uxtheme")]
extern "system" { fn SetWindowTheme(hwnd: HWND, sub: *const u16, ids: *const u16) -> i32; }
#[link(name = "dwmapi")]
extern "system" { fn DwmSetWindowAttribute(hwnd: HWND, attr: u32, value: *const i32, size: u32) -> i32; }

struct Assets {
    dpi: u32,
    background: HBRUSH,
    surface: HBRUSH,
    inactive: HBRUSH,
    fonts: [HFONT; 5],
}
impl Drop for Assets {
    fn drop(&mut self) { unsafe {
        DeleteObject(self.background);
        DeleteObject(self.surface);
        DeleteObject(self.inactive);
        for font in self.fonts { DeleteObject(font); }
    } }
}
unsafe fn assets(hwnd: HWND) -> &'static Assets {
    &*(GetPropW(hwnd, wide(PROP).as_ptr()) as *const Assets)
}
fn scale(n: i32, dpi: u32) -> i32 { (n * dpi as i32 + 48) / 96 }
unsafe fn font(size: i32, _face: &str, dpi: u32) -> HFONT {
    super::theme::font(size, dpi)
}

// Coordinates are logical pixels. Native child windows supply the accessible text,
// selection, editing, tab order and button activation rather than a drawn imitation.
struct Control { id: i32, class: &'static str, text: &'static str, style: u32,
    rect: [i32; 4], font: usize }
fn hidden(id: i32) -> bool {
    hidden_for(crate::READ_ONLY, id)
}
fn hidden_for(read_only: bool, id: i32) -> bool {
    (!read_only && id == ID_FN_CUR) || matches!(id, ID_VIEW_MAIN | ID_CURVE | ID_AUTO | ID_RAMP_RATE | ID_RAMP_APPLY
        | ID_REG_LBL | ID_REG_EDIT | ID_VAL_EDIT | ID_READ | ID_WRITE | 708 | 710
        | ID_HISTORY_CPU | ID_HISTORY_GPU | 715)
}
fn controls() -> Vec<Control> {
    controls_for(crate::READ_ONLY)
}
fn controls_for(read_only: bool) -> Vec<Control> {
    let mut v = Vec::new();
    let mut add = |id, class, text, style, rect, font| v.push(Control { id, class, text, style, rect, font });
    add(700, "STATIC", "paveconel", 0, [48, 14, 126, 32], 3);
    if !read_only {
        add(ID_PROBE, "BUTTON", "&EC probe", WS_TABSTOP | BS_OWNERDRAW as u32, [184, 14, 100, 30], 0);
    }
    add(ID_OVERLAY, "BUTTON", "Overla&y", WS_TABSTOP | BS_AUTOCHECKBOX as u32, [316, 20, 78, 26], 0);
    add(ID_SERVICE, "STATIC", "CONNECTING", SS_RIGHT as u32, [396, 22, 116, 20], 4);
    add(super::chrome::MINIMIZE, "BUTTON", "Minimize", WS_TABSTOP | BS_OWNERDRAW as u32, [524, 14, 32, 28], 0);
    add(super::chrome::CLOSE, "BUTTON", "Close", WS_TABSTOP | BS_OWNERDRAW as u32, [560, 14, 32, 28], 0);
    add(ID_MODE, "STATIC", "Waiting", 0, [20, 68, 568, 24], 0);
    if !read_only {
        add(ID_AUTOSTART, "BUTTON", "A&utostart", WS_TABSTOP | BS_AUTOCHECKBOX as u32, [624,68,108,26], 0);
    }
    add(702, "STATIC", "Sensor", 0, [20, 104, 76, 18], 4);
    add(703, "STATIC", "Temp", 0, [108, 104, 140, 18], 4);
    add(704, "STATIC", "RPM", 0, [264, 104, 108, 18], 4);
    add(705, "STATIC", "Set %", 0, [380, 104, 100, 18], 4);
    add(712, "STATIC", "EC %", 0, [492, 104, 96, 18], 4);
    add(706, "STATIC", "CPU", 0, [20, 140, 72, 24], 1);
    add(ID_CPU, "STATIC", "--", 0, [108, 130, 140, 38], 2);
    add(ID_RPM, "STATIC", "--", 0, [264, 140, 108, 24], 1);
    add(ID_DUTY, "STATIC", "--", 0, [380, 140, 100, 24], 1);
    add(ID_CPU_EC, "STATIC", "--", 0, [492, 140, 96, 24], 1);
    add(707, "STATIC", "GPU", 0, [20, 184, 72, 24], 1);
    add(ID_GPU, "STATIC", "--", 0, [108, 174, 140, 38], 2);
    add(ID_GPU_RPM, "STATIC", "--", 0, [264, 184, 108, 24], 1);
    add(ID_GPU_DUTY, "STATIC", "--", 0, [380, 184, 100, 24], 1);
    add(ID_GPU_EC, "STATIC", "--", 0, [492, 184, 96, 24], 1);
    if read_only {
        add(ID_FN_LBL, "STATIC", "Curve f(T)", 0, [20, 236, 80, 24], 0);
        add(ID_FN_CUR, "EDIT", "Active: --", WS_TABSTOP | ES_READONLY as u32 | ES_AUTOHSCROLL as u32,
            [108, 230, 480, 32], 1);
        add(ID_RESULT, "STATIC", "Read-only.", 0,
            [20, 278, 568, 28], 0);
        add(ID_EXIT, "BUTTON", "E&xit tray", WS_TABSTOP | BS_OWNERDRAW as u32, [20, 348, 148, 32], 0);
        add(709, "STATIC", "Telemetry only", SS_RIGHT as u32, [176, 356, 412, 18], 4);
        return v;
    }
    add(ID_HISTORY_TITLE,"STATIC","History",0,[20,228,180,22],1);
    add(ID_HISTORY_STATUS,"STATIC","Waiting",0,[212,232,350,18],4);
    add(ID_HISTORY,"BUTTON","Full &history",WS_TABSTOP|BS_OWNERDRAW as u32,[584,226,148,28],0);
    add(711,"STATIC","Fan control",0,[36,450,240,26],3);
    add(ID_CONTROL,"BUTTON","&On",WS_TABSTOP|BS_AUTOCHECKBOX as u32,[632,448,84,28],0);
    add(ID_UNIFY,"BUTTON","&Link fans",WS_TABSTOP|BS_AUTOCHECKBOX as u32,[36,492,520,26],0);
    add(ID_FN_LBL,"STATIC","Curve f(T) / duty %",0,[36,528,520,22],0);
    add(ID_FN_EDIT,"EDIT","",WS_TABSTOP|WS_BORDER|ES_AUTOHSCROLL as u32,[36,556,400,32],1);
    add(ID_APPLY,"BUTTON","&Apply",WS_TABSTOP|BS_OWNERDRAW as u32,[448,556,72,32],0);
    add(ID_RAMP_HINT,"STATIC","Up: instant",0,[36,604,520,24],0);
    add(ID_RAMP_DIAL,"BUTTON","",WS_TABSTOP|BS_OWNERDRAW as u32,[566,512,120,120],0);
    add(714,"STATIC","Ramp-down",windows_sys::Win32::System::SystemServices::SS_CENTER as u32,[566,482,120,22],0);
    // Legacy IDs retain the command/data routes, but have no visible input or tab stop.
    for (id,class,text) in [(ID_VIEW_MAIN,"BUTTON","Main"),(ID_CURVE,"BUTTON","Curve"),
        (ID_AUTO,"BUTTON","EC auto"),(ID_RAMP_RATE,"EDIT",""),(ID_RAMP_APPLY,"BUTTON","Set"),
        (ID_REG_LBL,"STATIC","EC probe"),(ID_REG_EDIT,"EDIT",""),(ID_VAL_EDIT,"EDIT",""),
        (ID_READ,"BUTTON","Read"),(ID_WRITE,"BUTTON","Write"),(708,"STATIC","Hex + value; confirm writes."),
        (710,"STATIC","Value"),(ID_HISTORY_CPU,"STATIC","CPU"),(ID_HISTORY_GPU,"STATIC","GPU"),
        (ID_FN_CUR,"EDIT",""),(715,"STATIC","")] {
        add(id,class,text,if class=="EDIT" {ES_AUTOHSCROLL as u32} else {0},
            if matches!(id, ID_FN_CUR | 715) {[36,640,1,1]} else {[0,0,1,1]},0);
    }
    add(ID_RESULT,"STATIC","Live changes are not saved.",0,[32,666,688,40],1);
    add(ID_EXIT,"BUTTON","E&xit tray",WS_TABSTOP|BS_OWNERDRAW as u32,[20,724,148,28],0);
    add(ID_SAVE,"BUTTON","Sa&ve settings",WS_TABSTOP|BS_OWNERDRAW as u32,[256,724,240,28],0);
    add(ID_KILL_SVC,"BUTTON","S&top service",WS_TABSTOP|BS_OWNERDRAW as u32,[584,724,148,28],0);
    for c in &mut v {
        match c.id {
            ID_SERVICE => c.rect=[404,22,244,20],
            super::chrome::MINIMIZE => c.rect=[668,14,32,28],
            super::chrome::CLOSE => c.rect=[708,14,32,28],
            ID_MODE => c.rect[2]=588,
            704|ID_RPM|ID_GPU_RPM => {c.rect[0]=300;c.rect[2]=124;},
            705|ID_DUTY|ID_GPU_DUTY => {c.rect[0]=452;c.rect[2]=120;},
            712|ID_CPU_EC|ID_GPU_EC => {c.rect[0]=596;c.rect[2]=136;},
            _=>{}
        }
    }
    v
}

pub unsafe fn create(hwnd: HWND) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let a = Box::new(Assets { dpi, background: CreateSolidBrush(BG), surface: CreateSolidBrush(FACE),
        inactive:CreateSolidBrush(super::theme::DISABLED_FACE),
        fonts: [font(15, "Segoe UI", dpi), font(16, "Consolas", dpi), font(28, "Consolas", dpi),
            font(22, "Segoe UI", dpi), super::theme::weighted_font(12, dpi, 600)] });
    SetPropW(hwnd, wide(PROP).as_ptr(), Box::into_raw(a) as _);
    let dark: i32 = 1;
    DwmSetWindowAttribute(hwnd, 20, &dark, 4);
    DwmSetWindowAttribute(hwnd, 33, &dark, 4); // DWMWCP_DONOTROUND.
    for c in controls() {
        let [x, y, w, h] = c.rect;
        let child = CreateWindowExW(0, wide(c.class).as_ptr(), wide(c.text).as_ptr(),
            WS_CHILD | if hidden(c.id) { 0 } else { WS_VISIBLE } | c.style,
            scale(x, dpi), scale(y, dpi), scale(w, dpi), scale(h, dpi),
            hwnd, c.id as isize as _, GetModuleHandleW(std::ptr::null()), std::ptr::null());
        SendMessageW(child, WM_SETFONT, assets(hwnd).fonts[c.font] as usize, 1);
        if c.class == "BUTTON" {
            SetWindowTheme(child, wide("").as_ptr(), wide("").as_ptr());
            super::widgets::install(child);
        }
        if c.id == ID_FN_EDIT { super::widgets::install_curve_placeholder(child); }
        if c.class == "EDIT" && c.id != ID_FN_CUR {
            SendMessageW(child, 0x00C5, if c.id == ID_FN_EDIT { 255 } else if c.id == ID_RAMP_RATE { 12 } else { 4 }, 0); // EM_SETLIMITTEXT
        }
    }
    let dial_name=wide("Ramp-down rate");
    SetWindowTextW(GetDlgItem(hwnd,ID_RAMP_DIAL),dial_name.as_ptr());

    SetTimer(hwnd, TIMER_REFRESH, 1000, None);
}

pub unsafe fn destroy(hwnd: HWND) {
    let p = RemovePropW(hwnd, wide(PROP).as_ptr()) as *mut Assets;
    if !p.is_null() { drop(Box::from_raw(p)); }
}

pub unsafe fn layout(hwnd: HWND) {
    let a = assets(hwnd);
    for c in controls() {
        let [x, y, w, h] = c.rect;
        MoveWindow(GetDlgItem(hwnd, c.id), scale(x, a.dpi), scale(y, a.dpi), scale(w, a.dpi), scale(h, a.dpi), 1);
    }
    super::history::layout_child(hwnd);
}

pub unsafe fn dpi_changed(hwnd: HWND, dpi: u32) {
    let a = &mut *(GetPropW(hwnd, wide(PROP).as_ptr()) as *mut Assets);
    let old = a.fonts;
    a.dpi = dpi;
    a.fonts = [font(15, "Segoe UI", dpi), font(16, "Consolas", dpi), font(28, "Consolas", dpi),
        font(22, "Segoe UI", dpi), super::theme::weighted_font(12, dpi, 600)];
    for c in controls() { SendMessageW(GetDlgItem(hwnd, c.id), WM_SETFONT, a.fonts[c.font] as usize, 1); }
    for f in old { DeleteObject(f); }
    super::history::change_dpi_for_main(hwnd,dpi);
    layout(hwnd);
    InvalidateRect(hwnd, std::ptr::null(), 1);
}

/// Presentation grace never changes the HWND's disabled state or command gate.
pub(super) unsafe fn retains_control_paint(child: HWND) -> bool {
    let parent = GetParent(child);
    if GetPropW(parent, wide(PROP).as_ptr()).is_null() { return false; }
    let Some(state) = super::app(parent) else { return false; };
    if !state.holding_display() { return false; }
    match GetDlgCtrlID(child) {
        ID_CONTROL => true,
        ID_UNIFY | ID_FN_EDIT | ID_APPLY | ID_FN_CUR | ID_RAMP_DIAL =>
            SendMessageW(GetDlgItem(parent, ID_CONTROL), BM_GETCHECK, 0, 0) != 0
                && (GetDlgCtrlID(child) != ID_RAMP_DIAL
                    || state.ramp_rate.try_lock().ok().is_some_and(|rate| rate.is_ok())),
        ID_SAVE => !state.read_only && !crate::READ_ONLY
            && state.ramp_rate.try_lock().ok().is_some_and(|rate| rate.is_ok()),
        _ => false,
    }
}

pub unsafe fn colors(hwnd: HWND, msg: u32, dc: HDC, child: HWND) -> LRESULT {
    let a = assets(hwnd);
    let id = GetDlgCtrlID(child);
    let inactive_label = !crate::READ_ONLY && matches!(id,711|714|715|ID_FN_LBL|ID_RAMP_HINT)
        && SendMessageW(GetDlgItem(hwnd,ID_CONTROL),BM_GETCHECK,0,0)==0;
    let enabled_paint = IsWindowEnabled(child) != 0 || retains_control_paint(child);
    let color = if enabled_paint && !inactive_label {
        match id {
            ID_CPU | ID_GPU => super::app(hwnd).filter(|s| s.display_available())
                .map(|s| { let t = s.snapshot(); temperature_color(if id == ID_CPU { t.cpu_temp } else { t.gpu_temp }, id == ID_GPU) })
                .unwrap_or(MUTED),
            ID_SERVICE => ACCENT,
            701..=705 | 709 | 712 | ID_FN_CUR | ID_HISTORY_STATUS | ID_HISTORY_CPU | ID_HISTORY_GPU => MUTED,
            _ => TEXT }
    } else { super::theme::DISABLED };
    SetTextColor(dc, color);
    if inactive_label || (!crate::READ_ONLY && !enabled_paint && matches!(id,ID_FN_EDIT|ID_FN_CUR|ID_UNIFY)) {
        SetBkColor(dc,super::theme::DISABLED_FACE);return a.inactive as isize;
    }
    if msg == WM_CTLCOLOREDIT || (matches!(id,ID_FN_EDIT|ID_FN_CUR) && enabled_paint)
        || (id == ID_RESULT && !crate::READ_ONLY) { SetBkColor(dc, FACE); a.surface as isize }
    else { SetBkColor(dc, BG); a.background as isize }
}

pub fn select(hwnd: HWND, id: i32, selected: bool) { unsafe {
    let child = GetDlgItem(hwnd, id);
    if child.is_null() { return; }
    SetPropW(child, wide(SELECTED).as_ptr(), selected as usize as _);
    InvalidateRect(child, std::ptr::null(), 0);
} }

pub unsafe fn button(item: &DRAWITEMSTRUCT) {
    if super::chrome::button(item) { return; }
    if item.CtlID as i32 == ID_RAMP_DIAL { draw_ramp_dial(item); return; }
    let dc = item.hDC;
    let mut r = item.rcItem;
    let selected = !GetPropW(item.hwndItem, wide(SELECTED).as_ptr()).is_null();
    let down = item.itemState & ODS_SELECTED != 0;
    let disabled = item.itemState & ODS_DISABLED != 0 && !retains_control_paint(item.hwndItem);
    let fill = CreateSolidBrush(if down { EDGE } else { FACE });
    FillRect(dc, &r, fill);
    DeleteObject(fill);
    let border = CreateSolidBrush(if selected || (!disabled && super::widgets::hot(item.hwndItem)) { ACCENT } else { EDGE });
    FrameRect(dc, &r, border);
    DeleteObject(border);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, if disabled { super::theme::DISABLED } else if item.CtlID == ID_KILL_SVC as u32 { WARNING }
        else if selected { ACCENT } else { TEXT });
    let mut b = [0u16; 256];
    let n = GetWindowTextW(item.hwndItem, b.as_mut_ptr(), b.len() as i32);
    let old = SelectObject(dc, SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as _);
    DrawTextW(dc, b.as_ptr(), n, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | super::widgets::text_flags(item.hwndItem));
    SelectObject(dc, old);
    if item.itemState & ODS_FOCUS != 0 && SendMessageW(item.hwndItem,WM_QUERYUISTATE,0,0) as u32 & UISF_HIDEFOCUS == 0 {
        InflateRect(&mut r, -4, -4);
        super::widgets::focus_outline(dc, &r);
    }
}

fn ramp_display_value(input: &str) -> String {
    super::parse_ramp_rate(input).map(super::widgets::dial_label).unwrap_or_else(|| "--".into())
}

unsafe fn draw_ramp_dial(item: &DRAWITEMSTRUCT) {
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    let mut r = item.rcItem;
    let dpi = GetDpiForWindow(item.hwndItem).max(96);
    let size = (r.right-r.left).min(r.bottom-r.top);
    let cx = (r.left+r.right)/2;
    let cy = (r.top+r.bottom)/2;
    let radius = size/2-scale(3,dpi);
    let parent = GetParent(item.hwndItem);
    // Disconnect disables the control, but its last applied/read-back rate remains
    // useful context; do not replace it with an empty dial when telemetry goes stale.
    let input = super::get_text(parent, ID_RAMP_RATE);
    let position = super::parse_ramp_rate(&input).map(super::widgets::dial_position);
    // A single missed packet disables input immediately but retains the painted
    // dial through the short display grace; sustained loss gets stale colors.
    let holding = retains_control_paint(item.hwndItem);
    let disabled = item.itemState & ODS_DISABLED != 0 && !holding;
    let accent=if disabled {super::theme::DISABLED}else{ACCENT};
    let muted=if disabled {super::theme::DISABLED}else{MUTED};
    let background=if disabled {super::theme::DISABLED_FACE}else{BG};
    let edge = if disabled { muted } else if item.itemState & ODS_FOCUS != 0
        || super::widgets::hot(item.hwndItem) { ACCENT } else { EDGE };
    SelectObject(dc, GetStockObject(DC_PEN));
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc,background);
    FillRect(dc,&r,GetStockObject(DC_BRUSH));
    SetDCPenColor(dc, edge);
    SetDCBrushColor(dc, if disabled {background}else{FACE});
    Ellipse(dc,cx-radius,cy-radius,cx+radius+1,cy+radius+1);
    let mut tick = 1;
    while tick <= 50 {
        let angle = (135.0 + (tick as f64 - 1.0) / 49.0 * 270.0).to_radians();
        let outer = radius-scale(4,dpi);
        let inner = outer-scale(5,dpi);
        SetDCPenColor(dc,if position.is_some_and(|position| tick as f64 <= position) { accent } else { muted });
        MoveToEx(dc,cx+(angle.cos()*inner as f64).round() as i32,
            cy+(angle.sin()*inner as f64).round() as i32,std::ptr::null_mut());
        LineTo(dc,cx+(angle.cos()*outer as f64).round() as i32,
            cy+(angle.sin()*outer as f64).round() as i32);
        tick+=1;
    }
    if let Some(position) = position {
        let needle_angle = (135.0+(position-1.0)/49.0*270.0).to_radians();
        let inner = radius/2;
        let outer = radius-scale(12,dpi);
        SetDCPenColor(dc,accent);
        MoveToEx(dc,cx+(needle_angle.cos()*inner as f64).round() as i32,
            cy+(needle_angle.sin()*inner as f64).round() as i32,std::ptr::null_mut());
        LineTo(dc,cx+(needle_angle.cos()*outer as f64).round() as i32,
            cy+(needle_angle.sin()*outer as f64).round() as i32);
    }
    SetDCPenColor(dc,edge);
    SetDCBrushColor(dc,background);
    let hub=radius/2-scale(2,dpi);
    Ellipse(dc,cx-hub,cy-hub,cx+hub+1,cy+hub+1);
    let value=ramp_display_value(&input);
    r.left=cx-hub; r.right=cx+hub;
    r.top=cy-scale(9,dpi); r.bottom=cy+scale(10,dpi);
    SetBkMode(dc,TRANSPARENT as i32);
    SetTextColor(dc,if disabled {muted} else {TEXT});
    let font=assets(parent).fonts[1];
    let old=SelectObject(dc,font);
    let text=wide(&value);
    DrawTextW(dc,text.as_ptr(),text.len() as i32-1,&mut r,DT_CENTER|DT_VCENTER|DT_SINGLELINE|DT_NOPREFIX);
    SelectObject(dc,old);
    if let Some(position) = position {
        let needle_angle = (135.0+(position-1.0)/49.0*270.0).to_radians();
        let marker_radius=scale(5,dpi);
        let orbit=radius-scale(9,dpi);
        let mx=cx+(needle_angle.cos()*orbit as f64).round() as i32;
        let my=cy+(needle_angle.sin()*orbit as f64).round() as i32;
        SetDCPenColor(dc,accent);
        SetDCBrushColor(dc,accent);
        Ellipse(dc,mx-marker_radius,my-marker_radius,mx+marker_radius+1,my+marker_radius+1);
    }
    if item.itemState & ODS_FOCUS != 0 && SendMessageW(item.hwndItem,WM_QUERYUISTATE,0,0) as u32 & UISF_HIDEFOCUS == 0 {
        let mut focus=item.rcItem;
        InflateRect(&mut focus,-scale(2,dpi),-scale(2,dpi));
        super::widgets::focus_outline(dc,&focus);
    }
    RestoreDC(dc,saved);
}

pub unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    draw_panel(hwnd, dc);
    EndPaint(hwnd, &ps);
}

unsafe fn draw_panel(hwnd: HWND, dc: HDC) {
    let a = assets(hwnd);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    FillRect(dc, &client, a.background);
    super::chrome::paint_frame(hwnd, dc);
    DrawIconEx(dc, scale(20, a.dpi), scale(20, a.dpi), crate::icons::app_icon(),
        scale(20, a.dpi), scale(20, a.dpi), 0, std::ptr::null_mut(), DI_NORMAL);
    let pen = CreatePen(PS_SOLID, 1, EDGE);
    let old = SelectObject(dc, pen);
    let dividers: &[i32] = if crate::READ_ONLY { &[56,216,336] } else { &[56,216] };
    for &y in dividers {
        MoveToEx(dc, scale(20, a.dpi), scale(y, a.dpi), std::ptr::null_mut());
        LineTo(dc, scale(WIDTH-20, a.dpi), scale(y, a.dpi));
    }
    SelectObject(dc, old);
    DeleteObject(pen);
    // Fixed industrial marks in existing gutters, never meters or telemetry.
    let marks = if crate::READ_ONLY { [44, 218] } else { [44, 424] };
    for y in marks {
        super::theme::barcode(dc, WIDTH-108, y, a.dpi);
    }
    super::history::paint_inline(hwnd,dc,a.fonts[4],a.background);
    if !crate::READ_ONLY {
        let status=RECT {left:scale(20,a.dpi),top:scale(658,a.dpi),right:scale(732,a.dpi),bottom:scale(712,a.dpi)};
        FillRect(dc,&status,a.surface);
        let border=CreateSolidBrush(EDGE);FrameRect(dc,&status,border);DeleteObject(border);
        let r=RECT {left:scale(20,a.dpi),top:scale(438,a.dpi),right:scale(732,a.dpi),bottom:scale(640,a.dpi)};
        let active=SendMessageW(GetDlgItem(hwnd,ID_CONTROL),BM_GETCHECK,0,0)!=0;
        if !active {FillRect(dc,&r,a.inactive);}
        let border=CreateSolidBrush(if active {EDGE}else{super::theme::DISABLED});
        FrameRect(dc,&r,border);DeleteObject(border);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ramp_hint_has_bottom_padding_inside_the_control_frame() {
        let full = controls_for(false);
        let hint = full.iter().find(|c| c.id == ID_RAMP_HINT).unwrap();
        for dpi in [96, 120, 144, 192] {
            assert!(scale(hint.rect[1] + hint.rect[3] + 12, dpi) <= scale(640, dpi),
                "ramp hint crosses the frame at {dpi} DPI");
        }
    }

    #[test]
    fn curve_apply_is_grouped_and_the_knob_centers_in_the_remaining_space() {
        let full = controls_for(false);
        let rect = |id| full.iter().find(|c| c.id == id).unwrap().rect;
        let curve = rect(ID_FN_EDIT);
        let apply = rect(ID_APPLY);
        let dial = rect(ID_RAMP_DIAL);
        for dpi in [96, 120, 144, 192] {
            assert_eq!(scale(apply[0] - curve[0] - curve[2], dpi), scale(12, dpi),
                "Apply must sit next to Curve, not next to Ramp-down");
            let left_gap = scale(dial[0], dpi) - scale(apply[0] + apply[2], dpi);
            let right_gap = scale(732, dpi) - scale(dial[0] + dial[2], dpi);
            assert!((left_gap - right_gap).abs() <= 1, "knob is off-center at {dpi} DPI");
        }
    }

    #[test]
    fn compact_status_keeps_two_lines_and_a_tight_footer_gap() {
        let full = controls_for(false);
        let result = full.iter().find(|c| c.id == ID_RESULT).unwrap();
        assert_eq!(result.rect[3], 40, "status text area is unnecessarily tall");
        for id in [ID_EXIT, ID_SAVE, ID_KILL_SVC] {
            assert_eq!(full.iter().find(|c| c.id == id).unwrap().rect[1], 724);
        }
        if crate::READ_ONLY { return; }
        unsafe {
            let host = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("compact-status").as_ptr(),
                WS_OVERLAPPED, 0, 0, WIDTH, HEIGHT, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(host);
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            for dpi in [96, 120, 144, 192] {
                dpi_changed(host, dpi);
                SetWindowPos(host, std::ptr::null_mut(), 0, 0, scale(WIDTH, dpi), scale(HEIGHT, dpi),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                let bitmap = CreateCompatibleBitmap(screen, scale(WIDTH, dpi), scale(HEIGHT, dpi));
                let old = SelectObject(dc, bitmap);
                let old_font = SelectObject(dc, assets(host).fonts[1]);
                let mut metrics: TEXTMETRICW = std::mem::zeroed();
                assert_ne!(GetTextMetricsW(dc, &mut metrics), 0);
                assert!(2 * metrics.tmHeight <= scale(result.rect[3], dpi),
                    "two lines clip at {dpi} DPI: line height {}", metrics.tmHeight);
                // The virtual-DPI canvas may exceed the desktop's hidden-HWND size limit.
                let canvas = RECT { left: 0, top: 0, right: scale(WIDTH, dpi), bottom: scale(HEIGHT, dpi) };
                FillRect(dc, &canvas, assets(host).background);
                draw_panel(host, dc);
                assert_eq!(GetPixel(dc, scale(20, dpi), scale(712, dpi) - 1), EDGE,
                    "status frame must end at the compact bottom edge");
                assert_eq!(GetPixel(dc, scale(20, dpi), scale(712, dpi)), BG);
                SelectObject(dc, old_font);
                SelectObject(dc, old); DeleteObject(bitmap);
            }
            ReleaseDC(std::ptr::null_mut(), screen); DeleteDC(dc);
            destroy(host); DestroyWindow(host);
        }
    }

    #[test]
    fn autostart_uses_reserved_mode_row_space_without_moving_existing_controls() {
        let full = controls_for(false);
        let control = |id| full.iter().find(|c| c.id == id);
        let startup = control(520).expect("full client needs an Autostart checkbox");
        assert_eq!(startup.text, "A&utostart");
        assert_eq!(startup.style & (WS_TABSTOP | BS_AUTOCHECKBOX as u32), WS_TABSTOP | BS_AUTOCHECKBOX as u32);
        assert_eq!(startup.rect, [624,68,108,26]);
        assert_eq!(control(ID_MODE).unwrap().rect, [20,68,588,24]);
        assert_eq!(control(ID_OVERLAY).unwrap().rect, [316,20,78,26]);
        assert_eq!(control(ID_SERVICE).unwrap().rect, [404,22,244,20]);
        assert!(!controls_for(true).iter().any(|c| c.id == 520), "observer must not gain startup controls");
        for dpi in [96,120,144,192] {
            let rect = startup.rect.map(|n| scale(n,dpi));
            assert_eq!(scale(752,dpi) - rect[0] - rect[2], scale(20,dpi));
            for other in full.iter().filter(|c| c.id != 520 && !hidden(c.id)) {
                let r = other.rect.map(|n| scale(n,dpi));
                assert!(rect[0]+rect[2] <= r[0] || r[0]+r[2] <= rect[0]
                    || rect[1]+rect[3] <= r[1] || r[1]+r[3] <= rect[1],
                    "Autostart overlaps control {} at {dpi} DPI", other.id);
            }
        }
    }

    #[test]
    fn latest_control_layout_removes_redundant_copy_and_aligns_the_knob() {
        let full = controls_for(false);
        let control = |id| full.iter().find(|c| c.id == id).unwrap();
        assert_eq!(control(ID_HISTORY_TITLE).text, "History");
        assert!(!full.iter().any(|c| c.text.contains("Active:")));
        let dial = control(ID_RAMP_DIAL).rect;
        let apply = control(ID_APPLY).rect;
        let title = control(714).rect;
        assert!(apply[0] + apply[2] <= dial[0] || dial[0] + dial[2] <= apply[0]
            || apply[1] + apply[3] <= dial[1] || dial[1] + dial[3] <= apply[1],
            "Apply must not cover the rotary control");
        assert_eq!(title[0] * 2 + title[2], dial[0] * 2 + dial[2]);
        assert!(title[1] + title[3] <= dial[1], "Ramp-down belongs above the knob");
        assert!(!full.iter().any(|c| c.text == "pp/s"), "units belong in the knob display");
        assert!(control(ID_RESULT).rect[3] >= 32, "status needs two readable lines");
        assert!(control(ID_FN_EDIT).rect[2] <= 420, "the formula input should be shorter");
        unsafe {
            let host = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("latest-layout").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(host);
            if !crate::READ_ONLY {
                let legacy = GetDlgItem(host, ID_FN_CUR);
                assert!(!legacy.is_null());
                assert_eq!(GetWindowLongW(legacy, GWL_STYLE) as u32 & (WS_VISIBLE | WS_TABSTOP), 0);
            }
            destroy(host); DestroyWindow(host);
        }
    }

    #[test]
    fn main_panel_barcodes_are_restrained_static_marks_outside_controls() {
        unsafe {
            let host=CreateWindowExW(0,wide("STATIC").as_ptr(),wide("barcode-test").as_ptr(),WS_OVERLAPPED,
                0,0,WIDTH,HEIGHT,std::ptr::null_mut(),std::ptr::null_mut(),GetModuleHandleW(std::ptr::null()),std::ptr::null());
            assert!(!host.is_null());
            create(host);
            let state=Box::new(Arc::new(AppState::new()));
            SetWindowLongPtrW(host,GWLP_USERDATA,&*state as AppPtr as isize);
            for dpi in [96,120,144,192] {
                dpi_changed(host,dpi);
                let bounds=RECT {left:0,top:0,right:scale(WIDTH,dpi),bottom:scale(HEIGHT,dpi)};
                SetWindowPos(host,std::ptr::null_mut(),0,0,bounds.right,bounds.bottom,SWP_NOZORDER|SWP_NOACTIVATE);
                let dc=CreateCompatibleDC(std::ptr::null_mut());
                let screen=GetDC(std::ptr::null_mut());
                let bitmap=CreateCompatibleBitmap(screen,bounds.right,bounds.bottom);
                ReleaseDC(std::ptr::null_mut(),screen);
                assert!(!dc.is_null() && !bitmap.is_null());
                let old=SelectObject(dc,bitmap);
                let mut reference:Vec<Vec<u32>>=Vec::new();
                for duty in [0,25,73,100,255] {
                    {
                        let mut snapshot=state.snapshot.lock().unwrap();
                        snapshot.cpu_duty=duty;
                        snapshot.gpu_duty=duty;
                        snapshot.cpu_temp=duty;
                        snapshot.gpu_temp=duty;
                    }
                    state.telemetry_ready.store(duty!=255,Ordering::SeqCst);
                    SendMessageW(GetDlgItem(host,ID_CONTROL),BM_SETCHECK,(duty%2) as usize,0);
                    draw_panel(host,dc);
                    let mut marks=Vec::new();
                    for y in [44,if crate::READ_ONLY {218} else {424}] {
                        let rect=RECT {left:scale(WIDTH-108,dpi),top:scale(y,dpi),
                            right:scale(WIDTH-20,dpi),bottom:scale(y+10,dpi)};
                        for control in controls().iter().filter(|c|!hidden(c.id)) {
                            let [x,cy,w,h]=control.rect.map(|n|scale(n,dpi));
                            assert!(x+w<=rect.left || x>=rect.right || cy+h<=rect.top || cy>=rect.bottom,
                                "barcode overlaps native control {} at {dpi} DPI",control.id);
                        }
                        let pixels:Vec<_>=(rect.top..rect.bottom).flat_map(|y|
                            (rect.left..rect.right).map(move |x|GetPixel(dc,x,y))).collect();
                        assert!(pixels.contains(&MUTED),"main panel barcode disappeared at {dpi} DPI");
                        assert!(pixels.contains(&BG),"barcode must retain separated bars, not become a meter");
                        assert!(pixels.iter().all(|pixel|matches!(*pixel,BG|MUTED)),
                            "barcode must use only the subdued decoration color");
                        marks.push(pixels);
                    }
                    if reference.is_empty() { reference=marks; }
                    else { assert_eq!(marks,reference,"barcode must not encode telemetry or control state"); }
                }
                let mut children=0;
                let mut child=GetWindow(host,GW_CHILD);
                while !child.is_null() { children+=1;child=GetWindow(child,GW_HWNDNEXT); }
                assert_eq!(children,controls().len(),"decoration must not add focusable HWNDs");
                SelectObject(dc,old);DeleteObject(bitmap);DeleteDC(dc);
            }
            SetWindowLongPtrW(host,GWLP_USERDATA,0);
            destroy(host);DestroyWindow(host);
        }
    }
    #[test]
    fn focused_buttons_show_a_cue_only_after_keyboard_navigation_reveals_it() {
        unsafe {
            let host=CreateWindowExW(0,wide("STATIC").as_ptr(),wide("focus-style").as_ptr(),WS_OVERLAPPED,
                0,0,800,900,std::ptr::null_mut(),std::ptr::null_mut(),GetModuleHandleW(std::ptr::null()),std::ptr::null());
            create(host);
            let child=GetDlgItem(host,ID_EXIT);
            SendMessageW(host,WM_CHANGEUISTATE,(UIS_SET|UISF_HIDEFOCUS<<16) as usize,0);
            assert_ne!(SendMessageW(child,WM_QUERYUISTATE,0,0) as u32 & UISF_HIDEFOCUS,0);
            let screen=GetDC(std::ptr::null_mut());
            let dc=CreateCompatibleDC(screen);
            let bitmap=CreateCompatibleBitmap(screen,200,40);
            ReleaseDC(std::ptr::null_mut(),screen);
            let old=SelectObject(dc,bitmap);
            button(&DRAWITEMSTRUCT {CtlID:ID_EXIT as u32,hwndItem:child,hDC:dc,
                itemState:ODS_FOCUS,rcItem:RECT{left:0,top:0,right:200,bottom:40},..std::mem::zeroed()});
            let hidden:Vec<_>=(5..195).map(|x|GetPixel(dc,x,4)).collect();
            SendMessageW(host,WM_CHANGEUISTATE,(UIS_CLEAR|UISF_HIDEFOCUS<<16) as usize,0);
            button(&DRAWITEMSTRUCT {CtlID:ID_EXIT as u32,hwndItem:child,hDC:dc,
                itemState:ODS_FOCUS,rcItem:RECT{left:0,top:0,right:200,bottom:40},..std::mem::zeroed()});
            let revealed:Vec<_>=(5..195).map(|x|GetPixel(dc,x,4)).collect();
            SelectObject(dc,old);DeleteObject(bitmap);DeleteDC(dc);
            destroy(host);DestroyWindow(host);
            assert!(hidden.iter().all(|color|*color!=ACCENT),"mouse focus must not paint the accent cue");
            assert!(revealed.iter().all(|color|*color==ACCENT),"keyboard focus cue should remain available");
        }
    }
    #[test]
    fn off_control_labels_render_muted_on_inactive_surface() {
        if crate::READ_ONLY { return; }
        unsafe {
            let hwnd=CreateWindowExW(0,wide("STATIC").as_ptr(),wide("muted-labels").as_ptr(),WS_OVERLAPPED,
                0,0,800,900,std::ptr::null_mut(),std::ptr::null_mut(),GetModuleHandleW(std::ptr::null()),std::ptr::null());
            create(hwnd);
            let dc=CreateCompatibleDC(std::ptr::null_mut());
            for id in [711,714,715,ID_FN_LBL,ID_RAMP_HINT] {
                let child=GetDlgItem(hwnd,id);
                assert_ne!(IsWindowEnabled(child),0,"static label {id} needs enabled owner color rendering");
                colors(hwnd,WM_CTLCOLORSTATIC,dc,child);
                assert_eq!(GetTextColor(dc),super::super::theme::DISABLED,"static label {id} is not muted");
                assert_eq!(GetBkColor(dc),super::super::theme::DISABLED_FACE);
            }
            DeleteDC(dc);destroy(hwnd);DestroyWindow(hwnd);
        }
    }

    #[test]
    fn ramp_display_never_reports_unlimited_for_unknown_data() {
        assert_eq!(ramp_display_value(""), "--");
        assert_eq!(ramp_display_value("bad"), "--");
        assert_eq!(ramp_display_value("0"), "Unlim");
        assert_eq!(ramp_display_value("12.5"), "12.5");
    }

    #[test]
    fn one_missed_packet_preserves_all_fan_control_paint_while_actions_are_disabled() {
        if crate::READ_ONLY { return; }
        unsafe {
            unsafe extern "system" fn paint_host(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                match msg {
                    WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => colors(hwnd, msg, w as HDC, l as HWND),
                    WM_DRAWITEM => { button(&*(l as *const DRAWITEMSTRUCT)); 1 }
                    _ => DefWindowProcW(hwnd, msg, w, l),
                }
            }
            let class = wide("paveconel_retained_control_paint_fixture");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(paint_host),
                hInstance: GetModuleHandleW(std::ptr::null()), lpszClassName: class.as_ptr(),
                ..std::mem::zeroed() });
            let host = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class.as_ptr(), wide("retained-control-paint").as_ptr(),
                WS_POPUP, -30000, -30000, WIDTH, HEIGHT, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!host.is_null());
            create(host);
            // Native update regions require a visible window; keep this nonactivating
            // tool fixture off-screen rather than interacting with the live client.
            ShowWindow(host, SW_SHOWNOACTIVATE);
            let state = Box::new(Arc::new(AppState::new()));
            state.running.store(true, Ordering::SeqCst);
            *state.ramp_rate.lock().unwrap() = Ok(2.0);
            SetWindowLongPtrW(host, GWLP_USERDATA, &*state as AppPtr as isize);
            let sample = Snapshot { cpu_temp: 75, gpu_temp: 50, mode: 1, unify: true,
                curve: "(T - 45) * (T - 45) / 12".into(), ..Snapshot::default() };
            update_telemetry(&state, Some(sample.clone())); refresh(host, &state);
            let ids = [ID_CONTROL, ID_UNIFY, ID_FN_EDIT, ID_APPLY, ID_SAVE, ID_RAMP_DIAL];
            let render = |id| {
                let child = GetDlgItem(host, id);
                let mut rect: RECT = std::mem::zeroed(); GetClientRect(child, &mut rect);
                let screen = GetDC(std::ptr::null_mut()); let dc = CreateCompatibleDC(screen);
                let bitmap = CreateCompatibleBitmap(screen, rect.right, rect.bottom);
                ReleaseDC(std::ptr::null_mut(), screen);
                let old = SelectObject(dc, bitmap);
                FillRect(dc, &rect, assets(host).background);
                if matches!(id, ID_APPLY | ID_SAVE | ID_RAMP_DIAL) {
                    button(&DRAWITEMSTRUCT { CtlID: id as u32, hwndItem: child, hDC: dc, rcItem: rect,
                        itemState: if IsWindowEnabled(child) == 0 { ODS_DISABLED } else { 0 },
                        ..std::mem::zeroed() });
                } else { SendMessageW(child, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize); }
                let pixels = (0..rect.bottom).flat_map(|y| (0..rect.right).map(move |x| GetPixel(dc,x,y))).collect::<Vec<_>>();
                SelectObject(dc, old); DeleteObject(bitmap); DeleteDC(dc); pixels
            };
            let before = ids.map(render);
            update_telemetry(&state, None); refresh(host, &state);
            let disabled = ids.map(|id| IsWindowEnabled(GetDlgItem(host, id)) == 0);
            let held = ids.map(render);
            let changed: Vec<_> = ids.iter().zip(before.iter().zip(&held))
                .filter_map(|(id,(before,held))| (before != held).then_some(*id)).collect();
            // Printing a child does not establish that a real paint was scheduled.
            for id in ids { ValidateRect(GetDlgItem(host, id), std::ptr::null()); }
            update_telemetry(&state, None); refresh(host, &state);
            let stale_paint_scheduled = ids.map(|id|
                GetUpdateRect(GetDlgItem(host, id), std::ptr::null_mut(), 0) != 0);
            let stale = ids.map(render);
            let stale_marked = get_text(host, ID_SERVICE).contains("LAST SAMPLE");
            update_telemetry(&state, Some(sample)); refresh(host, &state);
            let restored = ids.map(render);
            let enabled = ids.map(|id| IsWindowEnabled(GetDlgItem(host, id)) != 0);
            SetWindowLongPtrW(host, GWLP_USERDATA, 0);
            super::super::history::destroy(host); destroy(host); DestroyWindow(host);
            assert!(disabled.into_iter().all(|value| value), "painting must not re-enable stale actions");
            assert!(changed.is_empty(), "controls turned gray on the first missed packet: {changed:?}");
            assert!(stale_paint_scheduled.into_iter().all(|pending| pending),
                "sustained loss must schedule native repaint, not just support WM_PRINTCLIENT: {stale_paint_scheduled:?}");
            assert!(before.iter().zip(&stale).all(|(live,stale)| live != stale), "sustained loss must look stale");
            assert!(stale_marked);
            assert!(enabled.into_iter().all(|value| value));
            assert_eq!(restored, before, "reconnect must restore live styling");
        }
    }

    #[test]
    fn retained_curve_matches_native_ink_at_supported_dpis_and_scroll_positions() {
        if crate::READ_ONLY { return; }
        unsafe {
            unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                if matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC) { colors(hwnd, msg, w as HDC, l as HWND) }
                else { DefWindowProcW(hwnd, msg, w, l) }
            }
            let class = wide("paveconel_retained_curve_dpi_fixture");
            let instance = GetModuleHandleW(std::ptr::null());
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: instance,
                lpszClassName: class.as_ptr(), ..std::mem::zeroed() });
            let host = CreateWindowExW(0, class.as_ptr(), wide("").as_ptr(), WS_POPUP,
                0, 0, WIDTH, HEIGHT, std::ptr::null_mut(), std::ptr::null_mut(), instance, std::ptr::null());
            assert!(!host.is_null());
            create(host);
            let state = Box::new(Arc::new(AppState::new()));
            state.running.store(true, Ordering::SeqCst);
            *state.ramp_rate.lock().unwrap() = Ok(2.0);
            SetWindowLongPtrW(host, GWLP_USERDATA, &*state as AppPtr as isize);
            let edit = GetDlgItem(host, ID_FN_EDIT);
            let sample = Snapshot { mode: 1, curve: "(T - 45) * (T - 45) / 12".into(), ..Snapshot::default() };
            let mut failures = Vec::new();
            for dpi in [96, 120, 144, 192] {
                dpi_changed(host, dpi);
                MoveWindow(edit, 0, 0, scale(400, dpi), scale(32, dpi), 0);
                for scrolled in [false, true] {
                    update_telemetry(&state, Some(sample.clone())); refresh(host, &state);
                    let expression = if scrolled { "(T - 45) + ".repeat(20) + "12" } else { sample.curve.clone() };
                    set_label(host, ID_FN_EDIT, &expression);
                    let foreground = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit);
                    SendMessageW(edit, windows_sys::Win32::UI::Controls::EM_SETSEL,
                        if scrolled { expression.len() } else { 0 }, if scrolled { expression.len() as isize } else { 0 });
                    SendMessageW(edit, windows_sys::Win32::UI::Controls::EM_SCROLLCARET, 0, 0);
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(host);
                    assert_eq!(GetForegroundWindow(), foreground, "hidden fixture must not activate");
                    let first = SendMessageW(edit, windows_sys::Win32::UI::Controls::EM_POSFROMCHAR, 0, 0) as u16 as i16;
                    assert!(!scrolled || first < 0, "fixture did not scroll at {dpi} DPI");
                    let render = || {
                        let mut rect: RECT = std::mem::zeroed(); GetClientRect(edit, &mut rect);
                        let dc = CreateCompatibleDC(std::ptr::null_mut());
                        let mut info: BITMAPINFO = std::mem::zeroed();
                        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                        info.bmiHeader.biWidth = rect.right; info.bmiHeader.biHeight = -rect.bottom;
                        info.bmiHeader.biPlanes = 1; info.bmiHeader.biBitCount = 32;
                        let mut bits = std::ptr::null_mut();
                        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
                        assert!(!dc.is_null() && !bitmap.is_null() && !bits.is_null());
                        let old = SelectObject(dc, bitmap);
                        FillRect(dc, &rect, assets(host).background);
                        SendMessageW(edit, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                        GdiFlush();
                        let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), (rect.right * rect.bottom) as usize)
                            .iter().map(|p| p & 0xffffff).collect::<Vec<_>>();
                        SelectObject(dc, old); DeleteObject(bitmap); DeleteDC(dc); pixels
                    };
                    let live = render();
                    update_telemetry(&state, None); refresh(host, &state);
                    let held = render();
                    assert_eq!(IsWindowEnabled(edit), 0);
                    if live != held {
                        failures.push((dpi, scrolled, first, live.iter().zip(&held).filter(|(a,b)| a != b).count()));
                    }
                }
            }
            SetWindowLongPtrW(host, GWLP_USERDATA, 0);
            super::super::history::destroy(host); destroy(host); DestroyWindow(host);
            UnregisterClassW(class.as_ptr(), instance);
            assert!(failures.is_empty(), "retained ink differs from native (dpi, scrolled, first, changed pixels): {failures:?}");
        }
    }

    #[test]
    fn sustained_telemetry_loss_keeps_values_but_marks_the_panel_stale() {
        if crate::READ_ONLY { return; }
        unsafe {
            let host = CreateWindowExW(0,wide("STATIC").as_ptr(),wide("retained-paint").as_ptr(),WS_OVERLAPPED,
                0,0,800,900,std::ptr::null_mut(),std::ptr::null_mut(),GetModuleHandleW(std::ptr::null()),std::ptr::null());
            create(host);
            let state=Box::new(Arc::new(AppState::new()));
            state.running.store(true,Ordering::SeqCst);
            *state.ramp_rate.lock().unwrap()=Ok(25.5);
            SetWindowLongPtrW(host,GWLP_USERDATA,&*state as AppPtr as isize);
            update_telemetry(&state,Some(Snapshot {cpu_temp:88,gpu_temp:70,mode:1,..Snapshot::default()}));
            refresh(host,&state);
            let screen=GetDC(std::ptr::null_mut());
            let dc=CreateCompatibleDC(screen);
            let bitmap=CreateCompatibleBitmap(screen,120,120);
            ReleaseDC(std::ptr::null_mut(),screen);
            let old=SelectObject(dc,bitmap);
            let render=|| {
                let dial=GetDlgItem(host,ID_RAMP_DIAL);
                draw_ramp_dial(&DRAWITEMSTRUCT {CtlID:ID_RAMP_DIAL as u32,
                    hwndItem:dial,hDC:dc,
                    itemState:if IsWindowEnabled(dial)==0 { ODS_DISABLED } else { 0 },
                    rcItem:RECT{left:0,top:0,right:120,bottom:120},..std::mem::zeroed()});
                (0..120).flat_map(|y|(0..120).map(move |x|GetPixel(dc,x,y))).collect::<Vec<_>>()
            };
            let before=render();
            let inks=[ID_CPU,ID_GPU].map(|id|{colors(host,WM_CTLCOLORSTATIC,dc,GetDlgItem(host,id));GetTextColor(dc)});
            update_telemetry(&state,None);refresh(host,&state);
            assert_eq!(render(),before,"dial repaint changed on the first skipped packet");
            assert_eq!([ID_CPU,ID_GPU].map(|id|{colors(host,WM_CTLCOLORSTATIC,dc,GetDlgItem(host,id));GetTextColor(dc)}),inks);
            update_telemetry(&state,None);refresh(host,&state);
            let stale=render();
            assert_ne!(stale,before,"a sustained disconnect must visually mark the retained dial stale");
            assert_eq!(IsWindowEnabled(GetDlgItem(host,ID_RAMP_DIAL)),0,
                "the retained ramp setting must not remain actionable while offline");
            let retained=get_text(host,ID_RAMP_RATE);
            assert_eq!(retained,"25.5");
            set_label(host,ID_RAMP_RATE,"");
            let empty=render();
            set_label(host,ID_RAMP_RATE,&retained);
            assert_ne!(stale,empty,"a stale dial must retain the last ramp value");
            let stale_inks=[ID_CPU,ID_GPU].map(|id|{colors(host,WM_CTLCOLORSTATIC,dc,GetDlgItem(host,id));GetTextColor(dc)});
            assert_eq!(stale_inks,[MUTED;2],"stale temperatures must not remain visually live");
            SelectObject(dc,old);DeleteObject(bitmap);DeleteDC(dc);
            SetWindowLongPtrW(host,GWLP_USERDATA,0);destroy(host);DestroyWindow(host);
        }
    }

    #[test]
    fn rotary_marker_is_a_visible_dot_at_the_current_angle() {
        if crate::READ_ONLY { return; }
        unsafe {
            let host = CreateWindowExW(0,wide("STATIC").as_ptr(),wide("marker-test").as_ptr(),WS_OVERLAPPED,
                0,0,800,900,std::ptr::null_mut(),std::ptr::null_mut(),GetModuleHandleW(std::ptr::null()),std::ptr::null());
            create(host);
            set_label(host,ID_RAMP_RATE,"25.5");
            let screen=GetDC(std::ptr::null_mut());
            let dc=CreateCompatibleDC(screen);
            let bitmap=CreateCompatibleBitmap(screen,120,120);
            ReleaseDC(std::ptr::null_mut(),screen);
            let old=SelectObject(dc,bitmap);
            let dpi=GetDpiForWindow(host).max(96);
            let radius=60-scale(3,dpi);
            draw_ramp_dial(&DRAWITEMSTRUCT { CtlID:ID_RAMP_DIAL as u32,
                hwndItem:GetDlgItem(host,ID_RAMP_DIAL),hDC:dc,
                rcItem:RECT {left:0,top:0,right:120,bottom:120},..std::mem::zeroed() });
            let marker=GetPixel(dc,62,60-radius+scale(9,dpi));
            SelectObject(dc,old); DeleteObject(bitmap); DeleteDC(dc);
            destroy(host); DestroyWindow(host);
            assert_eq!(marker,ACCENT,"rotary marker has no visible dot");
        }
    }
    #[test]
    fn control_block_has_a_native_on_off_switch_instead_of_mode_buttons() {
        let full=controls_for(false);
        let switch=full.iter().find(|c|c.id==519).expect("Fan control On/Off switch missing");
        assert_eq!(switch.class,"BUTTON");
        assert_eq!(switch.style & 0xf,BS_AUTOCHECKBOX as u32);
        assert_ne!(switch.style & WS_TABSTOP,0);
        assert!(!controls_for(true).iter().any(|c|c.id==519));
    }
    #[test]
    fn ramp_rate_has_a_large_rotary_control_without_visible_input_or_set() {
        let controls = controls_for(false);
        let dial = controls.iter().find(|c| c.id == 716).expect("rotary dial control");
        assert_eq!(dial.class, "BUTTON");
        assert_ne!(dial.style & BS_OWNERDRAW as u32, 0);
        assert_ne!(dial.style & WS_TABSTOP, 0);
        assert_eq!(dial.rect[2], dial.rect[3], "dial must be circular");
        assert!(dial.rect[2] >= 112, "knob remains too small to read");
        unsafe {
            let host = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("dial-layout").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(host);
            let visible = [ID_RAMP_RATE, ID_RAMP_APPLY].map(|id|
                GetWindowLongW(GetDlgItem(host,id),GWL_STYLE) as u32 & WS_VISIBLE != 0);
            destroy(host);
            DestroyWindow(host);
            assert_eq!(visible, [false,false], "numeric draft and Set must stay hidden");
        }
    }

    #[test]
    fn ramp_dial_increases_to_unlimited_and_decreases_back_to_50() {
        if crate::READ_ONLY { return; }
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("dial-unlimited-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(hwnd);
            let dial=GetDlgItem(hwnd,ID_RAMP_DIAL);
            set_label(hwnd,ID_RAMP_RATE,"50");
            SendMessageW(dial,WM_KEYDOWN,0x27,0);
            let unlimited=super::super::get_text(hwnd,ID_RAMP_RATE);
            SendMessageW(dial,WM_KEYDOWN,0x25,0);
            let back=super::super::get_text(hwnd,ID_RAMP_RATE);
            SendMessageW(dial,WM_KEYDOWN,0x24,0);
            let minimum=super::super::get_text(hwnd,ID_RAMP_RATE);
            SendMessageW(dial,WM_KEYDOWN,0x23,0);
            let maximum=super::super::get_text(hwnd,ID_RAMP_RATE);
            destroy(hwnd); DestroyWindow(hwnd);
            assert_eq!((unlimited.as_str(),back.as_str(),minimum.as_str(),maximum.as_str()),
                ("0","50","0.01","0"));
        }
    }

    #[test]
    fn rotary_keyboard_turn_updates_only_the_draft_rate() {
        if crate::READ_ONLY { return; }
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("dial-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 608, 648, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            create(hwnd);
            let rate = GetDlgItem(hwnd, ID_RAMP_RATE);
            SetWindowTextW(rate, wide("25").as_ptr());
            SendMessageW(GetDlgItem(hwnd, ID_RAMP_DIAL), WM_KEYDOWN, 0x27, 0);
            assert_eq!(super::super::get_text(hwnd, ID_RAMP_RATE), "25.33");
            destroy(hwnd);
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn alt_mnemonics_are_unique_in_each_client() {
        for read_only in [false, true] {
            let mut keys = std::collections::BTreeMap::new();
            for control in controls_for(read_only) {
                if control.class != "BUTTON" { continue; }
                if let Some((_, suffix)) = control.text.split_once('&') {
                    let key = suffix.chars().next().expect("missing mnemonic").to_ascii_lowercase();
                    assert!(keys.insert(key, control.id).is_none(), "Alt+{key} is assigned twice in read_only={read_only}");
                }
            }
        }
    }

    #[test]
    fn telemetry_headers_match_the_overlay_weight_at_each_dpi() {
        unsafe {
            let host = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("header-weight").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(host);
            for dpi in [96, 120, 144, 192] {
                dpi_changed(host, dpi);
                for id in [702, 703, 704, 705, 712] {
                    let font = SendMessageW(GetDlgItem(host, id), WM_GETFONT, 0, 0) as HFONT;
                    let mut logical: LOGFONTW = std::mem::zeroed();
                    assert_ne!(GetObjectW(font, std::mem::size_of::<LOGFONTW>() as i32,
                        (&mut logical as *mut LOGFONTW).cast()), 0);
                    assert_eq!(logical.lfWeight, 600, "header {id} differs from overlay headings");
                }
            }
            destroy(host); DestroyWindow(host);
        }
    }

    #[test]
    fn instrument_fonts_use_the_embedded_tech_monospace_at_each_dpi() {
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("font-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            create(hwnd);
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut faces = Vec::new();
            for dpi in [96, 120, 144, 192] {
                dpi_changed(hwnd, dpi);
                for font in assets(hwnd).fonts {
                    let previous = SelectObject(dc, font);
                    let mut name = [0u16; 64];
                    let length = GetTextFaceW(dc, name.len() as i32, name.as_mut_ptr());
                    faces.push(String::from_utf16_lossy(&name[..(length - 1).max(0) as usize]));
                    SelectObject(dc, previous);
                }
            }
            DeleteDC(dc);
            destroy(hwnd);
            DestroyWindow(hwnd);
            assert!(faces.iter().all(|face| face == "Share Tech Mono"), "Font substitution: {faces:?}");
        }
    }

    #[test]
    fn button_mnemonics_follow_native_alt_ui_state() {
        unsafe {
            let parent = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("alt-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(parent);
            let child = GetDlgItem(parent, ID_EXIT);
            let rect = RECT { left: 0, top: 0, right: 200, bottom: 40 };
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, rect.right, rect.bottom);
            ReleaseDC(std::ptr::null_mut(), screen);
            let old = SelectObject(dc, bitmap);
            let mut images = Vec::new();
            for action in [UIS_SET, UIS_CLEAR, UIS_SET] {
                SendMessageW(child, WM_UPDATEUISTATE, (action | UISF_HIDEACCEL << 16) as usize, 0);
                let item = DRAWITEMSTRUCT { CtlID: ID_EXIT as u32, hwndItem: child, hDC: dc,
                    rcItem: rect, ..std::mem::zeroed() };
                button(&item);
                images.push((0..rect.bottom).flat_map(|y| (0..rect.right).map(move |x| GetPixel(dc, x, y))).collect::<Vec<_>>());
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            destroy(parent);
            DestroyWindow(parent);
            assert!(images[0] != images[1], "Alt must reveal the mnemonic underline");
            assert!(images[0] == images[2], "hiding keyboard cues must restore the same button");
        }
    }

    #[test]
    fn checkbox_paint_is_dark_amber_and_preserves_native_check_semantics() {
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("check-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            create(hwnd);
            let child = GetDlgItem(hwnd, ID_OVERLAY);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(child, &mut rect);
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, rect.right, rect.bottom);
            ReleaseDC(std::ptr::null_mut(), screen);
            let old = SelectObject(dc, bitmap);
            let x = scale(7, GetDpiForWindow(child).max(96));
            let mut colors = Vec::new();
            for _ in 0..2 {
                SendMessageW(child, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                colors.push((GetPixel(dc, rect.right - 1, 0), GetPixel(dc, x, rect.bottom / 2)));
                SendMessageW(child, BM_CLICK, 0, 0);
            }
            let checked = SendMessageW(child, BM_GETCHECK, 0, 0);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            destroy(hwnd);
            DestroyWindow(hwnd);
            assert_eq!(checked, 0, "two native clicks must restore the unchecked state");
            assert_eq!(colors, vec![(BG, FACE), (BG, ACCENT)], "checkbox still uses system paint");
        }
    }

    #[test]
    fn history_is_embedded_with_an_action_to_open_the_full_window() {
        let full = controls_for(false);
        let history = full.iter().find(|c| c.id == 506).expect("History action missing");
        assert_eq!(history.class,"BUTTON");
        assert_ne!(history.style & BS_OWNERDRAW as u32,0);
        assert_ne!(history.style & WS_TABSTOP,0);
        assert_eq!(history.text,"Full &history");
        assert!(hidden(ID_VIEW_MAIN),"Main must no longer be a tab");
        assert!(!controls_for(true).iter().any(|c| c.id == 506 || c.id == 517),
            "observer should not expose full-client history");
        let [x, y, w, h] = history.rect;
        assert!(x >= 0 && y >= 216 && x + w <= 752 && y + h <= 260,
            "history action must stay in the center, above the embedded plots: {:?}", history.rect);
        for id in [711, ID_CONTROL, ID_UNIFY, ID_FN_LBL, ID_FN_EDIT, ID_APPLY,
            ID_FN_CUR, ID_RAMP_HINT, ID_RAMP_DIAL, 714, 715] {
            let control = full.iter().find(|control| control.id == id)
                .expect("fan control missing");
            assert!(control.rect[1] >= 438 && control.rect[1] + control.rect[3] <= 664,
                "control {id} must stay in the bottom fan-control block below history: {:?}", control.rect);
        }
    }

    #[test]
    fn full_panel_exposes_ramp_down_and_explicit_settings_save() {
        let full = controls_for(false);
        for (id, class) in [(716, "BUTTON"), (505, "BUTTON")] {
            let control = full.iter().find(|c| c.id == id).expect("settings control missing");
            assert_eq!(control.class, class);
            assert_ne!(control.style & WS_TABSTOP, 0);
        }
        assert_eq!(full.iter().find(|c| c.id == ID_SAVE).unwrap().text, "Sa&ve settings");
        assert_eq!(full.iter().find(|c| c.id == ID_RAMP_HINT).unwrap().text, "Up: instant");
        for id in [503,504] {
            assert!(hidden_for(false, id));
            assert_eq!(full.iter().find(|c|c.id==id).unwrap().style & WS_TABSTOP,0);
        }
        for id in [503, 504, 505] {
            assert!(!controls_for(true).iter().any(|c| c.id == id), "observer exposes {id}");
        }
    }

    #[test]
    fn main_panel_copy_is_compact_and_keeps_control_meaning() {
        let full = controls_for(false);
        for (id, expected) in [
            (703, "Temp"), (704, "RPM"), (705, "Set %"), (712, "EC %"),
            (ID_UNIFY, "&Link fans"),
            (ID_CONTROL, "&On"), (ID_APPLY, "&Apply"),
            (708, "Hex + value; confirm writes."),
            (ID_RESULT, "Live changes are not saved."),
            (ID_RAMP_HINT, "Up: instant"),
            (ID_SAVE, "Sa&ve settings"),
        ] {
            assert_eq!(full.iter().find(|c| c.id == id).unwrap().text, expected, "control {id}");
        }
        let observer = controls_for(true);
        assert_eq!(observer.iter().find(|c| c.id == ID_RESULT).unwrap().text,
            "Read-only.");
        assert_eq!(observer.iter().find(|c| c.id == 709).unwrap().text, "Telemetry only");
    }

    #[test]
    fn ramp_input_labels_match_the_percent_per_second_setting() {
        let full = controls_for(false);
        assert!(!full.iter().any(|control| control.text == "pp/s"),
            "units belong in the rotary value, not a detached label");
        assert_eq!(full.iter().find(|c| c.id == ID_RAMP_HINT).unwrap().text, "Up: instant");
        assert!(!full.iter().any(|control| control.id == 715 && control.text == "s"));
    }

    #[test]
    fn observer_panel_has_no_hardware_or_service_actions() {
        let ids: Vec<_> = controls_for(true).iter().map(|c| c.id).collect();
        for id in [ID_CURVE, ID_AUTO, ID_UNIFY, ID_FN_EDIT, ID_APPLY, ID_REG_EDIT,
            ID_VAL_EDIT, ID_READ, ID_WRITE, ID_KILL_SVC] {
            assert!(!ids.contains(&id), "observer exposes control {id}");
        }
        assert!(ids.contains(&ID_FN_CUR));
    }
    #[test]
    fn temperature_text_uses_amber_heat_bands_and_mutes_sleeping_gpu() {
        unsafe {
            let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("palette-test").as_ptr(),
                WS_OVERLAPPED, 0, 0, 800, 900, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null());
            create(hwnd);
            let state = Arc::new(AppState::new());
            state.running.store(true, Ordering::SeqCst);
            state.telemetry_ready.store(true, Ordering::SeqCst);
            let ptr = Box::into_raw(Box::new(state));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut observed = Vec::new();
            for (id, value) in [(ID_CPU, 60), (ID_CPU, 70), (ID_CPU, 85),
                (ID_GPU, 60), (ID_GPU, 65), (ID_GPU, 80), (ID_GPU, 0)] {
                let mut t = (&*ptr).snapshot.lock().unwrap();
                if id == ID_CPU { t.cpu_temp = value; } else { t.gpu_temp = value; }
                drop(t);
                colors(hwnd, WM_CTLCOLORSTATIC, dc, GetDlgItem(hwnd, id));
                observed.push(GetTextColor(dc));
            }
            DeleteDC(dc);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            destroy(hwnd);
            DestroyWindow(hwnd);
            assert_eq!(observed, vec![rgb(244,208,77), rgb(255,164,31), rgb(255,104,63),
                rgb(244,208,77), rgb(255,164,31), rgb(255,104,63), rgb(177,142,76)]);
        }
    }
    #[test]
    fn control_rectangles_never_overlap_in_either_client_at_supported_dpi() {
        let history_ids = [ID_HISTORY_TITLE, ID_HISTORY_STATUS, ID_HISTORY_CPU, ID_HISTORY_GPU];
        for read_only in [false, true] {
            let controls = controls_for(read_only);
            for history_view in [false, true] {
                if read_only && history_view { continue; }
                let visible: Vec<_> = controls.iter().filter(|c| {
                    !hidden_for(read_only, c.id) && (read_only || history_view || !history_ids.contains(&c.id))
                }).collect();
                for dpi in [96, 120, 144, 192] {
                    for (index, a) in visible.iter().enumerate() {
                        for b in &visible[index+1..] {
                            let [ax, ay, aw, ah] = a.rect.map(|n| scale(n, dpi));
                            let [bx, by, bw, bh] = b.rect.map(|n| scale(n, dpi));
                            assert!(ax + aw <= bx || bx + bw <= ax || ay + ah <= by || by + bh <= ay,
                                "controls {} and {} overlap at {dpi} DPI read_only={read_only} history={history_view}", a.id, b.id);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn controls_fit_logical_client_at_all_supported_dpi_scales() {
        for dpi in [96, 120, 144, 192] {
            for c in controls() {
                let [x, y, w, h] = c.rect;
                assert!(x >= 0 && y >= 0 && scale(x + w, dpi) <= scale(WIDTH, dpi)
                    && scale(y + h, dpi) <= scale(HEIGHT, dpi), "clipped control {} at {dpi} DPI", c.id);
            }
        }
    }
}
