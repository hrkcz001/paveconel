use super::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
#[derive(Clone, Copy)]
enum Op { Read(u16,u8), Write(u16,u8), FailRead(u16), TimeoutRead(u16), FailWrite(u16,u8), TimeoutWrite(u16,u8) }
struct Script { ops: RefCell<VecDeque<Op>>, calls: Cell<usize> }
impl Script {
    fn new(ops: Vec<Op>) -> Self { Self { ops: RefCell::new(ops.into()), calls: Cell::new(0) } }
}
impl IoBackend for Script {
    fn read_port(&self,p:u16)->io::Result<u8> {
        self.calls.set(self.calls.get()+1);
        match self.ops.borrow_mut().pop_front().expect("unexpected read") {
            Op::Read(q,v) => { assert_eq!(p,q); Ok(v) }
            Op::FailRead(q) => { assert_eq!(p,q); Err(io::Error::other("injected read failure")) }
            Op::TimeoutRead(q) => { assert_eq!(p,q); Err(io::Error::new(io::ErrorKind::TimedOut, "driver timed out")) }
            _ => panic!("expected write")
        }
    }
    fn write_port(&self,p:u16,v:u8)->io::Result<()> {
        self.calls.set(self.calls.get()+1);
        match self.ops.borrow_mut().pop_front().expect("unexpected write") {
            Op::Write(q,w) => { assert_eq!((p,v),(q,w)); Ok(()) }
            Op::FailWrite(q,w) => { assert_eq!((p,v),(q,w)); Err(io::Error::other("injected write failure")) }
            Op::TimeoutWrite(q,w) => { assert_eq!((p,v),(q,w)); Err(io::Error::new(io::ErrorKind::TimedOut, "driver timed out")) }
            _ => panic!("expected read")
        }
    }
    fn name(&self)->&'static str { "script" }
}
fn read_ops()->Vec<Op> { vec![Op::Read(EC_CMD,0),Op::Write(EC_CMD,EC_READ),Op::Read(EC_CMD,0),Op::Write(EC_DATA,0x5a),Op::Read(EC_CMD,0),Op::Read(EC_CMD,EC_OBF),Op::Read(EC_DATA,70)] }
fn write_ops()->Vec<Op> { vec![Op::Read(EC_CMD,0),Op::Write(EC_CMD,EC_WRITE),Op::Read(EC_CMD,0),Op::Write(EC_DATA,0x2c),Op::Read(EC_CMD,0),Op::Write(EC_DATA,100),Op::Read(EC_CMD,0)] }
fn assert_latched(ec:&Ec, io:&Script) {
    let n=io.calls.get();
    assert!(ec.read(0x5a).is_err());
    assert!(ec.write(0x2c,100).is_err());
    assert!(ec.read_all().is_err());
    assert!(ec.read_word(0xb0).is_err());
    assert_eq!(n,io.calls.get(),"faulted session performed more I/O");
}
#[test]
fn every_read_and_write_io_failure_stops_at_exact_operation() {
    for write in [false,true] {
        let ops=if write { write_ops() } else { read_ops() };
        for i in 0..ops.len() {
            let mut failed=ops[..=i].to_vec();
            failed[i]=match ops[i] { Op::Read(p,_)=>Op::FailRead(p), Op::Write(p,v)=>Op::FailWrite(p,v), _=>unreachable!() };
            let io=Script::new(failed);
            let ec=Ec::new(&io);
            if write { assert!(ec.write(0x2c,100).is_err()); } else { assert!(ec.read(0x5a).is_err()); }
            assert_eq!(io.calls.get(),i+1);
            assert_latched(&ec,&io);
        }
    }
}
#[test]
fn raw_backend_io_errors_preserve_exact_phase_kind_and_latch() {
    let mut missing_phases = Vec::new();
    for write in [false, true] {
        let ops = if write { write_ops() } else { read_ops() };
        let phases = if write {
            ["write: before command", "write: writing command", "write: before address",
                "write: writing address", "write: before value", "write: writing value", "write: completion"]
        } else {
            ["read: before command", "read: writing command", "read: before address",
                "read: writing address", "read: after address", "read: awaiting data", "read: reading data"]
        };
        for timed_out in [false, true] {
            for i in 0..ops.len() {
                let mut failed = ops[..=i].to_vec();
                let detail = match ops[i] {
                    Op::Read(p, _) => {
                        failed[i] = if timed_out { Op::TimeoutRead(p) } else { Op::FailRead(p) };
                        if timed_out { "driver timed out" } else { "injected read failure" }
                    }
                    Op::Write(p, v) => {
                        failed[i] = if timed_out { Op::TimeoutWrite(p, v) } else { Op::FailWrite(p, v) };
                        if timed_out { "driver timed out" } else { "injected write failure" }
                    }
                    _ => unreachable!(),
                };
                let io = Script::new(failed);
                let ec = Ec::new(&io);
                let error = if write { ec.write(0x2c, 100).unwrap_err() } else { ec.read(0x5a).unwrap_err() };
                assert_eq!(error.kind(), if timed_out { io::ErrorKind::TimedOut } else { io::ErrorKind::Other });
                let message = error.to_string();
                let context = if write { "write register 0x2C value 0x64" } else { "read register 0x5A" };
                assert!(message.contains(context), "{message}");
                assert!(message.contains(detail), "backend provenance lost: {message}");
                assert!(!message.contains("status=") && !message.contains("polls="),
                    "raw driver failure must not become a synthesized handshake timeout: {message}");
                assert!(ec.is_faulted());
                assert_eq!(io.calls.get(), i + 1);
                assert_latched(&ec, &io);
                assert!(ec.is_faulted(), "rejected operations must not clear the raw backend fault latch");
                if !message.contains(&format!(": {}: {detail}", phases[i])) {
                    missing_phases.push(format!("{}: {message}", phases[i]));
                }
            }
        }
    }
    assert!(missing_phases.is_empty(), "missing raw I/O phase context:\n{}", missing_phases.join("\n"));
}
#[test]
fn every_handshake_timeout_stops_without_retry() {
    for write in [false,true] {
        let ops=if write { write_ops() } else { read_ops() };
        let waits=if write { vec![0,2,4,6] } else { vec![0,2,4] };
        for i in waits {
            let mut failed=ops[..i].to_vec();
            failed.extend(std::iter::repeat_n(Op::Read(EC_CMD,if !write && i==5 { 0 } else { EC_IBF }),POLL_LIMIT));
            let io=Script::new(failed);
            let ec=Ec::new(&io);
            let e=if write { ec.write(0x2c,100).unwrap_err() } else { ec.read(0x5a).unwrap_err() };
            assert_eq!(e.kind(),io::ErrorKind::TimedOut);
            assert_eq!(io.calls.get(),i+POLL_LIMIT);
            assert_latched(&ec,&io);
        }
    }
}
#[test]
fn missing_read_response_skips_result_without_inline_replay_and_allows_next_cycle() {
    let mut ops = read_ops()[..5].to_vec();
    ops.extend(std::iter::repeat_n(Op::Read(EC_CMD, 0), POLL_LIMIT));
    ops.extend(read_ops());
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    let error = ec.read(0x5a).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("read register 0x5A: read: awaiting data"));
    assert_eq!(io.calls.get(), 5 + POLL_LIMIT, "no inline replay, drain or extra probe");
    assert!(!ec.is_faulted(), "a missing read response must not permanently stop cooling");
    assert_eq!(ec.read(0x5a).unwrap(), 70, "the next sampling cycle may read again");
    assert!(io.ops.borrow().is_empty());
}
#[test]
fn response_deadline_with_busy_input_still_latches_without_replay() {
    let mut ops = read_ops()[..5].to_vec();
    ops.extend(std::iter::repeat_n(Op::Read(EC_CMD, EC_IBF), POLL_LIMIT));
    ops.push(Op::Read(EC_CMD, 0)); // Empty buffers do not establish completion.
    ops.extend(read_ops());
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    assert_eq!(ec.read(0x5a).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert_eq!(io.calls.get(), 5 + POLL_LIMIT, "no status probe or replay after timeout");
    assert!(ec.is_faulted());
    assert_latched(&ec, &io);
    assert_eq!(io.ops.borrow().len(), 1 + read_ops().len());
}
#[test]
fn compatibility_policy_accepts_the_risk_of_a_late_plausible_response() {
    let mut ops = read_ops()[..5].to_vec();
    ops.extend(std::iter::repeat_n(Op::Read(EC_CMD, 0), POLL_LIMIT));
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    assert_eq!(ec.read(0x5a).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(!ec.is_faulted());
    let mut later_read = read_ops();
    later_read[3] = Op::Write(EC_DATA, 0xb7);
    // The old CPU response becomes available only after read() returned. Its 70 C
    // value is also a plausible GPU temperature; plausibility cannot disambiguate it.
    *io.ops.borrow_mut() = later_read.into();
    // This is an explicit limitation, not firmware evidence or a claimed recovery proof.
    assert_eq!(ec.read(0xb7).unwrap(), 70);
    assert!(io.ops.borrow().is_empty());
}
#[test]
fn timed_out_read_never_probes_later_status_or_drains_output() {
    for later in [Op::Read(EC_CMD, 0), Op::Read(EC_CMD, EC_IBF),
        Op::Read(EC_CMD, EC_OBF), Op::Read(EC_CMD, EC_IBF | EC_OBF), Op::FailRead(EC_CMD)] {
        let mut ops = read_ops()[..5].to_vec();
        ops.extend(std::iter::repeat_n(Op::Read(EC_CMD, 0), POLL_LIMIT));
        ops.push(later);
        ops.push(Op::Read(EC_DATA, 70));
        let io = Script::new(ops);
        let ec = Ec::new(&io);
        let error = ec.read(0x5a).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("read: awaiting data"));
        assert_eq!(io.calls.get(), 5 + POLL_LIMIT);
        assert_eq!(io.ops.borrow().len(), 2, "neither late status nor output may be consumed");
        assert!(!ec.is_faulted(), "only a missing response deadline is nonfatal");
    }
}
#[test]
fn raw_driver_timeout_cannot_be_mistaken_for_a_missing_read_response() {
    let mut ops = read_ops()[..5].to_vec();
    ops.push(Op::TimeoutRead(EC_CMD));
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    assert_eq!(ec.read(0x5a).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(io.ops.borrow().is_empty());
    assert_latched(&ec, &io);
}
#[test]
fn successful_transactions_use_expected_byte_order() {
    let io=Script::new(read_ops()); assert_eq!(Ec::new(&io).read(0x5a).unwrap(),70);
    let io=Script::new(write_ops()); Ec::new(&io).write(0x2c,100).unwrap();
}
#[test]
fn ec_latency_is_not_limited_by_poll_count() {
    // A fast backend can poll 10,000 times well before the EC has replied.
    let mut ops = vec![Op::Read(EC_CMD, EC_IBF); 10_001];
    ops.push(Op::Read(EC_CMD, 0));
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    let elapsed = Cell::new(std::time::Duration::ZERO);
    assert!(ec.wait_with_policy(EC_IBF, false, "delayed ready",
        || elapsed.get() >= WAIT_TIMEOUT,
        || elapsed.set(elapsed.get() + std::time::Duration::from_nanos(1))).is_ok());
    assert_eq!(io.calls.get(), 10_002);
}
#[test]
fn elapsed_deadline_bounds_wait_with_injected_clock() {
    let io = Script::new(vec![Op::Read(EC_CMD, EC_IBF); 251]);
    let ec = Ec::new(&io);
    let elapsed = Cell::new(std::time::Duration::ZERO);
    let e = ec.wait_with_policy(EC_IBF, false, "deadline",
        || elapsed.get() >= WAIT_TIMEOUT,
        || elapsed.set(elapsed.get() + std::time::Duration::from_millis(1))).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert_eq!(elapsed.get(), std::time::Duration::from_millis(250));
    assert_eq!(io.calls.get(), 251);
}
#[test]
fn timeout_identifies_register_last_observed_status_and_poll_count_without_extra_io() {
    let mut ops = read_ops()[..5].to_vec();
    ops.extend(std::iter::repeat_n(Op::Read(EC_CMD, 0x0a), POLL_LIMIT));
    let io = Script::new(ops);
    let ec = Ec::new(&io);
    let error = ec.read(0x5a).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let message = error.to_string();
    assert!(message.contains("read register 0x5A"), "missing operation context: {message}");
    assert!(message.contains("read: awaiting data"), "missing phase: {message}");
    assert!(message.contains("status=0x0A"), "missing observed status: {message}");
    assert!(message.contains(&format!("polls={POLL_LIMIT}")), "missing poll count: {message}");
    assert_eq!(io.calls.get(), 5 + POLL_LIMIT, "diagnostics must not issue another hardware read");
    assert_latched(&ec, &io);
}
#[test]
fn in_flight_handshake_does_not_explicitly_yield_or_sleep() {
    // This source-level contract complements runtime deadline tests. It forbids
    // voluntary scheduling, not OS preemption or competing ACPI transactions.
    let source = include_str!("ec.rs");
    assert!(!source.contains("std::thread::yield_now("),
        "an EC command/address/response must not voluntarily hand off the thread");
    assert!(!source.contains("std::thread::sleep("),
        "an EC handshake must not insert a scheduled sleep");
}
#[test]
fn driver_read_length_validation_matches_real_driver() {
    // WinRing0's ReadIoPort sets IoStatus.Information to the INPUT buffer length (4 for a
    // u32 port argument), not to the one byte it writes. The strict one-byte check
    // rejected the deployed driver's successful response before any EC command.
    for n in [1, 2, 4] { assert!(validate_read_length(n, 4).is_ok()); }
    for n in [0, 5, u32::MAX] { assert!(validate_read_length(n, 4).is_err()); }
}
