//! Typed health status for persistent shelf storage.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ShelfError;

/// Health classification of the shelf SQLite database and owned storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageHealthKind {
    #[default]
    Ok,
    ReadOnlyOrLocked,
    DiskFull,
    Corrupt,
    NewerSchema,
}

impl StorageHealthKind {
    pub fn is_ok(self) -> bool {
        self == Self::Ok
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::ReadOnlyOrLocked => "read_only_or_locked",
            Self::DiskFull => "disk_full",
            Self::Corrupt => "corrupt",
            Self::NewerSchema => "newer_schema",
        }
    }
}

impl fmt::Display for StorageHealthKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Snapshot of shelf storage health, including corruption-recovery and WAL notices.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StorageHealth {
    pub kind: StorageHealthKind,
    /// Short, user-facing summary when unhealthy or after recovery/degradation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// File name of the corrupt database moved aside during recovery at open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_backup: Option<String>,
    /// Recorded failure when WAL activation or maintenance could not complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_warning: Option<String>,
}

impl StorageHealth {
    pub fn ok() -> Self {
        Self::default()
    }

    pub fn unhealthy(kind: StorageHealthKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: Some(message.into()),
            recovered_backup: None,
            wal_warning: None,
        }
    }

    pub fn recovered(backup_name: impl Into<String>, wal_warning: Option<String>) -> Self {
        let backup = backup_name.into();
        let message = format!(
            "Shelf database was corrupted and reset. Previous copy saved as {backup}; your files on disk were left untouched."
        );
        Self {
            kind: StorageHealthKind::Ok,
            message: Some(message),
            recovered_backup: Some(backup),
            wal_warning,
        }
    }

    pub fn from_shelf_error(err: &ShelfError) -> Self {
        let kind = err
            .storage_kind()
            .unwrap_or(StorageHealthKind::ReadOnlyOrLocked);
        Self::unhealthy(kind, default_message(kind))
    }

    pub fn is_ok(&self) -> bool {
        self.kind.is_ok()
    }

    pub fn has_notice(&self) -> bool {
        !self.is_ok() || self.recovered_backup.is_some() || self.wal_warning.is_some()
    }

    /// Short, actionable banner text for UI surfaces, or `None` when completely healthy.
    pub fn banner_text(&self) -> Option<String> {
        if !self.is_ok() {
            return Some(
                self.message
                    .clone()
                    .unwrap_or_else(|| default_message(self.kind)),
            );
        }
        if let Some(backup) = &self.recovered_backup {
            return Some(self.message.clone().unwrap_or_else(|| {
                format!(
                    "Shelf database was corrupted and reset. Previous copy saved as {backup}; your files on disk were left untouched."
                )
            }));
        }
        if let Some(wal) = &self.wal_warning {
            return Some(format!("Shelf WAL warning: {wal}"));
        }
        None
    }
}

/// Concise, user-readable copy for a storage health failure.
pub fn default_message(kind: StorageHealthKind) -> String {
    match kind {
        StorageHealthKind::Ok => String::new(),
        StorageHealthKind::ReadOnlyOrLocked => {
            "Shelf storage is locked or read-only. Close other apps using shelf.db or check folder permissions; existing items were not deleted.".to_owned()
        }
        StorageHealthKind::DiskFull => {
            "Disk is full — Shelf cannot save new items or run cleanup. Free up space to resume."
                .to_owned()
        }
        StorageHealthKind::Corrupt => {
            "Shelf database is damaged and unreadable. Your files on disk were left untouched."
                .to_owned()
        }
        StorageHealthKind::NewerSchema => {
            "Shelf database was created by a newer version of Cloudwind. Update Cloudwind to read it."
                .to_owned()
        }
    }
}
