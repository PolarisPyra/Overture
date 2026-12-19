//! Startup timing for diagnosing slow launches.
//!
//! Set `OVERTURE_TRACE_STARTUP` to print each phase's time since launch to stderr.

// Rust guideline compliant 2026-10-09

use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();

/// Starts the startup clock; later calls keep the first time.
///
/// When `OVERTURE_TRACE_STARTUP` holds the launch time in Unix milliseconds,
/// as from `date +%s%3N`, times count from the launch instead, so they include
/// loading the executable and its libraries.
pub fn begin() {
    START.get_or_init(|| {
        let now = Instant::now();
        let launched = std::env::var("OVERTURE_TRACE_STARTUP")
            .ok()
            .and_then(|value| value.parse::<u128>().ok());
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .ok();
        match (launched, since_epoch) {
            (Some(launched), Some(epoch)) if epoch >= launched => {
                let ago = u64::try_from(epoch - launched).unwrap_or(0);
                now.checked_sub(std::time::Duration::from_millis(ago))
                    .unwrap_or(now)
            }
            _ => now,
        }
    });
}

/// Logs gaps over 40 ms between frames in the first seconds when tracing is on.
///
/// Returns whether the caller should request another frame to keep measuring.
pub fn frame() -> bool {
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    if !*ENABLED.get_or_init(|| std::env::var_os("OVERTURE_TRACE_STARTUP").is_some()) {
        return false;
    }
    let now = Instant::now();
    begin();
    let start = START.get().copied().unwrap_or(now);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(previous) = last.replace(now) {
        let gap = now - previous;
        if gap.as_millis() > 40 {
            mark(&format!("frame stalled {} ms", gap.as_millis()));
        }
    }
    (now - start).as_secs() < 6
}

/// Logs the first covers decoded, to show when artwork fills in.
pub fn cover_decoded() {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if count <= 3 || count.is_multiple_of(10) && count <= 60 {
        mark(&format!("cover {count} decoded"));
    }
}

/// Prints `label` with the milliseconds since [`begin`] when tracing is on.
pub fn mark(label: &str) {
    if !*ENABLED.get_or_init(|| std::env::var_os("OVERTURE_TRACE_STARTUP").is_some()) {
        return;
    }
    begin();
    let start = START.get().copied().unwrap_or_else(Instant::now);
    eprintln!(
        "[startup] {:>8.1} ms  {label}",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

/// Prints log records from GPUI and the libraries as trace lines.
struct TraceLogger;

impl log::Log for TraceLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            mark(&format!(
                "log {} {}: {}",
                record.level(),
                record.target(),
                record.args()
            ));
        }
    }

    fn flush(&self) {}
}

/// Routes library log records into the trace when tracing is on.
pub fn install_logger() {
    static LOGGER: TraceLogger = TraceLogger;
    if std::env::var_os("OVERTURE_TRACE_STARTUP").is_some() && log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}
