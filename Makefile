.PHONY: check fmt lint test build build-dev smoke local-matrix virtual-lab virtual-lab-dry virtual-lab-x11 virtual-lab-wayland run-latest deb src-archive verify-abi next-version install-hooks install-dependencies check-dependencies install-debug-alternatives check-debug-alternatives install-debug-alternatives-dry compare-alternatives compare-alternatives-live

SUDO := $(shell if [ "$$(id -u)" -ne 0 ]; then echo sudo; fi)
CARGO := $(shell if command -v cargo >/dev/null 2>&1; then echo cargo; elif [ -x "$$HOME/.cargo/bin/cargo" ]; then echo "$$HOME/.cargo/bin/cargo"; else echo cargo; fi)

APT_PACKAGES := \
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

CARGO_TOOLS := cargo-zigbuild cargo-deny

check:
	./scripts/check.sh

fmt:
	$(CARGO) fmt --all

lint:
	$(CARGO) clippy --workspace --all-targets --all-features -- -D warnings
	$(CARGO) clippy --all-targets --no-default-features -- -D warnings

test:
	$(CARGO) test --workspace --all-targets --all-features

build:
	./scripts/build-latest.sh release

build-dev:
	./scripts/build-latest.sh debug

smoke:
	./scripts/smoke-run.sh

local-matrix:
	./scripts/local-matrix.sh

virtual-lab:
	./scripts/virtual-lab.sh

virtual-lab-dry:
	./scripts/virtual-lab.sh --dry-run

virtual-lab-x11:
	./scripts/virtual-lab.sh --server xvfb,xorg-dummy,xvnc

virtual-lab-wayland:
	./scripts/virtual-lab.sh --os debian12,ubuntu24,ubuntu26 --server wayland-weston

run-latest:
	./bin/display-inspector

next-version:
	@./scripts/next-version.sh

deb:
	./scripts/build-deb.sh $(ARGS)

src-archive:
	@VER="$${DISPLAY_INSPECTOR_VERSION:-$$(./scripts/next-version.sh)}"; \
	mkdir -p dist; \
	git archive --format=tar.gz --prefix="display-inspector-$${VER}/" -o "dist/display-inspector-$${VER}-src.tar.gz" HEAD; \
	(cd dist && sha256sum display-inspector_*.deb "display-inspector-$${VER}-src.tar.gz" 2>/dev/null > SHA256SUMS || sha256sum "display-inspector-$${VER}-src.tar.gz" > SHA256SUMS); \
	echo "Built: dist/display-inspector-$${VER}-src.tar.gz (and updated dist/SHA256SUMS)"

verify-abi:
	./scripts/verify-binary-abi.sh --binary ./bin/display-inspector --warn-glibc $(ARGS)

install-hooks:
	@chmod +x .githooks/pre-commit scripts/*.sh
	@if command -v pre-commit >/dev/null 2>&1; then \
		pre-commit install; \
	else \
		git config core.hooksPath .githooks; \
		echo "Installed fallback git hook via core.hooksPath=.githooks"; \
	fi

install-dependencies:
	$(SUDO) apt-get update
	$(SUDO) apt-get install -y $(APT_PACKAGES)
	@if ! command -v rustup >/dev/null 2>&1 && [ ! -x "$$HOME/.cargo/bin/rustup" ]; then \
		curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --component rustfmt,clippy; \
	fi
	PATH="$$HOME/.cargo/bin:$$PATH" rustup component add rustfmt clippy
	PATH="$$HOME/.cargo/bin:$$PATH" cargo install $(CARGO_TOOLS) --locked
	@echo ""
	@echo "Done. If rustc/cargo are not in your PATH yet, run: source \"\$$HOME/.cargo/env\""

check-dependencies:
	@APT_PACKAGES="$(APT_PACKAGES)" CARGO_TOOLS="$(CARGO_TOOLS)" ./scripts/check-dependencies.sh

# Optional debug-only target: installs reference CLI tools for output comparison;
# NOT required for build, tests, pre-commit, or the release .deb package.
install-debug-alternatives:
	./scripts/debug-alternatives.sh --install $(ARGS)

install-debug-alternatives-dry:
	./scripts/debug-alternatives.sh --install --dry-run $(ARGS)

# Read-only status table of optional debug comparison tools (always exits 0 by default).
check-debug-alternatives:
	./scripts/debug-alternatives.sh --check $(ARGS)

# Differential verification against installed reference CLI tools (isolated Xvfb).
compare-alternatives:
	./scripts/compare-alternatives.sh --xvfb $(ARGS)

# Read-only differential verification against current live DISPLAY / WAYLAND_DISPLAY.
compare-alternatives-live:
	./scripts/compare-alternatives.sh --live $(ARGS)
