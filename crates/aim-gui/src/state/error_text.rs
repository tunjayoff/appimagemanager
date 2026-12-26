//! Explains errors of the core in the user's language.

use aim_core::AimError;
use aim_core::i18n::{Language, current_language, tf, tf_in};
use std::fmt;
use std::io;

/// An error as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorText {
    /// Translated and complete on its own. The only part that fits into a list row.
    pub message: String,
    /// What the core reported, for bug reports. Technical and not translated.
    pub detail: Option<String>,
}

impl ErrorText {
    /// The labelled technical detail.
    #[must_use]
    pub fn detail_line(&self) -> Option<String> {
        let detail = self.detail.as_deref()?;
        Some(tf("error_detail", &[("detail", detail)]))
    }
}

/// The message, followed by the technical detail if there is one.
impl fmt::Display for ErrorText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        match self.detail_line() {
            Some(detail) => write!(f, "\n{detail}"),
            None => Ok(()),
        }
    }
}

impl From<AimError> for ErrorText {
    fn from(error: AimError) -> Self {
        explain(&error, current_language())
    }
}

// No wildcard arm: a new variant must get its own text.
fn explain(error: &AimError, language: Language) -> ErrorText {
    let complete = |key: &str, args: &[(&str, &str)]| ErrorText {
        message: tf_in(language, key, args),
        detail: None,
    };
    let detailed = |key: &str, detail: &dyn fmt::Display| ErrorText {
        message: tf_in(language, key, &[]),
        detail: Some(detail.to_string()).filter(|detail| !detail.trim().is_empty()),
    };
    match error {
        AimError::InvalidAppImage { reason, .. } => detailed("error_invalid_appimage", reason),
        AimError::UnsupportedFormat { format, details } => detailed(
            "error_unsupported_format",
            &format_args!("{format}: {details}"),
        ),
        AimError::PathTraversal(what) => detailed("error_unsafe_path", what),
        AimError::InvalidName(name) => complete("error_invalid_name", &[("name", name)]),
        AimError::NotFound(what) => detailed("error_not_found", what),
        AimError::AppMismatch {
            expected_name,
            found_name,
            ..
        } => complete(
            "install_mismatch",
            &[("expected", expected_name), ("found", found_name)],
        ),
        AimError::PrivilegeDenied(reason) => detailed("error_privilege_denied", reason),
        AimError::PrivilegeValidation(reason) => detailed("error_privilege_validation", reason),
        AimError::Database(e) => detailed("error_database", e),
        AimError::Io(e) => detailed(io_message_key(e.kind()), e),
        AimError::DesktopEntry(reason) => detailed("error_desktop_entry", reason),
        AimError::Network(reason) => detailed("error_network", reason),
        AimError::IntegrityMismatch { expected, actual } => detailed(
            "error_integrity",
            &format_args!("SHA-256 {actual} ≠ {expected}"),
        ),
        AimError::Serialization(reason) => detailed("error_serialization", reason),
        AimError::ToolUnavailable(reason) => detailed("error_tool", reason),
        // The variant says nothing by itself, so its reason is part of the message.
        AimError::Operation(reason) => complete("error_operation", &[("reason", reason.trim())]),
    }
}

/// The causes that users can fix themselves get their own text.
const fn io_message_key(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "error_io_not_found",
        io::ErrorKind::PermissionDenied => "error_io_permission",
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "error_io_full",
        io::ErrorKind::ReadOnlyFilesystem => "error_io_read_only",
        _ => "error_io",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const REASON: &str = "raw core reason";

    /// One error per distinct text.
    fn every_error() -> Vec<AimError> {
        let reason = || REASON.to_owned();
        let mut errors = vec![
            AimError::InvalidAppImage {
                path: "/tmp/a.AppImage".into(),
                reason: reason(),
            },
            AimError::UnsupportedFormat {
                format: "Type 1".to_owned(),
                details: reason(),
            },
            AimError::PathTraversal(reason()),
            AimError::InvalidName("..".to_owned()),
            AimError::NotFound(reason()),
            AimError::AppMismatch {
                expected_name: "Krita".to_owned(),
                expected_slug: "krita".to_owned(),
                found_name: "Inkscape".to_owned(),
                found_slug: "inkscape".to_owned(),
            },
            AimError::PrivilegeDenied(reason()),
            AimError::PrivilegeValidation(reason()),
            database_error(),
            AimError::DesktopEntry(reason()),
            AimError::Network(reason()),
            AimError::IntegrityMismatch {
                expected: "aa".to_owned(),
                actual: "bb".to_owned(),
            },
            AimError::Serialization(reason()),
            AimError::ToolUnavailable(reason()),
            AimError::Operation(reason()),
        ];
        errors.extend(
            [
                io::ErrorKind::NotFound,
                io::ErrorKind::PermissionDenied,
                io::ErrorKind::StorageFull,
                io::ErrorKind::ReadOnlyFilesystem,
                io::ErrorKind::Other,
            ]
            .map(|kind| AimError::Io(io::Error::new(kind, REASON))),
        );
        errors
    }

    /// What opening a damaged database reports.
    fn database_error() -> AimError {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let file = dir.path().join("apps.db");
        assert!(std::fs::write(&file, [b'x'; 4096]).is_ok());
        match aim_core::Database::open(&file) {
            Err(error @ AimError::Database(_)) => error,
            other => panic!("expected a database error, got {:?}", other.err()),
        }
    }

    #[test]
    fn every_error_has_its_own_text_in_both_languages() {
        let mut seen = BTreeSet::new();
        for error in every_error() {
            let texts = [Language::En, Language::Tr].map(|language| explain(&error, language));
            for text in &texts {
                let message = &text.message;
                assert!(!message.contains(['{', '}']), "{message}");
                assert!(!message.contains('_'), "key instead of a text: {message}");
                assert!(seen.insert(message.clone()), "used twice: {message}");
                let in_message = message.contains(REASON);
                assert_eq!(in_message, matches!(error, AimError::Operation(_)));
            }
            let [en, tr] = texts;
            assert_eq!(en.detail, tr.detail);
        }
    }

    #[test]
    fn details_follow_the_message_on_their_own_line() {
        let network = ErrorText::from(AimError::Network("HTTP 503".to_owned()));
        let text = network.to_string();
        let (first, second) = text.split_once('\n').unwrap_or_default();
        assert_eq!(first, network.message);
        assert!(second.ends_with("HTTP 503") && second.len() > "HTTP 503".len());

        let without = ErrorText::from(AimError::Network(" ".to_owned()));
        assert_eq!(without.to_string(), without.message);
    }
}
