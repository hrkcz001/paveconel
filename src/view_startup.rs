//! Observer policy: logon registration is excluded from this executable.
pub fn enabled() -> std::io::Result<bool> { Ok(false) }
pub fn set_enabled(_: bool) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,"Read-only companion cannot change logon startup"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn observer_cannot_register_logon_startup() {
        assert!(!super::enabled().unwrap());
        for value in [false,true] {
            assert_eq!(super::set_enabled(value).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        }
    }
}
