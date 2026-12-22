//! Sample operating-system counters only during a private scrape.
use std::fmt::Write;

#[cfg(unix)]
pub(super) fn render(out: &mut String) {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(rss) = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .and_then(|line| line.split_whitespace().next()?.parse::<u64>().ok())
    {
        let _ = writeln!(
            out,
            "process_resident_memory_bytes {}",
            rss.saturating_mul(1024)
        );
    }
    #[cfg(target_os = "macos")]
    if let Some(rss) = resident_bytes() {
        let _ = writeln!(out, "process_resident_memory_bytes {rss}");
    }
    let directory = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    if let Ok(entries) = std::fs::read_dir(directory) {
        let _ = writeln!(
            out,
            "process_open_fds {}",
            entries.count().saturating_sub(1)
        );
    }
}

#[cfg(target_os = "macos")]
fn resident_bytes() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of_val(&info) as libc::c_int;
    // SAFETY: The output buffer has the layout and size of the requested task record.
    let written = unsafe {
        libc::proc_pidinfo(
            std::process::id() as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: libproc reported a complete task record for this process.
    Some(unsafe { info.assume_init() }.pti_resident_size)
}

#[cfg(windows)]
pub(super) fn render(out: &mut String) {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{GetCurrentProcess, GetProcessHandleCount},
    };
    let mut info = PROCESS_MEMORY_COUNTERS::default();
    let mut handles = 0u32;
    let size = std::mem::size_of_val(&info) as u32;
    // SAFETY: The current-process pseudo-handle needs no close. Both writable
    // buffers have the Win32 layout and stay alive for the duration of each call.
    let (memory, count) = unsafe {
        let process = GetCurrentProcess();
        (
            K32GetProcessMemoryInfo(process, &mut info, size),
            GetProcessHandleCount(process, &mut handles),
        )
    };
    if memory != 0 {
        let _ = writeln!(out, "process_resident_memory_bytes {}", info.WorkingSetSize);
    }
    if count != 0 {
        let _ = writeln!(out, "process_open_handles {handles}");
    }
}

#[cfg(test)]
#[test]
fn reports_process_memory_on_supported_hosts() {
    let mut text = String::new();
    render(&mut text);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    assert!(text.contains("process_resident_memory_bytes "));
}
