//! Files on Windows that only the current account can open.
#![allow(
    unsafe_code,
    reason = "thin FFI over the Windows security API; every block carries a local SAFETY comment"
)]

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    GetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Memory that Windows allocated for the caller.
struct Local<T>(*mut T);

impl<T> Drop for Local<T> {
    fn drop(&mut self) {
        // SAFETY: every `Local` holds a pointer that a successful call returned
        // with `LocalFree` as its documented release function.
        unsafe { LocalFree(self.0.cast()) };
    }
}

fn check(succeeded: i32) -> io::Result<()> {
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn text(wide: &Local<u16>) -> String {
    // SAFETY: the string conversions below return NUL-terminated UTF-16.
    let units = unsafe {
        let length = (0..).take_while(|&at| *wide.0.add(at) != 0).count();
        std::slice::from_raw_parts(wide.0, length)
    };
    String::from_utf16_lossy(units)
}

fn current_account() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo handle needs no release and `token` is a live output.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    // SAFETY: the successful call above transferred this handle to us.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // u64 keeps the buffer aligned for `TOKEN_USER`. An account ID has at most
    // 68 bytes, so the structure and the ID after it always fit.
    let mut buffer = [0u64; 32];
    let mut used = 0;
    // SAFETY: the pointer and size describe `buffer`.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut used,
        )
    })?;
    let mut account = null_mut();
    // SAFETY: Windows filled `buffer` with a `TOKEN_USER` whose ID points into
    // the same buffer, which outlives this call.
    check(unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut account)
    })?;
    Ok(text(&Local(account)))
}

/// Full access for the current account, and nothing inherited from the folder.
fn owner_only() -> io::Result<Local<core::ffi::c_void>> {
    let rule: Vec<u16> = format!("D:P(A;;FA;;;{})", current_account()?)
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `rule` is NUL-terminated and `descriptor` is a live output.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rule.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    Ok(Local(descriptor))
}

/// The access rules in Windows' own spelling, and whether inheritance is off.
fn access_rules(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<(bool, String)> {
    let mut rules = null_mut();
    // SAFETY: callers pass a valid descriptor, and `rules` is a live output.
    check(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut rules,
            null_mut(),
        )
    })?;
    let rules = text(&Local(rules));
    let (flags, entries) = rules.split_at(rules.find('(').unwrap_or(rules.len()));
    Ok((flags.contains('P'), entries.to_owned()))
}

fn is_owner_only(file: &File) -> io::Result<bool> {
    let mut descriptor = null_mut();
    // SAFETY: the handle is open, unused outputs are null, and `descriptor` is
    // a live output that `Local` releases.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let (closed, actual) = access_rules(Local(descriptor).0)?;
    let (_, wanted) = access_rules(owner_only()?.0)?;
    Ok(closed && actual == wanted)
}

/// Create a file for the current account only. Others may read or delete the
/// file through this account, but nobody can write while the handle is open.
///
/// # Errors
/// Fails if the file exists or the access rules cannot be set.
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    let rules = owner_only()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: rules.0,
        bInheritHandle: 0,
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `path` is NUL-terminated, and `attributes` and the descriptor it
    // points to outlive the call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call transferred this handle to us.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Identify an unchanged file. `None` unless it is an ordinary file with one
/// name that only the current account can open.
///
/// # Errors
/// Fails if Windows cannot describe the file.
pub(crate) fn identity(file: &File) -> io::Result<Option<String>> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is a live output.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    let special = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY;
    if info.dwFileAttributes & special != 0 || info.nNumberOfLinks != 1 || !is_owner_only(file)? {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}:{}:{}:{}:{}:{}:{}",
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
        info.ftLastWriteTime.dwHighDateTime,
        info.ftLastWriteTime.dwLowDateTime
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_an_unchanged_private_file_with_one_name_has_an_identity() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("private");
        let mut file = create_new(&path)?;
        file.write_all(b"secret")?;
        file.sync_all()?;
        assert!(create_new(&path).is_err());
        assert_eq!(std::fs::read(&path)?, b"secret");
        assert!(File::options().write(true).open(&path).is_err());
        let first = identity(&file)?;
        assert!(first.is_some());
        drop(file);
        assert_eq!(identity(&File::open(&path)?)?, first);

        let second_name = folder.path().join("second-name");
        std::fs::hard_link(&path, &second_name)?;
        assert_eq!(identity(&File::open(&path)?)?, None);
        std::fs::remove_file(second_name)?;

        let ordinary = folder.path().join("ordinary");
        std::fs::write(&ordinary, "text")?;
        assert_eq!(identity(&File::open(&ordinary)?)?, None);
        Ok(())
    }
}
