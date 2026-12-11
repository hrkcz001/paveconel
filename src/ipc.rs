//! Inter-process plumbing between the paveconel Windows service and its tray client.
//!
//! The service is the single owner of the EC; the tray (and any CLI helper) talks to it
//! over a byte-mode named pipe with a tiny line protocol:
//!
//!   client -> server
//!     STATUS             -> "OK <cpu> <gpu> <cpuset> <gpuset> <cpud> <gpud> <cpurpm> <gpurpm> <mode> <unify> <curve>\n"
//!     MODE curve|auto    -> "OK\n"
//!     CURVE <expr>       -> "OK\n" | "ERR <why>\n"
//!     UNIFY on|off       -> "OK\n"
//!     SETTINGS           -> "OK <ramp_down_percent_per_second>\n" | "ERR <why>\n"
//!     RAMP_RATE <pps>    -> "OK\n" | "ERR <why>\n" (finite 0..=300 percentage points/s, max 2 decimals; 0 = immediate)
//!     SAVE               -> "OK\n" | "ERR <why>\n" (startup-bound config only)
//!     SETTINGS_V1        -> "OK <revision> <mode> <unify> <ramp> <cpu-bytes> <gpu-bytes> <cpu><gpu>\n"
//!     SAVE_V1 <revision> -> "OK\n" | "ERR <why>\n" (revision from SETTINGS_V1 on this connection)
//!     REG r <NN>         -> "OK <val>\n" | "ERR\n"
//!     REG w ...          -> "ERR register writes disabled\n"
//!     BYE                -> (close)
//!
//! Register addresses are hexadecimal; reply fields are decimal. The curve is the
//! remainder of the line, so it may contain spaces. `mode` is 0 = EC auto, 1 = curve.
//! `unify` is 0/1. `<cpuset>`/`<gpuset>` are the
//! duties the loop wrote; `<cpud>`/`<gpud>` are the EC's own readbacks of them, which the EC
//! smooths and which therefore differ.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    InitializeSecurityDescriptor, SetSecurityDescriptorDacl, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::state::{Mode, RuntimeSettings, Shared};

#[cfg(test)]
#[path = "ipc_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ipc_transport_tests.rs"]
mod transport_tests;

pub const PIPE_NAME: &str = r"\\.\pipe\paveconel";

const GENERIC_READ_WRITE: u32 = 0xC000_0000;
const MAX_STATUS_BYTES: usize = 4096;
// One budget for the entire client write plus framed reply, never per transfer.
const CLIENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A telemetry snapshot pushed to clients. Mirrors the loop's live state.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub cpu_temp: u8,
    pub gpu_temp: u8,
    /// Duty the loop wrote (curve output).
    pub cpu_set: u8,
    pub gpu_set: u8,
    /// Duty the EC reports back; smoothed, so lower than `cpu_set`/`gpu_set` while ramping.
    pub cpu_duty: u8,
    pub gpu_duty: u8,
    pub cpu_rpm: u16,
    pub gpu_rpm: u16,
    pub mode: u8,
    pub unify: bool,
    pub curve: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlSettings {
    pub ramp_down_percent_per_second: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VersionedControlSettings {
    pub revision: u64,
    pub settings: RuntimeSettings,
}

fn parse_versioned_settings(line: &str) -> io::Result<VersionedControlSettings> {
    let bad = || io::Error::other("bad SETTINGS_V1 reply");
    let mut fields = line.splitn(8, ' ');
    if fields.next() != Some("OK") { return Err(bad()); }
    let number = |s: Option<&str>| -> io::Result<u64> {
        let s = s.ok_or_else(bad)?;
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) { return Err(bad()); }
        s.parse().map_err(|_| bad())
    };
    let revision = number(fields.next())?;
    let mode = match number(fields.next())? { 0 => Mode::Auto, 1 => Mode::Curve, _ => return Err(bad()) };
    let unify = match number(fields.next())? { 0 => false, 1 => true, _ => return Err(bad()) };
    let rate = parse_ramp_rate(fields.next().ok_or_else(bad)?).map_err(|_| bad())?;
    let cpu_len = usize::try_from(number(fields.next())?).map_err(|_| bad())?;
    let gpu_len = usize::try_from(number(fields.next())?).map_err(|_| bad())?;
    let curves = fields.next().ok_or_else(bad)?;
    if cpu_len > crate::config::MAX_CURVE_BYTES || gpu_len > crate::config::MAX_CURVE_BYTES
        || cpu_len.checked_add(gpu_len) != Some(curves.len()) || !curves.is_char_boundary(cpu_len) {
        return Err(bad());
    }
    let (cpu, gpu) = curves.split_at(cpu_len);
    if !status_curve_is_frame_safe(cpu) || !status_curve_is_frame_safe(gpu) { return Err(bad()); }
    Ok(VersionedControlSettings { revision, settings: RuntimeSettings {
        mode, unify, ramp_down_percent_per_second: rate,
        curve_cpu: cpu.to_string(), curve_gpu: gpu.to_string(),
    }})
}

fn parse_ramp_rate(value: &str) -> io::Result<f64> {
    let rate = value
        .parse::<f64>()
        .ok()
        .filter(|v| crate::config::valid_ramp_rate(*v));
    rate.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "ramp_down_percent_per_second must be within 0..=300 to two decimal places",
        )
    })
}

fn read_line(pipe: HANDLE) -> io::Result<String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let mut byte: u8 = 0;
        let mut n: u32 = 0;
        let ok = unsafe { ReadFile(pipe, &mut byte, 1, &mut n, std::ptr::null_mut()) };
        if ok == 0 || n == 0 {
            return Err(io::Error::last_os_error());
        }
        if byte == b'\n' {
            break;
        }
        buf.push(byte);
        if buf.len() > 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pipe line exceeds 4096 bytes",
            ));
        }
    }
    String::from_utf8(buf).map_err(|_| io::Error::other("non-utf8 pipe data"))
}

fn write_all(pipe: HANDLE, data: &[u8]) -> io::Result<()> {
    let mut written = 0usize;
    while written < data.len() {
        let mut n: u32 = 0;
        let ok = unsafe {
            WriteFile(
                pipe,
                data[written..].as_ptr(),
                (data.len() - written) as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "pipe write made no progress",
            ));
        }
        written += n as usize;
    }
    Ok(())
}

fn reply(pipe: HANDLE, line: &str) {
    // Parser/filesystem diagnostics may contain line breaks. An error is one frame,
    // never additional replies or a command injection into the next exchange.
    let escaped;
    let line = if line.starts_with("ERR ") {
        escaped = line.replace('\r', "\\r").replace('\n', "\\n");
        escaped.as_str()
    } else {
        line
    };
    let mut b = line.as_bytes().to_vec();
    b.push(b'\n');
    let _ = write_all(pipe, &b);
}

fn status_curve_is_frame_safe(curve: &str) -> bool {
    curve.len() <= crate::config::MAX_CURVE_BYTES && !curve.chars().any(char::is_control)
}

fn snapshot_line(shared: &Shared) -> String {
    let error = shared.error();
    if !error.is_empty() {
        return format!("ERR {error}");
    }
    let t = shared.telemetry();
    let mode = if shared.mode() == Mode::Curve {
        1u8
    } else {
        0u8
    };
    let unify = if shared.unify() { 1u8 } else { 0u8 };
    let curve = shared.curve_cpu();
    if !status_curve_is_frame_safe(&curve) {
        return "ERR invalid STATUS curve".into();
    }
    let line = format!(
        "OK {} {} {} {} {} {} {} {} {} {} {}",
        t.cpu_temp,
        t.gpu_temp,
        t.cpu_set,
        t.gpu_set,
        t.cpu_duty,
        t.gpu_duty,
        t.cpu_rpm,
        t.gpu_rpm,
        mode,
        unify,
        curve
    );
    if line.len() + 1 > MAX_STATUS_BYTES {
        return "ERR invalid STATUS curve".into();
    }
    line
}

fn parse_snapshot(line: &str) -> io::Result<Snapshot> {
    // "OK 63 43 31 31 31 31 1524 1577 1 1 (T - 45) * (T - 45) / 12"
    let mut it = line.splitn(2, ' ');
    if it.next() != Some("OK") {
        return Err(io::Error::other("bad STATUS reply"));
    }
    let rest = it.next().unwrap_or("");
    // Ten decimal fields, then the curve - which may itself contain spaces, so it is
    // captured whole as the eleventh (and final) `splitn` element.
    let fields: Vec<&str> = rest.splitn(11, ' ').collect();
    if fields.len() < 10 {
        return Err(io::Error::other("short STATUS reply"));
    }
    let n = |i: usize| -> io::Result<u32> {
        fields[i]
            .parse::<u32>()
            .map_err(|_| io::Error::other("bad number in STATUS reply"))
    };
    let byte = |i| -> io::Result<u8> {
        u8::try_from(n(i)?).map_err(|_| io::Error::other("out-of-range byte in STATUS reply"))
    };
    let word = |i| -> io::Result<u16> {
        u16::try_from(n(i)?).map_err(|_| io::Error::other("out-of-range word in STATUS reply"))
    };
    let flag = |i| -> io::Result<bool> {
        match n(i)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(io::Error::other("bad flag in STATUS reply")),
        }
    };
    Ok(Snapshot {
        cpu_temp: byte(0)?,
        gpu_temp: byte(1)?,
        cpu_set: byte(2)?,
        gpu_set: byte(3)?,
        cpu_duty: byte(4)?,
        gpu_duty: byte(5)?,
        cpu_rpm: word(6)?,
        gpu_rpm: word(7)?,
        mode: u8::from(flag(8)?),
        unify: flag(9)?,
        curve: fields.get(10).copied().unwrap_or("").to_string(),
    })
}

/// Borrow an isolated fixture pipe and run the production handler without connecting.
/// The caller retains ownership and must never send STOP or hardware commands.
#[cfg(test)]
pub(crate) fn serve_test_connection(pipe: HANDLE, shared: &Shared) {
    handle_connection(pipe, shared);
}

fn handle_connection(pipe: HANDLE, shared: &Shared) {
    // A revision is valid only on the connection that obtained it; a restart or
    // reconnect cannot accidentally reuse the same numeric revision.
    let mut observed_revision = None;
    loop {
        let line = match read_line(pipe) {
            Ok(l) => l,
            Err(e) => {
                if e.kind() == io::ErrorKind::InvalidData {
                    reply(pipe, &format!("ERR {e}"));
                }
                break;
            }
        };
        if line.chars().any(char::is_control) {
            reply(pipe, "ERR control characters are not allowed");
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let raw_arg = parts.next().unwrap_or("");
        let arg = raw_arg.trim();
        match cmd {
            "STATUS" => reply(pipe, &snapshot_line(shared)),
            "SETTINGS" if arg.is_empty() => reply(
                pipe,
                &format!("OK {}", shared.runtime_settings().ramp_down_percent_per_second),
            ),
            "SETTINGS_V1" if raw_arg.is_empty() => {
                let (revision, settings) = shared.versioned_settings();
                if !status_curve_is_frame_safe(&settings.curve_cpu)
                    || !status_curve_is_frame_safe(&settings.curve_gpu)
                    || !crate::config::valid_ramp_rate(settings.ramp_down_percent_per_second) {
                    observed_revision = None;
                    reply(pipe, "ERR invalid SETTINGS_V1 settings");
                    continue;
                }
                observed_revision = Some(revision);
                reply(pipe, &format!("OK {} {} {} {} {} {} {}{}", revision,
                    u8::from(settings.mode == Mode::Curve), u8::from(settings.unify),
                    settings.ramp_down_percent_per_second, settings.curve_cpu.len(), settings.curve_gpu.len(),
                    settings.curve_cpu, settings.curve_gpu));
            }
            "SAVE_V1" => {
                let revision = raw_arg.parse::<u64>().ok().filter(|_| !raw_arg.is_empty() && raw_arg.bytes().all(|b| b.is_ascii_digit()));
                match revision {
                    Some(revision) if observed_revision == Some(revision) => match shared.save_settings_if_revision(revision) {
                        Ok(()) => reply(pipe, "OK"),
                        Err(e) => reply(pipe, &format!("ERR {e}")),
                    },
                    _ => reply(pipe, "ERR expected revision from SETTINGS_V1 on this connection"),
                }
            }
            "RAMP_RATE" => {
                match parse_ramp_rate(raw_arg).and_then(|v| shared.set_ramp_down_percent_per_second(v)) {
                    Ok(()) => reply(pipe, "OK"),
                    Err(e) => reply(pipe, &format!("ERR {e}")),
                }
            }
            "SAVE" if raw_arg.is_empty() => match shared.save_settings() {
                Ok(()) => reply(pipe, "OK"),
                Err(e) => reply(pipe, &format!("ERR {e}")),
            },
            "MODE" => match raw_arg {
                "curve" => {
                    shared.set_mode(Mode::Curve);
                    reply(pipe, "OK");
                }
                "auto" => {
                    shared.set_mode(Mode::Auto);
                    reply(pipe, "OK");
                }
                _ => reply(pipe, "ERR expected MODE curve|auto"),
            },
            "CURVE" => match crate::config::validate_expression(raw_arg) {
                Ok(()) => {
                    shared.set_curves(raw_arg.to_string(), raw_arg.to_string());
                    reply(pipe, "OK");
                }
                Err(e) => reply(pipe, &format!("ERR {e}")),
            },
            "UNIFY" => match raw_arg {
                "on" => {
                    shared.set_unify(true);
                    reply(pipe, "OK");
                }
                "off" => {
                    shared.set_unify(false);
                    reply(pipe, "OK");
                }
                _ => reply(pipe, "ERR expected UNIFY on|off"),
            },
            "STOP" => {
                // Stop through SCM, preserving the configured cooling exit policy.
                reply(pipe, "OK");
                // Keep the configured exit policy (MaxFans by default).
                crate::service::request_self_stop();
            }
            "REG" => {
                // Register addresses are hex, e.g. "r 0x5A".
                let mut rp = arg.split_whitespace();
                match (rp.next(), rp.next(), rp.next()) {
                    (Some("r"), Some(reg), None) => {
                        if let Ok(reg) = u8::from_str_radix(reg.trim_start_matches("0x"), 16) {
                            shared.post_reg_request(crate::state::RegRequest { reg, write: None });
                            if let Some(rb) = wait_reg(shared, reg) {
                                reply(pipe, &format!("OK {rb}"));
                                continue;
                            }
                        }
                        reply(pipe, "ERR");
                    }
                    (Some("w"), _, _) => reply(pipe, "ERR register writes disabled"),
                    _ => reply(pipe, "ERR"),
                }
            }
            "BYE" => break,
            _ => reply(pipe, "ERR unknown command"),
        }
    }
}

/// Wait for the control loop to answer a register request for `reg`; give up after ~2 s.
fn wait_reg(shared: &Shared, reg: u8) -> Option<u8> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if let Some((r, _w, rb)) = shared.reg_response() {
            if r == reg {
                return rb;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Named-pipe server. Runs until `stop` is set, serving one connection at a time.
pub fn run_server(shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    let name = wide(PIPE_NAME);
    // Existing permissive local interface: unprivileged clients can change fan settings
    // and stop the service. SAVE is restricted to the server's startup-bound config,
    // never a client-selected path. Arbitrary register writes are disabled, not made
    // safe by this DACL. Restricting the remaining interface is separate work.
    let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    unsafe {
        let p = &mut sd as *mut SECURITY_DESCRIPTOR as *mut core::ffi::c_void;
        InitializeSecurityDescriptor(p, 1); // SECURITY_DESCRIPTOR_REVISION
        SetSecurityDescriptorDacl(p, 1, std::ptr::null(), 0);
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: &mut sd as *mut SECURITY_DESCRIPTOR as *mut core::ffi::c_void,
        bInheritHandle: 0,
    };
    while !stop.load(Ordering::SeqCst) {
        let pipe = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                2000,
                &sa,
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) != 0 }
            || unsafe { GetLastError() == 0x217 }; // ERROR_PIPE_CONNECTED
        if !connected {
            unsafe { CloseHandle(pipe) };
            continue;
        }
        // Serve each client on its own thread, so the tray holding a connection does not
        // lock out the CLI (`paveconel status`); PIPE_UNLIMITED_INSTANCES lifts the cap.
        let conn_shared = shared.clone();
        let conn_pipe = SafeHandle(pipe);
        std::thread::spawn(move || {
            let pipe = conn_pipe.get();
            handle_connection(pipe, &conn_shared);
            unsafe {
                DisconnectNamedPipe(pipe);
                CloseHandle(pipe);
            }
        });
    }
}

/// A `HANDLE` is a raw pointer, so it is `!Send`/`!Sync` by default. A process handle from
/// `CreateFileW` is process-scoped and safe to use from any thread, so this wrapper
/// restores the auto traits for `IpcClient`.
struct SafeHandle(HANDLE);
unsafe impl Send for SafeHandle {}
unsafe impl Sync for SafeHandle {}

impl SafeHandle {
    /// Access via a method, not `.0`: an edition-2021 closure would otherwise capture the
    /// raw `*mut c_void` field directly and skip the `Send` impl above.
    fn get(&self) -> HANDLE {
        self.0
    }
}

/// Client side of the pipe.
pub struct IpcClient {
    handle: SafeHandle,
    connection_id: u64,
    // Serializes complete exchanges and records ownership after a failed exchange.
    // When true the handle has already been closed and must never be used again.
    closed: Mutex<bool>,
}

fn next_connection_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("client connection identity exhausted")
}

impl IpcClient {
    /// Take ownership of an already-connected isolated fixture handle.
    ///
    /// # Safety
    /// The handle must be valid, overlapped, uniquely owned, and never target the
    /// production pipe. Drop closes it. This constructor performs no connection.
    #[cfg(test)]
    pub(crate) unsafe fn from_test_handle(handle: HANDLE) -> Self {
        Self {
            handle: SafeHandle(handle),
            connection_id: next_connection_id(),
            closed: Mutex::new(false),
        }
    }

    pub fn connect() -> io::Result<Self> {
        let name = wide(PIPE_NAME);
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ_WRITE,
                0,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(IpcClient {
            handle: SafeHandle(handle),
            connection_id: next_connection_id(),
            closed: Mutex::new(false),
        })
    }

    pub fn connection_id(&self) -> u64 { self.connection_id }

    fn request(&self, cmd: &str) -> io::Result<String> {
        if cmd.contains(['\r', '\n']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pipe commands must not contain CR or LF",
            ));
        }
        let mut closed = self.closed.try_lock().map_err(|_| {
            io::Error::new(io::ErrorKind::WouldBlock, "IPC connection busy or lock poisoned")
        })?;
        if *closed {
            return Err(io::Error::new(io::ErrorKind::NotConnected,
                format!("IPC connection {} closed after an error", self.connection_id())));
        }
        let mut b = cmd.as_bytes().to_vec();
        b.push(b'\n');
        let deadline = Instant::now() + CLIENT_REQUEST_TIMEOUT;
        let result = client_exchange(self.handle.get(), &mut b, deadline);
        if result.is_err() {
            // A request may already have taken effect. Never replay it or reuse a
            // connection whose next reply could belong to the failed exchange.
            *closed = true;
            unsafe { CloseHandle(self.handle.get()) };
        }
        result
    }

    pub fn status(&self) -> io::Result<Snapshot> {
        parse_snapshot(&self.request("STATUS")?)
    }

    pub fn settings(&self) -> io::Result<ControlSettings> {
        let response = self.request("SETTINGS")?;
        let value = response
            .strip_prefix("OK ")
            .ok_or_else(|| io::Error::other(format!("bad SETTINGS reply: {response}")))?;
        let ramp_down_percent_per_second = parse_ramp_rate(value)
            .map_err(|_| io::Error::other(format!("bad SETTINGS reply: {response}")))?;
        Ok(ControlSettings { ramp_down_percent_per_second })
    }

    /// Fetch a coherent complete snapshot for explicit review on this connection.
    pub fn settings_v1(&self) -> io::Result<VersionedControlSettings> {
        parse_versioned_settings(&self.request("SETTINGS_V1")?)
    }

    pub fn settings_save_review(&self) -> io::Result<(u64, String)> {
        let snapshot = self.settings_v1().map_err(|error| io::Error::new(error.kind(),
            format!("complete settings review unavailable; service must support SETTINGS_V1: {error}")))?;
        let s = snapshot.settings;
        let mode = if s.mode == Mode::Curve { "Curve requested" } else { "EC automatic requested" };
        let link = if s.unify { "Linked" } else { "Separate" };
        let rate = if s.ramp_down_percent_per_second == 0.0 { "Unlim".to_string() }
            else { format!("{} percentage points per second", s.ramp_down_percent_per_second) };
        Ok((snapshot.revision, format!(
            "Save these startup defaults?\r\n\r\nRevision: {}\r\nMode: {mode}\r\nFan link: {link}\r\nRamp-down: {rate}\r\n\r\nCPU curve:\r\n{:?}\r\n\r\nGPU curve:\r\n{:?}\r\n\r\nRuntime changes are already active. Saving does not change runtime settings.\r\nIf settings change before the write, Save is refused.\r\nA change during the write may leave this reviewed snapshot on disk and will be reported.",
            snapshot.revision, s.curve_cpu, s.curve_gpu)))
    }

    pub fn save_settings_v1(&self, revision: u64) -> io::Result<()> {
        self.request_ok(&format!("SAVE_V1 {revision}"))
    }

    pub fn set_ramp_rate(&self, rate: f64) -> io::Result<()> {
        parse_ramp_rate(&rate.to_string())?;
        self.request_ok(&format!("RAMP_RATE {rate}"))
    }

    #[cfg(test)]
    pub fn save_settings(&self) -> io::Result<()> {
        self.request_ok("SAVE")
    }

    fn request_ok(&self, cmd: &str) -> io::Result<()> {
        let response = self.request(cmd)?;
        if response == "OK" {
            Ok(())
        } else {
            Err(io::Error::other(format!("bad command reply: {response}")))
        }
    }

    pub fn set_mode(&self, curve: bool) -> io::Result<()> {
        self.request_ok(if curve { "MODE curve" } else { "MODE auto" })
    }

    pub fn set_curve(&self, expr: &str) -> io::Result<()> {
        self.request_ok(&format!("CURVE {expr}"))
    }

    pub fn set_unify(&self, on: bool) -> io::Result<()> {
        self.request_ok(if on { "UNIFY on" } else { "UNIFY off" })
    }

    /// Ask the service to stop itself, without needing elevation on the client side.
    pub fn stop_service(&self) -> io::Result<()> {
        self.request_ok("STOP")
    }

    pub fn reg_read(&self, reg: u8) -> io::Result<Option<u8>> {
        let r = self.request(&format!("REG r 0x{reg:02X}"))?;
        Ok(r.strip_prefix("OK ").and_then(|v| v.parse::<u8>().ok()))
    }

    pub fn reg_write(&self, reg: u8, val: u8) -> io::Result<Option<u8>> {
        let _ = (reg, val);
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "EC register writes disabled; use fan controls",
        ))
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        // EOF already closes a server connection. BYE has no reply, and even writing it
        // can block on a full pipe; destructors must not perform protocol exchanges.
        if !*self.closed.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner()) {
            unsafe { CloseHandle(self.handle.get()) };
        }
    }
}

fn client_exchange(handle: HANDLE, request: &mut [u8], deadline: Instant) -> io::Result<String> {
    let mut sent = 0;
    while sent < request.len() {
        let n = client_transfer(handle, &mut request[sent..], true, deadline)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "pipe write made no progress"));
        }
        sent += n;
    }
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8];
        if client_transfer(handle, &mut byte, false, deadline)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF in pipe reply"));
        }
        if byte[0] == b'\n' { break; }
        if line.len() == 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "pipe line exceeds 4096 bytes"));
        }
        line.push(byte[0]);
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 pipe data"))
}

fn client_transfer(handle: HANDLE, buffer: &mut [u8], writing: bool, deadline: Instant) -> io::Result<usize> {
    if Instant::now() >= deadline { return Err(client_timed_out()); }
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
            let error = if wait == WAIT_TIMEOUT { client_timed_out() } else { io::Error::last_os_error() };
            // Cancellation is asynchronous: retire kernel access to OVERLAPPED and
            // buffer before either leaves scope. A local pipe peer need not respond.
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
    if n as usize > buffer.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid pipe transfer size"));
    }
    Ok(n as usize)
}

fn client_timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "IPC exchange timed out; outcome may be unknown")
}
