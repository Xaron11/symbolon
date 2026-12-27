//! Applying plans to local and mounted locations (ADR-0028).

mod marker;

use std::io;

use crate::catalog::CatalogError;

pub(crate) use self::marker::read_marker;

/// Errors from applying plans.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExecError {
    /// The catalog cannot be read or written.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// A filesystem error.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        source: io::Error,
    },
}
