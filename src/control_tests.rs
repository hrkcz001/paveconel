use super::*;
use std::cell::RefCell;
struct Ports { writes: RefCell<Vec<(u16,u8)>> }
impl IoBackend for Ports {
    fn read_port(&self, _: u16) -> io::Result<u8> { Ok(1) }
    fn write_port(&self, p: u16, v: u8) -> io::Result<()> { self.writes.borrow_mut().push((p,v)); Ok(()) }
    fn name(&self) -> &'static str { "fake" }
}
#[test]
fn garbage_telemetry_forces_maximum_not_a_lower_curve_duty() {
    for (cpu,gpu,duty,rpm) in [(0,40,40,3000), (255,40,40,3000), (50,255,40,3000), (50,40,255,3000), (50,40,40,65535)] {
        let io = Ports { writes: RefCell::new(Vec::new()) };
        let ec = Ec::new(&io);
        let t = Telemetry { cpu_temp: cpu, gpu_temp: gpu, cpu_duty: duty, cpu_rpm: rpm, ..Default::default() };
        assert_eq!(step(&ec, &Config::default(), &t, true).unwrap(), (100.0,100.0));
    }
}
#[test]
fn gpu_asleep_is_not_bad_telemetry() {
    let io = Ports { writes: RefCell::new(Vec::new()) };
    let ec = Ec::new(&io);
    let t = Telemetry { cpu_temp: 60, gpu_temp: 0, ..Default::default() };
    assert!(step(&ec, &Config::default(), &t, true).unwrap().0 < 100.0);
}
#[test]
fn explicit_exit_policy_runs_once() {
    let io = Ports { writes: RefCell::new(Vec::new()) };
    let ec = Ec::new(&io);
    { let guard = ExitGuard::new(&ec, ExitPolicy::MaxFans); guard.apply().unwrap(); }
    assert_eq!(io.writes.borrow().len(), 9);
}
#[test]
fn faulted_transport_has_no_exit_writes() {
    struct Broken { calls: Cell<usize> }
    impl IoBackend for Broken {
        fn read_port(&self, _: u16) -> io::Result<u8> { self.calls.set(self.calls.get()+1); Err(io::Error::other("injected")) }
        fn write_port(&self, _: u16, _: u8) -> io::Result<()> { panic!("must not write after failure") }
        fn name(&self) -> &'static str { "broken" }
    }
    let io = Broken { calls: Cell::new(0) };
    let ec = Ec::new(&io);
    { let _guard = ExitGuard::new(&ec, ExitPolicy::MaxFans); assert!(ec.read(CPU_TEMP).is_err()); }
    assert_eq!(io.calls.get(),1);
    let io = Broken { calls: Cell::new(0) };
    let shared = Shared::new("25".into(), "25".into(), true);
    assert!(run(&io, &Config::default(), &shared, false).is_err());
    assert_eq!(io.calls.get(),1, "loop must not retry failed telemetry or write an exit recipe");
    assert!(shared.error().contains("transport fault"));
}

/// A register-backed EC peer: only the production port protocol is exercised.
/// Tick changes happen at the final telemetry read, never through a live device.
struct RegisterIo<'a> {
    shared: &'a Shared,
    regs: RefCell<[u8; 256]>,
    command: Cell<u8>,
    address: Cell<Option<u8>>,
    writes: RefCell<Vec<(u8, u8)>>,
    ticks: Cell<usize>,
    stop_after: usize,
    on_sample: RefCell<Option<Box<dyn Fn(&RegisterIo<'a>) + 'a>>>,
    sample_times: RefCell<Vec<Instant>>,
    duty_times: RefCell<Vec<Instant>>,
    published: RefCell<Vec<Telemetry>>,
}

impl<'a> RegisterIo<'a> {
    fn new(shared: &'a Shared, stop_after: usize) -> Self {
        let mut regs = [0; 256];
        regs[CPU_TEMP as usize] = 50;
        regs[GPU_TEMP as usize] = 40;
        regs[XGS1 as usize] = 35;
        regs[XGS2 as usize] = 30;
        regs[OMCC as usize] = MANUAL_MODE;
        regs[RPM_CPU_HI as usize] = 10;
        regs[RPM_GPU_HI as usize] = 10;
        Self {
            shared,
            regs: RefCell::new(regs),
            command: Cell::new(0),
            address: Cell::new(None),
            writes: RefCell::new(Vec::new()),
            ticks: Cell::new(0),
            stop_after,
            on_sample: RefCell::new(None),
            sample_times: RefCell::new(Vec::new()),
            duty_times: RefCell::new(Vec::new()),
            published: RefCell::new(Vec::new()),
        }
    }

    fn duties(&self) -> Vec<(u8, u8)> {
        let writes = self.writes.borrow();
        let cpu: Vec<_> = writes.iter().filter(|(r, _)| *r == XSS1).map(|(_, v)| *v).collect();
        let gpu: Vec<_> = writes.iter().filter(|(r, _)| *r == XSS2).map(|(_, v)| *v).collect();
        assert_eq!(cpu.len(), gpu.len());
        cpu.into_iter().zip(gpu).collect()
    }
}

impl IoBackend for RegisterIo<'_> {
    fn read_port(&self, port: u16) -> io::Result<u8> {
        if port == EC_CMD { return Ok(EC_OBF); }
        assert_eq!(port, EC_DATA);
        let reg = self.address.take().expect("read address");
        let value = self.regs.borrow()[reg as usize];
        if reg == OMCC {
            if self.ticks.get() > 0 { self.published.borrow_mut().push(self.shared.telemetry()); }
            self.ticks.set(self.ticks.get() + 1);
            if let Some(callback) = self.on_sample.borrow().as_ref() { callback(self); }
            self.sample_times.borrow_mut().push(Instant::now());
            if self.ticks.get() == self.stop_after { self.shared.request_shutdown(); }
        }
        Ok(value)
    }

    fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
        if port == EC_CMD {
            assert!(matches!(value, EC_READ | EC_WRITE));
            self.command.set(value);
            self.address.set(None);
        } else {
            assert_eq!(port, EC_DATA);
            if let Some(reg) = self.address.get() {
                assert_eq!(self.command.get(), EC_WRITE);
                self.regs.borrow_mut()[reg as usize] = value;
                self.writes.borrow_mut().push((reg, value));
                if reg == XSS2 { self.duty_times.borrow_mut().push(Instant::now()); }
                self.address.set(None);
            } else {
                self.address.set(Some(value));
            }
        }
        Ok(())
    }

    fn name(&self) -> &'static str { "register-fixture" }
}

#[test]
fn missing_first_reply_resumes_next_cycle_and_preserves_normal_exit_policy() {
    struct LostReply<'a> {
        peer: RegisterIo<'a>,
        lost: Cell<bool>,
        injected: Cell<bool>,
        port_writes: RefCell<Vec<(u16, u8)>>,
    }
    impl IoBackend for LostReply<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            if port == EC_CMD && self.lost.get() { return Ok(0); }
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            self.port_writes.borrow_mut().push((port, value));
            if port == EC_CMD { self.lost.set(false); }
            self.peer.write_port(port, value)?;
            if port == EC_DATA && self.peer.command.get() == EC_READ
                && value == CPU_TEMP && !self.injected.replace(true) {
                self.lost.set(true); // Address consumed, but completion remains unknown.
            }
            Ok(())
        }
        fn name(&self) -> &'static str { "lost-reply-fixture" }
    }
    for exit_policy in [ExitPolicy::Auto, ExitPolicy::MaxFans, ExitPolicy::Keep] {
        let cfg = Config { exit_policy, poll_interval_ms: 0, ..Config::default() };
        let shared = Shared::new("25".into(), "25".into(), true);
        let io = LostReply { peer: RegisterIo::new(&shared, 3),
            lost: Cell::new(false), injected: Cell::new(false), port_writes: RefCell::new(Vec::new()) };
        run(&io, &cfg, &shared, false).unwrap();
        assert_eq!(io.peer.ticks.get(), 3, "the missing first sample must not stop the service");
        let mut expected = vec![(OMCC, MANUAL_MODE), (XSS1, 25), (XSS2, 25),
            (XSS1, 25), (XSS2, 25), (XSS1, 25), (XSS2, 25)];
        match exit_policy {
            ExitPolicy::Auto => expected.extend([(XSS1, AUTO_DUTY), (XSS2, AUTO_DUTY), (OMCC, AUTO_MODE)]),
            ExitPolicy::MaxFans => expected.extend([(OMCC, MANUAL_MODE), (XSS1, 100), (XSS2, 100)]),
            ExitPolicy::Keep => {},
        }
        assert_eq!(*io.peer.writes.borrow(), expected);
        assert_eq!(shared.telemetry().cpu_temp, 50);
        assert!(shared.error().is_empty(), "only a new complete sample clears unavailable status");
    }
}

#[test]
fn missing_samples_hold_last_cooling_mark_unavailable_and_resume_fresh() {
    struct LostTwice<'a> { peer: RegisterIo<'a>, lost: Cell<bool>, remaining: Cell<usize>, held: Cell<usize> }
    impl IoBackend for LostTwice<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            if port == EC_CMD && self.lost.get() { return Ok(0); }
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            if port == EC_CMD && self.lost.replace(false) {
                assert!(self.peer.shared.error().contains("sample unavailable"));
                let t = self.peer.shared.telemetry();
                assert_eq!((t.cpu_temp, t.cpu_set, t.gpu_set), (90, 100, 100),
                    "missing samples retain historical data, not zero or a lower request");
                assert_eq!(self.peer.duties(), vec![(100, 100)], "no writes during unavailable samples");
                self.held.set(self.held.get() + 1);
                std::thread::sleep(Duration::from_millis(30));
            }
            self.peer.write_port(port, value)?;
            if port == EC_DATA && self.peer.command.get() == EC_READ
                && value == CPU_TEMP && self.peer.ticks.get() > 0 && self.remaining.get() > 0 {
                self.remaining.set(self.remaining.get() - 1);
                self.lost.set(true);
            }
            Ok(())
        }
        fn name(&self) -> &'static str { "lost-two-replies" }
    }
    for rate in [0.0, 300.0] {
        let cfg = Config { poll_interval_ms: 0, exit_policy: ExitPolicy::Keep, ..Config::default() };
        let shared = Shared::new("25".into(), "25".into(), true);
        shared.set_ramp_down_percent_per_second(rate).unwrap();
        shared.set_telemetry(Telemetry { cpu_temp: 77, ..Default::default() });
        let io = LostTwice { peer: RegisterIo::new(&shared, 3),
            lost: Cell::new(false), remaining: Cell::new(2), held: Cell::new(0) };
        io.peer.regs.borrow_mut()[CPU_TEMP as usize] = 90;
        *io.peer.on_sample.borrow_mut() = Some(Box::new(|io| {
            io.regs.borrow_mut()[CPU_TEMP as usize] = 50;
        }));
        run(&io, &cfg, &shared, false).unwrap();
        assert_eq!(io.held.get(), 2, "both missing samples must be skipped without ending the loop");
        assert_eq!(io.peer.ticks.get(), 3);
        let duties = io.peer.duties();
        assert_eq!(duties.len(), 3, "only complete samples may write curve outputs");
        assert_eq!(duties[0], (100, 100));
        if rate == 0.0 {
            assert_eq!(duties, vec![(100, 100), (25, 25), (25, 25)]);
        } else {
            assert_eq!(duties[1], (100, 100), "unavailable time must not accumulate ramp-down credit");
        }
        assert_eq!(shared.telemetry().cpu_temp, 50, "publish only a new complete sample");
        assert!(shared.error().is_empty());
    }
}

#[test]
fn diagnostic_missing_response_marks_unavailable_then_resumes_without_lowering_during_gap() {
    struct DiagnosticTimeout<'a> {
        peer: RegisterIo<'a>,
        missing_reply: Cell<bool>,
        calls: Cell<usize>,
        last_wait: Cell<usize>,
    }
    impl IoBackend for DiagnosticTimeout<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            self.calls.set(self.calls.get() + 1);
            if self.missing_reply.get() {
                assert_eq!(port, EC_CMD, "must never consume an unresolved diagnostic reply");
                self.last_wait.set(self.calls.get());
                return Ok(0);
            }
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            if port == EC_CMD && self.missing_reply.replace(false) {
                let error = self.peer.shared.error();
                assert!(error.contains("read register 0x44: read: awaiting data"), "{error}");
                assert!(error.contains("unavailable"), "{error}");
                assert_eq!(self.peer.shared.telemetry().cpu_temp, 77, "failed tick must not publish");
                assert!(self.peer.writes.borrow().is_empty(), "no writes before the next complete sample");
                assert_eq!(self.calls.get(), self.last_wait.get(), "no drain or replay inside the failed read");
            }
            self.calls.set(self.calls.get() + 1);
            self.peer.write_port(port, value)?;
            if port == EC_DATA && self.peer.command.get() == EC_READ && value == 0x44 {
                self.missing_reply.set(true);
            }
            Ok(())
        }
        fn name(&self) -> &'static str { "diagnostic-timeout-fixture" }
    }
    for exit_policy in [ExitPolicy::Auto, ExitPolicy::MaxFans, ExitPolicy::Keep] {
        let cfg = Config { exit_policy, poll_interval_ms: 0, ..Config::default() };
        let shared = Shared::new("25".into(), "25".into(), true);
        shared.set_telemetry(Telemetry { cpu_temp: 77, ..Default::default() });
        shared.post_reg_request(crate::state::RegRequest { reg: 0x44, write: None });
        let io = DiagnosticTimeout { peer: RegisterIo::new(&shared, 3),
            missing_reply: Cell::new(false), calls: Cell::new(0), last_wait: Cell::new(0) };
        io.peer.regs.borrow_mut()[XSS1 as usize] = FAN_MAX_DUTY;
        io.peer.regs.borrow_mut()[XSS2 as usize] = FAN_MAX_DUTY;
        run(&io, &cfg, &shared, false).unwrap();
        assert_eq!(io.peer.ticks.get(), 3, "a failed diagnostic read must not stop cooling");
        assert_eq!(&io.peer.duties()[..2], &[(25, 25), (25, 25)]);
        assert_eq!(shared.telemetry().cpu_temp, 50);
        assert_eq!(shared.reg_response(), Some((0x44, None, None)));
        assert!(shared.error().is_empty());
    }
}

#[test]
fn diagnostic_raw_backend_timeout_preserves_phase_and_driver_provenance() {
    struct DiagnosticDriverTimeout<'a> {
        peer: RegisterIo<'a>,
        diagnostic_status_reads: Cell<usize>,
        calls: Cell<usize>,
        failure_at: Cell<usize>,
    }
    impl IoBackend for DiagnosticDriverTimeout<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            assert_eq!(self.failure_at.get(), 0, "read after raw diagnostic driver fault");
            self.calls.set(self.calls.get() + 1);
            if port == EC_CMD && self.peer.command.get() == EC_READ && self.peer.address.get() == Some(0x44) {
                let reads = self.diagnostic_status_reads.get();
                self.diagnostic_status_reads.set(reads + 1);
                if reads == 1 { // Address acknowledged; the response-status read itself fails.
                    self.failure_at.set(self.calls.get());
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "driver timed out"));
                }
            }
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            assert_eq!(self.failure_at.get(), 0, "write after raw diagnostic driver fault");
            self.calls.set(self.calls.get() + 1);
            self.peer.write_port(port, value)
        }
        fn name(&self) -> &'static str { "diagnostic-driver-timeout-fixture" }
    }
    for exit_policy in [ExitPolicy::Auto, ExitPolicy::MaxFans, ExitPolicy::Keep] {
        let cfg = Config { exit_policy, poll_interval_ms: 0, ..Config::default() };
        let shared = Shared::new("25".into(), "25".into(), true);
        shared.set_telemetry(Telemetry { cpu_temp: 77, gpu_temp: 66, cpu_set: 100, gpu_set: 100,
            cpu_duty: 100, gpu_duty: 100, cpu_rpm: 3300, gpu_rpm: 3200, mode: MANUAL_MODE });
        shared.post_reg_request(crate::state::RegRequest { reg: 0x44, write: None });
        let io = DiagnosticDriverTimeout { peer: RegisterIo::new(&shared, 3),
            diagnostic_status_reads: Cell::new(0), calls: Cell::new(0), failure_at: Cell::new(0) };
        io.peer.regs.borrow_mut()[XSS1 as usize] = FAN_MAX_DUTY;
        io.peer.regs.borrow_mut()[XSS2 as usize] = FAN_MAX_DUTY;
        let returned_error = run(&io, &cfg, &shared, false).unwrap_err().to_string();
        assert_eq!(io.peer.ticks.get(), 1, "sampling must not resume after driver timeout");
        assert!(io.peer.writes.borrow().is_empty(), "no control or exit recipe after driver timeout");
        assert!(io.failure_at.get() > 0);
        assert_eq!(io.calls.get(), io.failure_at.get(), "no further port calls, including exit I/O");
        assert_eq!(io.peer.regs.borrow()[XSS1 as usize], FAN_MAX_DUTY);
        assert_eq!(io.peer.regs.borrow()[XSS2 as usize], FAN_MAX_DUTY);
        let t = shared.telemetry();
        assert_eq!((t.cpu_temp, t.gpu_temp, t.cpu_set, t.gpu_set, t.cpu_duty, t.gpu_duty, t.cpu_rpm, t.gpu_rpm, t.mode),
            (77, 66, 100, 100, 100, 100, 3300, 3200, MANUAL_MODE), "last valid telemetry must remain unchanged");
        assert_eq!(shared.reg_response(), Some((0x44, None, None)), "failed diagnostic has no register value");
        let error = shared.error();
        assert_eq!(returned_error, error, "caller and Shared must retain the same diagnostic");
        assert!(error.contains("read register 0x44"), "{error}");
        assert!(error.contains("read: awaiting data"), "raw driver error lost its EC phase: {error}");
        assert!(error.contains("driver timed out"), "driver provenance lost: {error}");
        assert!(!error.contains("status=") && !error.contains("polls="), "not a synthesized EC timeout: {error}");
        assert!(error.contains("recovery required"), "driver timeout is not recoverable: {error}");
    }
}

#[test]
fn missing_sample_discards_pending_remainder_without_advancing_the_sequence() {
    struct MissingAfterRemainder<'a> {
        peer: RegisterIo<'a>,
        missing: Cell<bool>,
        attempts: Cell<usize>,
        recovered: Cell<bool>,
    }
    impl IoBackend for MissingAfterRemainder<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            if port == EC_CMD && self.missing.get() {
                return Ok(0);
            }
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            if port == EC_CMD && self.missing.replace(false) {
                // The next transaction is a fresh sample attempt; no inline replay.
                self.recovered.set(true);
            }
            if port == EC_DATA && self.peer.command.get() == EC_READ && value == CPU_TEMP {
                let attempt = self.attempts.get() + 1;
                self.attempts.set(attempt);
                match attempt {
                    // A healthy sample leaves a 0.9 s remainder after the output.
                    2 => std::thread::sleep(Duration::from_millis(900)),
                    // The following sample is unavailable; its elapsed time must not be credited.
                    3 => self.missing.set(true),
                    // Only the old remainder plus this 0.2 s would cross one second.
                    5 => std::thread::sleep(Duration::from_millis(200)),
                    _ => {},
                }
            }
            self.peer.write_port(port, value)
        }
        fn name(&self) -> &'static str { "missing-after-remainder" }
    }

    let cfg = Config { ramp_down_percent_per_second: 1.25, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25".into(), "25".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = MissingAfterRemainder { peer: RegisterIo::new(&shared, 5),
        missing: Cell::new(false), attempts: Cell::new(0), recovered: Cell::new(false) };
    run(&io, &cfg, &shared, false).unwrap();
    assert!(io.recovered.get(), "the fixture must actually withhold and recover an EC response");
    assert_eq!(io.peer.duties(), vec![(100, 100); 5],
        "the unavailable gap must discard the pending subsecond remainder");
}

#[test]
fn fractional_rate_uses_a_short_repeating_whole_second_sequence() {
    for (rate, cycle) in [(0.01, [vec![0.0; 99], vec![1.0]].concat()),
        (0.1, [vec![0.0; 9], vec![1.0]].concat()),
        (0.25, vec![0.0, 0.0, 0.0, 1.0]),
        (0.5, vec![0.0, 1.0]), (0.75, vec![0.0, 1.0, 1.0, 1.0]),
        (1.25, vec![1.0, 1.0, 1.0, 2.0]), (2.5, vec![2.0, 3.0])] {
        let now = Instant::now();
        let mut ramp = RampDown::default();
        let mut previous = ramp.apply((25.0, 40.0), now, rate);
        for second in 1..=2 * cycle.len().max(6) as u64 {
            assert_eq!(ramp.apply((25.0, 40.0), now + Duration::from_millis(second * 1000 - 1), rate),
                previous, "no decrease before the next complete second at {rate}");
            let next = ramp.apply((25.0, 40.0), now + Duration::from_secs(second), rate);
            let delta = cycle[(second as usize - 1) % cycle.len()];
            assert_eq!(next, (previous.0 - delta, previous.1 - delta), "{rate}, second {second}");
            previous = next;
        }
    }
}

#[test]
fn unavailable_gap_discards_subsecond_credit_but_preserves_fractional_phase() {
    let now = Instant::now();
    let mut ramp = RampDown::default();
    assert_eq!(ramp.apply((25.0, 25.0), now, 0.25), (100.0, 100.0));
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(3), 0.25), (100.0, 100.0));
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_millis(3700), 0.25), (100.0, 100.0));
    assert_eq!(ramp.phase, 3);
    assert_eq!(ramp.elapsed, Duration::from_millis(700));

    ramp.discard_unavailable_time(now + Duration::from_secs(4));
    assert_eq!(ramp.phase, 3, "an unavailable sample must preserve the reduction phase");
    assert_eq!(ramp.elapsed, Duration::ZERO, "an unavailable gap must discard pending subsecond credit");
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_millis(4300), 0.25), (100.0, 100.0),
        "discarded pre-gap time must not combine with post-gap time");
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(5), 0.25), (99.0, 99.0),
        "the retained three-quarter phase makes the next whole second reduce by one point");
}

#[test]
fn zero_slots_allow_rises_and_linking_preserves_the_immutable_cycle_phase() {
    let now = Instant::now();
    let mut ramp = RampDown::default();
    ramp.apply((25.0, 25.0), now, 0.75);
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(1), 0.75), (100.0, 100.0));
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(4), 0.75), (97.0, 97.0));
    // The fifth slot has zero reduction, but neither ordinary nor emergency rises wait.
    assert_eq!(ramp.apply((99.0, 25.0), now + Duration::from_millis(4500), 0.75), (99.0, 97.0));
    ramp.unify();
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(5), 0.75), (99.0, 99.0));
    ramp.unify(); // normal unified polling must not restart phase or subsecond time
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(6), 0.75), (98.0, 98.0));
    assert_eq!(ramp.apply((100.0, 100.0), now + Duration::from_millis(6100), 0.75), (100.0, 100.0));
    assert_eq!(ramp.apply((25.0, 25.0), now + Duration::from_secs(7), 0.75), (99.0, 99.0));
}

#[test]
fn fractional_sequence_catches_up_preserves_subseconds_and_restarts_on_retuning() {
    let now = Instant::now();
    let targets = (0.0, 0.0);
    let mut ramp = RampDown::default();
    assert_eq!(ramp.apply(targets, now, 1.25), (100.0, 100.0));
    assert_eq!(ramp.apply(targets, now + Duration::from_millis(3750), 1.25), (97.0, 97.0));
    assert_eq!(ramp.apply(targets, now + Duration::from_secs(4), 1.25), (95.0, 95.0));
    // Retuning at a fractional boundary must not borrow old time or cycle phase.
    assert_eq!(ramp.apply(targets, now + Duration::from_millis(4750), 0.25), (95.0, 95.0));
    assert_eq!(ramp.apply(targets, now + Duration::from_millis(8749), 0.25), (95.0, 95.0));
    assert_eq!(ramp.apply(targets, now + Duration::from_millis(8750), 0.25), (94.0, 94.0));
    assert_eq!(ramp.apply(targets, now + Duration::from_secs(10_000), 0.25), targets);
}

#[test]
fn run_fractional_cycle_publishes_the_actual_integer_reductions() {
    let cfg = Config { ramp_down_percent_per_second: 1.25, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::from_config(&cfg, std::env::temp_dir().join("unused-fractional-cycle.toml"));
    shared.set_curves("25".into(), "40".into());
    let io = RegisterIo::new(&shared, 5);
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert_eq!(duties.len(), 5);
    assert_eq!(duties[0], (100, 100));
    let samples = io.sample_times.borrow();
    let writes = io.duty_times.borrow();
    for index in 1..duties.len() {
        let earliest = samples[index].duration_since(writes[0]).as_secs();
        let latest = writes[index].duration_since(samples[0]).as_secs();
        let low = (100_u64.saturating_sub(latest * 5 / 4)).max(40) as u8;
        let high = (100_u64.saturating_sub(earliest * 5 / 4)).max(40) as u8;
        assert!((low..=high).contains(&duties[index].0), "tick {index}: {:?}, time {earliest}..={latest}s", duties[index]);
        assert_eq!(duties[index].0, duties[index].1);
    }
    assert!(duties[4].0 <= 95, "four elapsed entries must include the extra fractional point");
    let mut published = io.published.borrow().clone();
    published.push(shared.telemetry());
    assert_eq!(published.iter().map(|t| (t.cpu_set, t.gpu_set)).collect::<Vec<_>>(), duties);
}

#[test]
fn decreases_by_configured_percentage_points_per_second() {
    let now = Instant::now();
    let mut ramp = RampDown::default();
    assert_eq!(ramp.apply((20.0, 40.0), now, 10.0), (100.0, 100.0));
    let after_two_seconds = ramp.apply((20.0, 40.0), now + Duration::from_secs(2), 10.0);
    assert_eq!(after_two_seconds, (80.0, 80.0));
    let after_six_seconds = ramp.apply((20.0, 40.0), now + Duration::from_secs(6), 10.0);
    assert_eq!(after_six_seconds, (40.0, 40.0));
}

#[test]
fn rising_targets_bypass_ramp_down_on_each_channel() {
    let now = Instant::now();
    let mut ramp = RampDown::default();
    ramp.apply((20.0, 20.0), now, 10.0);
    let decayed = ramp.apply((20.0, 20.0), now + Duration::from_secs(2), 10.0);
    assert_eq!(decayed, (80.0, 80.0));
    let raised = ramp.apply((90.0, 20.0), now + Duration::from_millis(2100), 10.0);
    assert_eq!(raised.0, 90.0, "CPU acceleration must not wait for ramp-down");
    assert_eq!(raised.1, decayed.1, "GPU holds until its next whole-second step");
    let raised = ramp.apply((90.0, 95.0), now + Duration::from_millis(2101), 10.0);
    assert_eq!(raised, (90.0, 95.0));
    assert_eq!(ramp.apply((100.0, 100.0), now + Duration::from_millis(2102), 10.0), (100.0, 100.0));
}

#[test]
fn run_rate_uses_monotonic_elapsed_time_and_publishes_rounded_writes() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25.25".into(), "40.75".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 2);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| {
        if io.ticks.get() == 2 { std::thread::sleep(Duration::from_millis(1100)); }
    }));
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert_eq!(duties[0], (100, 100));
    let samples = io.sample_times.borrow();
    let writes = io.duty_times.borrow();
    // apply() runs between these timestamps, bracketing its exact elapsed time
    // without substituting the configured poll interval or a synthetic clock.
    let min_dt = samples[1].duration_since(writes[0]).as_secs_f64();
    let max_dt = writes[1].duration_since(samples[0]).as_secs_f64();
    for (target, actual) in [(25.25, duties[1].0), (40.75, duties[1].1)] {
        let low = (100.0 - cfg.ramp_down_percent_per_second * max_dt.floor()).max(target).round() as u8;
        let high = (100.0 - cfg.ramp_down_percent_per_second * min_dt.floor()).max(target).round() as u8;
        assert!((low..=high).contains(&actual), "{actual} not in {low}..={high}");
        assert!(actual < 100 && f64::from(actual) > target);
    }
    let mut published = io.published.borrow().clone();
    published.push(shared.telemetry());
    let reported: Vec<_> = published.iter().map(|t| (t.cpu_set, t.gpu_set)).collect();
    assert_eq!(reported, duties);
}

#[test]
fn auto_transition_discards_curve_history_before_reentry() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::new("25".into(), "25".into(), true);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 4);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| match io.ticks.get() {
        2 => io.shared.set_mode(Mode::Auto),
        3 => io.shared.set_mode(Mode::Curve),
        _ => {},
    }));
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert_eq!(duties.len(), 4);
    assert_eq!(duties[0], (100, 100));
    assert!(duties[1].0 < 100 && duties[1].1 < 100);
    assert_eq!(duties[2], (AUTO_DUTY, AUTO_DUTY));
    assert_eq!(duties[3], (100, 100));
    let t = shared.telemetry();
    assert_eq!((t.cpu_set, t.gpu_set), (100, 100));
}

#[test]
fn enabling_unify_synchronizes_ramp_down_at_the_higher_channel_history() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::new("25".into(), "75".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 3);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| {
        if io.ticks.get() == 2 { io.shared.set_unify(true); }
    }));
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert!(duties[1].0 < duties[1].1, "independent curves must retain independent memory");
    assert_eq!(duties[2].0, duties[2].1, "unified mode must write equal smoothed duties");
    let samples = io.sample_times.borrow();
    let writes = io.duty_times.borrow();
    let max_dt = writes[2].duration_since(samples[1]).as_secs_f64();
    let lower_bound = (f64::from(duties[1].1) - cfg.ramp_down_percent_per_second * max_dt)
        .max(25.0).round() as u8;
    assert!(duties[2].0 >= lower_bound, "unification must retain the hotter channel's history");
}

#[test]
fn configured_rate_reaches_the_exact_target_after_sufficient_elapsed_time() {
    let now = Instant::now();
    let mut ramp = RampDown::default();
    ramp.apply((25.25, 40.75), now, 300.0);
    assert_eq!(ramp.apply((25.25, 40.75), now + Duration::from_secs(1), 300.0), (25.25, 40.75));
}

#[test]
fn persisted_auto_releases_manual_latch_once_before_first_publish() {
    struct BeforeFirstPublish<'a>(RegisterIo<'a>);
    impl IoBackend for BeforeFirstPublish<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> { self.0.read_port(port) }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            if port == EC_DATA && self.0.command.get() == EC_WRITE && self.0.address.get().is_some() {
                assert_eq!(self.0.shared.telemetry().cpu_temp, 77,
                    "the startup Auto recipe must complete before the first telemetry publication");
            }
            self.0.write_port(port, value)
        }
        fn name(&self) -> &'static str { "startup-auto-fixture" }
    }
    let cfg = Config { start_in_curve: false, ramp_down_percent_per_second: 30.0,
        exit_policy: ExitPolicy::Keep, poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::from_config(&cfg, std::env::temp_dir().join("unused-control-startup-auto.toml"));
    assert_eq!(shared.mode(), Mode::Auto);
    shared.set_telemetry(Telemetry { cpu_temp: 77, ..Default::default() });
    let io = BeforeFirstPublish(RegisterIo::new(&shared, 3));
    io.0.regs.borrow_mut()[XSS1 as usize] = FAN_MAX_DUTY;
    io.0.regs.borrow_mut()[XSS2 as usize] = FAN_MAX_DUTY;
    assert_eq!(io.0.regs.borrow()[OMCC as usize], MANUAL_MODE);
    run(&io, &cfg, &shared, false).unwrap();
    assert_eq!(*io.0.writes.borrow(), vec![(XSS1, AUTO_DUTY), (XSS2, AUTO_DUTY), (OMCC, AUTO_MODE)],
        "persisted Auto must apply its complete recipe once, even before this loop has driven Curve");
    assert_eq!(io.0.regs.borrow()[OMCC as usize], AUTO_MODE);
    assert_eq!(io.0.ticks.get(), 3);
    assert_eq!(io.0.published.borrow().len(), 2);
    assert_eq!(shared.telemetry().cpu_temp, 50);
}

#[test]
fn persisted_auto_first_tick_emergency_never_releases_manual_control() {
    for temperature in [90, 105, 0, 255] {
        let cfg = Config { start_in_curve: false, ramp_down_percent_per_second: 30.0,
            exit_policy: ExitPolicy::Keep, poll_interval_ms: 0, ..Config::default() };
        let shared = Shared::from_config(&cfg, std::env::temp_dir().join("unused-control-emergency-auto.toml"));
        assert_eq!(shared.mode(), Mode::Auto);
        let io = RegisterIo::new(&shared, 1);
        io.regs.borrow_mut()[CPU_TEMP as usize] = temperature;
        io.regs.borrow_mut()[XSS1 as usize] = FAN_MAX_DUTY;
        io.regs.borrow_mut()[XSS2 as usize] = FAN_MAX_DUTY;
        run(&io, &cfg, &shared, false).unwrap();
        assert_eq!(io.duties(), vec![(FAN_MAX_DUTY, FAN_MAX_DUTY)], "temperature {temperature}");
        assert!(io.writes.borrow().iter().all(|&(reg, value)| match reg {
            OMCC => value == MANUAL_MODE,
            XSS1 | XSS2 => value == FAN_MAX_DUTY,
            _ => false,
        }), "emergency startup must never issue any part of the Auto recipe");
        assert_eq!(io.regs.borrow()[OMCC as usize], MANUAL_MODE);
        let t = shared.telemetry();
        assert_eq!((t.cpu_set, t.gpu_set), (FAN_MAX_DUTY, FAN_MAX_DUTY));
    }
}

#[test]
fn critical_or_alarm_temperature_overrides_an_auto_request_immediately() {
    for temperature in [90, 105] {
        let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
            poll_interval_ms: 0, ..Config::default() };
        let shared = Shared::new("25".into(), "25".into(), false);
        shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
        shared.set_mode(Mode::Auto);
        let io = RegisterIo::new(&shared, 1);
        io.regs.borrow_mut()[CPU_TEMP as usize] = temperature;
        run(&io, &cfg, &shared, false).unwrap();
        assert_eq!(io.duties(), vec![(100, 100)], "temperature {temperature}");
        assert_eq!(io.regs.borrow()[OMCC as usize], MANUAL_MODE);
    }
}

#[test]
fn fractional_polling_is_time_invariant_and_keeps_float_history() {
    let now = Instant::now();
    let targets = (25.25, 40.75);
    let mut single = RampDown::default();
    single.apply(targets, now, 2.0);
    let expected = single.apply(targets, now + Duration::from_secs(1), 2.0);
    let mut many = RampDown::default();
    many.apply(targets, now, 2.0);
    let mut actual = (100.0, 100.0);
    for tick in 1..=10_000 {
        actual = many.apply(targets, now + Duration::from_micros(tick * 100), 2.0);
        assert!(actual.0 >= targets.0 && actual.1 >= targets.1);
    }
    assert!((actual.0 - expected.0).abs() < 1e-9, "{actual:?} != {expected:?}");
    assert!((actual.1 - expected.1).abs() < 1e-9, "{actual:?} != {expected:?}");
    assert!(actual.0 < 100.0, "rounding history to bytes would stall fast polling");
    assert_eq!(many.apply(targets, now + Duration::from_secs(1), 2.0), actual,
        "zero elapsed time must not invent a polling interval");
}

#[test]
fn zero_rate_preserves_immediate_curve_writes() {
    assert_eq!(Config::default().ramp_down_percent_per_second, 0.0);
    let cfg = Config { exit_policy: ExitPolicy::Keep, poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25.25".into(), "40.75".into(), false);
    let io = RegisterIo::new(&shared, 2);
    run(&io, &cfg, &shared, false).unwrap();
    assert_eq!(io.duties(), vec![(25, 41), (25, 41)]);
    let t = shared.telemetry();
    assert_eq!((t.cpu_set, t.gpu_set), (25, 41));
}

#[test]
fn live_rate_change_retains_outstanding_history_without_reseeding_maximum() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::from_config(&cfg, std::env::temp_dir().join("unused-live-rate.toml"));
    shared.set_curves("25".into(), "40".into());
    shared.set_unify(false);
    let io = RegisterIo::new(&shared, 3);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| {
        if io.ticks.get() == 2 {
            std::thread::sleep(Duration::from_millis(1100));
            io.shared.set_ramp_down_percent_per_second(10.0).unwrap();
        }
    }));
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert_eq!(duties[0], (100, 100));
    assert!(duties[1].0 < 100 && duties[1].1 < 100);
    assert_eq!(duties[2], duties[1], "retuning resets the cycle clock, not the outstanding request");
}

#[test]
fn live_disabling_decay_applies_lower_targets_on_the_next_snapshot() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25".into(), "40".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 2);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| {
        if io.ticks.get() == 1 { io.shared.set_ramp_down_percent_per_second(0.0).unwrap(); }
    }));
    run(&io, &cfg, &shared, false).unwrap();
    assert_eq!(io.duties(), vec![(100, 100), (25, 40)]);
}

#[test]
fn run_live_rises_interrupt_decay_without_waiting() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::new("25".into(), "40".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 3);
    *io.on_sample.borrow_mut() = Some(Box::new(|io| {
        if io.ticks.get() == 2 { io.shared.set_curves("90".into(), "95".into()); }
    }));
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert!(duties[1].0 < 90 && duties[1].1 < 95);
    assert_eq!(duties[2], (90, 95));
    let t = shared.telemetry();
    assert_eq!((t.cpu_set, t.gpu_set), duties[2]);
}

#[test]
fn emergency_telemetry_jumps_to_maximum_during_active_decay() {
    for temperature in [0, 90, 105, 255] {
        let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
            poll_interval_ms: 1050, ..Config::default() };
        let shared = Shared::new("25".into(), "40".into(), false);
        shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
        let io = RegisterIo::new(&shared, 3);
        *io.on_sample.borrow_mut() = Some(Box::new(move |io| {
            if io.ticks.get() == 2 { io.regs.borrow_mut()[CPU_TEMP as usize] = temperature; }
        }));
        run(&io, &cfg, &shared, false).unwrap();
        let duties = io.duties();
        assert!(duties[1].0 < 100 && duties[1].1 < 100);
        assert_eq!(duties[2], (100, 100), "temperature {temperature}");
        let t = shared.telemetry();
        assert_eq!((t.cpu_set, t.gpu_set), duties[2]);
    }
}

#[test]
fn implausible_telemetry_overrides_auto_with_maximum_fans() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25".into(), "25".into(), true);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    shared.set_mode(Mode::Auto);
    let io = RegisterIo::new(&shared, 1);
    io.regs.borrow_mut()[CPU_TEMP as usize] = 0;
    run(&io, &cfg, &shared, false).unwrap();
    assert_eq!(io.duties(), vec![(100, 100)]);
    assert_eq!(io.regs.borrow()[OMCC as usize], MANUAL_MODE);
    assert!(shared.error().contains("implausible"));
}

#[test]
fn evaluation_fail_safe_is_not_limited_by_decay_or_curve_maximum() {
    for unify in [false, true] {
        let mut cfg = Config { ramp_down_percent_per_second: 30.0, exit_policy: ExitPolicy::Keep,
            poll_interval_ms: 1050, ..Config::default() };
        cfg.cpu.max_duty = 75.0;
        cfg.gpu.max_duty = 75.0;
        let shared = Shared::new("25".into(), "40".into(), unify);
        shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
        let io = RegisterIo::new(&shared, 3);
        *io.on_sample.borrow_mut() = Some(Box::new(|io| {
            if io.ticks.get() == 2 { io.shared.set_curves("1.0 / 0.0".into(), "unknown".into()); }
        }));
        run(&io, &cfg, &shared, false).unwrap();
        let duties = io.duties();
        assert!(duties[1].0 < 75 && duties[1].1 < 75);
        assert_eq!(duties[2], (100, 100));
    }
}

#[test]
fn transport_failure_during_decay_still_suppresses_all_exit_io() {
    struct FaultDuringWrite<'a> { peer: RegisterIo<'a>, failed: Cell<bool> }
    impl IoBackend for FaultDuringWrite<'_> {
        fn read_port(&self, port: u16) -> io::Result<u8> {
            assert!(!self.failed.get(), "read after transport fault");
            self.peer.read_port(port)
        }
        fn write_port(&self, port: u16, value: u8) -> io::Result<()> {
            assert!(!self.failed.get(), "write after transport fault");
            if self.peer.ticks.get() == 3 && port == EC_DATA
                && self.peer.command.get() == EC_WRITE && self.peer.address.get() == Some(XSS1) {
                self.failed.set(true);
                return Err(io::Error::other("injected duty write failure"));
            }
            self.peer.write_port(port, value)
        }
        fn name(&self) -> &'static str { "faulting-register-fixture" }
    }
    let cfg = Config { ramp_down_percent_per_second: 30.0, poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::new("25".into(), "40".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = FaultDuringWrite { peer: RegisterIo::new(&shared, 3), failed: Cell::new(false) };
    assert!(run(&io, &cfg, &shared, false).is_err());
    let duties = io.peer.duties();
    assert_eq!(duties.len(), 2, "neither a third completed duty nor MaxFans exit writes are permitted");
    assert!(duties[1].0 < 100 && duties[1].1 < 100);
    assert!(shared.error().contains("injected duty write failure"));
    assert!(shared.error().contains("recovery required"));
}

#[test]
fn max_fans_exit_policy_bypasses_an_active_decay() {
    let cfg = Config { ramp_down_percent_per_second: 30.0, poll_interval_ms: 1050, ..Config::default() };
    let shared = Shared::new("25".into(), "40".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 2);
    run(&io, &cfg, &shared, false).unwrap();
    let duties = io.duties();
    assert!(duties[1].0 < 100 && duties[1].1 < 100);
    assert_eq!(duties[2], (100, 100));
    assert_eq!(io.regs.borrow()[OMCC as usize], MANUAL_MODE);
}

#[test]
fn run_enabled_decay_enters_curve_at_maximum_not_lagging_readback() {
    let cfg = Config { ramp_down_percent_per_second: 5.0, exit_policy: ExitPolicy::Keep,
        poll_interval_ms: 0, ..Config::default() };
    let shared = Shared::new("25".into(), "25".into(), false);
    shared.set_ramp_down_percent_per_second(cfg.ramp_down_percent_per_second).unwrap();
    let io = RegisterIo::new(&shared, 1);
    run(&io, &cfg, &shared, false).unwrap();
    assert_eq!(io.duties(), vec![(100, 100)],
        "the EC readback can be below a still-latched requested duty");
    let t = shared.telemetry();
    assert_eq!((t.cpu_set, t.gpu_set), (100, 100));
    assert_eq!((t.cpu_duty, t.gpu_duty), (35, 30));
}
