use rustc_hash::FxHashMap;

/// Maximum extension length (in bytes) accepted for interning.
pub const MAX_EXT_LEN: usize = 64;

/// Compact interned identifier for a lowercase file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(transparent)]
pub struct ExtId(pub u16);

impl ExtId {
    /// Sentinel value indicating no file extension (directories or extensionless files).
    pub const NONE: Self = Self(0);

    /// Sentinel value used when the number of distinct extensions exceeds `u16::MAX - 1`.
    pub const OTHER: Self = Self(u16::MAX);

    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Extracts the raw extension slice (without the leading `.`) from a filename.
///
/// Rules:
/// - Leading-dot-only files (`.gitignore`, `.env`) return `None`.
/// - Trailing-dot files (`readme.`) return `None`.
/// - Multi-dot names (`archive.tar.gz`) return the final segment (`gz`).
/// - Extensions longer than [`MAX_EXT_LEN`] or containing ASCII whitespace return `None`.
#[inline]
pub fn extract_extension(filename: &str) -> Option<&str> {
    let dot = filename.rfind('.')?;
    if dot == 0 || dot + 1 >= filename.len() {
        return None;
    }
    let ext = &filename[dot + 1..];
    if ext.len() > MAX_EXT_LEN || ext.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(ext)
}

/// Interner mapping normalized lowercase file extensions to compact [`ExtId`] values.
#[derive(Debug, Clone)]
pub struct ExtInterner {
    /// Index 0 is reserved for [`ExtId::NONE`].
    entries: Vec<Box<str>>,
    lookup: FxHashMap<Box<str>, ExtId>,
}

impl Default for ExtInterner {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtInterner {
    /// Creates a new [`ExtInterner`] with [`ExtId::NONE`] pre-registered at index 0.
    pub fn new() -> Self {
        let mut entries = Vec::with_capacity(128);
        entries.push(Box::<str>::from(""));
        Self {
            entries,
            lookup: FxHashMap::with_capacity_and_hasher(128, Default::default()),
        }
    }

    /// Extracts and interns the extension from a filename.
    #[inline]
    pub fn intern_from_filename(&mut self, filename: &str) -> ExtId {
        match extract_extension(filename) {
            Some(ext) => self.intern(ext),
            None => ExtId::NONE,
        }
    }

    /// Normalizes an extension (strips optional leading `.`, lowercases) and returns its [`ExtId`].
    ///
    /// Uses a zero-allocation stack buffer fast path for ASCII extensions.
    pub fn intern(&mut self, raw_ext: &str) -> ExtId {
        let ext = raw_ext.strip_prefix('.').unwrap_or(raw_ext);
        if ext.is_empty() || ext.len() > MAX_EXT_LEN {
            return ExtId::NONE;
        }

        if ext.is_ascii() {
            let mut stack_buf = [0u8; MAX_EXT_LEN];
            for (dst, src) in stack_buf.iter_mut().zip(ext.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            // SAFETY: ASCII bytes lowercased remain valid UTF-8.
            let lower = std::str::from_utf8(&stack_buf[..ext.len()])
                .expect("ASCII lowercase slice is always valid UTF-8");
            self.intern_normalized(lower)
        } else {
            let lower = ext.to_lowercase();
            if lower.len() > MAX_EXT_LEN {
                return ExtId::NONE;
            }
            self.intern_normalized(&lower)
        }
    }

    fn intern_normalized(&mut self, lower: &str) -> ExtId {
        if let Some(&id) = self.lookup.get(lower) {
            return id;
        }

        // Reserve ExtId::OTHER (u16::MAX) for overflow.
        if self.entries.len() >= u16::MAX as usize {
            return ExtId::OTHER;
        }

        let id = ExtId(self.entries.len() as u16);
        let owned: Box<str> = Box::from(lower);
        self.entries.push(owned.clone());
        self.lookup.insert(owned, id);
        id
    }

    /// Looks up a previously interned extension (optional leading `.` stripped, ASCII-lowercased)
    /// without mutating the interner.
    pub fn get(&self, raw_ext: &str) -> Option<ExtId> {
        let ext = raw_ext.strip_prefix('.').unwrap_or(raw_ext);
        if ext.is_empty() || ext.len() > MAX_EXT_LEN {
            return None;
        }
        if ext.is_ascii() {
            let mut stack_buf = [0u8; MAX_EXT_LEN];
            for (dst, src) in stack_buf.iter_mut().zip(ext.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            let lower = std::str::from_utf8(&stack_buf[..ext.len()])
                .expect("ASCII lowercase slice is always valid UTF-8");
            self.lookup.get(lower).copied()
        } else {
            let lower = ext.to_lowercase();
            self.lookup.get(lower.as_str()).copied()
        }
    }

    /// Resolves an [`ExtId`] back to its normalized lowercase string (without leading `.`).
    #[inline]
    pub fn resolve(&self, id: ExtId) -> Option<&str> {
        if id == ExtId::NONE {
            None
        } else if id == ExtId::OTHER {
            Some("<other>")
        } else {
            self.entries.get(id.index()).map(Box::as_ref)
        }
    }

    /// Number of unique interned extensions (excluding [`ExtId::NONE`]).
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len().saturating_sub(1)
    }

    /// Returns `true` if no extensions have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all interned extensions while keeping [`ExtId::NONE`] reserved.
    pub fn clear(&mut self) {
        self.entries.truncate(1);
        self.lookup.clear();
    }

    /// Returns all raw entries in exact [`ExtId`] order (index 0 is `""` for [`ExtId::NONE`]).
    #[inline]
    pub fn entries(&self) -> &[Box<str>] {
        &self.entries
    }

    /// Reconstructs an [`ExtInterner`] from an ordered extension list (excluding index 0).
    ///
    /// Preserves exact [`ExtId`] numbering for snapshot deserialization.
    pub fn from_ordered_entries(ordered_exts: Vec<String>) -> Self {
        let cap = ordered_exts.len() + 1;
        let mut entries = Vec::with_capacity(cap);
        let mut lookup = FxHashMap::with_capacity_and_hasher(cap, Default::default());
        entries.push(Box::<str>::from(""));
        for ext in ordered_exts {
            if entries.len() >= u16::MAX as usize {
                break;
            }
            let id = ExtId(entries.len() as u16);
            let boxed: Box<str> = ext.into_boxed_str();
            lookup.insert(boxed.clone(), id);
            entries.push(boxed);
        }
        Self { entries, lookup }
    }

    /// Approximate heap memory usage in bytes.
    pub fn memory_bytes(&self) -> usize {
        let entries_vec = self.entries.capacity() * std::mem::size_of::<Box<str>>();
        let strings_bytes: usize = self.entries.iter().map(|s| s.len()).sum();
        let map_table = self.lookup.capacity()
            * (std::mem::size_of::<Box<str>>() + std::mem::size_of::<ExtId>() + 1);
        entries_vec + strings_bytes * 2 + map_table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_extension_cases() {
        assert_eq!(extract_extension("report.PDF"), Some("PDF"));
        assert_eq!(extract_extension("archive.tar.gz"), Some("gz"));
        assert_eq!(extract_extension(".gitignore"), None);
        assert_eq!(extract_extension(".env.local"), Some("local"));
        assert_eq!(extract_extension("Makefile"), None);
        assert_eq!(extract_extension("trailing."), None);
        assert_eq!(extract_extension("not an ext.foo bar"), None);
    }

    #[test]
    fn interner_normalizes_and_deduplicates() {
        let mut interner = ExtInterner::new();
        let a = interner.intern_from_filename("photo.JPG");
        let b = interner.intern_from_filename("other.jpg");
        let c = interner.intern(".JpG");
        let none = interner.intern_from_filename("LICENSE");

        assert_eq!(a, b);
        assert_eq!(b, c);
        assert_eq!(interner.resolve(a), Some("jpg"));
        assert_eq!(none, ExtId::NONE);
        assert_eq!(interner.resolve(none), None);
        assert_eq!(interner.len(), 1);
    }

    #[test]
    fn interner_handles_unicode_extension() {
        let mut interner = ExtInterner::new();
        let id = interner.intern_from_filename("dosya.ÖZEL");
        assert_eq!(interner.resolve(id), Some("özel"));
    }
}
