//! Core library for AppImage Manager v2 — zero GUI dependencies.

pub mod appimage;
pub mod diagnostics;
pub mod error;
pub mod i18n;
pub mod integration;
pub mod model;
pub mod ops;
pub mod paths;
pub mod privilege;
pub mod shell;
pub mod storage;

pub use diagnostics::collect_diagnostics;
pub use error::{AimError, Result};
pub use model::*;
pub use paths::AppPaths;
pub use shell::{format_shell_args, parse_shell_args};
pub use storage::{
    Database, load_settings, migrate_v1_if_present, save_settings, set_wait_handler,
};
