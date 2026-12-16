# sucklessSubsonic — thin wrapper around cargo.
#
#   make              release build -> target/release/sucklessSubsonic
#   make debug        debug build
#   make run          run (debug); pass args with ARGS="-c path/to/config.yaml"
#   make check        cargo check + clippy + fmt --check
#   make test         cargo test
#   make prototype    build the standalone UI prototype
#   make install      install binary, .desktop file and icons under $(DESTDIR)$(PREFIX)
#   make icon         regenerate assets/icon.png from assets/icon.svg (needs ImageMagick)
#   make uninstall
#   make deps         install Fedora build dependencies (sudo)
#   make clean

NAME     := sucklessSubsonic
CARGO    ?= cargo
PREFIX   ?= $(HOME)/.local
BINDIR   ?= $(PREFIX)/bin
DATADIR  ?= $(PREFIX)/share
ICONDIR  := $(DESTDIR)$(DATADIR)/icons/hicolor
ARGS     ?=

RELEASE_BIN := target/release/$(NAME)
DEBUG_BIN   := target/debug/$(NAME)

.PHONY: all release debug run run-release check fmt lint test prototype \
        install uninstall icon deps clean

all: release

release:
	$(CARGO) build --release --locked

debug:
	$(CARGO) build --locked

run:
	$(CARGO) run --locked -- $(ARGS)

run-release:
	$(CARGO) run --release --locked -- $(ARGS)

check: lint
	$(CARGO) fmt --check

lint:
	$(CARGO) clippy --locked --all-targets -- -D warnings

fmt:
	$(CARGO) fmt

test:
	$(CARGO) test --locked

prototype:
	$(CARGO) build --release --locked --manifest-path prototype/Cargo.toml

install: release
	install -Dm755 $(RELEASE_BIN) $(DESTDIR)$(BINDIR)/$(NAME)
	install -Dm644 assets/subsonicsuckless.desktop $(DESTDIR)$(DATADIR)/applications/$(NAME).desktop
	sed -i 's|^Exec=$(NAME)|Exec=$(BINDIR)/$(NAME)|' $(DESTDIR)$(DATADIR)/applications/$(NAME).desktop
	install -Dm644 assets/icon.svg $(ICONDIR)/scalable/apps/$(NAME).svg
	install -Dm644 assets/icon.png $(ICONDIR)/256x256/apps/$(NAME).png
	-gtk-update-icon-cache -q -t $(ICONDIR) 2>/dev/null
	-update-desktop-database -q $(DESTDIR)$(DATADIR)/applications 2>/dev/null

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/$(NAME)
	rm -f $(DESTDIR)$(DATADIR)/applications/$(NAME).desktop
	rm -f $(ICONDIR)/scalable/apps/$(NAME).svg $(ICONDIR)/256x256/apps/$(NAME).png

icon:
	magick -background none assets/icon.svg -resize 256x256 assets/icon.png

deps:
	sudo dnf install -y alsa-lib-devel gcc gcc-c++ cmake

clean:
	$(CARGO) clean
	$(CARGO) clean --manifest-path prototype/Cargo.toml
