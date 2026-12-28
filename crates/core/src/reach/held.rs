//! Who has a port a server opens, before it is started: another server of the
//! app that runs, or another program that listens there by the tables of
//! Windows. The port of the game over TCP is not looked at here: a start refuses
//! that one itself.

use std::collections::HashSet;
use std::net::IpAddr;

use crate::reach::{Port, Proto};
use crate::run::{listeners, program_name, udp_sockets};

/// A port of a server that something else has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub number: u16,
    pub proto: Proto,
    pub by: Holder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// Another server of the app that runs, by its name.
    Server(String),
    /// Another program, by the name of its file if Windows tells it.
    Program(Option<String>),
}

/// Another server that runs.
pub struct Other {
    pub name: String,
    pub ports: Vec<Port>,
    /// The address it listens at: `None` if that cannot be told.
    pub at: Option<IpAddr>,
}

/// Which of the `ports` of a server that is off something else has. `ports`
/// begins with the port of the game, and `at` is the address the server is told
/// to listen at, `None` if that cannot be told: then nothing is said, as of all
/// that cannot be read. Asks Windows, so the thread that draws must not call it.
pub fn held(ports: &[Port], at: Option<IpAddr>, others: &[Other]) -> Vec<Held> {
    let tcp = listeners().into_iter().map(|one| (Proto::Tcp, one));
    let udp = udp_sockets().into_iter().map(|one| (Proto::Udp, one));
    let bound: Vec<Bound> = tcp
        .chain(udp)
        .map(|(proto, (address, pid))| Bound {
            number: address.port(),
            proto,
            ip: address.ip(),
            pid,
        })
        .collect();
    held_by(ports, at, others, &bound, program_name)
}

/// What something on this PC listens at, and the process that does.
struct Bound {
    number: u16,
    proto: Proto,
    ip: IpAddr,
    pid: u32,
}

/// [`held`], with what Windows said.
fn held_by(
    ports: &[Port],
    at: Option<IpAddr>,
    others: &[Other],
    bound: &[Bound],
    name: impl Fn(u32) -> Option<String>,
) -> Vec<Held> {
    let Some(at) = at.map(|at| at.to_canonical()) else {
        return Vec::new();
    };
    // Another server listens with Java, which takes both families for every
    // address.
    let meets_server = |other: IpAddr| {
        let other = other.to_canonical();
        at.is_unspecified() || other.is_unspecified() || at == other
    };
    // Windows lists one that listens for both families for each of them, so one
    // that is listed as `::` only does not have IPv4.
    let meets = |other: IpAddr| {
        let other = other.to_canonical();
        let every = other.is_unspecified() && other.is_ipv4() == at.is_ipv4();
        at.is_unspecified() || at == other || every
    };
    let game = ports.first().map(|port| (port.number, Proto::Tcp));
    let mut seen = HashSet::new();
    ports
        .iter()
        .map(|port| (port.number, port.proto))
        .filter(|&key| game != Some(key) && seen.insert(key))
        .filter_map(|(number, proto)| {
            let server = others.iter().find(|other| {
                other.at.is_some_and(meets_server)
                    && other
                        .ports
                        .iter()
                        .any(|port| (port.number, port.proto) == (number, proto))
            });
            let by = match server {
                Some(server) => Holder::Server(server.name.clone()),
                None => {
                    let program = bound
                        .iter()
                        .find(|one| (one.number, one.proto) == (number, proto) && meets(one.ip))?;
                    Holder::Program(name(program.pid))
                }
            };
            Some(Held { number, proto, by })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, UdpSocket};

    use super::*;
    use crate::reach::What;

    const ANY: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const HOME: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 10));

    fn port(what: What, number: u16, proto: Proto) -> Port {
        Port {
            what,
            name: String::new(),
            number,
            proto,
            open: true,
        }
    }

    /// The game at 25565, with voice chat and a web map.
    fn mine() -> Vec<Port> {
        vec![
            port(What::Server, 25565, Proto::Tcp),
            port(What::VoiceChat, 24454, Proto::Udp),
            port(What::BlueMap, 8100, Proto::Tcp),
        ]
    }

    fn other(name: &str, at: Option<IpAddr>, ports: Vec<Port>) -> Other {
        Other {
            name: name.to_string(),
            ports,
            at,
        }
    }

    fn server(number: u16, proto: Proto, name: &str) -> Held {
        Held {
            number,
            proto,
            by: Holder::Server(name.to_string()),
        }
    }

    fn program(number: u16, proto: Proto, name: &str) -> Held {
        Held {
            number,
            proto,
            by: Holder::Program(Some(name.to_string())),
        }
    }

    /// What the tables of Windows would say, with the name of each program.
    fn found(
        ports: &[Port],
        at: Option<IpAddr>,
        others: &[Other],
        bound: &[(u16, Proto, IpAddr, &str)],
    ) -> Vec<Held> {
        let table: Vec<Bound> = bound
            .iter()
            .enumerate()
            .map(|(ix, &(number, proto, ip, _))| Bound {
                number,
                proto,
                ip,
                pid: ix as u32,
            })
            .collect();
        held_by(ports, at, others, &table, |pid| {
            let name = bound[pid as usize].3;
            (!name.is_empty()).then(|| name.to_string())
        })
    }

    #[test]
    fn a_port_another_server_or_program_has_is_told_of() {
        let others = [other(
            "야생 서버",
            ANY,
            vec![port(What::VoiceChat, 24454, Proto::Udp)],
        )];
        let bound = [(8100, Proto::Tcp, HERE, "map.exe")];
        assert_eq!(
            found(&mine(), ANY, &others, &bound),
            [
                server(24454, Proto::Udp, "야생 서버"),
                program(8100, Proto::Tcp, "map.exe"),
            ]
        );
        let unnamed = [(8100, Proto::Tcp, HERE, "")];
        let nameless = found(&mine(), ANY, &[], &unnamed);
        assert_eq!(nameless[0].by, Holder::Program(None));
    }

    #[test]
    fn the_port_of_the_game_over_tcp_is_left_to_the_start_itself() {
        let others = [other("야생 서버", ANY, mine())];
        let ports = vec![
            port(What::Server, 25565, Proto::Tcp),
            // A map told to use the number of the game.
            port(What::BlueMap, 25565, Proto::Tcp),
        ];
        let bound = [(25565, Proto::Tcp, HERE, "game.exe")];
        assert_eq!(found(&ports, ANY, &others, &bound), []);
        // Over UDP it is another port.
        let ports = vec![
            port(What::Server, 25565, Proto::Tcp),
            port(What::Geyser, 25565, Proto::Udp),
        ];
        let bound = [(25565, Proto::Udp, HERE, "voice.exe")];
        assert_eq!(
            found(&ports, ANY, &[], &bound),
            [program(25565, Proto::Udp, "voice.exe")]
        );
    }

    #[test]
    fn tcp_and_udp_are_told_apart() {
        let others = [other(
            "야생 서버",
            ANY,
            vec![port(What::Own, 24454, Proto::Tcp)],
        )];
        let bound = [(8100, Proto::Udp, HERE, "x.exe")];
        assert_eq!(found(&mine(), ANY, &others, &bound), []);
    }

    #[test]
    fn a_port_is_told_of_once_and_a_server_before_a_program() {
        let others = [
            other("첫째", ANY, vec![port(What::BlueMap, 8100, Proto::Tcp)]),
            other("둘째", ANY, vec![port(What::BlueMap, 8100, Proto::Tcp)]),
        ];
        // The Java of the first one listens there.
        let bound = [
            (8100, Proto::Tcp, HERE, "java.exe"),
            (8100, Proto::Tcp, HOME, "java.exe"),
        ];
        let mut ports = mine();
        ports.push(port(What::Own, 8100, Proto::Tcp));
        assert_eq!(
            found(&ports, ANY, &others, &bound),
            [server(8100, Proto::Tcp, "첫째")]
        );
    }

    #[test]
    fn addresses_that_do_not_overlap_are_no_conflict() {
        let listens = |ip: IpAddr| [(8100, Proto::Tcp, ip, "x.exe")];
        let taken = [program(8100, Proto::Tcp, "x.exe")];
        let any_v4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let any_v6 = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        let v6_here = IpAddr::V6(Ipv6Addr::LOCALHOST);
        // A server for every address shares its ports with no one.
        for ip in [HERE, HOME, any_v4, any_v6, v6_here] {
            assert_eq!(found(&mine(), ANY, &[], &listens(ip)), taken, "{ip}");
        }
        // One for a single address, with who listens there or everywhere.
        for ip in [HOME, any_v4] {
            assert_eq!(found(&mine(), Some(HOME), &[], &listens(ip)), taken, "{ip}");
        }
        for ip in [HERE, any_v6, v6_here] {
            assert_eq!(found(&mine(), Some(HOME), &[], &listens(ip)), [], "{ip}");
        }
        let others = |at| {
            [other(
                "야생 서버",
                at,
                vec![port(What::Own, 8100, Proto::Tcp)],
            )]
        };
        assert_eq!(found(&mine(), Some(HOME), &others(Some(HERE)), &[]), []);
        assert_eq!(found(&mine(), Some(HOME), &others(ANY), &[]).len(), 1);
        assert_eq!(found(&mine(), ANY, &others(Some(HERE)), &[]).len(), 1);
        // Where an address cannot be told, nothing is asked about.
        assert_eq!(found(&mine(), None, &others(ANY), &listens(HERE)), []);
        assert_eq!(found(&mine(), ANY, &others(None), &[]), []);
    }

    /// The ports of this PC that the test itself has, on this computer only.
    #[test]
    fn what_listens_on_this_pc_is_found_in_the_tables_of_windows() {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let six = UdpSocket::bind("[::1]:0").unwrap();
        let number = |at: std::io::Result<std::net::SocketAddr>| at.unwrap().port();
        let tcp_port = number(tcp.local_addr());
        let udp_port = number(udp.local_addr());
        let six_port = number(six.local_addr());
        let ports = vec![
            port(What::Server, 1, Proto::Tcp),
            port(What::Own, tcp_port, Proto::Tcp),
            port(What::VoiceChat, udp_port, Proto::Udp),
            port(What::Geyser, six_port, Proto::Udp),
        ];
        let found = held(&ports, ANY, &[]);
        let mine = std::env::current_exe().unwrap();
        let mine = mine.file_name().unwrap().to_string_lossy().into_owned();
        let by = |number, proto| program(number, proto, &mine);
        assert_eq!(
            found,
            [
                by(tcp_port, Proto::Tcp),
                by(udp_port, Proto::Udp),
                by(six_port, Proto::Udp),
            ]
        );
        // And no more once it is let go.
        drop((tcp, udp, six));
        assert_eq!(held(&ports, ANY, &[]), []);
    }
}
