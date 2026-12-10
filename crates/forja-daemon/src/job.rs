//! Windows Job Object that owns a run's whole process tree.
//!
//! A Job Object supervises processes (membership, counting, kill-on-close). It is NOT a
//! sandbox: members still read the user's files and use the network.

use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::null;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread,
    THREAD_SUSPEND_RESUME, WaitForSingleObject,
};

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
// ponytail: a run lists at most 64 processes; raise the buffer if real agents fan out wider.
const MAX_LISTED: usize = 64;
/// How long [`Job::wait_gone`] waits for terminated processes to finish exiting.
const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Raw handles of every job this daemon holds open, for [`is_agent_process`]. A job leaves the
/// list (under the lock) before its handle is closed, so a listed handle is always valid.
static LIVE_JOBS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Whether `process_id` is inside a job this daemon created for an agent run, which covers the
/// agent and every descendant. Jobs the daemon did not create (a terminal's, a CI runner's) do
/// not count. An error means the process could not be checked; callers must treat it as "yes".
pub(crate) fn is_agent_process(process_id: u32) -> io::Result<bool> {
    // SAFETY: a query-only handle; null is checked below.
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) });
    if process.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let live = LIVE_JOBS
        .lock()
        .map_err(|_| io::Error::other("job list poisoned"))?;
    for &job in live.iter() {
        let mut inside = 0;
        // SAFETY: both handles are valid while the lock is held; `inside` outlives the call.
        if unsafe { IsProcessInJob(process.0, job as HANDLE, &mut inside) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if inside != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Handle(HANDLE);

// SAFETY: a kernel handle is valid from any thread; every call below is thread-safe.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper uniquely owns the handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Dropping the last handle terminates every process still in the job (kill-on-close), which
/// also covers a daemon crash: the OS closes the handle and the whole tree dies with it.
pub(crate) struct Job {
    handle: Handle,
    /// Processes `terminate` killed that may still be exiting.
    dying: Mutex<Vec<Handle>>,
}

impl Job {
    fn new() -> io::Result<Self> {
        // SAFETY: null attributes and name create an anonymous job owned by this process.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self {
            handle: Handle(raw),
            dying: Mutex::default(),
        };
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        LIVE_JOBS
            .lock()
            .map_err(|_| io::Error::other("job list poisoned"))?
            .push(raw as usize);
        Ok(job)
    }

    /// Sets the job's limit flags. The process limit, when flagged, is one.
    fn limit(&self, flags: u32) -> io::Result<()> {
        // SAFETY: an all-zero limit struct is valid; only the fields below are set.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = flags;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        // SAFETY: the pointer and size describe `limits`, which outlives the call.
        let ok = unsafe {
            SetInformationJobObject(
                self.handle.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Process ids currently in the job: the agent and every descendant, up to `MAX_LISTED`.
    pub(crate) fn process_ids(&self) -> io::Result<Vec<u32>> {
        #[repr(C)]
        struct IdList {
            assigned: u32,
            listed: u32,
            ids: [usize; MAX_LISTED],
        }
        // SAFETY: an all-zero list is valid and the call only writes within its size.
        let mut list: IdList = unsafe { zeroed() };
        // SAFETY: the pointer and size describe `list`, which outlives the call.
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle.0,
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size_of::<IdList>() as u32,
                std::ptr::null_mut(),
            )
        };
        // Beyond MAX_LISTED the call reports ERROR_MORE_DATA but still fills the buffer.
        if ok == 0 && list.listed == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(list.ids[..list.listed as usize]
            .iter()
            .map(|&id| id as u32)
            .collect())
    }

    /// Ends every process in the job. Safe to call on an already empty job. Never blocks:
    /// Windows kills asynchronously, so use [`Job::wait_gone`] before reporting them dead.
    pub(crate) fn terminate(&self) {
        // From here on nothing new can join, so the list below is complete.
        let _ = self.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS);
        // Opened before the kill: a dying process leaves the job's list before it is gone.
        if let Ok(mut dying) = self.dying.lock() {
            for id in self.process_ids().unwrap_or_default() {
                // SAFETY: only SYNCHRONIZE is requested; null (already gone) is skipped.
                let process = Handle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, id) });
                if !process.0.is_null() {
                    dying.push(process);
                }
            }
        }
        // SAFETY: the job handle is valid for the lifetime of `self`.
        unsafe { TerminateJobObject(self.handle.0, 1) };
    }

    /// Blocks until every process killed by [`Job::terminate`] has finished exiting (and so
    /// released its files and pipes), giving up after [`EXIT_WAIT`].
    pub(crate) fn wait_gone(&self) {
        let dying = self
            .dying
            .lock()
            .map(|mut dying| std::mem::take(&mut *dying))
            .unwrap_or_default();
        let deadline = Instant::now() + EXIT_WAIT;
        for process in dying {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: the handle is valid and has SYNCHRONIZE access.
            unsafe { WaitForSingleObject(process.0, left.as_millis() as u32) };
        }
    }

    fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are valid; the child handle is owned by `child`.
        if unsafe { AssignProcessToJobObject(self.handle.0, child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Runs before the handle field closes it.
        let mut live = LIVE_JOBS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        live.retain(|&job| job != self.handle.0 as usize);
    }
}

/// Starts `command` inside a new job. The process is created suspended and only resumed once
/// it belongs to the job, so no descendant can ever be created outside it.
pub(crate) fn spawn_in_job(command: &mut Command) -> io::Result<(Child, Job)> {
    let job = Job::new()?;
    let mut child = command
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()?;
    if let Err(error) = job.assign(&child).and_then(|()| resume(child.id())) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok((child, job))
}

/// `std::process::Child` hides the main thread handle, so find it through a thread snapshot.
fn resume(process_id: u32) -> io::Result<()> {
    // SAFETY: a thread snapshot needs no process id.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = Handle(raw);
    // SAFETY: an all-zero entry is valid once dwSize is set.
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0;
    // SAFETY: the snapshot and entry are valid for the whole walk.
    let mut more = unsafe { Thread32First(snapshot.0, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process_id {
            // SAFETY: only suspend/resume access is requested for a thread of the new process.
            let thread =
                Handle(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) });
            // SAFETY: the handle is checked for null first.
            if !thread.0.is_null() && unsafe { ResumeThread(thread.0) } != u32::MAX {
                resumed += 1;
            }
        }
        // SAFETY: same snapshot and entry as above.
        more = unsafe { Thread32Next(snapshot.0, &mut entry) } != 0;
    }
    if resumed == 0 {
        return Err(io::Error::other(
            "could not resume the agent after job assignment",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    use super::*;

    const SYNCHRONIZE: u32 = 0x0010_0000;

    fn is_gone(process_id: u32) -> bool {
        // SAFETY: a plain query handle; null means the process no longer exists.
        let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, process_id) };
        if raw.is_null() {
            return true;
        }
        let handle = Handle(raw);
        // SAFETY: the handle is valid and has SYNCHRONIZE access.
        unsafe { WaitForSingleObject(handle.0, 5_000) == WAIT_OBJECT_0 }
    }

    #[test]
    fn descendants_belong_to_the_job_and_die_with_it() {
        // outer cmd -> inner cmd -> ping: a child and a grandchild of the agent.
        let mut command = Command::new("cmd");
        command
            .args(["/c", "cmd /c ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, job) = spawn_in_job(&mut command).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let ids = loop {
            let ids = job.process_ids().unwrap();
            if ids.len() >= 3 {
                break ids;
            }
            assert!(Instant::now() < deadline, "job only holds {ids:?}");
            sleep(Duration::from_millis(25));
        };
        assert!(ids.contains(&child.id()));
        // The agent, its child and its grandchild are agent processes; this test is not.
        for id in &ids {
            assert!(is_agent_process(*id).unwrap(), "process {id}");
        }
        assert!(!is_agent_process(std::process::id()).unwrap());

        let started = Instant::now();
        drop(job);
        child.wait().unwrap();
        for id in &ids {
            assert!(is_gone(*id), "process {id} survived the job");
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_process_in_a_job_the_daemon_did_not_create_is_not_an_agent() {
        // A registered agent job exists, so the check really walks the list.
        let mut agent = Command::new("cmd");
        agent.args(["/c", "ping -n 30 127.0.0.1 >nul"]);
        let (mut agent, agent_job) = spawn_in_job(&mut agent).unwrap();

        // SAFETY: an anonymous job owned by this test, never put in LIVE_JOBS.
        let unrelated = Handle(unsafe { CreateJobObjectW(null(), null()) });
        assert!(!unrelated.0.is_null());
        let mut other = Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        // SAFETY: both handles are valid.
        assert_ne!(
            unsafe { AssignProcessToJobObject(unrelated.0, other.as_raw_handle()) },
            0
        );
        assert!(!is_agent_process(other.id()).unwrap());
        assert!(is_agent_process(agent.id()).unwrap());
        // A pid that does not exist cannot be checked: an error, never "not an agent".
        assert!(is_agent_process(u32::MAX - 2).is_err());

        let _ = other.kill();
        let _ = other.wait();
        drop(agent_job);
        let _ = agent.wait();
    }
}
