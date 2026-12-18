# Build, test and check B for Bundle.
#
# make            build the release binary (target/release/b-for-bundle, .exe on Windows)
# make test       run every test
# make check      Clippy, tests, doc tests, documentation coverage and whitespace; run it before every commit
# make install    install the binary into $(PREFIX)/bin (Linux)
.PHONY: all build test check install uninstall clean

PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
DESTDIR ?=
CARGO ?= cargo
INSTALL ?= install

all: build

build:
	$(CARGO) build --release --locked

test:
	$(CARGO) test --locked --all-targets

check:
	$(CARGO) clippy --locked --all-targets -- -D warnings
	$(CARGO) test --locked --all-targets
	$(CARGO) test --locked --doc
	$(CARGO) rustdoc --locked --lib -- -D warnings -D missing_docs
	git diff --check
	git diff --cached --check

install: build
	$(INSTALL) -Dm755 target/release/b-for-bundle $(DESTDIR)$(BINDIR)/b-for-bundle

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/b-for-bundle

clean:
	$(CARGO) clean
