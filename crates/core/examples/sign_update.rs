//! Signs new versions of the app. `tools/release.py` runs it.
//!
//! `new-key KEY PUBLIC` makes the key all versions are signed with, once.
//! `sign KEY EXE VERSION FOLDER` writes `update.json` and its signature.
//!
//! The key is never printed.

use std::{
    error::Error,
    fs::{File, OpenOptions},
    io::Write as _,
    path::Path,
};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey},
};
use mcsm_core::update::{MANIFEST, SIGNATURE, Version, manifest};

/// Never writes over a file: a key that is gone cannot be made again.
fn create(path: &str) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["new-key", key, public] => {
            let made = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| "no key could be made")?;
            let pair = Ed25519KeyPair::from_pkcs8(made.as_ref()).map_err(|_| "a bad key")?;
            let mut file = create(key)?;
            file.write_all(made.as_ref())?;
            file.sync_all()?;
            std::fs::write(public, pair.public_key().as_ref())?;
        }
        ["sign", key, exe, version, folder] => {
            let pair = Ed25519KeyPair::from_pkcs8(&std::fs::read(key)?).map_err(|_| "a bad key")?;
            // Else the apps that are out would refuse it.
            let public = include_bytes!("../assets/update-key.pub");
            let version: Version = version.parse().map_err(|()| "not a version")?;
            let manifest = manifest(version, &std::fs::read(exe)?);
            let signature = pair.sign(&manifest);
            UnparsedPublicKey::new(&ED25519, public)
                .verify(&manifest, signature.as_ref())
                .map_err(|_| "this is not the key the app knows")?;
            std::fs::write(Path::new(folder).join(MANIFEST), &manifest)?;
            std::fs::write(Path::new(folder).join(SIGNATURE), signature.as_ref())?;
        }
        _ => return Err("new-key KEY PUBLIC | sign KEY EXE VERSION FOLDER".into()),
    }
    Ok(())
}
