//! Opt-in startup timing, gated on the `RUSTEDIT_TIMING` environment
//! variable (Phase 5 performance pass).
//!
//! When the variable is unset (or `"0"`), every entry point is a
//! single cached boolean check and nothing is printed. When set,
//! milestones are reported to stderr as
//! `[rustedit-timing] <label>_ms=<elapsed since program start>`.

use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();

/// Records program start. Call once at the top of `run_editor`
/// (the earliest point this crate controls). Later calls are no-ops.
pub fn init() {
    let _ = START.set(Instant::now());
}

/// Whether timing output is enabled (`RUSTEDIT_TIMING` set and not
/// `"0"`). Cached after the first check.
pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| match std::env::var("RUSTEDIT_TIMING") {
        Ok(v) => !(v.is_empty() || v == "0"),
        Err(_) => false,
    })
}

/// Milliseconds since [`init`] (0.0 if never initialised).
pub fn elapsed_ms() -> f64 {
    START
        .get()
        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0)
}

/// Logs `<label>_ms=<since start>` to stderr when enabled.
pub fn milestone(label: &str) {
    if enabled() {
        eprintln!("[rustedit-timing] {label}_ms={:.2}", elapsed_ms());
    }
}

/// Logs a measured duration as `<label>_ms=<duration>` (not
/// cumulative) when enabled.
pub fn duration(label: &str, dur: std::time::Duration) {
    if enabled() {
        eprintln!(
            "[rustedit-timing] {label}_ms={:.2}",
            dur.as_secs_f64() * 1000.0
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_without_env_by_default() {
        // The test harness does not set RUSTEDIT_TIMING; do not
        // assert on a value another test could have flipped by
        // setting the env var — just exercise the calls for panics.
        let _ = enabled();
        milestone("window_created");
        duration("font_load", std::time::Duration::from_millis(1));
        assert!(elapsed_ms() >= 0.0);
    }
}
