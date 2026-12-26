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

Desktop entries and icons are read up to 16 MiB each. Text from AppImages and release notes is shown
literally, not as markup.

## Unpacking

- A path with `..`, or a relative link that leads out of the app's folder, aborts the installation.
- Absolute links are skipped.
- Before each write, the real location of the parent directory is checked, so an archive cannot plant
  a link and then write through it.
- Permissions are limited to `0755`. Setuid, setgid, sticky and world-writable bits are dropped.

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

It can also delete apps of version 1 from `/opt/appimage-manager-apps` and `.desktop` files from
`/usr/share/applications`. It does not replace commands in `/usr/local/bin` that AppImage Manager did
not create.

## Updates

Updates are downloaded over HTTPS from GitHub Releases, and only when you ask for them. If GitHub
lists a SHA-256 digest for the file, the download has to match it. If it lists none, there is nothing
to compare with.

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

| Resource | Inside the sandbox |
| --- | --- |
| Home folder | An empty one per app. Read access to the real one can be turned on. |
| Shared folders | Readable and writable. Sharing your whole home folder defeats the sandbox. |
| `/usr`, `/etc`, `/opt`, `/sys` | Visible, read-only |
| Other processes | Hidden (separate PID namespace) |
| Network, graphics, audio | On by default, one switch each |
| Wayland and X11 sockets | Reachable. X11 lets an app watch the input and windows of other X11 apps. |
| D-Bus session bus | Always reachable, not filtered |

The last row is a deliberate trade-off. Notifications, portals and other desktop features need the
bus, and filtering it would take a proxy that is not part of this project. The cost is that a
sandboxed app can ask other programs in your session to open files or start commands outside the
sandbox. If that matters to you, use a Flatpak with a filtered bus or a virtual machine.

The menu entry of a system-wide app is shared by all users and starts the app without the sandbox.
Launch it from AppImage Manager or with `appimagemanager run` to apply your settings.
