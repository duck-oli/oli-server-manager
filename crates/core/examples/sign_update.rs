//! Signs new versions of the app. `tools/release.py` runs it.
//!
//! `new-key KEY PUBLIC` makes the key all versions are signed with, once.
//! `sign KEY EXE VERSION FOLDER` writes `update.json` and its signature, those of
//! the server manager. `sign KEY EXE VERSION FOLDER launcher` writes those of the
//! launcher, which have names of their own.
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
    signature::{Ed25519KeyPair, KeyPair as _},
};
use mcsm_core::update::{App, LAUNCHER, MANAGER, Version, signed};

/// Never writes over a file: a key that is gone cannot be made again.
fn create(path: &str) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn sign(app: App, key: &str, exe: &str, version: &str, folder: &str) -> Result<(), Box<dyn Error>> {
    // Else the apps that are out would refuse it.
    let public = include_bytes!("../assets/update-key.pub");
    let version: Version = version.parse().map_err(|()| "not a version")?;
    let key = std::fs::read(key)?;
    let (manifest, signature) = signed(app, version, &std::fs::read(exe)?, &key, public)?;
    std::fs::write(Path::new(folder).join(app.manifest), &manifest)?;
    std::fs::write(Path::new(folder).join(app.signature), &signature)?;
    Ok(())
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
        ["sign", key, exe, version, folder] => sign(MANAGER, key, exe, version, folder)?,
        ["sign", key, exe, version, folder, "launcher"] => {
            sign(LAUNCHER, key, exe, version, folder)?;
        }
        _ => return Err("new-key KEY PUBLIC | sign KEY EXE VERSION FOLDER [launcher]".into()),
    }
    Ok(())
}
