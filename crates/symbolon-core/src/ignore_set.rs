//! Matching catalog paths against patterns in `.gitignore` syntax.

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::pathkey::{KeyOptions, PathKey, native_from_bytes, normalized_text, raw_from_escaped};

/// A pattern that is not valid `.gitignore` syntax.
#[derive(Debug)]
pub(crate) struct InvalidPattern {
    pub(crate) pattern: String,
    pub(crate) message: String,
}

/// Compiled patterns, matched against path keys instead of the filesystem.
#[derive(Debug)]
pub(crate) struct IgnoreSet {
    matcher: Gitignore,
    keys: KeyOptions,
}

impl IgnoreSet {
    /// Compiles `patterns`; `keys` says whether letter case and Unicode form matter.
    pub(crate) fn new(patterns: &[String], keys: KeyOptions) -> Result<Self, InvalidPattern> {
        let mut builder = GitignoreBuilder::new("");
        let invalid = |pattern: &str, error: &ignore::Error| InvalidPattern {
            pattern: pattern.to_owned(),
            message: error.to_string(),
        };
        for pattern in patterns {
            // Folded like the paths, because the matcher's own option knows only ASCII letters.
            builder
                .add_line(None, &normalized_text(pattern, keys))
                .map_err(|e| invalid(pattern, &e))?;
        }
        let matcher = builder
            .build()
            .map_err(|e| invalid(&patterns.join("\n"), &e))?;
        Ok(Self { matcher, keys })
    }

    /// Whether `key`, relative to the folder the patterns are matched from, is ignored or lies
    /// beneath an ignored folder.
    ///
    /// Folders are checked from the top, so like in git and in a scan, a `!pattern` brings
    /// nothing back beneath an ignored folder.
    pub(crate) fn matches(&self, key: &PathKey, is_dir: bool) -> bool {
        let key = key.normalized(self.keys);
        key.match_indices('/')
            .any(|(end, _)| self.matches_entry(&key[..end], true))
            || self.matches_entry(&key, is_dir)
    }

    /// Whether a pattern matches the entry itself, by its native name as in a scan.
    fn matches_entry(&self, key: &str, is_dir: bool) -> bool {
        let native = raw_from_escaped(key).and_then(|raw| native_from_bytes(&raw));
        let path = native.unwrap_or_else(|| PathKey::from_stored(key.to_owned()).display().into());
        self.matcher.matched(path, is_dir).is_ignore()
    }
}
