//! Process-level memory telemetry used by the native memory watchdog.
//!
//! The doc LRU estimate is intentionally platform-neutral, but it cannot see
//! allocator, runtime, or GPU-backed process memory. Keep this sampler small
//! and read-only so the watchdog can show both numbers without becoming a
//! second memory-management authority.

/// Soft process footprint budget for the native viewport. This is deliberately
/// separate from the 80 MiB document budget: the UI/runtime baseline consumes
/// memory before a chat document is opened.
pub const PROCESS_MEMORY_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemory {
    /// RSS-style task residency. On macOS this is Mach's resident_size; on
    /// Linux it is the resident page count from /proc/self/statm.
    pub resident_bytes: u64,
    /// macOS physical footprint, which accounts for the memory charged to the
    /// task more closely than resident_size. Unsupported platforms leave this
    /// unset and pressure classification falls back to resident_bytes.
    pub physical_footprint_bytes: Option<u64>,
    pub peak_resident_bytes: u64,
    /// macOS lifetime physical-footprint high-water mark when available.
    pub peak_physical_footprint_bytes: Option<u64>,
}

impl ProcessMemory {
    /// Metric used for whole-process pressure classification.
    pub(crate) fn pressure_bytes(self) -> u64 {
        self.physical_footprint_bytes
            .filter(|bytes| *bytes > 0)
            .unwrap_or(self.resident_bytes)
    }
}

/// Read the current process's resident footprint, physical footprint, and
/// high-water marks.
pub fn sample() -> Option<ProcessMemory> {
    let resident_bytes = resident_memory_bytes()?;
    let peak_resident_bytes = peak_resident_memory_bytes().unwrap_or(resident_bytes);
    let (physical_footprint_bytes, peak_physical_footprint_bytes) = physical_footprint();
    let peak_physical_footprint_bytes = peak_physical_footprint_bytes
        .zip(physical_footprint_bytes)
        .map(|(peak, current)| peak.max(current))
        .or(peak_physical_footprint_bytes);
    Some(ProcessMemory {
        resident_bytes,
        physical_footprint_bytes,
        peak_resident_bytes: peak_resident_bytes.max(resident_bytes),
        peak_physical_footprint_bytes,
    })
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
}

#[cfg(target_os = "macos")]
fn resident_memory_bytes() -> Option<u64> {
    let mut info: libc::mach_task_basic_info = unsafe { std::mem::zeroed() };
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    let status = unsafe {
        libc::task_info(
            mach_task_self_,
            libc::MACH_TASK_BASIC_INFO,
            &mut info as *mut libc::mach_task_basic_info as libc::task_info_t,
            &mut count,
        )
    };
    (status == 0)
        .then_some(unsafe { std::ptr::addr_of!(info.resident_size).read_unaligned() as u64 })
}

#[cfg(target_os = "macos")]
fn physical_footprint() -> (Option<u64>, Option<u64>) {
    // TASK_VM_INFO is the same kernel task accounting family used by macOS
    // footprint tooling. It works for the current task without asking for a
    // task port to another process, and exposes both current and peak charged
    // physical footprint values.
    use mach2::{
        kern_return::KERN_SUCCESS,
        task::task_info,
        task_info::{TASK_VM_INFO, task_info_t, task_vm_info},
        traps::mach_task_self,
    };

    let mut info: task_vm_info = unsafe { std::mem::zeroed() };
    let mut count =
        (std::mem::size_of::<task_vm_info>() / std::mem::size_of::<libc::natural_t>()) as u32;
    let status = unsafe {
        task_info(
            mach_task_self(),
            TASK_VM_INFO,
            &mut info as *mut task_vm_info as task_info_t,
            &mut count,
        )
    };
    if status != KERN_SUCCESS {
        return (None, None);
    }

    let current = unsafe { std::ptr::addr_of!(info.phys_footprint).read_unaligned() as u64 };
    let peak = unsafe { std::ptr::addr_of!(info.ledger_phys_footprint_peak).read_unaligned() };
    (
        (current > 0).then_some(current),
        (peak > 0).then_some(peak as u64),
    )
}

#[cfg(not(target_os = "macos"))]
fn physical_footprint() -> (Option<u64>, Option<u64>) {
    (None, None)
}

#[cfg(target_os = "linux")]
fn resident_memory_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page_size > 0).then_some(resident_pages.saturating_mul(page_size as u64))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn resident_memory_bytes() -> Option<u64> {
    None
}

#[cfg(unix)]
fn peak_resident_memory_bytes() -> Option<u64> {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if status != 0 {
        return None;
    }
    let peak = usage.ru_maxrss as u64;
    #[cfg(target_os = "macos")]
    {
        Some(peak)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Linux and the other BSDs report ru_maxrss in KiB.
        Some(peak.saturating_mul(1024))
    }
}

#[cfg(not(unix))]
fn peak_resident_memory_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::{PROCESS_MEMORY_BUDGET_BYTES, sample};

    #[test]
    fn process_budget_is_distinct_from_document_budget() {
        assert_eq!(PROCESS_MEMORY_BUDGET_BYTES, 256 * 1024 * 1024);
        if let Some(memory) = sample() {
            assert!(memory.resident_bytes > 0);
            assert!(memory.peak_resident_bytes >= memory.resident_bytes);
            assert!(memory.pressure_bytes() > 0);
            #[cfg(target_os = "macos")]
            assert!(memory.physical_footprint_bytes.is_some());
            if let Some(peak) = memory.peak_physical_footprint_bytes {
                assert!(
                    memory
                        .physical_footprint_bytes
                        .is_none_or(|current| peak >= current)
                );
            }
        }
    }

    #[test]
    fn physical_footprint_wins_for_pressure_when_available() {
        let memory = super::ProcessMemory {
            resident_bytes: 300,
            physical_footprint_bytes: Some(100),
            peak_resident_bytes: 300,
            peak_physical_footprint_bytes: Some(100),
        };
        assert_eq!(memory.pressure_bytes(), 100);
    }

    #[test]
    fn pressure_falls_back_to_resident_memory_without_footprint() {
        let memory = super::ProcessMemory {
            resident_bytes: 300,
            physical_footprint_bytes: None,
            peak_resident_bytes: 300,
            peak_physical_footprint_bytes: None,
        };
        assert_eq!(memory.pressure_bytes(), 300);
    }
}
