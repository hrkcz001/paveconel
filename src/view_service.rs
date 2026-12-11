//! Companion-only SCM status query. No service dispatch/control/installation code.
use windows_sys::Win32::Foundation::{GetLastError, ERROR_SERVICE_DOES_NOT_EXIST};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS, SERVICE_STOPPED,
};

pub const SERVICE_NAME: &str = "paveconel";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SvcState {
    NotInstalled = 0,
    Stopped = 1,
    Running = 2,
    Pending = 3,
    Failed = 4,
}

impl SvcState {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::NotInstalled,
            1 => Self::Stopped,
            2 => Self::Running,
            4 => Self::Failed,
            _ => Self::Pending,
        }
    }
}

fn state_from_status(status: &SERVICE_STATUS) -> SvcState {
    match status.dwCurrentState {
        SERVICE_RUNNING => SvcState::Running,
        SERVICE_STOPPED if status.dwWin32ExitCode != 0 || status.dwServiceSpecificExitCode != 0 => SvcState::Failed,
        SERVICE_STOPPED => SvcState::Stopped,
        _ => SvcState::Pending,
    }
}

pub fn query_state() -> SvcState { query_service(SERVICE_NAME) }

fn query_service(name: &str) -> SvcState {
    let name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
    unsafe {
        // Query rights only. This module deliberately cannot start/stop/reconfigure
        // or register a service, and never opens a hardware device.
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() { return SvcState::Pending; }
        let service = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
        if service.is_null() {
            let error = GetLastError();
            CloseServiceHandle(scm);
            return if error == ERROR_SERVICE_DOES_NOT_EXIST { SvcState::NotInstalled } else { SvcState::Pending };
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let ok = QueryServiceStatus(service, &mut status);
        CloseServiceHandle(service);
        CloseServiceHandle(scm);
        if ok == 0 { SvcState::Pending } else { state_from_status(&status) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_service_failure_is_not_reported_as_a_clean_stop() {
        for (current, exit, specific, expected) in [
            (SERVICE_RUNNING, 0, 0, SvcState::Running),
            (SERVICE_STOPPED, 0, 0, SvcState::Stopped),
            (SERVICE_STOPPED, 1066, 1, SvcState::Failed),
            (SERVICE_STOPPED, 1, 0, SvcState::Failed),
            (SERVICE_STOPPED, 0, 1, SvcState::Failed),
            (2, 0, 0, SvcState::Pending), (3, 0, 0, SvcState::Pending),
        ] {
            let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
            status.dwCurrentState = current;
            status.dwWin32ExitCode = exit;
            status.dwServiceSpecificExitCode = specific;
            assert_eq!(state_from_status(&status), expected);
        }
    }

    #[test]
    fn querying_a_unique_missing_service_does_not_install_or_start_it() {
        let name = format!("paveconel-view-missing-test-{}", std::process::id());
        assert_ne!(name, SERVICE_NAME);
        assert_eq!(query_service(&name), SvcState::NotInstalled);
    }

    #[test]
    fn ui_state_encoding_matches_the_controller_service() {
        for state in [SvcState::NotInstalled, SvcState::Stopped, SvcState::Running,
            SvcState::Pending, SvcState::Failed] {
            assert_eq!(SvcState::from_u8(state as u8), state);
        }
        assert_eq!(SvcState::from_u8(255), SvcState::Pending);
        assert_eq!(SvcState::Failed as u8, 4);
    }
}
