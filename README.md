# AppImage Manager

`appimagemanager` installs AppImages on Linux, adds them to your application menu, keeps them up to
date and removes them again, from a GTK window or from the command line.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/screenshot-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="images/screenshot-light.png">
  <img src="images/screenshot-light.png" alt="The library with installed AppImages, next to a sidebar with filters and recent downloads" width="900">
</picture>

Each app has a page with its launch arguments, environment variables, sandbox switches and the exact
command that will run:

<img src="images/screenshot-detail.png" alt="Launch settings of one app" width="560">

## Install

Arch Linux, from the AUR:

```sh
yay -S appimagemanager
```

Debian 13, Ubuntu 24.04 or newer, with the `.deb` from the
[releases page](https://github.com/tunjayoff/appimagemanager/releases):

```sh
sudo apt install ./appimagemanager_*.deb
```

From source, into `~/.local`:

```sh
git clone https://github.com/tunjayoff/appimagemanager.git
cd appimagemanager
make install-user      # make uninstall-user removes it
```

This needs Rust 1.89, GTK 4.14, Libadwaita 1.5 (or newer versions of each) and `pkg-config`. Package
names are in [CONTRIBUTING.md](CONTRIBUTING.md). For a server or a minimal system, build the command
line without GTK:

```sh
cargo build --release -p aim-app --no-default-features
```

Optional at run time: `fuse2` (`/dev/fuse` and `libfuse.so.2`) to mount unextracted Type 2
AppImages, `bubblewrap` for the sandbox, and PolicyKit (`pkexec`) for system-wide installs.
`appimagemanager diagnostics` shows which of them were found. When FUSE2 is unavailable (including on
systems that only have `fuse3`), unextracted AppImages automatically run with
`APPIMAGE_EXTRACT_AND_RUN=1` so they still start without crashing on missing `libfuse.so.2`.

## Usage

Without arguments, `appimagemanager` opens the window. With a file, it opens the install dialog:

```sh
appimagemanager ~/Downloads/Obsidian.AppImage
```

Everything else is a subcommand. Apps can be given by slug, name or UUID.

```sh
appimagemanager info Obsidian.AppImage          # read name, version and update source
appimagemanager install Obsidian.AppImage       # install, or upgrade the installed version
appimagemanager install -m custom -d ~/Apps Obsidian.AppImage

appimagemanager list --check-health             # report apps with missing files
appimagemanager run obsidian -- --disable-gpu   # start with the saved launch settings
appimagemanager remove obsidian                 # --purge-data also deletes its settings

appimagemanager update --check-only             # look for new versions
appimagemanager update                          # download and install them
appimagemanager update obsidian

appimagemanager scan                            # list leftovers
appimagemanager scan --clean                    # delete those it certainly created
```

`install`, `list`, `info`, `scan` and `diagnostics` accept `--json`. A failed command exits with a
non-zero status.

`info` and the install dialog never run the AppImage. They read the ELF header and the SquashFS image
inside the file.

### Where an app is installed

`install --mode` and the install dialog offer five modes:

| Mode | What happens to the AppImage |
| --- | --- |
| `library` (default) | Copied to `~/.local/share/appimage-manager/library/` |
| `extract` | Unpacked to `~/.local/share/appimage-manager/apps/`; runs without FUSE |
| `system` | Unpacked to `/opt/appimage-manager/` for all users; asks for an administrator password |
| `custom` | Unpacked into an existing folder of your choice (`--dir`) |
| `register` | Stays where it is; only the menu entry and command are created |

In every mode the app gets a menu entry, its icons and a command: `~/.local/bin/<slug>`, or
`/usr/local/bin/<slug>` for `system`. Existing commands that belong to another program (including
system commands on `PATH`) are not overwritten or shadowed. If an install fails halfway, the previous
version is restored.

### Updates

An update source is either embedded in the AppImage (`gh-releases-zsync`) or a GitHub repository that
you enter on the app's page. The latest release is compared with the installed version, and files for
other CPU architectures are skipped. If GitHub lists a SHA-256 digest for the file, the download has
to match it. Launch settings survive an update.

The window looks for updates when it starts, unless you turn that off in the preferences. It never
installs one by itself.

### Sandbox

An app can be started in a [Bubblewrap](https://github.com/containers/bubblewrap) sandbox. It then
sees an empty home folder of its own instead of yours, plus the folders you share with it. Network,
graphics and audio can be switched off separately.

The D-Bus session bus stays reachable, because notifications and portals depend on it. An app can use
it to talk to programs outside the sandbox, so do not rely on this to contain malware.
[SECURITY.md](SECURITY.md) lists what is and is not isolated.

### Shell completions

The Arch package and `make install-user` install them. Otherwise:

```sh
mkdir -p ~/.local/share/bash-completion/completions ~/.config/fish/completions ~/.zfunc
appimagemanager completions bash > ~/.local/share/bash-completion/completions/appimagemanager
appimagemanager completions fish > ~/.config/fish/completions/appimagemanager.fish
appimagemanager completions zsh  > ~/.zfunc/_appimagemanager   # any directory in $fpath
```

Zsh does not search `~/.local`. After `make install-user`, add
`fpath+=(~/.local/share/zsh/site-functions)` before `compinit` in `~/.zshrc`.

## Files

| Path | Content |
| --- | --- |
| `~/.config/appimage-manager/settings.toml` | Preferences |
| `~/.local/share/appimage-manager/apps.db` | Installed apps and their launch settings (SQLite, WAL mode) |
| `~/.local/share/appimage-manager/.aim.lock` | Lets only one process change apps at a time |
| `~/.local/share/appimage-manager/sandboxes/<slug>/` | Home folder of a sandboxed app |
| `~/.cache/appimage-manager/logs/<slug>.log` | `stdout` and `stderr` of an app's last start (unbounded while running, truncated on next launch) |
| `~/.local/share/applications/appimagemanager-<slug>.desktop` | Menu entry |

`XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` are respected.

## Limits

- Updates come from GitHub Releases only, and always as a full download. zsync deltas are not used.
- Type 1 AppImages (the old ISO 9660 format) can be installed in the `library` and `register`
  modes, but not unpacked. Their name is taken from the file name, and they get a generic icon.
- Signatures embedded in AppImages are not verified.
- The interface is available in English and Turkish.

## Coming from version 1

Version 2 is a rewrite in Rust. On first start it imports `installed.json` and `settings.json` from
`~/.config/appimage-manager/` and keeps the originals as `*.json.v1.bak`. Your apps stay where they
are. The Python code is available under the
[`v1.0.4`](https://github.com/tunjayoff/appimagemanager/tree/v1.0.4) tag.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how to build, test and translate.
[CHANGELOG.md](CHANGELOG.md) lists the changes of each release. Report security problems as described
in [SECURITY.md](SECURITY.md).

## Türkçe

`appimagemanager`, AppImage dosyalarını kurar, uygulama menüsüne ekler, günceller ve kaldırır. Hem
pencereden hem komut satırından kullanılır.

Arch Linux'ta `yay -S appimagemanager` ile, Debian 13 ve Ubuntu 24.04 ya da üstünde
[sürümler sayfasındaki](https://github.com/tunjayoff/appimagemanager/releases) `.deb` dosyasıyla
kurabilirsiniz. Kaynaktan kurmak için depoyu indirip `make install-user` çalıştırın; program
`~/.local` altına kurulur.

```sh
appimagemanager                              # pencereyi açar
appimagemanager install Uygulama.AppImage    # kurar, kuruluysa yeni sürüme geçirir
appimagemanager list                         # kurulu uygulamalar
appimagemanager update --check-only          # yeni sürümlere bakar, kurmaz
appimagemanager remove uygulama              # kaldırır
```

Dosyanın adı, simgesi ve sürümü AppImage çalıştırılmadan okunur. Uygulamalar isteğe bağlı olarak
Bubblewrap ile yalıtılabilir. D-Bus oturum veri yolu açık kaldığı için bu yalıtım kötü amaçlı
yazılıma karşı yeterli değildir.

Arayüz sistem dilini izler, Tercihler'den değiştirilebilir. Sürüm 1'deki uygulama listeniz ilk
açılışta aktarılır. Hataları Türkçe de bildirebilirsiniz:
[Issues](https://github.com/tunjayoff/appimagemanager/issues).

## License

[MIT](LICENSE)
