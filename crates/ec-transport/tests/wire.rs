//! Hardware-free wire contract tests. No Windows device is opened.
use paveconel_ec_transport::{wire::*, Clock, PortIo};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};

#[derive(Clone)]
struct FakeIo { calls: Arc<AtomicUsize>, fail: bool }
impl PortIo for FakeIo {
    type Error = u32;
    fn read(&mut self, port: u16) -> Result<u8, u32> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail { return Err(1460); }
        Ok(if port == 0x62 { 67 } else if index % 7 == 5 { 1 } else { 0 })
    }
    fn write(&mut self, _: u16, _: u8) -> Result<(), u32> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
struct Ticks(u64);
impl Clock for Ticks {
    fn now_us(&mut self) -> u64 { self.0 += 1; self.0 }
}
fn fixture(fail: bool) -> (Device<FakeIo, Ticks>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (Device::new(FakeIo { calls: calls.clone(), fail }, Ticks(0)), calls)
}
fn read_request(cookie: u64) -> [u8; REQUEST_SIZE] {
    let mut bytes = [0; REQUEST_SIZE];
    bytes[0..4].copy_from_slice(&(REQUEST_SIZE as u32).to_le_bytes());
    bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
    bytes[6] = OP_READ;
    bytes[7] = 0x5A;
    bytes[16..24].copy_from_slice(&cookie.to_le_bytes());
    bytes
}

#[test]
fn invalid_frames_controls_and_allowlists_are_rejected_before_any_adapter_call() {
    let (device, calls) = fixture(false);
    let handle = device.open();
    let cancel = AtomicBool::new(false);
    let valid = read_request(1);
    for length in 0..=REQUEST_SIZE + 1 {
        if length == REQUEST_SIZE { continue; }
        let mut malformed = valid.to_vec(); malformed.resize(length, 0);
        assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &malformed, RESPONSE_SIZE, &cancel), Err(Rejection::InvalidRequest));
    }
    for offset in [0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14, 15] {
        let mut malformed = valid; malformed[offset] ^= 0x80;
        assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &malformed, RESPONSE_SIZE, &cancel), Err(Rejection::InvalidRequest));
    }
    for length in [0, 63, 65, usize::MAX] {
        assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &valid, length, &cancel), Err(Rejection::InvalidOutput));
    }
    for control in [0, IOCTL_TRANSACTION ^ 1, IOCTL_TRANSACTION ^ (1 << 14)] {
        assert_eq!(handle.dispatch(control, &valid, RESPONSE_SIZE, &cancel), Err(Rejection::UnknownControl));
    }
    for register in 0..=255u8 {
        let mut request = valid; request[7] = register;
        if !matches!(register, 0x5A | 0xB7 | 0x2E | 0x2F | 0xB0..=0xB3 | 0x62) {
            assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &request, RESPONSE_SIZE, &cancel), Err(Rejection::InvalidRequest));
        }
        for value in 0..=255u8 {
            request[6] = OP_WRITE; request[8] = value;
            if !((matches!(register, 0x2C | 0x2D) && (value <= 100 || value == 255)) || (register == 0x62 && matches!(value, 0 | 6))) {
                assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &request, RESPONSE_SIZE, &cancel), Err(Rejection::InvalidRequest));
            }
        }
    }
    let mut malformed = valid; malformed[8] = 1;
    assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &malformed, RESPONSE_SIZE, &cancel), Err(Rejection::InvalidRequest));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn backend_fault_is_shared_across_reopened_handles_and_has_no_read_value() {
    let (device, calls) = fixture(true);
    let cancel = AtomicBool::new(false);
    let first = device.open().dispatch(IOCTL_TRANSACTION, &read_request(22), RESPONSE_SIZE, &cancel).unwrap();
    assert_eq!((first[6], first[7], first[8], first[9], first[11]), (1, 1, 0, FLAG_FAULTED, 0));
    assert_eq!(&first[12..16], &1460u32.to_le_bytes());
    assert_eq!(&first[24..32], &1u64.to_le_bytes());
    let mut write = read_request(23); write[6] = OP_WRITE; write[7] = 0x2C; write[8] = 100;
    let next = device.open().dispatch(IOCTL_TRANSACTION, &write, RESPONSE_SIZE, &cancel).unwrap();
    assert_eq!((next[6], next[9], next[11]), (4, FLAG_FAULTED, 0));
    assert_eq!(&next[16..24], &23u64.to_le_bytes());
    assert_eq!(&next[24..48], &[0; 24], "latched rejection has no new transaction, timestamp or polls");
    assert_eq!((next[7], next[8], next[10]), (0, 0, 0));
    assert_eq!(&next[12..16], &[0; 4]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn diagnostics_snapshot_is_bounded_and_performs_no_adapter_calls() {
    let (device, calls) = fixture(false);
    let handle = device.open();
    for cookie in 1..=100 {
        handle.dispatch(IOCTL_TRANSACTION, &read_request(cookie), RESPONSE_SIZE, &AtomicBool::new(false)).unwrap();
    }
    let before = calls.load(Ordering::SeqCst);
    let events = handle.diagnostics().unwrap();
    assert_eq!(events.len(), paveconel_ec_transport::TRACE_CAPACITY);
    assert_eq!(events.last().unwrap().transaction_id, 100);
    assert_eq!(handle.diagnostics().unwrap(), events);
    assert_eq!(calls.load(Ordering::SeqCst), before);
}

#[test]
fn cancelled_before_execution_does_not_touch_backend_or_consume_transaction_id() {
    let (device, calls) = fixture(false);
    let handle = device.open();
    let cancelled = AtomicBool::new(true);
    assert_eq!(handle.dispatch(IOCTL_TRANSACTION, &read_request(1), RESPONSE_SIZE, &cancelled), Err(Rejection::Cancelled));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    cancelled.store(false, Ordering::Release);
    let output = handle.dispatch(IOCTL_TRANSACTION, &read_request(2), RESPONSE_SIZE, &cancelled).unwrap();
    assert_eq!(&output[24..32], &1u64.to_le_bytes());
}

#[test]
fn independent_handles_serialize_complete_transactions_on_one_device() {
    let (device, calls) = fixture(false);
    std::thread::scope(|scope| {
        let left = scope.spawn(|| device.open().dispatch(IOCTL_TRANSACTION, &read_request(1), RESPONSE_SIZE, &AtomicBool::new(false)).unwrap());
        let right = scope.spawn(|| device.open().dispatch(IOCTL_TRANSACTION, &read_request(2), RESPONSE_SIZE, &AtomicBool::new(false)).unwrap());
        let mut ids = [u64::from_le_bytes(left.join().unwrap()[24..32].try_into().unwrap()),
            u64::from_le_bytes(right.join().unwrap()[24..32].try_into().unwrap())];
        ids.sort(); assert_eq!(ids, [1, 2]);
    });
    assert_eq!(calls.load(Ordering::SeqCst), 14);
}

struct PanicIo;
impl PortIo for PanicIo {
    type Error = u32;
    fn read(&mut self, _: u16) -> Result<u8, u32> { panic!("synthetic adapter panic") }
    fn write(&mut self, _: u16, _: u8) -> Result<(), u32> { panic!("unexpected post-panic write") }
}
#[test]
fn caught_adapter_panic_does_not_release_shared_device_for_new_handles() {
    let device = Device::new(PanicIo, Ticks(0));
    let cancel = AtomicBool::new(false);
    let result = std::panic::catch_unwind(|| device.open().dispatch(IOCTL_TRANSACTION, &read_request(1), RESPONSE_SIZE, &cancel));
    assert!(result.is_err());
    assert_eq!(device.open().dispatch(IOCTL_TRANSACTION, &read_request(2), RESPONSE_SIZE, &cancel), Err(Rejection::Poisoned));
    assert_eq!(device.open().diagnostics(), Err(Rejection::Poisoned));
}

struct CancelOnWrite { inner: FakeIo, cancel: Arc<AtomicBool> }
impl PortIo for CancelOnWrite {
    type Error = u32;
    fn read(&mut self, port: u16) -> Result<u8, u32> { self.inner.read(port) }
    fn write(&mut self, port: u16, value: u8) -> Result<(), u32> {
        self.cancel.store(true, Ordering::Release);
        self.inner.write(port, value)
    }
}
#[test]
fn cancellation_after_command_does_not_truncate_or_misreport_transaction() {
    let calls = Arc::new(AtomicUsize::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let io = CancelOnWrite { inner: FakeIo { calls: calls.clone(), fail: false }, cancel: cancel.clone() };
    let device = Device::new(io, Ticks(0));
    let output = device.open().dispatch(IOCTL_TRANSACTION, &read_request(1), RESPONSE_SIZE, &cancel).unwrap();
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!((output[6], output[8], output[11]), (RESULT_OK, 5, 67));
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}

#[test]
fn successful_write_has_no_read_value_and_finishes_completion_wait() {
    let (device, calls) = fixture(false);
    let mut input = read_request(3); input[6] = OP_WRITE; input[7] = 0x2D; input[8] = 100;
    let output = device.open().dispatch(IOCTL_TRANSACTION, &input, RESPONSE_SIZE, &AtomicBool::new(false)).unwrap();
    assert_eq!((output[6], output[7], output[8]), (RESULT_OK, 9, 5));
    assert_eq!((output[9], output[10], output[11]), (FLAG_STATUS, 0, 0));
    assert_eq!(&output[40..48], &1u64.to_le_bytes());
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}

struct StatusIo(u8);
impl PortIo for StatusIo {
    type Error = u32;
    fn read(&mut self, port: u16) -> Result<u8, u32> { assert_eq!(port, 0x66); Ok(self.0) }
    fn write(&mut self, _: u16, _: u8) -> Result<(), u32> { panic!("must fail before command") }
}
struct Times { values: std::collections::VecDeque<u64>, last: u64 }
impl Clock for Times {
    fn now_us(&mut self) -> u64 {
        self.last = self.values.pop_front().unwrap_or(self.last + 1);
        self.last
    }
}
#[test]
fn protocol_fault_codes_preserve_phase_progress_and_zero_invalid_values() {
    let cancelled = AtomicBool::new(false);
    for (status, times, expected, expected_status, expected_polls) in [
        (2, vec![0, 250_000], RESULT_DEADLINE, Some(2), 1u64),
        (0, vec![10, 9], RESULT_CLOCK_REGRESSION, Some(0), 1),
        (1, vec![0, 1], RESULT_UNEXPECTED_OUTPUT, Some(1), 1),
    ] {
        let device = Device::new(StatusIo(status), Times { values: times.into(), last: 0 });
        let output = device.open().dispatch(IOCTL_TRANSACTION, &read_request(1), RESPONSE_SIZE, &cancelled).unwrap();
        assert_eq!((output[6], output[7], output[8]), (expected, 1, 0));
        assert_eq!(output[9], FLAG_FAULTED | if expected_status.is_some() { FLAG_STATUS } else { 0 });
        assert_eq!(output[10], expected_status.unwrap_or(0));
        assert_eq!(output[11], 0);
        assert_eq!(&output[12..16], &[0; 4]);
        assert_eq!(&output[24..32], &1u64.to_le_bytes());
        assert_eq!(&output[40..48], &expected_polls.to_le_bytes());
        assert_eq!(&output[48..64], &[0; 16]);
        let latched = device.open().dispatch(IOCTL_TRANSACTION, &read_request(2), RESPONSE_SIZE, &cancelled).unwrap();
        assert_eq!((latched[6], latched[7], latched[8], latched[9]), (RESULT_LATCHED, 0, 0, FLAG_FAULTED));
        assert_eq!(&latched[10..16], &[0; 6]);
        assert_eq!(&latched[24..64], &[0; 40]);
        assert_eq!(device.open().diagnostics().unwrap().last().unwrap().transaction_id, 1);
    }
}

#[test]
fn read_wire_request_runs_one_complete_transaction_and_encodes_truthful_result() {
    let (device, calls) = fixture(false);
    let handle = device.open();
    let output = handle.dispatch(IOCTL_TRANSACTION, &read_request(0x1020_3040_5060_7080), RESPONSE_SIZE,
        &AtomicBool::new(false)).unwrap();
    assert_eq!(output.len(), 64);
    assert_eq!(&output[0..4], &64u32.to_le_bytes());
    assert_eq!(&output[4..6], &VERSION.to_le_bytes());
    assert_eq!((output[6], output[7], output[8]), (RESULT_OK, 7, 5));
    assert_eq!((output[9], output[10], output[11]), (FLAG_STATUS | FLAG_VALUE, 1, 67));
    assert_eq!(&output[12..16], &[0; 4]);
    assert_eq!(&output[16..24], &0x1020_3040_5060_7080u64.to_le_bytes());
    assert_eq!(&output[24..32], &1u64.to_le_bytes());
    assert!(u64::from_le_bytes(output[32..40].try_into().unwrap()) > 0);
    assert_eq!(&output[40..48], &0u64.to_le_bytes());
    assert_eq!(&output[48..64], &[0; 16]);
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}
