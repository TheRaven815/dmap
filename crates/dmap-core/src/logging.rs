use tracing_subscriber::EnvFilter;

/// Initializes structured logging via `tracing-subscriber`.
///
/// Uses the `RUST_LOG` environment variable when present; otherwise falls back to
/// `default_filter` (or `"info"` if `None`). Safe to call multiple times (subsequent
/// calls are no-ops).
pub fn init_logging(default_filter: Option<&str>) {
    let fallback = default_filter.unwrap_or("info");
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(fallback));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(true)
        .try_init();
}
