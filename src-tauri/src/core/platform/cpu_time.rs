//! CPU time used by the process.

use std::time::Duration;

/// User-mode CPU time of the whole process since it started, summed over its
/// threads; `None` where the platform does not report it.
///
/// Compared with the time threads spent on a piece of work, it tells how much
/// of that time they were computing rather than waiting inside the kernel,
/// for a device or for a lock. The operating system accounts it in clock
/// ticks (1/64 s on Windows), so only differences over about a second of CPU
/// time are meaningful.
#[cfg(windows)]
pub fn process_user_time() -> Option<Duration> {
    use winapi::shared::minwindef::FILETIME;
    use winapi::um::processthreadsapi::{GetCurrentProcess, GetProcessTimes};

    let unset = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (unset, unset, unset, unset);
    // SAFETY: the pseudo handle of the current process is always valid, and
    // the four pointers are valid for writes for the duration of the call.
    let read = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if read == 0 {
        return None;
    }
    // A FILETIME counts 100 ns intervals.
    let intervals = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
    Some(Duration::from_nanos(intervals.saturating_mul(100)))
}

/// See the Windows definition.
#[cfg(unix)]
pub fn process_user_time() -> Option<Duration> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `getrusage` writes a whole `rusage` through the pointer and
    // reports failure through its return value.
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if status != 0 {
        return None;
    }
    // SAFETY: the call succeeded, so the structure is initialized.
    let user = unsafe { usage.assume_init() }.ru_utime;
    let seconds = u64::try_from(user.tv_sec).ok()?;
    let microseconds = u32::try_from(user.tv_usec).ok()?;
    Some(Duration::from_secs(seconds) + Duration::from_micros(u64::from(microseconds)))
}

/// See the Windows definition.
#[cfg(not(any(windows, unix)))]
pub fn process_user_time() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::process_user_time;
    use std::time::{Duration, Instant};

    #[test]
    fn user_time_advances_while_the_process_computes() {
        let Some(before) = process_user_time() else {
            return;
        };
        // Compute for a quarter of a second: several clock ticks on every
        // platform that reports CPU time.
        let started = Instant::now();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        while started.elapsed() < Duration::from_millis(250) {
            for _ in 0..10_000 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
            }
            std::hint::black_box(state);
        }
        let after = process_user_time().expect("the clock was readable a moment ago");
        assert!(after > before, "{before:?} -> {after:?}");
    }
}
