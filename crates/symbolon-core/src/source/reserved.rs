//! Names Symbolon keeps for itself inside a location (ADR-0028).

use std::ffi::OsStr;

/// The directory in a location's root holding its ID and quarantine.
pub(crate) const RESERVED_DIR: &str = ".symbolon";

/// Start of the names of files being copied into a location.
pub(crate) const TEMP_PREFIX: &str = ".symbolon-tmp-";

/// Whether `name` belongs to Symbolon; `at_root` when it is directly in the location's root.
pub(crate) fn is_reserved(name: &OsStr, at_root: bool) -> bool {
    (at_root && name == RESERVED_DIR) || name.as_encoded_bytes().starts_with(TEMP_PREFIX.as_bytes())
}
