//! Keeps the heap from holding memory the app has already freed.
//!
//! glibc gives each thread that allocates its own arena, up to eight per core,
//! and returns little of an arena's free space to the system. Overture decodes
//! covers on many background threads, each briefly holding a full-size image,
//! so on glibc the freed space of a dozen arenas stayed resident: about twice
//! the memory actually in use. [`limit_heap`] caps the arenas, sends large
//! blocks straight to and from the system, and trims what is left now and then.
//! On other platforms and C libraries it does nothing.

// Rust guideline compliant 2026-10-09

/// Arenas glibc may create, the main one included.
///
/// Two keep threads from waiting on one lock while bounding how much free
/// space can pile up. glibc's default is eight per core.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const ARENAS: libc::c_int = 2;

/// Blocks this large or larger are mapped for themselves and unmapped when freed.
///
/// A 112 px thumbnail is about 50 KiB and every larger cover, decode buffer and
/// rotated disc frame is past this, so they never stay behind in an arena.
/// Setting it also stops glibc from raising the threshold after each large
/// free, which is what let decode buffers settle in the arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD: libc::c_int = 128 * 1024;

/// How often free space left inside the arenas is handed back to the system.
///
/// A trim takes well under a millisecond on a heap of this size; once every
/// half minute is enough to undo a burst of decoding after a scroll.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const TRIM_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Tunes the allocator to return freed memory, and starts a thread that trims it.
///
/// Call once, first thing in `main`, before other threads allocate: arenas
/// that exist already are not merged.
pub fn limit_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `mallopt` only changes allocator parameters; it takes plain
        // integers and is safe to call at any time, from any thread.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENAS);
            libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD);
        }
        let _ = std::thread::Builder::new()
            .name("overture-trim".into())
            .stack_size(64 * 1024)
            .spawn(|| {
                loop {
                    std::thread::sleep(TRIM_EVERY);
                    trim();
                }
            });
    }
}

/// Hands free space at the end of each arena and in whole free pages back to the system.
///
/// Worth calling after a burst of large frees, such as leaving a page of covers.
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim` walks the allocator's own free lists under its
        // locks; it is thread-safe and reads no memory of ours.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}
