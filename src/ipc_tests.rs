use super::*;
use std::sync::atomic::AtomicUsize;

#[test]
fn authorization_errors_deny_settings_and_persistence_without_losing_public_reads() {
    let path = std::env::temp_dir().join(format!("paveconel-auth-{}-{}.toml",
        std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
    let shared = Arc::new(Shared::from_config(&crate::config::Config::default(), path.clone()));
    let before = shared.runtime_settings();
    let s = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || handle_connection_with_authorizer(server.get(), &s,
        || Err(io::Error::other("token query failed"))));
    let settings = client.settings_v1().unwrap();
    for cmd in ["MODE auto".to_owned(), "CURVE T+1".to_owned(), "UNIFY off".to_owned(),
        "RAMP_RATE 4".to_owned(), "SAVE".to_owned(), format!("SAVE_V1 {}", settings.revision)] {
        assert_eq!(client.request(&cmd).unwrap(), "ERR access denied", "{cmd}");
    }
    assert!(client.settings().is_ok());
    assert!(client.status().is_ok());
    drop(client);
    worker.join().unwrap();
    assert_eq!(shared.runtime_settings(), before);
    assert!(!path.exists());
}

#[test]
fn authorization_is_rechecked_for_every_mutation() {
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    let s = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || {
        let mut count = 0;
        handle_connection_with_authorizer(server.get(), &s, || {
            count += 1;
            Ok(count != 2)
        });
        count
    });
    assert_eq!(client.request("MODE auto").unwrap(), "OK");
    assert!(client.status().is_ok());
    assert_eq!(client.request("MODE curve").unwrap(), "ERR access denied");
    assert_eq!(shared.runtime_settings().mode, Mode::Auto);
    assert_eq!(client.request("MODE curve").unwrap(), "OK");
    drop(client);
    assert_eq!(worker.join().unwrap(), 3);
    assert_eq!(shared.runtime_settings().mode, Mode::Curve);
}

#[test]
fn real_token_query_reverts_before_dispatch() {
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    use windows_sys::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
    let (client, server) = pipe_pair_with_sqos(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION);
    let worker = std::thread::spawn(move || {
        read_line(server.get()).unwrap();
        let allowed = security::authorize_controller(server.get()).unwrap();
        let mut token = std::ptr::null_mut();
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) };
        let error = io::Error::last_os_error();
        if opened != 0 { unsafe { CloseHandle(token); } }
        reply(server.get(), if allowed { "OK controller" } else { "OK observer" });
        // Keep the pipe alive until the client has consumed the reply and closed.
        let _ = read_line(server.get());
        (opened, error.raw_os_error())
    });
    let result = client.request("MODE auto").unwrap();
    let admin = unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } != 0;
    assert_eq!(result, if admin { "OK controller" } else { "OK observer" });
    drop(client);
    assert_eq!(worker.join().unwrap(), (0, Some(1008))); // ERROR_NO_TOKEN
}


#[test]
fn denied_peer_cannot_change_mode_and_next_status_stays_framed() {
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    let before = shared.runtime_settings();
    let s = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || {
        handle_connection_with_authorizer(server.get(), &s, || Ok(false));
    });
    let result = client.request("MODE auto").unwrap();
    let status = client.status().unwrap();
    drop(client);
    worker.join().unwrap();
    assert_eq!(result, "ERR access denied");
    assert_eq!(status.mode, 1);
    assert_eq!(shared.runtime_settings(), before);
}

#[test]
fn missing_sample_does_not_publish_cached_telemetry_as_live() {
    let shared = Shared::new("T".into(), "T".into(), true);
    shared.set_telemetry(crate::control::Telemetry { cpu_temp: 77, ..Default::default() });
    shared.set_error("EC sample unavailable; maximum cooling requested");
    assert_eq!(snapshot_line(&shared), "ERR EC sample unavailable; maximum cooling requested");
}

#[test]
fn versioned_settings_reject_invalid_startup_ramp_without_granting_token() {
    let mut cfg = crate::config::Config::default();
    cfg.ramp_down_percent_per_second = f64::NAN;
    let path = std::env::temp_dir().join(format!("paveconel-invalid-v1-{}-{}.toml", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
    let shared = Arc::new(Shared::from_config(&cfg, path.clone()));
    let s = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &s));
    assert!(client.request("SETTINGS_V1").unwrap().starts_with("ERR "));
    assert!(client.request("SAVE_V1 0").unwrap().contains("on this connection"));
    assert!(!path.exists());
    drop(client);
    worker.join().unwrap();
}

#[test]
fn versioned_save_requires_snapshot_from_same_connection() {
    let path = std::env::temp_dir().join(format!("paveconel-revision-unobserved-{}-{}.toml", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
    let shared = Arc::new(Shared::from_config(&crate::config::Config::default(), path.clone()));
    let s = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &s));
    for frame in ["SAVE_V1 0", "SAVE_V1 +0", "SAVE_V1 0 extra", "SAVE_V1", "SAVE_V1 18446744073709551616"] {
        assert!(client.request(frame).unwrap().starts_with("ERR "), "accepted {frame}");
        assert!(!path.exists(), "{frame} unexpectedly wrote a file");
    }
    drop(client);
    worker.join().unwrap();
}

#[test]
fn versioned_parser_rejects_bad_frames_and_preserves_utf8_lengths() {
    let good = parse_versioned_settings("OK 7 1 0 2.5 2 3 éT  ").unwrap();
    assert_eq!(good.settings.curve_cpu, "é");
    assert_eq!(good.settings.curve_gpu, "T  ");
    for frame in [
        "ERR unknown command", "OK 0 2 1 0 1 1 TT", "OK 0 1 2 0 1 1 TT",
        "OK 0 1 1 NaN 1 1 TT", "OK -1 1 1 0 1 1 TT", "OK 0 1 1 0 1 1 é",
        "OK 0 1 1 0 2 1 TT", "OK 0 1 1 0 1025 0 T", "OK 0 1 1 0 1 1 T\n",
    ] {
        assert!(parse_versioned_settings(frame).is_err(), "accepted {frame:?}");
    }
}

#[test]
fn versioned_snapshot_is_coherent_and_connection_scoped() {
    let shared = Arc::new(Shared::new("T + 1".into(), "T / 2".into(), true));
    let (client, server) = pipe_pair();
    let s = shared.clone();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &s));
    let versioned = client.settings_v1().unwrap();
    assert_eq!(versioned.settings, shared.runtime_settings());
    let (other, other_server) = pipe_pair();
    let s = shared.clone();
    let other_worker = std::thread::spawn(move || serve_test_connection(other_server.get(), &s));
    assert!(other.save_settings_v1(versioned.revision).unwrap_err().to_string().contains("on this connection"));
    drop(other);
    other_worker.join().unwrap();
    drop(client);
    worker.join().unwrap();
}

#[test]
fn versioned_save_rejects_stale_revision_without_writing() {
    let path = std::env::temp_dir().join(format!("paveconel-revision-ipc-{}-{}.toml", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
    let shared = Arc::new(Shared::from_config(&crate::config::Config::default(), path.clone()));
    let server_shared = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    let first = client.request("SETTINGS_V1").unwrap();
    let rev = first.split_whitespace().nth(1).unwrap().to_string();
    client.set_mode(false).unwrap();
    assert!(client.request(&format!("SAVE_V1 {rev}")).unwrap().contains("stale settings revision"));
    assert!(!path.exists());
    let current = client.request("SETTINGS_V1").unwrap();
    let rev = current.split_whitespace().nth(1).unwrap();
    assert_eq!(client.request(&format!("SAVE_V1 {rev}")).unwrap(), "OK");
    assert!(path.exists());
    drop(client);
    worker.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn pipe_lines_have_a_finite_memory_bound() {
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || read_line(server.get()));
    let bytes = vec![b'x'; 4097];
    let mut frame = bytes;
    frame.push(b'\n');
    let _ = client_transfer(client.handle.get(), &mut frame, true, Instant::now() + Duration::from_secs(1));
    drop(client);
    let result = worker.join().unwrap();
    assert!(result.is_err(), "oversized line was accepted");
}

#[test]
fn raw_control_frames_with_cr_are_rejected_before_mutation() {
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    let before = shared.runtime_settings();
    let server_shared = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    for frame in [
        "RAMP_RATE 12\r\n",
        "RAMP_RATE 1\r2\n",
        "CURVE T\r*2\n",
        "MODE auto\r\n",
        "UNIFY off\r\n",
    ] {
        let response = client_exchange(client.handle.get(), &mut frame.as_bytes().to_vec(),
            Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(
            response.starts_with("ERR "),
            "accepted {frame:?}: {response}"
        );
        assert_eq!(shared.runtime_settings(), before);
    }
    drop(client);
    worker.join().unwrap();
}

#[test]
fn rejected_control_commands_do_not_mutate_active_settings() {
    let shared = Arc::new(Shared::new("T".into(), "T * 2".into(), true));
    let before = shared.runtime_settings();
    let server_shared = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    for command in [
        "MODE invalid",
        "MODE curve extra",
        "UNIFY invalid",
        "UNIFY off extra",
        "CURVE (",
        "CURVE true",
        "CURVE 1.0 / 0.0",
        "CURVE 0.0 / 0.0",
        "CURVE missing",
        "CURVE T = 10",
    ] {
        let result = client.request(command).unwrap();
        assert!(result.starts_with("ERR "), "accepted {command:?}: {result}");
        assert_eq!(shared.runtime_settings(), before);
    }
    let oversized = format!("CURVE {}", "1 + ".repeat(300) + "1");
    assert!(client.request(&oversized).unwrap().starts_with("ERR "));
    assert_eq!(shared.runtime_settings(), before);
    drop(client);
    worker.join().unwrap();
}

#[test]
fn save_parse_error_is_one_frame_and_does_not_desynchronize_settings() {
    let path = std::env::temp_dir().join(format!(
        "paveconel-ipc-malformed-{}-{}.toml",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    ));
    let original = "[fan\n";
    std::fs::write(&path, original).unwrap();
    let shared = Arc::new(Shared::from_config(
        &crate::config::Config::default(),
        path.clone(),
    ));
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &shared));
    let error = client.save_settings().unwrap_err().to_string();
    assert!(
        error.contains(path.to_str().unwrap()),
        "missing path: {error}"
    );
    assert_eq!(client.settings().unwrap().ramp_down_percent_per_second, 0.0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    drop(client);
    worker.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn save_uses_only_server_bound_scratch_config_path() {
    let path = std::env::temp_dir().join(format!(
        "paveconel-ipc-save-{}-{}.toml",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    ));
    let shared = Arc::new(Shared::from_config(
        &crate::config::Config::default(),
        path.clone(),
    ));
    let server_shared = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    client.set_mode(false).unwrap();
    client.set_curve("T / 2").unwrap();
    client.set_unify(false).unwrap();
    client.set_ramp_rate(19.5).unwrap();
    assert!(client
        .request("SAVE C:/not-allowed.toml")
        .unwrap()
        .starts_with("ERR "));
    assert!(!path.exists());
    client.save_settings().unwrap();
    let loaded = crate::config::load(&path);
    assert_eq!(
        Shared::from_config(&loaded, path.clone()).runtime_settings(),
        shared.runtime_settings()
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let before = shared.runtime_settings();
    let error = client.save_settings().unwrap_err().to_string();
    assert!(
        error.contains(path.to_str().unwrap()),
        "missing destination: {error}"
    );
    assert_eq!(shared.runtime_settings(), before);
    std::fs::remove_dir(&path).unwrap();
    drop(client);
    worker.join().unwrap();
}

#[test]
fn ramp_down_round_trip_rejects_invalid_arguments_without_mutation() {
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    let server_shared = shared.clone();
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    for seconds in [0.0, 0.01, 0.07, 0.29, 0.25, 0.5, 1.2, 1.25, 300.0, 25.25] {
        client.set_ramp_rate(seconds).unwrap();
        assert_eq!(client.settings().unwrap().ramp_down_percent_per_second, seconds);
    }
    for argument in [
        "", "NaN", "inf", "-inf", "-1", "300.001", "0.001", "1.234", "12.345", "10 extra", " 10", "10 ",
    ] {
        let response = client.request(&format!("RAMP_RATE {argument}")).unwrap();
        assert!(
            response.starts_with("ERR "),
            "accepted {argument:?}: {response}"
        );
        assert_eq!(shared.runtime_settings().ramp_down_percent_per_second, 25.25);
    }
    for seconds in [f64::NAN, f64::INFINITY, -1.0, 301.0] {
        assert_eq!(
            client.set_ramp_rate(seconds).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    drop(client);
    worker.join().unwrap();
}

#[test]
fn settings_round_trip_without_changing_legacy_status() {
    let shared = Arc::new(Shared::new("T * 2".into(), "T / 2".into(), true));
    shared.set_ramp_down_percent_per_second(12.5).unwrap();
    let expected_status = snapshot_line(&shared);
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || handle_connection(server.get(), &shared));
    assert_eq!(client.settings().unwrap().ramp_down_percent_per_second, 12.5);
    assert_eq!(client.request("STATUS").unwrap(), expected_status);
    drop(client);
    worker.join().unwrap();
}

#[test]
fn status_rejects_unsafe_startup_curves_as_one_bounded_error_frame() {
    for curve in [
        "T\rMODE auto".to_string(),
        "T\nOK extra".to_string(),
        "T\t+1".to_string(),
        "T\0+1".to_string(),
        "T\u{85}+1".to_string(),
        "T".repeat(crate::config::MAX_CURVE_BYTES + 1),
        "T".repeat(MAX_STATUS_BYTES + 1),
    ] {
        let shared = Arc::new(Shared::new(curve.clone(), curve, true));
        let (client, server) = pipe_pair();
        let server_shared = shared.clone();
        let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
        let response = client.request("STATUS").unwrap();
        assert_eq!(response, "ERR invalid STATUS curve");
        assert!(response.len() < 128);
        drop(client);
        worker.join().unwrap();
    }
}

#[test]
fn leading_and_trailing_curve_spaces_round_trip_without_canonicalization() {
    let curve = " T / 2 ";
    let shared = Arc::new(Shared::new(curve.to_string(), curve.to_string(), true));
    let (client, server) = pipe_pair();
    let server_shared = shared.clone();
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));
    client.set_curve(curve).unwrap();
    assert_eq!(client.status().unwrap().curve, curve);
    assert_eq!(shared.curve_cpu(), curve);
    drop(client);
    worker.join().unwrap();
}

#[test]
fn settings_reject_legacy_unknown_and_malformed_responses() {
    for response in [
        "ERR unknown command",
        "OK",
        "OK NaN",
        "OK inf",
        "OK -1",
        "OK 301",
        "OK 1 2",
        "OK  2",
        "OK 2 ",
    ] {
        let (client, server) = pipe_pair();
        let worker = std::thread::spawn(move || {
            assert_eq!(read_line(server.get()).unwrap(), "SETTINGS");
            reply(server.get(), response);
        });
        let result = client.settings();
        drop(client);
        worker.join().unwrap();
        assert!(result.is_err(), "accepted {response:?}");
    }
}

static NEXT_PIPE: AtomicUsize = AtomicUsize::new(0);

/// Never connect a test to the installed cooling service's production pipe.
struct TestPipe(SafeHandle);

impl TestPipe {
    fn get(&self) -> HANDLE {
        self.0.get()
    }
}

impl Drop for TestPipe {
    fn drop(&mut self) {
        unsafe {
            DisconnectNamedPipe(self.get());
            CloseHandle(self.get());
        }
    }
}

fn pipe_pair() -> (IpcClient, TestPipe) {
    pipe_pair_with_sqos(0)
}

fn pipe_pair_with_sqos(sqos: u32) -> (IpcClient, TestPipe) {
    let name = format!(
        r"\\.\pipe\paveconel.ipc-test.{}.{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    );
    assert_ne!(name, PIPE_NAME);
    let name = wide(&name);
    let server = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            4096,
            4096,
            2000,
            std::ptr::null(),
        )
    };
    assert_ne!(
        server,
        INVALID_HANDLE_VALUE,
        "{}",
        io::Error::last_os_error()
    );
    let server = TestPipe(SafeHandle(server));
    let client = unsafe {
        CreateFileW(
            name.as_ptr(),
            0xC000_0000,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | sqos,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        client,
        INVALID_HANDLE_VALUE,
        "{}",
        io::Error::last_os_error()
    );
    let connected = unsafe { ConnectNamedPipe(server.get(), std::ptr::null_mut()) != 0 }
        || unsafe { GetLastError() == 0x217 };
    assert!(connected, "{}", io::Error::last_os_error());
    // Use the same test-only ownership seam as hidden native UI integration tests.
    (unsafe { IpcClient::from_test_handle(client) }, server)
}

#[test]
fn production_handler_denies_anonymous_mutation_but_keeps_status() {
    use windows_sys::Win32::Storage::FileSystem::SECURITY_SQOS_PRESENT;
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    let before = shared.runtime_settings();
    let s = shared.clone();
    let (client, server) = pipe_pair_with_sqos(SECURITY_SQOS_PRESENT);
    let worker = std::thread::spawn(move || handle_connection(server.get(), &s));
    let result = client.request("MODE auto").unwrap();
    let status = client.status().unwrap();
    drop(client);
    worker.join().unwrap();
    assert_eq!(result, "ERR access denied");
    assert_eq!(status.mode, 1);
    assert_eq!(shared.runtime_settings(), before);
}

#[test]
fn listener_refuses_an_existing_pipe_name() {
    let name = wide(&format!(r"\\.\pipe\paveconel.first-test.{}.{}",
        std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
    let anchor = security::create_listener(&name, true).unwrap();
    let second_first = security::create_listener(&name, true);
    let next = security::create_listener(&name, false);
    assert!(second_first.is_err(), "server attached to a pre-existing pipe");
    assert!(next.is_ok(), "server could not retain its next listening instance");
    drop(anchor);
}

#[test]
fn client_remains_compatible_with_the_server_line_protocol() {
    let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
    shared.set_telemetry(crate::control::Telemetry {
        cpu_temp: 63,
        gpu_temp: 43,
        cpu_set: 37,
        gpu_set: 38,
        cpu_duty: 31,
        gpu_duty: 32,
        cpu_rpm: 1524,
        gpu_rpm: 1577,
        mode: 6,
    });
    let (client, server) = pipe_pair();
    let server_shared = shared.clone();
    // Only in-memory state is used. Never send STOP to the real handler in a test.
    let worker = std::thread::spawn(move || serve_test_connection(server.get(), &server_shared));

    let status = client.status().unwrap();
    assert_eq!((status.cpu_temp, status.gpu_temp), (63, 43));
    assert_eq!((status.cpu_set, status.gpu_set), (37, 38));
    assert_eq!((status.cpu_duty, status.gpu_duty), (31, 32));
    assert_eq!((status.cpu_rpm, status.gpu_rpm), (1524, 1577));
    assert_eq!((status.mode, status.unify), (1, true));

    for enabled in [false, true] {
        client.set_mode(enabled).unwrap();
        client.set_unify(enabled).unwrap();
        let status = client.status().unwrap();
        assert_eq!(status.mode, u8::from(enabled));
        assert_eq!(status.unify, enabled);
    }
    let expression = "(T - 45) * (T - 45) / 12";
    client.set_curve(expression).unwrap();
    assert_eq!(client.status().unwrap().curve, expression);
    assert_eq!(shared.curve_gpu(), expression);
    assert!(client
        .set_curve("")
        .unwrap_err()
        .to_string()
        .contains("empty curve"));
    assert_eq!(client.status().unwrap().curve, expression);
    assert_eq!(
        client.set_curve("T\nMODE auto").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(client.status().unwrap().mode, 1);

    // A fake control-loop response exercises the real server without any EC access.
    shared.set_reg_response((0x5A, None, Some(70)));
    assert_eq!(client.reg_read(0x5A).unwrap(), Some(70));
    let request = shared.take_reg_request().unwrap();
    assert_eq!(request.reg, 0x5A);
    assert!(request.write.is_none());
    assert_eq!(
        client.reg_write(0x2C, 0).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(shared.take_reg_request().is_none());
    drop(client);
    worker.join().unwrap();
}

#[test]
fn stop_accepts_legacy_ok_without_contacting_scm() {
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.get()).unwrap(), "STOP");
        reply(server.get(), "OK");
        let _ = read_line(server.get());
    });
    assert!(client.stop_service().is_ok());
    drop(client);
    worker.join().unwrap();
}

#[test]
fn status_preserves_numeric_boundaries_and_curve_spacing() {
    let curve = "(T - 45)  *  2";
    let snapshot = parse_snapshot(&format!("OK 0 255 0 255 255 0 0 65535 0 0 {curve}")).unwrap();
    assert_eq!((snapshot.cpu_temp, snapshot.gpu_temp), (0, 255));
    assert_eq!((snapshot.cpu_set, snapshot.gpu_set), (0, 255));
    assert_eq!((snapshot.cpu_duty, snapshot.gpu_duty), (255, 0));
    assert_eq!((snapshot.cpu_rpm, snapshot.gpu_rpm), (0, 65535));
    assert_eq!((snapshot.mode, snapshot.unify), (0, false));
    assert_eq!(snapshot.curve, curve);
}

#[test]
fn malformed_status_replies_are_errors() {
    for reply in [
        "ERR unavailable",
        "OK",
        "OK 1 2 3",
        "OK x 43 31 31 31 31 1524 1577 1 1 T",
        "OK -1 43 31 31 31 31 1524 1577 1 1 T",
        "OK 4294967296 43 31 31 31 31 1524 1577 1 1 T",
    ] {
        assert!(
            parse_snapshot(reply).is_err(),
            "accepted malformed reply: {reply}"
        );
    }
}

#[test]
fn full_nonblocking_pipe_write_returns_write_zero_instead_of_spinning() {
    use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};

    let (client, server) = pipe_pair();
    let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
    let changed =
        unsafe { SetNamedPipeHandleState(server.get(), &mode, std::ptr::null(), std::ptr::null()) };
    assert_ne!(changed, 0, "{}", io::Error::last_os_error());

    let data = [b'x'; 4096];
    let mut full = false;
    for _ in 0..64 {
        let mut written = 0;
        let ok = unsafe {
            WriteFile(
                server.get(),
                data.as_ptr(),
                data.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0, "{}", io::Error::last_os_error());
        if written == 0 {
            full = true;
            break;
        }
    }
    assert!(
        full,
        "test did not reproduce a successful zero-progress WriteFile"
    );

    let (done, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        done.send(write_all(server.get(), b"x")).unwrap();
    });
    let result = completion.recv_timeout(Duration::from_millis(500));
    // Closing the unread peer releases a regressed spinning writer before assertion.
    drop(client);
    worker.join().unwrap();
    let error = result
        .expect("write_all spun on a zero-progress WriteFile")
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
}

#[test]
fn curve_line_breaks_are_rejected_before_any_bytes_are_sent() {
    for expression in ["T\nMODE auto", "T\rMODE auto", "T\r\nMODE auto"] {
        let (client, server) = pipe_pair();
        let worker = std::thread::spawn(move || {
            let mut commands = Vec::new();
            while let Ok(command) = read_line(server.get()) {
                commands.push(command);
                reply(server.get(), "OK");
            }
            commands
        });
        let result = client.set_curve(expression);
        drop(client);
        let commands = worker.join().unwrap();
        let error = result.expect_err(&format!("curve accepted {expression:?}; sent {commands:?}"));
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(
            commands.is_empty(),
            "invalid input sent commands: {commands:?}"
        );
    }
}

#[test]
fn status_rejects_undefined_mode_and_unify_flags() {
    for field in [8, 9] {
        for value in [2, 255, 256, u32::MAX] {
            let mut fields = [63, 43, 31, 32, 30, 31, 1524, 1577, 1, 1];
            fields[field] = value;
            let numbers: Vec<String> = fields.iter().map(u32::to_string).collect();
            let reply = format!("OK {} T * 2", numbers.join(" "));
            assert!(
                parse_snapshot(&reply).is_err(),
                "flag {field} accepted {value}"
            );
        }
    }
}

#[test]
fn status_rejects_numbers_that_would_truncate() {
    for field in 0..9 {
        let maximum = if matches!(field, 6 | 7) {
            u16::MAX as u32
        } else {
            u8::MAX as u32
        };
        for value in [maximum + 1, u32::MAX] {
            let mut fields = [63, 43, 31, 32, 30, 31, 1524, 1577, 1, 1];
            fields[field] = value;
            let numbers: Vec<String> = fields.iter().map(u32::to_string).collect();
            let reply = format!("OK {} T * 2", numbers.join(" "));
            assert!(
                parse_snapshot(&reply).is_err(),
                "field {field} accepted {value}"
            );
        }
    }
}

#[test]
fn drop_does_not_wait_for_a_silent_peer() {
    let (client, server) = pipe_pair();
    let (done, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        drop(client);
        done.send(()).unwrap();
    });
    let result = completion.recv_timeout(Duration::from_millis(500));
    // Release a regressed blocking destructor before asserting, so RED cannot hang.
    drop(server);
    worker.join().unwrap();
    assert!(
        result.is_ok(),
        "client drop waited for an unsolicited BYE reply"
    );
}

#[test]
fn drop_does_not_write_to_a_full_pipe() {
    use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};

    let (client, server) = pipe_pair();
    let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
    let changed = unsafe {
        SetNamedPipeHandleState(
            client.handle.get(),
            &mode,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_ne!(changed, 0, "{}", io::Error::last_os_error());

    let data = [b'x'; 4096];
    let mut full = false;
    for _ in 0..64 {
        let written = client_transfer(client.handle.get(), &mut data.clone(), true,
            Instant::now() + Duration::from_secs(1)).unwrap();
        if written == 0 {
            full = true;
            break;
        }
    }
    assert!(full, "test did not fill the client's outgoing pipe");
    let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
    let changed = unsafe {
        SetNamedPipeHandleState(
            client.handle.get(),
            &mode,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_ne!(changed, 0, "{}", io::Error::last_os_error());

    let (done, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        drop(client);
        done.send(()).unwrap();
    });
    let result = completion.recv_timeout(Duration::from_millis(500));
    // Release a regressed BYE write before asserting, so RED cannot hang.
    drop(server);
    worker.join().unwrap();
    assert!(
        result.is_ok(),
        "client drop tried to write BYE to a full pipe"
    );
}

#[test]
fn mutating_commands_require_exact_ok_acknowledgement() {
    let commands = ["MODE curve", "CURVE T * 2", "UNIFY on", "STOP"];
    for (operation, command) in commands.iter().enumerate() {
        for response in ["ERR denied", "ERR", "OK unexpected payload", "garbage", ""] {
            let (client, server) = pipe_pair();
            let expected = command.to_string();
            let worker = std::thread::spawn(move || {
                assert_eq!(read_line(server.get()).unwrap(), expected);
                reply(server.get(), response);
                let _ = read_line(server.get());
            });
            let result = match operation {
                0 => client.set_mode(true),
                1 => client.set_curve("T * 2"),
                2 => client.set_unify(true),
                3 => client.stop_service(),
                _ => unreachable!(),
            };
            drop(client);
            worker.join().unwrap();
            let error = result.expect_err(&format!("{command} accepted {response:?}"));
            assert!(
                error.to_string().contains(response),
                "server reason was lost: {error}"
            );
        }
    }
}

#[test]
fn reg_read_addresses_round_trip_through_legacy_hex_parser() {
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || {
        while let Ok(command) = read_line(server.get()) {
            if command == "BYE" {
                break;
            }
            let address = command.strip_prefix("REG r ").unwrap();
            // Stable 0.1.2 uses hexadecimal addresses, decimal read-back values.
            match u8::from_str_radix(address.trim_start_matches("0x"), 16) {
                Ok(reg) => reply(server.get(), &format!("OK {reg}")),
                Err(_) => reply(server.get(), "ERR"),
            }
        }
    });
    for reg in 0..=u8::MAX {
        assert_eq!(
            client.reg_read(reg).unwrap(),
            Some(reg),
            "register {reg:#04x}"
        );
    }
    drop(client);
    worker.join().unwrap();
}
