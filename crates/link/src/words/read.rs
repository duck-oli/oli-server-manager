//! Reading what a stranger sends. An entry of a list, and whatever has a tag, is
//! first taken as the text it is, which takes nothing from the memory, and only
//! counted. Then its tag is read by itself: under one of a newer version nothing
//! else is looked at, under a known one only the parts of that one. What is
//! passed over may nest as deeply as the frame lets it, without a call for each
//! level.

use std::fmt;
use std::marker::PhantomData;

use serde::de::value::{Error as WordError, StringDeserializer};
use serde::de::{IntoDeserializer, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, de};
use serde_json::value::RawValue;

use super::{
    Ask, Error, File, Kind, Loader, LoaderKind, MAX_FILES, MAX_FRAME, MAX_MEMORY_MB, MAX_OPTIONS,
    MAX_PORTS, MAX_SERVERS, MIN_MEMORY_MB, Modpack, Pack, Place, Player, Port, Proto, Result,
    ServerCard, Source, State, Told, VERSION, hex, outdated, seen,
};
use crate::jvm;
use crate::names::is_short_name;

const TOO_MANY: &str = "too many";

impl Told {
    pub fn read(body: &[u8]) -> Result<Told> {
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        let body = text(body)?;
        // Before the rest, whose shape a newer version may have changed.
        let Version { version } = words(body)?;
        if let Some(who) = outdated(version, VERSION) {
            return Err(Error::Outdated { who });
        }
        let wire: WireTold = words(body)?;
        let mut left_out = 0;
        let mut servers = Vec::new();
        for raw in wire.servers.0 {
            servers.extend(card(raw, &mut left_out)?);
        }
        let mut told = Told {
            version,
            servers,
            left_out,
            sees: wire.sees,
        };
        for card in &mut told.servers {
            let name = seen(&card.name).or_else(|| seen(&card.id));
            card.name = name.unwrap_or_else(|| "서버".into());
        }
        told.check()?;
        Ok(told)
    }
}

impl Pack {
    pub fn read(body: &[u8]) -> Result<Pack> {
        let wire: WirePack = words(text(body)?)?;
        let mut options = Vec::new();
        for raw in wire.jvm.0 {
            options.push(words::<String>(raw.get())?);
        }
        let mut pack = Pack {
            list: wire.list,
            memory_mb: wire.memory_mb.clamp(MIN_MEMORY_MB, MAX_MEMORY_MB),
            // Counted as they were read, and sieved only now.
            jvm: jvm::allowed(&options),
            modpack: None,
            files: Vec::new(),
            // What the sender could not put on it.
            left_out: wire.left_out,
            left_out_needed: wire.left_out_needed,
            needed_out: match (wire.left_out_needed, wire.left_out) {
                (false, _) => 0,
                // Which one it was needs no telling.
                (true, 1) => 1,
                (true, all) => wire.needed_out.min(all),
            },
            unread_out: 0,
        };
        if let Some(raw) = wire.modpack {
            match modpack(raw)? {
                Some(modpack) => pack.modpack = Some(modpack),
                None => pack.leave_unread(true),
            }
        }
        for raw in wire.files.0 {
            match file(raw)? {
                Some(file) => pack.files.push(file),
                None => pack.leave_unread(needed(raw)),
            }
        }
        pack.check()?;
        // Only after they passed the rest: one that names a way out of its folder
        // is no short name to be left out.
        let all = std::mem::take(&mut pack.files);
        for file in all {
            if is_short_name(&file.name) {
                // Its sender would have left it out itself.
                let is_told = !pack.left_out_needed || pack.needed_out > 0;
                pack.leave_out(file.must);
                pack.needed_out += usize::from(file.must && is_told);
            } else {
                pack.files.push(file);
            }
        }
        Ok(pack)
    }

    /// Leaves out what this program does not know.
    fn leave_unread(&mut self, needed: bool) {
        self.leave_out(needed);
        self.unread_out += usize::from(needed);
    }

    fn leave_out(&mut self, needed: bool) {
        self.left_out = self.left_out.saturating_add(1);
        self.left_out_needed |= needed;
    }
}

impl Ask {
    pub fn read(body: &[u8]) -> Result<Ask> {
        #[derive(Deserialize)]
        struct Tag {
            ask: String,
        }
        #[derive(Deserialize)]
        struct Id {
            id: String,
        }
        #[derive(Deserialize)]
        struct Bytes {
            #[serde(deserialize_with = "hex::deserialize")]
            sha512: [u8; 64],
            from: u64,
        }
        #[derive(Deserialize)]
        struct Me {
            number: u64,
            name: Option<String>,
            id: Option<Number>,
        }
        #[derive(Deserialize)]
        struct Number(#[serde(deserialize_with = "hex::deserialize")] [u8; 16]);
        #[derive(Deserialize)]
        struct Seen {
            id: String,
            offer: u64,
        }
        #[derive(Deserialize)]
        struct IdAndPort {
            id: String,
            port: u16,
        }
        let raw: &RawValue = words(text(body)?)?;
        let Tag { ask } = entry(raw)?;
        let ask = match ask.as_str() {
            "servers" => Ask::Servers,
            "watch" => Ask::Watch,
            "pack" => Ask::Pack {
                id: entry::<Id>(raw)?.id,
            },
            "seen" => {
                let Seen { id, offer } = entry(raw)?;
                Ask::Seen { id, offer }
            }
            "bytes" => {
                let Bytes { sha512, from } = entry(raw)?;
                Ask::Bytes { sha512, from }
            }
            "game" => {
                let IdAndPort { id, port } = entry(raw)?;
                Ask::Game { id, port }
            }
            "udp" => {
                let IdAndPort { id, port } = entry(raw)?;
                Ask::Udp { id, port }
            }
            "me" => {
                let Me { number, name, id } = entry(raw)?;
                let who = match (name, id) {
                    (Some(name), Some(Number(id))) => Some(Player { name, id }),
                    (None, None) => None,
                    _ => return Err(Error::Bad("a name and a number of a player")),
                };
                Ask::Me { number, who }
            }
            _ => return Err(Error::Bad("a question that is not known")),
        };
        ask.check()?;
        Ok(ask)
    }
}

/// The body as text, all of which has to be UTF-8, also what is passed over.
fn text(body: &[u8]) -> Result<&str> {
    if body.len() > MAX_FRAME {
        return Err(Error::TooLong);
    }
    std::str::from_utf8(body).map_err(|_| Error::Bad("not the words"))
}

fn words<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T> {
    serde_json::from_str(text).map_err(|error| {
        // What serde says of it may quote it, so it is not passed on.
        if error.to_string().starts_with(TOO_MANY) {
            Error::Bad(TOO_MANY)
        } else {
            Error::Bad("not the words")
        }
    })
}

/// Some of the parts of an entry. It has to name them: serde would take a list
/// for them as well, in their order.
fn entry<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T> {
    if !raw.get().starts_with('{') {
        return Err(Error::Bad("not the words"));
    }
    words(raw.get())
}

#[derive(Deserialize)]
struct WireTold<'a> {
    #[serde(borrow)]
    servers: Bounded<&'a RawValue, MAX_SERVERS>,
    #[serde(default)]
    sees: bool,
}

/// `None` for one whose kind, or whose loader's, this program does not know.
fn card(raw: &RawValue, left_out: &mut usize) -> Result<Option<ServerCard>> {
    #[derive(Deserialize)]
    struct Tags<'a> {
        kind: Word<Kind>,
        #[serde(borrow)]
        loader: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct LoaderTag {
        kind: Word<LoaderKind>,
    }
    #[derive(Deserialize)]
    struct LoaderParts {
        version: Option<String>,
    }
    #[derive(Deserialize)]
    struct Parts<'a> {
        id: String,
        name: String,
        game: String,
        state: Word<State>,
        online: u32,
        address: Option<String>,
        #[serde(default)]
        forward: Option<String>,
        #[serde(borrow)]
        ports: Bounded<&'a RawValue, MAX_PORTS>,
        list: u64,
        // A manager of before says neither.
        #[serde(default)]
        let_in: Option<bool>,
        #[serde(default)]
        max: u32,
    }
    let tags: Tags = entry(raw)?;
    let Word::Known(kind) = tags.kind else {
        *left_out += 1;
        return Ok(None);
    };
    let loader = match tags.loader {
        None => None,
        Some(loader) => {
            let Word::Known(kind) = entry::<LoaderTag>(loader)?.kind else {
                *left_out += 1;
                return Ok(None);
            };
            let LoaderParts { version } = entry(loader)?;
            Some(Loader { kind, version })
        }
    };
    let parts: Parts = entry(raw)?;
    let mut ports = Vec::new();
    for raw in parts.ports.0 {
        ports.extend(port(raw, left_out)?);
    }
    Ok(Some(ServerCard {
        id: parts.id,
        name: parts.name,
        kind,
        game: parts.game,
        loader,
        state: match parts.state {
            Word::Known(state) => state,
            Word::New => State::Off,
        },
        online: parts.online,
        address: parts.address,
        forward: parts.forward,
        ports,
        list: parts.list,
        let_in: parts.let_in,
        max: parts.max,
    }))
}

/// `None` for one of a protocol this program does not know.
fn port(raw: &RawValue, left_out: &mut usize) -> Result<Option<Port>> {
    #[derive(Deserialize)]
    struct Tag {
        proto: Word<Proto>,
    }
    #[derive(Deserialize)]
    struct Parts {
        number: u16,
    }
    let Word::Known(proto) = entry::<Tag>(raw)?.proto else {
        *left_out += 1;
        return Ok(None);
    };
    let Parts { number } = entry(raw)?;
    Ok(Some(Port { number, proto }))
}

#[derive(Deserialize)]
struct WirePack<'a> {
    list: u64,
    memory_mb: u32,
    #[serde(borrow)]
    jvm: Bounded<&'a RawValue, MAX_OPTIONS>,
    #[serde(borrow)]
    modpack: Option<&'a RawValue>,
    #[serde(borrow)]
    files: Bounded<&'a RawValue, MAX_FILES>,
    #[serde(default)]
    left_out: usize,
    #[serde(default)]
    left_out_needed: bool,
    #[serde(default)]
    needed_out: usize,
}

/// Where an entry is from, to be looked at before the rest of it.
#[derive(Deserialize)]
struct Origin<'a> {
    #[serde(borrow)]
    from: &'a RawValue,
}

/// `None` for one from where this program does not know.
fn modpack(raw: &RawValue) -> Result<Option<Modpack>> {
    #[derive(Deserialize)]
    struct Parts {
        title: String,
        number: Option<String>,
        size: u64,
        #[serde(deserialize_with = "hex::deserialize")]
        sha512: [u8; 64],
        // A manager of before does not say it.
        #[serde(default)]
        must: bool,
    }
    let Some(from) = source(entry::<Origin>(raw)?.from)? else {
        return Ok(None);
    };
    let parts: Parts = entry(raw)?;
    Ok(Some(Modpack {
        title: seen(&parts.title).unwrap_or_default(),
        number: parts.number.as_deref().and_then(seen),
        size: parts.size,
        sha512: parts.sha512,
        must: parts.must,
        from,
    }))
}

/// `None` for one of a place, or from where, this program does not know.
fn file(raw: &RawValue) -> Result<Option<File>> {
    #[derive(Deserialize)]
    struct Tag {
        place: Word<Place>,
    }
    #[derive(Deserialize)]
    struct Parts {
        name: String,
        title: String,
        number: Option<String>,
        size: u64,
        #[serde(deserialize_with = "hex::deserialize")]
        sha512: [u8; 64],
        must: bool,
    }
    let Word::Known(place) = entry::<Tag>(raw)?.place else {
        return Ok(None);
    };
    let Some(from) = source(entry::<Origin>(raw)?.from)? else {
        return Ok(None);
    };
    let parts: Parts = entry(raw)?;
    Ok(Some(File {
        place,
        title: seen(&parts.title)
            .or_else(|| seen(&parts.name))
            .unwrap_or_else(|| "파일".into()),
        name: parts.name,
        number: parts.number.as_deref().and_then(seen),
        size: parts.size,
        sha512: parts.sha512,
        must: parts.must,
        from,
    }))
}

/// Whether a file that is left out is one the game may not be without. One that
/// does not say so in a way that can be read counts as one.
fn needed(raw: &RawValue) -> bool {
    #[derive(Deserialize)]
    struct Must {
        must: bool,
    }
    entry::<Must>(raw).map(|file| file.must).unwrap_or(true)
}

/// `None` for a kind of source that is new.
fn source(raw: &RawValue) -> Result<Option<Source>> {
    #[derive(Deserialize)]
    struct Tag {
        at: String,
    }
    #[derive(Deserialize)]
    struct Modrinth {
        url: String,
        project: String,
        version: String,
    }
    #[derive(Deserialize)]
    struct Web {
        page: String,
    }
    Ok(Some(match entry::<Tag>(raw)?.at.as_str() {
        "modrinth" => {
            let Modrinth {
                url,
                project,
                version,
            } = entry(raw)?;
            Source::Modrinth {
                url,
                project,
                version,
            }
        }
        "host" => Source::Host,
        "web" => Source::Web {
            page: entry::<Web>(raw)?.page,
        },
        _ => return Ok(None),
    }))
}

/// A list of at most `MOST`, given up at the next one.
struct Bounded<T, const MOST: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const MOST: usize> Deserialize<'de> for Bounded<T, MOST> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items<T, const MOST: usize>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>, const MOST: usize> Visitor<'de> for Items<T, MOST> {
            type Value = Bounded<T, MOST>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    if items.len() == MOST {
                        return Err(de::Error::custom(TOO_MANY));
                    }
                    items.push(item);
                }
                Ok(Bounded(items))
            }
        }

        deserializer.deserialize_seq(Items(PhantomData))
    }
}

/// One of the words of `T`, or one of a newer version. What is no word at all
/// is refused.
enum Word<T> {
    Known(T),
    New,
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Word<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let word = String::deserialize(deserializer)?;
        let word: StringDeserializer<WordError> = word.into_deserializer();
        Ok(T::deserialize(word).map_or(Word::New, Word::Known))
    }
}
