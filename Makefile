CARGO ?= cargo

.PHONY: all build fmt fmt-check check test-core test clippy docs lint verify wizard clean

all: build

build:
	$(CARGO) build --locked --release

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

check:
	$(CARGO) check --locked --workspace --all-targets

test-core:
	$(CARGO) test --locked -p lecturejet-core

test:
	$(CARGO) test --locked --workspace

clippy:
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings

docs:
	rumdl check --no-cache AGENTS.md README.md benchmarks

lint: fmt-check clippy docs

verify: check test lint build

wizard: build
	python3 scripts/qualify_wizard.py

clean:
	$(CARGO) clean
