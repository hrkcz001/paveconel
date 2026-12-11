//! Per-request controller authorization. Never trust a claimed PID or account name.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetSidSubAuthority, GetSidSubAuthorityCount,
    GetTokenInformation, IsTokenRestricted, IsValidSid, IsWellKnownSid, RevertToSelf,
    TokenAppContainerSid, TokenElevation, TokenHasRestrictions, TokenIntegrityLevel, TokenUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid, TOKEN_APPCONTAINER_INFORMATION,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

struct Impersonation;
pub(super) fn create_listener(name: &[u16], first: bool) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::*;
    use windows_sys::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, FILE_FLAG_FIRST_PIPE_INSTANCE};
    // AU gets only data read/write and synchronize, NOT FILE_CREATE_PIPE_INSTANCE.
    // OW permits a foreground owner's subsequent instances; in the service it is SYSTEM.
    // Low-integrity clients cannot open this duplex pipe for writing.
    let sddl: Vec<u16> = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x00100003;;;AU)S:(ML;;NW;;;ME)"
        .encode_utf16().chain(Some(0)).collect();
    let mut descriptor = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1,
        &mut descriptor, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
    let pipe = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX |
        if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_UNLIMITED_INSTANCES, 4096, 4096, 2000, &sa) };
    let error = io::Error::last_os_error();
    unsafe { LocalFree(descriptor); }
    if pipe == INVALID_HANDLE_VALUE { return Err(error); }
    Ok(unsafe { OwnedHandle::from_raw_handle(pipe) })
}

impl Drop for Impersonation {
    fn drop(&mut self) {
        // Continuing privileged work under an unknown identity is unsafe.
        if unsafe { RevertToSelf() } == 0 { std::process::abort(); }
    }
}

pub(super) fn authorize_controller(pipe: HANDLE) -> io::Result<bool> {
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = Impersonation;
    let result = (|| {
        let mut token = std::ptr::null_mut();
        // OpenAsSelf permits querying an identification-level client token without
        // borrowing the client's identity for access to any other resource.
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        controller_token(token.as_raw_handle())
    })();
    drop(guard); // Revert before dispatch, settings locks, file writes or SCM.
    result
}

// These information classes contain at most a fixed header plus a Windows SID.
// Word-aligned storage keeps the returned native structs correctly aligned.
fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    let mut info = vec![0usize; 128];
    let mut len = 0;
    // Windows requires exact DWORD lengths for these scalar classes.
    let capacity = if class == TokenElevation || class == TokenHasRestrictions {
        std::mem::size_of::<u32>()
    } else { std::mem::size_of_val(info.as_slice()) };
    if unsafe { GetTokenInformation(token, class, info.as_mut_ptr().cast(),
        capacity as u32, &mut len) } == 0 {
        return Err(io::Error::other(format!("token information class {class}: {}", io::Error::last_os_error())));
    }
    if len == 0 || len as usize > capacity {
        return Err(io::Error::other("invalid token information length"));
    }
    Ok(info)
}

fn control_token_context(token: HANDLE) -> io::Result<bool> {
    control_token_context_with_info(token, |class| token_info(token, class))
}

fn control_token_context_with_info(
    token: HANDLE,
    mut info: impl FnMut(TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>>,
) -> io::Result<bool> {
    let restrictions = info(TokenHasRestrictions)?;
    if unsafe { *restrictions.as_ptr().cast::<u32>() } != 0 { return Ok(false); }
    if unsafe { IsTokenRestricted(token) } != 0 { return Ok(false); }
    // Query the associated package identity directly. TokenIsAppContainer has
    // an identification-level caveat; group membership also cannot exclude LPAC.
    let app = info(TokenAppContainerSid)?;
    if !unsafe { &*app.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>() }.TokenAppContainer.is_null() {
        return Ok(false);
    }
    let integrity = info(TokenIntegrityLevel)?;
    let sid = unsafe { &*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() }.Label.Sid;
    if unsafe { IsValidSid(sid) } == 0 { return Ok(false); }
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    if count == 0 { return Ok(false); }
    let level = unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) };
    if level < 0x2000 { return Ok(false); } // Below medium integrity.
    Ok(true)
}

fn controller_token(token: HANDLE) -> io::Result<bool> {
    if !control_token_context(token)? { return Ok(false); }
    let user = token_info(token, TokenUser)?;
    let sid = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() }.User.Sid;
    if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0 { return Ok(true); }
    let elevated = token_info(token, TokenElevation)?;
    if unsafe { *elevated.as_ptr().cast::<u32>() } == 0 { return Ok(false); }
    let mut admin_sid = [0usize; 9]; // SECURITY_MAX_SID_SIZE = 68 bytes.
    let mut size = std::mem::size_of_val(&admin_sid) as u32;
    if unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, std::ptr::null_mut(),
        admin_sid.as_mut_ptr().cast(), &mut size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut member = 0;
    // CheckTokenMembership ignores deny-only admin SIDs in UAC-filtered tokens.
    if unsafe { CheckTokenMembership(token, admin_sid.as_mut_ptr().cast(), &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{CreateRestrictedToken, DuplicateTokenEx,
        DISABLE_MAX_PRIVILEGE, SECURITY_IMPERSONATION_LEVEL, SecurityIdentification,
        SecurityImpersonation, TokenImpersonation, TOKEN_DUPLICATE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn test_token(level: SECURITY_IMPERSONATION_LEVEL, restricted: bool) -> OwnedHandle {
        let mut token = std::ptr::null_mut();
        assert_ne!(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token) }, 0);
        let original = unsafe { OwnedHandle::from_raw_handle(token) };
        let restricted_token = if restricted {
            let mut out = std::ptr::null_mut();
            assert_ne!(unsafe { CreateRestrictedToken(original.as_raw_handle(), DISABLE_MAX_PRIVILEGE,
                0, std::ptr::null(), 0, std::ptr::null(), 0, std::ptr::null(), &mut out) }, 0);
            Some(unsafe { OwnedHandle::from_raw_handle(out) })
        } else { None };
        let base = restricted_token.as_ref().unwrap_or(&original);
        let mut duplicate = std::ptr::null_mut();
        assert_ne!(unsafe { DuplicateTokenEx(base.as_raw_handle(), TOKEN_QUERY, std::ptr::null(),
            level, TokenImpersonation, &mut duplicate) }, 0);
        unsafe { OwnedHandle::from_raw_handle(duplicate) }
    }

    #[test]
    fn scalar_metadata_accepts_identification_token_with_exact_windows_lengths() {
        let token = test_token(SecurityIdentification, false);
        // These calls caught ERROR_BAD_LENGTH with the original 1024-byte query.
        let elevation = token_info(token.as_raw_handle(), TokenElevation).unwrap();
        let restrictions = token_info(token.as_raw_handle(), TokenHasRestrictions).unwrap();
        assert!(unsafe { *elevation.as_ptr().cast::<u32>() } <= 1);
        assert!(unsafe { *restrictions.as_ptr().cast::<u32>() } <= 1);
    }

    #[test]
    fn any_appcontainer_sid_denies_identification_context_even_without_package_membership() {
        use windows_sys::Win32::Security::TokenIsAppContainer;
        let token = test_token(SecurityIdentification, false);
        let allowed = control_token_context_with_info(token.as_raw_handle(), |class| {
            if class == TokenHasRestrictions || class == TokenIsAppContainer {
                return Ok(vec![0; 128]);
            }
            if class == TokenAppContainerSid {
                let mut buffer = vec![0usize; 128];
                // No SID membership or dereference is needed: every non-null
                // package identity, including LPAC, must be denied.
                let app = buffer.as_mut_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>();
                unsafe { (*app).TokenAppContainer = std::ptr::NonNull::<u8>::dangling().as_ptr().cast(); }
                return Ok(buffer);
            }
            token_info(token.as_raw_handle(), class)
        }).unwrap();
        assert!(!allowed, "package identity must override an identification-level false app flag");
    }

    #[test]
    fn appcontainer_sid_query_supports_a_real_identification_token() {
        let token = test_token(SecurityIdentification, false);
        let info = token_info(token.as_raw_handle(), TokenAppContainerSid).unwrap();
        let app = unsafe { &*info.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>() };
        assert!(app.TokenAppContainer.is_null(), "test runner must not be sandboxed");
    }

    #[test]
    fn package_identity_query_failure_denies_before_integrity_or_account_checks() {
        let token = test_token(SecurityIdentification, false);
        let result = control_token_context_with_info(token.as_raw_handle(), |class| {
            if class == TokenHasRestrictions { return Ok(vec![0; 128]); }
            assert_eq!(class, TokenAppContainerSid);
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "isolated query failure"))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn privilege_deleted_only_token_cannot_be_a_control_context() {
        let token = test_token(SecurityImpersonation, true);
        assert_eq!(unsafe { IsTokenRestricted(token.as_raw_handle()) }, 0,
            "fixture must expose the no-restricting-SIDs gap");
        assert!(!control_token_context(token.as_raw_handle()).unwrap());
    }
}
