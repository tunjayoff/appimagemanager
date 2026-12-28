.PHONY: build build-cli completions run test lint fmt install-user uninstall-user clean

PREFIX ?= $(HOME)/.local

build:
	cargo build --release -p aim-app

build-cli:
	cargo build --release -p aim-app --no-default-features

target/release/appimagemanager:
	cargo build --release --locked -p aim-app

completions: target/release/appimagemanager
	mkdir -p target/completions
	target/release/appimagemanager completions bash > target/completions/appimagemanager
	target/release/appimagemanager completions zsh > target/completions/_appimagemanager
	target/release/appimagemanager completions fish > target/completions/appimagemanager.fish

run:
	cargo run -p aim-app

test:
	cargo test --workspace
	cargo test -p aim-app --no-default-features

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo clippy -p aim-app --no-default-features --all-targets -- -D warnings

fmt:
	cargo fmt --all

install-user: build
	$(MAKE) completions
	install -Dm755 target/release/appimagemanager $(PREFIX)/bin/appimagemanager
	install -Dm755 target/release/appimagemanager-helper $(PREFIX)/lib/appimagemanager/appimagemanager-helper
	install -d "$(PREFIX)/share/applications"
	awk -v exec_line="Exec=$(PREFIX)/bin/appimagemanager %F" '/^Exec=/ { print exec_line; next } { print }' data/io.github.tunjayoff.AppImageManager.desktop > "$(PREFIX)/share/applications/io.github.tunjayoff.AppImageManager.desktop"
	chmod 644 "$(PREFIX)/share/applications/io.github.tunjayoff.AppImageManager.desktop"
	install -Dm644 data/io.github.tunjayoff.AppImageManager.metainfo.xml $(PREFIX)/share/metainfo/io.github.tunjayoff.AppImageManager.metainfo.xml
	install -Dm644 data/icons/hicolor/256x256/apps/io.github.tunjayoff.AppImageManager.png $(PREFIX)/share/icons/hicolor/256x256/apps/io.github.tunjayoff.AppImageManager.png
	install -Dm644 data/icons/hicolor/scalable/apps/io.github.tunjayoff.AppImageManager.svg $(PREFIX)/share/icons/hicolor/scalable/apps/io.github.tunjayoff.AppImageManager.svg
	install -Dm644 target/completions/appimagemanager $(PREFIX)/share/bash-completion/completions/appimagemanager
	install -Dm644 target/completions/_appimagemanager $(PREFIX)/share/zsh/site-functions/_appimagemanager
	install -Dm644 target/completions/appimagemanager.fish $(PREFIX)/share/fish/vendor_completions.d/appimagemanager.fish
	-update-desktop-database $(PREFIX)/share/applications
	-gtk-update-icon-cache -f -t $(PREFIX)/share/icons/hicolor

uninstall-user:
	rm -f $(PREFIX)/bin/appimagemanager
	rm -f $(PREFIX)/lib/appimagemanager/appimagemanager-helper
	-rmdir $(PREFIX)/lib/appimagemanager
	rm -f $(PREFIX)/share/applications/io.github.tunjayoff.AppImageManager.desktop
	rm -f $(PREFIX)/share/metainfo/io.github.tunjayoff.AppImageManager.metainfo.xml
	rm -f $(PREFIX)/share/icons/hicolor/256x256/apps/io.github.tunjayoff.AppImageManager.png
	rm -f $(PREFIX)/share/icons/hicolor/scalable/apps/io.github.tunjayoff.AppImageManager.svg
	rm -f $(PREFIX)/share/bash-completion/completions/appimagemanager
	rm -f $(PREFIX)/share/zsh/site-functions/_appimagemanager
	rm -f $(PREFIX)/share/fish/vendor_completions.d/appimagemanager.fish
	-update-desktop-database $(PREFIX)/share/applications
	-gtk-update-icon-cache -f -t $(PREFIX)/share/icons/hicolor

clean:
	cargo clean
