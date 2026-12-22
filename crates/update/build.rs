use base64::{engine::general_purpose::STANDARD, Engine};
use std::{env, fs, path::Path};

/// Bakes in the owner's public release key: `NEWHELP_RELEASE_PUB` if set, else
/// release.pub in the repository.
fn main() {
    let file = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../release.pub");
    println!("cargo:rerun-if-changed={}", file.display());
    println!("cargo:rerun-if-env-changed=NEWHELP_RELEASE_PUB");
    let mut key = env::var("NEWHELP_RELEASE_PUB").unwrap_or_default().trim().to_string();
    if key.is_empty() {
        key = fs::read_to_string(file).unwrap_or_default().trim().to_string();
    }
    if !key.is_empty() && STANDARD.decode(&key).map_or(true, |k| k.len() != 32) {
        panic!("NEWHELP_RELEASE_PUB (or release.pub) is not a release public key (base64 of 32 bytes)");
    }
    println!("cargo:rustc-env=NH_RELEASE_KEY={key}");
}
