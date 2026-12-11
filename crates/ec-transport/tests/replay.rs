//! Synthetic port/clock fixtures, not firmware observations.
use paveconel_ec_transport::{Cause, Clock, Engine, FaultKind, Operation, Outcome, Phase, PortIo, Progress, DATA_PORT, STATUS_PORT, TRACE_CAPACITY};
use std::collections::VecDeque;
use std::cell::Cell;
use std::rc::Rc;
use std::panic::{catch_unwind, AssertUnwindSafe};

struct Gate { calls: Rc<Cell<usize>>, panic_at: Option<usize> }
impl Gate {
    fn tick(&self) {
        let index = self.calls.get();
        self.calls.set(index + 1);
        assert_ne!(Some(index), self.panic_at, "synthetic adapter panic");
    }
}
struct GatedIo { inner: Script, gate: Gate }
impl PortIo for GatedIo {
    type Error = i32;
    fn read(&mut self, port: u16) -> Result<u8, i32> {
        self.gate.tick(); self.inner.read(port)
    }
    fn write(&mut self, port: u16, value: u8) -> Result<(), i32> {
        self.gate.tick(); self.inner.write(port, value)
    }
}
struct GatedClock { inner: Ticks, gate: Gate }
impl Clock for GatedClock {
    fn now_us(&mut self) -> u64 { self.gate.tick(); self.inner.now_us() }
}

#[test]
fn adapter_panics_latch_before_unwind_without_later_backend_or_clock_calls() {
    for clock_panics in [false, true] {
        let count = if clock_panics { 11 } else { 7 };
        for index in 0..count {
            let io_calls = Rc::new(Cell::new(0));
            let clock_calls = Rc::new(Cell::new(0));
            let io = GatedIo { inner: Script(read_script(0x5A, 67).into()),
                gate: Gate { calls: io_calls.clone(), panic_at: if clock_panics { None } else { Some(index) } } };
            let clock = GatedClock { inner: Ticks::default(),
                gate: Gate { calls: clock_calls.clone(), panic_at: if clock_panics { Some(index) } else { None } } };
            let mut engine = Engine::new(io, clock, 250_000);
            assert!(catch_unwind(AssertUnwindSafe(|| engine.execute(Operation::read(0x5A).unwrap()))).is_err());
            let before = (io_calls.get(), clock_calls.get());
            assert!(engine.trace().iter().all(|event| event.outcome != Outcome::Failed), "panic unwinds without fabricating a failure event");
            assert_eq!(engine.execute(Operation::write(0x2C, 100).unwrap()).unwrap_err().cause, Cause::Latched);
            assert_eq!((io_calls.get(), clock_calls.get()), before);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step { Read(u16, Result<u8, i32>), Write(u16, u8, Result<(), i32>) }
struct Script(VecDeque<Step>);
impl PortIo for Script {
    type Error = i32;
    fn read(&mut self, port: u16) -> Result<u8, i32> {
        match self.0.pop_front().expect("unexpected extra I/O") {
            Step::Read(expected, value) => { assert_eq!(port, expected); value }
            step => panic!("expected {step:?}, got read {port:#x}"),
        }
    }
    fn write(&mut self, port: u16, value: u8) -> Result<(), i32> {
        match self.0.pop_front().expect("unexpected extra I/O") {
            Step::Write(expected_port, expected_value, result) => {
                assert_eq!((port, value), (expected_port, expected_value)); result
            }
            step => panic!("expected {step:?}, got write {port:#x}"),
        }
    }
}
#[derive(Default)]
struct Ticks(u64);
impl Clock for Ticks {
    fn now_us(&mut self) -> u64 { let now = self.0; self.0 += 1; now }
}
fn read_script(register: u8, value: u8) -> Vec<Step> {
    vec![Step::Read(STATUS_PORT, Ok(0)), Step::Write(STATUS_PORT, 0x80, Ok(())),
        Step::Read(STATUS_PORT, Ok(0)), Step::Write(DATA_PORT, register, Ok(())),
        Step::Read(STATUS_PORT, Ok(0)), Step::Read(STATUS_PORT, Ok(1)),
        Step::Read(DATA_PORT, Ok(value))]
}
#[test]
fn complete_read_is_one_typed_transaction_in_exact_port_order() {
    let script = Script(read_script(0x5A, 67).into());
    let mut engine = Engine::new(script, Ticks::default(), 250_000);
    assert_eq!(engine.execute(Operation::read(0x5A).unwrap()), Ok(Some(67)));
    assert!(engine.into_parts().0.0.is_empty());
}

fn write_script(register: u8, value: u8) -> Vec<Step> {
    vec![Step::Read(STATUS_PORT, Ok(0)), Step::Write(STATUS_PORT, 0x81, Ok(())),
        Step::Read(STATUS_PORT, Ok(0)), Step::Write(DATA_PORT, register, Ok(())),
        Step::Read(STATUS_PORT, Ok(0)), Step::Write(DATA_PORT, value, Ok(())),
        Step::Read(STATUS_PORT, Ok(0))]
}
#[test]
fn write_allowlist_and_full_transaction_reject_every_other_register_or_value() {
    for register in 0..=255 {
        for value in 0..=255 {
            let allowed = (matches!(register, 0x2C | 0x2D) && (value <= 100 || value == 255))
                || (register == 0x62 && matches!(value, 0 | 6));
            assert_eq!(Operation::write(register, value).is_ok(), allowed, "{register:#x} {value}");
        }
    }
    let mut engine = Engine::new(Script(write_script(0x2C, 100).into()), Ticks::default(), 250_000);
    assert_eq!(engine.execute(Operation::write(0x2C, 100).unwrap()), Ok(None));
    assert!(engine.into_parts().0.0.is_empty());
}

#[test]
fn delayed_ready_status_polls_until_elapsed_phase_deadline() {
    let mut steps = read_script(0x5A, 67);
    steps.splice(5..5, [Step::Read(STATUS_PORT, Ok(0)), Step::Read(STATUS_PORT, Ok(0))]);
    let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 250_000);
    assert_eq!(engine.execute(Operation::read(0x5A).unwrap()), Ok(Some(67)));
    assert!(engine.into_parts().0.0.is_empty());

    let mut engine = Engine::new(Script(vec![Step::Read(STATUS_PORT, Ok(2)); 3].into()), Ticks::default(), 3);
    assert!(engine.execute(Operation::read(0x5A).unwrap()).is_err());
    assert!(engine.into_parts().0.0.is_empty(), "deadline must not expire at first busy status");
}

#[derive(Default)]
struct Times { values: VecDeque<u64>, last: u64 }
impl Times {
    fn new(values: impl IntoIterator<Item = u64>) -> Self {
        Self { values: values.into_iter().collect(), last: 0 }
    }
}
impl Clock for Times {
    fn now_us(&mut self) -> u64 {
        self.last = self.values.pop_front().unwrap_or(self.last + 1);
        self.last
    }
}
#[test]
fn ready_at_deadline_is_not_accepted_as_an_on_time_phase() {
    for end in [3, 4] {
        let mut engine = Engine::new(Script(read_script(0x5A, 67).into()), Times::new([0, end]), 3);
        let failure = engine.execute(Operation::read(0x5A).unwrap()).unwrap_err();
        assert_eq!(failure.cause, Cause::Deadline);
        assert_eq!((failure.phase, failure.progress, failure.polls), (Phase::BeforeCommand, Progress::NotStarted, 1));
        assert_eq!(engine.into_parts().0.0.len(), 6, "no command after elapsed deadline");
    }
}

#[test]
fn backward_clock_between_phases_preserves_actual_partial_progress_and_latches() {
    let mut engine = Engine::new(Script(read_script(0x5A, 67).into()), Times::new([10, 11, 9]), 250_000);
    let failure = engine.execute(Operation::read(0x5A).unwrap()).unwrap_err();
    assert_eq!(failure.cause, Cause::ClockRegression);
    assert_eq!((failure.phase, failure.progress), (Phase::Command, Progress::CommandSent));
    assert_eq!(engine.execute(Operation::write(0x2C, 100).unwrap()).unwrap_err().cause, Cause::Latched);
    assert_eq!(engine.into_parts().0.0.len(), 5);
}

#[test]
fn unexpected_output_before_command_is_not_drained_or_misassociated() {
    let mut steps = read_script(0xB7, 67);
    steps[0] = Step::Read(STATUS_PORT, Ok(1));
    let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 250_000);
    assert!(engine.execute(Operation::read(0xB7).unwrap()).is_err());
    assert_eq!(engine.execute(Operation::read(0x5A).unwrap()).unwrap_err().cause, Cause::Latched);
    assert_eq!(engine.into_parts().0.0.len(), 6, "must not consume an unowned output byte");
}

#[test]
fn read_allowlist_rejects_every_unlisted_register() {
    for register in 0..=255 {
        assert_eq!(Operation::read(register).is_ok(), matches!(register, 0x5A | 0xB7 | 0x2E | 0x2F | 0xB0..=0xB3 | 0x62));
    }
}

#[test]
fn every_wait_deadline_retains_its_exact_phase_and_partial_progress() {
    for write in [false, true] {
        let operation = if write { Operation::write(0x2C, 100) } else { Operation::read(0x5A) }.unwrap();
        let script = if write { write_script(0x2C, 100) } else { read_script(0x5A, 67) };
        let waits = if write {
            vec![(0, Phase::BeforeCommand, Progress::NotStarted), (2, Phase::BeforeAddress, Progress::CommandSent),
                (4, Phase::AddressAck, Progress::AddressSent), (6, Phase::Completion, Progress::ValueSent)]
        } else {
            vec![(0, Phase::BeforeCommand, Progress::NotStarted), (2, Phase::BeforeAddress, Progress::CommandSent),
                (4, Phase::AddressAck, Progress::AddressSent), (5, Phase::AwaitData, Progress::AddressAcknowledged)]
        };
        for (index, phase, progress) in waits {
            let mut steps = script[..index].to_vec();
            let status = if phase == Phase::AwaitData { 0 } else { 2 };
            steps.extend(vec![Step::Read(STATUS_PORT, Ok(status)); 3]);
            let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 3);
            let failure = engine.execute(operation).unwrap_err();
            assert_eq!(failure.cause, Cause::Deadline);
            assert_eq!((failure.phase, failure.progress, failure.last_status, failure.polls), (phase, progress, Some(status), 3));
            assert_eq!(engine.trace().last().unwrap().fault_kind, Some(FaultKind::Deadline));
            assert_eq!(engine.execute(operation).unwrap_err().cause, Cause::Latched);
            assert!(engine.into_parts().0.0.is_empty());
        }
    }
}

#[test]
fn backend_failure_at_every_write_boundary_never_replays_or_runs_exit_writes() {
    let phases = [Phase::BeforeCommand, Phase::Command, Phase::BeforeAddress, Phase::Address,
        Phase::AddressAck, Phase::Value, Phase::Completion];
    let progress = [Progress::NotStarted, Progress::NotStarted, Progress::CommandSent,
        Progress::CommandSent, Progress::AddressSent, Progress::AddressAcknowledged, Progress::ValueSent];
    for boundary in 0..7 {
        let mut steps = write_script(0x2C, 100);
        steps.truncate(boundary + 1);
        steps[boundary] = match steps[boundary] {
            Step::Read(port, _) => Step::Read(port, Err(1460)),
            Step::Write(port, value, _) => Step::Write(port, value, Err(1460)),
        };
        let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 250_000);
        let failure = engine.execute(Operation::write(0x2C, 100).unwrap()).unwrap_err();
        assert_eq!(failure.cause, Cause::Backend(1460), "OS timeout must not become a protocol deadline");
        assert_eq!((failure.phase, failure.progress), (phases[boundary], progress[boundary]));
        for exit in [Operation::write(0x2C, 100), Operation::write(0x2D, 255), Operation::write(0x62, 0)] {
            assert_eq!(engine.execute(exit.unwrap()).unwrap_err().cause, Cause::Latched);
        }
        assert!(engine.into_parts().0.0.is_empty());
    }
}

#[test]
fn late_output_after_missing_response_is_left_pending_not_drained_or_retried() {
    let mut steps = read_script(0x5A, 67)[..5].to_vec();
    steps.extend(vec![Step::Read(STATUS_PORT, Ok(0)); 3]);
    // A late byte remains pending independently of any later command.
    steps.push(Step::Read(DATA_PORT, Ok(67)));
    let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 3);
    let failure = engine.execute(Operation::read(0x5A).unwrap()).unwrap_err();
    assert_eq!((failure.cause, failure.phase), (Cause::Deadline, Phase::AwaitData));
    assert_eq!(engine.execute(Operation::read(0xB7).unwrap()).unwrap_err().cause, Cause::Latched);
    assert_eq!(engine.into_parts().0.0, VecDeque::from([Step::Read(DATA_PORT, Ok(67))]));
}

#[test]
fn competing_response_consumer_is_a_missing_sample_not_a_zero_temperature() {
    // Synthetic external owner consumes the response before our OBF observation.
    let mut steps = read_script(0x5A, 67)[..5].to_vec();
    steps.extend(vec![Step::Read(STATUS_PORT, Ok(0)); 3]);
    let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 3);
    let failure = engine.execute(Operation::read(0x5A).unwrap()).unwrap_err();
    assert_eq!((failure.cause, failure.phase, failure.progress),
        (Cause::Deadline, Phase::AwaitData, Progress::AddressAcknowledged));
    assert!(engine.into_parts().0.0.is_empty());
}

#[test]
fn untagged_foreign_byte_after_address_is_not_detectable_by_this_transport() {
    // Plausible stale CPU data arrives during a GPU request. Port status cannot identify it.
    let mut engine = Engine::new(Script(read_script(0xB7, 67).into()), Ticks::default(), 250_000);
    assert_eq!(engine.execute(Operation::read(0xB7).unwrap()), Ok(Some(67)));
    assert!(engine.into_parts().0.0.is_empty());
}

#[test]
fn trace_is_bounded_ordered_and_ends_at_confirmed_write_completion() {
    let steps: Vec<_> = (0..100).flat_map(|_| write_script(0x2C, 100)).collect();
    let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 250_000);
    for _ in 0..100 { assert_eq!(engine.execute(Operation::write(0x2C, 100).unwrap()), Ok(None)); }
    assert_eq!(engine.trace().len(), TRACE_CAPACITY);
    let last = engine.trace().last().unwrap();
    assert_eq!((last.transaction_id, last.phase, last.progress), (100, Phase::Completion, Progress::Complete));
    assert_eq!(last.fault_kind, None);
    assert!(engine.trace().windows(2).all(|w| w[0].transaction_id <= w[1].transaction_id && w[0].monotonic_us <= w[1].monotonic_us));
    assert!(engine.into_parts().0.0.is_empty());
}

#[test]
fn backend_failure_at_every_read_boundary_latches_without_more_io() {
    for boundary in 0..7 {
        let mut steps = read_script(0x5A, 67);
        steps.truncate(boundary + 1);
        steps[boundary] = match steps[boundary] {
            Step::Read(port, _) => Step::Read(port, Err(995)),
            Step::Write(port, value, _) => Step::Write(port, value, Err(995)),
        };
        let mut engine = Engine::new(Script(steps.into()), Ticks::default(), 250_000);
        let failure = engine.execute(Operation::read(0x5A).unwrap()).unwrap_err();
        let (phase, progress) = [
            (Phase::BeforeCommand, Progress::NotStarted),
            (Phase::Command, Progress::NotStarted),
            (Phase::BeforeAddress, Progress::CommandSent),
            (Phase::Address, Progress::CommandSent),
            (Phase::AddressAck, Progress::AddressSent),
            (Phase::AwaitData, Progress::AddressAcknowledged),
            (Phase::Data, Progress::AddressAcknowledged),
        ][boundary];
        assert_eq!(failure.cause, Cause::Backend(995));
        assert_eq!((failure.phase, failure.progress), (phase, progress));
        assert_eq!(failure.last_status, if boundary == 0 { None } else if boundary == 6 { Some(1) } else { Some(0) });
        let last = engine.trace().last().expect("failure must have a trace event");
        assert_eq!((last.phase, last.progress), (phase, progress));
        assert!(matches!(last.outcome, Outcome::Failed));
        assert_eq!(last.fault_kind, Some(FaultKind::Backend));
        assert_eq!(last.transaction_id, 1);
        // A regressed gate reaches the exhausted Script and panics.
        assert_eq!(engine.execute(Operation::read(0xB7).unwrap()).unwrap_err().cause, Cause::Latched);
        assert!(engine.into_parts().0.0.is_empty());
    }
}
