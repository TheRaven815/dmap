use crate::error::{DmapError, Result};

/// Compact handle to a UTF-8 slice stored inside a [`StringArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct StringRef {
    pub offset: u32,
    pub len: u16,
}

impl StringRef {
    pub const EMPTY: Self = Self { offset: 0, len: 0 };

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Contiguous UTF-8 byte buffer storing all file and directory names without per-name
/// heap allocations.
///
/// Internally backed by a single [`String`] (identical memory layout to `Vec<u8>`) so
/// slicing is $O(1)$ and 100% safe Rust without `unsafe` or redundant UTF-8 re-validation.
#[derive(Debug, Clone, Default)]
pub struct StringArena {
    buf: String,
}

impl StringArena {
    /// Creates an empty [`StringArena`].
    #[inline]
    pub fn new() -> Self {
        Self { buf: String::new() }
    }

    /// Creates a [`StringArena`] pre-allocated for `capacity_bytes` of UTF-8 text.
    #[inline]
    pub fn with_capacity(capacity_bytes: usize) -> Self {
        Self {
            buf: String::with_capacity(capacity_bytes),
        }
    }

    /// Appends `s` to the arena and returns its compact [`StringRef`].
    #[inline]
    pub fn push(&mut self, s: &str) -> Result<StringRef> {
        let len = s.len();
        if len > u16::MAX as usize {
            return Err(DmapError::NameTooLong {
                len,
                max: u16::MAX as usize,
            });
        }
        if len == 0 {
            return Ok(StringRef::EMPTY);
        }

        let offset = self.buf.len();
        let end = offset.checked_add(len).ok_or(DmapError::ArenaCapacityExceeded {
            kind: "string",
            limit: u32::MAX as usize,
        })?;
        if end > u32::MAX as usize {
            return Err(DmapError::ArenaCapacityExceeded {
                kind: "string",
                limit: u32::MAX as usize,
            });
        }

        self.buf.push_str(s);
        Ok(StringRef {
            offset: offset as u32,
            len: len as u16,
        })
    }

    /// Retrieves a stored string slice by [`StringRef`].
    #[inline]
    pub fn get(&self, sref: StringRef) -> &str {
        self.get_raw(sref.offset, sref.len)
    }

    /// Retrieves a stored string slice by raw `offset` and `len`.
    #[inline]
    pub fn get_raw(&self, offset: u32, len: u16) -> &str {
        if len == 0 {
            return "";
        }
        let start = offset as usize;
        let end = start + len as usize;
        &self.buf[start..end]
    }

    /// Clears all stored strings while retaining allocated capacity for reuse.
    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Number of UTF-8 bytes currently stored.
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.buf.len()
    }

    /// Total allocated heap capacity in bytes.
    #[inline]
    pub fn capacity_bytes(&self) -> usize {
        self.buf.capacity()
    }

    /// Returns `true` if no string bytes have been stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Exposes the contiguous UTF-8 byte buffer (used by snapshot serialization).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.buf.as_bytes()
    }

    /// Reconstructs a [`StringArena`] from a raw UTF-8 byte vector (used by snapshot deserialization).
    pub fn from_utf8_bytes(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() > u32::MAX as usize {
            return Err(DmapError::ArenaCapacityExceeded {
                kind: "string",
                limit: u32::MAX as usize,
            });
        }
        let buf = String::from_utf8(bytes)
            .map_err(|e| DmapError::Snapshot(format!("invalid UTF-8 in string arena: {e}")))?;
        Ok(Self { buf })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_get_ascii_and_unicode() {
        let mut arena = StringArena::with_capacity(64);
        let a = arena.push("Windows").unwrap();
        let b = arena.push("Örnek_Dosya_ığüşöç.txt").unwrap();
        let c = arena.push("").unwrap();

        assert_eq!(arena.get(a), "Windows");
        assert_eq!(arena.get(b), "Örnek_Dosya_ığüşöç.txt");
        assert_eq!(arena.get(c), "");
        assert!(c.is_empty());
        assert_eq!(
            arena.len_bytes(),
            "Windows".len() + "Örnek_Dosya_ığüşöç.txt".len()
        );
    }

    #[test]
    fn rejects_overlong_name() {
        let mut arena = StringArena::new();
        let huge = "a".repeat(u16::MAX as usize + 1);
        let err = arena.push(&huge).unwrap_err();
        assert!(matches!(err, DmapError::NameTooLong { .. }));
    }
}
