//! Builds the public key in, so replacing a file can't swap it. Taken from
//! `PACT_PUBLIC_KEY`, or else from `keys/pact.pub` in the workspace. Also the
//! server's address from `PACT_SERVER`, if set, as the default when enrolling.
//! On Windows targets, links in a manifest saying the programs run with the
//! rights of whoever starts them: otherwise Windows takes `pact-setup` for an
//! installer and asks for an administrator, who then gets the install.

use std::path::{Path, PathBuf};
use std::process::Command;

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
    println!(
        "cargo::rustc-env=PACT_EXTENSION_VERSION={}",
        extension_version()
    );
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_manifest();
    }
}

/// The Firefox extension's version, once Mozilla has signed it: Firefox
/// refuses to install one that isn't signed.
fn extension_version() -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension");
    let signed = dir.join("signed/pact-firefox.version");
    println!("cargo::rerun-if-changed={}", dir.display());
    std::fs::read_to_string(signed)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

fn embed_manifest() {
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest = out.join("pact.manifest");
    let rc = out.join("pact.rc");
    let object = out.join("pact-manifest.o");
    std::fs::write(&manifest, MANIFEST).expect("write the manifest");
    // 1 = CREATEPROCESS_MANIFEST_RESOURCE_ID, 24 = RT_MANIFEST.
    std::fs::write(&rc, format!("1 24 \"{}\"\n", manifest.display())).expect("write the .rc");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let status = Command::new(&windres)
        .arg(&rc)
        .args(["-O", "coff", "-o"])
        .arg(&object)
        .status()
        .unwrap_or_else(|e| panic!("{windres} is needed to build for Windows: {e}"));
    assert!(status.success(), "{windres} failed");
    println!("cargo::rustc-link-arg-bins={}", object.display());
}
