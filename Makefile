# Build, test and check B for Bundle.
#
# make            build the release binary (target/release/b-for-bundle, .exe on Windows)
# make test       run every test
# make check      Clippy, tests, doc tests, documentation coverage and whitespace; run it before every commit
# make install    install the binary, its menu entry and its icons under $(PREFIX) (Linux)
# make windows    cross-compile the Windows program from Linux with cargo-xwin
# make deb / make rpm / make aur    build a Debian, Fedora or Arch package of the committed HEAD into dist/
.PHONY: all build windows test check install uninstall clean deb rpm aur

PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
APPDIR ?= $(PREFIX)/share/applications
ICONDIR ?= $(PREFIX)/share/icons/hicolor
ICON_SIZES := 32 48 64 128 256 512
DESTDIR ?=
CARGO ?= cargo
INSTALL ?= install
# Extra cargo arguments, e.g. CARGO_ARGS=--frozen for the offline package builds.
CARGO_ARGS ?=
WINDOWS_TARGET ?= x86_64-pc-windows-msvc
WINDOWS_CARGO ?= $(CARGO) xwin
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

all: build

build:
	$(CARGO) build --release --locked $(CARGO_ARGS)

windows:
	$(WINDOWS_CARGO) build --release --locked --target "$(WINDOWS_TARGET)" $(CARGO_ARGS)

test:
	$(CARGO) test --locked --all-targets $(CARGO_ARGS)

check:
	$(CARGO) clippy --locked --all-targets -- -D warnings
	$(CARGO) test --locked --all-targets
	$(CARGO) test --locked --doc
	$(CARGO) rustdoc --locked --lib -- -D warnings -D missing_docs
	git diff --check
	git diff --cached --check

install: build
	$(INSTALL) -Dm755 target/release/b-for-bundle "$(DESTDIR)$(BINDIR)/b-for-bundle"
	$(INSTALL) -Dm644 packaging/linux/b-for-bundle.desktop "$(DESTDIR)$(APPDIR)/b-for-bundle.desktop"
	for size in $(ICON_SIZES); do \
		$(INSTALL) -Dm644 "packaging/linux/icons/b-for-bundle-$$size.png" "$(DESTDIR)$(ICONDIR)/$${size}x$${size}/apps/b-for-bundle.png" || exit 1; \
	done

uninstall:
	rm -f "$(DESTDIR)$(BINDIR)/b-for-bundle" "$(DESTDIR)$(APPDIR)/b-for-bundle.desktop"
	for size in $(ICON_SIZES); do rm -f "$(DESTDIR)$(ICONDIR)/$${size}x$${size}/apps/b-for-bundle.png"; done

clean:
	$(CARGO) clean

deb rpm aur:
	PACKAGE=b-for-bundle VERSION="$(VERSION)" RPM_SPEC=packaging/rpm/b-for-bundle.spec PKGBUILD=packaging/arch/PKGBUILD \
		FETCH="$(CARGO) fetch --locked" sh packaging/build-package.sh $@
