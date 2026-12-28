# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Version numbers follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.0.1] - 2026-12-28

Security hardening, reliability fixes and polish across the core library, CLI, PolicyKit helper,
GTK 4 interface and packaging.

### Security

- Rejected archive-provided `.aim_managed` files, duplicate archive entries and chained relative
  symlinks that escape the extraction root. Managed marker files are now written with
  `create_new(true)` after removing any existing entry or symlink.
- Hardened `appimagemanager-helper`: atomic staging and rollback under `/opt/appimage-manager/.tmp*`
  with `SIGKILL` recovery and an exclusive `.aim-helper.lock`, `O_NOFOLLOW`/`O_NONBLOCK` and
  `PKEXEC_UID` ownership checks on sources, single-level target path validation, and ownership checks
  before removing `.desktop` entries or icons.
- Added extraction size, entry count and compression ratio limits to guard against SquashFS
  decompression bombs, plus overflow-safe ELF header parsing and 96-byte SquashFS v4 superblock
  validation during fallback scanning.
- Passed app and profile environment variables into Bubblewrap via `--setenv` instead of applying
  them to `bwrap` itself, preventing `LD_PRELOAD` from running outside the sandbox.
- Routed `~/.local/bin/<slug>` through `appimagemanager run` when the sandbox is enabled, and
  replaced the `.desktop` entry filter with a strict section and key allowlist (`[Desktop Entry]`
  and `[Desktop Action <name>]`) to block KDE KConfig bypasses.
- Blocked system command shadowing (such as an AppImage named `sudo`) by checking `PATH` and system
  binary directories, falling back to `<slug>-appimage`.
- Switched database decoding of `launch_profile_json` and `install_mode_json` to fail-closed and
  rejected unknown future database schema versions.
- Required confirmation (or `--yes`) before `appimagemanager remove --purge-data` deletes guessed
  XDG directories, kept non-interactive runs limited to the app's sandbox folder, and verified
  `.aim_managed` before deleting extracted directories.
- Kept private file permissions (`0600`/`0700`) private when adding execute bits (`mode | 0o100`),
  enforced HTTPS and asset size limits on update downloads, and escaped terminal control sequences
  in human-readable CLI output.

### Added

- Startup error dialog in the GTK window when initialization fails (for example, a damaged
  database), with technical details, copy and open-data-folder actions.
- Update cancellation (`CancelJob`) during downloads and an in-app confirmation flow to upgrade
  renamed apps (`force_target`).
- Support for `.upd_info` release channels and tags (`latest`, `latest-pre`, `latest-all` and named
  tags), optional `GITHUB_TOKEN`/`GH_TOKEN` authentication with unauthenticated fallback on `401`,
  and structured error reporting for rate limits (`403`/`429`), missing releases (`404`), FUSE
  failures and immediate app exits.
- Desktop notifications for watched folders when the window is inactive, "All Files" picker filter
  for extensionless AppImages, and visible version 1 migration results.

### Changed

- Moved profile saving to a locked, atomic core operation (`save_launch_profile`) shared by the GUI
  so the database, `.desktop` entry and command wrapper stay in sync; closing the window while busy
  now preserves pending profile edits.
- Re-checked system tools (`bwrap`, `fuse2`, `pkexec`) on refresh and window focus, and improved
  FUSE 2 detection to check `/dev/fuse` and `libfuse.so.2` in addition to `fusermount`.
- Updated the 256×256 PNG application icon from the scalable SVG with a transparent background and
  unified Turkish leftover terminology ("Kalıntı").
- Made CLI `install` respect `default_install_mode` and `default_sandbox` (only when `bwrap` is
  available), reject conflicting `--dir` / `update <app> --all` flags, show update progress, and
  capture `stdout` alongside `stderr` in startup logs.
- Added test/lint and tag-version verification to the release workflow, headless CLI tests to CI,
  `checkdepends=('bubblewrap')` to the Arch `PKGBUILD`, preferred `pkexec` and
  `gtk-update-icon-cache` in `.deb` dependencies, and absolute `Exec=` paths in `make install-user`.

### Fixed

- Toasts in the GTK window no longer appear hidden behind open Install or Preferences dialogs.
- Preserved unsaved launch drafts on save errors, retained known available updates after transient
  check errors, prevented older duplicate files in the install queue from overwriting newer ones,
  preserved the recommended Qt X11 setting on Reset, and stopped folder watch notifications for
  self-updated apps.
- Fixed SemVer comparison for zero-padded prereleases (`1.0.0-rc.01`), numeric revision suffixes
  (`1.2.3-1`) and mixed-case prereleases, plus digit-leading filename derivation (`7zip.AppImage`),
  `.DirIcon` SVG/SVGZ detection, `.desktop` directory collisions and absolute `Exec=/usr/bin/...`
  entrypoints.
- Fixed version 1 migration so out-of-library `"registered"` entries stay `RegisterInPlace`, slug
  collisions generate unique slugs, and corrupt `installed.json` files are quarantined and reported.
- Fixed `scan --clean` accounting for skipped-in-use entries, included the version 1 library folder
  in maintenance scans, and reordered uninstall deletion to avoid half-removed apps.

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

[2.0.1]: https://github.com/tunjayoff/appimagemanager/compare/v2.0.0...v2.0.1
[2.0.0]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.4...v2.0.0
[1.0.4]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.3...v1.0.4
[1.0.3]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.2...v1.0.3
[1.0.2]: https://github.com/tunjayoff/appimagemanager/compare/v1.0.1...v1.0.2
[1.0.1]: https://github.com/tunjayoff/appimagemanager/compare/initial_release...v1.0.1
[1.0.0]: https://github.com/tunjayoff/appimagemanager/releases/tag/initial_release
