use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Returns monotonic elapsed seconds since audio subsystem start (sub-microsecond precision).
pub fn now_secs() -> f64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Converts a `cpal::StreamInstant` relative to a captured `(now_instant, now_stream)` pair.
pub fn stream_instant_to_secs(
    target: cpal::StreamInstant,
    reference_stream: cpal::StreamInstant,
    reference_secs: f64,
) -> f64 {
    target.checked_duration_since(reference_stream).map_or_else(
        || {
            reference_stream
                .checked_duration_since(target)
                .map_or(reference_secs, |delta| reference_secs - delta.as_secs_f64())
        },
        |delta| reference_secs + delta.as_secs_f64(),
    )
}
