//! Low-level OS allocator hints to keep Linux glibc RSS tight after short-lived
//! image decodes and JSON bursts without adding extra allocator crates.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const M_TRIM_THRESHOLD: i32 = -1;
    const M_TOP_PAD: i32 = -2;
    const M_MMAP_THRESHOLD: i32 = -3;
    const M_ARENA_MAX: i32 = -8;
    const TRIM_THRESHOLD_BYTES: i32 = 64 * 1024;
    const MMAP_THRESHOLD_BYTES: i32 = 128 * 1024;
    const TRIM_MIN_INTERVAL: Duration = Duration::from_millis(750);

    static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);

    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    pub fn configure_allocator() {
        // SAFETY: Standard glibc tuning calls invoked once at startup before worker threads spawn.
        // - `M_ARENA_MAX = 2` caps per-thread arenas.
        // - `M_MMAP_THRESHOLD = 128 KB` disables dynamic mmap-threshold inflation so >= 128 KB
        //   buffers (audio ringbuf, large JSON, decoded RGBA scratch) munmap immediately on drop.
        // - `M_TOP_PAD = 0` & `M_TRIM_THRESHOLD = 64 KB` release top-of-heap pages aggressively.
        unsafe {
            let _ = mallopt(M_ARENA_MAX, 2);
            let _ = mallopt(M_MMAP_THRESHOLD, MMAP_THRESHOLD_BYTES);
            let _ = mallopt(M_TOP_PAD, 0);
            let _ = mallopt(M_TRIM_THRESHOLD, TRIM_THRESHOLD_BYTES);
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

    /// Unconditionally releases free heap pages back to the OS (used when hiding to tray).
    pub fn trim_heap_now() {
        {
            let mut guard = LAST_TRIM.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(Instant::now());
        }
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and only releases free pages.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod imp {
    pub fn configure_allocator() {}
    pub fn trim_heap() {}
    pub fn trim_heap_now() {}
}

pub use imp::{configure_allocator, trim_heap, trim_heap_now};
