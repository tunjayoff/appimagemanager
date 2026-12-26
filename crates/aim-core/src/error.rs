use std::path::PathBuf;
use thiserror::Error;

/// Domain-level error type for all AppImage Manager operations.
#[derive(Debug, Error)]
pub enum AimError {
    #[error("invalid AppImage file '{path}': {reason}")]
    InvalidAppImage { path: PathBuf, reason: String },

    #[error("unsupported AppImage format ({format}): {details}")]
    UnsupportedFormat { format: String, details: String },

    #[error("security violation — path traversal or unsafe path rejected: {0}")]
    PathTraversal(String),

    #[error("invalid application name or slug: {0}")]
    InvalidName(String),

    #[error("application not found: {0}")]
    NotFound(String),

    /// The chosen AppImage is not the app the caller asked to upgrade.
    #[error(
        "this file contains '{found_name}' ({found_slug}), not '{expected_name}' ({expected_slug})"
    )]
    AppMismatch {
        expected_name: String,
        expected_slug: String,
        found_name: String,
        found_slug: String,
    },

    #[error("privilege escalation failed or was cancelled: {0}")]
    PrivilegeDenied(String),

    #[error("privileged operation rejected by security validator: {0}")]
    PrivilegeValidation(String),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("desktop entry error: {0}")]
    DesktopEntry(String),

    #[error("network or update error: {0}")]
    Network(String),

    #[error("integrity verification failed: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("runtime tool unavailable: {0}")]
    ToolUnavailable(String),

    #[error("operation failed: {0}")]
    Operation(String),
}

pub type Result<T> = std::result::Result<T, AimError>;
