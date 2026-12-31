//! Zenoh engine: peer discovery (liveliness + info query over all NICs,
//! optionally routed via zenohd), signed announce, ephemeral-X25519 +
//! ChaCha20-Poly1305 encrypted chunk transfer for file/folder/text/clipboard.
//!
//! Keyspace (v1, see `maoshan_core::protocol::keys`):
//! * `maoshan/v1/device/<id>/announce`            liveliness token
//! * `maoshan/v1/device/<id>/info`               queryable -> SignedDeviceInfo
//! * `maoshan/v1/transfer/<tid>/meta`            sender -> receiver (signed)
//! * `maoshan/v1/transfer/<tid>/hello`           receiver -> sender (ECDH hello / reject)
//! * `maoshan/v1/transfer/<tid>/chunk/<seq>`     encrypted chunks
//! * `maoshan/v1/transfer/<tid>/done|ack`        completion handshake

pub mod nic;

use maoshan_core::crypto::{
    decrypt_chunk, encrypt_chunk, sha256_hex, EphemeralKey, Identity, CHUNK_SIZE,
};
use maoshan_core::model::{
    AckNotice, ChatMessage, DeviceInfo, DoneNotice, HelloReply, NackNotice, ProgressNotice,
    ShareItem, ShareKind, SignedDeviceInfo, TransferMeta,
};
use maoshan_core::protocol::{
    collect_folder_files, keys, stage, unpack_folder_tar, FolderFile,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex};

// ---------------------------------------------------------------- config

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub device_id: String,
    pub device_name: String,
    /// Load-or-create identity from this seed file, or use `identity_seed`.
    pub identity_path: Option<PathBuf>,
    pub identity_seed: Option<[u8; 32]>,
    /// Optional zenohd router, e.g. "tcp://203.0.113.7:7447". None =
    /// zero-config LAN peer mesh (the out-of-the-box default); Some =
    /// client mode attached to that router.
    pub router_endpoint: Option<String>,
    /// Extra explicit connect endpoints (tests / direct invite links).
    pub connect_endpoints: Vec<String>,
    /// Explicit zenoh listen endpoints; empty = auto (one per NIC).
    pub listen_endpoints: Vec<String>,
    pub listen_port: u16,
    pub disable_multicast: bool,
    pub download_dir: PathBuf,
    /// Accept every incoming transfer without asking the user (tests).
    pub auto_accept: bool,
}

impl EngineConfig {
    pub fn new(device_name: impl Into<String>, download_dir: PathBuf) -> Self {
        EngineConfig {
            device_id: maoshan_core::new_device_id(),
            device_name: device_name.into(),
            identity_path: None,
            identity_seed: None,
            router_endpoint: None,
            connect_endpoints: vec![],
            listen_endpoints: vec![],
            listen_port: 17447,
            disable_multicast: false,
            download_dir,
            auto_accept: false,
        }
    }
}

// ------------------------------------------------------------- commands/events

#[derive(Debug)]
pub enum EngineCommand {
    SetAccepting(bool),
    RefreshDevices,
    /// Re-open the Zenoh session (e.g. after router settings change).
    Restart {
        router_endpoint: Option<String>,
    },
    Send {
        device_id: String,
        items: Vec<ShareItem>,
    },
    Respond {
        tid: String,
        accept: bool,
    },
    /// Manually cancel the in-flight transfer. `tid` is the transfer id
    /// when the UI knows it (from Progress/Incoming events); `inbound`
    /// selects receiving (true) vs sending (false) cancellation.
    Cancel {
        tid: Option<String>,
        inbound: bool,
    },
    /// Chat message: exactly one of `to` (private target device id) /
    /// `group` (group id) is set.
    SendChat {
        to: Option<String>,
        group: Option<String>,
        text: String,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Status(String),
    LocalDevice(DeviceInfo),
    Devices(Vec<DeviceInfo>),
    Incoming {
        tid: String,
        from_id: String,
        from_name: String,
        kind: ShareKind,
        display_name: String,
        total_bytes: u64,
    },
    Progress {
        tid: String,
        label: String,
        done_chunks: u32,
        total_chunks: u32,
        /// Payload bytes confirmed so far (sent, or received+buffered).
        done_bytes: u64,
        total_bytes: u64,
        /// Smoothed transfer rate in bytes/sec (0 = not yet measured).
        speed_bps: u64,
        /// Estimated seconds remaining at that rate (0 = unknown/done).
        eta_secs: u64,
    },
    Completed {
        tid: String,
        kind: ShareKind,
        saved_path: PathBuf,
        from_name: String,
        display_name: String,
        total_bytes: u64,
    },
    Sent {
        tid: String,
        kind: ShareKind,
        display_name: String,
        to_name: String,
        total_bytes: u64,
        source_path: PathBuf,
    },
    Failed {
        tid: Option<String>,
        message: String,
    },
    /// A chat message: either locally sent (echoed after publishing)
    /// or received from a peer (signature-verified).
    Chat(ChatMessage),
}

// ---------------------------------------------------------------- helpers

type DevicesMap = Arc<Mutex<HashMap<String, DeviceInfo>>>;

/// A peer that stops answering info queries is dropped from the roster
/// after this long, even if its liveliness Delete never arrives (peer
/// killed, link dropped, subscriber stream ended). The sweep runs
/// every 2s with a 2s reply timeout, so this allows a few missed
/// sweeps instead of expiring on the first slow reply.
const DEVICE_SEEN_TTL: Duration = Duration::from_secs(10);

/// Ids in `devices` whose last-seen stamp is missing or older than the
/// TTL relative to `now`.
fn stale_device_ids(
    devices: &HashMap<String, DeviceInfo>,
    last_seen: &HashMap<String, std::time::Instant>,
    now: std::time::Instant,
) -> Vec<String> {
    devices
        .keys()
        .filter(|id| match last_seen.get(*id) {
            Some(t) => now.duration_since(*t) > DEVICE_SEEN_TTL,
            None => true,
        })
        .cloned()
        .collect()
}

fn sorted_devices(map: &HashMap<String, DeviceInfo>) -> Vec<DeviceInfo> {
    let mut v: Vec<DeviceInfo> = map.values().cloned().collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

fn effective_listen_endpoints(config: &EngineConfig, ips: &[std::net::IpAddr]) -> Vec<String> {
    if !config.listen_endpoints.is_empty() {
        return config
            .listen_endpoints
            .iter()
            .map(|e| nic::normalize_endpoint(e))
            .collect();
    }
    nic::listen_endpoints(ips, config.listen_port)
}

/// Build the Zenoh session config implementing the "zero-configuration
/// mesh" (`开箱即用、零配置组网`) default:
///
/// * No router configured (the out-of-the-box case): `peer` mode with
///   multicast+gossip autoconnect — devices on the same LAN mesh with no
///   configuration at all, listening on every NIC.
/// * Router configured (settings / QR invite / `MAOSHAN_ROUTER`): `client`
///   mode to that zenohd. (Verified empirically: two *peers* attached to
///   the same router do not route to each other — south-of-router peers
///   are not interconnected — whereas clients of a router do.)
/// * `exit_on_failure=false` for both listen and connect: a busy listen
///   port (two instances on one machine) or a temporarily unreachable
///   router must not prevent the session from opening; Zenoh keeps
///   retrying the configured links in the background.
/// Parse an announced endpoint's host IP and port, accepting both the
/// bracketed IPv6 form (`tcp/[2409::1]:17447`) and the legacy unbracketed
/// form (`tcp/2409::1:17447`).
fn endpoint_host_ip(ep: &str) -> Option<(std::net::IpAddr, String)> {
    let rest = ep.trim_start_matches("tcp/").split('#').next()?;
    if let Some(inside) = rest.strip_prefix('[') {
        let (host, port) = inside.split_once(']')?;
        let ip: std::net::IpAddr = host.parse().ok()?;
        return Some((ip, port.trim_start_matches(':').to_string()));
    }
    let (host, port) = rest.rsplit_once(':')?;
    if port.parse::<u16>().is_err() {
        return None;
    }
    Some((host.parse().ok()?, port.to_string()))
}

fn usable_unicast(ip: &std::net::IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    if let std::net::IpAddr::V6(v6) = ip {
        if v6.segments()[0] & 0xffc0 == 0xfe80 {
            return false; // link-local needs a zone id
        }
    }
    if let std::net::IpAddr::V4(v4) = ip {
        if v4.octets()[..2] == [169, 254] {
            return false; // IPv4 link-local
        }
    }
    true
}

fn same_subnet(a: &std::net::IpAddr, b: &std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match (a, b) {
        (IpAddr::V4(x), IpAddr::V4(y)) => x.octets()[..3] == y.octets()[..3],
        (IpAddr::V6(x), IpAddr::V6(y)) => x.segments()[..4] == y.segments()[..4],
        _ => false,
    }
}

/// Pair local NICs with the peer's NICs on the same subnet (IPv4 /24 or
/// IPv6 /64) whose announced endpoint host matches that IP. Returns
/// (local_ip, normalized remote_endpoint) pairs, distinct on both sides.
fn lane_pairs(
    local_ips: &[std::net::IpAddr],
    remote: &DeviceInfo,
) -> Vec<(std::net::IpAddr, String)> {
    use std::collections::HashSet;
    use std::net::IpAddr;
    let mut pairs: Vec<(IpAddr, String)> = Vec::new();
    let mut used_local: HashSet<IpAddr> = HashSet::new();
    let mut used_remote: HashSet<IpAddr> = HashSet::new();
    for lip in local_ips {
        if !usable_unicast(lip) || used_local.contains(lip) {
            continue;
        }
        for (rip_s, ep) in remote.ips.iter().zip(remote.endpoints.iter()) {
            let Ok(rip) = rip_s.parse::<IpAddr>() else {
                continue;
            };
            if !usable_unicast(&rip) || used_remote.contains(&rip) || !same_subnet(lip, &rip) {
                continue;
            }
            // Endpoint host must be exactly this remote IP (guards against
            // loopback test endpoints paired with real NIC addresses).
            let Some((host_ip, port)) = endpoint_host_ip(ep) else {
                continue;
            };
            if host_ip != rip {
                continue;
            }
            used_local.insert(*lip);
            used_remote.insert(rip);
            pairs.push((*lip, nic::endpoint_for(&rip, port.parse().unwrap_or(17447))));
            break;
        }
    }
    pairs
}

/// Pick the IP to show for a discovered peer: an address this device can
/// actually reach the peer on, not merely the first entry of the peer's
/// announced address list. That list is sorted, so a Tailscale CGNAT
/// address or a Hyper-V/WSL/Docker virtual-adapter address frequently
/// wins and is unreachable from the LAN.
///
/// Preference order:
/// 1. a same-subnet lane pair (IPv4 /24 or IPv6 /64 with matching
///    endpoint host — the same pairing the transfer path uses),
///    preferring non-virtual ranges (not CGNAT, not 172.16.0.0/12 where
///    Hyper-V/WSL/Docker adapters live and coincidentally collide
///    between two Windows hosts);
/// 2. for router-attached peers, the router endpoint host (the address
///    this device can in fact use via that router);
/// 3. a global IPv6 (2000::/3) when we also have one (routed);
/// 4. the first usable, non-CGNAT IPv4;
/// 5. the first usable address of any kind;
/// 6. whatever the peer announced first (legacy fallback).
pub fn display_ip(local_ips: &[std::net::IpAddr], peer: &DeviceInfo) -> String {
    use std::net::IpAddr;
    let pairs = lane_pairs(local_ips, peer);
    let host_of = |ep: &str| endpoint_host_ip(ep).map(|(ip, _)| ip);
    let preferred = pairs.iter().find_map(|(_, ep)| {
        let ip = host_of(ep)?;
        let virtual_range = match &ip {
            IpAddr::V4(v4) => {
                is_cgnat(&ip) || (v4.octets()[0] == 172 && (16..=31).contains(&v4.octets()[1]))
            }
            IpAddr::V6(_) => false,
        };
        if virtual_range {
            None
        } else {
            Some(ip)
        }
    });
    if let Some(ip) = preferred {
        return ip.to_string();
    }
    if let Some((_, ep)) = pairs.first() {
        if let Some(ip) = host_of(ep) {
            return ip.to_string();
        }
    }
    if peer.via_router {
        if let Some(ep) = peer.endpoints.first() {
            if let Some(ip) = host_of(ep) {
                return ip.to_string();
            }
        }
    }
    let peer_ips: Vec<IpAddr> = peer.ips.iter().filter_map(|s| s.parse().ok()).collect();
    let local_has_global_v6 = local_ips
        .iter()
        .any(|ip| matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000));
    if local_has_global_v6 {
        if let Some(ip) = peer_ips
            .iter()
            .find(|ip| matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000))
        {
            return ip.to_string();
        }
    }
    if let Some(ip) = peer_ips
        .iter()
        .find(|ip| matches!(ip, IpAddr::V4(_)) && usable_unicast(ip) && !is_cgnat(ip))
    {
        return ip.to_string();
    }
    if let Some(ip) = peer_ips.iter().find(|ip| usable_unicast(ip)) {
        return ip.to_string();
    }
    peer.ips.first().cloned().unwrap_or_default()
}

/// All peer IPs this device can actually reach, in preference order
/// (the plural counterpart of [`display_ip`], for showing every
/// reachable address instead of just the best one):
///
/// 1. same-subnet lane pairs (the pairing the transfer path uses);
/// 2. further peer IPs on a subnet we also have, provided the peer
///    actually listens there (announced endpoint host == that IP) —
///    e.g. a peer with both Wi-Fi and Ethernet on our LAN;
/// 3. global IPv6 addresses when we also have a global IPv6 (routed);
/// 4. Tailscale overlay addresses when we are on Tailscale too: peer
///    100.64.0.0/10 IPv4, and peer ULA IPv6 in our own ULA /48
///    (Tailscale's fd7a:115c:a1e0::/48) — host routes exist via the
///    tunnel even though the addresses share no LAN subnet.
///
/// Router-attached peers announce only the router as their transport
/// endpoint, so the endpoint-host guard cannot apply to them; for
/// them the same tiers are evaluated at IP layer only (the router
/// carries the transport, the listed addresses are the host's
/// routable addresses).
pub fn reachable_ips(local_ips: &[std::net::IpAddr], peer: &DeviceInfo) -> Vec<std::net::IpAddr> {
    use std::net::IpAddr;
    let mut out: Vec<IpAddr> = Vec::new();
    let mut push = |ip: IpAddr, out: &mut Vec<IpAddr>| {
        if usable_unicast(&ip) && !out.contains(&ip) {
            out.push(ip);
        }
    };
    let host_of = |ep: &str| endpoint_host_ip(ep).map(|(ip, _)| ip);

    for (_, ep) in lane_pairs(local_ips, peer) {
        if let Some(ip) = host_of(&ep) {
            push(ip, &mut out);
        }
    }
    // Candidate peer IPs with an "endpoint really is on this IP" flag.
    // Peer mode: endpoints align with ips by construction, verify the
    // host. Router mode: endpoints holds only the router (and zipping
    // would truncate to one IP), so judge by IP layer only.
    let candidates: Vec<(IpAddr, bool)> = if peer.via_router {
        peer.ips
            .iter()
            .filter_map(|s| s.parse::<IpAddr>().ok().map(|ip| (ip, true)))
            .collect()
    } else {
        peer.ips
            .iter()
            .zip(peer.endpoints.iter())
            .filter_map(|(s, ep)| {
                s.parse::<IpAddr>()
                    .ok()
                    .map(|ip| (ip, host_of(ep) == Some(ip)))
            })
            .collect()
    };
    for &(rip, ep_ok) in &candidates {
        if ep_ok && local_ips.iter().any(|lip| same_subnet(lip, &rip)) {
            push(rip, &mut out);
        }
    }
    let local_has_global_v6 = local_ips
        .iter()
        .any(|ip| matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000));
    if local_has_global_v6 {
        for &(rip, ep_ok) in &candidates {
            let is_global = matches!(&rip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000);
            if ep_ok && is_global {
                push(rip, &mut out);
            }
        }
    }
    // 4. Tailscale overlay: both sides have 100.64/10 -> peer's
    //    100.x is routed to via the tunnel (per-peer host routes).
    if local_ips.iter().any(|lip| is_cgnat(lip)) {
        for &(rip, ep_ok) in &candidates {
            if ep_ok && is_cgnat(&rip) {
                push(rip, &mut out);
            }
        }
    }
    // 4b. Same ULA /48 (Tailscale fd7a:115c:a1e0::/48): the tunnel
    //     routes the whole ULA prefix, unlike a LAN /64.
    for &(rip, ep_ok) in &candidates {
        if !ep_ok {
            continue;
        }
        let IpAddr::V6(rv6) = rip else { continue };
        if rv6.segments()[0] & 0xfe00 != 0xfc00 {
            continue; // not ULA (fc00::/7)
        }
        let same_ula_prefix = local_ips.iter().any(|lip| {
            matches!(lip, IpAddr::V6(lv6)
                if lv6.segments()[0] & 0xfe00 == 0xfc00
                    && lv6.segments()[..3] == rv6.segments()[..3])
        });
        if same_ula_prefix {
            push(rip, &mut out);
        }
    }
    out
}



/// Zenoh config for one auxiliary data-plane lane session bound to a
/// specific local NIC (`#bind`) toward one specific peer NIC endpoint.
fn aux_session_config(local_ip: std::net::IpAddr, remote_endpoint: &str) -> zenoh::Config {
    let mut cfg = zenoh::Config::default();
    let mut insert = |k: &str, v: &str| {
        if let Err(e) = cfg.insert_json5(k, v) {
            eprintln!("[maoshan] aux zenoh config {k}={v} failed: {e}");
        }
    };
    insert("mode", "\"peer\"");
    insert("scouting/multicast/enabled", "false");
    insert("scouting/gossip/enabled", "false");
    let bind_host = match local_ip {
        std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        std::net::IpAddr::V4(v4) => v4.to_string(),
    };
    insert(
        "listen/endpoints",
        &serde_json::to_string(&[nic::endpoint_for(&local_ip, 0)]).unwrap_or_else(|_| "[]".into()),
    );
    let connect_ep = format!("{remote_endpoint}#bind={bind_host}:0");
    insert(
        "connect/endpoints",
        &serde_json::to_string(&[connect_ep]).unwrap_or_else(|_| "[]".into()),
    );
    insert("connect/exit_on_failure", "false");
    insert("connect/timeout_ms", "5000");
    cfg
}

/// Wait up to `timeout` for a publisher to report a matching subscriber.
/// Used for auxiliary (multipath) sessions: chunks put before the fresh
/// session has learned the receiver's subscription are silently dropped,
/// so a lane is only used once it is actually matched.
async fn publisher_is_matched(p: &zenoh::pubsub::Publisher<'_>, timeout: Duration) -> bool {
    let Ok(listener) = p.matching_listener().await else {
        return false;
    };
    tokio::time::timeout(timeout, async {
        loop {
            match listener.recv_async().await {
                Ok(st) if st.matching() => return true,
                Ok(_) => continue,
                Err(_) => return false,
            }
        }
    })
    .await
    .unwrap_or(false)
}

/// Source IP the OS routing table would use for the default route,
/// found with a UDP "connect" (no traffic is sent). This names the
/// outward-facing interface even when virtual adapters (Tailscale,
/// Hyper-V, Docker, VPN) are also present.
fn default_route_source_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

fn is_cgnat(ip: &std::net::IpAddr) -> bool {
    // 100.64.0.0/10: Tailscale / carrier-grade NAT, never the LAN side
    // a peer device would scout on.
    matches!(ip, std::net::IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
}

/// Pick the single interface Zenoh multicast scouting binds to.
///
/// Plain "auto" lets Zenoh choose, which on multi-homed hosts can be
/// a virtual adapter, after which LAN peers are never heard. Prefer,
/// in order: the default-route source IP; a private IPv4 (192.168/*
/// first — real LANs — then 10/8, then 172.16/12, where Hyper-V/WSL/
/// Docker NAT adapters usually live); a global IPv6; finally any
/// usable address. CGNAT/Tailscale addresses are never preferred.
fn pick_multicast_ip(
    ips: &[std::net::IpAddr],
    default_src: Option<std::net::IpAddr>,
) -> Option<std::net::IpAddr> {
    use std::net::IpAddr;
    let usable: Vec<IpAddr> = ips
        .iter()
        .copied()
        .filter(|ip| usable_unicast(ip))
        .collect();
    if let Some(src) = default_src {
        if usable.contains(&src) && !is_cgnat(&src) {
            return Some(src);
        }
    }
    let rank = |ip: &IpAddr| -> Option<u8> {
        let IpAddr::V4(v4) = ip else { return None };
        if is_cgnat(ip) {
            return None;
        }
        let o = v4.octets();
        if o[0] == 192 && o[1] == 168 {
            Some(0)
        } else if o[0] == 10 {
            Some(1)
        } else if o[0] == 172 && (16..=31).contains(&o[1]) {
            Some(2)
        } else {
            None
        }
    };
    if let Some(ip) = usable
        .iter()
        .filter_map(|ip| rank(ip).map(|r| (r, ip)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, ip)| *ip)
    {
        return Some(ip);
    }
    // Global unicast IPv6 (2000::/3), skipping ULA like Tailscale's fd7a::/48.
    if let Some(ip) = usable
        .iter()
        .find(|ip| matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000))
    {
        return Some(*ip);
    }
    usable.first().copied()
}

fn zenoh_config(config: &EngineConfig, ips: &[std::net::IpAddr]) -> zenoh::Config {
    let mut cfg = zenoh::Config::default();
    let mut insert = |k: &str, v: &str| {
        if let Err(e) = cfg.insert_json5(k, v) {
            eprintln!("[maoshan] zenoh config {k}={v} failed: {e}");
        }
    };

    let router = config
        .router_endpoint
        .as_deref()
        .filter(|r| !r.trim().is_empty());
    insert(
        "mode",
        if router.is_some() {
            "\"client\""
        } else {
            "\"peer\""
        },
    );
    insert(
        "metadata",
        &serde_json::json!({ "name": config.device_name }).to_string(),
    );

    // --- zero-config scouting (unless explicitly disabled, e.g. tests) ---
    let scouting = !config.disable_multicast;
    insert(
        "scouting/multicast/enabled",
        if scouting { "true" } else { "false" },
    );
    insert(
        "scouting/gossip/enabled",
        if scouting { "true" } else { "false" },
    );
    if scouting {
        // IPv4 multicast group by default; on IPv6-only hosts use an
        // IPv6 link-local multicast group so zero-config discovery also
        // works without any IPv4 interface (parity with IPv4).
        let mc_addr = if ips.iter().any(|ip| ip.is_ipv4()) {
            "224.0.0.224:7446"
        } else if ips.iter().any(|ip| ip.is_ipv6()) {
            "[ff02::7446]:7446"
        } else {
            "224.0.0.224:7446"
        };
        insert(
            "scouting/multicast/address",
            &serde_json::to_string(mc_addr).unwrap_or_else(|_| "\"224.0.0.224:7446\"".into()),
        );
        // Bind scouting to one explicit interface instead of "auto"
        // (which may pick a virtual adapter on multi-homed hosts).
        // MAOSHAN_MULTICAST_INTERFACE=<ip> forces a specific NIC.
        let mc_iface = std::env::var("MAOSHAN_MULTICAST_INTERFACE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                pick_multicast_ip(ips, default_route_source_ip())
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| "auto".to_string())
            });
        insert(
            "scouting/multicast/interface",
            &serde_json::to_string(&mc_iface).unwrap_or_else(|_| "\"auto\"".into()),
        );
        insert(
            "scouting/multicast/autoconnect",
            "[\"router\", \"peer\", \"client\"]",
        );
        insert("scouting/multicast/autoconnect_strategy", "\"always\"");
        insert("scouting/multicast/listen", "true");
        insert("scouting/gossip/multihop", "true");
        insert("scouting/gossip/target", "[\"router\", \"peer\"]");
        insert(
            "scouting/gossip/autoconnect",
            "[\"router\", \"peer\", \"client\"]",
        );
        insert("scouting/gossip/autoconnect_strategy", "\"always\"");
    }

    // --- peer zero-config: listen on every NIC; tolerate failures ---
    // --- client mode (router configured): no listen, router is the peer ---
    if router.is_some() {
        insert("listen/endpoints", "[]");
    } else {
        let endpoints = effective_listen_endpoints(config, ips);
        insert(
            "listen/endpoints",
            &serde_json::to_string(&endpoints).unwrap_or_else(|_| "[]".into()),
        );
    }
    insert("listen/exit_on_failure", "false");

    // --- uplinks: zenohd router (client mode) + explicit endpoints ---
    let mut connect: Vec<String> = config
        .connect_endpoints
        .iter()
        .map(|e| nic::normalize_endpoint(e))
        .collect();
    if let Some(router) = router {
        connect.insert(0, nic::normalize_endpoint(router));
    }
    if !connect.is_empty() {
        insert(
            "connect/endpoints",
            &serde_json::to_string(&connect).unwrap_or_else(|_| "[]".into()),
        );
    }
    insert("connect/exit_on_failure", "false");
    insert("connect/timeout_ms", "5000");

    // Wait briefly for scouted peers at open so first publications aren't lost.
    insert("open/return_conditions/connect_scouted", "true");
    insert("open/return_conditions/declares", "true");
    cfg
}

async fn fetch_device(
    session: &zenoh::Session,
    device_id: &str,
    pattern: &str,
) -> Option<DeviceInfo> {
    let replies = session
        .get(pattern)
        .timeout(Duration::from_secs(2))
        .await
        .ok()?;
    while let Ok(reply) = replies.recv_async().await {
        if let Ok(sample) = reply.result() {
            let payload = sample.payload().to_bytes();
            if let Ok(signed) = serde_json::from_slice::<SignedDeviceInfo>(&payload) {
                let d = &signed.device;
                if d.id == device_id
                    && maoshan_core::crypto::fingerprint_of(
                        &base64_decode(&d.identity_pubkey).unwrap_or_default(),
                    ) == d.fingerprint
                    && maoshan_core::crypto::verify(
                        &d.identity_pubkey,
                        &SignedDeviceInfo::canonical_bytes(d),
                        &signed.signature,
                    )
                {
                    return Some(d.clone());
                }
            }
        }
    }
    None
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let mut candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((a, b)) if !a.is_empty() => (a.to_string(), format!(".{b}")),
        _ => (name.to_string(), String::new()),
    };
    for i in 1..1000 {
        candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    candidate
}

/// Smoothed transfer-rate tracker shared by sender/receiver paths so
/// every client (desktop/mobile/web) renders the same speed + ETA.
/// Samples at most every 0.5s, exponentially smoothed.
struct RateTracker {
    anchor_t: tokio::time::Instant,
    anchor_bytes: u64,
    ema_bps: Option<f64>,
}

impl RateTracker {
    fn new() -> Self {
        RateTracker {
            anchor_t: tokio::time::Instant::now(),
            anchor_bytes: 0,
            ema_bps: None,
        }
    }

    /// Feed current done-bytes; returns (speed_bps, eta_secs).
    fn sample(&mut self, done: u64, total: u64) -> (u64, u64) {
        let now = tokio::time::Instant::now();
        let dt = now.duration_since(self.anchor_t).as_secs_f64();
        if dt >= 0.5 {
            let inst = done.saturating_sub(self.anchor_bytes) as f64 / dt;
            self.ema_bps = Some(match self.ema_bps {
                None => inst,
                Some(e) => e * 0.6 + inst * 0.4,
            });
            self.anchor_t = now;
            self.anchor_bytes = done;
        }
        match self.ema_bps {
            Some(bps) if bps > 0.0 => {
                let eta = if total > done {
                    ((total - done) as f64 / bps).round() as u64
                } else {
                    0
                };
                (bps as u64, eta)
            }
            _ => (0, 0),
        }
    }
}

// ---------------------------------------------------------------- engine

pub struct Engine {
    config: EngineConfig,
    identity: Arc<Identity>,
    local: Arc<Mutex<DeviceInfo>>,
    devices: DevicesMap,
    /// Last time each roster device answered (info reply or liveliness
    /// fetch); drives expiry of ghost entries in `devices`.
    last_seen: Arc<Mutex<HashMap<String, std::time::Instant>>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    accepting: Arc<AtomicBool>,
    /// Manual-cancel flags, one per direction (reset whenever a new
    /// send/receive starts; observed by the in-flight task loops).
    send_abort: Arc<AtomicBool>,
    recv_abort: Arc<AtomicBool>,
    events: mpsc::Sender<EngineEvent>,
}

impl Engine {
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.try_send(ev);
    }

    /// Run until `EngineCommand::Shutdown`. Spawn this on a Tokio runtime.
    pub async fn run(
        mut self_config: EngineConfig,
        cmds: mpsc::Receiver<EngineCommand>,
        events: mpsc::Sender<EngineEvent>,
    ) {
        let identity = match resolve_identity(&self_config) {
            Ok(i) => Arc::new(i),
            Err(e) => {
                let _ = events
                    .send(EngineEvent::Failed {
                        tid: None,
                        message: format!("身份初始化失败: {e}"),
                    })
                    .await;
                return;
            }
        };
        let engine = Arc::new(Engine {
            local: Arc::new(Mutex::new(DeviceInfo {
                id: self_config.device_id.clone(),
                name: self_config.device_name.clone(),
                model: maoshan_core::platform_model(),
                fingerprint: identity.fingerprint(),
                identity_pubkey: identity.public_key_b64(),
                ips: vec![],
                endpoints: vec![],
                via_router: self_config.router_endpoint.is_some(),
                capabilities: vec![
                    "file".into(),
                    "folder".into(),
                    "text".into(),
                    "clipboard".into(),
                ],
                version: env!("CARGO_PKG_VERSION").to_string(),
            })),
            config: self_config.clone(),
            identity: identity.clone(),
            devices: Arc::new(Mutex::new(HashMap::new())),
            last_seen: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            accepting: Arc::new(AtomicBool::new(true)),
            send_abort: Arc::new(AtomicBool::new(false)),
            recv_abort: Arc::new(AtomicBool::new(false)),
            events: events.clone(),
        });

        // Clean stale partial downloads from previous crashed/killed runs.
        if let Ok(rd) = std::fs::read_dir(&self_config.download_dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(".maoshan-incoming-") && name.ends_with(".part") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }

        let mut cmd_rx = cmds;
        'outer: loop {
            let ips = nic::local_addresses();
            {
                let mut local = engine.local.lock().await;
                local.ips = ips.iter().map(|i| i.to_string()).collect();
                // Peer (zero-config LAN): advertise every NIC listen
                // endpoint. Client (router configured): the router
                // endpoint is the reachable address (invite/QR).
                local.endpoints = match self_config
                    .router_endpoint
                    .as_deref()
                    .filter(|r| !r.trim().is_empty())
                {
                    Some(router) => vec![nic::normalize_endpoint(router)],
                    None => effective_listen_endpoints(&self_config, &ips),
                };
                local.via_router = self_config.router_endpoint.is_some();
            }
            let session = match zenoh::open(zenoh_config(&self_config, &ips)).await {
                Ok(s) => s,
                Err(e) => {
                    engine.emit(EngineEvent::Failed {
                        tid: None,
                        message: format!("Zenoh 会话打开失败: {e}（将继续重试）"),
                    });
                    match tokio::time::timeout(Duration::from_secs(3), cmd_rx.recv()).await {
                        Ok(Some(EngineCommand::Shutdown)) | Ok(None) => break 'outer,
                        Ok(Some(EngineCommand::Restart { router_endpoint })) => {
                            self_config.router_endpoint = router_endpoint;
                            continue 'outer;
                        }
                        _ => continue 'outer,
                    }
                }
            };

            let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
            engine.emit(EngineEvent::LocalDevice(engine.local.lock().await.clone()));
            engine.emit(EngineEvent::Status(
                if self_config.router_endpoint.is_some() {
                    format!(
                        "开箱即用模式（经 zenohd 路由自动组网: {}，不可达时自动重试）",
                        self_config.router_endpoint.as_deref().unwrap_or("")
                    )
                } else {
                    "零配置组网已开启（Zenoh 多播/gossip 自动发现，全部网卡）".into()
                },
            ));
            handles.push(tokio::spawn(
                engine.clone().run_discovery_loop(session.clone()),
            ));
            handles.push(tokio::spawn(
                engine.clone().run_info_queryable(session.clone()),
            ));
            handles.push(tokio::spawn(engine.clone().run_meta_loop(session.clone())));
            handles.push(tokio::spawn(engine.clone().run_chat_loop(session.clone())));
            // Periodic wildcard sweep so peers that start later (or whose
            // liveliness Put we missed) still show up within a few seconds.
            {
                let engine2 = engine.clone();
                let session2 = session.clone();
                handles.push(tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        engine2.sweep_all(&session2).await;
                    }
                }));
            }

            #[allow(unused_assignments)]
            let mut restart = false;
            loop {
                let cmd = match cmd_rx.recv().await {
                    Some(c) => c,
                    None => break 'outer,
                };
                match cmd {
                    EngineCommand::Shutdown => break 'outer,
                    EngineCommand::SetAccepting(v) => {
                        engine.accepting.store(v, Ordering::SeqCst);
                        engine.emit(EngineEvent::Status(if v {
                            "已开启接收".into()
                        } else {
                            "已暂停接收".into()
                        }));
                    }
                    EngineCommand::RefreshDevices => {
                        let s = session.clone();
                        let e = engine.clone();
                        tokio::spawn(async move { e.sweep_all(&s).await });
                    }
                    EngineCommand::Restart { router_endpoint } => {
                        self_config.router_endpoint = router_endpoint;
                        restart = true;
                        break;
                    }
                    EngineCommand::Respond { tid, accept } => {
                        if let Some(tx) = engine.pending.lock().await.remove(&tid) {
                            let _ = tx.send(accept);
                        }
                    }
                    EngineCommand::Cancel { tid, inbound } => {
                        // Receiver still waiting on the accept prompt:
                        // reject it like Respond(false) so the sender is
                        // released immediately.
                        let mut prompt_rejected = false;
                        if let Some(tid) = &tid {
                            if let Some(tx) = engine.pending.lock().await.remove(tid) {
                                let _ = tx.send(false);
                                prompt_rejected = true;
                            }
                        }
                        if inbound {
                            engine.recv_abort.store(true, Ordering::SeqCst);
                        } else if !prompt_rejected {
                            engine.send_abort.store(true, Ordering::SeqCst);
                        }
                    }
                    EngineCommand::Send { device_id, items } => {
                        let s = session.clone();
                        let e = engine.clone();
                        tokio::spawn(async move { e.send_items(s, device_id, items).await });
                    }
                    EngineCommand::SendChat { to, group, text } => {
                        let s = session.clone();
                        let e = engine.clone();
                        tokio::spawn(async move { e.send_chat(s, to, group, text).await });
                    }
                }
            }
            for h in &handles {
                h.abort();
            }
            let _ = session.close().await;
            if restart {
                continue 'outer;
            }
        }
    }

    async fn emit_devices(&self) {
        let map = self.devices.lock().await;
        let v = sorted_devices(&map);
        self.emit(EngineEvent::Devices(v));
    }

    /// Query every visible device's signed info.
    async fn sweep_all(&self, session: &zenoh::Session) {
        if let Ok(replies) = session
            .get("maoshan/v1/device/*/info")
            .timeout(Duration::from_secs(2))
            .await
        {
            while let Ok(reply) = replies.recv_async().await {
                if let Ok(sample) = reply.result() {
                    let payload = sample.payload().to_bytes();
                    if let Ok(signed) = serde_json::from_slice::<SignedDeviceInfo>(&payload) {
                        self.insert_verified(signed.device).await;
                    }
                }
            }
        }
        self.prune_stale_devices().await;
        self.emit_devices().await;
    }

    /// Drop roster entries that have not answered within the TTL, so a
    /// peer that exited without a delivered liveliness Delete (killed
    /// process, dropped link) disappears instead of haunting the list.
    async fn prune_stale_devices(&self) {
        let stale = {
            let devices = self.devices.lock().await;
            let seen = self.last_seen.lock().await;
            stale_device_ids(&devices, &seen, std::time::Instant::now())
        };
        if stale.is_empty() {
            return;
        }
        for id in &stale {
            eprintln!(
                "[maoshan] device {id} gone (no answer within {DEVICE_SEEN_TTL:?}) - removed"
            );
            self.devices.lock().await.remove(id);
            self.last_seen.lock().await.remove(id);
        }
    }

    async fn insert_verified(&self, device: DeviceInfo) {
        if device.id == self.config.device_id {
            return;
        }
        let mut map = self.devices.lock().await;
        // TOFU: refuse fingerprint change for a known id.
        if let Some(old) = map.get(&device.id) {
            if old.fingerprint != device.fingerprint {
                eprintln!("[maoshan] fingerprint mismatch for {} - dropped", device.id);
                return;
            }
        }
        let id = device.id.clone();
        map.insert(id.clone(), device);
        drop(map);
        self.last_seen
            .lock()
            .await
            .insert(id, std::time::Instant::now());
    }

    /// Declare liveliness token and watch peers appear/disappear.
    async fn run_discovery_loop(self: Arc<Self>, session: zenoh::Session) {
        let local = self.local.lock().await.clone();
        let _token = session
            .liveliness()
            .declare_token(keys::announce(&local.id))
            .await;
        let sub = match session
            .liveliness()
            .declare_subscriber(keys::DEVICE_GLOB)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                self.emit(EngineEvent::Failed {
                    tid: None,
                    message: format!("发现订阅失败: {e}"),
                });
                return;
            }
        };
        while let Ok(sample) = sub.recv_async().await {
            use zenoh::sample::SampleKind;
            let Some(id) = keys::parse_device_id(&sample.key_expr().to_string()) else {
                continue;
            };
            if id == self.config.device_id {
                continue;
            }
            match sample.kind() {
                SampleKind::Put => {
                    // The peer's info queryable may lag its liveliness token.
                    for _ in 0..5 {
                        if let Some(dev) = fetch_device(&session, &id, &keys::info(&id)).await {
                            self.insert_verified(dev).await;
                            self.emit_devices().await;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                }
                SampleKind::Delete => {
                    self.devices.lock().await.remove(&id);
                    self.last_seen.lock().await.remove(&id);
                    self.emit_devices().await;
                }
            }
        }
    }

    /// Answer info queries with my signed announce.
    async fn run_info_queryable(self: Arc<Self>, session: zenoh::Session) {
        let local = self.local.lock().await.clone();
        let queryable = match session.declare_queryable(keys::info(&local.id)).await {
            Ok(q) => q,
            Err(e) => {
                eprintln!("[maoshan] declare_queryable failed: {e}");
                return;
            }
        };
        while let Ok(query) = queryable.recv_async().await {
            let device = self.local.lock().await.clone();
            let signed = SignedDeviceInfo {
                signature: self
                    .identity
                    .sign(&SignedDeviceInfo::canonical_bytes(&device)),
                device,
            };
            let payload = serde_json::to_vec(&signed).unwrap_or_default();
            let _ = query.reply(query.key_expr().clone(), payload).await;
        }
    }

    /// Watch incoming transfer metadata.
    async fn run_meta_loop(self: Arc<Self>, session: zenoh::Session) {
        let sub = match session.declare_subscriber(keys::transfer_glob()).await {
            Ok(s) => s,
            Err(_) => return,
        };
        while let Ok(sample) = sub.recv_async().await {
            let payload = sample.payload().to_bytes();
            let Ok(meta) = serde_json::from_slice::<TransferMeta>(&payload) else {
                continue;
            };
            if meta.from_id == self.config.device_id {
                continue;
            }
            // Verify sender identity + signature, and TOFU-pin against roster.
            let fp_ok = maoshan_core::crypto::fingerprint_of(
                &base64_decode(&meta.from_identity_pubkey).unwrap_or_default(),
            ) == meta.from_fingerprint;
            let sig_ok = meta.canonical_candidates().iter().any(|bytes| {
                maoshan_core::crypto::verify(&meta.from_identity_pubkey, bytes, &meta.signature)
            });
            if !fp_ok || !sig_ok {
                self.emit(EngineEvent::Failed {
                    tid: Some(meta.tid.clone()),
                    message: format!("来自 {} 的传输签名校验失败，已丢弃", meta.from_name),
                });
                continue;
            }
            {
                let map = self.devices.lock().await;
                if let Some(known) = map.get(&meta.from_id) {
                    if known.fingerprint != meta.from_fingerprint {
                        self.emit(EngineEvent::Failed {
                            tid: Some(meta.tid.clone()),
                            message: format!("{} 的指纹与已配对不一致，拒绝传输", meta.from_name),
                        });
                        continue;
                    }
                }
            }
            let session2 = session.clone();
            let engine = self.clone();
            tokio::spawn(async move { engine.receive_transfer(session2, meta).await });
        }
    }

    /// Sign and publish a chat message. Also emits the local Chat
    /// event so the sender's UI appends it through the same path as
    /// received messages (the wire echo is filtered in run_chat_loop).
    async fn send_chat(
        self: Arc<Self>,
        session: zenoh::Session,
        to: Option<String>,
        group: Option<String>,
        text: String,
    ) {
        let key = match (&to, &group) {
            (_, Some(g)) => keys::chat_group(g),
            (Some(t), _) => keys::chat_private(t),
            (None, None) => return,
        };
        let mut msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            from_id: self.config.device_id.clone(),
            from_name: self.config.device_name.clone(),
            from_fingerprint: self.identity.fingerprint(),
            from_identity_pubkey: self.identity.public_key_b64(),
            to_id: to,
            group,
            text,
            ts_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
            signature: String::new(),
        };
        msg.signature = self.identity.sign(&msg.canonical_bytes());
        let payload = serde_json::to_vec(&msg).unwrap_or_default();
        if session.put(&key, payload).await.is_ok() {
            self.emit(EngineEvent::Chat(msg));
        }
    }

    /// Watch incoming chat messages (this device's private key plus
    /// group keys). Messages addressed to other devices' private keys
    /// are delivered by the mesh to every subscriber and filtered here.
    async fn run_chat_loop(self: Arc<Self>, session: zenoh::Session) {
        let sub = match session.declare_subscriber(keys::chat_glob()).await {
            Ok(s) => s,
            Err(_) => return,
        };
        while let Ok(sample) = sub.recv_async().await {
            let key = sample.key_expr().to_string();
            let payload = sample.payload().to_bytes();
            let Ok(msg) = serde_json::from_slice::<ChatMessage>(&payload) else {
                continue;
            };
            if msg.from_id == self.config.device_id {
                continue;
            }
            match &msg.to_id {
                Some(to) => {
                    if to != &self.config.device_id {
                        continue;
                    }
                    if key.rsplit('/').next() != Some(to.as_str()) {
                        continue;
                    }
                }
                None => {
                    if msg.group.is_none() {
                        continue;
                    }
                }
            }
            let fp_ok = maoshan_core::crypto::fingerprint_of(
                &base64_decode(&msg.from_identity_pubkey).unwrap_or_default(),
            ) == msg.from_fingerprint;
            let sig_ok = maoshan_core::crypto::verify(
                &msg.from_identity_pubkey,
                &msg.canonical_bytes(),
                &msg.signature,
            );
            if !fp_ok || !sig_ok {
                continue;
            }
            {
                let map = self.devices.lock().await;
                if let Some(known) = map.get(&msg.from_id) {
                    if known.fingerprint != msg.from_fingerprint {
                        continue;
                    }
                }
            }
            self.emit(EngineEvent::Chat(msg));
        }
    }

    /// Receiver side: prompt (or auto-accept) -> ECDH hello -> chunks -> ack.
    async fn receive_transfer(self: Arc<Self>, session: zenoh::Session, meta: TransferMeta) {
        let tid = meta.tid.clone();
        // Fresh abort flag for this incoming transfer (manual Cancel sets it).
        self.recv_abort.store(false, Ordering::SeqCst);
        let accepted = if self.config.auto_accept {
            true
        } else if !self.accepting.load(Ordering::SeqCst) {
            false
        } else {
            let (tx, rx) = oneshot::channel::<bool>();
            self.pending.lock().await.insert(tid.clone(), tx);
            self.emit(EngineEvent::Incoming {
                tid: tid.clone(),
                from_id: meta.from_id.clone(),
                from_name: meta.from_name.clone(),
                kind: meta.kind,
                display_name: meta.display_name.clone(),
                total_bytes: meta.total_bytes,
            });
            matches!(
                tokio::time::timeout(Duration::from_secs(120), rx).await,
                Ok(Ok(true))
            )
        };

        if !accepted {
            let _ = session
                .put(
                    keys::hello(&tid),
                    serde_json::to_vec(&HelloReply {
                        tid: tid.clone(),
                        accept: false,
                        reason: Some("接收方拒绝或未响应".into()),
                        ephemeral_pubkey: None,
                    })
                    .unwrap_or_default(),
                )
                .await;
            return;
        }

        let eph = match EphemeralKey::generate() {
            Ok(e) => e,
            Err(e) => {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: e.to_string(),
                });
                return;
            }
        };
        // Subscribe to chunks BEFORE the hello so no chunk can be missed.
        let chunk_sub = match session.declare_subscriber(keys::chunk_data(&tid)).await {
            Ok(s) => s,
            Err(e) => {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: e.to_string(),
                });
                return;
            }
        };
        let done_sub = session.declare_subscriber(keys::done(&tid)).await.ok();
        // Sender-side cancel notice (AckNotice ok=false) arrives here.
        let ack_sub = session.declare_subscriber(keys::ack(&tid)).await.ok();
        // Declared once and reused: a fresh session.put per progress tick
        // paid route-lookup overhead on the hot receive path.
        let progress_pub = session.declare_publisher(keys::progress(&tid)).await.ok();
        let session_key = match eph.session_key(&meta.ephemeral_pubkey, &tid) {
            Ok(k) => k,
            Err(e) => {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: e.to_string(),
                });
                return;
            }
        };
        let _ = session
            .put(
                keys::hello(&tid),
                serde_json::to_vec(&HelloReply {
                    tid: tid.clone(),
                    accept: true,
                    reason: None,
                    ephemeral_pubkey: Some(eph.public_b64()),
                })
                .unwrap_or_default(),
            )
            .await;

        // Folder streaming (manifest): recursively recreate the tree and
        // write the concatenated stream split by manifest sizes. No tar.
        if meta.kind == ShareKind::Folder && (!meta.manifest.is_empty() || meta.total_bytes == 0) {
            let dir = self.config.download_dir.clone();
            let _ = std::fs::create_dir_all(&dir);
            let root_name = std::path::Path::new(&meta.display_name)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "folder".into());
            let root = dir.join(&root_name);
            let mut writers: Vec<(std::fs::File, u64)> = Vec::new();
            let mut setup_err: Option<String> = None;
            if let Err(e) = std::fs::create_dir_all(&root) {
                setup_err = Some(e.to_string());
            }
            if setup_err.is_none() {
                for entry in &meta.manifest {
                    let mut rel = PathBuf::new();
                    for comp in std::path::Path::new(&entry.name).components() {
                        if let std::path::Component::Normal(os) = comp {
                            rel.push(os);
                        }
                    }
                    if rel.as_os_str().is_empty() {
                        rel.push(format!("file-{}", writers.len()));
                    }
                    let dest = root.join(&rel);
                    if let Some(parent) = dest.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match std::fs::File::create(&dest) {
                        Ok(f) => writers.push((f, entry.size)),
                        Err(e) => {
                            setup_err = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
            if let Some(e) = setup_err {
                let _ = std::fs::remove_dir_all(&root);
                let _ = session
                    .put(
                        keys::ack(&tid),
                        serde_json::to_vec(&AckNotice {
                            tid: tid.clone(),
                            ok: false,
                            error: Some(format!("创建接收文件夹失败: {e}")),
                        })
                        .unwrap_or_default(),
                    )
                    .await;
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: format!("创建接收文件夹失败: {e}"),
                });
                return;
            }
            let total = meta.chunk_count.max(1);
            let mut pending: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
            let mut next_write: u32 = 0;
            let mut written: u32 = 0;
            let mut arrivals: u32 = 0;
            let mut last_reported: u32 = 0;
            let mut written_bytes: u64 = 0;
            let mut pending_bytes: u64 = 0;
            let mut cur_idx: usize = 0;
            let mut hasher = Sha256::new();
            let mut tracker = RateTracker::new();
            self.emit(EngineEvent::Progress {
                tid: tid.clone(),
                label: format!("接收 {}", meta.display_name),
                done_chunks: 0,
                total_chunks: total,
                done_bytes: 0,
                total_bytes: meta.total_bytes,
                speed_bps: 0,
                eta_secs: 0,
            });
            let mut idle_deadline = tokio::time::Instant::now() + Duration::from_secs(180);
            let mut last_emit_at = tokio::time::Instant::now();
            let mut failed: Option<String> = None;
            'stream: while written < total {
                tokio::select! {
                    biased;
                    maybe_ack = async {
                        match &ack_sub {
                            Some(s) => s.recv_async().await.ok(),
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Some(sample) = &maybe_ack {
                            if let Ok(a) =
                                serde_json::from_slice::<AckNotice>(&sample.payload().to_bytes())
                            {
                                if a.tid == tid && !a.ok {
                                    failed = Some(format!(
                                        "发送方已取消传输「{}」",
                                        meta.display_name
                                    ));
                                    break 'stream;
                                }
                            }
                        }
                    }
                    maybe_done = async {
                        match &done_sub {
                            Some(s) => s.recv_async().await.ok(),
                            None => std::future::pending().await,
                        }
                    } => {
                        if maybe_done.is_some() {
                            let missing: Vec<u32> = (next_write..total)
                                .filter(|s| !pending.contains_key(s))
                                .collect();
                            if !missing.is_empty() {
                                let _ = session
                                    .put(
                                        keys::nack(&tid),
                                        serde_json::to_vec(&NackNotice {
                                            tid: tid.clone(),
                                            missing,
                                        })
                                        .unwrap_or_default(),
                                    )
                                    .await;
                            }
                            idle_deadline =
                                tokio::time::Instant::now() + Duration::from_secs(180);
                        }
                    }
                    chunk_res = tokio::time::timeout_at(idle_deadline, chunk_sub.recv_async()) => {
                        if self.recv_abort.load(Ordering::SeqCst) {
                            failed = Some(format!("已取消接收「{}」", meta.display_name));
                            break 'stream;
                        }
                        let sample = match chunk_res {
                            Ok(Ok(s)) => s,
                            _ => {
                                failed = Some(format!(
                                    "接收 {} 超时（已收到 {written}/{total} 块）",
                                    meta.display_name
                                ));
                                break 'stream;
                            }
                        };
                        idle_deadline =
                            tokio::time::Instant::now() + Duration::from_secs(180);
                        let payload = sample.payload().to_bytes();
                        if payload.len() < 4 {
                            continue;
                        }
                        let seq =
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                        match decrypt_chunk(&session_key, &tid, seq, &payload[4..]) {
                            Ok(pt) => {
                                if seq >= next_write {
                                    if !pending.contains_key(&seq) {
                                        arrivals += 1;
                                        pending_bytes += pt.len() as u64;
                                    } else if let Some(old) = pending.get(&seq) {
                                        pending_bytes =
                                            pending_bytes + pt.len() as u64 - old.len() as u64;
                                    }
                                    pending.insert(seq, pt);
                                }
                            }
                            Err(e) => {
                                failed = Some(e.to_string());
                                break 'stream;
                            }
                        }
                        while let Some(pt) = pending.remove(&next_write) {
                            pending_bytes -= pt.len() as u64;
                            written_bytes += pt.len() as u64;
                            // Only hash when the sender provided a signed
                            // digest to verify against (older senders).
                            // New streamed senders omit it: per-chunk AEAD
                            // already authenticates every chunk, and a
                            // serial SHA-256 pass (~200MB/s software) was
                            // the throughput bottleneck on large files.
                            if !meta.sha256.is_empty() {
                                hasher.update(&pt);
                            }
                            let mut rest: &[u8] = &pt;
                            while !rest.is_empty() {
                                if cur_idx >= writers.len() {
                                    rest = &[];
                                    break;
                                }
                                if writers[cur_idx].1 == 0 {
                                    cur_idx += 1;
                                    continue;
                                }
                                let take =
                                    std::cmp::min(writers[cur_idx].1 as usize, rest.len());
                                if writers[cur_idx].0.write_all(&rest[..take]).is_err() {
                                    failed = Some("写入下载文件失败".into());
                                    break 'stream;
                                }
                                writers[cur_idx].1 -= take as u64;
                                rest = &rest[take..];
                                if writers[cur_idx].1 == 0 {
                                    cur_idx += 1;
                                }
                            }
                            next_write += 1;
                            written += 1;
                        }
                        if failed.is_some() {
                            break 'stream;
                        }
                        // Report progress every 8 *arrivals*, not only when the
                        // contiguous count crosses a multiple of 8: if an early
                        // chunk is missing, `written` freezes (e.g. at 7) and a
                        // written-based report would never fire again, stalling
                        // the sender's window forever. The reported value stays
                        // the contiguous count the sender's window expects.
                        if arrivals % 8 == 0 || written >= last_reported + 8 {
                            last_reported = written;
                            let notice = serde_json::to_vec(&ProgressNotice {
                                tid: tid.clone(),
                                received: written,
                            })
                            .unwrap_or_default();
                            match &progress_pub {
                                Some(p) => {
                                    let _ = p.put(notice).await;
                                }
                                None => {
                                    let _ = session.put(keys::progress(&tid), notice).await;
                                }
                            }
                        }
                        // UI progress at most every 100ms (plus the final
                        // tick): per-chunk events flooded the UI channel
                        // and cost scheduling time on the hot path.
                        if last_emit_at.elapsed() >= Duration::from_millis(100)
                            || written + pending.len() as u32 >= total
                        {
                            last_emit_at = tokio::time::Instant::now();
                            let done_bytes =
                                (written_bytes + pending_bytes).min(meta.total_bytes);
                            let (speed_bps, eta_secs) =
                                tracker.sample(done_bytes, meta.total_bytes);
                            self.emit(EngineEvent::Progress {
                                tid: tid.clone(),
                                label: format!("接收 {}", meta.display_name),
                                done_chunks: written + pending.len() as u32,
                                total_chunks: total,
                                done_bytes,
                                total_bytes: meta.total_bytes,
                                speed_bps,
                                eta_secs,
                            });
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {
                        if self.recv_abort.load(Ordering::SeqCst) {
                            failed = Some(format!("已取消接收「{}」", meta.display_name));
                            break 'stream;
                        }
                    }
                }
            }
            drop(writers);
            if let Some(msg) = failed {
                if self.recv_abort.load(Ordering::SeqCst) {
                    let _ = session
                        .put(
                            keys::ack(&tid),
                            serde_json::to_vec(&AckNotice {
                                tid: tid.clone(),
                                ok: false,
                                error: Some("接收方已取消传输".into()),
                            })
                            .unwrap_or_default(),
                        )
                        .await;
                }
                let _ = std::fs::remove_dir_all(&root);
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: msg,
                });
                return;
            }
            let digest = hex::encode(hasher.finalize());
            let hash_mismatch = !meta.sha256.is_empty() && digest != meta.sha256;
            if hash_mismatch || written_bytes != meta.total_bytes {
                let verify_err = if hash_mismatch {
                    format!("sha256 不一致: got {digest}")
                } else {
                    format!("字节数不一致: got {written_bytes}/{}", meta.total_bytes)
                };
                let _ = std::fs::remove_dir_all(&root);
                let _ = session
                    .put(
                        keys::ack(&tid),
                        serde_json::to_vec(&AckNotice {
                            tid: tid.clone(),
                            ok: false,
                            error: Some(verify_err),
                        })
                        .unwrap_or_default(),
                    )
                    .await;
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: format!("接收 {} 校验失败（文件损坏）", meta.display_name),
                });
                return;
            }
            let _ = session
                .put(
                    keys::ack(&tid),
                    serde_json::to_vec(&AckNotice {
                        tid: tid.clone(),
                        ok: true,
                        error: None,
                    })
                    .unwrap_or_default(),
                )
                .await;
            self.emit(EngineEvent::Completed {
                tid: tid.clone(),
                kind: meta.kind,
                saved_path: root,
                from_name: meta.from_name.clone(),
                display_name: meta.display_name.clone(),
                total_bytes: meta.total_bytes,
            });
            return;
        }

        let dir = self.config.download_dir.clone();
        let _ = std::fs::create_dir_all(&dir);
        let part_path = dir.join(format!(".maoshan-incoming-{tid}.part"));
        let mut out = match std::fs::File::create(&part_path) {
            Ok(f) => f,
            Err(e) => {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: e.to_string(),
                });
                return;
            }
        };

        let total = meta.chunk_count.max(1);
        let mut pending: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
        let mut next_write: u32 = 0;
        let mut written: u32 = 0;
        let mut arrivals: u32 = 0;
        let mut last_reported: u32 = 0;
        let mut written_bytes: u64 = 0;
        let mut pending_bytes: u64 = 0;
        let mut hasher = Sha256::new();
        let mut tracker = RateTracker::new();
        let mut cancelled: Option<String> = None;
        self.emit(EngineEvent::Progress {
            tid: tid.clone(),
            label: format!("接收 {}", meta.display_name),
            done_chunks: 0,
            total_chunks: total,
            done_bytes: 0,
            total_bytes: meta.total_bytes,
            speed_bps: 0,
            eta_secs: 0,
        });
        let mut idle_deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        let mut last_emit_at = tokio::time::Instant::now();
        while written < total {
            tokio::select! {
                biased;
                maybe_ack = async {
                    match &ack_sub {
                        Some(s) => s.recv_async().await.ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(sample) = &maybe_ack {
                        if let Ok(a) =
                            serde_json::from_slice::<AckNotice>(&sample.payload().to_bytes())
                        {
                            if a.tid == tid && !a.ok {
                                cancelled = Some(format!(
                                    "发送方已取消传输「{}」",
                                    meta.display_name
                                ));
                                break;
                            }
                        }
                    }
                }
                maybe_done = async {
                    match &done_sub {
                        Some(s) => s.recv_async().await.ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    if maybe_done.is_some() {
                        // Sender's first pass is done but chunks are missing:
                        // ask it to retransmit exactly the missing seqs.
                        let missing: Vec<u32> = (next_write..total)
                            .filter(|s| !pending.contains_key(s))
                            .collect();
                        if !missing.is_empty() {
                            let _ = session
                                .put(
                                    keys::nack(&tid),
                                    serde_json::to_vec(&NackNotice {
                                        tid: tid.clone(),
                                        missing,
                                    })
                                    .unwrap_or_default(),
                                )
                                .await;
                        }
                        idle_deadline =
                            tokio::time::Instant::now() + Duration::from_secs(180);
                    }
                }
                chunk_res = tokio::time::timeout_at(idle_deadline, chunk_sub.recv_async()) => {
                    if self.recv_abort.load(Ordering::SeqCst) {
                        cancelled = Some(format!("已取消接收「{}」", meta.display_name));
                        break;
                    }
                    let sample = match chunk_res {
                        Ok(Ok(s)) => s,
                        _ => {
                            self.emit(EngineEvent::Failed {
                                tid: Some(tid.clone()),
                                message: format!(
                                    "接收 {} 超时（已收到 {written}/{total} 块）",
                                    meta.display_name
                                ),
                            });
                            let _ = std::fs::remove_file(&part_path);
                            return;
                        }
                    };
                    idle_deadline =
                        tokio::time::Instant::now() + Duration::from_secs(180);
                    let payload = sample.payload().to_bytes();
                    // Payload header: seq (u32 BE) || nonce || ciphertext.
                    if payload.len() < 4 {
                        continue;
                    }
                    let seq = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    match decrypt_chunk(&session_key, &tid, seq, &payload[4..]) {
                        Ok(pt) => {
                            // Ignore duplicates of already-written chunks
                            // (retransmits racing the first pass).
                            if seq >= next_write {
                                if !pending.contains_key(&seq) {
                                    arrivals += 1;
                                    pending_bytes += pt.len() as u64;
                                } else if let Some(old) = pending.get(&seq) {
                                    pending_bytes =
                                        pending_bytes + pt.len() as u64 - old.len() as u64;
                                }
                                pending.insert(seq, pt);
                            }
                        }
                        Err(e) => {
                            self.emit(EngineEvent::Failed {
                                tid: Some(tid.clone()),
                                message: e.to_string(),
                            });
                            let _ = std::fs::remove_file(&part_path);
                            return;
                        }
                    }
                    while let Some(pt) = pending.remove(&next_write) {
                        pending_bytes -= pt.len() as u64;
                        written_bytes += pt.len() as u64;
                        if !meta.sha256.is_empty() {
                            hasher.update(&pt);
                        }
                        if out.write_all(&pt).is_err() {
                            self.emit(EngineEvent::Failed {
                                tid: Some(tid.clone()),
                                message: "写入下载文件失败".into(),
                            });
                            return;
                        }
                        next_write += 1;
                        written += 1;
                    }
                    // Report every 8 arrivals (see folder branch): with an
                    // early chunk missing, `written` freezes and a
                    // written-based condition would starve the sender.
                    if arrivals % 8 == 0 || written >= last_reported + 8 {
                        last_reported = written;
                        let notice = serde_json::to_vec(&ProgressNotice {
                            tid: tid.clone(),
                            received: written,
                        })
                        .unwrap_or_default();
                        match &progress_pub {
                            Some(p) => {
                                let _ = p.put(notice).await;
                            }
                            None => {
                                let _ = session.put(keys::progress(&tid), notice).await;
                            }
                        }
                    }
                    // Report unique chunks received (written + buffered),
                    // so the bar advances even when an early chunk is
                    // missing and later ones are buffered out of order.
                    if last_emit_at.elapsed() >= Duration::from_millis(100)
                        || written + pending.len() as u32 >= total
                    {
                        last_emit_at = tokio::time::Instant::now();
                        let done_bytes =
                            (written_bytes + pending_bytes).min(meta.total_bytes);
                        let (speed_bps, eta_secs) =
                            tracker.sample(done_bytes, meta.total_bytes);
                        self.emit(EngineEvent::Progress {
                            tid: tid.clone(),
                            label: format!("接收 {}", meta.display_name),
                            done_chunks: written + pending.len() as u32,
                            total_chunks: total,
                            done_bytes,
                            total_bytes: meta.total_bytes,
                            speed_bps,
                            eta_secs,
                        });
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if self.recv_abort.load(Ordering::SeqCst) {
                        cancelled = Some(format!("已取消接收「{}」", meta.display_name));
                        break;
                    }
                }
            }
        }
        drop(out);
        if let Some(msg) = cancelled {
            let _ = std::fs::remove_file(&part_path);
            if self.recv_abort.load(Ordering::SeqCst) {
                let _ = session
                    .put(
                        keys::ack(&tid),
                        serde_json::to_vec(&AckNotice {
                            tid: tid.clone(),
                            ok: false,
                            error: Some("接收方已取消传输".into()),
                        })
                        .unwrap_or_default(),
                    )
                    .await;
            }
            self.emit(EngineEvent::Failed {
                tid: Some(tid.clone()),
                message: msg,
            });
            return;
        }

        // Integrity: verify the signed meta digest when the sender
        // provided one (older senders, staged text/clipboard); new
        // streamed senders omit it and rely on per-chunk AEAD plus the
        // exact byte count. Hash computed incrementally while writing,
        // only when a digest is expected — no second full read.
        let digest = hex::encode(hasher.finalize());
        let hash_mismatch = !meta.sha256.is_empty() && digest != meta.sha256;
        if hash_mismatch || written_bytes != meta.total_bytes {
            let verify_err = if hash_mismatch {
                format!("sha256 不一致: got {digest}")
            } else {
                format!("字节数不一致: got {written_bytes}/{}", meta.total_bytes)
            };
            let _ = std::fs::remove_file(&part_path);
            let _ = session
                .put(
                    keys::ack(&tid),
                    serde_json::to_vec(&AckNotice {
                        tid: tid.clone(),
                        ok: false,
                        error: Some(verify_err),
                    })
                    .unwrap_or_default(),
                )
                .await;
            self.emit(EngineEvent::Failed {
                tid: Some(tid.clone()),
                message: format!("接收 {} 校验失败（文件损坏）", meta.display_name),
            });
            return;
        }

        let saved_path = match meta.kind {
            ShareKind::Folder => match unpack_folder_tar(&part_path, &meta.display_name, &dir) {
                Ok(p) => {
                    let _ = std::fs::remove_file(&part_path);
                    p
                }
                Err(e) => {
                    // Keep the archive in the download dir on unpack failure
                    // instead of discarding the whole transfer.
                    let dest = unique_path(&dir, &meta.display_name);
                    if std::fs::rename(&part_path, &dest).is_err() {
                        let _ = std::fs::copy(&part_path, &dest);
                        let _ = std::fs::remove_file(&part_path);
                    }
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!("解包文件夹失败，已保留压缩包：{}（{e}）", dest.display()),
                    });
                    return;
                }
            },
            _ => {
                let dest = unique_path(&dir, &meta.display_name);
                if std::fs::rename(&part_path, &dest).is_err() {
                    let _ = std::fs::copy(&part_path, &dest);
                    let _ = std::fs::remove_file(&part_path);
                }
                dest
            }
        };

        let _ = session
            .put(
                keys::ack(&tid),
                serde_json::to_vec(&AckNotice {
                    tid: tid.clone(),
                    ok: true,
                    error: None,
                })
                .unwrap_or_default(),
            )
            .await;
        self.emit(EngineEvent::Completed {
            tid: tid.clone(),
            kind: meta.kind,
            saved_path,
            from_name: meta.from_name.clone(),
            display_name: meta.display_name.clone(),
            total_bytes: meta.total_bytes,
        });
    }

    /// Sender side: for each item, stage -> meta -> hello -> encrypted chunks -> done/ack.
    async fn send_items(
        self: Arc<Self>,
        session: zenoh::Session,
        device_id: String,
        items: Vec<ShareItem>,
    ) {
        let target_name = self
            .devices
            .lock()
            .await
            .get(&device_id)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| device_id.clone());

        // Fresh abort flag for this send session (manual Cancel sets it).
        self.send_abort.store(false, Ordering::SeqCst);
        for item in items {
            if self.send_abort.load(Ordering::SeqCst) {
                break;
            }
            self.emit(EngineEvent::Status(format!(
                "正在准备「{}」…",
                item.display_name()
            )));
            let mut staged: Option<maoshan_core::protocol::StagedPayload> = None;
            let mut direct_path: Option<PathBuf> = None;
            let mut folder_files: Option<Vec<FolderFile>> = None;
            let mut manifest: Vec<maoshan_core::model::ManifestEntry> = Vec::new();
            let (kind, display_name, total_bytes, sha256) = match &item {
                ShareItem::Folder(root) => {
                    // Streamed folder transfer: recursively collect files
                    // (stat only). No pre-hash pass and no temporary tar,
                    // so preparation is near-instant even for tens of GB.
                    // meta.sha256 stays empty: chunks are AEAD-authenticated
                    // and a serial SHA-256 pass capped speed at ~200MB/s.
                    let root = root.clone();
                    let folder_name = root
                        .file_name()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "folder".into());
                    let prepared = {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            tokio::task::spawn_blocking(move || collect_folder_files(&root))
                                .await
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            Ok(collect_folder_files(&root))
                        }
                    };
                    match prepared {
                        Ok(files) => {
                            let total: u64 = files.iter().map(|f| f.size).sum();
                            manifest = files
                                .iter()
                                .map(|f| maoshan_core::model::ManifestEntry {
                                    name: f.rel.clone(),
                                    size: f.size,
                                })
                                .collect();
                            let name = folder_name;
                            folder_files = Some(files);
                            (ShareKind::Folder, name, total, String::new())
                        }
                        Err(e) => {
                            self.emit(EngineEvent::Failed {
                                tid: None,
                                message: format!("准备发送失败: {e}"),
                            });
                            continue;
                        }
                    }
                }
                ShareItem::File(p) => {
                    // Send the file in place without pre-hashing it (see
                    // Folder arm); meta.sha256 stays empty.
                    match std::fs::metadata(p) {
                        Ok(md) => {
                            direct_path = Some(p.clone());
                            (
                                ShareKind::File,
                                item.display_name(),
                                md.len(),
                                String::new(),
                            )
                        }
                        Err(e) => {
                            self.emit(EngineEvent::Failed {
                                tid: None,
                                message: format!("准备发送失败: {e}"),
                            });
                            continue;
                        }
                    }
                }
                _ => {
                    let staged_result = {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            tokio::task::spawn_blocking({
                                let item = item.clone();
                                move || stage(&item)
                            })
                            .await
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            Ok(stage(&item))
                        }
                    };
                    match staged_result {
                        Ok(Ok(s)) => {
                            let v = (
                                s.kind,
                                s.display_name.clone(),
                                s.total_bytes,
                                s.sha256.clone(),
                            );
                            staged = Some(s);
                            v
                        }
                        Ok(Err(e)) => {
                            self.emit(EngineEvent::Failed {
                                tid: None,
                                message: format!("准备发送失败: {e}"),
                            });
                            continue;
                        }
                        Err(e) => {
                            self.emit(EngineEvent::Failed {
                                tid: None,
                                message: format!("准备发送失败: {e}"),
                            });
                            continue;
                        }
                    }
                }
            };
            let cleanup_paths: Vec<PathBuf> = staged
                .as_ref()
                .map(|s| s.cleanup.clone())
                .unwrap_or_default();
            let staged_path: Option<PathBuf> =
                staged.as_ref().map(|s| s.path.clone()).or(direct_path);

            let tid = uuid::Uuid::new_v4().to_string();
            let eph = match EphemeralKey::generate() {
                Ok(e) => e,
                Err(e) => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid),
                        message: e.to_string(),
                    });
                    continue;
                }
            };
            let total_chunks =
                ((total_bytes + CHUNK_SIZE as u64 - 1) / CHUNK_SIZE as u64).max(1) as u32;
            let mut meta = TransferMeta {
                tid: tid.clone(),
                from_id: self.config.device_id.clone(),
                from_name: self.config.device_name.clone(),
                from_fingerprint: self.identity.fingerprint(),
                from_identity_pubkey: self.identity.public_key_b64(),
                kind,
                display_name: display_name.clone(),
                total_bytes,
                chunk_count: total_chunks,
                sha256: sha256.clone(),
                ephemeral_pubkey: eph.public_b64(),
                signature: String::new(),
                manifest: manifest.clone(),
            };
            meta.signature = self.identity.sign(&meta.canonical_bytes());

            let hello_sub = match session.declare_subscriber(keys::hello(&tid)).await {
                Ok(s) => s,
                Err(e) => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid),
                        message: e.to_string(),
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
            };
            let ack_sub = session.declare_subscriber(keys::ack(&tid)).await.ok();
            // Second ack subscription owned by the progress task during the
            // first pass, to catch a receiver-cancel notice promptly.
            let ack_watch_sub = session.declare_subscriber(keys::ack(&tid)).await.ok();
            let progress_sub = session.declare_subscriber(keys::progress(&tid)).await.ok();
            let nack_sub = session.declare_subscriber(keys::nack(&tid)).await.ok();

            self.emit(EngineEvent::Status(format!(
                "等待 {} 接受「{}」…",
                target_name, display_name
            )));
            let _ = session
                .put(
                    keys::meta(&tid),
                    serde_json::to_vec(&meta).unwrap_or_default(),
                )
                .await;

            // Wait for the receiver's hello (directed addressing via the
            // transfer-scoped key; the receiver also filters on tid).
            // Polls the manual-cancel flag every 200ms while waiting.
            enum HelloWait {
                Reply(HelloReply),
                Cancelled,
                Timeout,
            }
            let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(120);
            let hello_wait = loop {
                tokio::select! {
                    biased;
                    sample = hello_sub.recv_async() => {
                        match sample {
                            Ok(sample) => {
                                let p = sample.payload().to_bytes();
                                if let Ok(h) = serde_json::from_slice::<HelloReply>(&p) {
                                    if h.tid == tid {
                                        break HelloWait::Reply(h);
                                    }
                                }
                            }
                            Err(_) => break HelloWait::Timeout,
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {
                        if self.send_abort.load(Ordering::SeqCst) {
                            break HelloWait::Cancelled;
                        }
                        if tokio::time::Instant::now() >= hello_deadline {
                            break HelloWait::Timeout;
                        }
                    }
                }
            };
            let hello: HelloReply = match hello_wait {
                HelloWait::Reply(h) => h,
                HelloWait::Cancelled => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!("已取消发送「{}」", display_name),
                    });
                    cleanup(&cleanup_paths);
                    break;
                }
                HelloWait::Timeout => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!("{} 未响应「{}」", target_name, display_name),
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
            };
            if !hello.accept {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: format!(
                        "{} 拒绝了「{}」{}",
                        target_name,
                        display_name,
                        hello.reason.map(|r| format!("（{r}）")).unwrap_or_default()
                    ),
                });
                cleanup(&cleanup_paths);
                continue;
            }
            let Some(peer_eph) = hello.ephemeral_pubkey else {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: "对方未返回握手密钥".into(),
                });
                cleanup(&cleanup_paths);
                continue;
            };
            let session_key = match eph.session_key(&peer_eph, &tid) {
                Ok(k) => k,
                Err(e) => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: e.to_string(),
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
            };

            // Multipath send: one main-session lane plus up to three
            // auxiliary sessions bound to additional same-subnet NIC
            // pairs. Lane workers steal chunk indices from a shared
            // counter (work-stealing, NOT round-robin): a fast lane
            // completes more chunks, a slow lane fewer, so no single
            // lane can stall the stream the way seq%lane striping did.
            // The receiver already reassembles out-of-order chunks.
            // CongestionControl::Block on every lane publisher: `put`
            // waits instead of silently dropping when queues fill.
            let mut lane_pubs: Vec<Arc<Option<zenoh::pubsub::Publisher<'static>>>> =
                vec![Arc::new(
                    session
                        .declare_publisher(keys::chunk_data(&tid))
                        .congestion_control(zenoh::qos::CongestionControl::Block)
                        .await
                        .ok(),
                )];
            let mut aux_sessions: Vec<zenoh::Session> = Vec::new();
            if total_bytes >= 4 * 1024 * 1024 {
                if let Some(target) = self.devices.lock().await.get(&device_id).cloned() {
                    // Skip the first pair: the main session likely uses it.
                    // All aux lanes share one 2s matching budget; a lane whose
                    // subscription route is not established in time is skipped
                    // (its chunks would be dropped unseen by the receiver).
                    let match_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                    let pairs = lane_pairs(&nic::local_addresses(), &target);
                    eprintln!("[maoshan] lane pairs for {target_name}: {}", pairs.len());
                    for (lip, rep) in pairs.into_iter().skip(1).take(3) {
                        let opened = tokio::time::timeout(
                            Duration::from_secs(5),
                            zenoh::open(aux_session_config(lip, &rep)),
                        )
                        .await;
                        eprintln!("[maoshan] aux lane {lip} -> {rep}: open={}", opened.is_ok());
                        if let Ok(Ok(s)) = opened {
                            if let Ok(p) = s
                                .declare_publisher(keys::chunk_data(&tid))
                                .congestion_control(zenoh::qos::CongestionControl::Block)
                                .await
                            {
                                let remain = match_deadline
                                    .checked_duration_since(tokio::time::Instant::now())
                                    .unwrap_or(Duration::ZERO);
                                let matched = publisher_is_matched(&p, remain).await;
                                eprintln!("[maoshan] aux lane {lip} -> {rep}: matched={matched}");
                                if matched {
                                    aux_sessions.push(s);
                                    lane_pubs.push(Arc::new(Some(p)));
                                }
                            }
                        }
                    }
                }
            }
            eprintln!(
                "[maoshan] multilane send: {} lane(s) for {} ({} bytes)",
                lane_pubs.len(),
                display_name,
                total_bytes
            );
            // Shared send state: receiver contiguous progress (flow-control
            // window + stall detection), work-stealing counter, abort flag.
            // With no progress subscriber (declare failed) the window is
            // disabled via the i64::MAX/2 sentinel.
            let window_state = Arc::new(Mutex::new((
                if progress_sub.is_some() {
                    -1i64
                } else {
                    i64::MAX / 2
                },
                tokio::time::Instant::now(),
                // Set when the receiver cancels (AckNotice ok=false): lanes
                // unblock and the send fails fast with this reason.
                None::<String>,
            )));
            let next_seq = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let sent_chunks = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let sent_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let send_abort = self.send_abort.clone();
            let folder_arc: Option<Arc<[FolderFile]>> =
                folder_files.as_ref().map(|f| Arc::from(f.as_slice()));
            // Progress task: drains receiver notices into window_state and
            // emits throttled UI progress from the shared counters.
            let progress_handle = progress_sub.map(|ps| {
                let window_state = window_state.clone();
                let sent_chunks = sent_chunks.clone();
                let sent_bytes = sent_bytes.clone();
                let engine = self.clone();
                let tid2 = tid.clone();
                let label = format!("发送 {}", display_name);
                let ack_watch = ack_watch_sub;
                tokio::spawn(async move {
                    let mut tracker = RateTracker::new();
                    let mut tick = tokio::time::interval(Duration::from_millis(100));
                    loop {
                        tokio::select! {
                            biased;
                            sample = async {
                                match &ack_watch {
                                    Some(s) => s.recv_async().await.ok(),
                                    None => std::future::pending().await,
                                }
                            } => {
                                if let Some(sample) = sample {
                                    let p = sample.payload().to_bytes();
                                    if let Ok(a) = serde_json::from_slice::<AckNotice>(&p) {
                                        if a.tid == tid2 && !a.ok {
                                            let mut st = window_state.lock().await;
                                            st.0 = i64::MAX / 2;
                                            st.2 = Some(
                                                a.error
                                                    .unwrap_or_else(|| "接收方已取消传输".into()),
                                            );
                                        }
                                    }
                                }
                            }
                            sample = ps.recv_async() => {
                                match sample {
                                    Ok(sample) => {
                                        let p = sample.payload().to_bytes();
                                        if let Ok(n) = serde_json::from_slice::<ProgressNotice>(&p) {
                                            if n.tid == tid2 {
                                                let mut st = window_state.lock().await;
                                                st.0 = n.received as i64;
                                                st.1 = tokio::time::Instant::now();
                                            }
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            _ = tick.tick() => {
                                let done = sent_chunks.load(Ordering::Relaxed);
                                if done > 0 {
                                    let done_bytes = sent_bytes.load(Ordering::Relaxed);
                                    let (speed_bps, eta_secs) =
                                        tracker.sample(done_bytes, total_bytes);
                                    engine.emit(EngineEvent::Progress {
                                        tid: tid2.clone(),
                                        label: label.clone(),
                                        done_chunks: done.min(total_chunks as u64) as u32,
                                        total_chunks,
                                        done_bytes,
                                        total_bytes,
                                        speed_bps,
                                        eta_secs,
                                    });
                                }
                            }
                        }
                    }
                })
            });
            // Lane workers: claim -> window-wait -> read_at -> encrypt -> put.
            let mut lane_handles = Vec::new();
            for lane_pub in lane_pubs.iter() {
                let lane_pub = lane_pub.clone();
                let window_state = window_state.clone();
                let next_seq = next_seq.clone();
                let sent_chunks = sent_chunks.clone();
                let sent_bytes = sent_bytes.clone();
                let send_abort = send_abort.clone();
                let folder_arc = folder_arc.clone();
                let session_key = session_key;
                let tid = tid.clone();
                let session = session.clone();
                let staged_path = staged_path.clone();
                lane_handles.push(tokio::spawn(async move {
                    let mut buf = vec![0u8; CHUNK_SIZE];
                    let mut msg: Vec<u8> = Vec::with_capacity(CHUNK_SIZE + 32);
                    let mut lane_file: Option<std::fs::File> = match &folder_arc {
                        None => Some(
                            std::fs::File::open(staged_path.as_deref().unwrap_or(Path::new("")))
                                .map_err(|e| e.to_string())?,
                        ),
                        Some(_) => None,
                    };
                    loop {
                        if send_abort.load(Ordering::SeqCst) {
                            return Err("发送已取消".to_string());
                        }
                        let seq = next_seq.fetch_add(1, Ordering::SeqCst);
                        if seq >= total_chunks {
                            break;
                        }
                        // Window of 64 chunks (64MB at 1MB/chunk) bounds
                        // claimed-but-unconfirmed chunks. A lane holding a
                        // beyond-window seq waits here; earlier claims are
                        // already in flight on other lanes and will advance
                        // the receiver's contiguous progress. No progress
                        // for 60s means the receiver is gone.
                        loop {
                            let (prog, at) = {
                                let st = window_state.lock().await;
                                (st.0, st.1)
                            };
                            if (seq as i64) - prog <= 64 {
                                break;
                            }
                            if at.elapsed() > Duration::from_secs(60) {
                                return Err(format!(
                                    "等待接收端进度超时（已发送 {} 块），对方可能已离线或无响应",
                                    sent_chunks.load(Ordering::Relaxed)
                                ));
                            }
                            if send_abort.load(Ordering::SeqCst) {
                                return Err("发送已取消".to_string());
                            }
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let offset = seq as u64 * CHUNK_SIZE as u64;
                        let n = match (&folder_arc, &mut lane_file) {
                            (Some(files), _) => read_range(Some(files), None, offset, &mut buf)?,
                            (None, Some(f)) => read_at_full(f, offset, &mut buf)?,
                            (None, None) => unreachable!(),
                        };
                        let ct = encrypt_chunk(&session_key, &tid, seq, &buf[..n])
                            .map_err(|e| e.to_string())?;
                        msg.clear();
                        msg.extend_from_slice(&seq.to_be_bytes());
                        msg.extend_from_slice(&ct);
                        match &*lane_pub {
                            Some(p) => p.put(&msg).await.map_err(|e| e.to_string())?,
                            None => session
                                .put(keys::chunk_data(&tid), &msg)
                                .await
                                .map_err(|e| e.to_string())?,
                        }
                        sent_chunks.fetch_add(1, Ordering::Relaxed);
                        sent_bytes.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Ok(())
                }));
            }
            let mut send_result: Result<(), String> = Ok(());
            for h in lane_handles {
                match h.await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        send_abort.store(true, Ordering::SeqCst);
                        if send_result.is_ok() {
                            send_result = Err(e);
                        }
                    }
                    Err(e) => {
                        send_abort.store(true, Ordering::SeqCst);
                        if send_result.is_ok() {
                            send_result = Err(format!("发送任务失败: {e}"));
                        }
                    }
                }
            }
            if let Some(h) = progress_handle {
                h.abort();
            }
            if let Err(msg) = send_result {
                if send_abort.load(Ordering::SeqCst) {
                    // Notify the receiver so it discards the partial file
                    // immediately instead of waiting out its idle timeout.
                    let _ = session
                        .put(
                            keys::ack(&tid),
                            serde_json::to_vec(&AckNotice {
                                tid: tid.clone(),
                                ok: false,
                                error: Some("发送方已取消传输".into()),
                            })
                            .unwrap_or_default(),
                        )
                        .await;
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!("已取消发送「{}」", display_name),
                    });
                    cleanup(&cleanup_paths);
                    break;
                }
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: msg,
                });
                cleanup(&cleanup_paths);
                continue;
            }
            if let Some(reason) = window_state.lock().await.2.clone() {
                self.emit(EngineEvent::Failed {
                    tid: Some(tid.clone()),
                    message: format!("{reason}「{}」", display_name),
                });
                cleanup(&cleanup_paths);
                continue;
            }
            self.emit(EngineEvent::Progress {
                tid: tid.clone(),
                label: format!("发送 {}", display_name),
                done_chunks: total_chunks,
                total_chunks,
                done_bytes: total_bytes,
                total_bytes,
                speed_bps: 0,
                eta_secs: 0,
            });

            // Done/ack handshake with NACK retransmission rounds: if the
            // receiver reports missing chunks, resend exactly those.
            enum Outcome {
                Ack(bool, Option<String>),
                Nack(Vec<u32>),
                Timeout,
                Cancelled,
            }
            let mut outcome = Outcome::Timeout;
            for _round in 0..=5u32 {
                let _ = session
                    .put(
                        keys::done(&tid),
                        serde_json::to_vec(&DoneNotice {
                            tid: tid.clone(),
                            sha256: sha256.clone(),
                            chunk_count: total_chunks,
                        })
                        .unwrap_or_default(),
                    )
                    .await;
                outcome = tokio::time::timeout(Duration::from_secs(60), async {
                    loop {
                        tokio::select! {
                            biased;
                            sample = async {
                                match &ack_sub {
                                    Some(s) => s.recv_async().await.ok(),
                                    None => std::future::pending().await,
                                }
                            } => {
                                if let Some(sample) = sample {
                                    let p = sample.payload().to_bytes();
                                    if let Ok(a) = serde_json::from_slice::<AckNotice>(&p) {
                                        if a.tid == tid {
                                            return Outcome::Ack(a.ok, a.error);
                                        }
                                    }
                                }
                            }
                            sample = async {
                                match &nack_sub {
                                    Some(s) => s.recv_async().await.ok(),
                                    None => std::future::pending().await,
                                }
                            } => {
                                if let Some(sample) = sample {
                                    let p = sample.payload().to_bytes();
                                    if let Ok(n) = serde_json::from_slice::<NackNotice>(&p) {
                                        if n.tid == tid {
                                            return Outcome::Nack(n.missing);
                                        }
                                    }
                                }
                            }
                            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                                if send_abort.load(Ordering::SeqCst) {
                                    return Outcome::Cancelled;
                                }
                            }
                        }
                    }
                })
                .await
                .unwrap_or(Outcome::Timeout);
                match &outcome {
                    Outcome::Nack(missing) => {
                        // Last round: do not resend into the void without a
                        // following Done/Ack exchange to confirm arrival.
                        if _round == 5 {
                            break;
                        }
                        // Retransmit missing chunks from the staged file.
                        let resend: Result<(), String> = async {
                            let mut buf = vec![0u8; CHUNK_SIZE];
                            for (idx, seq) in missing.clone().into_iter().enumerate() {
                                let n = read_range(
                                    folder_files.as_deref(),
                                    staged_path.as_deref(),
                                    seq as u64 * CHUNK_SIZE as u64,
                                    &mut buf,
                                )?;
                                let ct = encrypt_chunk(&session_key, &tid, seq, &buf[..n])
                                    .map_err(|e| e.to_string())?;
                                let mut msg = Vec::with_capacity(4 + ct.len());
                                msg.extend_from_slice(&seq.to_be_bytes());
                                msg.extend_from_slice(&ct);
                                // Spread retransmits across lanes (sequential
                                // task, so this is just publisher rotation).
                                let lane = &lane_pubs[idx % lane_pubs.len()];
                                match &**lane {
                                    Some(p) => p.put(&msg).await.map_err(|e| e.to_string())?,
                                    None => session
                                        .put(keys::chunk_data(&tid), &msg)
                                        .await
                                        .map_err(|e| e.to_string())?,
                                }
                            }
                            Ok(())
                        }
                        .await;
                        if let Err(msg) = resend {
                            outcome = Outcome::Ack(false, None);
                            let _ = msg;
                            break;
                        }
                    }
                    _ => break,
                }
            }
            for aux in &aux_sessions {
                let _ = aux.close().await;
            }
            // Only an explicit Ack(true) counts as delivered. Reporting
            // success on timeout / exhausted NACK rounds made the sender
            // show 已发送 while the receiver was still missing chunks and
            // eventually timed out and discarded the partial file.
            match &outcome {
                Outcome::Ack(true, _) => {}
                Outcome::Ack(false, err) => {
                    let message = match err {
                        Some(e) => format!("{e}「{}」", display_name),
                        None => format!("接收端校验失败：{}", display_name),
                    };
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message,
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
                Outcome::Cancelled => {
                    let _ = session
                        .put(
                            keys::ack(&tid),
                            serde_json::to_vec(&AckNotice {
                                tid: tid.clone(),
                                ok: false,
                                error: Some("发送方已取消传输".into()),
                            })
                            .unwrap_or_default(),
                        )
                        .await;
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!("已取消发送「{}」", display_name),
                    });
                    cleanup(&cleanup_paths);
                    break;
                }
                Outcome::Nack(missing) => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!(
                            "接收端仍缺少 {} 块，「{}」未能完整送达",
                            missing.len(),
                            display_name
                        ),
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
                Outcome::Timeout => {
                    self.emit(EngineEvent::Failed {
                        tid: Some(tid.clone()),
                        message: format!(
                            "未收到 {} 对「{}」的接收确认，无法确认送达",
                            target_name, display_name
                        ),
                    });
                    cleanup(&cleanup_paths);
                    continue;
                }
            }
            self.emit(EngineEvent::Sent {
                tid: tid.clone(),
                kind: kind,
                display_name: display_name.clone(),
                to_name: target_name.clone(),
                total_bytes: total_bytes,
                source_path: match &item {
                    ShareItem::File(p) | ShareItem::Folder(p) => p.clone(),
                    _ => PathBuf::new(),
                },
            });
            self.emit(EngineEvent::Status(format!(
                "已发送「{}」给 {}",
                display_name, target_name
            )));
            cleanup(&cleanup_paths);
        }
    }
}

/// Fill `buf` from `f` at `offset` (looping over short reads) so chunk
/// seq -> byte offset mapping stays exact for work-stealing lanes.
fn read_at_full(f: &mut std::fs::File, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
    f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = f.read(&mut buf[filled..]).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// Read `buf.len()` bytes at global `offset` from either a staged single
/// file or a concatenated folder file list (used for NACK retransmits).
fn read_range(
    files: Option<&[FolderFile]>,
    single: Option<&Path>,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, String> {
    if let Some(files) = files {
        let mut remaining = offset;
        let mut filled = 0usize;
        for f in files {
            if remaining >= f.size {
                remaining -= f.size;
                continue;
            }
            let mut file = std::fs::File::open(&f.path).map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(remaining))
                .map_err(|e| e.to_string())?;
            while filled < buf.len() {
                let n = file.read(&mut buf[filled..]).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled >= buf.len() {
                break;
            }
            remaining = 0;
        }
        Ok(filled)
    } else {
        let mut file =
            std::fs::File::open(single.unwrap_or(Path::new(""))).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        file.read(buf).map_err(|e| e.to_string())
    }
}

fn cleanup(paths: &[PathBuf]) {
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}

fn resolve_identity(config: &EngineConfig) -> Result<Identity, String> {
    if let Some(seed) = config.identity_seed {
        return Ok(Identity::from_seed(seed));
    }
    if let Some(path) = &config.identity_path {
        return Identity::load_or_create(path).map_err(|e| e.to_string());
    }
    // Fallback: derive deterministically from device id (tests / ephemeral use).
    let mut h = Sha256::new();
    h.update(b"maoshan-ephemeral|");
    h.update(config.device_id.as_bytes());
    let seed: [u8; 32] = h.finalize().into();
    Ok(Identity::from_seed(seed))
}

/// Convenience: sha256 hex of bytes (re-exported for callers/tests).
pub fn sha256_hex_of(data: &[u8]) -> String {
    sha256_hex(data)
}

#[cfg(test)]
mod zero_config_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn cfg_json(cfg: &zenoh::Config, key: &str) -> serde_json::Value {
        let s = cfg.get_json(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s))
    }

    #[test]
    fn default_is_zero_config_peer_mesh() {
        let config = EngineConfig::new("test-node", std::env::temp_dir());
        let ips = vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))];
        let cfg = zenoh_config(&config, &ips);

        assert_eq!(cfg_json(&cfg, "mode"), "peer");
        assert_eq!(cfg_json(&cfg, "scouting/multicast/enabled"), true);
        assert_eq!(cfg_json(&cfg, "scouting/gossip/enabled"), true);
        let ac = cfg_json(&cfg, "scouting/multicast/autoconnect");
        let ac = ac.as_array().expect("multicast autoconnect list");
        for want in ["peer", "router", "client"] {
            assert!(
                ac.iter().any(|v| v == want),
                "autoconnect missing {want}: {ac:?}"
            );
        }
        assert_eq!(cfg_json(&cfg, "scouting/gossip/multihop"), true);
        // Listen on the NIC endpoint, failures tolerated.
        let listen = cfg_json(&cfg, "listen/endpoints");
        assert_eq!(listen, serde_json::json!(["tcp/192.168.1.20:17447"]));
        assert_eq!(cfg_json(&cfg, "listen/exit_on_failure"), false);
        assert_eq!(cfg_json(&cfg, "connect/exit_on_failure"), false);
        // No router configured -> no connect endpoints forced.
        assert!(
            cfg.get_json("connect/endpoints").is_err()
                || cfg_json(&cfg, "connect/endpoints")
                    .as_array()
                    .map(|a| a.is_empty())
                    .unwrap_or(true)
        );
    }

    #[test]
    fn router_configured_uses_client_mode() {
        let mut config = EngineConfig::new("test-node", std::env::temp_dir());
        config.router_endpoint = Some("tcp://203.0.113.7:7447".into());
        let ips = vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))];
        let cfg = zenoh_config(&config, &ips);

        // Peers attached to the same router do not route to each other
        // (verified probe); router-attached nodes must be clients.
        assert_eq!(cfg_json(&cfg, "mode"), "client");
        // Scouting stays on: a router on the same LAN is autoconnected too.
        assert_eq!(cfg_json(&cfg, "scouting/multicast/enabled"), true);
        assert_eq!(cfg_json(&cfg, "listen/endpoints"), serde_json::json!([]));
        assert_eq!(
            cfg_json(&cfg, "connect/endpoints"),
            serde_json::json!(["tcp/203.0.113.7:7447"])
        );
        // Unreachable router must not abort session open (background retry).
        assert_eq!(cfg_json(&cfg, "connect/exit_on_failure"), false);
    }

    #[test]
    fn disabled_scouting_with_router_is_client() {
        let mut config = EngineConfig::new("test-node", std::env::temp_dir());
        config.disable_multicast = true;
        config.router_endpoint = Some("tcp/127.0.0.1:7447".into());
        let cfg = zenoh_config(&config, &[]);
        assert_eq!(cfg_json(&cfg, "scouting/multicast/enabled"), false);
        assert_eq!(cfg_json(&cfg, "scouting/gossip/enabled"), false);
        assert_eq!(cfg_json(&cfg, "mode"), "client");
        assert_eq!(cfg_json(&cfg, "listen/endpoints"), serde_json::json!([]));
        assert_eq!(
            cfg_json(&cfg, "connect/endpoints"),
            serde_json::json!(["tcp/127.0.0.1:7447"])
        );
    }

    #[test]
    fn v6_only_uses_ipv6_multicast_scouting() {
        let config = EngineConfig::new("v6-node", std::env::temp_dir());
        let ips = vec!["2409:8a00::1".parse::<std::net::IpAddr>().unwrap()];
        let cfg = zenoh_config(&config, &ips);
        assert_eq!(
            cfg_json(&cfg, "scouting/multicast/address"),
            "[ff02::7446]:7446"
        );
        assert_eq!(
            cfg_json(&cfg, "listen/endpoints"),
            serde_json::json!(["tcp/[2409:8a00::1]:17447"])
        );
    }

    #[test]
    fn multicast_interface_prefers_default_route_then_lan() {
        use std::net::IpAddr;
        let ips: Vec<IpAddr> = [
            "100.94.169.77",     // Tailscale
            "172.28.176.1",      // Hyper-V host adapter
            "192.168.1.11",      // LAN
            "192.168.1.102",     // LAN (second adapter)
            "fd7a:115c:a1e0::1", // Tailscale ULA
            "2409:8a00::1",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        // Default route via LAN -> that exact address.
        assert_eq!(
            pick_multicast_ip(&ips, Some("192.168.1.102".parse().unwrap())),
            Some("192.168.1.102".parse().unwrap())
        );
        // Default route via Tailscale exit node -> ignored, LAN wins.
        assert_eq!(
            pick_multicast_ip(&ips, Some("100.94.169.77".parse().unwrap())),
            Some("192.168.1.11".parse().unwrap())
        );
        // No default-route info -> 192.168.* beats Hyper-V 172.28.*.
        assert_eq!(
            pick_multicast_ip(&ips, None),
            Some("192.168.1.11".parse().unwrap())
        );
        // Only tunnel + ULA + global v6 -> global v6.
        let odd: Vec<IpAddr> = ["100.94.169.77", "fd7a:115c:a1e0::1", "2409:8a00::1"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(
            pick_multicast_ip(&odd, None),
            Some("2409:8a00::1".parse().unwrap())
        );
    }

    #[test]
    fn stale_devices_expire_after_ttl() {
        let mk = |id: &str| DeviceInfo {
            id: id.into(),
            name: id.into(),
            model: "x".into(),
            fingerprint: "f".into(),
            identity_pubkey: "p".into(),
            ips: vec![],
            endpoints: vec![],
            via_router: false,
            capabilities: vec![],
            version: "0.1.0".into(),
        };
        let now = std::time::Instant::now();
        let devices: HashMap<String, DeviceInfo> = ["gone", "fresh", "unstamped"]
            .into_iter()
            .map(|id| (id.to_string(), mk(id)))
            .collect();
        let seen: HashMap<String, std::time::Instant> = [
            ("gone".to_string(), now - DEVICE_SEEN_TTL * 2),
            ("fresh".to_string(), now),
        ]
        .into_iter()
        .collect();
        let mut stale = stale_device_ids(&devices, &seen, now);
        stale.sort();
        assert_eq!(stale, vec!["gone".to_string(), "unstamped".to_string()]);
    }

    #[test]
    fn lane_pairs_match_same_subnet_only() {
        use std::net::IpAddr;
        let remote = DeviceInfo {
            id: "r".into(),
            name: "remote".into(),
            model: "x".into(),
            fingerprint: "f".into(),
            identity_pubkey: "p".into(),
            ips: vec![
                "192.168.1.103".into(),
                "10.0.0.5".into(),
                "192.168.1.104".into(),
            ],
            endpoints: vec![
                "tcp/192.168.1.103:17447".into(),
                "tcp/10.0.0.5:17447".into(),
                "tcp/127.0.0.1:17447".into(), // host mismatch -> skipped
            ],
            via_router: false,
            capabilities: vec![],
            version: "0.1.0".into(),
        };
        let locals: Vec<IpAddr> = vec![
            "192.168.1.200".parse().unwrap(),
            "10.0.0.9".parse().unwrap(),
            "172.16.0.9".parse().unwrap(),
        ];
        let pairs = lane_pairs(&locals, &remote);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0.to_string(), "192.168.1.200");
        assert_eq!(pairs[0].1, "tcp/192.168.1.103:17447");
        assert_eq!(pairs[1].0.to_string(), "10.0.0.9");

        // IPv6: same /64 pairs (bracketed and legacy unbracketed forms),
        // different /64 and link-local are skipped.
        let remote6 = DeviceInfo {
            ips: vec![
                "2409:8a00:1a5c:4c80::1".into(),
                "2409:8a00:1a5c:4c80::2".into(),
                "2409:8a00:9999::9".into(),
                "fe80::1".into(),
            ],
            endpoints: vec![
                "tcp/[2409:8a00:1a5c:4c80::1]:17447".into(),
                "tcp/2409:8a00:1a5c:4c80::2:17447".into(),
                "tcp/[2409:8a00:9999::9]:17447".into(),
                "tcp/[fe80::1]:17447".into(),
            ],
            ..remote.clone()
        };
        let locals6: Vec<IpAddr> = vec![
            "2409:8a00:1a5c:4c80::5".parse().unwrap(),
            "2409:8a00:1a5c:4c80::6".parse().unwrap(),
            "2409:8a00:7777::5".parse().unwrap(),
        ];
        let pairs6 = lane_pairs(&locals6, &remote6);
        assert_eq!(pairs6.len(), 2);
        assert_eq!(pairs6[0].1, "tcp/[2409:8a00:1a5c:4c80::1]:17447");
        assert_eq!(pairs6[1].1, "tcp/[2409:8a00:1a5c:4c80::2]:17447");
    }

    #[test]
    fn display_ip_prefers_interconnectable_address() {
        use std::net::IpAddr;
        // Peer announces sorted IPs: CGNAT + Hyper-V virtual IPs come
        // first numerically, LAN 192.168.x last. Display must pick the
        // same-subnet LAN address, not ips.first().
        let remote = DeviceInfo {
            id: "r".into(),
            name: "remote".into(),
            model: "x".into(),
            fingerprint: "f".into(),
            identity_pubkey: "p".into(),
            ips: vec![
                "100.94.169.77".into(),
                "172.31.192.1".into(),
                "192.168.1.102".into(),
            ],
            endpoints: vec![
                "tcp/100.94.169.77:17447".into(),
                "tcp/172.31.192.1:17447".into(),
                "tcp/192.168.1.102:17447".into(),
            ],
            via_router: false,
            capabilities: vec![],
            version: "0.1.0".into(),
        };
        let locals: Vec<IpAddr> = vec![
            "172.31.192.1".parse().unwrap(), // my own Hyper-V adapter: would falsely pair
            "192.168.1.104".parse().unwrap(), // LAN
            "fd7a:115c:a1e0::1".parse().unwrap(), // Tailscale ULA
        ];
        assert_eq!(display_ip(&locals, &remote), "192.168.1.102");

        // Router-attached peer: no same-subnet pair; show router host.
        let via = DeviceInfo {
            ips: vec!["10.0.0.5".into()],
            endpoints: vec!["tcp/192.168.1.5:7447".into()],
            via_router: true,
            ..remote.clone()
        };
        let lan_only: Vec<IpAddr> = vec!["192.168.1.104".parse().unwrap()];
        assert_eq!(display_ip(&lan_only, &via), "192.168.1.5");

        // No same-subnet pair and not via router: global IPv6 wins when
        // we also have a global IPv6 (routed), over first-sorted CGNAT.
        let remote6 = DeviceInfo {
            ips: vec!["100.94.169.77".into(), "2409:8a00:9999::9".into()],
            endpoints: vec![
                "tcp/100.94.169.77:17447".into(),
                "tcp/[2409:8a00:9999::9]:17447".into(),
            ],
            via_router: false,
            ..remote.clone()
        };
        let locals6: Vec<IpAddr> = vec!["2409:8a00:1a5c:4c80::5".parse().unwrap()];
        assert_eq!(display_ip(&locals6, &remote6), "2409:8a00:9999::9");
    }

    #[test]
    fn reachable_ips_lists_all_reachable_addresses() {
        use std::net::IpAddr;
        let p = |s: &str| s.parse::<IpAddr>().unwrap();
        let ips = [
            "100.94.169.77",
            "172.28.176.1",
            "192.168.1.11",
            "192.168.1.102",
            "fd7a:115c:a1e0::9633:a94d",
            "2409:8a00:9999::1111",
            "2409:8a00:9999::2222",
        ];
        let remote = DeviceInfo {
            id: "r".into(),
            name: "remote".into(),
            model: "x".into(),
            fingerprint: "f".into(),
            identity_pubkey: "p".into(),
            ips: ips.iter().map(|s| s.to_string()).collect(),
            endpoints: ips
                .iter()
                .map(|s| {
                    if s.contains(':') {
                        format!("tcp/[{s}]:17447")
                    } else {
                        format!("tcp/{s}:17447")
                    }
                })
                .collect(),
            via_router: false,
            capabilities: vec![],
            version: "0.1.0".into(),
        };
        // LAN only: both 192.168.1.x are reachable, tunnel/virtual and
        // global-v6 (we have none) are not listed.
        let lan: Vec<IpAddr> = vec![p("192.168.1.50")];
        assert_eq!(
            reachable_ips(&lan, &remote),
            vec![p("192.168.1.11"), p("192.168.1.102")]
        );
        // With a global IPv6 of our own, the peer's global IPv6s append.
        let lan6: Vec<IpAddr> = vec![p("192.168.1.50"), p("2409:8a00:1a5c:4c80::5")];
        assert_eq!(
            reachable_ips(&lan6, &remote),
            vec![
                p("192.168.1.11"),
                p("192.168.1.102"),
                p("2409:8a00:9999::1111"),
                p("2409:8a00:9999::2222"),
            ]
        );
        // On Tailscale too (own 100.x + fd7a ULA): the peer's overlay
        // addresses append even though they share no LAN subnet.
        let lan_ts: Vec<IpAddr> = vec![
            p("192.168.1.50"),
            p("2409:8a00:1a5c:4c80::5"),
            p("100.88.1.5"),
            p("fd7a:115c:a1e0::1"),
        ];
        // Note: fd7a comes second here — local and peer ULA share the
        // first 4 segments in this fixture, so they lane-pair early.
        assert_eq!(
            reachable_ips(&lan_ts, &remote),
            vec![
                p("192.168.1.11"),
                p("fd7a:115c:a1e0::9633:a94d"),
                p("192.168.1.102"),
                p("2409:8a00:9999::1111"),
                p("2409:8a00:9999::2222"),
                p("100.94.169.77"),
            ]
        );
        // A different ULA /48 does not count as the same overlay.
        let alien_ula: Vec<IpAddr> = vec![p("192.168.1.50"), p("fd7a:115c:b000::1")];
        assert_eq!(
            reachable_ips(&alien_ula, &remote),
            vec![p("192.168.1.11"), p("192.168.1.102")]
        );
        // Router-attached peer: nothing directly reachable.
        let via = DeviceInfo {
            ips: vec!["10.0.0.5".into()],
            endpoints: vec!["tcp/192.168.1.5:7447".into()],
            via_router: true,
            ..remote.clone()
        };
        assert!(reachable_ips(&lan, &via).is_empty());
        // Router-attached peer with a full address list: transport is
        // via the router, but its routable IPs still list (IP layer).
        let via_full = DeviceInfo {
            ips: vec![
                "192.168.1.102".into(),
                "2409:8a00:9999::1111".into(),
                "100.94.169.77".into(),
                "fd7a:115c:a1e0::9633:a94d".into(),
            ],
            endpoints: vec!["tcp/192.168.1.5:7447".into()],
            via_router: true,
            ..remote.clone()
        };
        let lan_ts2: Vec<IpAddr> = vec![
            p("192.168.1.50"),
            p("2409:8a00:1a5c:4c80::5"),
            p("100.88.1.5"),
            p("fd7a:115c:a1e0:7777::1"), // same /48, different /64 than peer
        ];
        assert_eq!(
            reachable_ips(&lan_ts2, &via_full),
            vec![
                p("192.168.1.102"),
                p("2409:8a00:9999::1111"),
                p("100.94.169.77"),
                p("fd7a:115c:a1e0::9633:a94d"),
            ]
        );
    }
}
