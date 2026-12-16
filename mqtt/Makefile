.PHONY: build release icons install


build:
	cargo build 

release:
	cargo build --release

icons:
	for s in 16 24 32 48 64 128 256 512; do install -Dm644 assets/icon-$$s.png ~/.local/share/icons/hicolor/$${s}x$${s}/apps/sucklessMqtt.png; done
	install -Dm644 assets/icon.svg ~/.local/share/icons/hicolor/scalable/apps/sucklessMqtt.svg
	install -Dm644 assets/mqttsuckless.desktop ~/.local/share/applications/sucklessMqtt.desktop
	sed -i 's|^Exec=sucklessMqtt|Exec=$(HOME)/.local/bin/sucklessMqtt|' ~/.local/share/applications/sucklessMqtt.desktop


install: release icons
	install -Dm755 target/release/sucklessMqtt ~/.local/bin/sucklessMqtt
