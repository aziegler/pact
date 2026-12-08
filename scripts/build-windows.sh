#!/usr/bin/env bash
# Builds the Windows programs into dist/, with the public key built in.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ ! -f keys/pact.pub ]]; then
    echo "keys/pact.pub is missing. Create it with:" >&2
    echo "  cargo run -p pact-admin -- keygen keys" >&2
    exit 1
fi
if ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo "The Windows linker is missing. Install it with:" >&2
    echo "  sudo apt install gcc-mingw-w64-x86-64" >&2
    exit 1
fi

PACT_PUBLIC_KEY="$(tr -d '[:space:]' < keys/pact.pub)"
# With the release key, the programs update themselves to newer signed builds.
if [[ -z "${PACT_RELEASE_KEY:-}" && -f keys/release/pact.pub ]]; then
    PACT_RELEASE_KEY="$(tr -d '[:space:]' < keys/release/pact.pub)"
    export PACT_RELEASE_KEY
fi
export PACT_PUBLIC_KEY
target=x86_64-pc-windows-gnu
cargo build --release -p pact-windows --target "$target"

mkdir -p dist
for exe in pact-service pact-helper pact-setup pact-user; do
    cp "target/$target/release/$exe.exe" dist/
done
ls -l dist
