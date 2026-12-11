//! Shared state between the UI and the control loop.
#![allow(dead_code)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::control::Telemetry;

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "paveconel-settings-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn stale_queued_save_never_invokes_writer_or_replaces_file() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;
        let path = scratch("stale-queued.toml");
        std::fs::write(&path, "original").unwrap();
        let shared = Arc::new(Shared::from_config(&crate::config::Config::default(), path.clone()));
        let revision = shared.versioned_settings().0;
        let (entered_tx, entered_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let s = shared.clone();
        let first = std::thread::spawn(move || s.save_settings_with(|_, _| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        shared.set_mode(Mode::Auto);
        let s = shared.clone();
        let second = std::thread::spawn(move || s.save_settings_impl(Some(revision), |_, _| panic!("stale save entered writer")));
        release_tx.send(()).unwrap();
        assert!(first.join().unwrap().is_err());
        assert_eq!(second.join().unwrap().unwrap_err().to_string(), "stale settings revision; nothing saved");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn every_accepted_setter_advances_revision_even_for_no_op_and_parallel_updates() {
        use std::sync::Arc;
        let shared = Arc::new(Shared::new("T".into(), "T".into(), true));
        let mut rev = shared.versioned_settings().0;
        shared.set_mode(Mode::Curve);
        shared.set_curves("T".into(), "T".into());
        shared.set_curve_cpu("T".into());
        shared.set_curve_gpu("T".into());
        shared.set_unify(true);
        shared.set_ramp_down_percent_per_second(0.0).unwrap();
        assert_eq!(shared.versioned_settings().0, rev + 6);
        rev += 6;
        assert!(shared.set_ramp_down_percent_per_second(f64::NAN).is_err());
        assert_eq!(shared.versioned_settings().0, rev);
        let workers: Vec<_> = (0..8).map(|_| {
            let s = shared.clone();
            std::thread::spawn(move || for _ in 0..100 { s.set_unify(true); })
        }).collect();
        for worker in workers { worker.join().unwrap(); }
        assert_eq!(shared.versioned_settings().0, rev + 800);
    }

    #[test]
    fn write_error_still_reports_concurrent_change() {
        let shared = Shared::from_config(&crate::config::Config::default(), scratch("write-error.toml"));
        let revision = shared.versioned_settings().0;
        let error = shared.save_settings_impl(Some(revision), |_, _| {
            shared.set_unify(false);
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "fixture denied"))
        }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("active settings changed during write"));
        assert!(error.to_string().contains("fixture denied"));
    }

    #[test]
    fn conditional_save_reports_aba_after_real_disk_write() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;
        let path = scratch("conditional-aba.toml");
        let shared = Arc::new(Shared::from_config(&crate::config::Config::default(), path.clone()));
        let revision = shared.versioned_settings().0;
        let (entered_tx, entered_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let s = shared.clone();
        let worker = std::thread::spawn(move || s.save_settings_impl(Some(revision), |path, cfg| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            crate::config::save(path, cfg)
        }));
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        shared.set_mode(Mode::Auto);
        shared.set_mode(Mode::Curve);
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap_err().to_string(), "snapshot saved, active settings changed; save again");
        assert!(path.exists());
        assert_eq!(crate::config::load_checked(&path).unwrap().start_in_curve, true);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_detects_aba_during_persistence() {
        let shared = Shared::from_config(&crate::config::Config::default(), scratch("aba.toml"));
        let result = shared.save_settings_with(|_, _| {
            shared.set_mode(Mode::Auto);
            shared.set_mode(Mode::Curve);
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "snapshot saved, active settings changed; save again");
    }

    #[test]
    fn blocked_save_releases_settings_lock_and_reports_snapshot_change() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let root = scratch("blocked-save");
        std::fs::create_dir(&root).unwrap();
        let shared = Arc::new(Shared::from_config(
            &crate::config::Config::default(),
            root.join("settings.toml"),
        ));
        let (entered_tx, entered_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let worker_shared = shared.clone();
        let worker = std::thread::spawn(move || {
            worker_shared.save_settings_with(|_, _| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("save callback did not block");
        assert_eq!(shared.runtime_settings().mode, Mode::Curve);
        shared.set_mode(Mode::Auto);
        shared.set_curves("T".into(), "T * 2".into());
        release_tx.send(()).unwrap();
        let error = worker.join().unwrap().unwrap_err().to_string();
        assert_eq!(error, "snapshot saved, active settings changed; save again");
        assert_eq!(shared.mode(), Mode::Auto);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn successive_saves_serialize_without_holding_settings_lock() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let root = scratch("save-serialization");
        std::fs::create_dir(&root).unwrap();
        let shared = Arc::new(Shared::from_config(
            &crate::config::Config::default(),
            root.join("settings.toml"),
        ));
        let (first_started_tx, first_started_rx) = mpsc::sync_channel(0);
        let (first_entered_tx, first_entered_rx) = mpsc::sync_channel(0);
        let (first_release_tx, first_release_rx) = mpsc::sync_channel(0);
        let (second_started_tx, second_started_rx) = mpsc::sync_channel(0);
        let (second_entered_tx, second_entered_rx) = mpsc::sync_channel(0);
        let first_shared = shared.clone();
        let first = std::thread::spawn(move || {
            first_started_tx.send(()).unwrap();
            first_shared.save_settings_with(|_, _| {
                first_entered_tx.send(()).unwrap();
                first_release_rx.recv().unwrap();
                Ok(())
            })
        });
        first_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first save did not start");
        first_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first save did not enter");
        let second_shared = shared.clone();
        let second = std::thread::spawn(move || {
            second_started_tx.send(()).unwrap();
            second_shared.save_settings_with(|_, _| {
                second_entered_tx.send(()).unwrap();
                Ok(())
            })
        });
        second_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second save did not start");
        assert!(
            second_entered_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "second save bypassed persistence mutex"
        );
        first_release_tx.send(()).unwrap();
        second_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second save did not enter after first completed");
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_restarts_with_active_settings_and_preserves_base_config() {
        let path = scratch("restart.toml");
        std::fs::write(&path, "poll_interval_ms = 2345\n[fan]\nunify = true\n[fan.cpu]\nfunction = \"T\"\nmin_duty = 33\nmax_duty = 88\n[fan.gpu]\nfunction = \"T * 0.5\"\nmin_duty = 22\nmax_duty = 77\n[safety]\ncritical_temp = 89.0\nmax_safe_temp = 99.0\nstall_rpm = 801\n[ec]\ndriver = \"fixture-driver\"\n[on_exit]\npolicy = \"keep\"\n[extra]\nmarker = \"keep me\"\n").unwrap();
        let base = crate::config::load(&path);
        let shared = Shared::from_config(&base, path.clone());
        shared.set_mode(Mode::Auto);
        shared.set_unify(false);
        shared.set_curves("if(T > 50, 75, 25)".into(), "T / 2".into());
        shared.set_ramp_down_percent_per_second(21.25).unwrap();
        shared.save_settings().unwrap();
        let loaded = crate::config::load(&path);
        let restarted = Shared::from_config(&loaded, path.clone());
        assert_eq!(restarted.runtime_settings(), shared.runtime_settings());
        assert_eq!(loaded.poll_interval_ms, 2345);
        assert_eq!(
            (
                loaded.cpu.min_duty,
                loaded.cpu.max_duty,
                loaded.gpu.min_duty,
                loaded.gpu.max_duty
            ),
            (33.0, 88.0, 22.0, 77.0)
        );
        assert_eq!(
            (
                loaded.safety.critical_temp,
                loaded.safety.max_safe_temp,
                loaded.safety.stall_rpm
            ),
            (89.0, 99.0, 801)
        );
        assert_eq!(loaded.ec_driver, "fixture-driver");
        assert_eq!(loaded.exit_policy, crate::config::ExitPolicy::Keep);
        let text = std::fs::read_to_string(&path).unwrap();
        let value: toml::Value = text.parse().unwrap();
        assert_eq!(value["extra"]["marker"].as_str(), Some("keep me"));
        assert!(!text.contains("telemetry"));
        // A second save exercises Windows replacement, not rename-to-absent only.
        shared.set_mode(Mode::Curve);
        shared.set_unify(true);
        shared.set_ramp_down_percent_per_second(0.0).unwrap();
        shared.save_settings().unwrap();
        let loaded = crate::config::load(&path);
        assert_eq!(
            Shared::from_config(&loaded, path.clone()).runtime_settings(),
            shared.runtime_settings()
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_failures_preserve_existing_destination_and_active_settings() {
        let root = scratch("failures");
        std::fs::create_dir(&root).unwrap();
        let original = "# original fixture\n[fan]\nunify = false\n";
        for name in [
            "directory",
            "malformed",
            "readonly",
            "locked",
            "missing-parent",
            "wrong-table",
        ] {
            let path = if name == "missing-parent" {
                root.join("absent").join("settings.toml")
            } else {
                root.join(name)
            };
            if name == "directory" {
                std::fs::create_dir(&path).unwrap();
            } else if name != "missing-parent" {
                std::fs::write(
                    &path,
                    match name {
                        "malformed" => "[fan\n",
                        "wrong-table" => "fan = 42\n",
                        _ => original,
                    },
                )
                .unwrap();
            }
            let shared = Shared::from_config(&crate::config::Config::default(), path.clone());
            shared.set_mode(Mode::Auto);
            shared.set_ramp_down_percent_per_second(42.0).unwrap();
            let before = shared.runtime_settings();
            let existing = std::fs::read(&path).ok();
            let mut permissions = if name == "readonly" {
                Some(std::fs::metadata(&path).unwrap().permissions())
            } else {
                None
            };
            if let Some(p) = permissions.as_mut() {
                p.set_readonly(true);
                std::fs::set_permissions(&path, p.clone()).unwrap();
            }
            use std::os::windows::fs::OpenOptionsExt;
            let held = if name == "locked" {
                Some(
                    std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(1)
                        .open(&path)
                        .unwrap(),
                )
            } else {
                None
            };
            let result = shared.save_settings();
            drop(held);
            if let Some(mut p) = permissions {
                p.set_readonly(false);
                std::fs::set_permissions(&path, p).unwrap();
            }
            let error = result.expect_err(name).to_string();
            assert!(
                error.contains(path.to_str().unwrap()),
                "missing path for {name}: {error}"
            );
            assert_eq!(shared.runtime_settings(), before);
            assert_eq!(std::fs::read(&path).ok(), existing);
            assert!(std::fs::read_dir(&root).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_refuses_destination_junction_without_repairing_it() {
        let root = scratch("junction");
        std::fs::create_dir(&root).unwrap();
        let target = root.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("marker"), "unchanged").unwrap();
        let path = root.join("settings.toml");
        let status = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&path)
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success(), "scratch junction creation failed");
        let shared = Shared::from_config(&crate::config::Config::default(), path.clone());
        assert!(shared.save_settings().is_err());
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(target.join("marker")).unwrap(),
            "unchanged"
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_settings_never_replace_existing_config() {
        let path = scratch("invalid.toml");
        for invalid in 0..6 {
            let original = "# leave intact\n[extra]\nvalue = 42\n";
            std::fs::write(&path, original).unwrap();
            let mut cfg = crate::config::Config::default();
            match invalid {
                0 => cfg.ramp_down_percent_per_second = f64::NAN,
                1 => cfg.ramp_down_percent_per_second = 301.0,
                2 => cfg.cpu.min_duty = 101.0,
                3 => cfg.safety.critical_temp = f64::INFINITY,
                4 => cfg.cpu.function = "1.0 / 0.0".into(),
                5 => cfg.gpu.function = "(".into(),
                _ => unreachable!(),
            }
            let error = crate::config::save(&path, &cfg).expect_err("invalid settings were saved");
            assert!(error.to_string().contains(path.to_str().unwrap()));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn runtime_settings_restore_startup_config() {
        let mut cfg = crate::config::Config::default();
        cfg.start_in_curve = false;
        cfg.unify_fans = false;
        cfg.cpu.function = "T / 2".into();
        cfg.gpu.function = "T / 3".into();
        cfg.ramp_down_percent_per_second = 18.5;
        let shared = Shared::from_config(&cfg, std::env::temp_dir().join("unused.toml"));
        let settings = shared.runtime_settings();
        assert_eq!(settings.mode, Mode::Auto);
        assert_eq!(
            (settings.curve_cpu.as_str(), settings.curve_gpu.as_str()),
            ("T / 2", "T / 3")
        );
        assert!(!settings.unify);
        assert_eq!(settings.ramp_down_percent_per_second, 18.5);
        shared.set_mode(Mode::Curve);
        shared.set_unify(true);
        shared.set_curves("T".into(), "T * 2".into());
        shared.set_ramp_down_percent_per_second(24.0).unwrap();
        let settings = shared.runtime_settings();
        assert_eq!(settings.mode, Mode::Curve);
        assert!(settings.unify);
        assert_eq!(
            (settings.curve_cpu.as_str(), settings.curve_gpu.as_str()),
            ("T", "T * 2")
        );
        assert_eq!(settings.ramp_down_percent_per_second, 24.0);
    }
}

/// Which controller owns the fans.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Hand control back to the EC (its own automatic control).
    Auto = 0,
    /// paveconel drives the fans from the configured curve.
    Curve = 1,
}

impl Mode {
    pub fn from_u8(v: u8) -> Mode {
        if v == Mode::Curve as u8 {
            Mode::Curve
        } else {
            Mode::Auto
        }
    }
}

/// State shared between the UI thread and the control-loop thread.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeSettings {
    pub mode: Mode,
    pub curve_cpu: String,
    pub curve_gpu: String,
    pub unify: bool,
    pub ramp_down_percent_per_second: f64,
}

struct VersionedSettings {
    values: RuntimeSettings,
    revision: u64,
}

impl VersionedSettings {
    fn mutate(&mut self, f: impl FnOnce(&mut RuntimeSettings)) {
        self.revision = self.revision.checked_add(1).expect("settings revision exhausted");
        f(&mut self.values);
    }
}

impl std::ops::Deref for VersionedSettings {
    type Target = RuntimeSettings;
    fn deref(&self) -> &Self::Target { &self.values }
}
impl std::ops::DerefMut for VersionedSettings {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.values }
}

pub struct Shared {
    pub telemetry: Mutex<Telemetry>,
    // Settings are snapshotted under this lock; persistence never holds it during I/O.
    settings: Mutex<VersionedSettings>,
    persistence: Option<(crate::config::Config, PathBuf)>,
    persistence_lock: Mutex<()>,
    pub shutdown: AtomicBool,
    pub last_error: Mutex<String>,
    /// Pending register access posted by the UI and executed by the control loop.
    pub reg_req: Mutex<Option<RegRequest>>,
    /// Result of the last register access: (register, written value, value read back).
    /// The read-back is `None` when the EC read failed.
    pub reg_resp: Mutex<Option<(u8, Option<u8>, Option<u8>)>>,

    /// A client asked for the service to stop into EC auto instead of the configured exit
    /// policy (the "Kill Service" button).
    pub exit_auto: AtomicBool,
}

/// A one-shot register access asked for by the UI.
#[derive(Clone, Copy, Debug)]
pub struct RegRequest {
    pub reg: u8,
    /// `Some(value)` writes the register before reading it back; `None` only reads.
    pub write: Option<u8>,
}

impl Shared {
    pub fn new(curve_cpu: String, curve_gpu: String, unify: bool) -> Self {
        Shared {
            telemetry: Mutex::new(Telemetry::default()),
            settings: Mutex::new(VersionedSettings { revision: 0, values: RuntimeSettings {
                mode: Mode::Curve,
                curve_cpu,
                curve_gpu,
                unify,
                ramp_down_percent_per_second: 0.0,
            }}),
            persistence: None,
            persistence_lock: Mutex::new(()),
            shutdown: AtomicBool::new(false),
            last_error: Mutex::new(String::new()),
            reg_req: Mutex::new(None),
            reg_resp: Mutex::new(None),

            exit_auto: AtomicBool::new(false),
        }
    }

    pub fn mode(&self) -> Mode {
        self.settings.lock().unwrap().mode
    }

    pub fn set_mode(&self, m: Mode) {
        self.settings.lock().unwrap().mutate(|s| s.mode = m);
    }

    pub fn from_config(cfg: &crate::config::Config, path: PathBuf) -> Self {
        let mut shared = Self::new(
            cfg.cpu.function.clone(),
            cfg.gpu.function.clone(),
            cfg.unify_fans,
        );
        {
            let settings = shared.settings.get_mut().unwrap();
            settings.mode = if cfg.start_in_curve {
                Mode::Curve
            } else {
                Mode::Auto
            };
            settings.ramp_down_percent_per_second = cfg.ramp_down_percent_per_second;
        }
        shared.persistence = Some((cfg.clone(), path));
        shared
    }

    pub fn runtime_settings(&self) -> RuntimeSettings {
        self.settings.lock().unwrap().values.clone()
    }

    /// Atomic snapshot; the revision is scoped to this controller lifetime.
    pub fn versioned_settings(&self) -> (u64, RuntimeSettings) {
        let settings = self.settings.lock().unwrap();
        (settings.revision, settings.values.clone())
    }

    /// Persist a coherent settings snapshot without holding the settings mutex during I/O.
    /// A concurrent mutation is reported after the snapshot is persisted so SAVE cannot
    /// acknowledge values that no longer match the accepted active settings.
    pub fn save_settings(&self) -> io::Result<()> {
        self.save_settings_impl(None, |path, cfg| crate::config::save(path, cfg))
    }

    pub fn save_settings_if_revision(&self, expected: u64) -> io::Result<()> {
        self.save_settings_impl(Some(expected), |path, cfg| crate::config::save(path, cfg))
    }

    fn save_settings_impl<F>(&self, expected: Option<u64>, persist: F) -> io::Result<()>
    where
        F: FnOnce(&Path, &crate::config::Config) -> io::Result<()>,
    {
        let _persistence_guard = self.persistence_lock.lock().unwrap();
        let (snapshot, cfg, path) = {
            let settings = self.settings.lock().unwrap();
            if expected.is_some_and(|expected| expected != settings.revision) {
                return Err(io::Error::other("stale settings revision; nothing saved"));
            }
            let (base, path) = self.persistence.as_ref().ok_or_else(|| {
                io::Error::other("no startup config path is bound to this controller")
            })?;
            let mut cfg = base.clone();
            cfg.start_in_curve = settings.mode == Mode::Curve;
            cfg.cpu.function = settings.curve_cpu.clone();
            cfg.gpu.function = settings.curve_gpu.clone();
            cfg.unify_fans = settings.unify;
            cfg.ramp_down_percent_per_second = settings.ramp_down_percent_per_second;
            (settings.revision, cfg, path.clone())
        };

        let result = persist(&path, &cfg);
        if self.settings.lock().unwrap().revision != snapshot {
            return match result {
                Ok(()) => Err(io::Error::other("snapshot saved, active settings changed; save again")),
                Err(error) => Err(io::Error::new(error.kind(), format!("save failed and active settings changed during write: {error}"))),
            };
        }
        result
    }

    #[cfg(test)]
    pub fn save_settings_with<F>(&self, persist: F) -> io::Result<()>
    where
        F: FnOnce(&Path, &crate::config::Config) -> io::Result<()>,
    {
        self.save_settings_impl(None, persist)
    }

    pub fn set_curves(&self, cpu: String, gpu: String) {
        let mut settings = self.settings.lock().unwrap();
        settings.mutate(|s| { s.curve_cpu = cpu; s.curve_gpu = gpu; });
    }

    pub fn set_ramp_down_percent_per_second(&self, rate: f64) -> io::Result<()> {
        if !crate::config::valid_ramp_rate(rate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ramp_down_percent_per_second must be within 0..=300 to two decimal places",
            ));
        }
        self.settings.lock().unwrap().mutate(|s| s.ramp_down_percent_per_second = rate);
        Ok(())
    }

    pub fn telemetry(&self) -> Telemetry {
        *self.telemetry.lock().unwrap()
    }

    pub fn set_telemetry(&self, t: Telemetry) {
        *self.telemetry.lock().unwrap() = t;
    }

    pub fn set_error(&self, e: impl Into<String>) {
        *self.last_error.lock().unwrap() = e.into();
    }

    pub fn error(&self) -> String {
        self.last_error.lock().unwrap().clone()
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    pub fn post_reg_request(&self, req: RegRequest) {
        *self.reg_req.lock().unwrap() = Some(req);
    }

    pub fn take_reg_request(&self) -> Option<RegRequest> {
        self.reg_req.lock().unwrap().take()
    }

    pub fn set_reg_response(&self, r: (u8, Option<u8>, Option<u8>)) {
        *self.reg_resp.lock().unwrap() = Some(r);
    }

    pub fn reg_response(&self) -> Option<(u8, Option<u8>, Option<u8>)> {
        *self.reg_resp.lock().unwrap()
    }

    pub fn curve_cpu(&self) -> String {
        self.settings.lock().unwrap().curve_cpu.clone()
    }

    pub fn set_curve_cpu(&self, f: String) {
        self.settings.lock().unwrap().mutate(|s| s.curve_cpu = f);
    }

    pub fn curve_gpu(&self) -> String {
        self.settings.lock().unwrap().curve_gpu.clone()
    }

    pub fn set_curve_gpu(&self, f: String) {
        self.settings.lock().unwrap().mutate(|s| s.curve_gpu = f);
    }

    pub fn unify(&self) -> bool {
        self.settings.lock().unwrap().unify
    }

    pub fn set_unify(&self, v: bool) {
        self.settings.lock().unwrap().mutate(|s| s.unify = v);
    }

    /// Ask for the next exit to hand the fans back to EC auto, whatever the config says.
    pub fn set_exit_auto(&self) {
        self.exit_auto.store(true, Ordering::SeqCst);
    }

    pub fn exit_as_auto(&self) -> bool {
        self.exit_auto.load(Ordering::SeqCst)
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}
