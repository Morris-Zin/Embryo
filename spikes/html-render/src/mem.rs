use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2},
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

#[derive(Clone, Copy)]
pub struct Sample {
    /// Committed private bytes.
    pub private_mib: f64,
    pub peak_private_mib: f64,
    /// Resident private pages (Task Manager "Memory").
    pub private_ws_mib: f64,
    pub ws_mib: f64,
    pub cpu_ms: f64,
}

pub fn sample() -> Sample {
    const MIB: f64 = 1024.0 * 1024.0;
    unsafe {
        let process = GetCurrentProcess();
        let mut c: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        K32GetProcessMemoryInfo(process, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut a, mut b, mut k, mut u) = (zero, zero, zero, zero);
        GetProcessTimes(process, &mut a, &mut b, &mut k, &mut u);
        let ms = |f: FILETIME| (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 10_000.0;
        Sample {
            private_mib: c.PrivateUsage as f64 / MIB,
            peak_private_mib: c.PeakPagefileUsage as f64 / MIB,
            private_ws_mib: c.PrivateWorkingSetSize as f64 / MIB,
            ws_mib: c.WorkingSetSize as f64 / MIB,
            cpu_ms: ms(k) + ms(u),
        }
    }
}
