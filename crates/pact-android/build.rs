//! Builds the public key in, so replacing a file can't swap it. Taken from
//! `PACT_PUBLIC_KEY`, or else from `keys/pact.pub` in the workspace. Also the
//! server's address from `PACT_SERVER`, if set, as the default when enrolling.

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-env-changed=PACT_PUBLIC_KEY");
    println!("cargo::rerun-if-env-changed=PACT_SERVER");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../keys/pact.pub");
    println!("cargo::rerun-if-changed={}", file.display());
    let key = std::env::var("PACT_PUBLIC_KEY")
        .ok()
        .or_else(|| std::fs::read_to_string(&file).ok())
        .map(|text| text.split_whitespace().collect::<String>())
        .unwrap_or_default();
    println!("cargo::rustc-env=PACT_BUILT_IN_KEY={key}");
    let server = std::env::var("PACT_SERVER").unwrap_or_default();
    println!("cargo::rustc-env=PACT_BUILT_IN_SERVER={}", server.trim());
}
