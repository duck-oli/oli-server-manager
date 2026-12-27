//! The address of this PC in the local network.

use std::{collections::HashMap, net::Ipv4Addr, ptr};

use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry,
            GetUnicastIpAddressTable, MIB_IF_ROW2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW,
            MIB_UNICASTIPADDRESS_TABLE,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{AF_INET, IpDadStatePreferred, SOCKADDR_INET},
};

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

/// `192.168.0.12:25565`, or `None` without a network. No packet is sent to find
/// it. Asks Windows, which can take a moment.
pub fn lan_address(port: u16) -> Option<String> {
    choose(&interfaces()).map(|address| format!("{address}:{port}"))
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
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = ptr::null_mut();
    // SAFETY: Windows makes the table, which is freed below.
    if unsafe { GetUnicastIpAddressTable(AF_INET, &mut table) } != 0 {
        return HashMap::new();
    }
    let mut addresses = HashMap::new();
    // SAFETY: the table has as many rows as it says.
    unsafe {
        let rows = std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        );
        for row in rows {
            if row.DadState == IpDadStatePreferred && !row.SkipAsSource {
                addresses
                    .entry(row.InterfaceIndex)
                    .or_insert_with(|| ipv4(&row.Address));
            }
        }
    }
    // SAFETY: made by Windows above and not used after this.
    unsafe { FreeMibTable(table.cast()) };
    addresses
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
