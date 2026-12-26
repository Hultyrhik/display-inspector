# display-inspector
Vide coded tool to check debian window servers

## Development Requirements

> **Note:** The repository is currently in the planning/architecture phase (see [docs/plan/README.md](docs/plan/README.md)). The Rust project, `Makefile`, `scripts/bootstrap-dev.sh`, and `scripts/check.sh` are scheduled to be added starting in task `003`.

| Category | Requirements | Purpose |
| --- | --- | --- |
| **Rust Toolchain** | `rustup` (`rustc`, `cargo`, `rustfmt`, `clippy`) | Build, format, lint, and test the unified CLI/TUI/GUI binary |
| **Build & Packaging** | `build-essential`, `pkg-config`, `make`, `git`, `curl`, `ca-certificates`, `dpkg-dev`, `binutils`, `xz-utils`, `python3` | Compile native deps, build `.deb` packages (`-Zxz`), inspect ELF ABI/DT_NEEDED (`readelf`, `objdump`, `ar`), run hygiene checks |
| **Testing & GUI Runtime** | `xvfb`, `xauth`, `libgl1-mesa-dri`, `libx11-6`, `libwayland-client0`, `libxkbcommon0`, `libegl1`, `libgl1`, `fonts-dejavu-core`, `fonts-liberation` | E2E leak tests under `Xvfb`, `llvmpipe` software rendering, runtime `dlopen` GUI libraries, and Cyrillic font support |
| **Linting & Validation** | `shellcheck`, `pre-commit`, `lintian`, `jq`, `desktop-file-utils`, `appstream` | Shell/hook checks, `.deb` policy checks, `.desktop` and AppStream metadata validation |
| **Optional (ABI & Supply Chain)** | `zig`, `cargo-zigbuild`, `cargo-deny` | Cross-building for `glibc <= 2.28` (Astra Linux 1.7) and auditing dependency licenses/CVEs |

## Install All on Ubuntu 26.04 LTS

Tested package names against Ubuntu 26.04 (Resolute Raccoon). Ensure the `universe` repository is enabled (required for `xvfb`, `shellcheck`, `pre-commit`, and `zig`).

### Quick install (one command)

Uses [Makefile](Makefile) to install system packages, `rustup` (`rustfmt`, `clippy`), and optional Cargo tools:

```bash
make install-dependencies
source "$HOME/.cargo/env"
```

### Manual steps

#### 1. Install system packages

```bash
sudo apt update
sudo apt install -y \
  build-essential \
  pkg-config \
  make \
  git \
  curl \
  ca-certificates \
  dpkg-dev \
  binutils \
  xz-utils \
  python3 \
  xvfb \
  xauth \
  libgl1-mesa-dri \
  libx11-6 \
  libwayland-client0 \
  libxkbcommon0 \
  libegl1 \
  libgl1 \
  fonts-dejavu-core \
  fonts-liberation \
  shellcheck \
  pre-commit \
  lintian \
  jq \
  desktop-file-utils \
  appstream \
  zig
```

#### 2. Install Rust toolchain (`rustup`, `rustfmt`, `clippy`)

Using `rustup` is recommended over Ubuntu's `rustc`/`cargo` packages so `rust-toolchain.toml`, `rustfmt`, and `clippy` stay in sync with the project:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --component rustfmt,clippy
source "$HOME/.cargo/env"
```

#### 3. Install optional Cargo tools

```bash
cargo install cargo-zigbuild cargo-deny --locked
```

#### 4. Verify installation

Run the full OS, toolchain, package, tool, and version check:

```bash
make check-dependencies
```

Or run quick manual version checks:

```bash
rustc --version
cargo --version
rustfmt --version
cargo clippy --version
dpkg-deb --version | head -n 1
Xvfb -help 2>&1 | head -n 1
shellcheck --version | head -n 2
pre-commit --version
lintian --version
readelf --version | head -n 1
zig version
```

### Ubuntu 26.04 Notes

- **`.deb` compression:** Ubuntu 26.04 `dpkg-deb` defaults to `zstd`, which Astra Linux 1.7 (`dpkg` 1.19) cannot unpack. Packages must be built with `dpkg-deb --root-owner-group -Zxz`.
- **GUI libraries (`dlopen`):** `display-inspector` uses pure-Rust `x11rb` for X11 inspection and loads GUI/GL libraries dynamically via `dlopen` only in `--gui` mode, so the `-dev` headers for X11/Wayland/OpenGL are not required to compile the CLI/GUI binary.
- **Wayland / XWayland:** Ubuntu 26.04 starts `XWayland` lazily on demand. Automated leak tests run inside an isolated `Xvfb` display.
