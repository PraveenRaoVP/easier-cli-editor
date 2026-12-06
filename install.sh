#!/bin/sh
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
DESTDIR="${DESTDIR:-}"
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
BIN_NAME="ez"
TARGET_DIR="${DESTDIR}${PREFIX}/bin"

need_cmd() {
    command -v "$1" >/dev/null 2>&1
}

# If run from an extracted `make dist` tarball, install the prebuilt binary directly.
if [ -x "$SCRIPT_DIR/$BIN_NAME" ] && [ ! -f "$SCRIPT_DIR/Cargo.toml" ]; then
    mkdir -p "$TARGET_DIR"
    install -m 755 "$SCRIPT_DIR/$BIN_NAME" "$TARGET_DIR/$BIN_NAME"
    printf "Installed prebuilt %s to %s/%s\n" "$BIN_NAME" "$TARGET_DIR" "$BIN_NAME"
else
    if [ ! -f "$SCRIPT_DIR/Cargo.toml" ]; then
        printf "Error: run install.sh from the repository root or an extracted release archive.\n" >&2
        exit 1
    fi

    if ! need_cmd cargo || ! need_cmd rustc; then
        printf "Error: Rust toolchain (rustc >= 1.85 and cargo) is required to build from source.\n" >&2
        printf "Install it via your package manager or https://rustup.rs\n" >&2
        exit 1
    fi

    # Check rustc >= 1.85 (required for Rust edition 2024).
    RUSTC_VER="$(rustc --version | awk '{print $2}')"
    RUSTC_MAJOR="$(printf "%s" "$RUSTC_VER" | cut -d. -f1)"
    RUSTC_MINOR="$(printf "%s" "$RUSTC_VER" | cut -d. -f2)"
    if [ "$RUSTC_MAJOR" -lt 1 ] || { [ "$RUSTC_MAJOR" -eq 1 ] && [ "$RUSTC_MINOR" -lt 85 ]; }; then
        printf "Error: rustc %s is too old; Rust 1.85 or newer is required (edition 2024).\n" "$RUSTC_VER" >&2
        printf "Run 'rustup update' or update your system Rust package.\n" >&2
        exit 1
    fi

    if ! need_cmd cc && ! need_cmd gcc && ! need_cmd clang; then
        printf "Error: a C compiler (cc, gcc, or clang) is required for bundled tree-sitter/sqlite.\n" >&2
        printf "Install build-essential (Debian/Ubuntu), base-devel (Arch), gcc (Fedora), or Xcode CLT (macOS).\n" >&2
        exit 1
    fi

    printf "Building %s in release mode...\n" "$BIN_NAME"
    (cd "$SCRIPT_DIR" && cargo build --release --locked)
    mkdir -p "$TARGET_DIR"
    install -m 755 "$SCRIPT_DIR/target/release/$BIN_NAME" "$TARGET_DIR/$BIN_NAME"
    printf "Installed %s to %s/%s\n" "$BIN_NAME" "$TARGET_DIR" "$BIN_NAME"
fi

case ":${PATH:-}:" in
    *":${PREFIX}/bin:"*) ;;
    *)
        printf "Note: %s/bin is not on your PATH.\n" "$PREFIX"
        printf "Add this to your shell profile (~/.bashrc, ~/.zshrc, etc.):\n"
        printf "  export PATH=\"%s/bin:\$PATH\"\n" "$PREFIX"
        ;;
esac
