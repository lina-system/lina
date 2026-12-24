//! The networks the node is on itself (lina#1206). An address there can be a public one and still belong to the home:
//! the node's own, or a printer's global IPv6 address, which the router keeps from the outside but not from the node.

use std::io;
use std::mem::offset_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr;

use lina_core::nodes::outbound::carried_ipv4;

/// An address of the node and how many of its leading bits name the network it is on.
#[derive(Clone, Copy)]
pub(super) struct Network {
    at: IpAddr,
    bits: u32,
}

impl Network {
    pub(super) fn new(at: IpAddr, bits: u32) -> Self {
        let bits = match at {
            // A tunnel can state a network of every address. Only the node's own address is certain then.
            _ if bits == 0 => u32::MAX,
            // DHCPv6 gives a node one address (/128), and the link's /64 is only a route. Global unicast is 2000::/3.
            IpAddr::V6(ip) if ip.segments()[0] & 0xe000 == 0x2000 => bits.min(64),
            _ => bits,
        };
        Self { at, bits }
    }

    /// Whether the address is in this network, as it is written or by the IPv4 address it leads to.
    pub(super) fn holds(&self, ip: IpAddr) -> bool {
        self.contains(ip) || carried_ipv4(ip).is_some_and(|ip| self.contains(ip.into()))
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.at, ip) {
            (IpAddr::V4(at), IpAddr::V4(ip)) => {
                (at.to_bits() ^ ip.to_bits()).leading_zeros() >= self.bits.min(32)
            }
            (IpAddr::V6(at), IpAddr::V6(ip)) => {
                (at.to_bits() ^ ip.to_bits()).leading_zeros() >= self.bits.min(128)
            }
            _ => false,
        }
    }
}

/// The networks of every interface, read now: an address can change while a run goes on.
pub(super) fn networks() -> io::Result<Vec<Network>> {
    let mut list = ptr::null_mut();
    // SAFETY: getifaddrs writes one pointer to a list that lives until freeifaddrs below.
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut next = list;
    // SAFETY: each pointer is null or an entry of the list, which is not freed yet.
    while let Some(entry) = unsafe { next.as_ref() } {
        next = entry.ifa_next;
        if entry.ifa_addr.is_null() || entry.ifa_netmask.is_null() {
            continue;
        }
        // SAFETY: both pointers name a socket address of the family that `ifa_addr` states.
        found.extend(unsafe { network(entry.ifa_addr, entry.ifa_netmask) });
    }
    // SAFETY: the list came from getifaddrs and nothing refers to it any more.
    unsafe { libc::freeifaddrs(list) };
    Ok(found)
}

unsafe fn network(at: *const libc::sockaddr, mask: *const libc::sockaddr) -> Option<Network> {
    const V4: usize = offset_of!(libc::sockaddr_in, sin_addr);
    const V6: usize = offset_of!(libc::sockaddr_in6, sin6_addr);
    // SAFETY: the caller promises a socket address of the stated family behind both pointers.
    unsafe {
        match i32::from((*at).sa_family) {
            libc::AF_INET => {
                let mask = u32::from_be_bytes(bytes(mask, V4));
                Some(Network::new(
                    Ipv4Addr::from(bytes::<4>(at, V4)).into(),
                    mask.count_ones(),
                ))
            }
            libc::AF_INET6 => {
                let mask = u128::from_be_bytes(bytes(mask, V6));
                Some(Network::new(
                    Ipv6Addr::from(bytes::<16>(at, V6)).into(),
                    mask.count_ones(),
                ))
            }
            _ => None,
        }
    }
}

/// The address bytes inside a socket address. macOS may cut the zero bytes off the end of a netmask, so there the
/// length it states bounds the read.
unsafe fn bytes<const N: usize>(from: *const libc::sockaddr, offset: usize) -> [u8; N] {
    let mut out = [0; N];
    #[cfg(target_os = "macos")]
    // SAFETY: the caller promises a socket address behind `from`.
    let len = usize::from(unsafe { (*from).sa_len })
        .saturating_sub(offset)
        .min(N);
    #[cfg(not(target_os = "macos"))]
    let len = N;
    // SAFETY: `len` bytes from `offset` on are inside the socket address, and `out` holds N.
    unsafe { ptr::copy_nonoverlapping(from.cast::<u8>().add(offset), out.as_mut_ptr(), len) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_holds_its_own_addresses_and_no_others() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        for (at, bits, asked, held) in [
            ("2001:db8:1:2::5", 64, "2001:db8:1:2:ffff::1", true),
            ("2001:db8:1:2::5", 64, "2001:db8:1:3::1", false),
            ("2001:db8::5", 128, "2001:db8::6", true),
            ("2001:db8:1:2::5", 128, "2001:db8:1:2:ffff::1", true),
            ("2001:db8:1:2::5", 128, "2001:db8:1:3::1", false),
            ("2001:db8:1:2::5", 56, "2001:db8:1:3::1", true),
            ("::1", 128, "::ffff:93.184.215.14", false),
            ("203.0.113.9", 32, "203.0.113.10", false),
            ("203.0.113.9", 29, "203.0.113.14", true),
            ("203.0.113.9", 29, "203.0.113.16", false),
            ("203.0.113.9", 29, "::ffff:203.0.113.14", true),
            ("203.0.113.9", 32, "64:ff9b::cb00:7109", true),
            ("203.0.113.9", 32, "2002:cb00:7109::1", true),
            ("203.0.113.9", 32, "::ffff:0:cb00:7109", true),
            ("203.0.113.9", 32, "64:ff9b::cb00:710a", false),
            ("2002:cb00:7109:1::5", 64, "2002:cb00:7109:1::6", true),
            ("203.0.113.9", 0, "203.0.113.9", true),
            ("203.0.113.9", 0, "198.51.100.1", false),
            ("2001:db8::5", 0, "2001:db8::6", false),
            ("203.0.113.9", 24, "2001:db8::1", false),
        ] {
            assert_eq!(
                Network::new(ip(at), bits).holds(ip(asked)),
                held,
                "{at}/{bits} {asked}"
            );
        }
    }

    #[test]
    fn the_machine_names_its_loopback_network() {
        let found = networks().unwrap();
        let holds = |text: &str| found.iter().any(|n| n.holds(text.parse().unwrap()));
        assert!(holds("127.0.0.1") && holds("127.1.2.3"));
        assert!(!holds("128.0.0.1"));
    }
}
