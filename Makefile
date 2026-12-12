.PHONY: all build architecture-test rust-check rust-test rust-vet fmt clean test

all: build

build:
	cargo build --locked --release -p lecturejet
	mkdir -p build
	cp target/release/lecturejet build/lecturejet

architecture-test:
	python3 tests/architecture_test.py

rust-check:
	cargo check --locked --workspace --all-targets

rust-test: architecture-test
	cargo test --locked --workspace

rust-vet:
	cargo clippy --locked --workspace --all-targets -- -D warnings

fmt:
	cargo fmt --all -- --check

test: rust-test

clean:
	cargo clean
	rm -rf build
