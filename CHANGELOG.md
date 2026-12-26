# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Version numbers follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.0.0] - 2026-12-26

Rewritten in Rust, with GTK 4 and Libadwaita instead of Python and PyQt6. Apps and settings of
version 1 are imported on first start.

### Added

- A command line: `install`, `list`, `info`, `run`, `remove`, `update`, `scan` and `diagnostics`. Most
  subcommands can print JSON. It can be built without GTK.
- Completions for Bash, Zsh and Fish: `appimagemanager completions <shell>`.
- Updates from GitHub Releases, using the source embedded in the AppImage or a repository you enter.
  Downloads are compared with the SHA-256 digest when GitHub lists one.
- Launch settings for each app: arguments, environment variables, X11 for older Qt apps, and running
  without FUSE. The page shows the resulting command.
- An optional Bubblewrap sandbox for each app, with switches for network, graphics, audio and read
  access to the home folder, and a list of shared folders.
- Search, filters, sorting, and a grid or list view for installed apps.
- A sidebar with pages, filters and recent downloads. `F9` or `Ctrl+B` hides it.
- Several AppImages can be dropped on the window and installed one after the other.
- An option to watch a folder and offer to install new AppImages while the window is open.

### Changed

- Metadata is read from the ELF header and the SquashFS image. AppImages are no longer executed for
  this.
- Installed apps are stored in an SQLite database and preferences in `settings.toml`. The JSON files
  of version 1 are kept with the suffix `.v1.bak`.
- System-wide apps go to `/opt/appimage-manager`. Apps in the old location,
  `/opt/appimage-manager-apps`, keep working and can be removed.
- A failed install or upgrade restores the previous version.

### Removed

- The Python code. It is available under the
  [`v1.0.4`](https://github.com/tunjayoff/appimagemanager/tree/v1.0.4) tag.

### Security

- System-wide changes are made by a small PolicyKit helper that only accepts a validated list of
  files and only writes to four directories. Version 1 ran generated shell scripts as root.
- Unpacking stops at paths and links that lead out of the app's folder. Setuid, setgid and
  world-writable permission bits are dropped.

## [1.0.4] - 2026-01-07

### Fixed

- System-wide installs start again: `AppRun` is preferred over `.so` files, and `APPDIR` is set for
  unpacked apps.
- Endless recursion with a damaged database.
- Crashes on the install and manage pages caused by missing logger imports.

## [1.0.3] - 2025-12-30

### Fixed

- The task switcher shows the name and icon of the app instead of `python3`.

## [1.0.2] - 2025-12-30

### Fixed

- `ModuleNotFoundError` when starting the installed package.

### Changed

- The documentation covers distributions other than Ubuntu.

## [1.0.1] - 2025-12-26

### Added

- Arch Linux package and desktop entry.
- X11 fallback for Qt 5 apps without Wayland support.

### Fixed

- Finding the executable of Electron apps.
- The window froze while a large AppImage was unpacked.
- Menu entries use absolute icon paths.
- App names can no longer be used for path traversal.

## [1.0.0] - 2025-05-01

First release, written in Python with PyQt6. User, system-wide and custom installs, registration
without unpacking, menu entries, removal of leftovers, light and dark themes, English and Turkish.

[2.0.0]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.4...v2.0.0
[1.0.4]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.3...v1.0.4
[1.0.3]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.2...v1.0.3
[1.0.2]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.1...v1.0.2
[1.0.1]: https://github.com/tunjayoff/appimagemanager/compare/initial_release...v1.0.1
[1.0.0]: https://github.com/tunjayoff/appimagemanager/releases/tag/initial_release
