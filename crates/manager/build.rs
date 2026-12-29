//! Tells the linker what every build of the app gets, however it is built. The
//! launcher takes all of it too, with an icon of its own.

use std::{env, fs, path::Path};

// From the folder of the app that is built: each of the two has its own.
const ICON: &str = "assets/app.ico";

pub fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={ICON}");
    if env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        // The DLLs the exe names are looked for in System32 only, and not beside it:
        // that can be the folder of downloads, where any page can put a file. For
        // those that are loaded later see `main`. `tools/release.py` checks this.
        println!("cargo::rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");

        let icon = fs::read(ICON).expect("the icon is there");
        let out = env::var("OUT_DIR").expect("cargo names a folder");
        let file = Path::new(&out).join("app.res");
        fs::write(&file, resources(&icon)).expect("the resources can be written");
        println!("cargo::rustc-link-arg-bins={}", file.display());
    }
}

/// A file of resources, as the linker takes it, with this icon. The number 1 is what
/// GPUI gives its windows, and Explorer shows the first.
fn resources(icon: &[u8]) -> Vec<u8> {
    const ICON: u16 = 3;
    const GROUP: u16 = 14;
    // What every such file begins with.
    let mut file = resource(0, 0, &[]);
    let count = u16::from_le_bytes([icon[4], icon[5]]);
    let mut group = icon[..6].to_vec();
    for number in 1..=count {
        let entry = &icon[6 + 16 * usize::from(number - 1)..][..16];
        let number_at = |at: usize| {
            let bytes = entry[at..at + 4].try_into().expect("four bytes");
            u32::from_le_bytes(bytes) as usize
        };
        let (size, at) = (number_at(8), number_at(12));
        file.extend(resource(ICON, number, &icon[at..at + size]));
        // The same but for where the picture is: its number instead.
        group.extend(&entry[..12]);
        group.extend(number.to_le_bytes());
    }
    file.extend(resource(GROUP, 1, &group));
    file
}

fn resource(kind: u16, name: u16, data: &[u8]) -> Vec<u8> {
    let mut made = Vec::new();
    made.extend((data.len() as u32).to_le_bytes());
    made.extend(32u32.to_le_bytes());
    for id in [kind, name] {
        made.extend(0xFFFFu16.to_le_bytes());
        made.extend(id.to_le_bytes());
    }
    // The version of the data, how it may be moved, no language, and two more versions.
    made.extend(0u32.to_le_bytes());
    made.extend((if kind == 0 { 0u16 } else { 0x1010 }).to_le_bytes());
    made.extend([0; 10]);
    made.extend(data);
    made.resize(made.len().next_multiple_of(4), 0);
    made
}
