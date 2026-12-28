pub mod installer;
pub mod scanner;
pub(crate) mod transaction;
pub mod uninstaller;
pub mod updater;
pub mod watcher;

pub use installer::{InstallOptions, InstallResult, install_appimage, save_launch_profile};
pub use scanner::{
    LeftoverRemovalOutcome, check_app_health, disk_usage, find_user_data_leftovers,
    remove_leftovers, remove_leftovers_detailed, scan_maintenance,
};
pub use uninstaller::{PurgeMode, UninstallResult, uninstall_app, uninstall_app_with_purge};
pub use updater::{
    GitHubReleaseSource, check_app_update, download_update_asset, parse_github_update_source,
    remove_stale_downloads, validate_update_repo,
};
pub use watcher::{FolderWatcher, start_folder_watcher};
