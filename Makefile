.PHONY: help dev build release test check clippy fmt app dmg dmg.intel windows linux app.debug quicklook install install.linux clean

APP := target/enso.app
LSREGISTER := /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

help: ## Show available targets
	@grep -E '^[a-zA-Z_.-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-13s\033[0m %s\n", $$1, $$2}'

dev: ## Run GPUI app in dev mode
	cargo run --locked --bin enso

build: ## Build debug binary
	cargo build --locked --workspace

release: ## Build optimized release binary
	cargo build --locked --release --workspace

test: ## Run GPUI, UI and Quick Look tests
	cargo test --locked --workspace --features ui-tests
	cargo test --locked --target-dir target/quicklook --manifest-path macos/quicklook/Cargo.toml

check: ## Cargo check
	cargo check --locked --workspace

clippy: ## Cargo clippy (warnings allowed)
	cargo clippy --locked --workspace

fmt: ## Format GPUI Rust sources
	cargo fmt

app: ## Build release macOS enso.app bundle with Quick Look (no DMG)
	./scripts/bundle-macos.sh

app.debug: ## Build unoptimized macOS enso.app for testing
	./scripts/bundle-macos.sh --debug

dmg: ## Build release macOS enso.app bundle and .dmg installer
	./scripts/build-mac.sh

dmg.intel: ## Build Intel (x86_64) macOS .app bundle and .dmg (cross-build)
	ENSO_TARGET=x86_64-apple-darwin ./scripts/build-mac.sh

windows: ## Build Windows installer and portable ZIP on Windows
	pwsh -NoProfile -File ./scripts/build-windows.ps1

linux: ## Build Linux AppImage, DEB, RPM and tarball on Linux
	./scripts/build-linux.sh

quicklook: ## Rebuild only the Quick Look extension inside an existing enso.app
	@test -d $(APP) || { echo "No $(APP) yet: run 'make app' first."; exit 1; }
	./scripts/build-quicklook.sh $(APP)
	codesign --force --sign - $(APP)

install: ## Copy enso.app to /Applications and register it and its Quick Look preview
	@test -d $(APP) || { echo "No $(APP) yet: run 'make app' first."; exit 1; }
	rm -rf /Applications/Enso.app /Applications/enso.app
	cp -R $(APP) /Applications/
	$(LSREGISTER) -f /Applications/enso.app
	pluginkit -a /Applications/enso.app/Contents/PlugIns/EnsoQuickLook.appex
	qlmanage -r >/dev/null 2>&1 || true

install.linux: ## Linux: add enso to the app launcher, with its icon (after cargo build)
	./scripts/install-linux.sh

clean: ## Clean Cargo build artifacts
	cargo clean
