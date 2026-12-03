use thiserror::Error;

/// Errors returned by [`crate::ItemStore`] and [`crate::ShelfApi`] implementations.
#[derive(Debug, Error)]
pub enum ShelfError {
    /// No item with this id exists.
    #[error("item not found: {0}")]
    ItemNotFound(String),
    /// No category with this id exists.
    #[error("category not found: {0}")]
    CategoryNotFound(String),
    /// No device with this id is known.
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    /// The caller passed something malformed (empty text, bad hex, ...).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The operation is not supported by this implementation or platform.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Anything else (storage, I/O, network); carries the underlying error.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<std::io::Error> for ShelfError {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.into())
    }
}

/// Result alias used throughout the shelf crates.
pub type Result<T, E = ShelfError> = std::result::Result<T, E>;
