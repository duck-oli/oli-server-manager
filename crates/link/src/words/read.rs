//! Reading what a stranger sends. The words are read straight into shapes of
//! their own: a list is given up once it is longer than it may be, and a word of
//! a newer version leaves out only what says it. What is not known is passed over
//! without being kept and without a call for each level of it, so it may nest as
//! deeply as the frame lets it.

use std::fmt;
use std::marker::PhantomData;

use serde::de::value::{Error as WordError, StringDeserializer};
use serde::de::{DeserializeOwned, IgnoredAny, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, de};

use super::{
    Ask, Error, File, Kind, Loader, LoaderKind, MAX_FILES, MAX_FRAME, MAX_MEMORY_MB, MAX_OPTIONS,
    MAX_PORTS, MAX_SERVERS, MIN_MEMORY_MB, Modpack, Pack, Place, Port, Proto, Result, ServerCard,
    Source, State, Told, VERSION, hex, outdated, unturned,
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
        // Before the rest, whose shape a newer version may have changed.
        let Version { version } = parsed(body)?;
        if let Some(who) = outdated(version, VERSION) {
            return Err(Error::Outdated { who });
        }
        let wire: WireTold = parsed(body)?;
        let mut left_out = 0;
        let mut servers = Vec::new();
        for card in wire.servers.0 {
            servers.extend(card.card(&mut left_out));
        }
        let mut told = Told {
            version,
            servers,
            left_out,
        };
        for card in &mut told.servers {
            card.name = unturned(&card.name);
        }
        told.check()?;
        Ok(told)
    }
}

impl Pack {
    pub fn read(body: &[u8]) -> Result<Pack> {
        let wire: WirePack = parsed(body)?;
        let mut pack = Pack {
            list: wire.list,
            memory_mb: wire.memory_mb.clamp(MIN_MEMORY_MB, MAX_MEMORY_MB),
            // Counted as they were read, and sieved only now.
            jvm: jvm::allowed(&wire.jvm.0),
            modpack: None,
            files: Vec::new(),
            left_out: 0,
            left_out_needed: false,
        };
        if let Some(wire) = wire.modpack {
            match wire.modpack()? {
                Some(modpack) => pack.modpack = Some(modpack),
                None => pack.leave_out(true),
            }
        }
        for wire in wire.files.0 {
            let must = wire.must;
            match wire.file()? {
                Some(file) => pack.files.push(file),
                None => pack.leave_out(must),
            }
        }
        pack.check()?;
        // Only after they passed the rest: one that names a way out of its folder
        // is no short name to be left out.
        let all = std::mem::take(&mut pack.files);
        for file in all {
            if is_short_name(&file.name) {
                pack.leave_out(file.must);
            } else {
                pack.files.push(file);
            }
        }
        Ok(pack)
    }

    fn leave_out(&mut self, needed: bool) {
        self.left_out += 1;
        self.left_out_needed |= needed;
    }
}

impl Ask {
    pub fn read(body: &[u8]) -> Result<Ask> {
        let wire: WireAsk = parsed(body)?;
        let part = Error::Bad("a question without its parts");
        let id = wire.id.ok_or(part);
        let port = wire.port.ok_or(part);
        let ask = match wire.ask.as_str() {
            "servers" => Ask::Servers,
            "watch" => Ask::Watch,
            "pack" => Ask::Pack { id: id? },
            "bytes" => Ask::Bytes {
                sha512: wire.sha512.ok_or(part)?.0,
                from: wire.from.ok_or(part)?,
            },
            "game" => Ask::Game {
                id: id?,
                port: port?,
            },
            "udp" => Ask::Udp {
                id: id?,
                port: port?,
            },
            _ => return Err(Error::Bad("a question that is not known")),
        };
        ask.check()?;
        Ok(ask)
    }
}

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    if body.len() > MAX_FRAME {
        return Err(Error::TooLong);
    }
    serde_json::from_slice(body).map_err(|error| {
        // What serde says of it may quote it, so it is not passed on.
        if error.to_string().starts_with(TOO_MANY) {
            Error::Bad(TOO_MANY)
        } else {
            Error::Bad("not the words")
        }
    })
}

#[derive(Deserialize)]
struct WireTold {
    servers: Bounded<WireCard, MAX_SERVERS>,
}

#[derive(Deserialize)]
struct WireCard {
    id: String,
    name: String,
    kind: Word<Kind>,
    game: String,
    loader: Option<WireLoader>,
    state: Word<State>,
    online: u32,
    address: Option<String>,
    ports: Bounded<WirePort, MAX_PORTS>,
    list: u64,
}

#[derive(Deserialize)]
struct WireLoader {
    kind: Word<LoaderKind>,
    version: Option<String>,
}

#[derive(Deserialize)]
struct WirePort {
    number: u16,
    proto: Word<Proto>,
}

impl WireCard {
    /// `None` for one whose kind this program does not know.
    fn card(self, left_out: &mut usize) -> Option<ServerCard> {
        let loader = match self.loader {
            None => Some(None),
            Some(WireLoader { kind, version }) => match kind {
                Word::Known(kind) => Some(Some(Loader { kind, version })),
                Word::New => None,
            },
        };
        let (Word::Known(kind), Some(loader)) = (self.kind, loader) else {
            *left_out += 1;
            return None;
        };
        let mut ports = Vec::new();
        for port in self.ports.0 {
            match port.proto {
                Word::Known(proto) => ports.push(Port {
                    number: port.number,
                    proto,
                }),
                Word::New => *left_out += 1,
            }
        }
        Some(ServerCard {
            id: self.id,
            name: self.name,
            kind,
            game: self.game,
            loader,
            state: match self.state {
                Word::Known(state) => state,
                Word::New => State::Off,
            },
            online: self.online,
            address: self.address,
            ports,
            list: self.list,
        })
    }
}

#[derive(Deserialize)]
struct WirePack {
    list: u64,
    memory_mb: u32,
    jvm: Bounded<String, MAX_OPTIONS>,
    modpack: Option<WireModpack>,
    files: Bounded<WireFile, MAX_FILES>,
}

#[derive(Deserialize)]
struct WireModpack {
    title: String,
    number: Option<String>,
    size: u64,
    #[serde(deserialize_with = "hex::deserialize")]
    sha512: [u8; 64],
    from: WireSource,
}

impl WireModpack {
    /// `None` for one from where this program does not know.
    fn modpack(self) -> Result<Option<Modpack>> {
        let Some(from) = self.from.source()? else {
            return Ok(None);
        };
        Ok(Some(Modpack {
            title: unturned(&self.title),
            number: self.number.as_deref().map(unturned),
            size: self.size,
            sha512: self.sha512,
            from,
        }))
    }
}

#[derive(Deserialize)]
struct WireFile {
    place: Word<Place>,
    name: String,
    title: String,
    number: Option<String>,
    size: u64,
    #[serde(deserialize_with = "hex::deserialize")]
    sha512: [u8; 64],
    must: bool,
    from: WireSource,
}

impl WireFile {
    /// `None` for one of a place, or from where, this program does not know.
    fn file(self) -> Result<Option<File>> {
        let Word::Known(place) = self.place else {
            return Ok(None);
        };
        let Some(from) = self.from.source()? else {
            return Ok(None);
        };
        Ok(Some(File {
            place,
            name: self.name,
            title: unturned(&self.title),
            number: self.number.as_deref().map(unturned),
            size: self.size,
            sha512: self.sha512,
            must: self.must,
            from,
        }))
    }
}

/// A `Source` with all the parts any of them has. Those of a kind that is new
/// may be of any shape.
#[derive(Deserialize)]
struct WireSource {
    at: String,
    url: Option<Text>,
    project: Option<Text>,
    version: Option<Text>,
    page: Option<Text>,
}

impl WireSource {
    fn source(self) -> Result<Option<Source>> {
        let text = |part: Option<Text>| {
            part.and_then(|part| part.0)
                .ok_or(Error::Bad("a source without its parts"))
        };
        Ok(Some(match self.at.as_str() {
            "modrinth" => Source::Modrinth {
                url: text(self.url)?,
                project: text(self.project)?,
                version: text(self.version)?,
            },
            "host" => Source::Host,
            "web" => Source::Web {
                page: text(self.page)?,
            },
            _ => return Ok(None),
        }))
    }
}

#[derive(Deserialize)]
struct WireAsk {
    ask: String,
    id: Option<String>,
    sha512: Option<Hash>,
    from: Option<u64>,
    port: Option<u16>,
}

#[derive(Deserialize)]
struct Hash(#[serde(deserialize_with = "hex::deserialize")] [u8; 64]);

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

/// A text, or `None` for anything else, which is passed over.
struct Text(Option<String>);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Anything;

        impl<'de> Visitor<'de> for Anything {
            type Value = Text;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Text, E> {
                Ok(Text(Some(text.to_string())))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Text, E> {
                Ok(Text(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Text, E> {
                Ok(Text(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Text, E> {
                Ok(Text(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Text, E> {
                Ok(Text(None))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Text, E> {
                Ok(Text(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Text, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Text(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Text, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Text(None))
            }
        }

        deserializer.deserialize_any(Anything)
    }
}
