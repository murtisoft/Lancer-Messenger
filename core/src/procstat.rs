//! What this process uses right now, for the debug log (memory leak hunting). Windows asks the system
//! directly (no extra crate); Linux and Android read `/proc/self`.

/// One reading. `None` = the system has no such number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStat {
    /// Memory that belongs to this process alone (private bytes; anonymous + swapped on Linux), in bytes.
    pub private: u64,
    /// Memory in RAM right now (working set / resident set), in bytes.
    pub resident: u64,
    /// Open handles (Windows) or file descriptors (Linux).
    pub handles: Option<u32>,
    /// GDI and USER objects (Windows only).
    pub gdi: Option<u32>,
    pub user: Option<u32>,
    pub threads: Option<u32>,
}

/// `private 75 MB, resident 90 MB, handles 400, gdi 30, user 20, threads 25`
pub fn format_stat(s: &ProcStat) -> String {
    let n = |v: Option<u32>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
    format!(
        "private {} MB, resident {} MB, handles {}, gdi {}, user {}, threads {}",
        s.private >> 20,
        s.resident >> 20,
        n(s.handles),
        n(s.gdi),
        n(s.user),
        n(s.threads)
    )
}

/// Write one reading to the debug log, tagged with what just happened and what is running.
pub fn log(event: &str, detail: &str) {
    if let Some(s) = read() {
        crate::debuglog::info(format!("stats ({event}): {}; {detail}", format_stat(&s)));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn read() -> Option<ProcStat> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let value = |key: &str| status.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok());
    let resident = value("VmRSS:")?;
    let private = value("RssAnon:").map_or(resident, |anon| anon + value("VmSwap:").unwrap_or(0));
    Some(ProcStat {
        private: private * 1024,
        resident: resident * 1024,
        handles: std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count() as u32),
        gdi: None,
        user: None,
        threads: value("Threads:").map(|t| t as u32),
    })
}

#[cfg(windows)]
pub fn read() -> Option<ProcStat> {
    win::read()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
pub fn read() -> Option<ProcStat> {
    None
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    use super::ProcStat;

    type Handle = *mut c_void;

    /// `PROCESS_MEMORY_COUNTERS_EX`
    #[repr(C)]
    #[derive(Default)]
    struct MemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    /// `THREADENTRY32`
    #[repr(C)]
    #[derive(Default)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        thread_id: u32,
        owner_process_id: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    const SNAP_THREAD: u32 = 4;
    const GDI_OBJECTS: u32 = 0;
    const USER_OBJECTS: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn GetCurrentProcessId() -> u32;
        fn K32GetProcessMemoryInfo(process: Handle, counters: *mut MemoryCounters, size: u32) -> i32;
        fn GetProcessHandleCount(process: Handle, count: *mut u32) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetGuiResources(process: Handle, flags: u32) -> u32;
    }

    pub fn read() -> Option<ProcStat> {
        let size = std::mem::size_of::<MemoryCounters>() as u32;
        let mut memory = MemoryCounters { cb: size, ..Default::default() };
        let mut handles = 0u32;
        // SAFETY: the pseudo handle of this process is always valid; the out pointers point to live
        // values of the size that is passed.
        unsafe {
            let process = GetCurrentProcess();
            if K32GetProcessMemoryInfo(process, &mut memory, size) == 0 {
                return None;
            }
            let counted = GetProcessHandleCount(process, &mut handles) != 0;
            Some(ProcStat {
                private: memory.private as u64,
                resident: memory.working_set as u64,
                handles: counted.then_some(handles),
                gdi: Some(GetGuiResources(process, GDI_OBJECTS)),
                user: Some(GetGuiResources(process, USER_OBJECTS)),
                threads: threads(),
            })
        }
    }

    fn threads() -> Option<u32> {
        // SAFETY: the snapshot handle is checked and closed; `entry` carries its own size.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(SNAP_THREAD, 0);
            if snapshot as isize == -1 {
                return None;
            }
            let mut entry = ThreadEntry { size: std::mem::size_of::<ThreadEntry>() as u32, ..Default::default() };
            let (me, mut count) = (GetCurrentProcessId(), 0);
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                count += u32::from(entry.owner_process_id == me);
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            Some(count)
        }
    }
}
