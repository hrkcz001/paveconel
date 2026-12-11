//! STATUS-only companion transport. No service handler or hardware modules.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const MAX_REPLY_BYTES: usize = 4096;
pub const PIPE_NAME: &str = r"\\.\pipe\paveconel";

pub struct IpcClient {
    handle: Mutex<Option<OwnedHandle>>,
    timeout: Duration,
}

// Shared UI type compatibility only; the observer never requests these settings.
#[derive(Debug)]
pub struct ControlSettings {
    pub ramp_down_percent_per_second: f64,
}

// These compatibility methods intentionally do not inspect the handle, lock, or
// format a command: even malformed inputs fail locally before any transport access.
impl IpcClient {
    pub fn connect() -> io::Result<Self> {
        Self::connect_pipe(PIPE_NAME, Duration::from_secs(1))
    }

    fn connect_pipe(name: &str, timeout: Duration) -> io::Result<Self> {
        let name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        // No WaitNamedPipe, retries, or service-start fallback. Opening a busy/missing
        // local pipe fails immediately. Identification prevents server impersonation.
        let handle = unsafe { CreateFileW(name.as_ptr(), 0x0010_0003, 0, std::ptr::null(),
            OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut()) };
        if handle == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
        Ok(Self { handle: Mutex::new(Some(unsafe { OwnedHandle::from_raw_handle(handle) })), timeout })
    }

    pub fn status(&self) -> io::Result<Snapshot> {
        let mut guard = self.handle.try_lock().map_err(|_| io::Error::new(io::ErrorKind::WouldBlock,
            "STATUS connection busy or lock poisoned"))?;
        let handle = guard.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected,
            "STATUS connection closed after an error"))?.as_raw_handle();
        let result = status_exchange(handle, Instant::now() + self.timeout).and_then(|line| parse_snapshot(&line));
        if result.is_err() { *guard = None; }
        result
    }
    pub fn set_mode(&self, _curve: bool) -> io::Result<()> { denied() }
    pub fn set_curve(&self, _expr: &str) -> io::Result<()> { denied() }
    pub fn set_unify(&self, _on: bool) -> io::Result<()> { denied() }
    pub fn settings(&self) -> io::Result<ControlSettings> { denied() }
    pub fn settings_save_review(&self) -> io::Result<(u64, String)> { denied() }
    pub fn save_settings_v1(&self, _revision: u64) -> io::Result<()> { denied() }
    pub fn connection_id(&self) -> u64 { 0 }
    pub fn set_ramp_rate(&self, _seconds: f64) -> io::Result<()> { denied() }
    #[cfg(test)] pub fn save_settings(&self) -> io::Result<()> { denied() }
    pub fn stop_service(&self) -> io::Result<()> { denied() }
    pub fn reg_read(&self, _reg: u8) -> io::Result<Option<u8>> { denied() }
    pub fn reg_write(&self, _reg: u8, _val: u8) -> io::Result<Option<u8>> { denied() }
}

fn status_exchange(handle: HANDLE, deadline: Instant) -> io::Result<String> {
    // This literal is the only production protocol request. No arbitrary command API.
    let mut request = *b"STATUS\n";
    let mut sent = 0;
    while sent < request.len() {
        let n = transfer(handle, &mut request[sent..], true, deadline)?;
        if n == 0 { return Err(io::Error::new(io::ErrorKind::WriteZero, "STATUS write made no progress")); }
        sent += n;
    }
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8];
        if transfer(handle, &mut byte, false, deadline)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF in STATUS reply"));
        }
        if byte[0] == b'\n' { break; }
        if line.len() == MAX_REPLY_BYTES { return Err(invalid_data("STATUS reply too long")); }
        line.push(byte[0]);
    }
    if line.last() == Some(&b'\r') { line.pop(); }
    String::from_utf8(line).map_err(|_| invalid_data("non-UTF-8 STATUS reply"))
}

fn transfer(handle: HANDLE, buffer: &mut [u8], writing: bool, deadline: Instant) -> io::Result<usize> {
    if Instant::now() >= deadline { return Err(timed_out()); }
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() { return Err(io::Error::last_os_error()); }
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event.as_raw_handle();
    let mut n = 0;
    let ok = unsafe {
        if writing {
            WriteFile(handle, buffer.as_ptr(), buffer.len() as u32, &mut n, &mut overlapped)
        } else {
            ReadFile(handle, buffer.as_mut_ptr(), buffer.len() as u32, &mut n, &mut overlapped)
        }
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) { return Err(error); }
        let millis = deadline.saturating_duration_since(Instant::now()).as_millis()
            .saturating_add(1).min((u32::MAX - 1) as u128) as u32;
        let wait = unsafe { WaitForSingleObject(event.as_raw_handle(), millis) };
        if wait != WAIT_OBJECT_0 {
            let error = if wait == WAIT_TIMEOUT { timed_out() } else { io::Error::last_os_error() };
            // Cancellation is asynchronous. Retire the kernel's access to both the
            // stack OVERLAPPED and the caller's buffer before returning. The only
            // potentially OS-dependent drain is this local named-pipe cancellation;
            // the peer need not reply/read/close for CancelIoEx to complete it.
            unsafe {
                CancelIoEx(handle, &overlapped);
                let mut ignored = 0;
                GetOverlappedResult(handle, &overlapped, &mut ignored, 1);
            }
            return Err(error);
        }
        if unsafe { GetOverlappedResult(handle, &overlapped, &mut n, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if n as usize > buffer.len() { return Err(invalid_data("invalid STATUS transfer size")); }
    Ok(n as usize)
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "STATUS exchange timed out")
}

fn denied<T>() -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::PermissionDenied,
        "paveconel-view is STATUS-only; fan control, register access and service stop are disabled"))
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub cpu_temp: u8,
    pub gpu_temp: u8,
    pub cpu_set: u8,
    pub gpu_set: u8,
    pub cpu_duty: u8,
    pub gpu_duty: u8,
    pub cpu_rpm: u16,
    pub gpu_rpm: u16,
    pub mode: u8,
    pub unify: bool,
    pub curve: String,
}

fn parse_snapshot(line: &str) -> io::Result<Snapshot> {
    if line.len() > MAX_REPLY_BYTES { return Err(invalid_data("STATUS reply too long")); }
    if line.chars().any(char::is_control) {
        return Err(invalid_data("control character in STATUS reply"));
    }
    let rest = line.strip_prefix("OK ").ok_or_else(|| invalid_data("bad STATUS reply"))?;
    let fields: Vec<_> = rest.splitn(11, ' ').collect();
    if fields.len() < 10 {
        return Err(invalid_data("short STATUS reply"));
    }
    let number = |i: usize| {
        if fields[i].is_empty() || !fields[i].bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid_data("bad STATUS number"));
        }
        fields[i].parse::<u32>().map_err(|_| invalid_data("bad STATUS number"))
    };
    let byte = |i| u8::try_from(number(i)?)
        .map_err(|_| invalid_data("STATUS byte out of range"));
    let word = |i| u16::try_from(number(i)?)
        .map_err(|_| invalid_data("STATUS word out of range"));
    let flag = |i| match number(i)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid_data("STATUS enum out of range")),
    };
    Ok(Snapshot {
        cpu_temp: byte(0)?, gpu_temp: byte(1)?,
        cpu_set: byte(2)?, gpu_set: byte(3)?,
        cpu_duty: byte(4)?, gpu_duty: byte(5)?,
        cpu_rpm: word(6)?, gpu_rpm: word(7)?,
        mode: u8::from(flag(8)?), unify: flag(9)?,
        curve: fields.get(10).copied().unwrap_or("").to_string(),
    })
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Win32::Foundation::{GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT};

    static NEXT_PIPE: AtomicUsize = AtomicUsize::new(0);

    fn take_request(server: &OwnedHandle) -> Vec<u8> {
        let start = std::time::Instant::now();
        loop {
            let mut available = 0;
            assert_ne!(unsafe { PeekNamedPipe(server.as_raw_handle(), std::ptr::null_mut(), 0,
                std::ptr::null_mut(), &mut available, std::ptr::null_mut()) }, 0);
            if available >= 7 { break; }
            assert!(start.elapsed() < Duration::from_secs(2), "no STATUS request received");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut request = [0u8; 7];
        let mut n = 0;
        assert_ne!(unsafe { windows_sys::Win32::Storage::FileSystem::ReadFile(server.as_raw_handle(),
            request.as_mut_ptr(), 7, &mut n, std::ptr::null_mut()) }, 0);
        assert_eq!(n, 7);
        request.to_vec()
    }

    fn send_reply(server: &OwnedHandle, bytes: &[u8]) {
        let mut n = 0;
        assert_ne!(unsafe { windows_sys::Win32::Storage::FileSystem::WriteFile(server.as_raw_handle(),
            bytes.as_ptr(), bytes.len() as u32, &mut n, std::ptr::null_mut()) }, 0);
        assert_eq!(n as usize, bytes.len());
    }

    #[test]
    fn oversized_status_is_rejected_without_waiting_for_a_newline() {
        let (client, server) = pipe_pair();
        let worker = std::thread::spawn(move || {
            assert_eq!(take_request(&server), b"STATUS\n");
            let mut bytes = b"OK 1 2 3 4 5 6 7 8 1 0 ".to_vec();
            bytes.resize(4097, b'T');
            send_reply(&server, &bytes);
            std::thread::sleep(Duration::from_millis(300));
        });
        let result = client.status();
        worker.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(client.status().unwrap_err().kind(), io::ErrorKind::NotConnected);
        let oversized = format!("OK 1 2 3 4 5 6 7 8 1 0 {}", "T".repeat(4097));
        assert_eq!(parse_snapshot(&oversized).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn invalid_wire_replies_close_the_connection_without_default_telemetry() {
        for bytes in [b"ERR unavailable\n".as_slice(), b"OK 1 2 3 4 5 6 7 8 2 0 T\n",
            b"OK 1 2 3 4 5 6 7 8 1 0 \xFF\n", b"OK 1 2 3 4 5 6 7 8 1 0 T\rX\n"] {
            let (client, server) = pipe_pair();
            let worker = std::thread::spawn(move || {
                assert_eq!(take_request(&server), b"STATUS\n");
                send_reply(&server, bytes);
            });
            assert_eq!(client.status().unwrap_err().kind(), io::ErrorKind::InvalidData);
            worker.join().unwrap();
            assert_eq!(client.status().unwrap_err().kind(), io::ErrorKind::NotConnected);
        }
    }

    #[test]
    fn silent_or_trickling_peer_times_out_and_connection_cannot_be_reused() {
        for trickle in [false, true] {
            let (client, server) = pipe_pair();
            let worker = std::thread::spawn(move || {
                assert_eq!(take_request(&server), b"STATUS\n");
                if trickle {
                    for byte in b"OK 63 43 37 38 31 32 1524 1577 1 1 T\n" {
                        let mut n = 0;
                        if unsafe { WriteFile(server.as_raw_handle(), byte, 1, &mut n, std::ptr::null_mut()) } == 0 { break; }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                } else {
                    // Release even a regressed blocking client: never hang the runner.
                    std::thread::sleep(Duration::from_millis(500));
                }
            });
            let start = std::time::Instant::now();
            let result = client.status();
            let elapsed = start.elapsed();
            worker.join().unwrap();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
            assert!(elapsed < Duration::from_millis(350), "unbounded {elapsed:?}");
            assert_eq!(client.status().unwrap_err().kind(), io::ErrorKind::NotConnected);
        }
    }

    #[test]
    fn full_outgoing_pipe_times_out_without_unbounded_write_or_drop() {
        use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};
        let (client, server) = pipe_pair_with_state_access(true);
        let handle = client.handle.lock().unwrap().as_ref().unwrap().as_raw_handle();
        let nowait = PIPE_NOWAIT;
        assert_ne!(unsafe { SetNamedPipeHandleState(handle, &nowait, std::ptr::null(), std::ptr::null()) }, 0);
        let mut filled = false;
        for _ in 0..1024 {
            if transfer(handle, &mut [0u8; 4096], true, Instant::now() + Duration::from_secs(1)).unwrap() == 0 { filled = true; break; }
        }
        assert!(filled, "could not fill fixture pipe");
        let wait = PIPE_WAIT;
        assert_ne!(unsafe { SetNamedPipeHandleState(handle, &wait, std::ptr::null(), std::ptr::null()) }, 0);
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            drop(server);
        });
        let start = std::time::Instant::now();
        let result = client.status();
        drop(client);
        let elapsed = start.elapsed();
        worker.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(elapsed < Duration::from_millis(350), "unbounded {elapsed:?}");
    }

    #[test]
    fn isolated_transport_sends_only_status_and_drop_sends_nothing() {
        let (client, server) = pipe_pair();
        let worker = std::thread::spawn(move || {
            for _ in 0..2 {
                assert_eq!(take_request(&server), b"STATUS\n");
                send_reply(&server, b"OK 63 43 37 38 31 32 1524 1577 1 1 (T - ");
                send_reply(&server, b"45) * 2\r\n");
            }
            let start = std::time::Instant::now();
            loop {
                let mut available = 0;
                let ok = unsafe { PeekNamedPipe(server.as_raw_handle(), std::ptr::null_mut(), 0,
                    std::ptr::null_mut(), &mut available, std::ptr::null_mut()) };
                if ok == 0 { break; }
                assert_eq!(available, 0, "drop wrote a non-STATUS command");
                assert!(start.elapsed() < Duration::from_secs(2), "client did not close");
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        for _ in 0..2 {
            let s = client.status().unwrap();
            assert_eq!((s.cpu_temp, s.gpu_temp, s.cpu_set, s.gpu_set), (63, 43, 37, 38));
            assert_eq!((s.cpu_duty, s.gpu_duty, s.cpu_rpm, s.gpu_rpm), (31, 32, 1524, 1577));
            assert_eq!((s.mode, s.unify, s.curve.as_str()), (1, true, "(T - 45) * 2"));
        }
        drop(client);
        worker.join().unwrap();
    }

    fn pipe_pair() -> (IpcClient, OwnedHandle) {
        pipe_pair_with_state_access(false)
    }

    fn pipe_pair_with_state_access(state_access: bool) -> (IpcClient, OwnedHandle) {
        // Never use connect(): all tests address only their own unique local pipe.
        let name = format!(r"\\.\pipe\paveconel.view-test.{}.{}", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed));
        assert_ne!(name, r"\\.\pipe\paveconel");
        let wide_name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        let server = unsafe { CreateNamedPipeW(wide_name.as_ptr(), PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, std::ptr::null()) };
        assert_ne!(server, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
        let server = unsafe { OwnedHandle::from_raw_handle(server) };
        let client = if state_access {
            // Only this isolated fill fixture needs FILE_WRITE_ATTRIBUTES to toggle
            // PIPE_NOWAIT. Production opens with data/synchronize rights alone.
            let handle = unsafe { CreateFileW(wide_name.as_ptr(), 0x0010_0103, 0,
                std::ptr::null(), OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut()) };
            assert_ne!(handle, INVALID_HANDLE_VALUE);
            IpcClient { handle: Mutex::new(Some(unsafe { OwnedHandle::from_raw_handle(handle) })),
                timeout: Duration::from_millis(100) }
        } else { IpcClient::connect_pipe(&name, Duration::from_millis(100)).unwrap() };
        assert!(unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) != 0 }
            || unsafe { GetLastError() == 535 }, "{}", io::Error::last_os_error());
        (client, server)
    }

    #[test]
    fn every_non_status_method_is_denied_before_any_pipe_bytes() {
        let (client, server) = pipe_pair();
        for curve in [false, true] {
            assert_eq!(client.set_mode(curve).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(client.set_unify(curve).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        for expr in ["T", "", "T\nSTATUS"] {
            assert_eq!(client.set_curve(expr).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        assert_eq!(client.stop_service().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(client.settings().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(client.save_settings().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(client.settings_save_review().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        for revision in [0, 1, u64::MAX] {
            assert_eq!(client.save_settings_v1(revision).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        assert_eq!(client.connection_id(), 0);
        for seconds in [0.0, 10.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(client.set_ramp_rate(seconds).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        for reg in [0, 0x5A, 255] {
            assert_eq!(client.reg_read(reg).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(client.reg_write(reg, 100).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        let mut available = 999;
        assert_ne!(unsafe { PeekNamedPipe(server.as_raw_handle(), std::ptr::null_mut(), 0,
            std::ptr::null_mut(), &mut available, std::ptr::null_mut()) }, 0);
        assert_eq!(available, 0, "read-only rejection wrote protocol bytes");
    }

    #[test]
    fn status_rejects_malformed_numbers_enums_and_control_characters() {
        let baseline = "OK 1 2 3 4 5 6 7 8 1 0 T";
        for (index, value) in [(1, "256"), (2, "-1"), (3, "4294967296"),
            (4, "+1"), (5, "1.0"), (6, ""), (7, "65536"), (8, "-1"),
            (9, "2"), (9, "255"), (10, "2")] {
            let mut fields: Vec<_> = baseline.split(' ').collect();
            fields[index] = value;
            assert_eq!(parse_snapshot(&fields.join(" ")).unwrap_err().kind(),
                io::ErrorKind::InvalidData, "field {index}: {value:?}");
        }
        for line in ["ERR unavailable", "OK", "OK 1 2 3", "OK 1 2 3 4 5 6 7 8 1 0 T\nMODE auto",
            "OK 1 2 3 4 5 6 7 8 1 0 T\r", "OK 1 2 3 4 5 6 7 8 1 0 T\0"] {
            assert_eq!(parse_snapshot(line).unwrap_err().kind(), io::ErrorKind::InvalidData,
                "accepted {line:?}");
        }
    }

    #[test]
    fn status_preserves_numeric_boundaries_and_curve_spacing() {
        let s = parse_snapshot("OK 0 255 0 255 255 0 0 65535 1 0 (T - 45)  *  2").unwrap();
        assert_eq!((s.cpu_temp, s.gpu_temp), (0, 255));
        assert_eq!((s.cpu_set, s.gpu_set), (0, 255));
        assert_eq!((s.cpu_duty, s.gpu_duty), (255, 0));
        assert_eq!((s.cpu_rpm, s.gpu_rpm), (0, 65535));
        assert_eq!((s.mode, s.unify), (1, false));
        assert_eq!(s.curve, "(T - 45)  *  2");
    }
}
