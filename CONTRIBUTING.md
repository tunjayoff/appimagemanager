# Contributing

Send small fixes as a pull request right away. For anything larger, open an issue first so we can
agree on the approach before you spend time on it. Security problems go through
[SECURITY.md](SECURITY.md), not through public issues.

## Building

You need Rust 1.89, GTK 4.14 and Libadwaita 1.5, or newer.

```sh
# Arch Linux
sudo pacman -S --needed base-devel rust gtk4 libadwaita

# Debian 13, Ubuntu 24.04 (Rust from https://rustup.rs)
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev

# Fedora
sudo dnf install gcc pkgconf-pkg-config rust cargo rustfmt clippy gtk4-devel libadwaita-devel
```

```sh
cargo run -p aim-app                  # window
cargo run -p aim-app -- list --json   # command line
RUST_LOG=debug cargo run -p aim-app   # with debug messages on stderr
```

A development build works on your real library. To keep the two apart, start it with another home
folder:

```sh
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_CACHE_HOME HOME="$(mktemp -d)" \
    target/debug/appimagemanager
```

## Code layout

- `crates/aim-core`: everything that touches files. Reading AppImages, installing, updating,
  launching, the root helper's logic, the database and translations. It does not depend on GTK.
- `crates/aim-gui`: the window. `state/` holds the model and a pure update function. Widgets display
  the model and send messages; they keep no state of their own.
- `crates/aim-app`: the `appimagemanager` and `appimagemanager-helper` binaries.
- `data/`: desktop entry, AppStream metadata, PolicyKit policy and icons.
- `packaging/`: see [packaging/README.md](packaging/README.md).

## Checks

CI runs these four commands. `make lint` covers the first three, `make test` the last.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p aim-app --no-default-features -- -D warnings
cargo test --workspace
```

The sandbox tests skip themselves if `bwrap` is missing or not allowed to create namespaces.

`unsafe`, `unwrap` and `expect` are rejected by the lints, in tests too. Return an error, or use
`unwrap_or_else(|e| panic!("..."))` in a test. Clippy's `pedantic` group is on; if a lint is wrong for
a line, put a narrow `#[allow]` on that line.

Other things reviews look for:

- A bug fix comes with a test that fails without it. Window behaviour that lives in the model can be
  tested without a display in `crates/aim-gui/src/state/tests.rs`.
- No test opens a window. If you change widgets, try the three layouts (wider than 719 px, 561 to
  719 px, up to 560 px), resize between them, and switch the language in each.
- Names, comments, paths and release notes come from strangers. Never treat them as markup, as shell
  input or as a trusted path.
- Changes that users notice go into [CHANGELOG.md](CHANGELOG.md).
- After editing `packaging/arch/PKGBUILD`, run `makepkg --printsrcinfo > .SRCINFO` in that directory.
  CI compares the two.

## Translations

The texts are in `crates/aim-core/locales/`, one per line. Edit a text in every language and leave
placeholders such as `{name}` as they are. Tests check that all files have the same keys and
placeholders and that no key is unused.

To add a language, for example German:

1. Copy `en.json` to `de.json` and translate the values.
2. Add `Language::De` in `crates/aim-core/src/i18n.rs`: its code, its own name, the locale prefixes it
   is detected by, and the file in `Catalogs`. Extend the tests there.
3. Add it to `LANGUAGES` in `crates/aim-gui/src/dialogs/preferences.rs` and, in the same position, to
   the list of names in `Content::new`.
4. Set its decimal separator and date format in `crates/aim-gui/src/state/view_model.rs`.
5. Add it to `translations_use_the_same_placeholders` in `crates/aim-gui/src/state/tests.rs` and to
   the tests in `error_text.rs`.
6. Translate the entries in `data/*.desktop` and `data/*.policy`.

The compiler reports most of the places you forget.

## License

By contributing you agree that your work is released under the [MIT License](LICENSE).
