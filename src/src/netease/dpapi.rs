//! The Windows user profile owns the encryption key. Never use machine scope.
use anyhow::{Result, anyhow, ensure};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetTokenInformation, IsWellKnownSid, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
    WinBuiltinAdministratorsSid, WinCreatorOwnerSid, WinLocalSystemSid,
};
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

// Check the same allowlist for migrated plaintext and protected sessions.
// Do not depend on PowerShell module loading or spawn a process per API call.
pub(super) fn secure_directory(path: &Path) -> Result<()> {
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: name is NUL-terminated. The DACL belongs to the returned security
    // descriptor and is only inspected before freeing that descriptor.
    unsafe {
        let rc = GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        ensure!(rc == ERROR_SUCCESS, "NETEASE_PERMISSION");
        let allowed = !acl.is_null() && private_acl(acl);
        LocalFree(descriptor);
        ensure!(allowed, "NETEASE_PERMISSION");
    }
    Ok(())
}

unsafe fn private_acl(acl: *const ACL) -> bool {
    // SAFETY: GetTokenInformation writes a TOKEN_USER with an inline SID.
    // Keep the aligned buffer in place while comparing it to the DACL's ACEs.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut user = [0usize;
            (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
        let mut length = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut length,
        );
        CloseHandle(token);
        if ok == 0 {
            return false;
        }
        let current = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        for index in 0..(*acl).AceCount {
            let mut ace = null_mut();
            if GetAce(acl, index.into(), &mut ace) == 0 {
                return false;
            }
            match (*ace.cast::<ACE_HEADER>()).AceType as u32 {
                ACCESS_DENIED_ACE_TYPE => continue,
                ACCESS_ALLOWED_ACE_TYPE => {
                    let sid =
                        std::ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast();
                    if EqualSid(sid, current) == 0
                        && IsWellKnownSid(sid, WinLocalSystemSid) == 0
                        && IsWellKnownSid(sid, WinBuiltinAdministratorsSid) == 0
                        && IsWellKnownSid(sid, WinCreatorOwnerSid) == 0
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }
}

pub(super) fn protect(data: &[u8]) -> Result<Vec<u8>> {
    transform(data, true)
}

pub(super) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    transform(data, false)
}

fn transform(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data
            .len()
            .try_into()
            .map_err(|_| anyhow!("NETEASE_STORAGE"))?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI only reads input for the duration of the call. On success
    // it allocates cbData bytes, copied here before releasing with LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        ensure!(ok != 0 && !output.pbData.is_null(), "NETEASE_STORAGE");
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}
