//! Editable launch settings of one app.
//!
//! A draft keeps exactly what the user typed, including invalid rows, while
//! [`ProfileDraft::build_profile`] yields only the valid part that may be saved and launched.

use super::msg::{EnvFocus, ProfileEdit, SandboxSwitch, UndoEdit};
use aim_core::integration::desktop::is_valid_env_key;
use aim_core::model::{AppRecord, LaunchProfile, SandboxConfig};
use aim_core::ops::validate_update_repo;
use aim_core::{format_shell_args, parse_shell_args};
use std::collections::{BTreeMap, HashSet};

pub type EnvRowId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvRow {
    pub id: EnvRowId,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvIssue {
    MissingName,
    InvalidName,
    Duplicate,
}

/// The values shown in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftSnapshot {
    pub args: String,
    pub env: Vec<EnvRow>,
    pub force_qt_xcb: bool,
    pub extract_and_run: bool,
    pub sandbox: SandboxConfig,
    pub repo: String,
}

#[derive(Debug, Clone)]
pub struct ProfileDraft {
    pub values: DraftSnapshot,
    /// Increases with every edit; [`Self::saved_rev`] follows once it is on disk.
    pub rev: u64,
    pub saved_rev: u64,
    /// Revision that is being written right now.
    pub saving: Option<u64>,
    /// The last write failed. What the user typed exists only here, so it must be kept.
    pub failed: bool,
    /// A flush was due while the draft could not be written.
    pub flush_pending: bool,
    next_row: EnvRowId,
}

/// Which widgets an edit affects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftChange {
    None,
    /// The edited widget already shows the new value.
    InPlace,
    EnvRows(Option<EnvFocus>),
    Folders,
    All,
}

impl ProfileDraft {
    #[must_use]
    pub fn new(record: &AppRecord) -> Self {
        let mut draft = Self {
            values: DraftSnapshot {
                args: String::new(),
                env: Vec::new(),
                force_qt_xcb: false,
                extract_and_run: false,
                sandbox: SandboxConfig::default(),
                repo: record.custom_update_repo.clone().unwrap_or_default(),
            },
            rev: 0,
            saved_rev: 0,
            saving: None,
            failed: false,
            flush_pending: false,
            next_row: 0,
        };
        draft.load_profile(&record.launch_profile);
        draft
    }

    fn load_profile(&mut self, profile: &LaunchProfile) {
        let env = profile
            .env_vars
            .iter()
            .map(|(key, value)| self.new_row(key, value))
            .collect();
        self.values = DraftSnapshot {
            args: format_shell_args(&profile.extra_args),
            env,
            force_qt_xcb: profile.force_qt_xcb,
            extract_and_run: profile.extract_and_run,
            sandbox: profile.sandbox.clone(),
            repo: std::mem::take(&mut self.values.repo),
        };
    }

    fn new_row(&mut self, key: &str, value: &str) -> EnvRow {
        self.next_row += 1;
        EnvRow {
            id: self.next_row,
            key: key.to_owned(),
            value: value.to_owned(),
        }
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.rev > self.saved_rev
    }

    /// Whether dropping the draft would lose nothing.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        !self.is_dirty() && !self.failed && self.saving.is_none() && self.is_valid()
    }

    #[must_use]
    pub fn args_error(&self) -> bool {
        parse_shell_args(&self.values.args).is_err()
    }

    #[must_use]
    pub fn repo_error(&self) -> bool {
        let repo = self.values.repo.trim();
        !repo.is_empty() && validate_update_repo(repo).is_err()
    }

    /// Problem of each environment row, in display order.
    #[must_use]
    pub fn env_issues(&self) -> Vec<Option<EnvIssue>> {
        let mut seen = HashSet::new();
        self.values
            .env
            .iter()
            .map(|row| {
                if row.key.is_empty() {
                    (!row.value.is_empty()).then_some(EnvIssue::MissingName)
                } else if !is_valid_env_key(&row.key) {
                    Some(EnvIssue::InvalidName)
                } else {
                    (!seen.insert(row.key.as_str())).then_some(EnvIssue::Duplicate)
                }
            })
            .collect()
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.args_error() && !self.repo_error() && self.env_issues().iter().all(Option::is_none)
    }

    /// The valid part of the draft. An unparsable argument line keeps the arguments of `base`.
    #[must_use]
    pub fn build_profile(&self, base: &LaunchProfile) -> LaunchProfile {
        let env_vars: BTreeMap<_, _> = self
            .values
            .env
            .iter()
            .zip(self.env_issues())
            .filter(|(row, issue)| issue.is_none() && !row.key.is_empty())
            .map(|(row, _)| (row.key.clone(), row.value.clone()))
            .collect();
        LaunchProfile {
            env_vars,
            extra_args: parse_shell_args(&self.values.args)
                .unwrap_or_else(|_| base.extra_args.clone()),
            force_qt_xcb: self.values.force_qt_xcb,
            extract_and_run: self.values.extract_and_run,
            sandbox: self.values.sandbox.clone(),
        }
    }

    /// The custom update repository, or `base` while the typed one is invalid.
    #[must_use]
    pub fn build_repo(&self, base: Option<&str>) -> Option<String> {
        let repo = self.values.repo.trim();
        if self.repo_error() {
            base.map(str::to_owned)
        } else {
            (!repo.is_empty()).then(|| repo.to_owned())
        }
    }

    /// Applies an edit. Returns what to redraw and how to undo it, if it destroyed something.
    pub fn apply(
        &mut self,
        edit: ProfileEdit,
        sandbox_by_default: bool,
    ) -> (DraftChange, Option<UndoEdit>) {
        let before = self.values.clone();
        let (change, undo) = self.edit(edit, sandbox_by_default);
        if self.values == before {
            return (change, None);
        }
        self.rev += 1;
        (change, undo)
    }

    fn edit(
        &mut self,
        edit: ProfileEdit,
        sandbox_by_default: bool,
    ) -> (DraftChange, Option<UndoEdit>) {
        let change = match edit {
            ProfileEdit::Args(text) => {
                self.values.args = text;
                DraftChange::InPlace
            }
            ProfileEdit::Repo(text) => {
                self.values.repo = text;
                DraftChange::InPlace
            }
            ProfileEdit::ForceQtXcb(on) => {
                self.values.force_qt_xcb = on;
                DraftChange::InPlace
            }
            ProfileEdit::ExtractAndRun(on) => {
                self.values.extract_and_run = on;
                DraftChange::InPlace
            }
            ProfileEdit::Sandbox(switch, on) => {
                let sandbox = &mut self.values.sandbox;
                *match switch {
                    SandboxSwitch::Enabled => &mut sandbox.enabled,
                    SandboxSwitch::Network => &mut sandbox.allow_network,
                    SandboxSwitch::Gpu => &mut sandbox.allow_gpu,
                    SandboxSwitch::Audio => &mut sandbox.allow_audio,
                    SandboxSwitch::HomeReadOnly => &mut sandbox.allow_home_ro,
                } = on;
                DraftChange::InPlace
            }
            ProfileEdit::EnvValue(id, text) => {
                if let Some(row) = self.values.env.iter_mut().find(|row| row.id == id) {
                    row.value = text;
                }
                DraftChange::InPlace
            }
            ProfileEdit::EnvKey(id, text) => self.edit_env_key(id, text),
            ProfileEdit::EnvAdd { after } => {
                let row = self.new_row("", "");
                let focus = EnvFocus {
                    row: row.id,
                    on_value: false,
                };
                let index = after
                    .and_then(|id| self.env_index(id))
                    .map_or(self.values.env.len(), |index| index + 1);
                self.values.env.insert(index, row);
                DraftChange::EnvRows(Some(focus))
            }
            ProfileEdit::EnvPreset(key, value) => {
                let id = if let Some(row) = self.values.env.iter_mut().find(|row| row.key == key) {
                    value.clone_into(&mut row.value);
                    row.id
                } else {
                    let row = self.new_row(key, value);
                    let id = row.id;
                    self.values.env.push(row);
                    id
                };
                DraftChange::EnvRows(Some(EnvFocus {
                    row: id,
                    on_value: true,
                }))
            }
            ProfileEdit::EnvRemove(id) => {
                let Some(index) = self.env_index(id) else {
                    return (DraftChange::None, None);
                };
                let row = self.values.env.remove(index);
                let undo = (!row.key.is_empty() || !row.value.is_empty())
                    .then_some(UndoEdit::EnvRow(index, row));
                return (DraftChange::EnvRows(None), undo);
            }
            ProfileEdit::AddFolders(folders) => {
                for folder in folders {
                    if folder.is_absolute() && !self.values.sandbox.extra_rw_paths.contains(&folder)
                    {
                        self.values.sandbox.extra_rw_paths.push(folder);
                    }
                }
                DraftChange::Folders
            }
            ProfileEdit::RemoveFolder(folder) => {
                let folders = &mut self.values.sandbox.extra_rw_paths;
                let Some(index) = folders.iter().position(|path| *path == folder) else {
                    return (DraftChange::None, None);
                };
                folders.remove(index);
                return (DraftChange::Folders, Some(UndoEdit::Folder(index, folder)));
            }
            ProfileEdit::Reset => {
                let undo = UndoEdit::All(Box::new(self.values.clone()));
                let mut defaults = LaunchProfile::default();
                defaults.sandbox.enabled = sandbox_by_default;
                self.load_profile(&defaults);
                return (DraftChange::All, Some(undo));
            }
        };
        (change, None)
    }

    /// A name never contains `=`, so typing or pasting one means `KEY=VALUE`.
    fn edit_env_key(&mut self, id: EnvRowId, text: String) -> DraftChange {
        let Some(index) = self.env_index(id) else {
            return DraftChange::None;
        };
        if !text.contains(['=', '\n']) {
            self.values.env[index].key = text;
            return DraftChange::InPlace;
        }

        let mut pairs = parse_env_lines(&text).into_iter();
        let (key, value) = pairs.next().unwrap_or_default();
        let row = &mut self.values.env[index];
        row.key = key;
        if !value.is_empty() {
            row.value = value;
        }
        let mut last = (index, id);
        for (key, value) in pairs {
            let row = self.new_row(&key, &value);
            last = (last.0 + 1, row.id);
            self.values.env.insert(last.0, row);
        }
        DraftChange::EnvRows(Some(EnvFocus {
            row: last.1,
            on_value: true,
        }))
    }

    fn env_index(&self, id: EnvRowId) -> Option<usize> {
        self.values.env.iter().position(|row| row.id == id)
    }

    pub fn undo(&mut self, undo: UndoEdit) -> DraftChange {
        self.rev += 1;
        match undo {
            UndoEdit::EnvRow(index, row) => {
                let focus = EnvFocus {
                    row: row.id,
                    on_value: false,
                };
                let index = index.min(self.values.env.len());
                self.values.env.insert(index, row);
                DraftChange::EnvRows(Some(focus))
            }
            UndoEdit::Folder(index, folder) => {
                let folders = &mut self.values.sandbox.extra_rw_paths;
                if !folders.contains(&folder) {
                    folders.insert(index.min(folders.len()), folder);
                }
                DraftChange::Folders
            }
            UndoEdit::All(values) => {
                // The repository is not part of a reset, so a later edit of it must survive.
                let repo = std::mem::take(&mut self.values.repo);
                self.values = DraftSnapshot { repo, ..*values };
                DraftChange::All
            }
        }
    }
}

/// Splits pasted `KEY=VALUE` lines, as found in `.env` files and shell scripts.
fn parse_env_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            (key.trim().to_owned(), unquote(value.trim()))
        })
        .collect()
}

fn unquote(value: &str) -> String {
    if value.starts_with(['"', '\''])
        && let Ok(words) = parse_shell_args(value)
        && let [word] = words.as_slice()
    {
        return word.clone();
    }
    value.to_owned()
}
