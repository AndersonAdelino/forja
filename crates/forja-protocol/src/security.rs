use std::io;
use std::path::Path;
use std::ptr;

use widestring::U16CString;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(crate) fn current_user_sddl() -> io::Result<String> {
    let sid = current_user_sid()?;
    Ok(format!("D:P(A;;GA;;;{sid})"))
}

pub(crate) fn restrict_file_to_current_user(path: &Path) -> io::Result<()> {
    let sddl = current_user_sddl()?;
    let wide_sddl = wide_cstring(&sddl)?;
    let mut descriptor = ptr::null_mut();
    // SAFETY: the SDDL string is NUL-terminated and the output pointer is valid.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalDescriptor(descriptor);

    let wide_path = U16CString::from_os_str(path.as_os_str())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: both strings and the descriptor remain valid for the duration of the call.
    if unsafe {
        SetFileSecurityW(
            wide_path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn wide_cstring(value: &str) -> io::Result<U16CString> {
    U16CString::from_str(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn current_user_sid() -> io::Result<String> {
    let mut raw_token = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle and raw_token is a valid output pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(raw_token);

    let mut required_bytes = 0_u32;
    // SAFETY: the first call queries the required size with a null buffer.
    unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut required_bytes) };
    // SAFETY: GetLastError is read immediately after GetTokenInformation.
    if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || required_bytes == 0 {
        return Err(io::Error::last_os_error());
    }

    let word_size = size_of::<usize>() as u32;
    let word_count = (required_bytes as usize).div_ceil(word_size as usize);
    let mut buffer = vec![0_usize; word_count];
    // SAFETY: the usize-backed buffer is aligned and at least required_bytes long.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            required_bytes,
            &mut required_bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: GetTokenInformation initialized a TOKEN_USER in the aligned buffer.
    let sid = unsafe { (*(buffer.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    let mut raw_string = ptr::null_mut();
    // SAFETY: sid belongs to the live token information buffer and raw_string is valid output.
    if unsafe { ConvertSidToStringSidW(sid, &mut raw_string) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let string = LocalSidString(raw_string);

    // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 string.
    unsafe {
        let mut length = 0_usize;
        while *string.0.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(string.0, length))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper uniquely owns the token handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct LocalSidString(*mut u16);

impl Drop for LocalSidString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: ConvertSidToStringSidW allocated this string through LocalAlloc.
            unsafe { LocalFree(self.0.cast()) };
        }
    }
}

struct LocalDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for LocalDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the SDDL conversion allocated this descriptor through LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }
}
