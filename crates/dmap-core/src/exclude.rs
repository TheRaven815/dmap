//! Exclusion pattern matcher for skipping directories and files during scanning.
//!
//! Supports:
//! - Exact case-insensitive entry names (e.g. `node_modules`, `.git`, `target`)
//! - Glob wildcards (`*`, `?`) against entry names (e.g. `*.tmp`, `cache_*`)
//! - Path / subpath patterns containing `\` or `/` (e.g. `C:\Windows\WinSxS`, `*/build/*`)

use std::path::Path;

use crate::arena::TreeArena;
use crate::error::Result;
use crate::node::{NodeFlags, NodeId, NodeInput};
use crate::search::wildcard_matches_ci;

#[derive(Debug, Clone)]
enum CompiledRule {
    /// Matches a single filename or directory name case-insensitively (no wildcards).
    ExactName(String),
    /// Matches a single filename or directory name using `*` / `?` wildcards (pre-lowercased chars).
    NameGlob(Vec<char>),
    /// Matches a normalized forward-slash path (exact prefix or glob with `*`/`?`).
    PathPattern {
        normalized: String,
        glob_chars: Option<Vec<char>>,
        wrapped_glob_chars: Option<Vec<char>>,
        is_absolute: bool,
    },
}

/// Compiled exclusion rules shared by both Fallback and NTFS `$MFT` scanning pipelines.
#[derive(Debug, Clone, Default)]
pub struct ExcludeMatcher {
    rules: Vec<CompiledRule>,
}

impl ExcludeMatcher {
    /// Compiles a list of user-supplied exclusion patterns, ignoring blank lines and `#` comments.
    pub fn from_patterns<S: AsRef<str>>(patterns: &[S]) -> Self {
        let mut rules = Vec::with_capacity(patterns.len());
        for raw in patterns {
            let trimmed = raw.as_ref().trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let normalized = normalize_separators(trimmed);
            let stripped = normalized.trim_end_matches('/');
            if stripped.is_empty() {
                continue;
            }
            let has_sep = stripped.contains('/');
            let has_wildcard = stripped.contains('*') || stripped.contains('?');

            if has_sep {
                let is_absolute = stripped.starts_with('/')
                    || (stripped.len() >= 2 && stripped.as_bytes()[1] == b':');
                let (glob_chars, wrapped_glob_chars) = if has_wildcard {
                    let lower: Vec<char> = stripped.chars().map(|c| c.to_ascii_lowercase()).collect();
                    let wrapped = if !is_absolute {
                        let mut w = vec!['*', '/'];
                        w.extend_from_slice(&lower);
                        Some(w)
                    } else {
                        None
                    };
                    (Some(lower), wrapped)
                } else {
                    (None, None)
                };
                rules.push(CompiledRule::PathPattern {
                    normalized: stripped.to_string(),
                    glob_chars,
                    wrapped_glob_chars,
                    is_absolute,
                });
            } else if has_wildcard {
                let lower: Vec<char> = stripped.chars().map(|c| c.to_ascii_lowercase()).collect();
                rules.push(CompiledRule::NameGlob(lower));
            } else {
                rules.push(CompiledRule::ExactName(stripped.to_string()));
            }
        }
        Self { rules }
    }

    /// Returns `true` when no exclusion rules are active.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Number of active compiled rules.
    #[inline]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Checks whether an entry with basename `name` and optional full path `full_path` is excluded.
    pub fn is_excluded(&self, name: &str, full_path: Option<&Path>) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let path_norm = full_path.map(|p| normalize_separators(&p.to_string_lossy()));
        self.is_excluded_str(name, path_norm.as_deref())
    }

    /// Checks whether an entry with basename `name` and optional already-normalized forward-slash
    /// full path `normalized_path` matches any exclusion rule.
    pub fn is_excluded_str(&self, name: &str, normalized_path: Option<&str>) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        for rule in &self.rules {
            match rule {
                CompiledRule::ExactName(target) => {
                    if name.eq_ignore_ascii_case(target) {
                        return true;
                    }
                }
                CompiledRule::NameGlob(glob) => {
                    if wildcard_matches_ci(glob, name) {
                        return true;
                    }
                }
                CompiledRule::PathPattern {
                    normalized,
                    glob_chars,
                    wrapped_glob_chars,
                    is_absolute,
                } => {
                    let Some(path) = normalized_path else {
                        continue;
                    };
                    let path_trimmed = path.trim_end_matches('/');
                    if let Some(gc) = glob_chars {
                        if wildcard_matches_ci(gc, path_trimmed) {
                            return true;
                        }
                        if let Some(wgc) = wrapped_glob_chars
                            && wildcard_matches_ci(wgc, path_trimmed)
                        {
                            return true;
                        }
                    } else if *is_absolute {
                        if path_equals_or_descendant_ci(path_trimmed, normalized) {
                            return true;
                        }
                    } else if path_contains_subpath_ci(path_trimmed, normalized) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Normalizes backslashes to forward slashes and strips Windows `\\?\` extended prefixes.
pub fn normalize_separators(raw: &str) -> String {
    let cleaned = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(ToString::to_string))
        .unwrap_or_else(|| raw.to_string());
    cleaned.replace('\\', "/")
}

fn path_equals_or_descendant_ci(path: &str, prefix: &str) -> bool {
    if path.len() < prefix.len() {
        return false;
    }
    if !path[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return false;
    }
    path.len() == prefix.len() || path.as_bytes()[prefix.len()] == b'/'
}

fn path_contains_subpath_ci(path: &str, sub: &str) -> bool {
    if path_equals_or_descendant_ci(path, sub) {
        return true;
    }
    let path_lower = path.to_ascii_lowercase();
    let sub_lower = sub.to_ascii_lowercase();
    let needle = format!("/{sub_lower}");
    let mut start = 0usize;
    while let Some(pos) = path_lower[start..].find(&needle) {
        let abs_end = start + pos + needle.len();
        if abs_end == path_lower.len() || path_lower.as_bytes()[abs_end] == b'/' {
            return true;
        }
        start = start + pos + 1;
    }
    false
}

impl TreeArena {
    /// Returns a compact new [`TreeArena`] containing only nodes not matched by `matcher`.
    ///
    /// Excluded directories prune their entire subtrees. The root node itself is never excluded.
    /// Call [`TreeArena::aggregate`] on the returned arena to compute updated sizes and extension stats.
    pub fn filter_excluded(&self, matcher: &ExcludeMatcher) -> Result<TreeArena> {
        if matcher.is_empty() || self.is_empty() {
            return Ok(self.clone());
        }

        let root = self.root();
        if root.is_none() {
            return Ok(self.clone());
        }

        let mut out = TreeArena::with_capacity(self.len());
        out.set_path_separator(self.path_separator());

        let root_node = &self[root];
        let new_root = out.add_root(self.name(root), root_node.mtime, root_node.flags)?;

        // DFS stack carrying `(old_id, new_id, normalized_path_prefix)`.
        let root_norm = normalize_separators(self.name(root))
            .trim_end_matches('/')
            .to_string();
        let mut stack: Vec<(NodeId, NodeId, String)> = vec![(root, new_root, root_norm)];

        while let Some((old_dir, new_dir, dir_path)) = stack.pop() {
            for &child_id in self.children(old_dir) {
                let child = &self[child_id];
                if child.flags.contains(NodeFlags::DELETED) {
                    continue;
                }
                let name = self.name(child_id);
                let child_path = if dir_path.is_empty() {
                    name.to_string()
                } else {
                    format!("{dir_path}/{name}")
                };

                if !child.is_virtual() && matcher.is_excluded_str(name, Some(&child_path)) {
                    continue;
                }

                let new_child = if child.is_dir() {
                    let id = out.add_node(NodeInput::dir(new_dir, name, child.mtime, child.flags))?;
                    stack.push((child_id, id, child_path));
                    id
                } else {
                    out.add_node(NodeInput::file(
                        new_dir,
                        name,
                        child.logical_size,
                        child.allocated_size,
                        child.mtime,
                        child.flags,
                    ))?
                };
                let _ = new_child;
            }
        }

        out.rebuild_children_index();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::SizeMetric;

    #[test]
    fn matches_exact_glob_and_path_patterns() {
        let matcher = ExcludeMatcher::from_patterns(&[
            "node_modules",
            "*.tmp",
            r"C:\Windows\WinSxS",
            "build/output",
            "# ignored comment",
            "   ",
        ]);

        assert_eq!(matcher.len(), 4);
        assert!(matcher.is_excluded("NODE_MODULES", Some(Path::new(r"C:\proj\NODE_MODULES"))));
        assert!(matcher.is_excluded("scratch.TMP", Some(Path::new(r"C:\proj\scratch.TMP"))));
        assert!(matcher.is_excluded("WinSxS", Some(Path::new(r"C:\Windows\WinSxS"))));
        assert!(matcher.is_excluded("foo.dll", Some(Path::new(r"C:\Windows\WinSxS\foo.dll"))));
        assert!(matcher.is_excluded("output", Some(Path::new(r"C:\repo\build\output"))));
        assert!(!matcher.is_excluded("main.rs", Some(Path::new(r"C:\proj\src\main.rs"))));
        assert!(!matcher.is_excluded("WinSxS2", Some(Path::new(r"C:\Windows\WinSxS2"))));
    }

    #[test]
    fn filters_excluded_subtrees_out_of_arena() {
        let mut arena = TreeArena::new();
        arena.set_path_separator('\\');
        let root = arena.add_root("C:\\", 0, NodeFlags::DIRECTORY).unwrap();
        let proj = arena
            .add_node(NodeInput::dir(root, "proj", 0, NodeFlags::DIRECTORY))
            .unwrap();
        let nm = arena
            .add_node(NodeInput::dir(proj, "node_modules", 0, NodeFlags::DIRECTORY))
            .unwrap();
        arena
            .add_node(NodeInput::file(nm, "huge.js", 500_000, 500_000, 0, NodeFlags::empty()))
            .unwrap();
        arena
            .add_node(NodeInput::file(proj, "main.rs", 2_000, 4_096, 0, NodeFlags::empty()))
            .unwrap();
        arena
            .add_node(NodeInput::file(proj, "debug.tmp", 9_000, 12_288, 0, NodeFlags::empty()))
            .unwrap();
        arena.rebuild_children_index();

        let matcher = ExcludeMatcher::from_patterns(&["node_modules", "*.tmp"]);
        let mut filtered = arena.filter_excluded(&matcher).unwrap();
        let agg = filtered.aggregate(SizeMetric::Allocated);

        assert_eq!(agg.total_files, 1);
        assert_eq!(agg.total_dirs, 1);
        assert_eq!(agg.total_logical_bytes, 2_000);
        assert_eq!(agg.total_allocated_bytes, 4_096);
    }
}
