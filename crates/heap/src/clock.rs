//! Whether the system keeps its clock right, as the kernel says it (here because asking is a C call, and this is the
//! crate that makes those).

/// The kernel's largest error for a clock that is kept right, in microseconds: the rule `timedatectl` goes by.
#[cfg(target_os = "linux")]
const MAX_ERROR_US: i64 = 16_000_000;

/// Whether something (an NTP daemon of this machine, or of the host of this container) keeps the system clock right
/// now. `None`: the system does not say. Only asks; changes nothing.
pub fn clock_synced() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: all zero is a valid `timex` (numbers only), and its `modes` 0 asks without changing anything; the
        // call writes into it alone.
        #[allow(unsafe_code)]
        let (r, max_error) = unsafe {
            let mut t: libc::timex = std::mem::zeroed();
            let r = libc::adjtimex(&mut t);
            (r, t.maxerror)
        };
        #[allow(clippy::useless_conversion)]
        let max_error = i64::from(max_error);
        (r >= 0).then_some(max_error < MAX_ERROR_US)
    }
    #[cfg(not(target_os = "linux"))]
    None
}
