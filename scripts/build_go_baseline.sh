#!/usr/bin/env bash
# Build from Git objects only, including after the Go tree has been removed.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."

baseline=ea5e2a693bc660536d758fbe3358a1cb8ab9baa0
# The baseline predates the Gate 0 adapter. Import only that one file.
adapter=693d7a76bfc7b13bbf51a0b03c866dc57bba9fcc
dest=build/go-baseline
if [[ -L build || -e $dest || -L $dest ]]; then
	echo "Refusing to write through a build symlink or replace $dest" >&2
	exit 1
fi
mkdir -p build
stage=$(mktemp -d "$PWD/build/.go-baseline.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/src" "$stage/bin"
git archive "$baseline" | tar -x -C "$stage/src"
git archive "$adapter" scripts/gate0_oracle.go | tar -x -C "$stage/src"
(
	cd "$stage/src"
	export CGO_ENABLED=1 GOWORK=off GOCACHE="$stage/cache" GOTMPDIR="$stage"
	go build -mod=readonly -buildvcs=false -trimpath -o ../bin/lecturejet ./cmd/lecturejet
	go build -mod=readonly -buildvcs=false -trimpath -o ../bin/gate0_oracle scripts/gate0_oracle.go
)
mv -Tn "$stage/bin" "$dest"
[[ ! -d $stage/bin ]] || {
	echo "Destination appeared: $dest" >&2
	exit 1
}
printf 'Built %s/lecturejet and %s/gate0_oracle\n' "$dest" "$dest"
