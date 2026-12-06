CARGO ?= cargo
PREFIX ?= $(HOME)/.local
DESTDIR ?=
BIN_NAME := ez
RELEASE_BIN := target/release/$(BIN_NAME)
DEBUG_BIN := target/debug/$(BIN_NAME)
VERSION := $(shell sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
HOST_TRIPLE := $(shell rustc -vV 2>/dev/null | sed -n 's/^host: //p')
TARGET_TAG := $(if $(HOST_TRIPLE),$(HOST_TRIPLE),$(shell uname -s | tr '[:upper:]' '[:lower:]')-$(shell uname -m))
DIST_DIR := dist
PKG_NAME := $(BIN_NAME)-$(VERSION)-$(TARGET_TAG)

.PHONY: all build debug release install uninstall update test check fmt clippy doctor dist clean run help

all: release

help:
	@printf "ez build targets:\n"
	@printf "  make build / release   Build optimised release binary (%s)\n" "$(RELEASE_BIN)"
	@printf "  make debug             Build debug binary (%s)\n" "$(DEBUG_BIN)"
	@printf "  make install           Build release and install to %s/bin/%s\n" "$(PREFIX)" "$(BIN_NAME)"
	@printf "  make uninstall         Remove %s/bin/%s\n" "$(PREFIX)" "$(BIN_NAME)"
	@printf "  make update            Pull latest changes and reinstall %s\n" "$(BIN_NAME)"
	@printf "  make dist              Create portable tarball in %s/\n" "$(DIST_DIR)"
	@printf "  make test              Run workspace tests\n"
	@printf "  make check             Run fmt --check, clippy, and tests\n"
	@printf "  make doctor            Check compiler and optional runtime tools\n"
	@printf "  make run               Build debug and launch ez in current directory\n"
	@printf "  make clean             Remove build and dist artefacts\n"

build: release

release:
	$(CARGO) build --release --locked

debug:
	$(CARGO) build --locked

run: debug
	./$(DEBUG_BIN)

install: release
	mkdir -p "$(DESTDIR)$(PREFIX)/bin"
	install -m 755 "$(RELEASE_BIN)" "$(DESTDIR)$(PREFIX)/bin/$(BIN_NAME)"
	@printf "Installed %s to %s/bin/%s\n" "$(BIN_NAME)" "$(DESTDIR)$(PREFIX)" "$(BIN_NAME)"
	@case ":$$PATH:" in \
		*":$(PREFIX)/bin:"*) ;; \
		*) printf "Note: %s/bin is not in your PATH. Add: export PATH=\"%s/bin:\$$PATH\"\n" "$(PREFIX)" "$(PREFIX)" ;; \
	esac

uninstall:
	rm -f "$(DESTDIR)$(PREFIX)/bin/$(BIN_NAME)"

update:
	@if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then \
		printf "Error: make update must be run inside a git clone.\n" >&2; \
		exit 1; \
	fi
	@printf "Updating %s (current: %s @ %s)...\n" "$(BIN_NAME)" "$(VERSION)" "$$(git rev-parse --short HEAD)"
	git pull --ff-only
	$(MAKE) install PREFIX="$(PREFIX)" DESTDIR="$(DESTDIR)"
	@printf "Updated %s to %s @ %s\n" "$(BIN_NAME)" "$$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)" "$$(git rev-parse --short HEAD)"

test:
	$(CARGO) test --workspace --locked

fmt:
	$(CARGO) fmt --check

clippy:
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings

check: fmt clippy test

dist: release
	rm -rf "$(DIST_DIR)/$(PKG_NAME)"
	mkdir -p "$(DIST_DIR)/$(PKG_NAME)/docs"
	install -m 755 "$(RELEASE_BIN)" "$(DIST_DIR)/$(PKG_NAME)/$(BIN_NAME)"
	install -m 755 install.sh "$(DIST_DIR)/$(PKG_NAME)/install.sh"
	cp README.md "$(DIST_DIR)/$(PKG_NAME)/README.md"
	cp docs/KEYBINDINGS.md "$(DIST_DIR)/$(PKG_NAME)/docs/KEYBINDINGS.md"
	tar -C "$(DIST_DIR)" -czf "$(DIST_DIR)/$(PKG_NAME).tar.gz" "$(PKG_NAME)"
	rm -rf "$(DIST_DIR)/$(PKG_NAME)"
	@if command -v sha256sum >/dev/null 2>&1; then \
		(cd "$(DIST_DIR)" && sha256sum "$(PKG_NAME).tar.gz" > "$(PKG_NAME).tar.gz.sha256"); \
	elif command -v shasum >/dev/null 2>&1; then \
		(cd "$(DIST_DIR)" && shasum -a 256 "$(PKG_NAME).tar.gz" > "$(PKG_NAME).tar.gz.sha256"); \
	fi
	@printf "Created %s/%s.tar.gz\n" "$(DIST_DIR)" "$(PKG_NAME)"

doctor:
	@printf "Checking build prerequisites:\n"
	@for tool in rustc cargo cc git; do \
		if command -v "$$tool" >/dev/null 2>&1; then \
			printf "  [ok]   %s (%s)\n" "$$tool" "$$(command -v "$$tool")"; \
		else \
			printf "  [miss] %s (required to build from source)\n" "$$tool"; \
		fi; \
	done
	@if command -v rustc >/dev/null 2>&1; then \
		printf "         rustc version: %s (edition 2024 requires >= 1.85)\n" "$$(rustc --version)"; \
	fi
	@printf "\nChecking optional runtime tools:\n"
	@for tool in gh wl-copy xclip xsel clangd rust-analyzer basedpyright-langserver typescript-language-server; do \
		if command -v "$$tool" >/dev/null 2>&1; then \
			printf "  [ok]   %s\n" "$$tool"; \
		else \
			printf "  [--]   %s (optional)\n" "$$tool"; \
		fi; \
	done

clean:
	$(CARGO) clean
	rm -rf "$(DIST_DIR)"
