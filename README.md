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

## Automated `.deb` Releases & Versioning

### Is it automated?

**Yes — `.deb` releases are fully automated.** Every `push` to `main` triggers [`.github/workflows/release.yml`](.github/workflows/release.yml) (and can also be run manually via `workflow_dispatch`). No manual version bumps, commits, or Git tags are needed.

To push to `main` without cutting a release, include `[skip release]` in the commit message.

### How the release pipeline works

1. **Minor-only auto-versioning ([`scripts/next-version.sh`](scripts/next-version.sh)):**
   - Starts at **`0.1`** when no `v0.<N>` tag exists, then increments only the minor number (`v0.1` → `0.2`, …, `v0.9` → `0.10`), ignoring unrelated tags.
   - Injects the version at compile time via `DISPLAY_INSPECTOR_VERSION` and into `DEBIAN/control` without creating extra commits in `main`.
2. **Quality & E2E gate:** Runs `./scripts/check.sh --quality-only` and the `Xvfb` leak-detection suite (`cargo test --test e2e_xvfb_leaks --all-features`).
3. **Compatible build & packaging ([`scripts/build-deb.sh`](scripts/build-deb.sh), [`scripts/verify-binary-abi.sh`](scripts/verify-binary-abi.sh)):**
   - Cross-builds the single CLI/TUI/GUI binary with `cargo-zigbuild` targeting `x86_64-unknown-linux-gnu.2.28` (`glibc <= 2.28` for Astra Linux 1.7 compatibility).
   - Packages with `dpkg-deb --root-owner-group -Zxz --build` (no `zstd`, which `dpkg` 1.19 in Astra Linux 1.7 cannot unpack).
   - Verifies `ar t` members (`.xz` only), `DT_NEEDED` (no direct GUI/X11/Wayland/GL links), `GLIBC <= 2.28`, `DEBIAN/control`, and full payload layout (binary, `.desktop`, `.svg`, AppStream `.metainfo.xml`, `man` page, shell completions, docs/changelog), plus `lintian`.
   - Builds `display-inspector-<VER>-src.tar.gz` via `git archive` and writes `SHA256SUMS`.
4. **OS install smoke-test matrix:** Verifies checksums, `dpkg -i`, `--version`, and `--help` inside `debian:10` (Astra 1.7 ABI), `debian:12` (Astra 1.8 ABI), `ubuntu:24.04`, and `ubuntu:rolling`.
5. **Atomic two-phase publish:** Creates a **draft** GitHub Release (`v0.<N>`), uploads `display-inspector_<VER>_amd64.deb`, `display-inspector-<VER>-src.tar.gz`, and `SHA256SUMS`, verifies all 3 assets exist, and only then publishes the release (`--draft=false --latest`).

### What you need to do to get a new version

1. Merge or push your changes to `main` (without `[skip release]` in the commit message).
2. Wait for the **Release** workflow in GitHub Actions to finish (it runs checks, builds, OS matrix tests, and publishes `v0.<N>`).
3. Download `display-inspector_<VER>_amd64.deb` (and optionally `SHA256SUMS`) from **GitHub Releases** and install it:

```bash
sudo dpkg -i display-inspector_<VER>_amd64.deb
display-inspector --version
```

You can also trigger a release manually from the **Actions → Release → Run workflow** button on GitHub.

### Local `.deb` build commands

To build and inspect a package locally (artifacts are written to gitignored `dist/`):

```bash
make next-version    # Print the next auto-assigned version (e.g. 0.1)
make deb             # Build .deb with -Zxz and run ABI/layout verification
make src-archive     # Build source tarball and update dist/SHA256SUMS
make verify-abi      # Check DT_NEEDED and GLIBC versions on bin/display-inspector
```

> **Note:** A local `make deb` built on Ubuntu 24.04/26.04 links against the host `glibc` by default. For Astra Linux 1.7 compatibility (`glibc <= 2.28`), pass `ARGS="--zigbuild"` (requires `zig` and `cargo-zigbuild`):
> ```bash
> make deb ARGS="--zigbuild --lintian"
> ```
