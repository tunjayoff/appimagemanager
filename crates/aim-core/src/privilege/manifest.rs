use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Strictly typed privileged operation manifest executed as root by the
/// `appimagemanager-helper` binary.
///
/// Replaces v1's shell-script generation completely — zero shell interpolation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PrivilegedPlan {
    InstallSystem {
        staging_dir: PathBuf,
        install_dir: PathBuf,
        wrapper_source: PathBuf,
        bin_target: PathBuf,
        desktop_source: PathBuf,
        desktop_target: PathBuf,
        /// Pairs of `(staging_icon_path, system_hicolor_target_path)`.
        icons: Vec<(PathBuf, PathBuf)>,
    },
    UninstallSystem {
        install_dir: Option<PathBuf>,
        bin_target: Option<PathBuf>,
        desktop_target: Option<PathBuf>,
        icons: Vec<PathBuf>,
    },
    RemoveOrphanFiles {
        paths: Vec<PathBuf>,
    },
}
