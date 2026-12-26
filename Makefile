SHELL = /bin/bash
# .ONESHELL runs the whole recipe in one shell; without -e make only sees the
# last command's status and earlier failures are silently ignored.
.SHELLFLAGS := -eu -o pipefail -c

.ONESHELL:
.PHONY: check help doc test test_dev

all: help

## check: Check code and style.
check:
	@cargo clippy --workspace --all-features --all-targets -- -D warnings
	@cargo fmt --all -- --check

## doc: Test documents.
doc:
	@RUSTDOCFLAGS="--cfg docsrs" cargo +nightly doc --workspace --no-deps --all-features --open

## test_dev: Run tests for development (requires Redis).
test_dev:
	@cargo test --workspace --all-features
	@cargo test --workspace --all-features --lib -- --ignored

## test: Run tests.
test:
	@cargo test --workspace --all-features -- --skip _redis

## help: Show this help.
help: Makefile
	@echo Usage: make [command]
	@sed -n 's/^##//p' $< | column -t -s ':' |  sed -e 's/^/ /'
