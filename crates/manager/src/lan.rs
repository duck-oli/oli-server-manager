//! The address of this PC in the local network.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ptr,
};

use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry,
            GetUnicastIpAddressTable, MIB_IF_ROW2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW,
            MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, IpDadStatePreferred, SOCKADDR_INET},
};

use crate::backend::NoAddress;

/// An interface that is up and that the default route leaves through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Interface {
    /// A card or radio of the PC, not a VPN or a virtual switch.
    hardware: bool,
    /// Of the route and the interface together. The lower, the better.
    metric: u64,
    address: Ipv4Addr,
}

/// A card of the PC before a VPN or a virtual switch, then the route Windows
/// itself would take first.
fn choose(interfaces: &[Interface]) -> Option<Ipv4Addr> {
    interfaces
        .iter()
        .filter(|at| {
            let ip = at.address;
            !(ip.is_loopback() || ip.is_unspecified() || ip.is_link_local())
        })
        .min_by_key(|at| (!at.hardware, at.metric))
        .map(|at| at.address)
}

/// The address of this PC at home, or `None` without a network. Asks Windows.
pub(crate) fn lan_ip() -> Option<Ipv4Addr> {
    choose(&interfaces())
}

/// `192.168.0.12:25565`, or `None` without a network. No packet is sent to find
/// it. Asks Windows, which can take a moment.
pub fn lan_address(port: u16) -> Option<String> {
    choose(&interfaces()).map(|address| format!("{address}:{port}"))
}

/// Where friends join a server that was told to listen at `ip` and `port`.
/// `None` for a name whose address is not known. Asks Windows.
pub(crate) fn join_address(port: u16, ip: Option<IpAddr>) -> Result<String, NoAddress> {
    joined(port, ip, choose(&interfaces()), &own_addresses())
}

/// As [`join_address`], with what Windows said: `lan` is the address of this PC
/// for a server that listens on every one, `own` are all it has.
fn joined(
    port: u16,
    ip: Option<IpAddr>,
    lan: Option<Ipv4Addr>,
    own: &[IpAddr],
) -> Result<String, NoAddress> {
    let ip = ip.ok_or(NoAddress::Name)?.to_canonical();
    let ip = if ip.is_unspecified() {
        lan.ok_or(NoAddress::NoNetwork)?.into()
    } else if ip.is_loopback() {
        return Err(NoAddress::OnlyThisPc);
    } else if is_of_one_link(ip) {
        // Who is elsewhere cannot use it, and its scope means something on this
        // PC only.
        return Err(NoAddress::OnlyThisLink);
    } else if own.contains(&ip) {
        ip
    } else {
        return Err(NoAddress::NotThisPc);
    };
    Ok(SocketAddr::new(ip, port).to_string())
}

/// `fe80::/10` or `169.254.0.0/16`.
fn is_of_one_link(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    }
}

/// Every address this PC has, of both kinds.
fn own_addresses() -> Vec<IpAddr> {
    let mut own = Vec::new();
    for_each_address(AF_UNSPEC, |row| {
        // SAFETY: the family says which member it is.
        unsafe {
            match row.Address.si_family {
                AF_INET => own.push(ipv4(&row.Address).into()),
                AF_INET6 => {
                    let bytes = row.Address.Ipv6.sin6_addr.u.Byte;
                    own.push(Ipv6Addr::from(bytes).into());
                }
                _ => {}
            }
        }
    });
    own
}

/// What Windows knows of the interfaces the default route leaves through.
fn interfaces() -> Vec<Interface> {
    let routes = default_routes();
    let addresses = addresses();
    routes
        .into_iter()
        .filter_map(|(index, route_metric)| {
            let address = *addresses.get(&index)?;
            let mut card = MIB_IF_ROW2 {
                InterfaceIndex: index,
                ..Default::default()
            };
            // SAFETY: `card` is what Windows fills, and says which one.
            if unsafe { GetIfEntry2(&mut card) } != 0 || card.OperStatus != IfOperStatusUp {
                return None;
            }
            let mut of_ip = MIB_IPINTERFACE_ROW {
                Family: AF_INET,
                InterfaceIndex: index,
                ..Default::default()
            };
            // SAFETY: as above.
            let known = unsafe { GetIpInterfaceEntry(&mut of_ip) } == 0;
            Some(Interface {
                // The first flag says whether it is a piece of hardware.
                hardware: card.InterfaceAndOperStatusFlags._bitfield & 1 != 0,
                metric: u64::from(route_metric) + u64::from(if known { of_ip.Metric } else { 0 }),
                address,
            })
        })
        .collect()
}

/// The interface and the metric of every IPv4 route to everywhere.
fn default_routes() -> Vec<(u32, u32)> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = ptr::null_mut();
    // SAFETY: Windows makes the table, which is freed below.
    if unsafe { GetIpForwardTable2(AF_INET, &mut table) } != 0 {
        return Vec::new();
    }
    // SAFETY: the table has as many rows as it says.
    let routes = unsafe {
        let rows = std::slice::from_raw_parts(
            (&raw const (*table).Table)
                .cast::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2>(),
            (*table).NumEntries as usize,
        );
        rows.iter()
            .filter(|row| row.DestinationPrefix.PrefixLength == 0)
            .map(|row| (row.InterfaceIndex, row.Metric))
            .collect()
    };
    // SAFETY: made by Windows above and not used after this.
    unsafe { FreeMibTable(table.cast()) };
    routes
}

/// An IPv4 address of each interface that has one to send from.
fn addresses() -> HashMap<u32, Ipv4Addr> {
    let mut addresses = HashMap::new();
    for_each_address(AF_INET, |row| {
        if row.DadState == IpDadStatePreferred && !row.SkipAsSource {
            addresses.entry(row.InterfaceIndex).or_insert_with(|| {
                // SAFETY: only IPv4 was asked for.
                unsafe { ipv4(&row.Address) }
            });
        }
    });
    addresses
}

/// Calls `each` with what Windows knows of every address of the PC of `family`.
fn for_each_address(family: u16, each: impl FnMut(&MIB_UNICASTIPADDRESS_ROW)) {
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = ptr::null_mut();
    // SAFETY: Windows makes the table, which is freed below.
    if unsafe { GetUnicastIpAddressTable(family, &mut table) } != 0 {
        return;
    }
    // SAFETY: the table has as many rows as it says.
    let rows = unsafe {
        std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        )
    };
    rows.iter().for_each(each);
    // SAFETY: made by Windows above and not used after this.
    unsafe { FreeMibTable(table.cast()) };
}

/// # Safety
/// `address` has to be one of IPv4.
unsafe fn ipv4(address: &SOCKADDR_INET) -> Ipv4Addr {
    // SAFETY: the caller says which member it is. It is in the order of the wire.
    let bytes = unsafe { address.Ipv4.sin_addr.S_un.S_addr };
    bytes.to_ne_bytes().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hardware: bool, metric: u64, address: [u8; 4]) -> Interface {
        Interface {
            hardware,
            metric,
            address: address.into(),
        }
    }

    fn chosen(interfaces: &[Interface]) -> Option<String> {
        choose(interfaces).map(|address| address.to_string())
    }

    #[test]
    fn a_real_interface_wins_over_a_vpn_or_a_virtual_switch() {
        let vpn = at(false, 1, [10, 8, 0, 2]);
        let wired = at(true, 25, [192, 168, 0, 12]);
        let wireless = at(true, 50, [192, 168, 0, 13]);
        assert_eq!(
            chosen(&[vpn, wireless, wired]).as_deref(),
            Some("192.168.0.12")
        );
        // Without a real one the best of the others is what there is, as with a
        // PC whose card is part of a virtual switch.
        let switch = at(false, 5, [192, 168, 0, 12]);
        assert_eq!(chosen(&[switch, vpn]).as_deref(), Some("10.8.0.2"));
        assert_eq!(chosen(&[switch]).as_deref(), Some("192.168.0.12"));
    }

    #[test]
    fn an_address_no_one_can_reach_is_no_address() {
        for address in [[127, 0, 0, 1], [0, 0, 0, 0], [169, 254, 3, 4]] {
            assert_eq!(chosen(&[at(true, 1, address)]), None, "{address:?}");
        }
        assert_eq!(chosen(&[]), None);
    }

    #[test]
    fn friends_get_an_address_the_server_listens_on() {
        let lan = Some(Ipv4Addr::new(192, 168, 0, 12));
        let own: [IpAddr; 6] = [
            "127.0.0.1",
            "192.168.0.12",
            "10.8.0.2",
            "fd00::5",
            "fe80::1",
            "169.254.3.4",
        ]
        .map(|ip| ip.parse().unwrap());
        let of = |ip: Option<&str>| {
            let ip = ip.map(|ip| ip.parse().unwrap());
            joined(25570, ip, lan, &own)
        };
        let at = |address: &str| Ok(address.to_string());
        // Every address.
        assert_eq!(of(Some("0.0.0.0")), at("192.168.0.12:25570"));
        assert_eq!(of(Some("::")), at("192.168.0.12:25570"));
        // One of this PC, also one that is not the first choice.
        assert_eq!(of(Some("10.8.0.2")), at("10.8.0.2:25570"));
        assert_eq!(of(Some("fd00::5")), at("[fd00::5]:25570"));
        assert_eq!(of(Some("::ffff:10.8.0.2")), at("10.8.0.2:25570"));
        // Only this PC.
        assert_eq!(of(Some("127.0.0.1")), Err(NoAddress::OnlyThisPc));
        assert_eq!(of(Some("127.0.0.2")), Err(NoAddress::OnlyThisPc));
        assert_eq!(of(Some("::1")), Err(NoAddress::OnlyThisPc));
        // One that counts on one link only, on this PC or not.
        for ip in ["fe80::1", "169.254.3.4", "::ffff:169.254.3.4"] {
            assert_eq!(of(Some(ip)), Err(NoAddress::OnlyThisLink), "{ip}");
        }
        // One this PC does not have, and a name.
        assert_eq!(of(Some("192.168.0.99")), Err(NoAddress::NotThisPc));
        assert_eq!(of(None), Err(NoAddress::Name));
        // Without a network there is none to give for every address.
        let every = Some("0.0.0.0".parse().unwrap());
        assert_eq!(joined(1, every, None, &own), Err(NoAddress::NoNetwork));
    }

    #[test]
    fn windows_tells_the_addresses_of_the_pc() {
        // Loopback is always there.
        assert!(own_addresses().contains(&IpAddr::from(Ipv4Addr::LOCALHOST)));
    }

    #[test]
    fn windows_is_asked_without_a_packet() {
        // Whatever this PC has: nothing, or an address another one could use.
        if let Some(address) = lan_address(25565) {
            let (ip, port) = address.rsplit_once(':').unwrap();
            let ip: Ipv4Addr = ip.parse().unwrap();
            assert!(!ip.is_loopback() && !ip.is_unspecified(), "{address}");
            assert_eq!(port, "25565");
        }
    }
}
