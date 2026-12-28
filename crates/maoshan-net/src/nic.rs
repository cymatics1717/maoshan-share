//! Network-interface enumeration: every non-loopback NIC address is used
//! for Zenoh listen endpoints and advertised in the device announce, so
//! discovery works on machines with multiple interfaces (Wi-Fi + Ethernet
//! + VPN, ...).

use std::collections::BTreeSet;
use std::net::IpAddr;

pub fn local_addresses() -> Vec<IpAddr> {
    let mut set = BTreeSet::new();
    for addr in raw_local_addresses() {
        if addr.is_loopback() || addr.is_unspecified() || addr.is_multicast() {
            continue;
        }
        // Link-local addresses (IPv4 169.254.0.0/16, IPv6 fe80::/10)
        // need a zone id / are not routable peers; skip them so IPv4
        // and IPv6 are treated equally as usable global/site unicast.
        match addr {
            IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80 => continue,
            IpAddr::V4(v4) if v4.octets()[..2] == [169, 254] => continue,
            _ => {}
        }
        set.insert(addr);
    }
    set.into_iter().collect()
}

/// All unicast IPs of local adapters, unfiltered.
///
/// Non-Windows uses `pnet_datalink::interfaces()`. Windows must not:
/// pnet links `Packet.dll` (WinPcap/Npcap), which end users do not have
/// installed, so the exe would fail to even load there. Use the OS
/// `GetAdaptersAddresses` (iphlpapi, always present) instead.
#[cfg(not(any(windows, target_arch = "wasm32")))]
fn raw_local_addresses() -> Vec<IpAddr> {
    let mut out = Vec::new();
    for iface in pnet_datalink::interfaces() {
        for ip in iface.ips {
            out.push(match ip {
                ipnetwork::IpNetwork::V4(net) => IpAddr::V4(net.ip()),
                ipnetwork::IpNetwork::V6(net) => IpAddr::V6(net.ip()),
            });
        }
    }
    out
}

/// Browsers have no LAN interfaces to enumerate; discovery happens
/// over the WebSocket client connection to zenohd instead.
#[cfg(target_arch = "wasm32")]
fn raw_local_addresses() -> Vec<IpAddr> {
    Vec::new()
}

#[cfg(windows)]
fn raw_local_addresses() -> Vec<IpAddr> {
    use std::ffi::c_void;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::ptr;

    // Only the leading fields used for traversal are declared; the
    // buffer is OS-allocated and sized by GetAdaptersAddresses itself.
    // NOTE: `address` is a SOCKET_ADDRESS (pointer + length into the
    // same buffer), NOT an inline sockaddr. Reading it as inline
    // bytes yields the pointer's low bytes as the address family and
    // every address is silently dropped.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketAddress {
        sockaddr: *const u8,
        sockaddr_len: i32,
    }

    #[repr(C)]
    struct IpAdapterUnicastAddress {
        length: u32,
        flags: u32,
        next: *mut IpAdapterUnicastAddress,
        address: SocketAddress,
    }

    #[repr(C)]
    struct IpAdapterAddresses {
        length: u32,
        if_index: u32,
        next: *mut IpAdapterAddresses,
        adapter_name: *mut u8,
        first_unicast_address: *mut IpAdapterUnicastAddress,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetAdaptersAddresses(
            family: u32,
            flags: u32,
            reserved: *mut c_void,
            adapter_addresses: *mut IpAdapterAddresses,
            size_pointer: *mut u32,
        ) -> u32;
    }

    const AF_UNSPEC: u32 = 0;
    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 23;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_BUFFER_OVERFLOW: u32 = 111;

    let mut size: u32 = 15_000;
    for _ in 0..4 {
        // u64 words keep the buffer 8-byte aligned for the structs above.
        let mut buf = vec![0u64; (size as usize / 8) + 1];
        let mut ret_size = size;
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC,
                0,
                ptr::null_mut(),
                buf.as_mut_ptr() as *mut IpAdapterAddresses,
                &mut ret_size,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            size = ret_size;
            continue;
        }
        if rc != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut adapter = buf.as_ptr() as *const IpAdapterAddresses;
        while !adapter.is_null() {
            let mut unicast = unsafe { (*adapter).first_unicast_address };
            while !unicast.is_null() {
                let sa = unsafe { (*unicast).address };
                if !sa.sockaddr.is_null() && sa.sockaddr_len >= 2 {
                    // sockaddr: sin6_family/sin_family, then sin_port;
                    // v4 addr at offset 4, v6 addr at offset 8.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(sa.sockaddr, sa.sockaddr_len as usize)
                    };
                    match u16::from_ne_bytes([bytes[0], bytes[1]]) {
                        AF_INET if bytes.len() >= 8 => out.push(IpAddr::V4(Ipv4Addr::new(
                            bytes[4], bytes[5], bytes[6], bytes[7],
                        ))),
                        AF_INET6 if bytes.len() >= 24 => {
                            let mut octets = [0u8; 16];
                            octets.copy_from_slice(&bytes[8..24]);
                            out.push(IpAddr::V6(Ipv6Addr::from(octets)));
                        }
                        _ => {}
                    }
                }
                unicast = unsafe { (*unicast).next };
            }
            adapter = unsafe { (*adapter).next };
        }
        return out;
    }
    Vec::new()
}

/// "tcp://192.168.1.2:7447" -> "tcp/192.168.1.2:7447" (Zenoh locator form).
pub fn normalize_endpoint(ep: &str) -> String {
    let ep = ep.trim();
    match ep.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}/{rest}"),
        None => ep.to_string(),
    }
}

/// One listen locator for an IP (IPv6 bracketed, e.g. `tcp/[2409::1]:17447`).
pub fn endpoint_for(ip: &IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V6(v6) => format!("tcp/[{v6}]:{port}"),
        IpAddr::V4(v4) => format!("tcp/{v4}:{port}"),
    }
}

pub fn listen_endpoints(ips: &[IpAddr], port: u16) -> Vec<String> {
    if ips.is_empty() {
        return vec![format!("tcp/127.0.0.1:{port}"), format!("tcp/[::1]:{port}")];
    }
    ips.iter().map(|ip| endpoint_for(ip, port)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_endpoint("tcp://1.2.3.4:7447"), "tcp/1.2.3.4:7447");
        assert_eq!(normalize_endpoint("tcp/1.2.3.4:7447"), "tcp/1.2.3.4:7447");
    }

    #[test]
    fn enumerate_does_not_panic() {
        let _ = local_addresses();
    }

    #[test]
    fn endpoint_formatting_parity() {
        assert_eq!(
            endpoint_for(&"192.168.1.5".parse::<IpAddr>().unwrap(), 17447),
            "tcp/192.168.1.5:17447"
        );
        assert_eq!(
            endpoint_for(&"2409:8a00::1".parse::<IpAddr>().unwrap(), 17447),
            "tcp/[2409:8a00::1]:17447"
        );
        let eps = listen_endpoints(&["2409:8a00::1".parse::<IpAddr>().unwrap()], 17447);
        assert_eq!(eps, vec!["tcp/[2409:8a00::1]:17447".to_string()]);
    }
}
