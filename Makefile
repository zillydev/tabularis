# Makefile for building and installing Tabularis (with the multi-window fork).
#
# Quick start:
#   make install      # deps + release build + copy .app into /Applications
#   make dev [PORT=5173]   # run the app in dev mode, hot reload OFF, custom port
#   make dev-hot           # run the app in dev mode with hot reload (HMR)
#
# Requires: pnpm, node, cargo/rustc (Rust toolchain), and on macOS the Xcode
# command-line tools. `make doctor` checks these.

SHELL       := /bin/bash
PM          := pnpm
APP_NAME    := tabularis
BUNDLE_DIR  := src-tauri/target/release/bundle
MACOS_APP   := $(BUNDLE_DIR)/macos/$(APP_NAME).app
INSTALL_DIR := /Applications
INSTALLED   := $(INSTALL_DIR)/$(APP_NAME).app
WEB_DIST    := packages/web-ui/dist

# Vite dev-server port for `make dev` (override: make dev PORT=4000)
PORT        ?= 5173

# Detect OS so `install` does the right thing per platform.
UNAME := $(shell uname -s)

.DEFAULT_GOAL := help

.PHONY: help
help: ## Show this help
	@echo "Tabularis — build & install targets:"
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) \
		| awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2}'

.PHONY: doctor
doctor: ## Check that required toolchain is installed
	@missing=0; \
	for tool in $(PM) node cargo rustc; do \
		if ! command -v $$tool >/dev/null 2>&1; then \
			echo "  ✗ $$tool not found"; missing=1; \
		else \
			echo "  ✓ $$tool ($$( command -v $$tool ))"; \
		fi; \
	done; \
	if [ "$(UNAME)" = "Darwin" ] && ! xcode-select -p >/dev/null 2>&1; then \
		echo "  ✗ Xcode command-line tools missing — run: xcode-select --install"; missing=1; \
	fi; \
	if [ $$missing -ne 0 ]; then echo "Install the missing tools and re-run."; exit 1; fi; \
	echo "All required tools present."

.PHONY: deps
deps: ## Install JS dependencies (pnpm)
	$(PM) install

# The Tauri build script fails when this folder from tauri.conf.json is missing.
$(WEB_DIST):
	mkdir -p $@

# Dev mode with all hot reload disabled: Vite HMR off (via vite.nohmr.config.ts)
# and Tauri's Rust file watcher off (--no-watch), so neither frontend nor
# backend edits auto-reload the window — it keeps its UI state until you quit.
# The Vite port (and matching Tauri devUrl) come from PORT. Overrides are passed
# via Tauri's --config merge, leaving tracked config files untouched.
.PHONY: dev
dev: | $(WEB_DIST) ## Run the app in dev mode, hot reload OFF (PORT=5173 to override)
	$(PM) tauri dev --no-watch \
		--config '{"build":{"beforeDevCommand":"$(PM) build:plugin-guest && $(PM) --filter @tabularis/web-ui exec vite --config vite.nohmr.config.ts --port $(PORT) --strictPort","devUrl":"http://localhost:$(PORT)"}}'

.PHONY: dev-hot
dev-hot: | $(WEB_DIST) ## Run the app in dev mode with hot reload (HMR)
	$(PM) tauri dev

# The upstream config enables the auto-updater (createUpdaterArtifacts), which
# makes `tauri build` require a TAURI_SIGNING_PRIVATE_KEY to sign update
# artifacts. A local install doesn't use the updater, so we disable those
# artifacts via a config override — leaving the tracked tauri.conf.json
# untouched (keeps the fork mergeable). To produce signed updater artifacts
# instead, set TAURI_SIGNING_PRIVATE_KEY and run `pnpm tauri build` directly.
BUILD_CONFIG := {"bundle":{"createUpdaterArtifacts":false}}

# Compiled in, these turn off the updater, which would replace this build with
# upstream's official release.
build dmg: export PACKAGE_MANAGER_SRC := fork
build dmg: export PACKAGE_MANAGER_NAME := make install

# A local install only needs the .app, so build just that bundle: it's faster and
# skips bundle_dmg.sh, which shells out to hdiutil and fails on transient volume
# issues. Use `make dmg` when you actually want a shareable disk image.
.PHONY: build
build: deps ## Build the app bundle (.app) — what `install` needs
	$(PM) tauri build --bundles app --config '$(BUILD_CONFIG)'

.PHONY: dmg
dmg: deps ## Build a distributable .dmg (macOS)
	$(PM) tauri build --bundles dmg --config '$(BUILD_CONFIG)'

.PHONY: lint
lint: ## Run ESLint, Prettier, the theme token check and the TypeScript type check
	$(PM) lint
	$(PM) typecheck

.PHONY: test
test: lint | $(WEB_DIST) ## Lint, then run Rust + frontend test suites
	$(PM) test:rust
	$(PM) test --run

.PHONY: install
install: build ## Build, then install the app to /Applications (macOS)
ifeq ($(UNAME),Darwin)
	@if [ ! -d "$(MACOS_APP)" ]; then \
		echo "Build did not produce $(MACOS_APP)"; \
		echo "Check the bundle output under $(BUNDLE_DIR)/"; exit 1; \
	fi
	@echo "Installing $(APP_NAME) to $(INSTALL_DIR) ..."
	rm -rf "$(INSTALLED)"
	cp -R "$(MACOS_APP)" "$(INSTALL_DIR)/"
	@echo "Installed: $(INSTALLED)"
	@echo "Launch with: open -a $(APP_NAME)"
else
	@echo "Automated install is implemented for macOS only."
	@echo "Your bundle(s) are under: $(BUNDLE_DIR)/"
	@echo "  - Linux:   install the .deb/.AppImage/.rpm from $(BUNDLE_DIR)/"
	@echo "  - Windows: run the .msi/.exe installer from $(BUNDLE_DIR)/"
endif

.PHONY: uninstall
uninstall: ## Remove the installed app from /Applications (macOS)
ifeq ($(UNAME),Darwin)
	@if [ -d "$(INSTALLED)" ]; then \
		rm -rf "$(INSTALLED)"; echo "Removed $(INSTALLED)"; \
	else \
		echo "Not installed: $(INSTALLED)"; \
	fi
else
	@echo "Uninstall is implemented for macOS only."
endif

.PHONY: clean
clean: ## Remove build artifacts (Rust target + Vite dist)
	rm -rf $(WEB_DIST)
	cargo clean --manifest-path src-tauri/Cargo.toml
	@echo "Cleaned $(WEB_DIST)/ and src-tauri/target/"
