# ORCA — passive cell-site monitor on ESP32-S3
# Self-documenting Makefile: `target: ## help text` — raw `make` prints the tour.

SHELL := /bin/bash
.DEFAULT_GOAL := help

.PHONY: help setup setup-rust setup-esp setup-python build build-host build-fw image flash monitor serve lint fmt test no_std-check audit size clean ci

# ---- toolchain locations (override on the command line) ----
SERIAL_PORT ?= /dev/cu.usbmodem5D330676991
BIND ?= 0.0.0.0:8080
TOOLCHAIN := esp
FW_DIR := firmware
FW_ELF := $(FW_DIR)/target/xtensa-esp32s3-none-elf/release/esp32-rayhunter-fw
FW_IMG := /tmp/orca_fw_2m.img

help: ## Show this help (default when running raw `make`)
	@echo "ORCA — passive 4G/5G cell-site monitor on ESP32-S3 (RX-only)"
	@echo ""
	@echo "Usage: make <target>"
	@echo ""
	@awk 'BEGIN {FS = ":.*?## "} /^[a-zA-Z_-]+:.*?## / {printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2}' $(MAKEFILE_LIST)
	@echo ""
	@echo "Serial port defaults to $(SERIAL_PORT); override: make flash SERIAL_PORT=/dev/your-port"

# --------------------------------------------------------------- setup ----

setup: setup-rust setup-esp setup-python ## Full dev-env bootstrap: Rust, Xtensa toolchain, Python tooling
	@echo "✓ setup complete — try: make test && make serve"

setup-rust: ## Install stable Rust + rustfmt/clippy (via rustup if missing)
	@command -v cargo >/dev/null 2>&1 || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
	@. $$HOME/.cargo/env && rustup component add rustfmt clippy 2>/dev/null || true
	@echo "✓ rust stable"

setup-esp: ## Install the Xtensa ESP32 Rust toolchain (espup) + export script
	@command -v espup >/dev/null 2>&1 || cargo install espup
	@espup install
	@test -f $$HOME/export-esp.sh || { echo "espup did not create ~/export-esp.sh"; exit 1; }
	@echo "✓ xtensa toolchain (source ~/export-esp.sh before firmware builds)"

setup-python: ## Install Python host tooling via uv (esptool for flashing)
	@command -v uv >/dev/null 2>&1 || curl -LsSf https://astral.sh/uv/install.sh | sh
	@uv tool install esptool || uv tool upgrade esptool || true
	@echo "✓ uv + esptool"

# --------------------------------------------------------------- build ----

build: build-host build-fw ## Build everything: host crates + firmware (Xtensa release)
	@echo "✓ build complete"

build-host: ## Build host crates (panel, sim-harness)
	@. $$HOME/.cargo/env && cargo build --workspace --exclude esp32-rayhunter-fw

build-fw: ## Build the ESP32-S3 firmware (Xtensa, release)
	@. $$HOME/.cargo/env && . $$HOME/export-esp.sh && \
		cd $(FW_DIR) && RUSTUP_TOOLCHAIN=$(TOOLCHAIN) cargo build --release

image: build-fw ## Convert firmware ELF to a flashable image
	@python3 -m esptool --chip esp32s3 elf2image --flash_mode dio \
		--flash_freq 80m --flash_size 2MB -o $(FW_IMG) $(FW_ELF)
	@echo "✓ image at $(FW_IMG)"

# --------------------------------------------------------------- flash ----

flash: image ## Flash the firmware to the board (image built first if needed)
	@python3 -m esptool --chip esp32s3 --port $(SERIAL_PORT) --baud 921600 \
		write_flash 0x10000 $(FW_IMG)
	@echo "✓ flashed — device resets into the monitor loop"

monitor: ## Attach a raw serial console to the device (Ctrl-C to exit)
	@python3 tools/monitor.py $(SERIAL_PORT)

# --------------------------------------------------------------- serve ----

serve: build-host ## Run the web dashboard (LAN-served; PANEL_BIND env overrides)
	@cd panel && PANEL_BIND=$(BIND) ./target/debug/rayhunter-panel $(SERIAL_PORT)

# ------------------------------------------------------------ quality ----

lint: ## Static analysis: clippy (all targets) + rustfmt check
	@. $$HOME/.cargo/env && cargo clippy --workspace --all-targets -- -D warnings
	@. $$HOME/.cargo/env && cargo fmt --check
	@echo "✓ lint clean"

fmt: ## Auto-format the codebase
	@. $$HOME/.cargo/env && cargo fmt

test: ## Run the full host test suite
	@. $$HOME/.cargo/env && cargo test --workspace --exclude esp32-rayhunter-fw
	@echo "✓ tests pass"

no_std-check: ## Verify the core crates stay no_std (cross-compile to bare ARM)
	@. $$HOME/.cargo/env && rustup target add thumbv7m-none-eabi 2>/dev/null || true
	@. $$HOME/.cargo/env && cargo build -p rayhunter-core --no-default-features --target thumbv7m-none-eabi
	@. $$HOME/.cargo/env && cargo build -p dsp-phy --no-default-features --features libm --target thumbv7m-none-eabi
	@echo "✓ no_std verified"

audit: ## Dependency audit (advisory DB) + outdated crates
	@. $$HOME/.cargo/env && cargo audit 2>/dev/null || echo "(cargo-audit not installed: cargo install cargo-audit)"
	@. $$HOME/.cargo/env && cargo outdated 2>/dev/null || echo "(cargo-outdated not installed: cargo install cargo-outdated)"

size: build-fw ## Firmware flash/RAM usage report
	@cd $(FW_DIR) && python3 -m esptool --chip esp32s3 image_info $(FW_IMG) 2>/dev/null | grep -E "Segment|Checksum" || \
		python3 -m esptool --chip esp32s3 elf2image --flash_mode dio --flash_freq 80m --flash_size 2MB -o $(FW_IMG) $(FW_ELF) && \
		python3 -m esptool --chip esp32s3 image_info $(FW_IMG) | grep -E "Segment|Checksum"

# ------------------------------------------------------------- release ----

clean: ## Remove build artifacts (host + firmware)
	@. $$HOME/.cargo/env && cargo clean
	@cd $(FW_DIR) && . $$HOME/.cargo/env && cargo clean
	@echo "✓ clean"

ci: lint test no_std-check build-fw ## Everything CI runs: fmt + lint + tests + no_std + firmware build
	@echo "✓ CI-equivalent pipeline green"
