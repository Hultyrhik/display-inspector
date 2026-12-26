#!/usr/bin/env bash
set -euo pipefail

# Unified repository quality check suite for display-inspector.
# Runs formatting, strict clippy (all-features and headless no-default-features),
# unit tests, file/config/link hygiene checks, shellcheck, and (unless
# --quality-only is passed) compiles the latest binary into `bin/display-inspector`
# and executes the smoke-run suite against it.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

QUALITY_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --quality-only)
      QUALITY_ONLY=1
      ;;
    *)
      echo "ERROR: unknown argument to check.sh: ${arg}" >&2
      exit 2
      ;;
  esac
done

CARGO_BIN="${HOME}/.cargo/bin"
if ! command -v cargo >/dev/null 2>&1 && [[ -x "${CARGO_BIN}/cargo" ]]; then
  export PATH="${CARGO_BIN}:${PATH}"
fi

if [[ "$QUALITY_ONLY" -eq 1 ]]; then
  TOTAL_STEPS=8
else
  TOTAL_STEPS=10
fi

echo "==> [1/${TOTAL_STEPS}] cargo fmt --all -- --check"
cargo fmt --all -- --check

echo "==> [2/${TOTAL_STEPS}] cargo clippy --workspace --all-targets --all-features -- -D warnings"
cargo clippy --workspace --all-targets --all-features -- -D warnings

echo "==> [3/${TOTAL_STEPS}] cargo clippy --all-targets --no-default-features -- -D warnings"
cargo clippy --all-targets --no-default-features -- -D warnings

echo "==> [4/${TOTAL_STEPS}] cargo test --workspace --all-targets --all-features"
cargo test --workspace --all-targets --all-features

echo "==> [5/${TOTAL_STEPS}] cargo test --all-targets --no-default-features (headless) & doc-tests"
cargo test --all-targets --no-default-features
cargo test --workspace --doc --all-features

echo "==> [6/${TOTAL_STEPS}] File hygiene, config syntax, and Markdown link checks"
python3 - <<'PYEOF'
import json
import pathlib
import re
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    tomllib = None

try:
    import yaml  # type: ignore
except ModuleNotFoundError:
    yaml = None

root = pathlib.Path(".").resolve()
raw_files = subprocess.check_output(
    ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"]
)
paths = [
    root / p.decode("utf-8")
    for p in raw_files.split(b"\0")
    if p and (root / p.decode("utf-8")).is_file()
]

TEXT_EXTS = {
    ".rs", ".toml", ".yml", ".yaml", ".json", ".sh", ".md", ".txt", ".cfg", ".ini"
}
TEXT_NAMES = {"Makefile", ".gitignore", "pre-commit", "LICENSE"}

errors = []
link_re = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
fence_re = re.compile(r"^\s*```")
inline_code_re = re.compile(r"`[^`]*`")

def is_text_candidate(path: pathlib.Path) -> bool:
    return path.suffix in TEXT_EXTS or path.name in TEXT_NAMES

for path in paths:
    rel = path.relative_to(root)
    if not is_text_candidate(path):
        continue

    data = path.read_bytes()
    if b"\x00" in data:
        continue

    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError as exc:
        errors.append(f"{rel}: invalid UTF-8: {exc}")
        continue

    if text:
        if not text.endswith("\n"):
            errors.append(f"{rel}: missing trailing newline at EOF")
        elif text.endswith("\n\n"):
            errors.append(f"{rel}: multiple trailing newlines at EOF")

    has_conflict_start = False
    for lineno, line in enumerate(text.splitlines(), start=1):
        if line.startswith("<<<<<<< ") or line.startswith(">>>>>>> ") or line.startswith("||||||| "):
            errors.append(f"{rel}:{lineno}: merge conflict marker found")
            if line.startswith("<<<<<<< "):
                has_conflict_start = True
        elif has_conflict_start and line.strip() == "=======":
            errors.append(f"{rel}:{lineno}: merge conflict separator found")
        if line.endswith((" ", "\t")):
            errors.append(f"{rel}:{lineno}: trailing whitespace")

    if path.suffix == ".toml":
        if tomllib is not None:
            try:
                tomllib.loads(text)
            except Exception as exc:
                errors.append(f"{rel}: invalid TOML: {exc}")
    elif path.suffix == ".json":
        try:
            json.loads(text)
        except Exception as exc:
            errors.append(f"{rel}: invalid JSON: {exc}")
    elif path.suffix in {".yml", ".yaml"} and yaml is not None:
        try:
            list(yaml.safe_load_all(text))
        except Exception as exc:
            errors.append(f"{rel}: invalid YAML: {exc}")

    # Validate relative Markdown links in README.md and docs/.
    if path.suffix == ".md" and (rel == pathlib.Path("README.md") or rel.parts[0] == "docs"):
        in_fence = False
        for lineno, line in enumerate(text.splitlines(), start=1):
            if fence_re.match(line):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            cleaned = inline_code_re.sub("", line)
            for match in link_re.finditer(cleaned):
                target = match.group(1).strip().strip("<>")
                if not target or target.startswith(("#", "http://", "https://", "mailto:", "file://")):
                    continue
                target_path_str = target.split("#", 1)[0].split("?", 1)[0]
                if not target_path_str:
                    continue
                resolved = (path.parent / target_path_str).resolve()
                if not resolved.exists():
                    errors.append(f"{rel}:{lineno}: broken relative link '{target}'")

if errors:
    for err in errors:
        print(f"HYGIENE ERROR: {err}", file=sys.stderr)
    sys.exit(1)

yaml_note = "checked" if yaml is not None else "skipped (PyYAML not installed)"
print(f"  Hygiene checks passed for {len(paths)} tracked/untracked files (YAML syntax: {yaml_note}).")
PYEOF

echo "==> [7/${TOTAL_STEPS}] Desktop and AppStream metadata validation"
if command -v desktop-file-validate >/dev/null 2>&1 && [[ -f "${ROOT_DIR}/packaging/display-inspector.desktop" ]]; then
  desktop-file-validate "${ROOT_DIR}/packaging/display-inspector.desktop"
  echo "  desktop-file-validate passed."
else
  echo "  desktop-file-validate not installed or file missing — skipping."
fi
if command -v appstreamcli >/dev/null 2>&1 && [[ -f "${ROOT_DIR}/packaging/io.github.display_inspector.metainfo.xml" ]]; then
  appstreamcli validate --no-net "${ROOT_DIR}/packaging/io.github.display_inspector.metainfo.xml"
  echo "  appstreamcli validate passed."
else
  echo "  appstreamcli not installed or file missing — skipping."
fi

echo "==> [8/${TOTAL_STEPS}] shellcheck"
if command -v shellcheck >/dev/null 2>&1; then
  shell_targets=()
  for f in scripts/*.sh tests/virtual-lab/*.sh .githooks/*; do
    if [[ -f "$f" ]]; then
      shell_targets+=("$f")
    fi
  done
  if [[ "${#shell_targets[@]}" -gt 0 ]]; then
    shellcheck "${shell_targets[@]}"
    echo "  shellcheck passed for: ${shell_targets[*]}"
  fi
else
  echo "  shellcheck not installed — skipping."
fi

if [[ -x "${ROOT_DIR}/scripts/virtual-lab.sh" ]]; then
  "${ROOT_DIR}/scripts/virtual-lab.sh" --dry-run >/dev/null
  echo "  virtual-lab dry-run validation passed."
fi

if [[ -x "${ROOT_DIR}/scripts/next-version.sh" ]]; then
  "${ROOT_DIR}/scripts/next-version.sh" --self-test >/dev/null
  echo "  next-version self-test passed."
fi

if [[ "$QUALITY_ONLY" -eq 0 ]]; then
  echo "==> [9/${TOTAL_STEPS}] Compile and publish latest binary (bin/display-inspector)"
  "${ROOT_DIR}/scripts/build-latest.sh"

  echo "==> [10/${TOTAL_STEPS}] Smoke-run compiled binary (bin/display-inspector)"
  "${ROOT_DIR}/scripts/smoke-run.sh"
fi

echo "All checks passed."
