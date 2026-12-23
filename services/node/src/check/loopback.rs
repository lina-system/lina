//! Loopback ports of one macOS command check. macOS has no network namespace and `sandbox-exec` filters a loopback
//! address by its port alone, so the node picks ports nothing on the host listens on, keeps the host off them for as
//! long as the check runs, and the profile allows those ports only.

use std::io;
use std::net::{Ipv6Addr, SocketAddr};

use tokio::net::TcpSocket;

/// The listeners a check can have open at once. Each one costs the node a descriptor.
const PORTS: usize = 16;

/// Holds each port with a socket on the wildcard address of both families that never listens.
///
/// The bind sets no `SO_REUSEADDR`, so it fails on a port anything on the host already has. Once held, XNU
/// (`in_pcbbind`, `in6_pcbbind`) gives the port to no other user, to no wildcard listener and to nobody who asks for
/// port zero. The check itself binds a loopback address on it with `SO_REUSEADDR`, which XNU allows beside a wildcard
/// socket of the same user. A connection to a held port without a listener is refused.
pub(super) struct Lease(Vec<(u16, TcpSocket)>);

impl Lease {
    pub(super) fn new() -> io::Result<Self> {
        let mut held = Vec::with_capacity(PORTS);
        for _ in 0..PORTS * 64 {
            let mut bytes = [0; 2];
            getrandom::fill(&mut bytes).map_err(io::Error::other)?;
            // 32768 to 49151: above most registered services, below the ports macOS assigns by itself.
            let port = 0x8000 | (u16::from_ne_bytes(bytes) & 0x3fff);
            let socket = TcpSocket::new_v6()?;
            match socket.bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
                Ok(()) => held.push((port, socket)),
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e),
            }
            if held.len() == PORTS {
                return Ok(Self(held));
            }
        }
        Err(io::ErrorKind::AddrInUse.into())
    }

    pub(super) fn ports(&self) -> Vec<u16> {
        self.0.iter().map(|(port, _)| *port).collect()
    }
}

#[cfg(target_os = "macos")]
pub(super) use shim::Loopback;

#[cfg(target_os = "macos")]
mod shim {
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;

    use super::Lease;
    use crate::check::Temp;

    /// Built from `loopback.c` by `build.rs`.
    const LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/loopback.dylib"));

    /// The leased ports and the library that hands them out to a program asking for port zero. Only the profile
    /// confines the check: a program that starts without the library is refused the ports it did not lease.
    pub(in crate::check) struct Loopback {
        lease: Lease,
        // Apart from the command's own temp folder, so the command cannot change the library.
        folder: Temp,
    }

    impl Loopback {
        pub(in crate::check) fn new() -> Result<Self, &'static str> {
            let lease = Lease::new().map_err(|_| "the node could not reserve loopback ports")?;
            let folder = Temp::new()?;
            fs::write(folder.0.join("loopback.dylib"), LIBRARY)
                .map_err(|_| "the node could not write the loopback library")?;
            Ok(Self { lease, folder })
        }

        pub(in crate::check) fn ports(&self) -> Vec<u16> {
            self.lease.ports()
        }

        pub(in crate::check) fn folder(&self) -> &Path {
            &self.folder.0
        }

        pub(in crate::check) fn variables(&self) -> [OsString; 2] {
            let ports: Vec<_> = self.ports().iter().map(u16::to_string).collect();
            let mut library = OsString::from("DYLD_INSERT_LIBRARIES=");
            library.push(self.folder.0.join("loopback.dylib"));
            [
                format!("LINA_LOOPBACK_PORTS={}", ports.join(",")).into(),
                library,
            ]
        }
    }
}
