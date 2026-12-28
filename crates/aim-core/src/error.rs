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

    #[error(
        "GitHub API rate limit reached for {repo}{}",
        format_retry_after(*retry_after_secs)
    )]
    RateLimited {
        repo: String,
        retry_after_secs: Option<u64>,
    },

    #[error("no release found for {repo}{}", format_release_tag(tag.as_deref()))]
    ReleaseNotFound { repo: String, tag: Option<String> },

    #[error("cannot compare installed version '{current}' with release '{release}'")]
    VersionComparisonFailed { current: String, release: String },

    #[error("integrity verification failed: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("runtime tool unavailable: {0}")]
    ToolUnavailable(String),

    #[error("'{app_name}' exited immediately ({status}): {detail}")]
    ExitedImmediately {
        app_name: String,
        status: String,
        detail: String,
    },

    #[error(
        "'{app_name}' requires FUSE to run: {detail}\n\
         Hint: Turn on 'Run Without FUSE' in the app's launch settings, or install fuse2."
    )]
    FuseUnavailable { app_name: String, detail: String },

    #[error("custom installation directory '{path}' is unavailable: {reason}")]
    CustomDirUnavailable { path: PathBuf, reason: String },

    #[error("operation failed: {0}")]
    Operation(String),
}

fn format_retry_after(retry_after_secs: Option<u64>) -> String {
    retry_after_secs.map_or_else(String::new, |secs| format!(" (retry after {secs}s)"))
}

fn format_release_tag(tag: Option<&str>) -> String {
    tag.map_or_else(String::new, |t| format!(" (tag '{t}')"))
}

pub type Result<T> = std::result::Result<T, AimError>;
