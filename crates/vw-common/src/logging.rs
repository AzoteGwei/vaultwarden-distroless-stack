use tracing_subscriber::{EnvFilter, fmt};

/// Initialize structured logging. Set `LOG_FORMAT=text` for human-readable output,
/// defaults to JSON for structured log aggregation.
pub fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let format = std::env::var("LOG_FORMAT").unwrap_or_else(|_| "json".to_string());

    if format.eq_ignore_ascii_case("text") {
        let _ = fmt().with_env_filter(filter).with_target(true).try_init();
    } else {
        let _ = fmt()
            .json()
            .with_env_filter(filter)
            .with_current_span(false)
            .try_init();
    }
}

/// Return the current effective (uid, gid) of the process.
pub fn current_uid_gid() -> (u32, u32) {
    // SAFETY: geteuid and getegid are pure POSIX syscalls with no invariants.
    unsafe { (libc::geteuid(), libc::getegid()) }
}
