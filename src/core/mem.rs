//! Low-level OS allocator & working-set hints to keep resident RAM tight after
//! short-lived image decodes, JSON bursts, and hide-to-tray transitions without
//! adding extra allocator crates.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const M_TRIM_THRESHOLD: i32 = -1;
    const M_TOP_PAD: i32 = -2;
    const M_MMAP_THRESHOLD: i32 = -3;
    const M_ARENA_MAX: i32 = -8;
    const TRIM_THRESHOLD_BYTES: i32 = 32 * 1024;
    /// 32 KB mmap threshold ensures 96x96 (36 KB) and 128x128 (64 KB) decoded RGBA buffers
    /// plus JPEG scratch allocations munmap directly back to the OS kernel on drop instead
    /// of fragmenting glibc's brk heap during long Home scroll sessions.
    const MMAP_THRESHOLD_BYTES: i32 = 32 * 1024;
    const TRIM_MIN_INTERVAL: Duration = Duration::from_millis(600);

    static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);

    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    pub fn configure_allocator() {
        // SAFETY: Standard glibc tuning calls invoked once at startup before worker threads spawn.
        // - `M_ARENA_MAX = 2` isolates Tokio's temporary 4-8 MB JSON/decode allocations onto Arena #2
        //   so live UI allocations on `main_arena` never pin high-water JSON holes; once the UI
        //   thread clones compact parsed results onto `main_arena` and drops the worker's copy,
        //   `malloc_trim(0)` reclaims the entire worker arena back to Linux.
        // - `M_MMAP_THRESHOLD = 32 KB` disables dynamic mmap-threshold inflation so >= 32 KB
        //   buffers (audio ringbuf, JSON payloads, 96/128/256px RGBA thumbs) munmap immediately.
        // - `M_TOP_PAD = 0` & `M_TRIM_THRESHOLD = 32 KB` release top-of-heap pages aggressively.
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

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const TRIM_MIN_INTERVAL: Duration = Duration::from_millis(750);

    static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessHeap() -> *mut c_void;
        fn HeapCompact(h_heap: *mut c_void, dw_flags: u32) -> usize;
        fn GetCurrentProcess() -> *mut c_void;
        fn SetProcessWorkingSetSize(
            h_process: *mut c_void,
            dw_minimum_working_set_size: usize,
            dw_maximum_working_set_size: usize,
        ) -> i32;
    }

    pub fn configure_allocator() {}

    /// Coalesces free blocks and decommits empty segments from the default Win32 process heap
    /// without incurring working-set page faults during active playback.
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
            // SAFETY: `GetProcessHeap` returns the thread-safe default process heap handle;
            // `HeapCompact` with flags = 0 safely coalesces and decommits unused heap segments.
            unsafe {
                let heap = GetProcessHeap();
                if !heap.is_null() {
                    let _ = HeapCompact(heap, 0);
                }
            }
        }
    }

    /// Compacts the Win32 process heap and trims inactive pages from the process working set
    /// (invoked on hide-to-tray, pause, stop, and end of startup/transfer bursts).
    pub fn trim_heap_now() {
        {
            let mut guard = LAST_TRIM.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(Instant::now());
        }
        // SAFETY: `HeapCompact` compacts free process heap blocks and
        // `SetProcessWorkingSetSize(current, usize::MAX, usize::MAX)` is the documented
        // Win32 call to trim unused pages from the process working set.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                let _ = HeapCompact(heap, 0);
            }
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "windows")))]
mod imp {
    pub fn configure_allocator() {}
    pub fn trim_heap() {}
    pub fn trim_heap_now() {}
}

pub use imp::{configure_allocator, trim_heap, trim_heap_now};
