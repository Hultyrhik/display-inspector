#!/usr/bin/env bash
set -euo pipefail

# Computes the next minor-only release version for display-inspector.
#
# Versioning scheme (task 008):
#   - No matching v0.<N> tags -> 0.1
#   - Max matching tag v0.<N>  -> 0.<N+1> (e.g. v0.1 -> 0.2, v0.9 -> 0.10)
#   - Unrelated tags (v1.0, v0.2.0, v0.3-rc1, release-1) are ignored.
#
# Usage:
#   ./scripts/next-version.sh [--with-v] [--tags-from-stdin]
#   ./scripts/next-version.sh --self-test

WITH_V=0
TAGS_FROM_STDIN=0
SELF_TEST=0

for arg in "$@"; do
  case "$arg" in
    --with-v)
      WITH_V=1
      ;;
    --tags-from-stdin)
      TAGS_FROM_STDIN=1
      ;;
    --self-test)
      SELF_TEST=1
      ;;
    -h|--help)
      sed -n '3,13p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '${arg}'" >&2
      exit 2
      ;;
  esac
done

compute_next_from_lines() {
  local max_minor=0
  local found=0
  local line minor

  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    if [[ "$line" =~ ^v0\.([0-9]+)$ ]]; then
      minor=$((10#${BASH_REMATCH[1]}))
      if [[ "$found" -eq 0 || "$minor" -gt "$max_minor" ]]; then
        max_minor="$minor"
        found=1
      fi
    fi
  done

  if [[ "$found" -eq 0 ]]; then
    echo "0.1"
  else
    echo "0.$((max_minor + 1))"
  fi
}

run_self_test() {
  local actual expected failed=0

  check_case() {
    local name="$1"
    local input="$2"
    local want="$3"
    actual="$(printf '%s' "$input" | compute_next_from_lines)"
    if [[ "$actual" != "$want" ]]; then
      echo "FAIL [${name}]: expected '${want}', got '${actual}'" >&2
      failed=1
    else
      echo "PASS [${name}]: -> ${actual}"
    fi
  }

  check_case "no-tags" "" "0.1"
  check_case "first-release" $'v0.1\n' "0.2"
  check_case "rollover-9-to-10" $'v0.1\nv0.2\nv0.9\n' "0.10"
  check_case "unsorted-double-digits" $'v0.12\nv0.3\nv0.9\n' "0.13"
  check_case "ignore-unrelated-tags" $'v1.0\nv2.0.0\nv0.5.1\nv0.7-rc1\nalpha\nrelease-99\nv0.4\n' "0.5"
  check_case "only-unrelated-tags" $'v1.0\nv0.1.0\nv0.2-beta\nfoo\n' "0.1"

  # Verify trailing newline isn't required.
  expected="0.8"
  actual="$(printf 'v0.7' | compute_next_from_lines)"
  if [[ "$actual" != "$expected" ]]; then
    echo "FAIL [no-trailing-newline]: expected '${expected}', got '${actual}'" >&2
    failed=1
  else
    echo "PASS [no-trailing-newline]: -> ${actual}"
  fi

  if [[ "$failed" -ne 0 ]]; then
    exit 1
  fi
  echo "All next-version.sh self-tests passed."
}

if [[ "$SELF_TEST" -eq 1 ]]; then
  run_self_test
  exit 0
fi

if [[ "$TAGS_FROM_STDIN" -eq 1 ]]; then
  NEXT_VER="$(compute_next_from_lines)"
else
  NEXT_VER="$(git tag -l | compute_next_from_lines)"
fi

if [[ "$WITH_V" -eq 1 ]]; then
  echo "v${NEXT_VER}"
else
  echo "${NEXT_VER}"
fi
