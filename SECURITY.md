# Security

## Reporting a vulnerability

Use **Report a vulnerability** on the
[security page](https://github.com/tunjayoff/appimagemanager/security) of the repository. If the
button is missing, write to the address in [Cargo.toml](Cargo.toml). Please do not open a public
issue.

Include the version, the steps to reproduce the problem, and what an attacker gains. An AppImage or
manifest that triggers it helps most. One person maintains this project in their spare time, so there
is no guaranteed response time and no bounty. You will be credited unless you prefer not to be.

Only 2.x receives fixes. The Python versions (1.x) do not.

## Reading an AppImage

AppImages are not executed to find out their name, icon, version or update source. The ELF header and
the SquashFS image are parsed in Rust. This project forbids `unsafe` in its own code, but its
dependencies use it, and SQLite is written in C.

Desktop entries and icons larger than 16 MiB are rejected rather than truncated. Text from AppImages
and release notes is shown literally in the GUI (not as markup), and terminal control/escape
sequences and Unicode bidi overrides are escaped in human-readable CLI output.

## Unpacking and integration

- A path with `..`, duplicate archive paths, root-level `.aim_managed` entries, or a relative link
  (including chained links) that leads out of the app's folder aborts the installation.
- Absolute links are skipped.
- Before each write, the real location of the parent directory is checked, deferred directory
  permission changes verify `symlink_metadata().is_dir()`, and after extraction every symlink is
  resolved to confirm it stays inside the app's folder. The `.aim_managed` marker is created
  exclusively (`create_new(true)`) after removing any pre-existing entry.
- Unpacking enforces limits on total extracted size, entry count and compression ratio to defend
  against decompression bombs.
- Permissions are limited to `0755`. Setuid, setgid, sticky and world-writable bits are dropped.
  Making a registered or launched AppImage executable adds only the owner execute bit (`0100`).
- Command shadowing protection: if a command with the same slug already exists elsewhere on `PATH`
  (including `/usr/bin`, `/bin`, `/usr/sbin` and `/sbin`), AppImage Manager avoids shadowing it by
  using `<slug>-appimage` (or refusing the conflict) instead of placing a colliding wrapper in
  `~/.local/bin` or `/usr/local/bin`.
- When rewriting `.desktop` entries, a strict section allowlist keeps only exact `[Desktop Entry]`
  (at most once) and `[Desktop Action <name>]` (`A-Za-z0-9-` only), dropping all other sections and
  malformed `[`-prefixed headers (such as KDE KConfig `[\x44esktop Entry]`, `[Desktop Entry]x`,
  `[Desktop Entry] [x` and `[Desktop Entry][$i]`). Invalid keys, localized/shell-expanded
  `Exec[...]` / `Exec[$e]` variants, and `X-KDE-SubstituteUID` / `X-KDE-Username` are stripped.

## System-wide installs

The window and the command line run as your user. Only installing, upgrading and removing system-wide
apps starts `appimagemanager-helper` as root, through `pkexec`. PolicyKit asks for an administrator
password every time (`auth_admin`).

The helper takes one argument, a manifest file. It checks every path in it again, starts no shell, and
writes only below these directories:

- `/opt/appimage-manager`
- `/usr/local/bin`
- `/usr/local/share/applications`
- `/usr/share/icons/hicolor`

Its security checks enforce:

- Target paths in `/opt/appimage-manager`, `/usr/local/bin` and `/usr/local/share/applications` must
  be direct single-level children beneath canonicalized allowed roots; recursive copies reject links
  that escape the destination.
- Source files and directories are validated without following symlinks (`O_NOFOLLOW`), checked for
  expected file type and ownership (`PKEXEC_UID`), and written through temporary files with explicit
  permissions (`0755`/`0644`) and atomic `rename` (never copying special bits or following destination
  symlinks).
- System-wide upgrades stage into `/opt/appimage-manager/.tmp*` and swap atomically, restoring the
  previous version if any step fails.
- It can also delete apps of version 1 from `/opt/appimage-manager-apps` and `.desktop` files from
  `/usr/share/applications`. Deletions verify AppImage Manager ownership (`.aim_managed`, managed
  `.desktop` markers, managed bin wrappers, `appimagemanager-` icon prefix), never replace foreign
  commands in `/usr/local/bin`, and refuse to shadow system commands in `/usr/bin`, `/bin`,
  `/usr/sbin` or `/sbin`.

## Updates

Updates are fetched from GitHub Releases only when you ask for them. The HTTP client enforces
`https_only(true)`, blocking plain HTTP URLs and HTTPS-to-HTTP redirects. Downloads enforce the
announced `asset_size` (both during streaming and as an exact final size check) as well as a hard
4 GiB safety ceiling.

If GitHub lists a SHA-256 digest for the file, the download is hashed while streaming and must match
it. If no digest is listed or the digest format is unrecognized, a warning is logged and the download
cannot be verified. Optional `GITHUB_TOKEN`/`GH_TOKEN` credentials are sent only to the GitHub API,
never to asset download URLs.

## What this does not protect against

- **The app itself.** Once you launch it without the sandbox, it can do anything your user can.
- **A compromised publisher.** Embedded signatures are not verified. The digest comes from the same
  place as the file, so it catches damaged downloads and nothing more.
- **Malware already running as you.** The helper copies files that your account prepared. They could
  be exchanged after you type the password. Do not approve a prompt you did not cause.
- **System-wide installs after `make install-user`.** The PolicyKit policy names
  `/usr/lib/appimagemanager/appimagemanager-helper`. A helper in your home folder can be modified by
  any program you run, and the password prompt is then a generic one. Use a distribution package if
  you want system-wide apps.

## The sandbox

The optional sandbox runs an app through [Bubblewrap](https://github.com/containers/bubblewrap). It
keeps a well-behaved app away from your files. It is not a barrier against an app that tries to get
out.

When sandboxing is enabled for a user-installed app, both its menu entry and its terminal command
(`~/.local/bin/<slug>`) invoke `appimagemanager run`, so the sandbox is enforced from the terminal as
well as the desktop menu. Application and profile environment variables (including `[Desktop Action]`
overrides) are passed via `bwrap --setenv` rather than to `bwrap`'s own environment, preventing
untrusted variables such as `LD_PRELOAD` from executing outside the sandbox. Note that values passed
through `bwrap --setenv` appear on `bwrap`'s command line and are therefore visible to other local
users in `/proc/<pid>/cmdline`; do not place secrets or API tokens in a launch profile on shared
multi-user systems.

| Resource | Inside the sandbox |
| --- | --- |
| Home folder | An empty one per app. Read access to the real one can be turned on. |
| Shared folders | Readable and writable. Sharing your whole home folder defeats the sandbox. |
| `/usr`, `/etc`, `/opt`, `/sys` | Visible, read-only |
| Other processes | Hidden (separate PID namespace) |
| Network, graphics, audio | On by default, one switch each |
| Environment & IPC | Inherits existing session environment variables and shares the IPC namespace |
| Wayland and X11 sockets | Reachable. X11 lets an app watch the input and windows of other X11 apps. |
| D-Bus session bus | Always reachable, not filtered |

The last rows are deliberate trade-offs. Notifications, portals and other desktop features need the
D-Bus session bus, and filtering it would take a proxy that is not part of this project. The cost is
that a sandboxed app can ask other programs in your session to open files or start commands outside
the sandbox, and can read inherited session environment variables. If that matters to you, use a
Flatpak with a filtered bus or a virtual machine.

The menu entry of a system-wide app is shared by all users and starts the app without the sandbox.
Launch it from AppImage Manager or with `appimagemanager run` to apply your settings.
