//! Which `java.exe` a rule can name, and holding it.

use std::path::Path;

use crate::elevated::place::{Held, hold, is_plain_path, resolved};

/// Holds the `java.exe` at `path`. `None` if that is not the one plain spelling of
/// where a file of this name is, which is what a rule can name.
pub(super) fn hold_java(path: &Path) -> Option<Held> {
    if !is_java_path(path) {
        return None;
    }
    let held = hold(path).ok()?;
    // Short names and another case are other spellings of it.
    (resolved(path)? == path).then_some(held)
}

/// Whether this is the full path of a `java.exe` that a rule reads as it stands.
/// `%` is where one puts in a variable.
pub(super) fn is_java_path(path: &Path) -> bool {
    let text = path.to_str();
    is_plain_path(path) && text.is_some_and(|text| is_java(text) && !text.contains('%'))
}

/// Whether the last name in `path` is `java.exe`.
pub(super) fn is_java(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.eq_ignore_ascii_case("java.exe")
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::elevated::place::Stop;

    /// A `java.exe` that is none, by its real path.
    pub(in crate::reach::firewall) fn java_in(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let java = bin.join("java.exe");
        std::fs::write(&java, "").unwrap();
        resolved(&java).unwrap()
    }

    /// A junction, which needs no right that a link to a folder needs.
    pub(in crate::reach::firewall) fn junction(at: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_java_is_held_only_if_no_link_is_on_the_way() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let home = java.parent().unwrap().parent().unwrap();
        let held = hold_java(&java).unwrap();
        assert!(std::fs::rename(home.join("bin"), home.join("moved")).is_err());
        assert!(std::fs::remove_file(&java).is_err());
        assert!(std::fs::write(&java, "other").is_err());
        drop(held);

        junction(&home.join("linked"), &home.join("bin"));
        let linked = home.join(r"linked\java.exe");
        assert!(hold_java(&linked).is_none());
        assert_eq!(hold(&linked).err(), Some(Stop::Unsure));

        // Another spelling, a folder of that name, and nothing at all.
        assert!(hold_java(&home.join(r"BIN\java.exe")).is_none());
        std::fs::create_dir_all(home.join(r"folder\java.exe")).unwrap();
        assert!(hold_java(&home.join(r"folder\java.exe")).is_none());
        assert_eq!(hold(&home.join(r"no\java.exe")).err(), Some(Stop::Gone));
    }
}
