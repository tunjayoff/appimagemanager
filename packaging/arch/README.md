# Arch Linux package

Build and install the version named in `PKGBUILD`:

```sh
cd packaging/arch
makepkg -si
```

`makepkg` downloads the tagged release from GitHub, not your working copy. It fails until that tag
exists.

## Releasing to the AUR

1. Push the tag, for example `v2.0.0`.
2. Set `pkgver` in `PKGBUILD` and reset `pkgrel` to 1.
3. Run `updpkgsums`. It replaces `SKIP` in `sha256sums` with the checksum of the release archive.
4. Run `makepkg --printsrcinfo > .SRCINFO`.
5. Build once with `makepkg -s`, then commit `PKGBUILD` and `.SRCINFO` to the AUR repository.

CI builds the package from the current commit and fails if `.SRCINFO` does not match `PKGBUILD`.
