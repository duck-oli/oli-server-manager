//! What a name from outside may be, for the other side of the link and for what
//! the core downloads.

/// The longest name NTFS takes, in UTF-16 units.
pub const MAX_FILE_NAME: usize = 255;
/// The host Modrinth's files and images are downloaded from.
pub const MODRINTH_FILES: &str = "https://cdn.modrinth.com/";

/// Whether a name from outside can be a file in a folder of ours: no
/// separator or drive, not `..`, and a name Windows keeps as it is.
pub fn is_file_name(name: &str) -> bool {
    is_stored_name(name) && !is_device(name.split('.').next().unwrap_or(name))
}

/// `is_file_name` for a name that is on the disk, in a backup or in a record
/// of what is put back. There the name of a device is an ordinary one, as a
/// server can be made to write such a file: all of these are reached by `\\?\`
/// paths, which Windows takes as they are written.
pub fn is_stored_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= MAX_FILE_NAME
        // Also refuses `..` itself.
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
}

/// Whether Windows reads this name, before any extension, as a device.
pub fn is_device(stem: &str) -> bool {
    let stem = stem.trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    port.is_some_and(|number| {
        let mut chars = number.chars();
        matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
    })
}

/// Whether the name has the shape of a short name, which Windows gives a file
/// beside its own: it can stand for another file of the same folder.
pub(crate) fn is_short_name(name: &str) -> bool {
    let (stem, ending) = name.split_once('.').unwrap_or((name, ""));
    // At most 8 and 3, with one dot, and a number after the last `~`.
    stem.chars().count() <= 8
        && ending.chars().count() <= 3
        && !ending.contains('.')
        && stem.rsplit_once('~').is_some_and(|(_, number)| {
            !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Whether a version or build id can be put into an address as it is.
pub fn is_url_segment(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_leave_its_folder() {
        let refused = [
            "",
            ".",
            "..",
            "../a.jar",
            "..\\a.jar",
            "a/b.jar",
            "a\\b.jar",
            "/a.jar",
            "C:a.jar",
            "C:\\a.jar",
            "\\\\server\\share",
            "a.jar:stream",
            "CON",
            "con.jar",
            "Nul .txt",
            "COM1.zip",
            "lpt9",
            "COM¹",
            "CONIN$",
            "a.jar.",
            "a.jar ",
            "a\nb",
            "a\0b",
            "a\u{7f}b",
            "a?.jar",
            "a*.jar",
            "a\"b",
            "a<b",
            "a>b",
            "a|b",
        ];
        for name in refused {
            assert!(!is_file_name(name), "{name:?}");
        }
        let taken = [
            "a.jar",
            "sodium-fabric-0.5.8+mc1.20.4.jar",
            "한글 이름 [1.20].zip",
            ".hidden",
            "CONFIG.jar",
            "COM10",
        ];
        for name in taken {
            assert!(is_file_name(name), "{name:?}");
        }
        assert!(is_file_name(&"a".repeat(MAX_FILE_NAME)));
        assert!(!is_file_name(&"a".repeat(MAX_FILE_NAME + 1)));
    }

    #[test]
    fn a_device_is_an_ordinary_name_for_what_is_on_the_disk() {
        assert!(is_stored_name("con.jar"));
        assert!(!is_stored_name("a/con.jar"));
        assert!(is_device("aux"));
    }

    #[test]
    fn what_goes_into_an_address_has_no_way_up_or_out() {
        assert!(is_url_segment("1.20.1-47.3.0_a"));
        for id in [
            "", ".", "..", ".a", "a/b", "a?b", "a#b", "a%2e", "a b", "한",
        ] {
            assert!(!is_url_segment(id), "{id:?}");
        }
    }

    #[test]
    fn a_short_name_of_windows_is_known_by_its_shape() {
        for name in [
            "SODIUM~1.JAR",
            "a~12.zip",
            "ab1f2c~1",
            "~1",
            "한글~1.jar",
            "A~1.",
        ] {
            assert!(is_short_name(name), "{name:?}");
        }
        for name in [
            "a.jar",
            "a~.jar",
            "a~1b.jar",
            "abcdefg~1.jar",
            "a~1.jarx",
            "a~1.b.c",
            "sodium~1.20.jar",
            "a.~1",
            "a-1.jar",
        ] {
            assert!(!is_short_name(name), "{name:?}");
        }
    }
}
