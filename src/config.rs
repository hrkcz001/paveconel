//! Configuration loading (TOML). Fan curve is expressed as a function of temperature
//! `T` in Celsius, evaluated with `evalexpr`.

use std::io::{self, Write};
use std::path::Path;

use evalexpr::{ContextWithMutableVariables, EvalexprResult, HashMapContext, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct FanCurve {
    pub function: String,
    pub min_duty: f64,
    pub max_duty: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Safety {
    pub critical_temp: f64, // force 100% above this (C)
    pub max_safe_temp: f64, // log an alarm above this (C)
    pub stall_rpm: u16,     // warn if duty > 0 but a fan reports below this RPM
}

/// What to write to the EC when control stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPolicy {
    /// Hand control back to the EC's own automatic control.
    Auto,
    /// Latch manual control and leave both fans at 100%.
    MaxFans,
    /// Leave whatever the loop last wrote.
    Keep,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub poll_interval_ms: u64,
    pub cpu: FanCurve,
    pub gpu: FanCurve,
    /// Drive both fans from the single hotter of the two sensors instead of giving each
    /// fan its own curve on its own sensor. On by default: the user wants both fans to
    /// follow the hotter sensor so the whole region cools as one unit.
    pub unify_fans: bool,
    /// Average downward rate in pp/s, to two decimal places; zero is immediate.
    pub ramp_down_percent_per_second: f64,
    /// Restore the accepted control mode at startup.
    pub start_in_curve: bool,
    pub safety: Safety,
    /// Which I/O-port backend to use (`winring0` today).
    pub ec_driver: String,
    pub exit_policy: ExitPolicy,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            poll_interval_ms: 1000,
            // Deliberately aggressive: this board idles warm and its EC auto control is
            // broken, so the loop alone has to keep it cool. With the default (below) this
            // is ~25% at 60 C, ~52% at 70 C, ~100% at 80 C. Clamped.
            cpu: FanCurve {
                function: "(T - 45) * (T - 45) / 12".into(),
                min_duty: 25.0,
                max_duty: 100.0,
            },
            // The GPU sensor sits far below the CPU, so the same shape gives the GPU fan
            // its own, quieter ramp off its own sensor.
            gpu: FanCurve {
                function: "(T - 45) * (T - 45) / 12".into(),
                min_duty: 25.0,
                max_duty: 100.0,
            },
            unify_fans: true,
            ramp_down_percent_per_second: 0.0,
            start_in_curve: true,
            safety: Safety {
                critical_temp: 90.0,
                max_safe_temp: 100.0,
                stall_rpm: 700,
            },
            ec_driver: "winring0".into(),
            // Default to keeping the fans at maximum: this board's native automatic fan
            // control is broken, so handing control back to it can leave the fans stopped.
            exit_policy: ExitPolicy::MaxFans,
        }
    }
}

pub fn load(path: &Path) -> Config {
    load_checked(path).unwrap_or_default()
}

/// Use the same production decoder, but never disguise read/parse errors as defaults.
pub fn load_checked(path: &Path) -> io::Result<Config> {
    let result = (|| {
        let text = std::fs::read_to_string(path)?;
        let document = text
            .parse::<toml::Value>()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(decode(document))
    })();
    result.map_err(|e: io::Error| {
        io::Error::new(
            e.kind(),
            format!("cannot load config '{}': {e}", path.display()),
        )
    })
}

fn decode(t: toml::Value) -> Config {
    let mut cfg = Config::default();

    // Manual, dependency-light TOML walk (keeps the config surface small and obvious).
    if let Some(tab) = t.as_table() {
        if let Some(v) = tab.get("poll_interval_ms").and_then(|x| x.as_integer()) {
            cfg.poll_interval_ms = v.max(100) as u64;
        }
        if let Some(s) = tab.get("safety").and_then(|x| x.as_table()) {
            if let Some(v) = s.get("critical_temp").and_then(number) {
                cfg.safety.critical_temp = v;
            }
            if let Some(v) = s.get("max_safe_temp").and_then(number) {
                cfg.safety.max_safe_temp = v;
            }
            if let Some(v) = s.get("stall_rpm").and_then(|x| x.as_integer()) {
                cfg.safety.stall_rpm = v as u16;
            }
        }
        if let Some(fan) = tab.get("fan").and_then(|x| x.as_table()) {
            if let Some(v) = fan.get("ramp_down_percent_per_second").and_then(number) {
                if v.is_finite() && (0.0..=300.0).contains(&v) {
                    // Old files accepted arbitrary precision. Migrate positive rates
                    // to the nearest hundredth, never to the zero/unlimited sentinel.
                    cfg.ramp_down_percent_per_second = if v == 0.0 { 0.0 }
                        else { ((v * 100.0).round() / 100.0).max(0.01) };
                }
            }
            if let Some(v) = fan.get("unify").and_then(|x| x.as_bool()) {
                cfg.unify_fans = v;
            }
            for (key, dst) in [("cpu", &mut cfg.cpu), ("gpu", &mut cfg.gpu)] {
                if let Some(table) = fan.get(key).and_then(|x| x.as_table()) {
                    if let Some(v) = table.get("function").and_then(|x| x.as_str()) {
                        dst.function = v.to_string();
                    }
                    let bound = |name: &str, default| match table.get(name) {
                        Some(value) => value
                            .as_float()
                            .or_else(|| value.as_integer().map(|v| v as f64)),
                        None => Some(default),
                    };
                    match bound("min_duty", dst.min_duty).zip(bound("max_duty", dst.max_duty)) {
                        Some((min, max)) if valid_duty_bounds(min, max) => {
                            dst.min_duty = min;
                            dst.max_duty = max;
                        }
                        _ => eprintln!(
                            "warn: invalid fan.{key} duty bounds (min_duty={:?}, max_duty={:?}); \
                                 expected finite 0 <= min_duty <= max_duty <= 100; \
                                 keeping defaults [{}, {}]",
                            table.get("min_duty"),
                            table.get("max_duty"),
                            dst.min_duty,
                            dst.max_duty
                        ),
                    }
                }
            }
        }
        if let Some(v) = tab
            .get("ec")
            .and_then(|x| x.as_table())
            .and_then(|t| t.get("driver"))
            .and_then(|x| x.as_str())
        {
            cfg.ec_driver = v.to_string();
        }
        if let Some(v) = tab
            .get("control")
            .and_then(|x| x.get("mode"))
            .and_then(|x| x.as_str())
        {
            cfg.start_in_curve = match v {
                "curve" => true,
                "auto" => false,
                _ => cfg.start_in_curve,
            };
        }
        if let Some(v) = tab
            .get("on_exit")
            .and_then(|x| x.as_table())
            .and_then(|t| t.get("policy"))
            .and_then(|x| x.as_str())
        {
            cfg.exit_policy = match v {
                "auto" => ExitPolicy::Auto,
                "max_fans" => ExitPolicy::MaxFans,
                "keep" => ExitPolicy::Keep,
                other => {
                    eprintln!("warn: unknown on_exit.policy '{other}'; keeping default");
                    cfg.exit_policy
                }
            };
        }
    }

    cfg
}

/// Serialize all effective base values, retaining unrelated TOML keys where possible.
pub fn save(path: &Path, cfg: &Config) -> io::Result<()> {
    save_inner(path, cfg).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot save settings to '{}': {e}", path.display()),
        )
    })
}

fn save_inner(path: &Path, cfg: &Config) -> io::Result<()> {
    save_inner_with_verifier(path, cfg, || verify_saved(path, cfg))
}

fn save_inner_with_verifier<F>(path: &Path, cfg: &Config, verify: F) -> io::Result<()>
where
    F: FnOnce() -> io::Result<()>,
{
    if !valid_ramp_rate(cfg.ramp_down_percent_per_second)
        || !valid_duty_bounds(cfg.cpu.min_duty, cfg.cpu.max_duty)
        || !valid_duty_bounds(cfg.gpu.min_duty, cfg.gpu.max_duty)
        || !cfg.safety.critical_temp.is_finite()
        || !cfg.safety.max_safe_temp.is_finite()
        || cfg.poll_interval_ms < 100
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid ramp, duty bounds, safety temperature or polling interval",
        ));
    }
    validate_expression(&cfg.cpu.function)?;
    validate_expression(&cfg.gpu.function)?;
    let mut document = match std::fs::read_to_string(path) {
        Ok(text) => text
            .parse::<toml::Value>()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => toml::Value::Table(Default::default()),
        Err(e) => return Err(e),
    };
    fn put(table: &mut toml::Value, keys: &[&str], value: toml::Value) -> io::Result<()> {
        let current = table.as_table_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "config section is not a table")
        })?;
        if keys.len() == 1 {
            current.insert(keys[0].into(), value);
            Ok(())
        } else {
            put(
                current
                    .entry(keys[0])
                    .or_insert_with(|| toml::Value::Table(Default::default())),
                &keys[1..],
                value,
            )
        }
    }
    put(
        &mut document,
        &["poll_interval_ms"],
        toml::Value::Integer(cfg.poll_interval_ms.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "poll interval is too large")
        })?),
    )?;
    put(&mut document, &["fan", "unify"], cfg.unify_fans.into())?;
    // The former exponential time constant is not the same unit as a linear rate.
    // Do not preserve it as an apparently active setting alongside the new control.
    document.get_mut("fan").and_then(toml::Value::as_table_mut)
        .expect("put established the fan table")
        .remove("ramp_down_seconds");
    put(
        &mut document,
        &["fan", "ramp_down_percent_per_second"],
        cfg.ramp_down_percent_per_second.into(),
    )?;
    put(
        &mut document,
        &["control", "mode"],
        (if cfg.start_in_curve { "curve" } else { "auto" }).into(),
    )?;
    for (name, curve) in [("cpu", &cfg.cpu), ("gpu", &cfg.gpu)] {
        put(
            &mut document,
            &["fan", name, "function"],
            curve.function.clone().into(),
        )?;
        put(
            &mut document,
            &["fan", name, "min_duty"],
            curve.min_duty.into(),
        )?;
        put(
            &mut document,
            &["fan", name, "max_duty"],
            curve.max_duty.into(),
        )?;
    }
    put(
        &mut document,
        &["safety", "critical_temp"],
        cfg.safety.critical_temp.into(),
    )?;
    put(
        &mut document,
        &["safety", "max_safe_temp"],
        cfg.safety.max_safe_temp.into(),
    )?;
    put(
        &mut document,
        &["safety", "stall_rpm"],
        i64::from(cfg.safety.stall_rpm).into(),
    )?;
    put(
        &mut document,
        &["ec", "driver"],
        cfg.ec_driver.clone().into(),
    )?;
    put(
        &mut document,
        &["on_exit", "policy"],
        match cfg.exit_policy {
            ExitPolicy::Auto => "auto",
            ExitPolicy::MaxFans => "max_fans",
            ExitPolicy::Keep => "keep",
        }
        .into(),
    )?;
    let text = toml::to_string_pretty(&document).map_err(io::Error::other)?;
    atomic_write(path, text.as_bytes())?;
    verify().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "post-replacement verification failed; outcome is uncertain; destination may already have changed: {e}"
            ),
        )
    })
}

#[cfg(test)]
pub fn save_with_verification_seam<F>(
    path: &Path,
    cfg: &Config,
    verify: F,
) -> io::Result<()>
where
    F: FnOnce() -> io::Result<()>,
{
    save_inner_with_verifier(path, cfg, verify)
}

fn verify_saved(path: &Path, expected: &Config) -> io::Result<()> {
    if load_checked(path)? != *expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "saved config '{}' does not match active settings",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, ReplaceFileW, MOVEFILE_WRITE_THROUGH,
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "config has no file name"))?
        .to_string_lossy();
    let temp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let destination = wide(path);
        let source = wide(&temp);
        let ok = unsafe {
            if path.exists() {
                ReplaceFileW(
                    destination.as_ptr(),
                    source.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            } else {
                MoveFileExW(
                    source.as_ptr(),
                    destination.as_ptr(),
                    MOVEFILE_WRITE_THROUGH,
                )
            }
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })();
    if result.is_err() {
        if let Err(cleanup) = std::fs::remove_file(&temp) {
            return Err(io::Error::other(format!(
                "{}; cannot remove temporary file '{}': {cleanup}",
                result.unwrap_err(),
                temp.display()
            )));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluation_error_fails_safe_above_configured_maximum() {
        for function in ["unknown_variable", "(", "1 / 0"] {
            let curve = FanCurve {
                function: function.into(),
                min_duty: 25.0,
                max_duty: 75.0,
            };
            assert_eq!(eval(&curve, 80.0), 100.0, "function: {function}");
        }
    }

    #[test]
    fn nonnumeric_results_fail_safe_above_configured_maximum() {
        for function in ["true", "\"cool\"", "(1, 2)", ""] {
            let curve = FanCurve {
                function: function.into(),
                min_duty: 25.0,
                max_duty: 75.0,
            };
            assert_eq!(eval(&curve, 80.0), 100.0, "function: {function:?}");
        }
    }

    #[test]
    fn nonfinite_results_fail_safe_above_configured_maximum() {
        for function in ["0.0 / 0.0", "1.0 / 0.0", "-1.0 / 0.0"] {
            let curve = FanCurve {
                function: function.into(),
                min_duty: 25.0,
                max_duty: 75.0,
            };
            assert_eq!(eval(&curve, 80.0), 100.0, "function: {function}");
        }
    }

    #[test]
    fn invalid_direct_bounds_fail_safe_without_panicking() {
        for (min_duty, max_duty) in [
            (80.0, 25.0),
            (f64::NAN, 100.0),
            (25.0, f64::NAN),
            (f64::NEG_INFINITY, 100.0),
            (25.0, f64::INFINITY),
            (f64::INFINITY, 100.0),
            (25.0, f64::NEG_INFINITY),
            (-1.0, 100.0),
            (25.0, 101.0),
            (101.0, 102.0),
            (-2.0, -1.0),
        ] {
            let curve = FanCurve {
                function: "0".into(),
                min_duty,
                max_duty,
            };
            assert_eq!(
                eval(&curve, 80.0),
                100.0,
                "bounds: [{min_duty}, {max_duty}]"
            );
        }
    }

    fn load_fixture(text: &str) -> Config {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
        text.parse::<toml::Value>()
            .expect("fixture must be valid TOML");
        let path = std::env::temp_dir().join(format!(
            "paveconel-config-{}-{}.toml",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, text).expect("write isolated config fixture");
        let cfg = load(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_file(&path).expect("remove isolated config fixture");
        cfg
    }

    #[test]
    fn invalid_loaded_bounds_preserve_safe_defaults() {
        for fan in ["cpu", "gpu"] {
            for (min, max) in [
                ("80.0", "25.0"),
                ("80", "25"),
                ("nan", "100.0"),
                ("25.0", "nan"),
                ("-inf", "100.0"),
                ("25.0", "inf"),
                ("inf", "100.0"),
                ("25.0", "-inf"),
                ("-1.0", "100.0"),
                ("-1", "100"),
                ("25.0", "101.0"),
                ("25", "101"),
                ("101.0", "102.0"),
                ("-2.0", "-1.0"),
                ("\"invalid\"", "60.0"),
                ("30.0", "false"),
                ("[]", "60.0"),
                ("30.0", "{}"),
            ] {
                let cfg = load_fixture(&format!(
                    "[fan.{fan}]\nfunction = \"60\"\nmin_duty = {min}\nmax_duty = {max}\n"
                ));
                let curve = if fan == "cpu" { cfg.cpu } else { cfg.gpu };
                let defaults = Config::default();
                let default_curve = if fan == "cpu" {
                    defaults.cpu
                } else {
                    defaults.gpu
                };
                assert_eq!(curve.function, "60");
                assert_eq!(
                    (curve.min_duty, curve.max_duty),
                    (default_curve.min_duty, default_curve.max_duty),
                    "fan.{fan} bounds: [{min}, {max}]"
                );
            }
        }
    }

    #[test]
    fn integer_loaded_bounds_are_valid_numeric_values() {
        for fan in ["cpu", "gpu"] {
            let cfg = load_fixture(&format!("[fan.{fan}]\nmin_duty = 40\nmax_duty = 80\n"));
            let curve = if fan == "cpu" { cfg.cpu } else { cfg.gpu };
            assert_eq!((curve.min_duty, curve.max_duty), (40.0, 80.0));
        }
    }

    #[test]
    fn valid_loaded_bounds_preserve_numeric_limits() {
        for fan in ["cpu", "gpu"] {
            for (bounds, expected) in [
                ("min_duty = 0.0\nmax_duty = 100.0", (0.0, 100.0)),
                ("min_duty = 0\nmax_duty = 0", (0.0, 0.0)),
                ("min_duty = 100\nmax_duty = 100", (100.0, 100.0)),
                ("min_duty = 40\nmax_duty = 80.5", (40.0, 80.5)),
                ("min_duty = 25.5\nmax_duty = 90.25", (25.5, 90.25)),
                ("min_duty = 40.0", (40.0, 100.0)),
                ("max_duty = 80.0", (25.0, 80.0)),
                ("", (25.0, 100.0)),
            ] {
                let cfg = load_fixture(&format!("[fan.{fan}]\nfunction = \"T / 2\"\n{bounds}\n"));
                let curve = if fan == "cpu" { cfg.cpu } else { cfg.gpu };
                assert_eq!((curve.min_duty, curve.max_duty), expected, "{bounds}");
                assert_eq!(curve.function, "T / 2");
            }
        }
    }

    #[test]
    fn invalid_partial_loaded_bounds_preserve_both_defaults() {
        for fan in ["cpu", "gpu"] {
            for bounds in [
                "min_duty = 101.0",
                "max_duty = 20.0",
                "min_duty = nan",
                "max_duty = inf",
                "min_duty = false",
                "max_duty = \"invalid\"",
            ] {
                let cfg = load_fixture(&format!("[fan.{fan}]\n{bounds}\n"));
                let curve = if fan == "cpu" { cfg.cpu } else { cfg.gpu };
                assert_eq!(
                    (curve.min_duty, curve.max_duty),
                    (25.0, 100.0),
                    "fan.{fan}: {bounds}"
                );
            }
        }
    }

    #[test]
    fn finite_numeric_results_still_clamp_normally() {
        for (function, min_duty, max_duty, expected) in [
            ("0", 25.0, 75.0, 25.0),
            ("-100.0", 25.0, 75.0, 25.0),
            ("42", 25.0, 75.0, 42.0),
            ("42.5", 25.0, 75.0, 42.5),
            ("T / 2", 25.0, 75.0, 40.0),
            ("200", 25.0, 75.0, 75.0),
            ("0", 0.0, 100.0, 0.0),
            ("200", 0.0, 100.0, 100.0),
            ("80", 0.0, 0.0, 0.0),
            ("0", 100.0, 100.0, 100.0),
            ("0", 40.0, 40.0, 40.0),
            ("80", 40.0, 40.0, 40.0),
        ] {
            let curve = FanCurve {
                function: function.into(),
                min_duty,
                max_duty,
            };
            assert_eq!(eval(&curve, 80.0), expected, "function: {function}");
        }
    }

    #[test]
    fn saved_readback_must_match_every_effective_value() {
        let path = std::env::temp_dir().join(format!(
            "paveconel-verified-save-{}.toml",
            std::process::id()
        ));
        let cfg = Config::default();
        save(&path, &cfg).unwrap();
        for field in 0..15 {
            let mut expected = cfg.clone();
            match field {
                0 => expected.start_in_curve = false,
                1 => expected.unify_fans = false,
                2 => expected.ramp_down_percent_per_second = 9.5,
                3 => expected.cpu.function = "T".into(),
                4 => expected.gpu.function = "T / 2".into(),
                5 => expected.cpu.min_duty = 20.0,
                6 => expected.cpu.max_duty = 90.0,
                7 => expected.gpu.min_duty = 20.0,
                8 => expected.gpu.max_duty = 90.0,
                9 => expected.safety.critical_temp = 88.0,
                10 => expected.safety.max_safe_temp = 98.0,
                11 => expected.safety.stall_rpm = 800,
                12 => expected.poll_interval_ms = 2500,
                13 => expected.ec_driver = "different-driver".into(),
                14 => expected.exit_policy = ExitPolicy::Keep,
                _ => unreachable!(),
            }
            assert!(
                verify_saved(&path, &expected).is_err(),
                "mismatch ignored at {field}"
            );
        }
        verify_saved(&path, &cfg).unwrap();
        std::fs::write(&path, "[fan\n").unwrap();
        assert!(verify_saved(&path, &cfg).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(verify_saved(&path, &cfg).is_err());
    }

    #[test]
    fn checked_loader_never_reports_defaults_for_malformed_or_missing_destination() {
        let path = std::env::temp_dir().join(format!(
            "paveconel-checked-loader-{}.toml",
            std::process::id()
        ));
        std::fs::write(&path, "[fan\n").unwrap();
        let error = load_checked(&path).unwrap_err();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            load_checked(&path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn live_control_settings_load_from_toml() {
        let cfg = load_fixture("[fan]\nramp_down_percent_per_second = 37.5\n[control]\nmode = \"auto\"\n");
        assert!(format!("{cfg:?}").contains("ramp_down_percent_per_second: 37.5"));
        assert!(format!("{cfg:?}").contains("start_in_curve: false"));
        let defaults = format!("{:?}", Config::default());
        assert!(defaults.contains("ramp_down_percent_per_second: 0.0"));
        assert!(defaults.contains("start_in_curve: true"));
    }

    #[test]
    fn explicit_rate_setting_takes_precedence_over_legacy_seconds() {
        let cfg = load_fixture(
            "[fan]\nramp_down_seconds = 40.0\nramp_down_percent_per_second = 12.5\n",
        );
        assert_eq!(cfg.ramp_down_percent_per_second, 12.5);
    }

    #[test]
    fn hundredth_rate_contract_preserves_small_rates_and_bounds_cycles() {
        for rate in [0.0, 0.01, 0.02, 0.07, 0.29, 0.25, 0.5, 1.2, 1.25, 49.75, 50.0, 300.0] {
            assert!(valid_ramp_rate(rate));
        }
        for rate in [0.001, 0.009, 0.011, 12.345, 299.999] {
            assert!(!valid_ramp_rate(rate), "off-grid rate {rate}");
        }
        for (old, expected) in [("1.2", 1.2), ("0.01", 0.01), ("0.001", 0.01), ("12.345", 12.35)] {
            let cfg = load_fixture(&format!("[fan]\nramp_down_percent_per_second = {old}\n"));
            assert_eq!(cfg.ramp_down_percent_per_second, expected);
        }
    }

    #[test]
    fn loaded_rates_accept_finite_boundaries_and_ignore_invalid_values() {
        for (value, expected) in [("0", 0.0), ("0.5", 0.5), ("300", 300.0), ("12.5", 12.5)] {
            let cfg = load_fixture(&format!("[fan]\nramp_down_percent_per_second = {value}\n"));
            assert_eq!(cfg.ramp_down_percent_per_second, expected, "{value}");
        }
        for value in ["nan", "inf", "-inf", "-0.1", "300.001", "false", "\"12\""] {
            let cfg = load_fixture(&format!(
                "[fan]\nramp_down_seconds = 40.0\nramp_down_percent_per_second = {value}\n"
            ));
            assert_eq!(cfg.ramp_down_percent_per_second, 0.0,
                "invalid rate {value} must not fall back to the legacy time constant");
        }
    }

    #[test]
    fn save_removes_obsolete_seconds_without_reinterpreting_the_old_value() {
        let path = std::env::temp_dir().join(format!(
            "paveconel-rate-migration-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "[fan]\nramp_down_seconds = 40.0\ncustom_key = \"preserve\"\n",
        ).unwrap();
        let mut cfg = load_checked(&path).unwrap();
        assert_eq!(cfg.ramp_down_percent_per_second, 0.0,
            "an exponential time constant has no identical numeric linear rate");
        cfg.ramp_down_percent_per_second = 12.5;
        save(&path, &cfg).unwrap();
        let reloaded = load_checked(&path).unwrap();
        let document = std::fs::read_to_string(&path).unwrap().parse::<toml::Value>().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(document["fan"].get("ramp_down_seconds").is_none(),
            "SAVE must remove the obsolete setting, not retain a misleading second control");
        assert_eq!(document["fan"]["custom_key"].as_str(), Some("preserve"));
        assert_eq!(document["fan"]["ramp_down_percent_per_second"].as_float(), Some(12.5));
        assert_eq!(reloaded, cfg);
    }

    #[test]
    fn integer_safety_temperatures_survive_save_and_checked_reload() {
        let path = std::env::temp_dir().join(format!(
            "paveconel-integer-safety-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "[safety]\ncritical_temp = 87\nmax_safe_temp = 97\n",
        )
        .unwrap();
        let loaded = load_checked(&path).unwrap();
        assert_eq!(
            (loaded.safety.critical_temp, loaded.safety.max_safe_temp),
            (87.0, 97.0)
        );
        save(&path, &loaded).unwrap();
        let reloaded = load_checked(&path).unwrap();
        assert_eq!(
            (reloaded.safety.critical_temp, reloaded.safety.max_safe_temp),
            (87.0, 97.0)
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn post_replace_verification_failure_reports_uncertain_destination() {
        let path = std::env::temp_dir().join(format!(
            "paveconel-post-replace-verification-{}.toml",
            std::process::id()
        ));
        let error = save_with_verification_seam(&path, &Config::default(), || {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "forced verification failure",
            ))
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("outcome is uncertain"), "{error}");
        assert!(
            error.contains("destination may already have changed"),
            "{error}"
        );
        assert!(load_checked(&path).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fans_are_unified_by_default() {
        assert!(Config::default().unify_fans);
        let missing = std::env::temp_dir().join("paveconel-missing-default-config.toml");
        assert!(load(&missing).unify_fans);
    }
}

fn valid_duty_bounds(min: f64, max: f64) -> bool {
    min.is_finite() && max.is_finite() && 0.0 <= min && min <= max && max <= 100.0
}

fn number(v: &toml::Value) -> Option<f64> {
    v.as_float().or_else(|| v.as_integer().map(|n| n as f64))
}

pub fn valid_ramp_rate(rate: f64) -> bool {
    rate.is_finite() && (0.0..=300.0).contains(&rate) && rate == (rate * 100.0).round() / 100.0
}

pub const MAX_CURVE_BYTES: usize = 1024;

/// Check syntax and finite numeric output over the supported sensor range before edits.
/// Runtime evaluation remains fail-safe for inputs outside these validation samples.
pub fn validate_expression(expression: &str) -> io::Result<()> {
    let invalid = |reason: String| io::Error::new(io::ErrorKind::InvalidInput, reason);
    if expression.trim().is_empty() {
        return Err(invalid("empty curve".into()));
    }
    if expression.len() > MAX_CURVE_BYTES || expression.chars().any(char::is_control) {
        return Err(invalid(
            "curve is too long or contains control characters".into(),
        ));
    }
    let node = evalexpr::build_operator_tree(expression)
        .map_err(|e| invalid(format!("invalid curve: {e}")))?;
    if node.iter_write_variable_identifiers().next().is_some() {
        return Err(invalid("curve assignments are not allowed".into()));
    }
    let mut context = HashMapContext::new();
    for temperature in 0..=115 {
        context
            .set_value("T".into(), Value::Float(temperature as f64))
            .map_err(|e| invalid(e.to_string()))?;
        let result = node
            .eval_with_context(&context)
            .map_err(|e| invalid(format!("invalid curve at T={temperature}: {e}")))?;
        match result {
            Value::Float(v) if v.is_finite() => (),
            Value::Int(_) => (),
            _ => {
                return Err(invalid(format!(
                    "curve must return a finite number at T={temperature}"
                )))
            }
        }
    }
    Ok(())
}

/// Evaluate `curve.function` at temperature `t`, clamped to valid duty bounds.
/// Invalid bounds or evaluation results force 100%, even above the configured maximum.
pub fn eval(curve: &FanCurve, t: f64) -> f64 {
    if !valid_duty_bounds(curve.min_duty, curve.max_duty) {
        eprintln!(
            "warn: invalid curve duty bounds [{}, {}]; forcing 100%",
            curve.min_duty, curve.max_duty
        );
        return 100.0;
    }
    let mut ctx = HashMapContext::new();
    let _ = ctx.set_value("T".into(), Value::Float(t));
    let result: EvalexprResult<Value> = evalexpr::eval_with_context(&curve.function, &ctx);
    let duty = match result {
        Ok(Value::Float(v)) => v,
        Ok(Value::Int(v)) => v as f64,
        Ok(_) => {
            eprintln!("warn: curve function returned a nonnumeric value; forcing 100%");
            return 100.0;
        }
        Err(e) => {
            eprintln!("warn: curve function error: {e}");
            return 100.0;
        }
    };
    if !duty.is_finite() {
        eprintln!("warn: curve function returned a nonfinite value ({duty}); forcing 100%");
        return 100.0;
    }
    duty.clamp(curve.min_duty, curve.max_duty)
}
