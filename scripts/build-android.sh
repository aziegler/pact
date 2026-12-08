#!/usr/bin/env bash
# Builds the Android app into dist/pact-android.apk: the Rust library for
# phones, its Kotlin bindings, then the APK. Signed with keys/pact-android.jks
# when keys/pact-android.password exists (or PACT_ANDROID_KEYSTORE_PASSWORD).
set -euo pipefail
cd "$(dirname "$0")/.."

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1)}"
if [[ -z "${PACT_ANDROID_KEYSTORE_PASSWORD:-}" && -f keys/pact-android.password ]]; then
    PACT_ANDROID_KEYSTORE_PASSWORD="$(cat keys/pact-android.password)"
    export PACT_ANDROID_KEYSTORE_PASSWORD
fi
PACT_PUBLIC_KEY="${PACT_PUBLIC_KEY:-$(tr -d '[:space:]' < keys/pact.pub)}"
export PACT_PUBLIC_KEY

# Phones are arm64; add x86_64 for the emulator: PACT_ANDROID_ABIS=arm64-v8a,x86_64
export PACT_ANDROID_ABIS="${PACT_ANDROID_ABIS:-arm64-v8a}"
targets=()
for abi in ${PACT_ANDROID_ABIS//,/ }; do targets+=(-t "$abi"); done
cargo ndk "${targets[@]}" -o android/app/src/main/jniLibs build --release -p pact-android --lib
# The bindings come from the same library, built for this machine.
cargo build --release -p pact-android --lib
cargo run --release -q -p pact-android --bin uniffi-bindgen -- generate \
    --library target/release/libpact_android.so --language kotlin \
    --out-dir android/app/src/main/java 2>/dev/null

(cd android && ./gradlew --quiet assembleRelease)
mkdir -p dist
cp android/app/build/outputs/apk/release/app-release*.apk dist/pact-android.apk
ls -l dist/pact-android.apk
