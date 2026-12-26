use crate::error::{AimError, Result};
use crate::model::Settings;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;
use tracing::warn;

/// Loads settings from TOML, creating a default file if it does not yet exist.
pub fn load_settings(path: &Path) -> Result<Settings> {
    if !path.is_file() {
        let defaults = Settings::default();
        save_settings(path, &defaults)?;
        return Ok(defaults);
    }

    let raw = std::fs::read_to_string(path)?;
    match toml::from_str::<Settings>(&raw) {
        Ok(settings) => Ok(settings),
        Err(err) => {
            warn!(
                "Corrupted settings file at {}: {err}; backing up and resetting to defaults",
                path.display()
            );
            let backup = path.with_extension("toml.corrupt");
            let _ = std::fs::rename(path, backup);
            let defaults = Settings::default();
            save_settings(path, &defaults)?;
            Ok(defaults)
        }
    }
}

/// Persists settings atomically via a temporary file in the same directory + `rename`.
pub fn save_settings(path: &Path, settings: &Settings) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AimError::Operation("settings path has no parent directory".into()))?;
    std::fs::create_dir_all(parent)?;

    let content =
        toml::to_string_pretty(settings).map_err(|e| AimError::Serialization(e.to_string()))?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| AimError::Io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_from_before_the_sidebar_load_with_it_open() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let path = dir.path().join("settings.toml");
        let old = "language = \"tr\"\nlibrary_view = \"list\"\n";
        std::fs::write(&path, old).unwrap_or_else(|e| panic!("{e}"));
        let load = || load_settings(&path).unwrap_or_else(|e| panic!("{e}"));
        let mut settings = load();
        assert!(settings.sidebar_open);
        assert_eq!(settings.language, "tr");

        settings.sidebar_open = false;
        save_settings(&path, &settings).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(load(), settings);
    }
}
