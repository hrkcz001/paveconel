//! Hardware-free prototype. No OS device access or production-controller integration.
#![forbid(unsafe_code)]

pub mod wire;

pub const STATUS_PORT: u16 = 0x66;
pub const DATA_PORT: u16 = 0x62;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation { register: u8, value: Option<u8> }
impl Operation {
    pub fn write(register: u8, value: u8) -> Result<Self, &'static str> {
        if (matches!(register, 0x2C | 0x2D) && (value <= 100 || value == 255))
            || (register == 0x62 && matches!(value, 0 | 6)) {
            Ok(Self { register, value: Some(value) })
        } else { Err("register/value is not an allowlisted fan operation") }
    }
    pub fn read(register: u8) -> Result<Self, &'static str> {
        match register {
            0x5A | 0xB7 | 0x2E | 0x2F | 0xB0..=0xB3 | 0x62 => Ok(Self { register, value: None }),
            _ => Err("register is not allowlisted telemetry"),
        }
    }
}

pub trait PortIo {
    type Error;
    fn read(&mut self, port: u16) -> Result<u8, Self::Error>;
    fn write(&mut self, port: u16, value: u8) -> Result<(), Self::Error>;
}
pub trait Clock {
    /// Monotonic microseconds. A backwards clock must fail closed.
    fn now_us(&mut self) -> u64;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase { BeforeCommand, Command, BeforeAddress, Address, AddressAck, AwaitData, Data, Value, Completion }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress { NotStarted, CommandSent, AddressSent, AddressAcknowledged, ValueSent, Complete }
#[derive(Debug, PartialEq, Eq)]
pub enum Cause<E> { Backend(E), Deadline, ClockRegression, Latched, CounterExhausted, UnexpectedOutput }
#[derive(Debug, PartialEq, Eq)]
pub struct Failure<E> {
    pub cause: Cause<E>, pub phase: Phase, pub progress: Progress,
    pub last_status: Option<u8>, pub polls: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome { Ready, Written, Read(u8), Failed }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind { Backend, Deadline, ClockRegression, Latched, CounterExhausted, UnexpectedOutput }
pub const TRACE_CAPACITY: usize = 128;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceEvent {
    pub transaction_id: u64, pub operation: Operation, pub phase: Phase,
    pub monotonic_us: u64, pub last_status: Option<u8>, pub polls: u64,
    pub progress: Progress, pub outcome: Outcome, pub fault_kind: Option<FaultKind>,
}

pub struct Engine<B, C> {
    io: B, clock: C, faulted: bool, timeout_us: u64,
    transaction_id: u64, phase: Phase, progress: Progress,
    last_status: Option<u8>, polls: u64, timestamp: u64, trace: Vec<TraceEvent>,
}
impl<B: PortIo, C: Clock> Engine<B, C> {
    pub fn new(io: B, clock: C, phase_timeout_us: u64) -> Self {
        Self { io, clock, faulted: false, timeout_us: phase_timeout_us,
            transaction_id: 0, phase: Phase::BeforeCommand, progress: Progress::NotStarted,
            last_status: None, polls: 0, timestamp: 0, trace: Vec::with_capacity(TRACE_CAPACITY) }
    }
    pub fn trace(&self) -> &[TraceEvent] { &self.trace }
    pub fn execute(&mut self, operation: Operation) -> Result<Option<u8>, Failure<B::Error>> {
        if self.faulted { return Err(self.failure(Cause::Latched)); }
        // Latch first, including a backend panic. Success alone releases it.
        self.faulted = true;
        self.transaction_id = self.transaction_id.checked_add(1)
            .ok_or_else(|| self.failure(Cause::CounterExhausted))?;
        self.progress = Progress::NotStarted;
        self.last_status = None;
        self.enter(Phase::BeforeCommand);
        let result = self.transaction(operation);
        if result.is_ok() { self.faulted = false; }
        else if let Err(ref error) = result {
            self.record(operation, Outcome::Failed);
            self.trace.last_mut().expect("record was just added").fault_kind = Some(match error.cause {
                Cause::Backend(_) => FaultKind::Backend,
                Cause::Deadline => FaultKind::Deadline,
                Cause::ClockRegression => FaultKind::ClockRegression,
                Cause::Latched => FaultKind::Latched,
                Cause::CounterExhausted => FaultKind::CounterExhausted,
                Cause::UnexpectedOutput => FaultKind::UnexpectedOutput,
            });
        }
        result
    }
    fn failure(&self, cause: Cause<B::Error>) -> Failure<B::Error> {
        Failure { cause, phase: self.phase, progress: self.progress,
            last_status: self.last_status, polls: self.polls }
    }
    fn sample_clock(&mut self) -> Result<u64, Failure<B::Error>> {
        let now = self.clock.now_us();
        if now < self.timestamp { return Err(self.failure(Cause::ClockRegression)); }
        self.timestamp = now;
        Ok(now)
    }
    fn enter(&mut self, phase: Phase) { self.phase = phase; self.polls = 0; }
    fn record(&mut self, operation: Operation, outcome: Outcome) {
        if self.trace.len() == TRACE_CAPACITY { self.trace.remove(0); }
        self.trace.push(TraceEvent { transaction_id: self.transaction_id, operation,
            phase: self.phase, monotonic_us: self.timestamp, last_status: self.last_status,
            polls: self.polls, progress: self.progress, outcome, fault_kind: None });
    }
    fn write(&mut self, operation: Operation, phase: Phase, port: u16, value: u8,
        progress: Progress) -> Result<(), Failure<B::Error>> {
        self.enter(phase);
        self.io.write(port, value).map_err(|e| self.failure(Cause::Backend(e)))?;
        self.progress = progress;
        self.sample_clock()?;
        self.record(operation, Outcome::Written);
        Ok(())
    }
    fn transaction(&mut self, operation: Operation) -> Result<Option<u8>, Failure<B::Error>> {
        self.wait(operation, Phase::BeforeCommand, 2, false)?;
        self.write(operation, Phase::Command, STATUS_PORT,
            if operation.value.is_some() { 0x81 } else { 0x80 }, Progress::CommandSent)?;
        self.wait(operation, Phase::BeforeAddress, 2, false)?;
        self.write(operation, Phase::Address, DATA_PORT, operation.register, Progress::AddressSent)?;
        self.wait(operation, Phase::AddressAck, 2, false)?;
        self.progress = Progress::AddressAcknowledged;
        if let Some(value) = operation.value {
            self.write(operation, Phase::Value, DATA_PORT, value, Progress::ValueSent)?;
            self.wait(operation, Phase::Completion, 2, false)?;
            self.progress = Progress::Complete;
            self.trace.last_mut().expect("completion was just recorded").progress = Progress::Complete;
            Ok(None)
        } else {
            self.wait(operation, Phase::AwaitData, 1, true)?;
            self.enter(Phase::Data);
            let value = self.io.read(DATA_PORT).map_err(|e| self.failure(Cause::Backend(e)))?;
            self.progress = Progress::Complete;
            self.sample_clock()?;
            self.record(operation, Outcome::Read(value));
            Ok(Some(value))
        }
    }
    fn wait(&mut self, operation: Operation, phase: Phase, mask: u8, set: bool)
        -> Result<(), Failure<B::Error>> {
        self.enter(phase);
        let start = self.sample_clock()?;
        loop {
            let status = self.io.read(STATUS_PORT).map_err(|e| self.failure(Cause::Backend(e)))?;
            self.last_status = Some(status);
            self.polls += 1;
            self.sample_clock()?;
            let elapsed = self.timestamp.checked_sub(start)
                .ok_or_else(|| self.failure(Cause::ClockRegression))?;
            if phase == Phase::BeforeCommand && status & 1 != 0 {
                return Err(self.failure(Cause::UnexpectedOutput));
            }
            if elapsed >= self.timeout_us { return Err(self.failure(Cause::Deadline)); }
            if (status & mask != 0) == set {
                self.record(operation, Outcome::Ready);
                return Ok(());
            }
        }
    }
    pub fn into_parts(self) -> (B, C) { (self.io, self.clock) }
}
