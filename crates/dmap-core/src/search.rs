//! In-memory high-speed search and multi-criteria filtering engine over [`TreeArena`].
//!
//! Supports:
//! - Three text matching modes: case-insensitive **Substring**, **Wildcard / Glob** (`*`, `?`),
//!   and linear-time **Regular Expressions** (`regex`).
//! - Combined filters: minimum/maximum size, files-only / dirs-only, extension list, and last
//!   modified UTC date range.
//! - Cooperative cancellation for responsive debounced background execution on multi-million-node
//!   arenas.
//! - Ancestor-deduplicated total size reporting so matching both a folder and its contents never
//!   double-counts disk space.

use std::time::{Duration, Instant};

use regex::RegexBuilder;

use crate::aggregate::SizeMetric;
use crate::arena::TreeArena;
use crate::ext::ExtId;
use crate::node::{NodeFlags, NodeId};

/// Text matching algorithm used by [`SearchFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchMode {
    /// Case-insensitive substring match (fastest default).
    #[default]
    Substring,
    /// Case-insensitive wildcard/glob pattern supporting `*` and `?`.
    Wildcard,
    /// Case-insensitive regular expression powered by the linear-time `regex` engine.
    Regex,
}

impl SearchMode {
    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Substring => "Alt Dize",
            Self::Wildcard => "Glob (*)",
            Self::Regex => "Regex",
        }
    }
}

/// Restricts search matches by filesystem entry kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NodeKindFilter {
    #[default]
    All,
    FilesOnly,
    DirsOnly,
}

impl NodeKindFilter {
    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::All => "Tümü",
            Self::FilesOnly => "Yalnızca Dosyalar",
            Self::DirsOnly => "Yalnızca Klasörler",
        }
    }
}

/// Complete multi-criteria query executed over a [`TreeArena`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchFilter {
    /// Text query (substring, glob pattern, or regex pattern). Empty matches all names.
    pub query: String,
    /// Text matching mode.
    pub mode: SearchMode,
    /// When `true` (or automatically when `query` contains `/` or `\`), matches against the full
    /// reconstructed path instead of only the entry's basename.
    pub match_full_path: bool,
    /// Restrict results to files, directories, or both.
    pub kind: NodeKindFilter,
    /// Inclusive lower bound in bytes (evaluated against `size_metric`).
    pub min_size: Option<u64>,
    /// Inclusive upper bound in bytes (evaluated against `size_metric`).
    pub max_size: Option<u64>,
    /// Which size field (`Allocated` vs `Logical`) to use for size filtering and default sorting.
    pub size_metric: SizeMetric,
    /// Allowed lowercase extensions without leading `.` (empty = any extension).
    /// Special sentinel `""` or `"[uzantısız]"` matches extensionless files (`ExtId::NONE`).
    pub extensions: Vec<String>,
    /// Inclusive lower bound for `node.mtime` (Unix epoch seconds UTC).
    pub mtime_min: Option<i64>,
    /// Inclusive upper bound for `node.mtime` (Unix epoch seconds UTC).
    pub mtime_max: Option<i64>,
    /// Whether synthetic virtual nodes (`[Free Space]`, `[Unknown / Reserved]`) can match.
    pub include_virtual: bool,
}

impl SearchFilter {
    /// Returns `true` if at least one search text or filter constraint is active.
    pub fn is_active(&self) -> bool {
        !self.query.trim().is_empty()
            || self.kind != NodeKindFilter::All
            || self.min_size.is_some()
            || self.max_size.is_some()
            || !self.extensions.is_empty()
            || self.mtime_min.is_some()
            || self.mtime_max.is_some()
    }

    /// Counts how many structured filters (excluding the primary text query) are currently set.
    pub fn active_filter_count(&self) -> usize {
        let mut count = 0;
        if self.kind != NodeKindFilter::All {
            count += 1;
        }
        if self.min_size.is_some() || self.max_size.is_some() {
            count += 1;
        }
        if !self.extensions.is_empty() {
            count += 1;
        }
        if self.mtime_min.is_some() || self.mtime_max.is_some() {
            count += 1;
        }
        if self.match_full_path {
            count += 1;
        }
        count
    }

    /// Returns `true` if matching must run against each node's full path.
    #[inline]
    pub fn effective_match_full_path(&self) -> bool {
        self.match_full_path || self.query.contains('\\') || self.query.contains('/')
    }
}

/// Aggregated totals for a completed search pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchSummary {
    pub matched_count: usize,
    pub matched_files: usize,
    pub matched_dirs: usize,
    /// Ancestor-deduplicated total allocated bytes across all matched nodes.
    pub total_allocated_bytes: u64,
    /// Ancestor-deduplicated total logical bytes across all matched nodes.
    pub total_logical_bytes: u64,
    pub elapsed: Duration,
}

/// Full output of [`execute_search`].
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    /// Directly matched nodes, sorted descending by `filter.size_metric`.
    pub matches: Vec<NodeId>,
    /// Dense visibility mask of length `arena.len()` containing `true` for every directly matched
    /// node and every ancestor along the path to `arena.root()`.
    pub tree_mask: Vec<bool>,
    /// Match counts and deduplicated byte totals.
    pub summary: SearchSummary,
}

enum CompiledTextMatcher {
    Any,
    SubstringAscii(String),
    SubstringUnicode(String),
    Wildcard(Vec<char>),
    Regex(regex::Regex),
}

impl CompiledTextMatcher {
    fn compile(query: &str, mode: SearchMode) -> std::result::Result<Self, String> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Self::Any);
        }
        match mode {
            SearchMode::Substring => {
                if trimmed.is_ascii() {
                    Ok(Self::SubstringAscii(trimmed.to_ascii_lowercase()))
                } else {
                    Ok(Self::SubstringUnicode(trimmed.to_lowercase()))
                }
            }
            SearchMode::Wildcard => Ok(Self::Wildcard(trimmed.to_lowercase().chars().collect())),
            SearchMode::Regex => RegexBuilder::new(trimmed)
                .case_insensitive(true)
                .size_limit(4 * 1024 * 1024)
                .build()
                .map(Self::Regex)
                .map_err(|err| format!("Geçersiz regex: {err}")),
        }
    }

    #[inline]
    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Any => true,
            Self::SubstringAscii(needle) => contains_ascii_case_insensitive(text, needle),
            Self::SubstringUnicode(needle) => text.to_lowercase().contains(needle.as_str()),
            Self::Wildcard(pat) => wildcard_matches_ci(pat, text),
            Self::Regex(re) => re.is_match(text),
        }
    }
}

/// Executes `filter` over `arena` with cooperative cancellation.
///
/// - Returns `Ok(None)` if `is_cancelled()` triggers before completion.
/// - Returns `Err(message)` if the regex pattern is syntactically invalid.
pub fn execute_search<F>(
    arena: &TreeArena,
    filter: &SearchFilter,
    is_cancelled: F,
) -> std::result::Result<Option<SearchOutcome>, String>
where
    F: Fn() -> bool,
{
    let started = Instant::now();
    let matcher = CompiledTextMatcher::compile(&filter.query, filter.mode)?;

    if arena.is_empty() || !filter.is_active() {
        return Ok(Some(SearchOutcome {
            matches: Vec::new(),
            tree_mask: Vec::new(),
            summary: SearchSummary {
                elapsed: started.elapsed(),
                ..SearchSummary::default()
            },
        }));
    }

    // Pre-resolve extension names to `ExtId`s once so per-node filtering is an O(1) u16 check.
    let mut allowed_exts: Vec<ExtId> = Vec::new();
    let has_ext_filter = !filter.extensions.is_empty();
    if has_ext_filter {
        let interner = arena.extensions();
        for raw in &filter.extensions {
            let norm = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if norm.is_empty() || norm == "[uzantısız]" || norm == "none" || norm == "[none]" {
                if !allowed_exts.contains(&ExtId::NONE) {
                    allowed_exts.push(ExtId::NONE);
                }
            } else if let Some(id) = interner.get(&norm)
                && !allowed_exts.contains(&id)
            {
                allowed_exts.push(id);
            }
        }
        // If user filtered by extensions that do not exist anywhere in this arena, return 0 hits fast.
        if allowed_exts.is_empty() {
            return Ok(Some(SearchOutcome {
                matches: Vec::new(),
                tree_mask: vec![false; arena.len()],
                summary: SearchSummary {
                    elapsed: started.elapsed(),
                    ..SearchSummary::default()
                },
            }));
        }
    }

    let n = arena.len();
    let full_path_mode = filter.effective_match_full_path();
    let metric = filter.size_metric;
    let mut direct_match = vec![false; n];
    let mut matches: Vec<NodeId> = Vec::new();
    let mut matched_files: usize = 0;
    let mut matched_dirs: usize = 0;

    for (idx, matched_slot) in direct_match.iter_mut().enumerate() {
        if (idx & 0xFFF) == 0 && is_cancelled() {
            return Ok(None);
        }

        let id = NodeId(idx as u32);
        let node = &arena[id];

        if node.flags.contains(NodeFlags::DELETED) {
            continue;
        }
        if !filter.include_virtual && node.is_virtual() {
            continue;
        }

        let is_dir = node.is_dir();
        match filter.kind {
            NodeKindFilter::All => {}
            NodeKindFilter::FilesOnly if is_dir => continue,
            NodeKindFilter::DirsOnly if !is_dir => continue,
            _ => {}
        }

        if has_ext_filter {
            // Extension filters apply to files only (unless the user explicitly selected DirsOnly,
            // in which case directories never carry file extensions).
            if is_dir || !allowed_exts.contains(&node.ext_id) {
                continue;
            }
        }

        if filter.min_size.is_some() || filter.max_size.is_some() {
            let sz = metric.node_size(node);
            if let Some(min_b) = filter.min_size
                && sz < min_b
            {
                continue;
            }
            if let Some(max_b) = filter.max_size
                && sz > max_b
            {
                continue;
            }
        }

        if filter.mtime_min.is_some() || filter.mtime_max.is_some() {
            if node.mtime <= 0 {
                continue;
            }
            if let Some(min_t) = filter.mtime_min
                && node.mtime < min_t
            {
                continue;
            }
            if let Some(max_t) = filter.mtime_max
                && node.mtime > max_t
            {
                continue;
            }
        }

        // Text match last (most expensive check, especially when full_path_mode is active).
        if !matches!(matcher, CompiledTextMatcher::Any) {
            let matched_text = if full_path_mode {
                let full_path = arena.full_path_string(id);
                matcher.is_match(&full_path)
            } else {
                matcher.is_match(arena.name(id))
            };
            if !matched_text {
                continue;
            }
        }

        *matched_slot = true;
        matches.push(id);
        if is_dir {
            matched_dirs += 1;
        } else {
            matched_files += 1;
        }
    }

    if is_cancelled() {
        return Ok(None);
    }

    // Build tree visibility mask (all matches + ancestors) and compute ancestor-deduplicated byte totals.
    let mut tree_mask = vec![false; n];
    let mut total_allocated_bytes: u64 = 0;
    let mut total_logical_bytes: u64 = 0;

    for (i, &id) in matches.iter().enumerate() {
        if (i & 0xFFF) == 0 && is_cancelled() {
            return Ok(None);
        }

        // Check whether any strict ancestor was also directly matched (prevents double-counting).
        let mut has_matched_ancestor = false;
        let mut curr = arena[id].parent;
        let mut guard = 0usize;
        while curr.is_some() && guard < 4096 {
            guard += 1;
            let ci = curr.index();
            if ci >= n {
                break;
            }
            if direct_match[ci] {
                has_matched_ancestor = true;
                break;
            }
            curr = arena[curr].parent;
        }

        if !has_matched_ancestor && !arena[id].is_hard_link_dup() {
            total_allocated_bytes = total_allocated_bytes.saturating_add(arena[id].allocated_size);
            total_logical_bytes = total_logical_bytes.saturating_add(arena[id].logical_size);
        }

        // Mark node and propagate ancestor chain into `tree_mask`.
        let mut mark = id;
        let mut mguard = 0usize;
        while mark.is_some() && mguard < 4096 {
            mguard += 1;
            let mi = mark.index();
            if mi >= n || tree_mask[mi] {
                break;
            }
            tree_mask[mi] = true;
            mark = arena[mark].parent;
        }
    }

    if is_cancelled() {
        return Ok(None);
    }

    // Sort matches descending by active size metric for immediate high-impact triage.
    matches.sort_unstable_by(|&a, &b| {
        let na = &arena[a];
        let nb = &arena[b];
        metric
            .node_size(nb)
            .cmp(&metric.node_size(na))
            .then_with(|| nb.logical_size.cmp(&na.logical_size))
            .then_with(|| a.cmp(&b))
    });

    Ok(Some(SearchOutcome {
        summary: SearchSummary {
            matched_count: matches.len(),
            matched_files,
            matched_dirs,
            total_allocated_bytes,
            total_logical_bytes,
            elapsed: started.elapsed(),
        },
        matches,
        tree_mask,
    }))
}

/// Fast ASCII case-insensitive substring check (`needle_lower` must already be ASCII lowercase).
#[inline]
pub fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len())
        .any(|w| w.iter().zip(n.iter()).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

/// Linear-time case-insensitive wildcard/glob matcher (`*` matches 0+ chars, `?` matches 1 char).
///
/// `pat_lower` must already be lowercased.
pub fn wildcard_matches_ci(pat_lower: &[char], text: &str) -> bool {
    let text_chars: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < text_chars.len() {
        if pi < pat_lower.len() && (pat_lower[pi] == '?' || pat_lower[pi] == text_chars[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat_lower.len() && pat_lower[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pat_lower.len() && pat_lower[pi] == '*' {
        pi += 1;
    }
    pi == pat_lower.len()
}

/// Parses a human-friendly byte size string such as `"100 MB"`, `"1.5 GB"`, `"512K"`, `"> 200 MiB"`,
/// or `"4096"`. Empty input returns `Ok(None)`.
pub fn parse_size_input(raw: &str) -> std::result::Result<Option<u64>, String> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['>', '<', '='])
        .trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',' && c != '_')
        .unwrap_or(trimmed.len());
    let num_part = trimmed[..split_idx].replace('_', "").replace(',', ".");
    let unit_part = trimmed[split_idx..].trim().to_ascii_lowercase();

    let value: f64 = num_part
        .parse()
        .map_err(|_| format!("Geçersiz boyut sayısı: '{raw}'"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("Boyut negatif olamaz: '{raw}'"));
    }

    let multiplier: f64 = match unit_part.as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        other => return Err(format!("Bilinmeyen boyut birimi: '{other}' (B, KB, MB, GB, TB)")),
    };

    let bytes = (value * multiplier).round();
    if !bytes.is_finite() || bytes > u64::MAX as f64 {
        return Err(format!("Boyut çok büyük: '{raw}'"));
    }
    Ok(Some(bytes as u64))
}

/// Parses a comma/semicolon/space-separated extension filter string (e.g. `"mp4, .mkv; iso"`)
/// into normalized lowercase extension tokens without leading dots.
pub fn parse_extensions_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', ';', ' ', '\t']) {
        let token = part.trim().trim_start_matches('.').to_ascii_lowercase();
        if !token.is_empty() && !out.contains(&token) {
            out.push(token);
        }
    }
    out
}

/// Parses an ISO date string (`YYYY-MM-DD`) into UTC Unix epoch seconds.
///
/// When `end_of_day` is `false`, returns `00:00:00 UTC`; when `true`, returns `23:59:59 UTC`.
/// Empty input returns `Ok(None)`.
pub fn parse_date_utc(raw: &str, end_of_day: bool) -> std::result::Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut parts = trimmed.split('-');
    let (Some(y_s), Some(m_s), Some(d_s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("Tarih biçimi YYYY-AA-GG olmalıdır: '{raw}'"));
    };

    let year: i64 = y_s
        .parse()
        .map_err(|_| format!("Geçersiz yıl: '{raw}'"))?;
    let month: u32 = m_s
        .parse()
        .map_err(|_| format!("Geçersiz ay: '{raw}'"))?;
    let day: u32 = d_s
        .parse()
        .map_err(|_| format!("Geçersiz gün: '{raw}'"))?;

    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return Err(format!("Geçersiz tarih: '{raw}'"));
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return Err(format!("Geçersiz gün ({day}): '{raw}'"));
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + if end_of_day { 86_399 } else { 0 };
    Ok(Some(secs))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's branchless Gregorian calendar to days-since-Unix-epoch conversion.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeInput;

    fn build_search_arena() -> (TreeArena, NodeId, NodeId, NodeId, NodeId, NodeId, NodeId, NodeId) {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let videos = arena
            .add_node(NodeInput::dir(root, "Videos", 1_700_000_000, NodeFlags::empty()))
            .unwrap();
        let logs = arena
            .add_node(NodeInput::dir(root, "Logs", 1_710_000_000, NodeFlags::empty()))
            .unwrap();
        let movie = arena
            .add_node(NodeInput::file(
                videos,
                "Holiday_2025.mp4",
                250 * 1024 * 1024,
                256 * 1024 * 1024,
                1_740_000_000,
                NodeFlags::empty(),
            ))
            .unwrap();
        let clip = arena
            .add_node(NodeInput::file(
                videos,
                "trailer.mkv",
                50 * 1024 * 1024,
                52 * 1024 * 1024,
                1_720_000_000,
                NodeFlags::empty(),
            ))
            .unwrap();
        let app_log = arena
            .add_node(NodeInput::file(
                logs,
                "service_error.log",
                120 * 1024,
                128 * 1024,
                1_745_000_000,
                NodeFlags::empty(),
            ))
            .unwrap();
        let readme = arena
            .add_node(NodeInput::file(
                logs,
                "README",
                4096,
                4096,
                1_700_000_500,
                NodeFlags::empty(),
            ))
            .unwrap();
        arena.aggregate(SizeMetric::Allocated);
        (arena, root, videos, logs, movie, clip, app_log, readme)
    }

    #[test]
    fn substring_wildcard_and_regex_modes_match_accurately() {
        let (arena, _root, _videos, _logs, movie, clip, app_log, _readme) = build_search_arena();

        // Substring (case-insensitive)
        let f_sub = SearchFilter {
            query: "HOLIDAY".into(),
            mode: SearchMode::Substring,
            ..Default::default()
        };
        let out = execute_search(&arena, &f_sub, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![movie]);
        assert_eq!(out.summary.matched_files, 1);
        assert_eq!(out.summary.matched_dirs, 0);

        // Wildcard (*.log)
        let f_glob = SearchFilter {
            query: "*.LOG".into(),
            mode: SearchMode::Wildcard,
            ..Default::default()
        };
        let out = execute_search(&arena, &f_glob, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![app_log]);

        // Regex (matches .mp4 or .mkv)
        let f_re = SearchFilter {
            query: r"\.(mp4|mkv)$".into(),
            mode: SearchMode::Regex,
            ..Default::default()
        };
        let out = execute_search(&arena, &f_re, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![movie, clip]);

        // Invalid regex reports user-friendly error instead of panicking
        let f_bad = SearchFilter {
            query: "[unclosed".into(),
            mode: SearchMode::Regex,
            ..Default::default()
        };
        assert!(execute_search(&arena, &f_bad, || false).is_err());
    }

    #[test]
    fn combined_size_kind_extension_and_date_filters_work() {
        let (arena, _root, videos, _logs, movie, clip, _app_log, readme) = build_search_arena();

        // Min size > 100 MB, files only
        let f_big = SearchFilter {
            kind: NodeKindFilter::FilesOnly,
            min_size: parse_size_input("> 100 MB").unwrap(),
            ..Default::default()
        };
        let out = execute_search(&arena, &f_big, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![movie]);
        assert_eq!(out.summary.total_allocated_bytes, 256 * 1024 * 1024);

        // Dirs only
        let f_dirs = SearchFilter {
            query: "vid".into(),
            kind: NodeKindFilter::DirsOnly,
            ..Default::default()
        };
        let out = execute_search(&arena, &f_dirs, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![videos]);
        assert_eq!(out.summary.matched_dirs, 1);

        // Extension filter (mkv)
        let f_ext = SearchFilter {
            extensions: parse_extensions_input(".mkv"),
            ..Default::default()
        };
        let out = execute_search(&arena, &f_ext, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![clip]);

        // Extensionless filter ([uzantısız])
        let f_no_ext = SearchFilter {
            extensions: parse_extensions_input("[uzantısız]"),
            ..Default::default()
        };
        let out = execute_search(&arena, &f_no_ext, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![readme]);

        // Date range filter (only files with mtime >= 1_740_000_000)
        let f_date = SearchFilter {
            kind: NodeKindFilter::FilesOnly,
            mtime_min: Some(1_740_000_000),
            mtime_max: Some(1_742_000_000),
            ..Default::default()
        };
        let out = execute_search(&arena, &f_date, || false).unwrap().unwrap();
        assert_eq!(out.matches, vec![movie]);
    }

    #[test]
    fn ancestor_deduplication_prevents_double_counting_total_size() {
        let (arena, _root, videos, _logs, movie, clip, _app_log, _readme) = build_search_arena();

        // Query matches both parent dir "Videos" and children via full path ("Videos\")
        let f_path = SearchFilter {
            query: "Videos".into(),
            match_full_path: true,
            ..Default::default()
        };
        let out = execute_search(&arena, &f_path, || false).unwrap().unwrap();
        assert!(out.matches.contains(&videos));
        assert!(out.matches.contains(&movie));
        assert!(out.matches.contains(&clip));
        assert_eq!(out.summary.matched_dirs, 1);
        assert_eq!(out.summary.matched_files, 2);
        // Total size must equal Videos's allocated size once, NOT 2x!
        assert_eq!(
            out.summary.total_allocated_bytes,
            arena[videos].allocated_size
        );
    }

    #[test]
    fn parses_human_sizes_and_iso_dates() {
        assert_eq!(parse_size_input("").unwrap(), None);
        assert_eq!(parse_size_input("512").unwrap(), Some(512));
        assert_eq!(parse_size_input("100 MB").unwrap(), Some(100 * 1024 * 1024));
        assert_eq!(
            parse_size_input("> 1.5 GB").unwrap(),
            Some((1.5 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
        assert!(parse_size_input("abc MB").is_err());
        assert!(parse_size_input("10 XB").is_err());

        assert_eq!(parse_date_utc("", false).unwrap(), None);
        assert_eq!(parse_date_utc("1970-01-01", false).unwrap(), Some(0));
        assert_eq!(parse_date_utc("1970-01-01", true).unwrap(), Some(86_399));
        // 2024-02-29 is valid leap day; 2023-02-29 is invalid.
        assert!(parse_date_utc("2024-02-29", false).unwrap().is_some());
        assert!(parse_date_utc("2023-02-29", false).is_err());
    }
}
