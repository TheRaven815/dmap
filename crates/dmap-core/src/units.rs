//! Shared byte-size unit formatting (IEC binary, SI decimal, Windows binary), count formatting,
//! and UTC timestamp formatting used consistently across `dmap-core`, `dmap-gui`, and `dmap-cli`.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Preferred display standard for formatting byte sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SizeUnit {
    /// Binary IEC base-1024 units (`B`, `KiB`, `MiB`, `GiB`, `TiB`, `PiB`).
    #[default]
    BinaryIec,
    /// Decimal SI base-1000 units (`B`, `KB`, `MB`, `GB`, `TB`, `PB`).
    DecimalSi,
    /// Windows Explorer style base-1024 units (`B`, `KB`, `MB`, `GB`, `TB`, `PB`).
    WindowsBinary,
}

impl SizeUnit {
    /// All available size unit options in UI display order.
    pub const ALL: [Self; 3] = [Self::BinaryIec, Self::DecimalSi, Self::WindowsBinary];

    /// Numeric divisor base (`1024.0` for binary standards, `1000.0` for decimal SI).
    #[inline]
    pub const fn base(self) -> f64 {
        match self {
            Self::BinaryIec | Self::WindowsBinary => 1024.0,
            Self::DecimalSi => 1000.0,
        }
    }

    /// Integer threshold below which raw bytes (`B`) are displayed.
    #[inline]
    pub const fn byte_threshold(self) -> u64 {
        match self {
            Self::BinaryIec | Self::WindowsBinary => 1024,
            Self::DecimalSi => 1000,
        }
    }

    /// Unit suffixes from bytes up to petabytes.
    #[inline]
    pub const fn suffixes(self) -> [&'static str; 6] {
        match self {
            Self::BinaryIec => ["B", "KiB", "MiB", "GiB", "TiB", "PiB"],
            Self::DecimalSi | Self::WindowsBinary => ["B", "KB", "MB", "GB", "TB", "PB"],
        }
    }

    /// Human-readable label for UI dropdowns and settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::BinaryIec => "IEC İkili (KiB / MiB / GiB — 1024)",
            Self::DecimalSi => "SI Ondalık (KB / MB / GB — 1000)",
            Self::WindowsBinary => "Windows Stili (KB / MB / GB — 1024)",
        }
    }

    /// Short CLI/compact badge label.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::BinaryIec => "IEC",
            Self::DecimalSi => "SI",
            Self::WindowsBinary => "Win",
        }
    }

    /// Parses CLI strings (`iec`, `si`, `win`, `windows`, `binary`, `decimal`).
    pub fn parse_cli(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "iec" | "binary" | "bin" | "kib" => Some(Self::BinaryIec),
            "si" | "decimal" | "dec" | "metric" => Some(Self::DecimalSi),
            "win" | "windows" | "explorer" => Some(Self::WindowsBinary),
            _ => None,
        }
    }
}

impl fmt::Display for SizeUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_label())
    }
}

/// Formats an unsigned byte count according to `unit`.
pub fn format_bytes_with_unit(bytes: u64, unit: SizeUnit) -> String {
    let suffixes = unit.suffixes();
    if bytes < unit.byte_threshold() {
        return format!("{bytes} B");
    }
    let base = unit.base();
    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= base && idx + 1 < suffixes.len() {
        value /= base;
        idx += 1;
    }
    if value >= 100.0 {
        format!("{value:.1} {}", suffixes[idx])
    } else {
        format!("{value:.2} {}", suffixes[idx])
    }
}

/// Formats a signed byte delta with an explicit `+` / `-` sign (e.g. `+1.42 GiB`, `-512.0 MiB`, `0 B`).
pub fn format_signed_bytes_with_unit(delta: i64, unit: SizeUnit) -> String {
    if delta == 0 {
        return "0 B".to_string();
    }
    let abs = delta.unsigned_abs();
    let formatted = format_bytes_with_unit(abs, unit);
    if delta > 0 {
        format!("+{formatted}")
    } else {
        format!("-{formatted}")
    }
}

/// Formats an unsigned integer with ASCII comma thousands separators (`1,234,567`).
pub fn format_count(value: u64) -> String {
    let raw = value.to_string();
    let len = raw.len();
    if len <= 3 {
        return raw;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in raw.bytes().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch as char);
    }
    out
}

/// Formats a Unix epoch timestamp (seconds since 1970-01-01 UTC) as `YYYY-MM-DD HH:MM`.
/// Returns `"—"` if `unix_secs <= 0`.
pub fn format_mtime_utc(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "—".to_string();
    }
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Formats a Unix epoch timestamp as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`), or `""` if `<= 0`.
pub fn format_iso8601_utc(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Current wall-clock UTC Unix timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Converts days since 1970-01-01 to `(year, month, day)` in the proleptic Gregorian calendar
/// (Howard Hinnant's branchless algorithm).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_all_three_size_units() {
        assert_eq!(format_bytes_with_unit(1000, SizeUnit::BinaryIec), "1000 B");
        assert_eq!(format_bytes_with_unit(1000, SizeUnit::DecimalSi), "1.00 KB");
        assert_eq!(
            format_bytes_with_unit(1000, SizeUnit::WindowsBinary),
            "1000 B"
        );

        assert_eq!(
            format_bytes_with_unit(1024 * 1024, SizeUnit::BinaryIec),
            "1.00 MiB"
        );
        assert_eq!(
            format_bytes_with_unit(1024 * 1024, SizeUnit::WindowsBinary),
            "1.00 MB"
        );
        assert_eq!(
            format_bytes_with_unit(1_000_000, SizeUnit::DecimalSi),
            "1.00 MB"
        );
    }

    #[test]
    fn formats_signed_deltas_cleanly() {
        assert_eq!(format_signed_bytes_with_unit(0, SizeUnit::BinaryIec), "0 B");
        assert_eq!(
            format_signed_bytes_with_unit(2048, SizeUnit::BinaryIec),
            "+2.00 KiB"
        );
        assert_eq!(
            format_signed_bytes_with_unit(-5_000_000, SizeUnit::DecimalSi),
            "-5.00 MB"
        );
    }

    #[test]
    fn formats_iso_timestamp() {
        assert_eq!(format_iso8601_utc(0), "");
        assert_eq!(format_iso8601_utc(1_709_210_040), "2024-02-29T12:34:00Z");
    }
}
