//! Per-user GUI logon startup. Never changes the cooling service.
use std::io;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::*;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVAL: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "paveconel";
fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() }
fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}
struct Key(HKEY);
impl Drop for Key { fn drop(&mut self) { unsafe { RegCloseKey(self.0); } } }
fn open(path: &str, access: u32, create: bool) -> io::Result<Option<Key>> {
    let mut key = std::ptr::null_mut();
    let code = unsafe { if create {
        RegCreateKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, std::ptr::null(), 0,
            access, std::ptr::null(), &mut key, std::ptr::null_mut())
    } else { RegOpenKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, access, &mut key) } };
    if code == ERROR_FILE_NOT_FOUND && !create { return Ok(None); }
    check(code)?;
    Ok(Some(Key(key)))
}
fn read(path: &str) -> io::Result<Option<(u32, Vec<u8>)>> {
    let Some(key) = open(path, KEY_QUERY_VALUE, false)? else { return Ok(None); };
    let mut kind = 0;
    let mut size = 0;
    let code = unsafe { RegQueryValueExW(key.0, wide(NAME).as_ptr(), std::ptr::null(),
        &mut kind, std::ptr::null_mut(), &mut size) };
    if code == ERROR_FILE_NOT_FOUND { return Ok(None); }
    check(code)?;
    if size > 65536 { return Err(io::Error::other("Autostart registry value is too large")); }
    let mut bytes = vec![0; size as usize];
    check(unsafe { RegQueryValueExW(key.0, wide(NAME).as_ptr(), std::ptr::null(),
        &mut kind, bytes.as_mut_ptr(), &mut size) })?;
    bytes.truncate(size as usize);
    Ok(Some((kind, bytes)))
}
fn write(path: &str, kind: u32, bytes: &[u8]) -> io::Result<()> {
    let key = open(path, KEY_SET_VALUE, true)?.unwrap();
    check(unsafe { RegSetValueExW(key.0, wide(NAME).as_ptr(), 0, kind, bytes.as_ptr(), bytes.len() as u32) })
}
fn text_value(text: &str) -> Vec<u8> { wide(text).iter().flat_map(|n| n.to_le_bytes()).collect() }
fn command(exe: &Path) -> io::Result<String> {
    let text = exe.to_str().ok_or_else(|| io::Error::other("Autostart executable path is not Unicode"))?;
    if !exe.is_absolute() || text.chars().any(|c| c == '"' || c.is_control()) {
        return Err(io::Error::other("Invalid autostart executable path"));
    }
    Ok(format!("\"{text}\" --hidden"))
}
fn registered_command(value: (u32, Vec<u8>)) -> io::Result<String> {
    let (kind, bytes) = value;
    let invalid = || io::Error::other("Unrecognized paveconel startup command; not changed");
    if kind != REG_SZ || bytes.len() % 2 != 0 { return Err(invalid()); }
    let mut units: Vec<_> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0],b[1]])).collect();
    if units.pop() != Some(0) || units.contains(&0) { return Err(invalid()); }
    let text = String::from_utf16(&units).map_err(|_| invalid())?;
    let exe = text.strip_prefix('"').and_then(|s| s.strip_suffix("\" --hidden")).ok_or_else(invalid)?;
    let filename = Path::new(exe).file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !filename.eq_ignore_ascii_case("paveconel.exe") || command(Path::new(exe))? != text { return Err(invalid()); }
    Ok(text)
}

#[derive(Clone)]
struct Registration { run: String, approval: String }
impl Registration {
    fn enabled(&self) -> io::Result<bool> {
        let Some(value) = read(&self.run)? else { return Ok(false); };
        registered_command(value)?;
        Ok(!self.blocked()?)
    }
    fn blocked(&self) -> io::Result<bool> {
        let Some((kind, bytes)) = read(&self.approval)? else { return Ok(false); };
        // Observe Windows' decision; never forge its approval metadata.
        if kind != REG_BINARY || bytes.len() < 4 { return Err(io::Error::other("Invalid Windows startup approval metadata")); }
        match u32::from_le_bytes(bytes[..4].try_into().unwrap()) {
            2 | 6 => Ok(false),
            3 | 7 => Ok(true),
            _ => Err(io::Error::other("Unknown Windows startup approval state")),
        }
    }
    fn set(&self, exe: &Path, enabled: bool) -> io::Result<()> {
        if let Some(value) = read(&self.run)? { registered_command(value)?; }
        if enabled {
            let text = command(exe)?;
            if self.blocked()? { return Err(io::Error::other("Autostart is disabled by Windows; enable paveconel in Task Manager Startup apps")); }
            write(&self.run, REG_SZ, &text_value(&text))?;
            if read(&self.run)? != Some((REG_SZ, text_value(&text))) || !self.enabled()? {
                return Err(io::Error::other("Autostart registration readback did not match"));
            }
        } else if let Some(key) = open(&self.run, KEY_SET_VALUE, false)? {
            let code = unsafe { RegDeleteValueW(key.0, wide(NAME).as_ptr()) };
            if code != ERROR_FILE_NOT_FOUND { check(code)?; }
            if read(&self.run)?.is_some() { return Err(io::Error::other("Autostart is still registered")); }
        }
        Ok(())
    }
}

// Scoop may resolve current_exe through its version junction. Prefer a verified
// stable sibling, never rewrite a different portable/preview path by name alone.
fn launch_exe(exe: &Path) -> PathBuf {
    if let Some(app) = exe.parent().and_then(Path::parent).filter(|p|
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("paveconel"))) {
        if let Some(name) = exe.file_name() {
            let stable = app.join("current").join(name);
            if let (Ok(a),Ok(b)) = (std::fs::canonicalize(exe),std::fs::canonicalize(&stable)) {
                if a == b { return stable; }
            }
        }
    }
    exe.to_path_buf()
}
fn registration() -> io::Result<Registration> {
    #[cfg(test)]
    return TEST_REGISTRATION.with(|value| value.borrow().clone()).ok_or_else(||
        io::Error::new(io::ErrorKind::PermissionDenied,"Tests cannot access real logon startup"));
    #[cfg(not(test))]
    Ok(Registration {run: RUN.into(), approval: APPROVAL.into()})
}
pub fn enabled() -> io::Result<bool> {
    #[cfg(test)]
    if TEST_REGISTRATION.with(|v| v.borrow().is_none()) { return Ok(false); }
    registration()?.enabled()
}
pub fn set_enabled(enabled: bool) -> io::Result<()> {
    #[cfg(not(test))]
    let exe = launch_exe(&std::env::current_exe()?);
    #[cfg(test)]
    let exe = launch_exe(Path::new(r"C:\paveconel fixture\paveconel.exe"));
    registration()?.set(&exe,enabled)
}

#[cfg(test)]
thread_local! { static TEST_REGISTRATION: std::cell::RefCell<Option<Registration>> = const {std::cell::RefCell::new(None)}; }
#[cfg(test)]
pub(crate) struct TestScope { root: String }
#[cfg(test)]
pub(crate) fn test_scope() -> TestScope {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = NEXT.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
    let root = format!(r"Software\paveconel\Tests\startup-{}-{id}",std::process::id());
    assert!(!root.eq_ignore_ascii_case(RUN) && !root.eq_ignore_ascii_case(APPROVAL));
    assert!(open(&root,KEY_READ,false).unwrap().is_none());
    TEST_REGISTRATION.with(|v| { assert!(v.borrow().is_none()); *v.borrow_mut() = Some(Registration {
        run:format!(r"{root}\Run"),approval:format!(r"{root}\Approved")}); });
    TestScope {root}
}
#[cfg(test)]
impl Drop for TestScope {
    fn drop(&mut self) {
        TEST_REGISTRATION.with(|v| *v.borrow_mut() = None);
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER,wide(&self.root).as_ptr()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn autostart_windows_block_is_truthful_and_preserves_approval_and_other_values() {
        let _scope = test_scope();
        let registration = registration().unwrap();
        let approval = [3,0,0,0,11,12,13,14,15,16,17,18];
        write(&registration.approval,REG_BINARY,&approval).unwrap();
        let key = open(&registration.run,KEY_SET_VALUE | KEY_QUERY_VALUE,true).unwrap().unwrap();
        let sentinel = text_value("another application");
        check(unsafe {RegSetValueExW(key.0,wide("unrelated").as_ptr(),0,REG_SZ,sentinel.as_ptr(),sentinel.len() as u32)}).unwrap();
        let (on,off,available,result,_) = crate::ui::exercise_autostart();
        assert!(!on && !off && available,"Windows-disabled startup must remain unchecked");
        assert!(result.contains("disabled by Windows"),"{result}");
        assert_eq!(read(&registration.approval).unwrap(),Some((REG_BINARY,approval.to_vec())));
        assert!(read(&registration.run).unwrap().is_none());
        let mut found = vec![0;sentinel.len()];
        let mut size = found.len() as u32;
        check(unsafe {RegQueryValueExW(key.0,wide("unrelated").as_ptr(),std::ptr::null(),std::ptr::null_mut(),found.as_mut_ptr(),&mut size)}).unwrap();
        assert_eq!(found,sentinel,"checkbox must not rewrite other Run entries");
    }
    #[test]
    fn autostart_refuses_unrecognized_existing_values_without_overwriting_them() {
        let _scope = test_scope();
        let registration = registration().unwrap();
        for (kind,bytes) in [(REG_SZ,text_value(r"C:\foreign.exe")),(REG_BINARY,vec![1,2,3]),(REG_SZ,vec![1])] {
            write(&registration.run,kind,&bytes).unwrap();
            for enabled in [true,false] {
                assert!(registration.set(Path::new(r"C:\safe\paveconel.exe"),enabled).is_err());
                assert_eq!(read(&registration.run).unwrap(),Some((kind,bytes.clone())));
            }
        }
    }
    #[test]
    fn autostart_test_build_cannot_mutate_real_logon_registration_without_a_scope() {
        assert!(matches!(set_enabled(false),Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
    }
    #[test]
    fn autostart_missing_or_unrelated_current_does_not_rewrite_portable_executable() {
        for exe in [r"C:\portable\paveconel.exe",r"C:\paveconel\preview-unrelated\paveconel.exe"] {
            assert_eq!(launch_exe(Path::new(exe)),Path::new(exe));
        }
    }
    #[test]
    fn autostart_checkbox_works_offline_without_polling_or_service_mutation() {
        let _scope = test_scope();
        let (on,off,available,on_result,off_result) = crate::ui::exercise_autostart();
        assert!(on,"checking Autostart did not register startup: {on_result}");
        assert!(!off,"unchecking Autostart did not remove startup: {off_result}");
        assert!(available,"Autostart must remain available while the service is offline");
        assert!(on_result.contains("Autostart enabled"),"{on_result}");
        assert!(off_result.contains("Autostart disabled"),"{off_result}");
    }
    #[test]
    fn autostart_registration_roundtrips_only_in_an_isolated_user_key() {
        let _scope = test_scope();
        let registration = registration().unwrap();
        assert!(!enabled().unwrap());
        let result = registration.set(Path::new(r"C:\Program Files\paveconel\paveconel.exe"), true);
        assert!(result.is_ok(), "explicit checkbox should enable GUI startup: {result:?}");
        assert!(registration.enabled().unwrap());
        set_enabled(true).unwrap();
        assert_eq!(registered_command(read(&registration.run).unwrap().unwrap()).unwrap(),
            r#""C:\paveconel fixture\paveconel.exe" --hidden"#);
        registration.set(Path::new(r"C:\Program Files\paveconel\paveconel.exe"), false).unwrap();
        assert!(!registration.enabled().unwrap());
        registration.set(Path::new(r"C:\Program Files\paveconel\paveconel.exe"), false).unwrap();
    }
}
