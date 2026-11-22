// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! A Windows job object that kills its processes when its last handle closes. The build is put
//! into one, so a cancel takes the whole process tree and a UI that exits (or crashes) leaves no
//! build behind.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

#[repr(C)]
#[derive(Default)]
struct BasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    counts: [u64; 6],
}

/// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct ExtendedLimitInformation {
    basic: BasicLimitInformation,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

pub struct Job(*mut c_void);

// SAFETY: a job handle is a process-wide kernel handle; the calls made on it are thread-safe.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    /// A kill-on-close job holding `child`; `None` when Windows refuses one (the build then
    /// runs without it and a cancel kills the CLI process alone).
    pub fn holding(child: &Child) -> Option<Job> {
        // SAFETY: no attributes and no name; a null result is checked.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let job = Job(handle);
        let mut info = ExtendedLimitInformation::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the structure the class names, with its size; the child's handle
        // is open for as long as `child` lives.
        let ok = unsafe {
            SetInformationJobObject(job.0, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS, (&raw const info).cast(), size_of::<ExtendedLimitInformation>() as u32) != 0
                && AssignProcessToJobObject(job.0, child.as_raw_handle().cast()) != 0
        };
        ok.then_some(job)
    }

    /// Ends every process in the job.
    pub fn terminate(&self) {
        // SAFETY: the handle is open until `self` drops.
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `holding` and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn extended_limit_information_layout() {
        // The size Windows expects for the class on 64-bit targets.
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<super::ExtendedLimitInformation>(), 144);
    }

    /// Ending the job ends the child and the process the child started.
    #[test]
    fn terminate_ends_the_process_tree() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("cmd").args(["/C", "ping -n 60 127.0.0.1"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("cmd starts");
        let job = super::Job::holding(&child).expect("a job object");
        // Let cmd start ping, so the job holds two processes.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let start = std::time::Instant::now();
        job.terminate();
        let status = child.wait().expect("the child ends");
        assert_eq!(status.code(), Some(1));
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }
}
