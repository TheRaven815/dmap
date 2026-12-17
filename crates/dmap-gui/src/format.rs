//! Formatting helpers for byte sizes (respecting the active [`SizeUnit`]), counts, percentages,
//! durations, and timestamps.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use dmap_core::{
    SizeUnit, format_bytes_with_unit, format_count as core_format_count, format_mtime_utc,
    format_signed_bytes_with_unit,
};

static ACTIVE_SIZE_UNIT: AtomicU8 = AtomicU8::new(0);

fn encode_unit(unit: SizeUnit) -> u8 {
    match unit {
        SizeUnit::BinaryIec => 0,
        SizeUnit::DecimalSi => 1,
        SizeUnit::WindowsBinary => 2,
    }
}

fn decode_unit(raw: u8) -> SizeUnit {
    match raw {
        1 => SizeUnit::DecimalSi,
        2 => SizeUnit::WindowsBinary,
        _ => SizeUnit::BinaryIec,
    }
}

/// Sets the process-wide display [`SizeUnit`] used by [`format_bytes`] and [`format_signed_bytes`].
#[inline]
pub fn set_active_size_unit(unit: SizeUnit) {
    ACTIVE_SIZE_UNIT.store(encode_unit(unit), Ordering::Relaxed);
}

/// Returns the currently active display [`SizeUnit`].
#[inline]
pub fn active_size_unit() -> SizeUnit {
    decode_unit(ACTIVE_SIZE_UNIT.load(Ordering::Relaxed))
}

/// Formats a byte count using the currently active [`SizeUnit`].
#[inline]
pub fn format_bytes(bytes: u64) -> String {
    format_bytes_with_unit(bytes, active_size_unit())
}

/// Formats a signed byte delta (`+1.25 GiB` / `-420.0 MiB`) using the active [`SizeUnit`].
#[inline]
pub fn format_signed_bytes(delta: i64) -> String {
    format_signed_bytes_with_unit(delta, active_size_unit())
}

/// Formats an integer with ASCII thousands separators (e.g. `1,234,567`).
#[inline]
pub fn format_count(value: u64) -> String {
    core_format_count(value)
}

/// Formats a percentage in `0.0..=100.0` cleanly for narrow table columns.
pub fn format_percentage(pct: f64) -> String {
    if !pct.is_finite() || pct <= 0.0 {
        return "0.0%".to_string();
    }
    if pct < 0.05 {
        return "<0.1%".to_string();
    }
    if pct >= 99.95 {
        return "100.0%".to_string();
    }
    format!("{pct:.1}%")
}

/// Formats an elapsed [`Duration`] concisely for the status bar.
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else if secs < 60.0 {
        format!("{secs:.2} s")
    } else {
        let total_secs = d.as_secs();
        let mins = total_secs / 60;
        let rem = total_secs % 60;
        format!("{mins}m {rem:02}s")
    }
}

/// Formats a Unix epoch timestamp (seconds since 1970-01-01 UTC) as `YYYY-MM-DD HH:MM`.
#[inline]
pub fn format_mtime(unix_secs: i64) -> String {
    format_mtime_utc(unix_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_accurately_across_units() {
        assert_eq!(format_bytes_with_unit(0, SizeUnit::BinaryIec), "0 B");
        assert_eq!(format_bytes_with_unit(512, SizeUnit::BinaryIec), "512 B");
        assert_eq!(
            format_bytes_with_unit(1024, SizeUnit::BinaryIec),
            "1.00 KiB"
        );
        assert_eq!(
            format_bytes_with_unit(1536, SizeUnit::BinaryIec),
            "1.50 KiB"
        );
        assert_eq!(
            format_bytes_with_unit(512 * 1024, SizeUnit::BinaryIec),
            "512.0 KiB"
        );
        assert_eq!(
            format_bytes_with_unit(1024 * 1024 * 1024, SizeUnit::BinaryIec),
            "1.00 GiB"
        );
        assert_eq!(
            format_bytes_with_unit(1_000_000_000, SizeUnit::DecimalSi),
            "1.00 GB"
        );
        assert_eq!(
            format_bytes_with_unit(1024 * 1024 * 1024, SizeUnit::WindowsBinary),
            "1.00 GB"
        );
    }

    #[test]
    fn formats_counts_with_commas() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(1_234_567), "1,234,567");
    }

    #[test]
    fn formats_unix_timestamps() {
        assert_eq!(format_mtime(0), "—");
        assert_eq!(format_mtime(1_709_210_040), "2024-02-29 12:34");
        assert_eq!(format_mtime(60), "1970-01-01 00:01");
    }
}
