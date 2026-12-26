#!/usr/bin/env bash
set -euo pipefail

# Builds a Debian package (.deb) compatible with Astra Linux 1.7 (dpkg 1.19,
# glibc 2.28, xz compression only), Astra Linux 1.8, Ubuntu 24.04, and 26.04.
#
# Usage:
#   ./scripts/build-deb.sh [options]
#
# Options:
#   --version <VER>    Package version (default: $DISPLAY_INSPECTOR_VERSION or next-version.sh)
#   --arch <ARCH>      Debian arch (default: $DEB_ARCH or `dpkg --print-architecture`)
#   --binary <PATH>    Use an already-compiled display-inspector binary (skip cargo build)
#   --out-dir <DIR>    Output directory (default: dist)
#   --zigbuild         Build with cargo-zigbuild targeting x86_64-unknown-linux-gnu.2.28
#   --skip-verify      Skip running verify-binary-abi.sh after building
#   --warn-glibc       Pass --warn-glibc to verify-binary-abi.sh (for local dev builds)
#   --lintian          Run lintian against the produced .deb if installed

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CARGO_BIN="${HOME}/.cargo/bin"
if ! command -v cargo >/dev/null 2>&1 && [[ -x "${CARGO_BIN}/cargo" ]]; then
  export PATH="${CARGO_BIN}:${PATH}"
fi

VERSION="${DISPLAY_INSPECTOR_VERSION:-}"
DEB_ARCH="${DEB_ARCH:-}"
BINARY_PATH=""
OUT_DIR="${ROOT_DIR}/dist"
USE_ZIGBUILD=0
SKIP_VERIFY=0
WARN_GLIBC=0
RUN_LINTIAN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    --arch)
      DEB_ARCH="${2:-}"
      shift 2
      ;;
    --binary)
      BINARY_PATH="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    --zigbuild)
      USE_ZIGBUILD=1
      shift
      ;;
    --skip-verify)
      SKIP_VERIFY=1
      shift
      ;;
    --warn-glibc)
      WARN_GLIBC=1
      shift
      ;;
    --lintian)
      RUN_LINTIAN=1
      shift
      ;;
    -h|--help)
      sed -n '3,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

if [[ -z "$VERSION" ]]; then
  VERSION="$("${ROOT_DIR}/scripts/next-version.sh")"
fi

if [[ -z "$DEB_ARCH" ]]; then
  if command -v dpkg >/dev/null 2>&1; then
    DEB_ARCH="$(dpkg --print-architecture)"
  else
    case "$(uname -m)" in
      x86_64) DEB_ARCH="amd64" ;;
      aarch64) DEB_ARCH="arm64" ;;
      *) DEB_ARCH="$(uname -m)" ;;
    esac
  fi
fi

mkdir -p "$OUT_DIR"

if [[ -z "$BINARY_PATH" ]]; then
  echo "==> Building display-inspector v${VERSION} (arch=${DEB_ARCH}, zigbuild=${USE_ZIGBUILD})"
  if [[ "$USE_ZIGBUILD" -eq 1 ]]; then
    DISPLAY_INSPECTOR_VERSION="$VERSION" cargo zigbuild \
      --bin display-inspector \
      --all-features \
      --release \
      --target x86_64-unknown-linux-gnu.2.28
    BINARY_PATH="${ROOT_DIR}/target/x86_64-unknown-linux-gnu/release/display-inspector"
  else
    DISPLAY_INSPECTOR_VERSION="$VERSION" cargo build \
      --bin display-inspector \
      --all-features \
      --release
    BINARY_PATH="${ROOT_DIR}/target/release/display-inspector"
  fi
fi

if [[ ! -x "$BINARY_PATH" ]]; then
  echo "ERROR: binary not found or not executable: ${BINARY_PATH}" >&2
  exit 1
fi

STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING"' EXIT

echo "==> Staging Debian package layout for display-inspector_${VERSION}_${DEB_ARCH}.deb"
install -d -m 0755 \
  "${STAGING}/DEBIAN" \
  "${STAGING}/usr/bin" \
  "${STAGING}/usr/share/applications" \
  "${STAGING}/usr/share/icons/hicolor/scalable/apps" \
  "${STAGING}/usr/share/metainfo" \
  "${STAGING}/usr/share/man/man1" \
  "${STAGING}/usr/share/bash-completion/completions" \
  "${STAGING}/usr/share/zsh/vendor-completions" \
  "${STAGING}/usr/share/fish/vendor_completions.d" \
  "${STAGING}/usr/share/doc/display-inspector"

# 1. Unified single binary (CLI + TUI + GUI).
install -m 0755 "$BINARY_PATH" "${STAGING}/usr/bin/display-inspector"

# 2. Desktop entry, icon, AppStream metadata.
install -m 0644 "${ROOT_DIR}/packaging/display-inspector.desktop" \
  "${STAGING}/usr/share/applications/display-inspector.desktop"
install -m 0644 "${ROOT_DIR}/packaging/display-inspector.svg" \
  "${STAGING}/usr/share/icons/hicolor/scalable/apps/display-inspector.svg"
install -m 0644 "${ROOT_DIR}/packaging/io.github.display_inspector.metainfo.xml" \
  "${STAGING}/usr/share/metainfo/io.github.display_inspector.metainfo.xml"

# 3. Generated manpage and shell completions.
# Use the staged binary if runnable on this host, otherwise fall back to host binary.
GEN_BIN="$BINARY_PATH"
if ! "$GEN_BIN" --version >/dev/null 2>&1; then
  if [[ -x "${ROOT_DIR}/bin/display-inspector" ]]; then
    GEN_BIN="${ROOT_DIR}/bin/display-inspector"
  else
    echo "ERROR: cannot execute '${BINARY_PATH}' to generate manpage/completions" >&2
    exit 1
  fi
fi

"$GEN_BIN" --generate-manpage "${STAGING}/usr/share/man/man1" >/dev/null
gzip -9n -f "${STAGING}/usr/share/man/man1/display-inspector.1"
chmod 0644 "${STAGING}/usr/share/man/man1/display-inspector.1.gz"

"$GEN_BIN" completions bash > "${STAGING}/usr/share/bash-completion/completions/display-inspector"
chmod 0644 "${STAGING}/usr/share/bash-completion/completions/display-inspector"
"$GEN_BIN" completions zsh > "${STAGING}/usr/share/zsh/vendor-completions/_display-inspector"
chmod 0644 "${STAGING}/usr/share/zsh/vendor-completions/_display-inspector"
"$GEN_BIN" completions fish > "${STAGING}/usr/share/fish/vendor_completions.d/display-inspector.fish"
chmod 0644 "${STAGING}/usr/share/fish/vendor_completions.d/display-inspector.fish"

# 4. Documentation, copyright, and Debian changelog.
install -m 0644 "${ROOT_DIR}/README.md" "${STAGING}/usr/share/doc/display-inspector/README.md"
cat > "${STAGING}/usr/share/doc/display-inspector/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: display-inspector
Source: https://github.com/hulty/display-inspector

Files: *
Copyright: 2026 display-inspector contributors
License: MIT
$(sed 's/^$/./; s/^/ /' "${ROOT_DIR}/LICENSE")
EOF
chmod 0644 "${STAGING}/usr/share/doc/display-inspector/copyright"

CHANGELOG_DATE="$(LC_ALL=C date -R)"
cat > "${STAGING}/usr/share/doc/display-inspector/changelog.Debian" <<EOF
display-inspector (${VERSION}) unstable; urgency=medium

  * Automated release ${VERSION} (universal CLI/TUI/GUI single binary).

 -- display-inspector contributors <maintainers@display-inspector.local>  ${CHANGELOG_DATE}
EOF
gzip -9n -f "${STAGING}/usr/share/doc/display-inspector/changelog.Debian"
chmod 0644 "${STAGING}/usr/share/doc/display-inspector/changelog.Debian.gz"

# 5. DEBIAN/control (no optional debug-only tools from task 030).
INSTALLED_SIZE="$(du -sk "${STAGING}/usr" | awk '{print $1}')"
cat > "${STAGING}/DEBIAN/control" <<EOF
Package: display-inspector
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libc6 (>= 2.28)
Recommends: fonts-dejavu-core | fonts-liberation, libgl1 | libgl1-mesa-glx, libegl1
Maintainer: display-inspector contributors <maintainers@display-inspector.local>
Homepage: https://github.com/hulty/display-inspector
Description: Linux display server resource inspector and leak detector
 Single-binary CLI, TUI, and GUI utility for inspecting Xorg/X11 and
 XWayland clients, monitoring server object allocations, tracking 1-second
 history up to 10,000 records, and detecting live and post-exit resource leaks.
EOF
chmod 0644 "${STAGING}/DEBIAN/control"

# Normalize directory permissions (mktemp -d creates 0700, umask may vary).
chmod 0755 "$STAGING"
find "$STAGING" -type d -exec chmod 0755 {} +

# 6. Build .deb strictly with xz compression (Astra Linux 1.7 dpkg 1.19 compat).
DEB_FILE="${OUT_DIR}/display-inspector_${VERSION}_${DEB_ARCH}.deb"
rm -f "$DEB_FILE"
dpkg-deb --root-owner-group -Zxz --build "$STAGING" "$DEB_FILE"
echo "  Built: ${DEB_FILE}"

if [[ "$SKIP_VERIFY" -eq 0 ]]; then
  VERIFY_ARGS=(--deb "$DEB_FILE")
  if [[ "$WARN_GLIBC" -eq 1 ]]; then
    VERIFY_ARGS+=(--warn-glibc)
  fi
  "${ROOT_DIR}/scripts/verify-binary-abi.sh" "${VERIFY_ARGS[@]}"
fi

if [[ "$RUN_LINTIAN" -eq 1 ]] && command -v lintian >/dev/null 2>&1; then
  echo "==> Running lintian on ${DEB_FILE}"
  lintian --tag-display-limit 0 "$DEB_FILE" || true
fi
