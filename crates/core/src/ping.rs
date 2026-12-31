//! Asking a running server who is there, the way the game's list of servers does.

use std::net::SocketAddr;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::run::is_name;
use crate::{Error, Result};

/// How long a server is given to answer.
pub(crate) const LIMIT: Duration = Duration::from_secs(3);
/// Longest answer that is read, in bytes. Icons and lists of mods can be long.
const MAX_ANSWER: usize = 1024 * 1024;
/// How many names of an answer are taken. A server gives 12 unless it was changed.
const MAX_NAMES: usize = 1000;
/// Most bytes a number is written in.
const MAX_VARINT: usize = 5;

/// Who is on a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Players {
    pub online: u32,
    pub max: u32,
    /// Those that are known, which can be fewer than are online.
    pub names: Vec<String>,
}

/// Asks the server at `address`, which has to be 1.7 or newer. An address that
/// stands for all of the PC cannot be asked.
///
/// What answers may be anything, so nothing it says is relied on.
pub async fn ping(address: SocketAddr) -> Result<Players> {
    let (status, _) = status_within(address, LIMIT).await?;
    players_of(&status)
}

/// `ping` that takes any answer of Minecraft. `None` in it if the answer does not
/// say who is there, which some servers leave out. With the connection it came by, which
/// is still open.
pub(crate) async fn answer(
    address: SocketAddr,
    limit: Duration,
) -> Result<(Option<Players>, TcpStream)> {
    let (status, stream) = status_within(address, limit).await?;
    Ok((players_of(&status).ok(), stream))
}

async fn status_within(address: SocketAddr, limit: Duration) -> Result<(Value, TcpStream)> {
    let asked = tokio::time::timeout(limit, ask(address)).await;
    let (packet, stream) = asked.map_err(|_| Error::Offline)??;
    Ok((read_status(&packet)?, stream))
}

/// Gives the packet the server answers with, without its length, and the connection.
async fn ask(address: SocketAddr) -> Result<(Vec<u8>, TcpStream)> {
    let offline = |_| Error::Offline;
    let mut stream = TcpStream::connect(address).await.map_err(offline)?;
    stream.write_all(&request(address)).await.map_err(offline)?;

    let mut length = Vec::new();
    let length = loop {
        length.push(stream.read_u8().await.map_err(offline)?);
        if let Some((length, _)) = varint(&length)? {
            break length;
        }
    };
    if length > MAX_ANSWER {
        return Err(bad("it is too long"));
    }
    // Memory is taken for what comes, not for what is said to come.
    let mut packet = Vec::new();
    let mut whole = (&mut stream).take(length as u64);
    whole.read_to_end(&mut packet).await.map_err(offline)?;
    if packet.len() < length {
        return Err(Error::Offline);
    }
    Ok((packet, stream))
}

/// Says that this wants to know how the server stands, and asks.
fn request(address: SocketAddr) -> Vec<u8> {
    let host = address.ip().to_string();
    // The number of the packet, and -1 for a version that is not told.
    let mut hello = vec![0, 0xff, 0xff, 0xff, 0xff, 0x0f];
    // The longest address has 45 letters, so each length fits into one byte.
    hello.push(host.len() as u8);
    hello.extend(host.as_bytes());
    hello.extend(address.port().to_be_bytes());
    hello.push(1);
    let mut request = vec![hello.len() as u8];
    request.extend(hello);
    request.extend([1, 0]);
    request
}

fn read_status(packet: &[u8]) -> Result<Value> {
    let number = |bytes| varint(bytes)?.ok_or_else(|| bad("it breaks off"));
    let (0, text) = number(packet)? else {
        return Err(bad("it is something else"));
    };
    let (length, text) = number(text)?;
    // What may follow the text is of no use here, and nothing depends on it.
    let json = text.get(..length).ok_or_else(|| bad("it breaks off"))?;
    let status: Value = serde_json::from_slice(json).map_err(|_| bad("it is no JSON"))?;
    if status.is_object() {
        Ok(status)
    } else {
        Err(bad("it is no status"))
    }
}

fn players_of(status: &Value) -> Result<Players> {
    let players = &status["players"];
    let count = |key: &str| {
        let count = players[key]
            .as_u64()
            .and_then(|count| count.try_into().ok());
        count.ok_or_else(|| bad("it does not say how many players there are"))
    };
    let mut names: Vec<String> = Vec::new();
    // Some servers write a text of their own there, or that a player is hidden.
    for player in players["sample"].as_array().into_iter().flatten() {
        if let Some(name) = player["name"].as_str()
            && is_name(name)
            && names.len() < MAX_NAMES
            && !names.iter().any(|other| other == name)
        {
            names.push(name.to_string());
        }
    }
    Ok(Players {
        online: count("online")?,
        max: count("max")?,
        names,
    })
}

/// The number `bytes` begin with, seven bits in each, and what follows. `None` if
/// it goes on after them.
fn varint(bytes: &[u8]) -> Result<Option<(usize, &[u8])>> {
    let mut number = 0u64;
    for (at, byte) in bytes.iter().enumerate().take(MAX_VARINT) {
        number |= u64::from(byte & 0x7f) << (7 * at);
        if byte & 0x80 == 0 {
            return Ok(Some((number as usize, &bytes[at + 1..])));
        }
    }
    if bytes.len() < MAX_VARINT {
        Ok(None)
    } else {
        Err(bad("a number in it does not end"))
    }
}

fn bad(reason: &str) -> Error {
    Error::BadAnswer {
        url: "the running server".to_string(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;
    use crate::Error;

    fn varint(mut value: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value > 0x7f {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    /// A packet with this number that holds `body`.
    fn packet(id: u8, body: &[u8]) -> Vec<u8> {
        [&varint(body.len() as u32 + 1), &[id][..], body].concat()
    }

    fn status(json: &str) -> Vec<u8> {
        packet(0, &[&varint(json.len() as u32), json.as_bytes()].concat())
    }

    /// Asks a server that answers with these bytes, and gives also what it was
    /// asked. With `open` it keeps the connection.
    async fn asked(answer: Vec<u8>, open: bool) -> (Result<Players>, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serve = async {
            let patience = Duration::from_secs(5);
            let accepted = tokio::time::timeout(patience, listener.accept()).await;
            let (mut stream, _) = accepted.unwrap().unwrap();
            // The first packet, then the request, which is always the same.
            let length = stream.read_u8().await.unwrap();
            let mut request = vec![0; usize::from(length) + 2];
            stream.read_exact(&mut request).await.unwrap();
            // It may have heard enough before the end.
            let _ = stream.write_all(&answer).await;
            (request, open.then_some(stream))
        };
        let limit = Duration::from_millis(if open { 300 } else { 30_000 });
        let (status, (request, _)) = tokio::join!(status_within(address, limit), serve);
        (status.and_then(|(status, _)| players_of(&status)), request)
    }

    #[tokio::test]
    async fn ping_reads_status() {
        let json = r#"{"players":{"max":20,"online":4,"sample":[{"name":"a"}]}}"#;
        let (players, request) = asked(status(json), false).await;
        let expected = Players {
            online: 4,
            max: 20,
            names: vec!["a".to_string()],
        };
        assert_eq!(players.unwrap(), expected);
        // Its number, the version, the address, the port and what follows.
        let (first, second) = request.split_at(request.len() - 2);
        assert!(first.starts_with(b"\x00\xff\xff\xff\xff\x0f\x09127.0.0.1"));
        assert_eq!(first.last(), Some(&1));
        assert_eq!(second, [1, 0]);
    }

    #[tokio::test]
    async fn a_name_that_is_none_is_left_out() {
        let json = r#"{"players":{"max":20,"online":4,"sample":[{"name":"Anonymous Player"},
            {"name":"<b>"},{"name":5},{},7,{"name":"c"},{"name":"c"},{"name":""}]}}"#;
        let (players, _) = asked(status(json), false).await;
        assert_eq!(players.unwrap().names, ["c"]);
        for sample in ["null", "7", "[]"] {
            let json = format!(r#"{{"players":{{"max":1,"online":0,"sample":{sample}}}}}"#);
            let (players, _) = asked(status(&json), false).await;
            assert_eq!(players.unwrap().names, [""; 0], "{sample}");
        }
    }

    #[tokio::test]
    async fn a_long_answer_is_read_up_to_the_limit() {
        let json = |length: usize| {
            let start = r#"{"players":{"max":20,"online":4},"favicon":""#;
            format!("{start}{}\"}}", "x".repeat(length - start.len() - 2))
        };
        // Beside the text there are its length and the number of the packet.
        let (players, _) = asked(status(&json(MAX_ANSWER - 4)), false).await;
        assert_eq!(players.unwrap().online, 4);
        let (players, _) = asked(status(&json(MAX_ANSWER)), false).await;
        assert!(
            matches!(players, Err(Error::BadAnswer { .. })),
            "{players:?}"
        );
    }

    #[tokio::test]
    async fn a_bad_answer_is_an_error() {
        let good = r#"{"players":{"max":20,"online":4}}"#;
        let wrong_text = |length: u32| packet(0, &[&varint(length), good.as_bytes()].concat());
        for (what, answer) in [
            ("a length below zero", varint(u32::MAX)),
            ("a length without end", vec![0xff; 9]),
            ("nothing in it", vec![0]),
            ("another packet", packet(1, &[])),
            ("no text", packet(0, &[])),
            ("a text longer than its packet", wrong_text(99)),
            ("a text shorter than its packet", wrong_text(3)),
            ("a text below zero", wrong_text(u32::MAX)),
            ("no UTF-8", packet(0, &[2, 0xff, 0xff])),
            ("no JSON", status("{")),
            ("too deep", status(&"[".repeat(100_000))),
            ("no players", status("{}")),
            ("no status", status("[]")),
            (
                "no numbers",
                status(r#"{"players":{"max":"a","online":4}}"#),
            ),
            ("too few", status(r#"{"players":{"max":1,"online":-1}}"#)),
            (
                "too many",
                status(r#"{"players":{"max":1,"online":4294967296}}"#),
            ),
        ] {
            let (players, _) = asked(answer, false).await;
            assert!(
                matches!(players, Err(Error::BadAnswer { .. })),
                "{what}: {players:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_answer_that_breaks_off_is_an_error() {
        let whole = status(r#"{"players":{"max":20,"online":4}}"#);
        for length in [0, 1, whole.len() - 1] {
            for open in [true, false] {
                let (players, _) = asked(whole[..length].to_vec(), open).await;
                assert!(
                    matches!(players, Err(Error::Offline)),
                    "{length} {open}: {players:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn no_one_there_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        assert!(matches!(ping(address).await, Err(Error::Offline)));
    }
}
