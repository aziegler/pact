//! The approver's tool. It holds the private key, so it runs on the approver's
//! own machine and is never copied to the supervised PC.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use pact_core::{
    Config, Release, ReleaseFile, generate_key, public_key_to_text, sign_config, sign_release,
    sign_removal, signing_key_from_text, signing_key_to_text,
};
use sha2::{Digest, Sha256};

const USAGE: &str = "\
usage:
  pact-admin keygen <dir>                       create <dir>/pact.key and <dir>/pact.pub
  pact-admin sign <key> <config.json> <out>     sign a config for the PC
  pact-admin removal <key> <hours> <out>        sign a removal token valid for <hours>
  pact-admin release <key> <build> <commit> <out> <file>...
                                                sign the list of a build's device programs";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["keygen", dir] => keygen(Path::new(dir)),
        ["sign", key, config, out] => sign(Path::new(key), Path::new(config), Path::new(out)),
        ["removal", key, hours, out] => removal(Path::new(key), hours, Path::new(out)),
        ["release", key, build, commit, out, files @ ..] if !files.is_empty() => {
            release(Path::new(key), build, commit, Path::new(out), files)
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn keygen(dir: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    let key = generate_key()?;
    let key_path = dir.join("pact.key");
    let pub_path = dir.join("pact.pub");

    // create_new so an existing key is never overwritten: losing it would
    // leave installed agents unable to accept any further change.
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&key_path)
        .map_err(|e| format!("{}: {e}", key_path.display()))?;
    writeln!(file, "{}", signing_key_to_text(&key))?;
    fs::write(
        &pub_path,
        format!("{}\n", public_key_to_text(&key.verifying_key())),
    )?;

    println!(
        "private key: {} (keep this safe and off his PC)",
        key_path.display()
    );
    println!("public key:  {}", pub_path.display());
    Ok(())
}

fn release(
    key: &Path,
    build: &str,
    commit: &str,
    out: &Path,
    files: &[&str],
) -> Result<(), Box<dyn Error>> {
    let key = read_key(key)?;
    let build: u64 = build
        .parse()
        .map_err(|_| format!("not a build number: {build}"))?;
    let mut listed = Vec::new();
    for file in files {
        let path = Path::new(file);
        let bytes = fs::read(path).map_err(|e| format!("{file}: {e}"))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{file}: no file name"))?;
        listed.push(ReleaseFile {
            name: name.to_owned(),
            size: bytes.len() as u64,
            sha256: Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        });
    }
    let release = Release {
        build,
        commit: commit.to_owned(),
        files: listed,
    };
    fs::write(out, sign_release(&key, &release)?)?;
    println!(
        "signed build {build} ({} files) to {}",
        files.len(),
        out.display()
    );
    Ok(())
}

fn read_key(path: &Path) -> Result<pact_core::signed_key::SigningKey, Box<dyn Error>> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(signing_key_from_text(&text)?)
}

fn sign(key: &Path, config: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    let key = read_key(key)?;
    let text = fs::read_to_string(config).map_err(|e| format!("{}: {e}", config.display()))?;
    let config: Config = serde_json::from_str(&text)?;
    fs::write(out, sign_config(&key, &config)?)?;
    println!(
        "signed config version {} -> {}",
        config.version,
        out.display()
    );
    Ok(())
}

fn removal(key: &Path, hours: &str, out: &Path) -> Result<(), Box<dyn Error>> {
    let key = read_key(key)?;
    let hours: i64 = hours
        .parse()
        .map_err(|_| format!("invalid hours: {hours}"))?;
    if !(1..=168).contains(&hours) {
        return Err("hours must be between 1 and 168".into());
    }
    let expires = chrono::Utc::now() + chrono::Duration::hours(hours);
    fs::write(out, sign_removal(&key, expires.timestamp())?)?;
    println!("removal token valid until {expires} -> {}", out.display());
    Ok(())
}
