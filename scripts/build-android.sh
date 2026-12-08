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
# With the release key, the programs update themselves to newer signed builds.
if [[ -z "${PACT_RELEASE_KEY:-}" && -f keys/release/pact.pub ]]; then
    PACT_RELEASE_KEY="$(tr -d '[:space:]' < keys/release/pact.pub)"
    export PACT_RELEASE_KEY
fi
export PACT_PUBLIC_KEY

# Phones are arm64; add x86_64 for the emulator: PACT_ANDROID_ABIS=arm64-v8a,x86_64
export PACT_ANDROID_ABIS="${PACT_ANDROID_ABIS:-arm64-v8a}"
targets=()
for abi in ${PACT_ANDROID_ABIS//,/ }; do targets+=(-t "$abi"); done
cargo ndk "${targets[@]}" -o android/app/src/main/jniLibs build --release -p pact-android --lib
# The bindings come from the same library, built for this machine. Debug:
# release builds are stripped of the symbols the generator reads.
cargo build -q -p pact-android --lib
rm -rf android/app/src/main/java/uniffi
cargo run -q -p pact-android --bin uniffi-bindgen -- generate \
    --library target/debug/libpact_android.so --language kotlin \
    --out-dir android/app/src/main/java
test -f android/app/src/main/java/uniffi/pact_android/pact_android.kt

(cd android && ./gradlew --quiet assembleRelease)
mkdir -p dist
cp android/app/build/outputs/apk/release/app-release*.apk dist/pact-android.apk
ls -l dist/pact-android.apk
