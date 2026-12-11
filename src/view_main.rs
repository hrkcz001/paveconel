//! Read-only user-session companion. Deliberately excludes the hardware/service owner.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod icons;
#[path = "view_ipc.rs"]
mod ipc;
#[path = "view_service.rs"]
mod service;
#[path = "view_startup.rs"]
mod startup;
#[path = "ui.rs"]
mod ui;

const READ_ONLY: bool = true;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RunOptions {
    hidden: bool,
    overlay: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invocation {
    Help,
    Run(RunOptions),
}

fn parse_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<Invocation, String> {
    let mut options = RunOptions::default();
    let mut help = false;
    for arg in args {
        match arg.to_str() {
            Some("--hidden") => options.hidden = true,
            Some("--overlay") => options.overlay = true,
            Some("--help" | "-h") => help = true,
            _ => return Err(format!("unrecognized argument {arg:?}")),
        }
    }
    Ok(if help { Invocation::Help } else { Invocation::Run(options) })
}

const HELP: &str = "paveconel-view - STATUS-only telemetry companion\n\n\
USAGE:\n  paveconel-view [--hidden]\n  paveconel-view --help\n\n\
--hidden  Start the tray without showing the main window.\n\
--help    Show this help without opening the service pipe.\n\n\
This companion cannot change fan settings, access registers, control services,\n\
or install anything. It does not open the EC or its driver.\n";

/// Attach only the help/error path; never allocate a new console. Preserve each
/// already-redirected stream so GUI-subsystem CLI output remains capturable.
fn attach_console() -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, SetStdHandle,
        ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let err = GetStdHandle(STD_ERROR_HANDLE);
        let valid = |handle| !std::ptr::eq(handle, std::ptr::null_mut()) && handle != INVALID_HANDLE_VALUE;
        if valid(out) && valid(err) { return None; }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 { return None; }
        let name: Vec<_> = "CONOUT$\0".encode_utf16().collect();
        let console = CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        // AttachConsole may reset standard handles: restore each inherited stream,
        // including when opening CONOUT$ fails. Never steal redirected output.
        if valid(out) { SetStdHandle(STD_OUTPUT_HANDLE, out); }
        else if console != INVALID_HANDLE_VALUE { SetStdHandle(STD_OUTPUT_HANDLE, console); }
        if valid(err) { SetStdHandle(STD_ERROR_HANDLE, err); }
        else if console != INVALID_HANDLE_VALUE { SetStdHandle(STD_ERROR_HANDLE, console); }
        if console == INVALID_HANDLE_VALUE { None }
        else { Some(std::os::windows::io::OwnedHandle::from_raw_handle(console)) }
    }
}

fn main() {
    match parse_args(std::env::args_os().skip(1)) {
        Ok(Invocation::Help) => {
            let _console = attach_console();
            print!("{HELP}");
        }
        Err(error) => {
            let _console = attach_console();
            eprintln!("warning: {error}. paveconel-view is STATUS-only; use --help.");
            std::process::exit(2);
        }
        Ok(Invocation::Run(options)) => {
            if options.overlay {
                // Parent owns the UI run-configuration seam. Until that API is
                // present, fail explicitly rather than silently ignoring this flag.
                let _console = attach_console();
                eprintln!("warning: --overlay startup is not supported by this UI build. paveconel-view is STATUS-only.");
                std::process::exit(2);
            }
            ui::run(std::sync::Arc::new(ui::AppState::new()), options.hidden)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Invocation, String> {
        parse_args(args.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn all_hardware_service_install_and_unknown_cli_arguments_are_rejected() {
        for verb in ["service", "install-service", "uninstall-service", "install-tray",
            "uninstall-tray", "dump", "read", "write", "raw", "monitor", "restore", "maxfans",
            "stop", "MODE", "REG", "status", "tray", "--unknown", "--read", "--write", "--"] {
            assert!(parse(&[verb]).is_err(), "accepted {verb}");
            assert!(parse(&["--hidden", verb]).is_err(), "accepted {verb} after flag");
            assert!(parse(&["--help", verb]).is_err(), "help bypassed rejection of {verb}");
        }
    }

    #[test]
    fn run_flags_are_explicit_and_help_never_selects_ui_startup() {
        assert_eq!(parse(&[]).unwrap(), Invocation::Run(RunOptions::default()));
        assert_eq!(parse(&["--hidden", "--overlay"]).unwrap(),
            Invocation::Run(RunOptions { hidden: true, overlay: true }));
        assert_eq!(parse(&["--overlay", "--hidden", "--overlay"]).unwrap(),
            Invocation::Run(RunOptions { hidden: true, overlay: true }));
        for args in [&["--help"][..], &["-h"], &["--hidden", "--help"]] {
            assert_eq!(parse(args).unwrap(), Invocation::Help);
        }
        assert!(READ_ONLY);
    }
}
