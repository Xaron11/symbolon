//! Names Symbolon keeps for itself inside a location (ADR-0028).

#[cfg(feature = "local")]
use std::ffi::OsStr;

/// The directory in a location's root holding its ID and quarantine.
pub(crate) const RESERVED_DIR: &str = ".symbolon";

/// Start of the names of files being copied into a location.
pub(crate) const TEMP_PREFIX: &str = ".symbolon-tmp-";

/// Whether `name` belongs to Symbolon; `at_root` when it is directly in the location's root.
#[cfg(feature = "local")]
pub(crate) fn is_reserved(name: &OsStr, at_root: bool) -> bool {
    (at_root && name == RESERVED_DIR) || name.as_encoded_bytes().starts_with(TEMP_PREFIX.as_bytes())
}

/// Whether the raw relative path `path` belongs to Symbolon or lies in [`RESERVED_DIR`], in any
/// spelling a filesystem that ignores case would take for it.
pub(crate) fn is_reserved_path(path: &[u8]) -> bool {
    let mut names = path.split(|&b| b == b'/');
    let starts_with_temp = |name: &[u8]| {
        name.get(..TEMP_PREFIX.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(TEMP_PREFIX.as_bytes()))
    };
    names
        .clone()
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(RESERVED_DIR.as_bytes()))
        || names.any(starts_with_temp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_paths_are_found_at_any_depth() {
        for path in [
            ".symbolon",
            ".Symbolon/x",
            ".symbolon-tmp-1",
            "a/.symbolon-tmp-1/b",
        ] {
            assert!(is_reserved_path(path.as_bytes()), "{path}");
        }
        for path in ["", "a", "a/.symbolon", ".symbolon-notes", "symbolon-tmp-1"] {
            assert!(!is_reserved_path(path.as_bytes()), "{path}");
        }
    }
}
