# borgport — build & QA pipeline.
#
# `make` (or `make ci`) runs the full local gate: format check, lint,
# tests, and a dependency vulnerability audit. Use this as the main entry
# point for day-to-day development and CI.

CARGO       ?= cargo
BIN         := borgport
MUSL_TARGET := x86_64-unknown-linux-musl
RELEASE_BIN := target/$(MUSL_TARGET)/release/$(BIN)

.DEFAULT_GOAL := ci

## ci: full local gate (fmt-check, lint, test, audit, deny)
.PHONY: ci
ci: fmt-check lint test audit deny

## build: debug build
.PHONY: build
build:
	$(CARGO) build

## release: fully static, portable binary (musl) for the USB stick
.PHONY: release
release:
	$(CARGO) build --release --target $(MUSL_TARGET)
	@echo "built $(RELEASE_BIN)"

## run: run the debug binary (pass args with ARGS="...")
.PHONY: run
run:
	$(CARGO) run -- $(ARGS)

## fmt: format the code in place
.PHONY: fmt
fmt:
	$(CARGO) fmt

## fmt-check: verify formatting without modifying (CI)
.PHONY: fmt-check
fmt-check:
	$(CARGO) fmt --check

## lint: clippy across all targets/features, warnings are errors
.PHONY: lint
lint:
	$(CARGO) clippy --all-targets --all-features -- -D warnings

## test: run the test suite
.PHONY: test
test:
	$(CARGO) test

## audit: scan Cargo.lock for known vulnerabilities (RustSec advisory DB)
.PHONY: audit
audit:
	$(CARGO) audit

## deny: thorough supply-chain check (advisories, licenses, bans, sources)
.PHONY: deny
deny:
	$(CARGO) deny check

## man: regenerate the man page from the CLI definition
.PHONY: man
man:
	@mkdir -p man
	$(CARGO) run --quiet -- man > man/borgport.1
	@echo "wrote man/borgport.1"

## package: build the portable release tarball (bundles the tool binaries)
.PHONY: package
package:
	./scripts/package.sh

## clean: remove build artifacts
.PHONY: clean
clean:
	$(CARGO) clean

## help: list available targets
.PHONY: help
help:
	@grep -E '^## ' $(MAKEFILE_LIST) | sed 's/^## /  /'
