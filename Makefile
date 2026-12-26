.PHONY: install-dependencies check-dependencies

SUDO := $(shell if [ "$$(id -u)" -ne 0 ]; then echo sudo; fi)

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
