# Packaging

| Format | Defined in | Build with |
| --- | --- | --- |
| Arch Linux | [`arch/PKGBUILD`](arch/PKGBUILD) | `makepkg` |
| Debian, Ubuntu | `[package.metadata.deb]` in [`crates/aim-app/Cargo.toml`](../crates/aim-app/Cargo.toml) | `cargo deb -p aim-app` |
| `~/.local` | [`Makefile`](../Makefile) | `make install-user` |

`cargo deb` comes from `cargo install cargo-deb`. Pushing a `v*` tag makes
`.github/workflows/release.yml` publish the `.deb`, a tarball for x86_64 and `SHA256SUMS.txt`.

## Files to install

| Source | Destination |
| --- | --- |
| `target/release/appimagemanager` | `/usr/bin/` |
| `target/release/appimagemanager-helper` | `/usr/lib/appimagemanager/` |
| `data/*.desktop` | `/usr/share/applications/` |
| `data/*.metainfo.xml` | `/usr/share/metainfo/` |
| `data/*.policy` | `/usr/share/polkit-1/actions/` |
| `data/icons/hicolor/` | `/usr/share/icons/hicolor/` |

The path of the helper is fixed. PolicyKit authorizes it by its absolute path, which is written in
`data/io.github.tunjayoff.AppImageManager.policy` and in `SYSTEM_HELPER_PATH` in
`crates/aim-core/src/paths.rs`. A distribution that uses `/usr/libexec` has to change both.

`make completions` writes the scripts for Bash, Zsh and Fish to `target/completions/`. The Arch package
installs them; the `.deb` does not.

## Dependencies

GTK 4.14 and Libadwaita 1.5 are required, except for a build with `--no-default-features`, which has
only the command line. SQLite is compiled in.

System-wide installs need `pkexec`. `update-desktop-database` and `gtk-update-icon-cache` make new menu
entries and icons show up at once. `bubblewrap` and FUSE 2 are optional.
