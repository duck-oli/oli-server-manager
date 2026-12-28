//! Which ports of a server friends from outside need: that of the game, those
//! the settings of a few add-ons name, and those the user added.

use std::io::Read;
use std::net::Ipv4Addr;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry, MIB_IF_ROW2,
    MIB_IPFORWARD_ROW2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::AF_INET;

use crate::config::{Document, Format, Properties, Value};
use crate::files::handles::is_link;
use crate::files::open_plain;
use crate::reach::{Kept, PortKey, Proto};

/// The port Minecraft takes where none is set.
const GAME_PORT: u16 = 25565;
/// The largest settings file that is read. Those of the add-ons are a few KB.
const MAX_FILE: u64 = 1 << 20;

/// What a port is used by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum What {
    Server,
    VoiceChat,
    PlasmoVoice,
    Geyser,
    BlueMap,
    Dynmap,
    /// One the user added.
    Own,
}

/// A port of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub what: What,
    pub name: String,
    pub number: u16,
    pub proto: Proto,
    /// Whether it is one of those to open.
    pub open: bool,
}

/// How an add-on writes its port.
#[derive(Clone, Copy)]
enum Written {
    /// Under this key of a `.properties` file.
    Property(&'static str),
    Yaml(&'static [&'static str]),
    Toml(&'static [&'static str]),
    /// The `port:` line, which is all that is read of a HOCON file.
    PortLine,
}

struct AddOn {
    what: What,
    name: &'static str,
    proto: Proto,
    /// What it takes where its settings give no port: `None` for the number of
    /// the server.
    usual: Option<u16>,
    written: Written,
    /// Where its settings can be, below the server folder: as a mod, and as a
    /// plugin. The first that is there counts.
    files: &'static [&'static str],
}

/// The forms of the files are those of the projects' sources:
/// henkelmax/simple-voice-chat `ServerConfig.java`, plasmoapp/plasmo-voice
/// `VoiceServerConfig.java`, GeyserMC/Geyser `GeyserConfig.java`,
/// BlueMap-Minecraft/BlueMap `webserver.conf`, and webbukkit/dynmap
/// `configuration.txt`, whose mods keep it in `dynmap` of the server folder.
const ADD_ONS: &[AddOn] = &[
    AddOn {
        what: What::VoiceChat,
        name: "Simple Voice Chat",
        proto: Proto::Udp,
        usual: Some(24454),
        written: Written::Property("port"),
        files: &[
            "config/voicechat/voicechat-server.properties",
            "plugins/voicechat/voicechat-server.properties",
        ],
    },
    AddOn {
        what: What::PlasmoVoice,
        name: "Plasmo Voice",
        proto: Proto::Udp,
        usual: None,
        written: Written::Toml(&["host", "port"]),
        files: &[
            "config/plasmovoice/config.toml",
            "plugins/PlasmoVoice/config.toml",
        ],
    },
    AddOn {
        what: What::Geyser,
        name: "Geyser",
        proto: Proto::Udp,
        usual: Some(19132),
        written: Written::Yaml(&["bedrock", "port"]),
        files: &[
            "config/Geyser-Fabric/config.yml",
            "config/Geyser-NeoForge/config.yml",
            "plugins/Geyser-Spigot/config.yml",
        ],
    },
    AddOn {
        what: What::BlueMap,
        name: "BlueMap",
        proto: Proto::Tcp,
        usual: Some(8100),
        written: Written::PortLine,
        files: &[
            "config/bluemap/webserver.conf",
            "plugins/BlueMap/webserver.conf",
        ],
    },
    AddOn {
        what: What::Dynmap,
        name: "Dynmap",
        proto: Proto::Tcp,
        usual: Some(8123),
        written: Written::Yaml(&["webserver-port"]),
        files: &[
            "dynmap/configuration.txt",
            "plugins/dynmap/configuration.txt",
        ],
    },
];

/// The ports of the server in `server_dir`: that of the game first, then those
/// of the add-ons whose settings are there, then the user's own. Reads the disk,
/// so the thread that draws must not call it.
pub fn ports(server_dir: &Path, kept: &Kept) -> Vec<Port> {
    let port = |what: What, name: &str, number: u16, proto: Proto| {
        let key = PortKey { number, proto };
        // Anyone who knows the address can look at a web map.
        let on_request = matches!(what, What::BlueMap | What::Dynmap);
        // Without the port of the game nobody joins.
        let open = what == What::Server
            || !kept.closed.contains(&key) && (!on_request || kept.opened.contains(&key));
        Port {
            what,
            name: name.to_string(),
            number,
            proto,
            open,
        }
    };
    let server = read(server_dir, "server.properties")
        .and_then(|bytes| Written::Property("server-port").number(&bytes))
        .and_then(usable)
        .unwrap_or(GAME_PORT);
    let mut found = vec![port(What::Server, "마인크래프트", server, Proto::Tcp)];
    for add_on in ADD_ONS {
        let Some(bytes) = add_on.files.iter().find_map(|at| read(server_dir, at)) else {
            continue;
        };
        let number = match add_on.written.number(&bytes) {
            // How Simple Voice Chat says the number of the server.
            Some(-1) if add_on.what == What::VoiceChat => server,
            written => written.and_then(usable).or(add_on.usual).unwrap_or(server),
        };
        found.push(port(add_on.what, add_on.name, number, add_on.proto));
    }
    let own = kept.extra.iter();
    found.extend(own.map(|own| port(What::Own, &own.name, own.number, own.proto)));
    found
}

fn usable(number: i64) -> Option<u16> {
    u16::try_from(number).ok().filter(|&number| number > 0)
}

impl Written {
    /// The number the file has where the port is written.
    fn number(self, bytes: &[u8]) -> Option<i64> {
        let text = || std::str::from_utf8(bytes).ok();
        let (format, path) = match self {
            // Read as the game and the mods read it, also if it is no UTF-8.
            Written::Property(key) => return Properties::parse(bytes).get(key)?.parse().ok(),
            Written::PortLine => return port_line(text()?),
            Written::Yaml(path) => (Format::Yaml, path),
            Written::Toml(path) => (Format::Toml, path),
        };
        let entries = Document::parse(format, text()?).ok()?.entries();
        let entry = entries.iter().rfind(|entry| entry.path.iter().eq(path))?;
        match &entry.value {
            Value::Int(number) => Some(*number),
            Value::Text(text) => text.parse().ok(),
            _ => None,
        }
    }
}

/// The number of the last `port:` line.
fn port_line(text: &str) -> Option<i64> {
    let lines = text.trim_start_matches('\u{FEFF}').lines();
    let value = lines
        .rev()
        .find_map(|line| line.trim_start().strip_prefix("port:"))?;
    // Without a comment behind it.
    let value = value.split('#').next()?.split("//").next()?;
    value.trim().trim_matches('"').parse().ok()
}

/// What is in the file at `at`, with `/` between the names, below the server
/// folder: `None` if there is none, and nothing if it cannot be read. A link, or
/// what is behind one, is none: it is not the server's own.
fn read(server_dir: &Path, at: &str) -> Option<Vec<u8>> {
    // While this is kept, no folder on the way can be exchanged.
    let place = crate::files::reach(server_dir, at).ok()?;
    place
        .is_file()
        .then(|| contents(place.path()).unwrap_or_default())
}

fn contents(path: &Path) -> Option<Vec<u8>> {
    let file = open_plain(path).ok()?;
    // Exchanged for a link since it was looked at.
    if is_link(&file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE).then_some(bytes)
}

/// The name of the first of the `others`, the running servers, that uses the same
/// number for the same protocol.
pub fn taken(port: &Port, others: &[(String, Vec<Port>)]) -> Option<String> {
    let same = |other: &Port| (other.number, other.proto) == (port.number, port.proto);
    let (name, _) = others.iter().find(|(_, ports)| ports.iter().any(same))?;
    Some(name.clone())
}

/// The router that the connection in use goes through: its page is where ports
/// are opened. `None` without one. Asks Windows, which can take a moment. No
/// packet is sent, and the address is not to be written to the log.
pub fn gateway() -> Option<Ipv4Addr> {
    choose(&routes())
}

/// A route to everywhere.
#[derive(Debug, Clone, Copy)]
struct Route {
    /// Through a card or radio of the PC, not a VPN or a virtual switch.
    hardware: bool,
    /// The lower, the better.
    metric: u64,
    hop: Ipv4Addr,
}

/// A card of the PC before a VPN or a virtual switch, as for the address of the
/// PC that friends at home use, then the route Windows itself would take first.
/// Only an address of the home can be that of a router there.
fn choose(routes: &[Route]) -> Option<Ipv4Addr> {
    routes
        .iter()
        .filter(|route| route.hop.is_private())
        .min_by_key(|route| (!route.hardware, route.metric))
        .map(|route| route.hop)
}

/// The IPv4 routes to everywhere of the interfaces that are up.
fn routes() -> Vec<Route> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = ptr::null_mut();
    // SAFETY: Windows makes the table, which is freed below.
    if unsafe { GetIpForwardTable2(AF_INET, &mut table) } != 0 {
        return Vec::new();
    }
    // SAFETY: the table has as many rows as it says.
    let rows = unsafe {
        std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
            (*table).NumEntries as usize,
        )
    };
    let routes = rows
        .iter()
        .filter(|row| row.DestinationPrefix.PrefixLength == 0)
        .filter_map(route)
        .collect();
    // SAFETY: made by Windows above and not used after this.
    unsafe { FreeMibTable(table.cast()) };
    routes
}

/// What Windows knows of an IPv4 route and its interface, if that is up.
fn route(row: &MIB_IPFORWARD_ROW2) -> Option<Route> {
    let mut card = MIB_IF_ROW2 {
        InterfaceIndex: row.InterfaceIndex,
        ..Default::default()
    };
    // SAFETY: `card` is what Windows fills, and says which one.
    if unsafe { GetIfEntry2(&mut card) } != 0 || card.OperStatus != IfOperStatusUp {
        return None;
    }
    let mut of_ip = MIB_IPINTERFACE_ROW {
        Family: AF_INET,
        InterfaceIndex: row.InterfaceIndex,
        ..Default::default()
    };
    // SAFETY: as above.
    let known = unsafe { GetIpInterfaceEntry(&mut of_ip) } == 0;
    // SAFETY: only IPv4 was asked for. It is in the order of the wire.
    let hop = unsafe { row.NextHop.Ipv4.sin_addr.S_un.S_addr };
    Some(Route {
        // The first flag says whether it is a piece of hardware.
        hardware: card.InterfaceAndOperStatusFlags._bitfield & 1 != 0,
        metric: u64::from(row.Metric) + u64::from(if known { of_ip.Metric } else { 0 }),
        hop: hop.to_ne_bytes().into(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::reach::OwnPort;

    // The files are cut down to what matters of what the projects write. See
    // `ADD_ONS` for where each form is from.

    const VOICE_CHAT: &str = "\u{FEFF}# Simple Voice Chat server config\r\n\
        # The port number to use for the voice chat communication.\r\n\
        port=24500\r\n\
        bind_address=\r\n\
        voice_host=\r\n";
    const PLASMO: &str = "[host]\n\
        # UDP port for the voice server\n\
        # 0 = same port as Minecraft server\n\
        ip = \"0.0.0.0\"\n\
        port = 60606\n\
        \n\
        [host.public]\n\
        ip = \"127.0.0.1\"\n\
        port = 30000\n";
    const GEYSER: &str = "# Geyser configuration\r\n\
        bedrock:\r\n  \
          # The port that Geyser will listen on for incoming Bedrock connections.\r\n  \
          port: 19133\r\n\
        java:\r\n  \
          auth-type: online\r\n";
    const BLUEMAP: &str = "##  Webserver-Config  ##\n\
        enabled: true\n\
        webroot: \"bluemap/web\"\n\
        \n\
        # The port that the webserver listens to.\n\
        # Default is 8100\n\
        port: 8101 # changed\n\
        \n\
        log: {\n  file: \"bluemap/logs/webserver.log\"\n  append: false\n}\n";
    const DYNMAP: &str = "# The TCP-port the webserver will listen on.\n\
        webserver-port: 8124\n\
        max-sessions: 30\n\
        disable-webserver: false\n";

    fn server() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn put(dir: &Path, at: &str, content: impl AsRef<[u8]>) {
        let file = dir.join(at);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }

    fn found(dir: &Path, kept: &Kept) -> Vec<(What, u16, Proto, bool)> {
        ports(dir, kept)
            .into_iter()
            .map(|port| (port.what, port.number, port.proto, port.open))
            .collect()
    }

    /// The ports but that of the server.
    fn added(dir: &Path) -> Vec<(What, u16, Proto)> {
        let found = ports(dir, &Kept::default());
        assert_eq!(found[0].what, What::Server);
        found[1..]
            .iter()
            .map(|port| (port.what, port.number, port.proto))
            .collect()
    }

    fn key(number: u16, proto: Proto) -> PortKey {
        PortKey { number, proto }
    }

    #[test]
    fn a_folder_without_settings_has_the_port_of_the_game_only() {
        let dir = server();
        let only = |number| vec![(What::Server, number, Proto::Tcp, true)];
        assert_eq!(found(dir.path(), &Kept::default()), only(25565));
        assert_eq!(
            found(&dir.path().join("gone"), &Kept::default()),
            only(25565)
        );

        put(
            dir.path(),
            "server.properties",
            "\u{FEFF}motd=x\r\nserver-port=25570\r\n",
        );
        assert_eq!(found(dir.path(), &Kept::default()), only(25570));
        for bad in ["0", "-1", "70000", "abc", ""] {
            put(
                dir.path(),
                "server.properties",
                format!("server-port={bad}\n"),
            );
            assert_eq!(found(dir.path(), &Kept::default()), only(25565), "{bad}");
        }
    }

    #[test]
    fn each_plugin_is_read_from_its_own_file() {
        let dir = server();
        let at = dir.path();
        put(
            at,
            "plugins/voicechat/voicechat-server.properties",
            VOICE_CHAT,
        );
        put(at, "plugins/PlasmoVoice/config.toml", PLASMO);
        put(at, "plugins/Geyser-Spigot/config.yml", GEYSER);
        put(at, "plugins/BlueMap/webserver.conf", BLUEMAP);
        put(at, "plugins/dynmap/configuration.txt", DYNMAP);
        assert_eq!(
            added(at),
            [
                (What::VoiceChat, 24500, Proto::Udp),
                (What::PlasmoVoice, 60606, Proto::Udp),
                (What::Geyser, 19133, Proto::Udp),
                (What::BlueMap, 8101, Proto::Tcp),
                (What::Dynmap, 8124, Proto::Tcp),
            ]
        );
        let names: Vec<String> = ports(at, &Kept::default())
            .into_iter()
            .map(|port| port.name)
            .collect();
        assert_eq!(
            names,
            [
                "마인크래프트",
                "Simple Voice Chat",
                "Plasmo Voice",
                "Geyser",
                "BlueMap",
                "Dynmap"
            ]
        );
    }

    #[test]
    fn the_mods_keep_their_files_elsewhere() {
        for (file, content, port) in [
            (
                "config/voicechat/voicechat-server.properties",
                VOICE_CHAT,
                (What::VoiceChat, 24500, Proto::Udp),
            ),
            (
                "config/plasmovoice/config.toml",
                PLASMO,
                (What::PlasmoVoice, 60606, Proto::Udp),
            ),
            (
                "config/Geyser-Fabric/config.yml",
                GEYSER,
                (What::Geyser, 19133, Proto::Udp),
            ),
            (
                "config/Geyser-NeoForge/config.yml",
                GEYSER,
                (What::Geyser, 19133, Proto::Udp),
            ),
            (
                "config/bluemap/webserver.conf",
                BLUEMAP,
                (What::BlueMap, 8101, Proto::Tcp),
            ),
            (
                "dynmap/configuration.txt",
                DYNMAP,
                (What::Dynmap, 8124, Proto::Tcp),
            ),
        ] {
            let dir = server();
            put(dir.path(), file, content);
            assert_eq!(added(dir.path()), [port], "{file}");
        }
    }

    #[test]
    fn a_voice_chat_that_says_so_uses_the_number_of_the_server() {
        let dir = server();
        let at = dir.path();
        put(at, "server.properties", "server-port=25570\n");
        put(
            at,
            "plugins/voicechat/voicechat-server.properties",
            "port=-1\n",
        );
        put(at, "plugins/PlasmoVoice/config.toml", "[host]\nport = 0\n");
        assert_eq!(
            added(at),
            [
                (What::VoiceChat, 25570, Proto::Udp),
                (What::PlasmoVoice, 25570, Proto::Udp),
            ]
        );
    }

    #[test]
    fn what_cannot_be_read_gives_the_usual_number() {
        let large = |line: &str| format!("{line}\n{}", "#\n".repeat(600_000)).into_bytes();
        let text = |text: &str| text.as_bytes().to_vec();
        let binary = vec![0, 159, 146, 150, 255, 0, 13, 10];
        let cases: [(&str, u16, Vec<Vec<u8>>); 5] = [
            (
                "plugins/voicechat/voicechat-server.properties",
                24454,
                vec![
                    text("port=0\n"),
                    text("port=-2\n"),
                    text("port=65536\n"),
                    text("port=voice\n"),
                    text("bind_address=\n"),
                    large("port=1000"),
                    binary.clone(),
                ],
            ),
            (
                "plugins/PlasmoVoice/config.toml",
                // Plasmo Voice itself starts at the number of the server.
                25565,
                vec![
                    text("[host]\nport = -1\n"),
                    text("[host]\nport = 70000\n"),
                    text("port = 1000\n"),
                    text("[host\nport = 1000\n"),
                    large("[host]\nport = 1000"),
                    binary.clone(),
                ],
            ),
            (
                "plugins/Geyser-Spigot/config.yml",
                19132,
                vec![
                    text("bedrock:\n  port: 0\n"),
                    text("bedrock:\n  port: auto\n"),
                    text("port: 1000\n"),
                    text("bedrock: [\n"),
                    large("bedrock:\n  port: 1000"),
                    binary.clone(),
                ],
            ),
            (
                "plugins/BlueMap/webserver.conf",
                8100,
                vec![
                    text("port: 0\n"),
                    text("port: ${port}\n"),
                    text("# port: 1000\nenabled: true\n"),
                    large("port: 1000"),
                    binary.clone(),
                ],
            ),
            (
                "plugins/dynmap/configuration.txt",
                8123,
                vec![
                    text("webserver-port: 0\n"),
                    text("#webserver-port: 1000\n"),
                    text("\twebserver-port: {\n"),
                    large("webserver-port: 1000"),
                    binary.clone(),
                ],
            ),
        ];
        for (file, usual, contents) in cases {
            for (index, content) in contents.into_iter().enumerate() {
                let dir = server();
                put(dir.path(), file, content);
                let numbers: Vec<u16> = added(dir.path()).iter().map(|port| port.1).collect();
                assert_eq!(numbers, [usual], "{file}, case {index}");
            }
        }
    }

    #[test]
    fn a_folder_or_a_link_in_place_of_a_file_is_no_file() {
        let dir = server();
        let at = dir.path().join("server");
        std::fs::create_dir_all(at.join("plugins/BlueMap/webserver.conf")).unwrap();
        assert_eq!(added(&at), []);

        // Settings outside the server folder are not this server's.
        let outside = dir.path().join("outside");
        put(&outside, "configuration.txt", DYNMAP);
        junction(&at.join("plugins/dynmap"), &outside);
        assert_eq!(added(&at), []);
    }

    fn junction(link: &Path, to: &Path) {
        // `mklink` takes a `/` for the start of an option.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(to)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_web_map_is_not_opened_until_the_user_says_so() {
        let dir = server();
        let at = dir.path();
        put(
            at,
            "plugins/voicechat/voicechat-server.properties",
            VOICE_CHAT,
        );
        put(at, "plugins/BlueMap/webserver.conf", BLUEMAP);
        put(at, "plugins/dynmap/configuration.txt", DYNMAP);
        let open =
            |kept: &Kept| -> Vec<bool> { found(at, kept).iter().map(|port| port.3).collect() };
        assert_eq!(open(&Kept::default()), [true, true, false, false]);

        let mut kept = Kept {
            opened: vec![key(8101, Proto::Tcp)],
            closed: vec![key(24500, Proto::Udp)],
            ..Kept::default()
        };
        assert_eq!(open(&kept), [true, false, true, false]);
        // Closed counts over opened, and the port of the game is always opened.
        kept.closed = vec![key(8101, Proto::Tcp), key(25565, Proto::Tcp)];
        assert_eq!(open(&kept), [true, true, false, false]);
    }

    #[test]
    fn the_ports_the_user_added_follow() {
        let dir = server();
        put(dir.path(), "plugins/BlueMap/webserver.conf", BLUEMAP);
        let own = |name: &str, number, proto| OwnPort {
            name: name.to_string(),
            number,
            proto,
        };
        let kept = Kept {
            extra: vec![
                own("원격", 25575, Proto::Tcp),
                own("지도", 9000, Proto::Udp),
            ],
            closed: vec![key(9000, Proto::Udp)],
            ..Kept::default()
        };
        assert_eq!(
            found(dir.path(), &kept)[2..],
            [
                (What::Own, 25575, Proto::Tcp, true),
                (What::Own, 9000, Proto::Udp, false),
            ]
        );
        assert_eq!(ports(dir.path(), &kept)[2].name, "원격");
    }

    #[test]
    fn a_number_is_taken_for_the_same_protocol_only() {
        let port = |number, proto, open| Port {
            what: What::Own,
            name: String::new(),
            number,
            proto,
            open,
        };
        let others = [
            ("first".to_string(), vec![port(25565, Proto::Tcp, true)]),
            (
                "second".to_string(),
                vec![port(24454, Proto::Udp, true), port(8100, Proto::Tcp, false)],
            ),
        ];
        let by = |number, proto| taken(&port(number, proto, true), &others);
        assert_eq!(by(25565, Proto::Tcp).as_deref(), Some("first"));
        assert_eq!(by(25565, Proto::Udp), None);
        assert_eq!(by(24454, Proto::Udp).as_deref(), Some("second"));
        assert_eq!(by(24454, Proto::Tcp), None);
        // A port that is not opened to the outside is listened on all the same.
        assert_eq!(by(8100, Proto::Tcp).as_deref(), Some("second"));
        assert_eq!(by(8101, Proto::Tcp), None);
    }

    #[test]
    fn the_router_of_a_card_of_the_pc_comes_first() {
        let route = |hardware, metric, hop: [u8; 4]| Route {
            hardware,
            metric,
            hop: hop.into(),
        };
        let vpn = route(false, 1, [10, 8, 0, 1]);
        let wired = route(true, 25, [192, 168, 0, 1]);
        let wireless = route(true, 50, [192, 168, 1, 1]);
        assert_eq!(choose(&[vpn, wireless, wired]), Some(wired.hop));
        assert_eq!(choose(&[vpn]), Some(vpn.hop));
        // A route without a router, and one straight to the internet provider,
        // have no page to open.
        let direct = route(true, 1, [0, 0, 0, 0]);
        let public = route(true, 1, [93, 184, 216, 34]);
        assert_eq!(choose(&[direct, public]), None);
        assert_eq!(choose(&[direct, public, wireless]), Some(wireless.hop));
        assert_eq!(choose(&[]), None);
    }

    #[test]
    fn windows_tells_the_gateway_or_nothing() {
        // The address itself is not to be printed.
        assert!(gateway().is_none_or(|address| address.is_private()));
    }
}
