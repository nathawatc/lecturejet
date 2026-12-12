BIN := build/lecturejet
C_SOURCES := native/lecturejet.c $(wildcard native/*/*.c)

.PHONY: all build native-check test test-race vet bench integration clean architecture-test rust-check rust-test rust-vet

all: build

build:
	mkdir -p build
	CGO_ENABLED=1 go build -o $(BIN) ./cmd/lecturejet

native-check:
	@for f in $(C_SOURCES); do \
		gcc -Wall -Wextra -Werror -pedantic -std=gnu11 -fsyntax-only $$f $$(pkg-config --cflags libavformat libavcodec libavutil libswresample libavfilter) || exit 1; \
	done

test: rust-test
	go test ./...

rust-test: architecture-test
	cargo test --locked -p lecturejet-core -p lecturejet-analysis -p lecturejet-publication -p lecturejet-cli -p lecturejet-ui

architecture-test:
	python3 tests/architecture_test.py

rust-check:
	cargo check --locked -p lecturejet-core -p lecturejet-analysis -p lecturejet-publication -p lecturejet-cli -p lecturejet-ui

rust-vet:
	cargo clippy --locked -p lecturejet-core -p lecturejet-analysis -p lecturejet-publication -p lecturejet-cli -p lecturejet-ui -- -D warnings

test-race:
	go test -race ./...

vet:
	go vet ./...

bench:
	go test -run '^$$' -bench . -benchmem ./internal/analyze ./internal/timeline

integration: build
	./scripts/integration.sh ./$(BIN)

clean:
	rm -rf build
