#!/usr/bin/env bash
set -euo pipefail

# Verifies ELF ABI compatibility (GLIBC symbol cap & DT_NEEDED allow-policy)
# and Debian package integrity (xz compression, layout, control metadata).
#
# Usage:
#   ./scripts/verify-binary-abi.sh --binary <path> [--max-glibc 2.28] [--warn-glibc]
#   ./scripts/verify-binary-abi.sh --deb <path> [--max-glibc 2.28] [--warn-glibc]
#   ./scripts/verify-binary-abi.sh --binary <path> --deb <path> ...

BINARY_PATH=""
DEB_PATH=""
MAX_GLIBC="2.28"
WARN_GLIBC=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      BINARY_PATH="${2:-}"
      shift 2
      ;;
    --deb)
      DEB_PATH="${2:-}"
      shift 2
      ;;
    --max-glibc)
      MAX_GLIBC="${2:-}"
      shift 2
      ;;
    --warn-glibc)
      WARN_GLIBC=1
      shift
      ;;
    -h|--help)
      sed -n '3,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

if [[ -z "$BINARY_PATH" && -z "$DEB_PATH" ]]; then
  echo "ERROR: specify at least one of --binary <path> or --deb <path>" >&2
  exit 2
fi

check_version_le() {
  local version="$1"
  local limit="$2"
  local highest
  highest="$(printf '%s\n%s\n' "$version" "$limit" | sort -V | tail -n 1)"
  [[ "$highest" == "$limit" ]]
}

check_elf_binary() {
  local bin="$1"
  local label="$2"
  local errors=0

  if [[ ! -f "$bin" ]]; then
    echo "ERROR [${label}]: binary not found: ${bin}" >&2
    return 1
  fi

  echo "==> Checking ELF DT_NEEDED for ${label} (${bin})"
  local needed_raw
  needed_raw="$(readelf -d "$bin" 2>/dev/null || true)"
  if [[ -z "$needed_raw" ]]; then
    echo "ERROR [${label}]: readelf -d produced no output (not a valid ELF?)" >&2
    return 1
  fi

  local needed_libs
  needed_libs="$(printf '%s\n' "$needed_raw" | sed -n 's/.*Shared library: \[\([^]]*\)\].*/\1/p')"
  local forbidden_re='^(libgtk|libgdk|libX11|libxcb|libXext|libXrender|libXfixes|libXcursor|libXi|libXrandr|libwayland-client|libwayland-cursor|libwayland-egl|libGL(\.|$)|libEGL|libGLESv|libxkbcommon|libdbus-1)'

  local lib
  while IFS= read -r lib; do
    [[ -z "$lib" ]] && continue
    if [[ "$lib" =~ $forbidden_re ]]; then
      echo "ERROR [${label}]: forbidden direct DT_NEEDED library: ${lib}" >&2
      errors=1
    fi
  done <<< "$needed_libs"

  if [[ "$errors" -eq 0 ]]; then
    echo "  DT_NEEDED OK: $(printf '%s' "$needed_libs" | tr '\n' ' ')"
  fi

  echo "==> Checking GLIBC symbol versions (limit: <= ${MAX_GLIBC}) for ${label}"
  local glibc_versions=""
  if command -v objdump >/dev/null 2>&1; then
    glibc_versions+="$(objdump -T "$bin" 2>/dev/null | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' || true)"
    glibc_versions+=$'\n'
  fi
  glibc_versions+="$(readelf -V "$bin" 2>/dev/null | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' || true)"

  local max_found=""
  local offending=""
  local gv ver
  while IFS= read -r gv; do
    [[ -z "$gv" ]] && continue
    ver="${gv#GLIBC_}"
    if [[ -z "$max_found" ]]; then
      max_found="$ver"
    else
      local hi
      hi="$(printf '%s\n%s\n' "$max_found" "$ver" | sort -V | tail -n 1)"
      max_found="$hi"
    fi
    if ! check_version_le "$ver" "$MAX_GLIBC"; then
      offending+="${gv} "
    fi
  done < <(printf '%s\n' "$glibc_versions" | sort -u)

  if [[ -n "$offending" ]]; then
    if [[ "$WARN_GLIBC" -eq 1 ]]; then
      echo "WARN [${label}]: symbols exceed GLIBC_${MAX_GLIBC}: ${offending}(max found: GLIBC_${max_found})" >&2
    else
      echo "ERROR [${label}]: symbols exceed GLIBC_${MAX_GLIBC}: ${offending}(max found: GLIBC_${max_found})" >&2
      errors=1
    fi
  elif [[ -n "$max_found" ]]; then
    echo "  GLIBC OK: max symbol version is GLIBC_${max_found} (<= ${MAX_GLIBC})"
  else
    echo "  GLIBC OK: no versioned GLIBC symbols detected (static or musl binary)"
  fi

  return "$errors"
}

check_deb_package() {
  local deb="$1"
  local errors=0

  if [[ ! -f "$deb" ]]; then
    echo "ERROR [deb]: package not found: ${deb}" >&2
    return 1
  fi

  echo "==> Checking .deb archive compression (${deb})"
  local members
  members="$(ar t "$deb")"
  if printf '%s\n' "$members" | grep -qE '\.zst$'; then
    echo "ERROR [deb]: forbidden zstd member detected in .deb (incompatible with Astra Linux 1.7 dpkg 1.19)!" >&2
    printf '%s\n' "$members" >&2
    return 1
  fi

  local req_member
  for req_member in debian-binary control.tar.xz data.tar.xz; do
    if ! printf '%s\n' "$members" | grep -qx "$req_member"; then
      echo "ERROR [deb]: missing required archive member '${req_member}'" >&2
      errors=1
    fi
  done

  if [[ "$errors" -eq 0 ]]; then
    echo "  Archive OK: $(printf '%s' "$members" | tr '\n' ' ')"
  fi

  echo "==> Checking DEBIAN/control metadata"
  local control_depends control_recommends control_suggests control_version control_arch
  control_version="$(dpkg-deb -f "$deb" Version || true)"
  control_arch="$(dpkg-deb -f "$deb" Architecture || true)"
  control_depends="$(dpkg-deb -f "$deb" Depends || true)"
  control_recommends="$(dpkg-deb -f "$deb" Recommends || true)"
  control_suggests="$(dpkg-deb -f "$deb" Suggests || true)"

  if [[ -z "$control_version" || -z "$control_arch" ]]; then
    echo "ERROR [deb]: missing Version or Architecture in DEBIAN/control" >&2
    errors=1
  fi

  if ! printf '%s' "$control_depends" | grep -qE 'libc6 \(>= 2\.28\)'; then
    echo "ERROR [deb]: Depends must include 'libc6 (>= 2.28)', got: '${control_depends}'" >&2
    errors=1
  fi

  local all_deps="${control_depends} ${control_recommends} ${control_suggests}"
  local forbidden_pkg
  for forbidden_pkg in xrestop xtrace drm-info libdrm-tests wayland-utils wmctrl xdotool; do
    if printf '%s' "$all_deps" | grep -qw "$forbidden_pkg"; then
      echo "ERROR [deb]: optional debug-only tool '${forbidden_pkg}' must NOT appear in .deb metadata" >&2
      errors=1
    fi
  done

  echo "==> Checking .deb payload layout"
  local tmp_extract
  tmp_extract="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '${tmp_extract}'" RETURN

  dpkg-deb -x "$deb" "$tmp_extract"

  local required_files=(
    "usr/bin/display-inspector"
    "usr/share/applications/display-inspector.desktop"
    "usr/share/icons/hicolor/scalable/apps/display-inspector.svg"
    "usr/share/metainfo/io.github.display_inspector.metainfo.xml"
    "usr/share/man/man1/display-inspector.1.gz"
    "usr/share/bash-completion/completions/display-inspector"
    "usr/share/zsh/vendor-completions/_display-inspector"
    "usr/share/fish/vendor_completions.d/display-inspector.fish"
    "usr/share/doc/display-inspector/README.md"
    "usr/share/doc/display-inspector/copyright"
    "usr/share/doc/display-inspector/changelog.Debian.gz"
  )

  local rel
  for rel in "${required_files[@]}"; do
    if [[ ! -f "${tmp_extract}/${rel}" ]]; then
      echo "ERROR [deb]: missing required payload file '/${rel}'" >&2
      errors=1
    fi
  done

  if [[ -f "${tmp_extract}/usr/bin/display-inspector" ]]; then
    if [[ ! -x "${tmp_extract}/usr/bin/display-inspector" ]]; then
      echo "ERROR [deb]: /usr/bin/display-inspector is not executable" >&2
      errors=1
    fi
    if ! check_elf_binary "${tmp_extract}/usr/bin/display-inspector" "deb:/usr/bin/display-inspector"; then
      errors=1
    fi
  fi

  if [[ "$errors" -eq 0 ]]; then
    echo "  .deb verification PASSED (version=${control_version}, arch=${control_arch})."
  fi
  return "$errors"
}

OVERALL=0
if [[ -n "$BINARY_PATH" ]]; then
  if ! check_elf_binary "$BINARY_PATH" "$BINARY_PATH"; then
    OVERALL=1
  fi
fi

if [[ -n "$DEB_PATH" ]]; then
  if ! check_deb_package "$DEB_PATH"; then
    OVERALL=1
  fi
fi

exit "$OVERALL"
