use thiserror::Error;

use crate::health::StorageHealthKind;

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
    /// Typed persistent-storage failure (locked/read-only, disk full, corrupt, newer schema).
    #[error("{message}")]
    Storage {
        kind: StorageHealthKind,
        message: String,
    },
    /// Anything else (storage, I/O, network); carries the underlying error.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl ShelfError {
    pub fn storage(kind: StorageHealthKind, message: impl Into<String>) -> Self {
        Self::Storage {
            kind,
            message: message.into(),
        }
    }

    pub fn storage_kind(&self) -> Option<StorageHealthKind> {
        match self {
            Self::Storage { kind, .. } => Some(*kind),
            _ => None,
        }
    }
}

pub(crate) fn classify_io_error(err: &std::io::Error) -> Option<StorageHealthKind> {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::StorageFull => return Some(StorageHealthKind::DiskFull),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            return Some(StorageHealthKind::ReadOnlyOrLocked);
        }
        _ => {}
    }
    match err.raw_os_error() {
        // Windows ERROR_DISK_FULL (112), ERROR_HANDLE_DISK_FULL (39), Unix ENOSPC (28)
        Some(112 | 39 | 28) => Some(StorageHealthKind::DiskFull),
        // Windows ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
        Some(5 | 32 | 33) => Some(StorageHealthKind::ReadOnlyOrLocked),
        _ => None,
    }
}

impl From<std::io::Error> for ShelfError {
    fn from(e: std::io::Error) -> Self {
        if let Some(kind) = classify_io_error(&e) {
            Self::Storage {
                kind,
                message: e.to_string(),
            }
        } else {
            Self::Other(e.into())
        }
    }
}

/// Result alias used throughout the shelf crates.
pub type Result<T, E = ShelfError> = std::result::Result<T, E>;
