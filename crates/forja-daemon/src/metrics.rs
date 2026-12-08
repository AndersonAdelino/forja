use std::io;
use std::mem::size_of;
use std::time::Instant;

use forja_core::VERSION;
use forja_protocol::DaemonMetrics;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

pub(crate) fn snapshot(started_at: Instant) -> io::Result<DaemonMetrics> {
    let elapsed = started_at.elapsed();
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX layout starts with PROCESS_MEMORY_COUNTERS and cb declares the full size.
    if unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: all output pointers reference live FILETIME values and the process handle is current.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let processor_100ns = filetime_value(kernel) + filetime_value(user);
    let cores = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    let wall_100ns = elapsed.as_secs_f64() * 10_000_000.0;
    let cpu_percent_since_start = if wall_100ns > 0.0 {
        (processor_100ns as f64 / wall_100ns / cores as f64) * 100.0
    } else {
        0.0
    };

    Ok(DaemonMetrics {
        daemon_version: VERSION.to_owned(),
        process_id: std::process::id(),
        uptime_seconds: elapsed.as_secs(),
        private_bytes: usize_to_u64(memory.PrivateUsage),
        working_set_bytes: usize_to_u64(memory.WorkingSetSize),
        cpu_percent_since_start,
    })
}

fn filetime_value(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::snapshot;

    #[test]
    fn process_metrics_are_real_and_finite() {
        let metrics = snapshot(Instant::now()).unwrap();
        assert_eq!(metrics.process_id, std::process::id());
        assert!(metrics.private_bytes > 0);
        assert!(metrics.working_set_bytes > 0);
        assert!(metrics.cpu_percent_since_start.is_finite());
        assert!(metrics.cpu_percent_since_start >= 0.0);
    }
}
