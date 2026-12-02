use std::ffi::OsStr;
use std::io;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;

use forja_core::AppPaths;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW, SetEvent,
    WaitForSingleObject,
};

pub(crate) enum AcquireResult {
    Acquired(InstanceGuard),
    AlreadyRunning,
}

pub(crate) struct InstanceGuard {
    _mutex: OwnedHandle,
    event: OwnedHandle,
}

impl InstanceGuard {
    pub(crate) fn acquire(paths: &AppPaths) -> io::Result<AcquireResult> {
        let suffix = paths.instance_key();
        let mutex_name = wide(&format!(r"Local\Forja.Genesis.Mutex.{suffix}"));
        let event_name = wide(&format!(r"Local\Forja.Genesis.Shutdown.{suffix}"));

        // SAFETY: names are NUL-terminated and remain alive for each call; null security
        // attributes request the current user's default, non-elevated object context.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetLastError is called immediately after CreateMutexW.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: mutex is a valid handle returned by CreateMutexW.
            unsafe { CloseHandle(mutex) };
            return Ok(AcquireResult::AlreadyRunning);
        }

        // SAFETY: the event name is valid and a manual-reset event starts non-signaled.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, event_name.as_ptr()) };
        if event.is_null() {
            // SAFETY: mutex is valid and no longer needed.
            unsafe { CloseHandle(mutex) };
            return Err(io::Error::last_os_error());
        }

        Ok(AcquireResult::Acquired(Self {
            _mutex: OwnedHandle(mutex),
            event: OwnedHandle(event),
        }))
    }

    pub(crate) fn signal_shutdown(&self) -> io::Result<()> {
        // SAFETY: the event handle is valid for the lifetime of the guard.
        if unsafe { SetEvent(self.event.0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(crate) fn wait_handle(&self) -> isize {
        self.event.0 as isize
    }
}

pub(crate) fn request_shutdown(paths: &AppPaths) -> io::Result<bool> {
    let name = wide(&format!(
        r"Local\Forja.Genesis.Shutdown.{}",
        paths.instance_key()
    ));
    // SAFETY: only EVENT_MODIFY_STATE is requested on the named event.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() {
        return Ok(false);
    }
    let event = OwnedHandle(event);
    // SAFETY: event is valid and has EVENT_MODIFY_STATE access.
    if unsafe { SetEvent(event.0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(true)
    }
}

pub(crate) fn is_running(paths: &AppPaths) -> io::Result<bool> {
    let name = wide(&format!(
        r"Local\Forja.Genesis.Mutex.{}",
        paths.instance_key()
    ));
    // SAFETY: only SYNCHRONIZE is requested on the named mutex.
    const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
    let mutex = unsafe { OpenMutexW(SYNCHRONIZE_ACCESS, 0, name.as_ptr()) };
    if mutex.is_null() {
        // OpenMutexW fails when no live process owns an object with this name.
        Ok(false)
    } else {
        drop(OwnedHandle(mutex));
        Ok(true)
    }
}

pub(crate) fn wait_for_shutdown(raw_handle: isize) -> io::Result<()> {
    // SAFETY: the caller keeps the event handle alive until this blocking wait finishes.
    let result = unsafe { WaitForSingleObject(raw_handle as HANDLE, INFINITE) };
    if result == WAIT_OBJECT_0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper uniquely owns a valid kernel handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(once(0)).collect()
}
