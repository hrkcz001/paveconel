//! Native, read-only review of the exact defaults text before explicit persistence.
//!
//! Call on the owner's UI thread. No persistence, IPC, or service operations occur here.
use std::{cell::Cell, io, sync::OnceLock};
use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, GetSysColorBrush, COLOR_BTNFACE, DEFAULT_GUI_FONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, SetActiveWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Review the complete text; only an explicit Save action returns `true`.
/// Test builds never show the native window; host tests should inject their own
/// confirmation callback rather than wait for interactive input.
pub fn confirm(owner: HWND, text: &str) -> io::Result<bool> {
    let owner_guard = OwnerGuard::new(owner, cfg!(not(test)));
    let review = create_review(owner, text)?;
    #[cfg(not(test))]
    unsafe {
        ShowWindow(review.hwnd, SW_SHOW);
        review.focus_cancel();
    }
    let result = review.run();
    // An active modal must not be destroyed while its activation target is disabled.
    owner_guard.enable();
    drop(review);
    result
}

struct OwnerGuard { owner: HWND, enabled: bool, focus: HWND, restore_focus: bool }
impl OwnerGuard {
    fn new(owner: HWND, restore_focus: bool) -> Self {
        unsafe {
            let enabled = !owner.is_null() && IsWindowEnabled(owner) != 0;
            let focus = GetFocus();
            if enabled { EnableWindow(owner, 0); }
            Self { owner, enabled, focus, restore_focus }
        }
    }

    fn enable(&self) {
        unsafe {
            if self.enabled && IsWindow(self.owner) != 0 { EnableWindow(self.owner, 1); }
        }
    }
}
impl Drop for OwnerGuard {
    fn drop(&mut self) {
        self.enable();
        unsafe {
            if self.enabled && IsWindow(self.owner) != 0 {
                if self.restore_focus && IsWindowVisible(self.owner) != 0 {
                    SetActiveWindow(self.owner);
                    if IsWindow(self.focus) != 0 { SetFocus(self.focus); }
                }
            }
        }
    }
}

const CLASS: &str = "paveconel.save.review";
const ID_TEXT: i32 = 100;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const DM_GETDEFID: u32 = WM_USER;
const DM_SETDEFID: u32 = WM_USER + 1;
const DC_HASDEFID: u32 = 0x534b;

unsafe extern "system" fn edit_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM,
    id: usize, _data: usize) -> LRESULT {
    if message == WM_NCDESTROY { RemoveWindowSubclass(hwnd, Some(edit_procedure), id); }
    let result = DefSubclassProc(hwnd, message, w, l);
    if message == WM_GETDLGCODE && w == 9 {
        // Multiline EDIT otherwise consumes Tab. Let IsDialogMessage navigate it.
        result & !((DLGC_WANTTAB | DLGC_WANTALLKEYS) as isize)
    } else { result }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn complete(outcome: &Cell<Option<bool>>, accepted: bool) {
    if outcome.get().is_none() {
        outcome.set(Some(accepted));
        // GetMessage dispatches sent messages internally and may keep waiting.
        // A thread wake survives even destruction of the review window itself.
        unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_NULL, 0, 0); }
    }
}

struct Review {
    hwnd: HWND,
    edit: HWND,
    outcome: Box<Cell<Option<bool>>>,
}

impl Review {
    fn result(&self) -> Option<bool> { self.outcome.get() }

    unsafe fn focus_cancel(&self) { SetFocus(GetDlgItem(self.hwnd, IDCANCEL)); }
    fn run(&self) -> io::Result<bool> {
        unsafe {
            while self.result().is_none() {
                let mut message: MSG = std::mem::zeroed();
                let status = GetMessageW(&mut message, std::ptr::null_mut(), 0, 0);
                if status == -1 { return Err(io::Error::last_os_error()); }
                if status == 0 {
                    // Already outside GetMessage: teardown must not queue a wake
                    // ahead of the reposted thread-quit notification.
                    self.outcome.set(Some(false));
                    PostQuitMessage(message.wParam as i32);
                    return Ok(false);
                }
                if self.result().is_none() { self.dispatch(&message); }
            }
        }
        Ok(self.result().unwrap_or(false))
    }

    unsafe fn dispatch(&self, message: &MSG) {
        let ours = message.hwnd == self.hwnd || IsChild(self.hwnd, message.hwnd) != 0;
        if ours && message.message == WM_KEYDOWN {
            if message.wParam == 27 {
                complete(&self.outcome, false);
                return;
            }
            if message.wParam == 13 {
                // Enter in the preview must neither save nor close it. Acceptance
                // requires deliberately focusing Save (or clicking it / its mnemonic).
                if message.hwnd == GetDlgItem(self.hwnd, IDOK) {
                    complete(&self.outcome, true);
                } else if message.hwnd == GetDlgItem(self.hwnd, IDCANCEL) {
                    complete(&self.outcome, false);
                }
                return;
            }
        }
        if IsDialogMessageW(self.hwnd, message) == 0 {
            TranslateMessage(message);
            DispatchMessageW(message);
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(l as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let outcome = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Cell<Option<bool>>).as_ref();
    match message {
        WM_COMMAND if (w >> 16) == BN_CLICKED as usize => {
            let id = (w & 0xffff) as i32;
            if id == IDOK || id == IDCANCEL {
                if let Some(outcome) = outcome { complete(outcome, id == IDOK); }
                return 0;
            }
        }
        WM_CLOSE => {
            if let Some(outcome) = outcome { complete(outcome, false); }
            return 0;
        }
        WM_NCDESTROY => {
            if let Some(outcome) = outcome {
                complete(outcome, false);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        // The harmless action remains the dialog default, even after edit focus.
        DM_GETDEFID => return ((DC_HASDEFID << 16) | IDCANCEL as u32) as isize,
        DM_SETDEFID => return 0,
        _ => {}
    }
    DefWindowProcW(hwnd, message, w, l)
}

impl Drop for Review {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd); }
    }
}

fn create_review(owner: HWND, text: &str) -> io::Result<Review> {
    let encoded = wide(text);
    if text.contains('\0') || encoded.len() > i32::MAX as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Review text cannot be represented by a native EDIT"));
    }
    static REGISTERED: OnceLock<Result<(), u32>> = OnceLock::new();
    let registered = REGISTERED.get_or_init(|| unsafe {
        let class_name = wide(CLASS);
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: GetModuleHandleW(std::ptr::null()),
            lpszClassName: class_name.as_ptr(),
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&class) == 0 { Err(GetLastError()) } else { Ok(()) }
    });
    if let Err(code) = registered { return Err(io::Error::from_raw_os_error(*code as i32)); }
    unsafe {
        let outcome = Box::new(Cell::new(None));
        let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            wide(CLASS).as_ptr(), wide("Review defaults before saving").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, CW_USEDEFAULT, CW_USEDEFAULT,
            760, 560, owner, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()),
            (&*outcome as *const Cell<Option<bool>>).cast());
        if hwnd.is_null() { return Err(io::Error::last_os_error()); }
        let mut review = Review { hwnd, edit: std::ptr::null_mut(), outcome };
        review.edit = CreateWindowExW(WS_EX_CLIENTEDGE, wide("EDIT").as_ptr(), wide("").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | WS_HSCROLL |
            ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32 | ES_AUTOHSCROLL as u32,
            16, 16, 710, 440, hwnd, ID_TEXT as usize as HMENU,
            GetModuleHandleW(std::ptr::null()), std::ptr::null());
        if review.edit.is_null() { return Err(io::Error::last_os_error()); }
        if SetWindowSubclass(review.edit, Some(edit_procedure), 1, 0) == 0 {
            return Err(io::Error::other("Could not install review keyboard navigation"));
        }
        SendMessageW(review.edit, EM_SETLIMITTEXT, encoded.len() - 1, 0);
        if SetWindowTextW(review.edit, encoded.as_ptr()) == 0 ||
            GetWindowTextLengthW(review.edit) as usize != encoded.len() - 1 {
            return Err(io::Error::other("Native EDIT could not retain the complete review text"));
        }
        let font = GetStockObject(DEFAULT_GUI_FONT);
        SendMessageW(review.edit, WM_SETFONT, font as usize, 0);
        for (id, caption, x, style) in [(IDOK, "&Save defaults", 470, BS_PUSHBUTTON),
            (IDCANCEL, "Cancel", 604, BS_DEFPUSHBUTTON)] {
            let button = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide(caption).as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | style as u32,
                x, 472, 122, 30, hwnd, id as usize as HMENU,
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            if button.is_null() { return Err(io::Error::last_os_error()); }
            SendMessageW(button, WM_SETFONT, font as usize, 0);
        }
        Ok(review)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use windows_sys::Win32::Foundation::{SetLastError, ERROR_NOT_ENOUGH_MEMORY};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};

    thread_local! {
        static REJECT: Cell<i32> = const { Cell::new(-1) };
        static QUEUED_ACTION: Cell<Option<(u32, WPARAM)>> = const { Cell::new(None) };
        static CREATED: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
        static WATCHED_OWNER: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
        static OWNER_ENABLED_AT_DESTROY: Cell<Option<bool>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn reject_creation(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HCBT_DESTROYWND as i32 {
            let owner = WATCHED_OWNER.with(Cell::get);
            if !owner.is_null() && GetWindow(w as HWND, GW_OWNER) == owner {
                OWNER_ENABLED_AT_DESTROY.with(|value| value.set(Some(IsWindowEnabled(owner) != 0)));
            }
        }
        if code == HCBT_CREATEWND as i32 {
            CREATED.with(|created| created.borrow_mut().push(w as HWND));
            let create = &*(*(l as *const CBT_CREATEWNDW)).lpcs;
            let id = if create.style as u32 & WS_CHILD == 0 { 0 } else { create.hMenu as i32 };
            if REJECT.with(Cell::get) == id {
                SetLastError(ERROR_NOT_ENOUGH_MEMORY);
                return 1;
            }
            if id == 0 {
                if let Some((message, parameter)) = QUEUED_ACTION.with(|action| action.take()) {
                    PostMessageW(w as HWND, message, parameter, 0);
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, w, l)
    }

    struct CreationHook(HHOOK);
    impl Drop for CreationHook {
        fn drop(&mut self) { unsafe { UnhookWindowsHookEx(self.0); } }
    }

    #[test]
    fn public_confirm_enables_owner_before_destroying_review() {
        unsafe {
            let owner = create_review(std::ptr::null_mut(), "hidden owner").unwrap();
            WATCHED_OWNER.with(|value| value.set(owner.hwnd));
            OWNER_ENABLED_AT_DESTROY.with(|value| value.set(None));
            QUEUED_ACTION.with(|action| action.set(Some((WM_CLOSE, 0))));
            let hook = CreationHook(SetWindowsHookExW(WH_CBT, Some(reject_creation),
                std::ptr::null_mut(), GetCurrentThreadId()));
            assert!(!hook.0.is_null());
            let result = confirm(owner.hwnd, "complete review");
            drop(hook);
            WATCHED_OWNER.with(|value| value.set(std::ptr::null_mut()));
            assert!(!result.unwrap());
            assert_eq!(OWNER_ENABLED_AT_DESTROY.with(Cell::get), Some(true),
                "owner must be enabled before modal destruction can transfer activation");
        }
    }

    #[test]
    fn sent_completion_wakes_modal_without_unrelated_messages() {
        use std::sync::mpsc;
        use std::time::Duration;
        for (message, parameter, expected) in [(WM_CLOSE, 0, false),
            (WM_COMMAND, IDOK as usize, true), (WM_COMMAND, IDCANCEL as usize, false)] {
            let review = create_review(std::ptr::null_mut(), "hidden sent-message review").unwrap();
            let hwnd = review.hwnd as usize;
            let ui_thread = unsafe { GetCurrentThreadId() };
            let (returned, wait_for_return) = mpsc::channel();
            let sender = std::thread::spawn(move || unsafe {
                let mut ignored = 0;
                let delivered = SendMessageTimeoutW(hwnd as HWND, message, parameter, 0,
                    SMTO_ABORTIFHUNG | SMTO_BLOCK, 2000, &mut ignored) != 0;
                let rescued = wait_for_return.recv_timeout(Duration::from_millis(750)).is_err();
                // A regressed loop must fail an assertion, not hang the runner.
                if rescued { PostThreadMessageW(ui_thread, WM_NULL, 0, 0); }
                (delivered, rescued)
            });
            let result = review.run();
            let _ = returned.send(());
            let (delivered, rescued) = sender.join().unwrap();
            assert!(delivered, "synchronous completion must reach the review");
            assert_eq!(result.unwrap(), expected);
            assert!(!rescued, "modal completion must wake GetMessage without a rescue message");
        }
    }

    #[test]
    fn public_confirm_runs_hidden_modal_and_restores_owner_on_save_cancel_and_close() {
        unsafe {
            let owner = create_review(std::ptr::null_mut(), "hidden owner").unwrap();
            for (message, parameter, expected) in [(WM_COMMAND, IDOK as usize, true),
                (WM_COMMAND, IDCANCEL as usize, false), (WM_CLOSE, 0, false)] {
                CREATED.with(|created| created.borrow_mut().clear());
                QUEUED_ACTION.with(|action| action.set(Some((message, parameter))));
                let hook = CreationHook(SetWindowsHookExW(WH_CBT, Some(reject_creation),
                    std::ptr::null_mut(), GetCurrentThreadId()));
                assert!(!hook.0.is_null());
                assert_eq!(confirm(owner.hwnd, "complete review").unwrap(), expected);
                drop(hook);
                assert_ne!(IsWindowEnabled(owner.hwnd), 0);
                assert_ne!(IsWindow(owner.hwnd), 0);
                assert_eq!(IsWindowVisible(owner.hwnd), 0);
                CREATED.with(|created| {
                    assert_eq!(created.borrow().len(), 4);
                    for &hwnd in created.borrow().iter() { assert_eq!(IsWindow(hwnd), 0); }
                });
            }
        }
    }

    #[test]
    fn public_confirm_preserves_disabled_owner_on_failure_and_quit() {
        unsafe {
            let owner = create_review(std::ptr::null_mut(), "hidden disabled owner").unwrap();
            EnableWindow(owner.hwnd, 0);
            assert!(confirm(owner.hwnd, "cannot truncate\0text").is_err());
            assert_eq!(IsWindowEnabled(owner.hwnd), 0);
            PostQuitMessage(174);
            assert!(!confirm(owner.hwnd, "complete review").unwrap());
            assert_eq!(IsWindowEnabled(owner.hwnd), 0);
            assert_ne!(IsWindow(owner.hwnd), 0);
            let mut message: MSG = std::mem::zeroed();
            assert_ne!(PeekMessageW(&mut message, std::ptr::null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE), 0);
            assert_eq!(message.wParam, 174);
        }
    }

    #[test]
    fn creation_failures_destroy_partial_dialog_and_restore_owner() {
        unsafe {
            let owner = create_review(std::ptr::null_mut(), "hidden owner").unwrap();
            for id in [0, ID_TEXT, IDOK, IDCANCEL] {
                CREATED.with(|created| created.borrow_mut().clear());
                REJECT.with(|reject| reject.set(id));
                let hook = CreationHook(SetWindowsHookExW(WH_CBT, Some(reject_creation),
                    std::ptr::null_mut(), GetCurrentThreadId()));
                assert!(!hook.0.is_null());
                assert!(confirm(owner.hwnd, "review").is_err(), "reject control {id}");
                drop(hook);
                assert_ne!(IsWindowEnabled(owner.hwnd), 0);
                assert_ne!(IsWindow(owner.hwnd), 0);
                CREATED.with(|created| {
                    assert!(!created.borrow().is_empty());
                    for &hwnd in created.borrow().iter() { assert_eq!(IsWindow(hwnd), 0); }
                });
            }
            REJECT.with(|reject| reject.set(-1));
            assert!(confirm(owner.hwnd, "NUL\0must not truncate").is_err());
            assert_ne!(IsWindowEnabled(owner.hwnd), 0);
        }
    }

    #[test]
    fn default_focus_is_cancel_and_tab_uses_dialog_navigation() {
        unsafe {
            let review = create_review(std::ptr::null_mut(), "review").unwrap();
            review.focus_cancel();
            assert_eq!(GetFocus(), GetDlgItem(review.hwnd, IDCANCEL));
            let mut message: MSG = std::mem::zeroed();
            message.hwnd = GetFocus();
            message.message = WM_KEYDOWN;
            message.wParam = 9;
            review.dispatch(&message);
            assert_eq!(GetFocus(), review.edit, "Tab from Cancel reaches preview");
            message.hwnd = GetFocus();
            review.dispatch(&message);
            assert_eq!(GetFocus(), GetDlgItem(review.hwnd, IDOK));
            message.hwnd = GetFocus();
            message.wParam = 13;
            review.dispatch(&message);
            assert_eq!(review.result(), Some(true));
            assert_eq!(IsWindowVisible(review.hwnd), 0);
        }
    }

    #[test]
    fn modal_preserves_quit_code_and_cleans_up_hidden_window() {
        unsafe {
            let review = create_review(std::ptr::null_mut(), "review").unwrap();
            let hwnd = review.hwnd;
            PostQuitMessage(173);
            assert!(!review.run().unwrap());
            drop(review);
            assert_eq!(IsWindow(hwnd), 0);
            let mut message: MSG = std::mem::zeroed();
            assert_ne!(PeekMessageW(&mut message, std::ptr::null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE), 0);
            assert_eq!(message.message, WM_QUIT);
            assert_eq!(message.wParam, 173);
        }
    }

    #[test]
    fn edit_enter_does_not_accept_or_dismiss_review_but_escape_cancels() {
        unsafe {
            let review = create_review(std::ptr::null_mut(), "review").unwrap();
            let mut message: MSG = std::mem::zeroed();
            message.hwnd = review.edit;
            message.message = WM_KEYDOWN;
            message.wParam = 13;
            review.dispatch(&message);
            assert_eq!(review.result(), None, "Enter while reading must not choose a button");
            message.wParam = 27;
            review.dispatch(&message);
            assert_eq!(review.result(), Some(false));
        }
    }

    #[test]
    fn edit_has_native_scrollbars_selection_and_readonly_behavior() {
        unsafe {
            let review = create_review(std::ptr::null_mut(), "immutable review\r\nsecond line").unwrap();
            let style = GetWindowLongPtrW(review.edit, GWL_STYLE) as u32;
            let flags = WS_VSCROLL | WS_HSCROLL | WS_TABSTOP | ES_MULTILINE as u32 |
                ES_READONLY as u32 | ES_AUTOHSCROLL as u32 | ES_AUTOVSCROLL as u32;
            assert_eq!(style & flags, flags);
            SendMessageW(review.edit, 0x00B1, 2, 7); // EM_SETSEL
            assert_eq!(SendMessageW(review.edit, 0x00B0, 0, 0), (7 << 16) | 2); // EM_GETSEL
            SendMessageW(review.edit, WM_CHAR, 'x' as usize, 0);
            assert_eq!(GetWindowTextLengthW(review.edit), 29);
            assert_eq!(IsWindowVisible(review.hwnd), 0);
        }
    }

    #[test]
    fn modal_disables_owner_then_restores_it_for_each_exit() {
        unsafe {
            let owner = create_review(std::ptr::null_mut(), "hidden owner").unwrap();
            for id in [IDOK, IDCANCEL] {
                let guard = OwnerGuard::new(owner.hwnd, false);
                assert_eq!(IsWindowEnabled(owner.hwnd), 0);
                let review = create_review(owner.hwnd, "hidden modal").unwrap();
                assert_eq!(IsWindowVisible(review.hwnd), 0);
                PostMessageW(review.hwnd, WM_COMMAND, id as usize, 0);
                assert_eq!(review.run().unwrap(), id == IDOK);
                drop(review);
                drop(guard);
                assert_ne!(IsWindowEnabled(owner.hwnd), 0);
            }
            EnableWindow(owner.hwnd, 0);
            drop(OwnerGuard::new(owner.hwnd, false));
            assert_eq!(IsWindowEnabled(owner.hwnd), 0, "preserve previously disabled owner");
        }
    }

    #[test]
    fn buttons_cancel_confirm_and_close_without_destroying_owner() {
        unsafe {
            for (id, expected) in [(IDOK, true), (IDCANCEL, false)] {
                let review = create_review(std::ptr::null_mut(), "review").unwrap();
                let button = GetDlgItem(review.hwnd, id);
                assert!(!button.is_null(), "missing review button {id}");
                SendMessageW(review.hwnd, WM_COMMAND, id as usize, button as isize);
                assert_eq!(review.result(), Some(expected));
                let hwnd = review.hwnd;
                drop(review);
                assert_eq!(IsWindow(hwnd), 0);
            }
            let review = create_review(std::ptr::null_mut(), "review").unwrap();
            SendMessageW(review.hwnd, WM_CLOSE, 0, 0);
            assert_eq!(review.result(), Some(false));
        }
    }

    #[test]
    fn full_long_unicode_text_is_selectable_and_not_truncated() {
        let text = format!("{}\r\n{}TAIL: žluťoučký 🦀", "horizontal".repeat(8000),
            "1234567890 abcdefghijklmnopqrstuvwxyz\r\n".repeat(6000));
        let review = create_review(std::ptr::null_mut(), &text).expect("create hidden review");
        let expected: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            assert_eq!(GetWindowTextLengthW(review.edit) as usize, expected.len());
            let mut actual = vec![0u16; expected.len() + 1];
            let copied = GetWindowTextW(review.edit, actual.as_mut_ptr(), actual.len() as i32);
            assert_eq!(copied as usize, expected.len());
            assert_eq!(&actual[..expected.len()], expected.as_slice());
        }
    }
}