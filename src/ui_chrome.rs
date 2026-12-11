//! Custom client-area window frame; retain native system commands and drag semantics.
use super::{theme, wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) const MINIMIZE: i32 = 730;
pub(super) const CLOSE: i32 = 731;
pub(super) const MAXIMIZE: i32 = 732;
fn scale(n: i32, dpi: u32) -> i32 { (n * dpi as i32 + 48) / 96 }

pub(super) unsafe fn command(hwnd: HWND, id: usize) -> bool {
    match id as i32 {
        MINIMIZE => { SendMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0); }
        CLOSE => { SendMessageW(hwnd, WM_CLOSE, 0, 0); }
        MAXIMIZE => { SendMessageW(hwnd, WM_SYSCOMMAND, if IsZoomed(hwnd) != 0 { SC_RESTORE } else { SC_MAXIMIZE } as usize, 0); }
        _ => return false,
    }
    true
}
pub(super) unsafe fn calculate_client(hwnd: HWND, w: usize, l: LPARAM) -> LRESULT {
    // Maximized custom frames must stop at the monitor work area, not cover the taskbar.
    if w != 0 && IsZoomed(hwnd) != 0 {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0] = info.rcWork;
        }
    }
    0
}
pub(super) unsafe fn hit_test(hwnd: HWND, l: LPARAM, resizable: bool) -> LRESULT {
    let mut point = POINT { x: (l as u32 & 0xffff) as i16 as i32, y: ((l as u32 >> 16) & 0xffff) as i16 as i32 };
    ScreenToClient(hwnd, &mut point);
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut r);
    let dpi = GetDpiForWindow(hwnd).max(96);
    let edge = scale(6, dpi);
    if resizable && IsZoomed(hwnd) == 0 {
        let left = point.x < edge;
        let right = point.x >= r.right - edge;
        let top = point.y < edge;
        let bottom = point.y >= r.bottom - edge;
        let region = match (left, right, top, bottom) {
            (true, _, true, _) => HTTOPLEFT, (_, true, true, _) => HTTOPRIGHT,
            (true, _, _, true) => HTBOTTOMLEFT, (_, true, _, true) => HTBOTTOMRIGHT,
            (true, _, _, _) => HTLEFT, (_, true, _, _) => HTRIGHT,
            (_, _, true, _) => HTTOP, (_, _, _, true) => HTBOTTOM,
            _ => HTCLIENT,
        };
        if region != HTCLIENT { return region as LRESULT; }
    }
    if point.y < scale(if resizable { 44 } else { 56 }, dpi) {
        // Interactive native children keep their hit targets; the empty title strip drags.
        let child = ChildWindowFromPointEx(hwnd, point, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED);
        if child == hwnd || child.is_null() || GetDlgCtrlID(child) == 700 || GetDlgCtrlID(child) == 810 {
            return HTCAPTION as LRESULT;
        }
    }
    HTCLIENT as LRESULT
}
pub(super) unsafe fn paint_frame(hwnd: HWND, dc: HDC) {
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut r);
    let brush = CreateSolidBrush(theme::EDGE);
    FrameRect(dc, &r, brush);
    DeleteObject(brush);
}
pub(super) unsafe fn button(item: &DRAWITEMSTRUCT) -> bool {
    if !matches!(item.CtlID as i32, MINIMIZE | CLOSE | MAXIMIZE) { return false; }
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 { return true; }
    let mut r = item.rcItem;
    let down = item.itemState & ODS_SELECTED != 0;
    let hot = super::widgets::hot(item.hwndItem);
    let brush = CreateSolidBrush(if down { theme::EDGE } else if hot { theme::FACE } else { theme::BG });
    FillRect(dc, &r, brush);
    DeleteObject(brush);
    let color = if item.itemState & ODS_DISABLED == 0 { theme::ACCENT } else { theme::MUTED };
    let dpi = GetDpiForWindow(item.hwndItem).max(96);
    let inset = scale(10, dpi);
    InflateRect(&mut r, -inset, -inset);
    let pen = CreatePen(PS_SOLID, scale(1, dpi).max(1), color);
    let old = SelectObject(dc, pen);
    SelectObject(dc, GetStockObject(NULL_BRUSH));
    match item.CtlID as i32 {
        MINIMIZE => { let y = (r.top + r.bottom) / 2; MoveToEx(dc, r.left, y, std::ptr::null_mut()); LineTo(dc, r.right, y); }
        CLOSE => {
            MoveToEx(dc, r.left, r.top, std::ptr::null_mut()); LineTo(dc, r.right, r.bottom);
            MoveToEx(dc, r.right-1, r.top, std::ptr::null_mut()); LineTo(dc, r.left-1, r.bottom);
        }
        _ => { Rectangle(dc, r.left, r.top, r.right, r.bottom); }
    }
    SelectObject(dc, old);
    DeleteObject(pen);
    if item.itemState & ODS_FOCUS != 0 && SendMessageW(item.hwndItem,WM_QUERYUISTATE,0,0) as u32 & UISF_HIDEFOCUS == 0 {
        let mut focus = item.rcItem;
        InflateRect(&mut focus, -3, -3);
        super::widgets::focus_outline(dc, &focus);
    }
    RestoreDC(dc, saved);
    true
}

// Secondary windows use the same buttons, with ordinary native accessibility names.
pub(super) unsafe fn create_buttons(hwnd: HWND) -> bool {
    for (id, title) in [(MINIMIZE, "Minimize"), (MAXIMIZE, "Maximize"), (CLOSE, "Close")] {
        let child = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide(title).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32, 0, 0, 1, 1,
            hwnd, id as usize as HMENU, std::ptr::null_mut(), std::ptr::null());
        if child.is_null() { return false; }
        super::widgets::install(child);
    }
    layout_buttons(hwnd);
    true
}
pub(super) unsafe fn layout_buttons(hwnd: HWND) {
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut r);
    let dpi = GetDpiForWindow(hwnd).max(96);
    for (id, offset) in [(MINIMIZE, 112), (MAXIMIZE, 76), (CLOSE, 40)] {
        SetWindowPos(GetDlgItem(hwnd, id), std::ptr::null_mut(), r.right-scale(offset, dpi), scale(8, dpi),
            scale(32, dpi), scale(28, dpi), SWP_NOZORDER | SWP_NOACTIVATE);
    }
    SetWindowTextW(GetDlgItem(hwnd, MAXIMIZE), wide(if IsZoomed(hwnd) != 0 { "Restore" } else { "Maximize" }).as_ptr());
}
