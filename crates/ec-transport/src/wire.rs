//! Portable candidate wire boundary, not a kernel driver or authorization layer.
use crate::{Cause, Clock, Engine, Operation, Phase, PortIo, Progress, TraceEvent};
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};

pub const VERSION: u16 = 1;
pub const REQUEST_SIZE: usize = 24;
pub const RESPONSE_SIZE: usize = 64;
pub const OP_READ: u8 = 1;
pub const OP_WRITE: u8 = 2;
pub const RESULT_OK: u8 = 0;
pub const RESULT_BACKEND: u8 = 1;
pub const RESULT_DEADLINE: u8 = 2;
pub const RESULT_CLOCK_REGRESSION: u8 = 3;
pub const RESULT_LATCHED: u8 = 4;
pub const RESULT_COUNTER_EXHAUSTED: u8 = 5;
pub const RESULT_UNEXPECTED_OUTPUT: u8 = 6;
pub const FLAG_STATUS: u8 = 1;
pub const FLAG_VALUE: u8 = 2;
pub const FLAG_FAULTED: u8 = 4;
pub const IOCTL_TRANSACTION: u32 = (0x8000 << 16) | (3 << 14) | (0x800 << 2);

#[derive(Debug, PartialEq, Eq)]
pub enum Rejection { InvalidRequest, InvalidOutput, UnknownControl, Cancelled, Poisoned }
pub struct Device<B, C> { engine: Mutex<Engine<B, C>> }
pub struct Handle<'a, B, C> { device: &'a Device<B, C> }
impl<B: PortIo<Error = u32>, C: Clock> Device<B, C> {
    pub fn new(io: B, clock: C) -> Self {
        Self { engine: Mutex::new(Engine::new(io, clock, 250_000)) }
    }
    pub fn open(&self) -> Handle<'_, B, C> { Handle { device: self } }
}
impl<B: PortIo<Error = u32>, C: Clock> Handle<'_, B, C> {
    pub fn diagnostics(&self) -> Result<Vec<TraceEvent>, Rejection> {
        let engine = self.device.engine.lock().map_err(|_| Rejection::Poisoned)?;
        Ok(engine.trace().to_vec())
    }
    pub fn dispatch(&self, control: u32, input: &[u8], output_size: usize, cancelled: &AtomicBool)
        -> Result<[u8; RESPONSE_SIZE], Rejection> {
        if control != IOCTL_TRANSACTION { return Err(Rejection::UnknownControl); }
        if output_size != RESPONSE_SIZE { return Err(Rejection::InvalidOutput); }
        if input.len() != REQUEST_SIZE { return Err(Rejection::InvalidRequest); }
        if u32::from_le_bytes(input[0..4].try_into().unwrap()) != REQUEST_SIZE as u32
            || u16::from_le_bytes(input[4..6].try_into().unwrap()) != VERSION
            || input[9..16].iter().any(|&byte| byte != 0) {
            return Err(Rejection::InvalidRequest);
        }
        let operation = match input[6] {
            OP_READ if input[8] == 0 => Operation::read(input[7]),
            OP_WRITE => Operation::write(input[7], input[8]),
            _ => return Err(Rejection::InvalidRequest),
        }.map_err(|_| Rejection::InvalidRequest)?;
        let mut engine = self.device.engine.lock().map_err(|_| Rejection::Poisoned)?;
        if cancelled.load(Ordering::Acquire) { return Err(Rejection::Cancelled); }
        // The execution boundary is here. Later cancellation cannot erase progress.
        let result = engine.execute(operation);
        let mut output = [0; RESPONSE_SIZE];
        output[0..4].copy_from_slice(&(RESPONSE_SIZE as u32).to_le_bytes());
        output[4..6].copy_from_slice(&VERSION.to_le_bytes());
        output[16..24].copy_from_slice(&input[16..24]);
        // No attempt started for these causes. Prior trace state is not this reply.
        if let Err(error) = &result {
            let not_started = match error.cause {
                Cause::Latched => Some(RESULT_LATCHED),
                Cause::CounterExhausted => Some(RESULT_COUNTER_EXHAUSTED),
                _ => None,
            };
            if let Some(code) = not_started {
                output[6] = code;
                output[9] = FLAG_FAULTED;
                return Ok(output);
            }
        }
        let event = engine.trace().last().copied();
        if let Some(event) = event {
            output[24..32].copy_from_slice(&event.transaction_id.to_le_bytes());
            output[32..40].copy_from_slice(&event.monotonic_us.to_le_bytes());
        }
        let (phase, progress, status, polls) = match result {
            Ok(value) => {
                output[6] = RESULT_OK;
                if let Some(value) = value { output[9] |= FLAG_VALUE; output[11] = value; }
                let event = event.expect("successful transaction records its final event");
                (event.phase, event.progress, event.last_status, event.polls)
            }
            Err(error) => {
                output[9] |= FLAG_FAULTED;
                output[6] = match error.cause {
                    Cause::Backend(code) => { output[12..16].copy_from_slice(&code.to_le_bytes()); RESULT_BACKEND }
                    Cause::Deadline => RESULT_DEADLINE,
                    Cause::ClockRegression => RESULT_CLOCK_REGRESSION,
                    Cause::Latched => RESULT_LATCHED,
                    Cause::CounterExhausted => RESULT_COUNTER_EXHAUSTED,
                    Cause::UnexpectedOutput => RESULT_UNEXPECTED_OUTPUT,
                };
                (error.phase, error.progress, error.last_status, error.polls)
            }
        };
        output[7] = phase_code(phase);
        output[8] = progress_code(progress);
        if let Some(status) = status { output[9] |= FLAG_STATUS; output[10] = status; }
        output[40..48].copy_from_slice(&polls.to_le_bytes());
        Ok(output)
    }
}
fn phase_code(phase: Phase) -> u8 {
    match phase {
        Phase::BeforeCommand => 1, Phase::Command => 2, Phase::BeforeAddress => 3,
        Phase::Address => 4, Phase::AddressAck => 5, Phase::AwaitData => 6,
        Phase::Data => 7, Phase::Value => 8, Phase::Completion => 9,
    }
}
fn progress_code(progress: Progress) -> u8 {
    match progress {
        Progress::NotStarted => 0, Progress::CommandSent => 1, Progress::AddressSent => 2,
        Progress::AddressAcknowledged => 3, Progress::ValueSent => 4, Progress::Complete => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct UnusedIo;
    impl PortIo for UnusedIo {
        type Error = u32;
        fn read(&mut self, _: u16) -> Result<u8, u32> { panic!("counter exhaustion must not access ports") }
        fn write(&mut self, _: u16, _: u8) -> Result<(), u32> { panic!("counter exhaustion must not access ports") }
    }
    struct UnusedClock;
    impl Clock for UnusedClock {
        fn now_us(&mut self) -> u64 { panic!("counter exhaustion must not sample time") }
    }
    #[test]
    fn counter_exhaustion_has_no_attempt_or_fabricated_completion_metadata() {
        let device = Device::new(UnusedIo, UnusedClock);
        device.engine.lock().unwrap().transaction_id = u64::MAX;
        let mut input = [0; REQUEST_SIZE];
        input[0..4].copy_from_slice(&(REQUEST_SIZE as u32).to_le_bytes());
        input[4..6].copy_from_slice(&VERSION.to_le_bytes());
        input[6] = OP_READ; input[7] = 0x5A; input[16] = 33;
        let output = device.open().dispatch(IOCTL_TRANSACTION, &input, RESPONSE_SIZE, &AtomicBool::new(false)).unwrap();
        assert_eq!(output[6], RESULT_COUNTER_EXHAUSTED);
        assert_eq!(&output[7..16], &[0, 0, FLAG_FAULTED, 0, 0, 0, 0, 0, 0]);
        assert_eq!(output[16], 33);
        assert_eq!(&output[24..64], &[0; 40]);
        assert!(device.open().diagnostics().unwrap().is_empty());
    }
}
