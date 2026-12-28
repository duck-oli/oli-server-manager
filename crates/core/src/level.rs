//! Which version of the game last saved a world, as its `level.dat` says.
//!
//! The file can come with a server folder that was brought in, so it may hold
//! anything: how much is read and how deep it nests are bounded.

use std::io::{ErrorKind, Read};
use std::path::Path;

use flate2::read::GzDecoder;

use crate::files::handles::failed;
use crate::store::read_up_to;
use crate::{Error, Result};

/// More than is read of a `level.dat`, packed or unpacked. Those of real worlds
/// are far smaller.
const MAX_SIZE: u64 = 16 * 1024 * 1024;
/// Compounds and lists in one another, the root the first.
const MAX_DEPTH: u32 = 64;

const INT: u8 = 3;
const STRING: u8 = 8;
const COMPOUND: u8 = 10;

/// The version a world was saved by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelVersion {
    /// `Data.Version.Name`, as `26.4.1`.
    pub name: String,
    /// `Data.DataVersion`.
    pub data: i32,
}

/// The version in the `level.dat` at `level_dat`, or `None` for one from before
/// 1.9, which names none. [`Error::BadLevelFile`] if it is not one, or is larger
/// or nests deeper than a world's ever does.
pub fn level_version(level_dat: &Path) -> Result<Option<LevelVersion>> {
    let bad = || Error::BadLevelFile(level_dat.to_path_buf());
    let packed = read_up_to(level_dat, MAX_SIZE).map_err(|error| match error.kind() {
        ErrorKind::FileTooLarge => bad(),
        // Windows calls it access denied.
        _ if level_dat.is_dir() => bad(),
        _ => failed(level_dat, error),
    })?;
    version_of(&packed).ok_or_else(bad)
}

/// [`level_version`] of the bytes of a `level.dat`. `None` if they are not one.
pub(crate) fn version_of(packed: &[u8]) -> Option<Option<LevelVersion>> {
    let mut bytes = Vec::new();
    let unpacked = GzDecoder::new(packed)
        .take(MAX_SIZE + 1)
        .read_to_end(&mut bytes);
    if unpacked.is_err() || bytes.len() as u64 > MAX_SIZE {
        return None;
    }
    Nbt(&bytes).level()
}

/// What is left to read of a document of NBT. It is read as it goes by and nothing
/// of it is built up, so a file full of small things costs no memory. Everything
/// gives `None` for what is not NBT, or not that of a world.
struct Nbt<'a>(&'a [u8]);

impl<'a> Nbt<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, left) = self.0.split_at_checked(length)?;
        self.0 = left;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn byte(&mut self) -> Option<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    fn int(&mut self) -> Option<i32> {
        self.array().map(i32::from_be_bytes)
    }

    /// How many items follow.
    fn length(&mut self) -> Option<usize> {
        usize::try_from(self.int()?).ok()
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let length = self.array().map(u16::from_be_bytes)?;
        self.take(length.into())
    }

    /// The tag and name of the next entry of a compound, `Some(None)` at its end.
    fn entry(&mut self) -> Option<Option<(u8, &'a [u8])>> {
        match self.byte()? {
            0 => Some(None),
            tag => Some(Some((tag, self.string()?))),
        }
    }

    /// Passes over a value of the tag `tag`, which is `depth` deep if it is one
    /// that holds others.
    fn skip(&mut self, tag: u8, depth: u32) -> Option<()> {
        let size = match tag {
            1 => 1,
            2 => 2,
            INT | 5 => 4,
            4 | 6 => 8,
            7 => self.length()?,
            11 => self.length()?.checked_mul(4)?,
            12 => self.length()?.checked_mul(8)?,
            STRING => return self.string().map(drop),
            9 | COMPOUND if depth > MAX_DEPTH => return None,
            9 => {
                let item = self.byte()?;
                let length = self.length()?;
                // Items of nothing take no bytes, so no end of them would come.
                if item == 0 && length > 0 {
                    return None;
                }
                for _ in 0..length {
                    self.skip(item, depth + 1)?;
                }
                return Some(());
            }
            COMPOUND => {
                while let Some((tag, _)) = self.entry()? {
                    self.skip(tag, depth + 1)?;
                }
                return Some(());
            }
            _ => return None,
        };
        self.take(size).map(drop)
    }

    /// The whole of a `level.dat`. Only what is right below `Data` counts: a
    /// player has a `DataVersion` of its own, and mods put in what they like.
    fn level(mut self) -> Option<Option<LevelVersion>> {
        if self.byte()? != COMPOUND {
            return None;
        }
        self.string()?;
        let mut found = None;
        while let Some((tag, name)) = self.entry()? {
            match (name, tag) {
                (b"Data", COMPOUND) if found.is_none() => found = Some(self.data()?),
                (b"Data", _) => return None,
                _ => self.skip(tag, 2)?,
            }
        }
        found
    }

    fn data(&mut self) -> Option<Option<LevelVersion>> {
        let (mut name, mut data) = (None, None);
        while let Some((tag, key)) = self.entry()? {
            match (key, tag) {
                (b"DataVersion", INT) if data.is_none() => data = Some(self.int()?),
                (b"Version", COMPOUND) if name.is_none() => name = Some(self.version_name()?),
                (b"DataVersion" | b"Version", _) => return None,
                _ => self.skip(tag, 3)?,
            }
        }
        // Both came with 1.9, so one without the other is no world's.
        match (name, data) {
            (None, None) => Some(None),
            (Some(name), Some(data)) => Some(Some(LevelVersion { name, data })),
            _ => None,
        }
    }

    fn version_name(&mut self) -> Option<String> {
        let mut name = None;
        while let Some((tag, key)) = self.entry()? {
            match (key, tag) {
                (b"Name", STRING) if name.is_none() => {
                    name = Some(String::from_utf8(self.string()?.to_vec()).ok()?);
                }
                (b"Name", _) => return None,
                _ => self.skip(tag, 4)?,
            }
        }
        name
    }
}

/// Writes `level.dat` files for tests, by the published format of NBT.
#[cfg(test)]
pub(crate) mod fixtures {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};

    pub(crate) enum Tag {
        Byte(i8),
        Int(i32),
        Long(i64),
        Float(f32),
        Double(f64),
        Bytes(Vec<i8>),
        Text(&'static str),
        List(Vec<Tag>),
        Compound(Vec<(&'static str, Tag)>),
        Ints(Vec<i32>),
        Longs(Vec<i64>),
        Short(i16),
    }

    impl Tag {
        fn id(&self) -> u8 {
            match self {
                Tag::Byte(_) => 1,
                Tag::Short(_) => 2,
                Tag::Int(_) => 3,
                Tag::Long(_) => 4,
                Tag::Float(_) => 5,
                Tag::Double(_) => 6,
                Tag::Bytes(_) => 7,
                Tag::Text(_) => 8,
                Tag::List(_) => 9,
                Tag::Compound(_) => 10,
                Tag::Ints(_) => 11,
                Tag::Longs(_) => 12,
            }
        }

        fn payload(&self, out: &mut Vec<u8>) {
            let count = |out: &mut Vec<u8>, length: usize| {
                out.extend(i32::try_from(length).unwrap().to_be_bytes());
            };
            match self {
                Tag::Byte(value) => out.extend(value.to_be_bytes()),
                Tag::Short(value) => out.extend(value.to_be_bytes()),
                Tag::Int(value) => out.extend(value.to_be_bytes()),
                Tag::Long(value) => out.extend(value.to_be_bytes()),
                Tag::Float(value) => out.extend(value.to_be_bytes()),
                Tag::Double(value) => out.extend(value.to_be_bytes()),
                Tag::Bytes(values) => {
                    count(out, values.len());
                    out.extend(values.iter().flat_map(|v| v.to_be_bytes()));
                }
                Tag::Text(text) => string(out, text),
                Tag::List(items) => {
                    out.push(items.first().map_or(0, Tag::id));
                    count(out, items.len());
                    for item in items {
                        item.payload(out);
                    }
                }
                Tag::Compound(entries) => {
                    for (name, tag) in entries {
                        out.push(tag.id());
                        string(out, name);
                        tag.payload(out);
                    }
                    out.push(0);
                }
                Tag::Ints(values) => {
                    count(out, values.len());
                    out.extend(values.iter().flat_map(|v| v.to_be_bytes()));
                }
                Tag::Longs(values) => {
                    count(out, values.len());
                    out.extend(values.iter().flat_map(|v| v.to_be_bytes()));
                }
            }
        }
    }

    fn string(out: &mut Vec<u8>, text: &str) {
        out.extend(u16::try_from(text.len()).unwrap().to_be_bytes());
        out.extend(text.as_bytes());
    }

    /// A whole NBT document: the root tag, its name, which is empty, and it.
    pub(crate) fn nbt(root: &Tag) -> Vec<u8> {
        let mut out = vec![root.id()];
        string(&mut out, "");
        root.payload(&mut out);
        out
    }

    pub(crate) fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn version(name: &'static str, data: i32) -> Tag {
        Tag::Compound(vec![
            ("Snapshot", Tag::Byte(0)),
            ("Series", Tag::Text("main")),
            ("Id", Tag::Int(data)),
            ("Name", Tag::Text(name)),
        ])
    }

    /// Not the version of the world: what a player was last saved by, and others
    /// of the same names that are not right below `Data`.
    fn player() -> Tag {
        Tag::Compound(vec![
            ("DataVersion", Tag::Int(1)),
            ("Version", version("decoy of the player", 2)),
            ("Pos", Tag::List(vec![Tag::Double(0.5), Tag::Double(64.0)])),
            ("Health", Tag::Float(20.0)),
            ("Air", Tag::Short(300)),
        ])
    }

    /// As 26.4.1 lays one out: what was in `Data` for the dimensions is in files
    /// of their own since 26.1. The data version is made up.
    pub(crate) fn as_26_4_1() -> Vec<u8> {
        level_dat("26.4.1", 5000)
    }

    pub(crate) fn level_dat(name: &'static str, data: i32) -> Vec<u8> {
        gzip(&nbt(&Tag::Compound(vec![
            ("DataVersion", Tag::Int(3)),
            ("Version", version("decoy beside Data", 4)),
            (
                "Data",
                Tag::Compound(vec![
                    ("Time", Tag::Long(1234)),
                    ("ServerBrands", Tag::List(vec![Tag::Text("Paper")])),
                    ("LevelName", Tag::Text("world")),
                    ("DataVersion", Tag::Int(data)),
                    ("version", Tag::Int(19133)),
                    ("Version", version(name, data)),
                    ("spawn", Tag::Ints(vec![0, 64, 0])),
                    ("seeds", Tag::Longs(vec![-1])),
                    ("bits", Tag::Bytes(vec![1, 2, 3])),
                    ("Empty", Tag::List(Vec::new())),
                    ("Player", player()),
                ]),
            ),
            (
                "after",
                Tag::List(vec![Tag::Compound(vec![("Data", player())])]),
            ),
        ])))
    }

    /// As 1.20.1 lays one out: the player and the settings of the dimensions
    /// before the version, which is near the end. 3465 is its data version.
    pub(crate) fn as_1_20_1() -> Vec<u8> {
        gzip(&nbt(&Tag::Compound(vec![(
            "Data",
            Tag::Compound(vec![
                ("Player", player()),
                (
                    "WorldGenSettings",
                    Tag::Compound(vec![("seed", Tag::Long(7)), ("DataVersion", Tag::Int(5))]),
                ),
                ("GameRules", Tag::Compound(Vec::new())),
                ("version", Tag::Int(19133)),
                ("Version", version("1.20.1", 3465)),
                ("DataVersion", Tag::Int(3465)),
                ("LevelName", Tag::Text("world")),
            ]),
        )])))
    }

    /// As a game from before 1.9 writes one.
    pub(crate) fn from_before_1_9() -> Vec<u8> {
        gzip(&nbt(&Tag::Compound(vec![(
            "Data",
            Tag::Compound(vec![
                ("version", Tag::Int(19133)),
                ("LevelName", Tag::Text("world")),
            ]),
        )])))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::fixtures::{Tag, gzip, nbt};
    use super::*;
    use crate::Error;

    fn read(bytes: &[u8]) -> Result<Option<LevelVersion>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("level.dat");
        fs::write(&path, bytes).unwrap();
        level_version(&path)
    }

    fn is_bad(bytes: &[u8]) -> bool {
        matches!(read(bytes), Err(Error::BadLevelFile(_)))
    }

    fn found(name: &str, data: i32) -> Option<LevelVersion> {
        Some(LevelVersion {
            name: name.to_string(),
            data,
        })
    }

    /// The start of a root compound whose first entry is of `id` and named `a`.
    fn root_with(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![10, 0, 0, id, 0, 1, b'a'];
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn the_version_is_read_from_a_level_file_as_the_game_writes_it() {
        assert_eq!(read(&fixtures::as_26_4_1()).unwrap(), found("26.4.1", 5000));
        assert_eq!(read(&fixtures::as_1_20_1()).unwrap(), found("1.20.1", 3465));
    }

    #[test]
    fn the_level_files_of_real_servers_are_read() {
        // As Vanilla wrote them for new worlds, in which no player ever was.
        let of_1_20_1 = include_bytes!("../tests/fixtures/level_1.20.1.dat");
        let of_26_4_1 = include_bytes!("../tests/fixtures/level_26.4.1.dat");
        assert_eq!(read(of_1_20_1).unwrap(), found("1.20.1", 3465));
        assert_eq!(read(of_26_4_1).unwrap(), found("26.4.1", 5141));
    }

    #[test]
    fn a_world_from_before_1_9_names_no_version() {
        assert_eq!(read(&fixtures::from_before_1_9()).unwrap(), None);
    }

    #[test]
    fn a_broken_or_huge_level_file_is_an_error_and_no_panic() {
        let whole = fixtures::as_26_4_1();
        assert!(is_bad(b""));
        assert!(is_bad(b"not a level file"));
        assert!(is_bad(&whole[..whole.len() - 5]), "a cut gzip stream");

        // Cut anywhere within, as NBT.
        let bytes = nbt(&Tag::Compound(vec![(
            "Data",
            Tag::Compound(vec![
                ("Time", Tag::Long(1)),
                ("Brands", Tag::List(vec![Tag::Text("a")])),
                ("spawn", Tag::Ints(vec![0])),
                ("DataVersion", Tag::Int(1)),
            ]),
        )]));
        for length in 0..bytes.len() {
            assert!(is_bad(&gzip(&bytes[..length])), "cut to {length}");
        }

        // More than is read, packed and unpacked.
        assert!(is_bad(&gzip(&vec![0; 16 * 1024 * 1024 + 1])));
        let mut padded = whole.clone();
        padded.resize(16 * 1024 * 1024 + 1, 0);
        assert!(is_bad(&padded));

        // Lengths that say more than there is, or less than nothing.
        for id in [7, 11, 12] {
            for length in [i32::MAX, -1] {
                assert!(is_bad(&gzip(&root_with(id, &length.to_be_bytes()))), "{id}");
            }
        }
        // A list of huge length, of items and of nothing, which takes no bytes.
        for item in [0, 1, 10] {
            let mut list = vec![item];
            list.extend(i32::MAX.to_be_bytes());
            assert!(is_bad(&gzip(&root_with(9, &list))), "list of {item}");
        }
        assert!(is_bad(&gzip(&root_with(13, &[0; 8]))), "no such tag");
        assert!(is_bad(&gzip(&[3, 0, 0, 0, 0, 0, 1])), "no compound");
    }

    /// `depth` compounds in one another, the root among them, `Data` the first in
    /// it.
    fn nested(depth: usize) -> Vec<u8> {
        let mut bytes = vec![10, 0, 0, 10, 0, 4];
        bytes.extend(b"Data");
        for _ in 2..depth {
            bytes.extend([10, 0, 0]);
        }
        bytes.extend(std::iter::repeat_n(0, depth));
        bytes
    }

    #[test]
    fn what_nests_deeper_than_64_is_an_error() {
        assert_eq!(read(&gzip(&nested(64))).unwrap(), None);
        assert!(is_bad(&gzip(&nested(65))));
        assert!(is_bad(&gzip(&nested(1_000_000))));
        // Lists in lists count too.
        let mut lists = Vec::new();
        for _ in 0..1_000_000 {
            lists.extend([9, 0, 0, 0, 1]);
        }
        assert!(is_bad(&gzip(&root_with(9, &lists))));
    }

    #[test]
    fn a_file_that_is_not_that_of_a_world_is_an_error() {
        let file = |data: Vec<(&'static str, Tag)>| {
            gzip(&nbt(&Tag::Compound(vec![("Data", Tag::Compound(data))])))
        };
        assert!(is_bad(&gzip(&nbt(&Tag::Compound(Vec::new())))), "no Data");
        assert!(is_bad(&gzip(&nbt(&Tag::Compound(vec![(
            "Data",
            Tag::Int(1)
        )])))));
        assert!(is_bad(&file(vec![("DataVersion", Tag::Int(1))])));
        let version = Tag::Compound(vec![("Name", Tag::Text("1.20.1"))]);
        assert!(is_bad(&file(vec![("Version", version)])));
        let nameless = Tag::Compound(Vec::new());
        assert!(is_bad(&file(vec![
            ("DataVersion", Tag::Int(1)),
            ("Version", nameless),
        ])));
    }

    #[test]
    fn a_name_there_twice_or_no_text_makes_the_file_broken() {
        let file = |root: Vec<(&'static str, Tag)>| gzip(&nbt(&Tag::Compound(root)));
        let version = |entries| ("Version", Tag::Compound(entries));
        let name = || ("Name", Tag::Text("26.4.1"));
        let number = || ("DataVersion", Tag::Int(1));
        let data = |entries| ("Data", Tag::Compound(entries));
        let whole = || data(vec![number(), version(vec![name()])]);
        assert!(is_bad(&file(vec![whole(), data(Vec::new())])), "Data");
        let twice = [
            vec![number(), number(), version(vec![name()])],
            vec![number(), version(vec![name()]), version(vec![name()])],
            vec![number(), version(vec![name(), name()])],
            vec![number(), version(vec![("Name", Tag::Int(1)), name()])],
        ];
        for entries in twice {
            assert!(is_bad(&file(vec![data(entries)])));
        }
    }

    #[test]
    fn a_folder_in_the_place_of_a_level_file_is_a_broken_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("level.dat");
        fs::create_dir(&path).unwrap();
        let got = level_version(&path);
        assert!(matches!(got, Err(Error::BadLevelFile(_))), "{got:?}");
    }

    #[test]
    fn a_level_file_that_is_not_there_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let got = level_version(&dir.path().join("level.dat"));
        assert!(matches!(got, Err(Error::Io { .. })), "{got:?}");
    }
}
