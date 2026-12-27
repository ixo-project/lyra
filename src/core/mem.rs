//! Low-level OS allocator hints to keep Linux glibc RSS tight after short-lived
//! image decodes and JSON bursts without adding extra allocator crates.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const M_ARENA_MAX: i32 = -8;
    const TRIM_MIN_INTERVAL: Duration = Duration::from_secs(2);

    static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);

    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    pub fn configure_allocator() {
        // SAFETY: `mallopt(M_ARENA_MAX, 2)` is a standard glibc tuning call invoked once
        // at process startup before worker threads spawn, capping per-thread heap arenas.
        unsafe {
            let _ = mallopt(M_ARENA_MAX, 2);
        }
    }

    pub fn trim_heap() {
        let should_trim = {
            let mut guard = LAST_TRIM.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if guard.is_none_or(|prev| now.duration_since(prev) >= TRIM_MIN_INTERVAL) {
                *guard = Some(now);
                true
            } else {
                false
            }
        };
        if should_trim {
            // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free top-of-heap
            // pages back to the OS kernel without affecting live allocations.
            unsafe {
                let _ = malloc_trim(0);
            }
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod imp {
    pub fn configure_allocator() {}
    pub fn trim_heap() {}
}

pub use imp::{configure_allocator, trim_heap};
