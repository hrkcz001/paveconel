//! Actual Win32 fixtures only: never connect to the installed service.
use super::*;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::AtomicUsize;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;

static NEXT_PIPE: AtomicUsize = AtomicUsize::new(0);
const FAILSAFE: Duration = Duration::from_millis(1800);

fn pipe_pair() -> (IpcClient, OwnedHandle) {
    let name = format!(r"\\.\pipe\paveconel.transport-test.{}.{}",
        std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed));
    assert_ne!(name, PIPE_NAME);
    let name = wide(&name);
    let server = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX,
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, std::ptr::null()) };
    assert_ne!(server, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
    let server = unsafe { OwnedHandle::from_raw_handle(server) };
    let client = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ_WRITE, 0, std::ptr::null(),
        OPEN_EXISTING, FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
    assert_ne!(client, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
    assert!(unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) != 0 }
        || unsafe { GetLastError() == 535 }, "{}", io::Error::last_os_error());
    (unsafe { IpcClient::from_test_handle(client) }, server)
}

#[test]
fn fixture_connections_have_distinct_stable_identities() {
    let (first, first_server) = pipe_pair();
    let id = first.connection_id();
    assert_ne!(id, 0);
    assert_eq!(first.connection_id(), id);
    drop(first);
    drop(first_server);
    let (second, _server) = pipe_pair();
    assert_ne!(second.connection_id(), id);
}

#[test]
fn stalled_read_has_one_second_deadline() {
    let (client, server) = pipe_pair();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "SETTINGS");
        let _ = waiting.recv_timeout(FAILSAFE);
    });
    let start = Instant::now();
    let result = client.settings();
    let elapsed = start.elapsed();
    let _ = release.send(());
    worker.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(elapsed >= Duration::from_millis(900), "premature {elapsed:?}");
    assert!(elapsed < Duration::from_millis(1400), "unbounded {elapsed:?}");
}

#[test]
fn partial_reply_does_not_restart_the_frame_deadline() {
    let (client, server) = pipe_pair();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "SETTINGS");
        // Every gap is shorter than the deadline, but the complete frame is not.
        write_all(server.as_raw_handle(), b"O").unwrap();
        if waiting.recv_timeout(Duration::from_millis(600)).is_err() {
            write_all(server.as_raw_handle(), b"K ").unwrap();
            let _ = waiting.recv_timeout(FAILSAFE);
        }
    });
    let start = Instant::now();
    let result = client.settings();
    let elapsed = start.elapsed();
    let _ = release.send(());
    worker.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(elapsed < Duration::from_millis(1400), "per-byte deadline: {elapsed:?}");
}

#[test]
fn acknowledged_setting_then_stalled_settings_is_not_replayed() {
    let (client, server) = pipe_pair();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "RAMP_RATE 12.5");
        reply(server.as_raw_handle(), "OK");
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "SETTINGS");
        let _ = waiting.recv_timeout(FAILSAFE);
        // The only subsequent event must be EOF: no retry, SAVE, BYE or replay.
        let mut available = 0;
        let ok = unsafe { windows_sys::Win32::System::Pipes::PeekNamedPipe(
            server.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(),
            &mut available, std::ptr::null_mut()) };
        assert_eq!(available, 0, "unexpected retry, SAVE, BYE or replay bytes");
        assert_eq!(ok, 0, "timed-out client did not close its connection");
    });
    client.set_ramp_rate(12.5).unwrap();
    let start = Instant::now();
    let result = client.settings();
    let elapsed = start.elapsed();
    assert_eq!(client.settings().unwrap_err().kind(), io::ErrorKind::NotConnected);
    assert_eq!(client.save_settings().unwrap_err().kind(), io::ErrorKind::NotConnected);
    let _ = release.send(());
    worker.join().unwrap();
    drop(client);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(elapsed < Duration::from_millis(1400), "unbounded {elapsed:?}");
}

#[test]
fn busy_connection_returns_would_block_without_interleaving_bytes() {
    let (client, server) = pipe_pair();
    let client = Arc::new(client);
    let (entered, observed) = std::sync::mpsc::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let server_worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "SETTINGS");
        entered.send(()).unwrap();
        let _ = waiting.recv_timeout(FAILSAFE);
        reply(server.as_raw_handle(), "OK 12.5");
        let mut available = 0;
        assert_ne!(unsafe { windows_sys::Win32::System::Pipes::PeekNamedPipe(
            server.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(),
            &mut available, std::ptr::null_mut()) }, 0);
        assert_eq!(available, 0, "busy caller wrote into another exchange");
    });
    let requesting = client.clone();
    let request_worker = std::thread::spawn(move || requesting.settings());
    observed.recv_timeout(FAILSAFE).unwrap();
    let start = Instant::now();
    let result = client.set_ramp_rate(30.0);
    let elapsed = start.elapsed();
    let _ = release.send(());
    let accepted = request_worker.join().unwrap();
    server_worker.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(elapsed < Duration::from_millis(100), "busy call waited {elapsed:?}");
    assert_eq!(accepted.unwrap().ramp_down_percent_per_second, 12.5);
}

#[test]
fn drop_under_stalled_peer_sends_nothing() {
    let (client, server) = pipe_pair();
    let start = Instant::now();
    drop(client);
    assert!(start.elapsed() < Duration::from_millis(100));
    let mut available = 0;
    let ok = unsafe { windows_sys::Win32::System::Pipes::PeekNamedPipe(
        server.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(),
        &mut available, std::ptr::null_mut()) };
    assert_eq!(available, 0, "Drop wrote protocol bytes");
    assert_eq!(ok, 0, "Drop did not close its connection");
}

#[test]
fn full_outgoing_pipe_times_out_without_peer_progress() {
    let (client, server) = pipe_pair();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = waiting.recv_timeout(FAILSAFE);
        drop(server);
    });
    let expression = "T".repeat(65536);
    let start = Instant::now();
    let result = client.set_curve(&expression);
    let elapsed = start.elapsed();
    assert_eq!(client.set_ramp_rate(30.0).unwrap_err().kind(), io::ErrorKind::NotConnected);
    drop(client);
    let _ = release.send(());
    worker.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(elapsed < Duration::from_millis(1400), "write cancellation waited for peer: {elapsed:?}");
}

#[test]
fn lost_mutation_reply_closes_connection_before_another_request() {
    let (client, server) = pipe_pair();
    let worker = std::thread::spawn(move || {
        assert_eq!(read_line(server.as_raw_handle()).unwrap(), "RAMP_RATE 12.5");
        // The mutation may have taken effect: disconnect without acknowledging it.
        drop(server);
    });
    let result = client.set_ramp_rate(12.5);
    worker.join().unwrap();
    assert!(result.is_err(), "lost acknowledgement was reported as success");
    let start = Instant::now();
    let subsequent = client.settings();
    assert_eq!(subsequent.unwrap_err().kind(), io::ErrorKind::NotConnected);
    assert!(start.elapsed() < Duration::from_millis(100), "closed connection retried I/O");
}

#[test]
fn outgoing_write_and_reply_share_one_deadline() {
    let (client, server) = pipe_pair();
    let (release, waiting) = std::sync::mpsc::channel();
    let expression = "T".repeat(8192);
    let frame_len = "CURVE ".len() + expression.len() + 1;
    let worker = std::thread::spawn(move || {
        // Delay draining enough to consume most of the write+read budget.
        if waiting.recv_timeout(Duration::from_millis(600)).is_ok() { return; }
        let mut received = 0;
        while received < frame_len {
            let mut bytes = [0u8; 4096];
            let mut n = 0;
            let ok = unsafe { ReadFile(server.as_raw_handle(), bytes.as_mut_ptr(),
                bytes.len() as u32, &mut n, std::ptr::null_mut()) };
            assert_ne!(ok, 0, "{}", io::Error::last_os_error());
            assert_ne!(n, 0);
            received += n as usize;
        }
        let _ = waiting.recv_timeout(FAILSAFE);
    });
    let start = Instant::now();
    let result = client.set_curve(&expression);
    let elapsed = start.elapsed();
    let _ = release.send(());
    worker.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(elapsed < Duration::from_millis(1400), "write/read used separate budgets: {elapsed:?}");
}
