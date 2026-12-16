build:
	cargo build

release:
	cargo build --release

test:
	cargo test

icons:
	for s in 16 24 32 48 64 128 256 512; do install -Dm644 assets/icon-$$s.png ~/.local/share/icons/hicolor/$${s}x$${s}/apps/sucklessSerial.png; done
	install -Dm644 assets/icon.svg ~/.local/share/icons/hicolor/scalable/apps/sucklessSerial.svg
	install -Dm644 assets/serialsuckless.desktop ~/.local/share/applications/sucklessSerial.desktop
	sed -i 's|^Exec=sucklessSerial|Exec=$(HOME)/.local/bin/sucklessSerial|' ~/.local/share/applications/sucklessSerial.desktop

install: release icons
	install -Dm755 target/release/sucklessSerial ~/.local/bin/sucklessSerial

.PHONY: build release test icons install
