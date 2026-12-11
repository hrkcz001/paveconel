//! Native command-to-service-to-file integration, using an isolated fixture pipe only.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};

static NEXT: AtomicUsize = AtomicUsize::new(0);

#[test]
fn fractional_knob_callbacks_apply_live_but_only_explicit_save_persists() {
    with_review_fixture(|client, shared, path| {
        shared.set_ramp_down_percent_per_second(1.0).unwrap();
        crate::ui::exercise_fractional_inputs(client, |expected| {
            assert_eq!(shared.runtime_settings().ramp_down_percent_per_second, expected);
            assert!(!path.exists(), "knob input silently persisted defaults");
        });
        let cfg = crate::config::load_checked(path).unwrap();
        assert_eq!(cfg.ramp_down_percent_per_second, 2.14);
        assert_eq!(crate::state::Shared::from_config(&cfg, path.into()).runtime_settings()
            .ramp_down_percent_per_second, 2.14);
    });
}

#[test]
fn native_save_persists_in_one_click_without_creating_a_confirmation_window() {
    use std::cell::Cell;
    use windows_sys::Win32::Foundation::{SetLastError, ERROR_NOT_ENOUGH_MEMORY, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    thread_local! { static REVIEW_SEEN: Cell<bool> = const { Cell::new(false) }; }
    unsafe extern "system" fn reject(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HCBT_CREATEWND as i32 {
            let create = &*(*(l as *const CBT_CREATEWNDW)).lpcs;
            if create.style as u32 & WS_CHILD == 0 {
                let mut class = [0u16; 80];
                let n = GetClassNameW(w as _, class.as_mut_ptr(), class.len() as i32);
                let class = String::from_utf16_lossy(&class[..n as usize]);
                if !matches!(class.as_str(), "paveconel.save.review" | "#32770") {
                    return CallNextHookEx(std::ptr::null_mut(), code, w, l);
                }
                REVIEW_SEEN.with(|seen| seen.set(true));
                SetLastError(ERROR_NOT_ENOUGH_MEMORY);
                return 1;
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, w, l)
    }
    struct Hook(HHOOK);
    impl Drop for Hook { fn drop(&mut self) { unsafe { UnhookWindowsHookEx(self.0); } } }
    with_review_fixture(|client, _, path| {
        // Reject either confirmation class so the regression cannot block or
        // display the old modal. Permit unrelated Win32 helper windows.
        let hook = Hook(unsafe { SetWindowsHookExW(WH_CBT, Some(reject), std::ptr::null_mut(), GetCurrentThreadId()) });
        assert!(!hook.0.is_null());
        let result = crate::ui::exercise_native_save(client);
        drop(hook);
        assert!(!REVIEW_SEEN.with(Cell::get), "Save attempted to create a confirmation window");
        assert!(result.contains("Settings saved"), "{result}");
        let loaded = crate::config::load_checked(path).expect("one-click Save did not persist settings");
        assert!(loaded.start_in_curve);
        assert!(loaded.unify_fans);
    });
}

fn with_review_fixture(action: impl FnOnce(crate::ipc::IpcClient, Arc<crate::state::Shared>, &std::path::Path)) {
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("paveconel-review-{}-{nonce}.toml", std::process::id()));
    let shared = Arc::new(crate::state::Shared::from_config(&crate::config::Config::default(), path.clone()));
    let name = format!(r"\\.\pipe\paveconel.review.{}.{nonce}", std::process::id());
    assert_ne!(name, crate::ipc::PIPE_NAME);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let server = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT,
        1, 4096, 4096, 1000, std::ptr::null()) };
    assert_ne!(server, INVALID_HANDLE_VALUE);
    let server = unsafe { OwnedHandle::from_raw_handle(server) };
    let client = unsafe { CreateFileW(wide.as_ptr(), 0xC000_0000, 0, std::ptr::null(), OPEN_EXISTING,
        FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
    assert_ne!(client, INVALID_HANDLE_VALUE);
    assert!(unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) != 0 || GetLastError() == 535 });
    let serving = shared.clone();
    let worker = std::thread::spawn(move || crate::ipc::serve_test_connection(server.as_raw_handle(), &serving));
    action(unsafe { crate::ipc::IpcClient::from_test_handle(client) }, shared, &path);
    worker.join().unwrap();
    if path.exists() { std::fs::remove_file(path).unwrap(); }
}

#[test]
fn native_save_cancel_reviews_both_complete_curves_without_holding_the_client_lock() {
    with_review_fixture(|client, shared, path| {
        let cpu = format!(" T{} ", "+0".repeat(450));
        let gpu = " T / 3 ";
        shared.set_curves(cpu.clone(), gpu.into());
        shared.set_unify(false);
        shared.set_ramp_down_percent_per_second(2.5).unwrap();
        let result = crate::ui::exercise_reviewed_save(client, |text, state| {
            assert!(state.client.try_lock().is_ok(), "review must not block polling");
            assert!(text.contains(&format!("CPU curve:\r\n{cpu:?}")), "CPU curve truncated");
            assert!(text.contains(&format!("GPU curve:\r\n{gpu:?}")), "GPU curve hidden");
            assert!(text.contains("Fan link: Separate"));
            assert!(text.contains("Ramp-down: 2.5 percentage points per second"));
            assert!(text.contains("Mode: Curve requested"));
            Ok(false)
        });
        assert!(result.contains("Save cancelled"), "{result}");
        assert!(!path.exists(), "cancel must not persist");
    });
}

#[test]
fn native_save_rejects_change_during_review_and_allows_a_fresh_explicit_review() {
    with_review_fixture(|client, shared, path| {
        let result = crate::ui::exercise_reviewed_save(client, |_, _| {
            shared.set_unify(false);
            shared.set_unify(true); // ABA must still invalidate the reviewed revision.
            Ok(true)
        });
        assert!(result.contains("stale settings revision"), "{result}");
        assert!(!path.exists(), "stale confirmation must not write");
    });
    // A new Save is a new review, not a permanent invalid-baseline state.
    with_review_fixture(|client, shared, path| {
        shared.set_curves("T".into(), " T / 4 ".into());
        let result = crate::ui::exercise_reviewed_save(client, |text, _| {
            assert!(text.contains("GPU curve:\r\n\" T / 4 \""));
            Ok(true)
        });
        assert!(result.contains("Settings saved"), "{result}");
        let loaded = crate::config::load_checked(path).unwrap();
        assert_eq!(loaded.gpu.function, " T / 4 ");
    });
}

#[test]
fn native_save_rejects_reconnect_during_review() {
    with_review_fixture(|client, _, path| {
        with_review_fixture(|replacement, _, replacement_path| {
            let result = crate::ui::exercise_reviewed_save(client, |_, state| {
                *state.client.lock().unwrap() = Some(replacement);
                Ok(true)
            });
            assert!(result.contains("connection changed before save"), "{result}");
            assert!(!path.exists());
            assert!(!replacement_path.exists());
        });
    });
}

#[test]
fn native_save_never_falls_back_to_legacy_save_on_an_old_service() {
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(r"\\.\pipe\paveconel.old-save.{}.{nonce}", std::process::id());
    assert_ne!(name, crate::ipc::PIPE_NAME);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let server = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT,
        1, 4096, 4096, 1000, std::ptr::null()) };
    assert_ne!(server, INVALID_HANDLE_VALUE);
    let server = unsafe { OwnedHandle::from_raw_handle(server) };
    let client = unsafe { CreateFileW(wide.as_ptr(), 0xC000_0000, 0, std::ptr::null(), OPEN_EXISTING,
        FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
    assert_ne!(client, INVALID_HANDLE_VALUE);
    assert!(unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) != 0 || GetLastError() == 535 });
    let worker = std::thread::spawn(move || {
        let mut frames = Vec::new();
        let mut rate = "0".to_string();
        loop {
            let mut line = Vec::new();
            loop {
                let mut byte = 0u8;
                let mut n = 0;
                if unsafe { ReadFile(server.as_raw_handle(), &mut byte, 1, &mut n, std::ptr::null_mut()) } == 0 || n == 0 {
                    return frames;
                }
                if byte == b'\n' { break; }
                line.push(byte);
            }
            let frame = String::from_utf8(line).unwrap();
            let response = match frame.as_str() {
                "STATUS" => "OK 61 40 30 30 30 30 1500 1500 1 1 T\n".to_string(),
                "SETTINGS" => format!("OK {rate}\n"),
                "SAVE" => "OK\n".to_string(),
                _ if frame.starts_with("RAMP_RATE ") => {
                    rate = frame[10..].to_string(); "OK\n".to_string()
                }
                _ => "ERR unknown command\n".to_string(),
            };
            frames.push(frame);
            let mut n = 0;
            assert_ne!(unsafe { WriteFile(server.as_raw_handle(), response.as_ptr(), response.len() as u32,
                &mut n, std::ptr::null_mut()) }, 0);
        }
    });
    let client = unsafe { crate::ipc::IpcClient::from_test_handle(client) };
    let (_, saved) = crate::ui::exercise_ramp_save(client, 12.5, || {});
    let frames = worker.join().unwrap();
    assert!(!frames.iter().any(|frame| frame == "SAVE"), "UI used unconditional SAVE: {frames:?}");
    assert!(saved.contains("Save settings failed"), "{saved}");
    assert!(!saved.contains("Settings saved"), "{saved}");
}

fn exercise_save(destination_is_directory: bool, curve: Option<&str>) -> (String, String, Option<crate::config::Config>) {
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("paveconel-ui-settings-{}-{nonce}.toml", std::process::id()));
    if destination_is_directory { std::fs::create_dir(&path).unwrap(); }
    let shared = Arc::new(crate::state::Shared::from_config(&crate::config::Config::default(), path.clone()));
    let name = format!(r"\\.\pipe\paveconel.ui-settings.{}.{nonce}", std::process::id());
    assert_ne!(name, crate::ipc::PIPE_NAME);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let server = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT,
        1, 4096, 4096, 1000, std::ptr::null()) };
    assert_ne!(server, INVALID_HANDLE_VALUE);
    let server = unsafe { OwnedHandle::from_raw_handle(server) };
    let client = unsafe { CreateFileW(wide.as_ptr(), 0xC000_0000, 0, std::ptr::null(), OPEN_EXISTING,
        FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
    assert_ne!(client, INVALID_HANDLE_VALUE);
    assert!(unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) != 0 || GetLastError() == 535 });
    let serving = shared.clone();
    let worker = std::thread::spawn(move || {
        crate::ipc::serve_test_connection(server.as_raw_handle(), &serving);
    });
    // Takes ownership of this fixture handle; never calls IpcClient::connect().
    let client = unsafe { crate::ipc::IpcClient::from_test_handle(client) };
    let (ramp, saved) = match curve {
        Some(expression) => crate::ui::exercise_curve_save(client, expression),
        None => crate::ui::exercise_ramp_save(client, 12.5, || {
            if !destination_is_directory {assert!(!path.exists(), "turning the knob must not save defaults");}
        }),
    };
    worker.join().unwrap();
    assert_eq!(shared.runtime_settings().ramp_down_percent_per_second, if curve.is_none() { 12.5 } else { 0.0 });
    let loaded = if destination_is_directory { None } else { crate::config::load_checked(&path).ok() };
    if destination_is_directory { std::fs::remove_dir(path).unwrap(); }
    else if path.exists() { std::fs::remove_file(path).unwrap(); }
    (ramp, saved, loaded)
}

#[test]
fn native_ramp_apply_then_save_restarts_with_the_accepted_settings() {
    let (ramp, saved, loaded) = exercise_save(false, None);
    assert!(ramp.contains("Ramp-down accepted"), "{ramp}");
    assert!(saved.contains("Settings saved"), "{saved}");
    let loaded = loaded.expect("native Save command did not create the configuration");
    assert_eq!(loaded.ramp_down_percent_per_second, 12.5);
    assert!(loaded.start_in_curve);
    assert!(loaded.unify_fans);
}

#[test]
fn native_save_failure_keeps_the_service_cause_and_never_claims_saved() {
    let (ramp, saved, loaded) = exercise_save(true, None);
    assert!(ramp.contains("Ramp-down accepted"), "{ramp}");
    assert!(saved.contains("Save settings failed"), "{saved}");
    assert!(saved.contains("cannot save settings"), "{saved}");
    assert!(!saved.contains("Settings saved"), "{saved}");
    assert!(loaded.is_none());
}

#[test]
fn native_curve_apply_and_save_preserve_edge_spaces() {
    let expression = " T / 2 ";
    let (curve, saved, loaded) = exercise_save(false, Some(expression));
    assert!(curve.contains("Curve accepted"), "{curve}");
    assert!(saved.contains("Settings saved"), "{saved}");
    let loaded = loaded.expect("native Save did not preserve the spaced curve");
    assert_eq!(loaded.cpu.function, expression);
    assert_eq!(loaded.gpu.function, expression);
}

#[test]
fn native_curve_apply_and_save_preserve_complete_long_expression() {
    let expression = format!("T{}", "+0".repeat(150));
    let (curve, saved, loaded) = exercise_save(false, Some(&expression));
    assert!(curve.contains("Curve accepted"), "{curve}");
    assert!(saved.contains("Settings saved"), "{saved}");
    let loaded = loaded.expect("native Save did not preserve the long curve");
    assert_eq!(loaded.cpu.function, expression);
    assert_eq!(loaded.gpu.function, expression);
}

#[test]
fn native_curve_apply_can_be_saved_immediately_without_waiting_for_a_poll() {
    let (curve, saved, loaded) = exercise_save(false, Some("T / 2"));
    assert!(curve.contains("Curve accepted"), "{curve}");
    assert!(saved.contains("Settings saved"), "{saved}");
    let loaded = loaded.expect("native Save after Apply did not create the configuration");
    assert_eq!(loaded.cpu.function, "T / 2");
    assert_eq!(loaded.gpu.function, "T / 2");
}
