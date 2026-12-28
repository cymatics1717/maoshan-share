//! Discovery-source abstraction.
//!
//! Zenoh (multicast scouting + liveliness, over every NIC, optionally via a
//! zenohd router) is the primary source. Bluetooth / Zigbee / serial-IoT
//! adapters plug into the same trait and yield endpoints that are then
//! resolved through Zenoh like any other peer.

use crate::model::DeviceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    ZenohMulticast,
    ZenohRouter,
    Bluetooth,
    Zigbee,
    Serial,
}

impl SourceKind {
    pub fn label(&self) -> &'static str {
        match self {
            SourceKind::ZenohMulticast => "zenoh-multicast",
            SourceKind::ZenohRouter => "zenohd-router",
            SourceKind::Bluetooth => "bluetooth",
            SourceKind::Zigbee => "zigbee",
            SourceKind::Serial => "serial",
        }
    }
}

/// A candidate peer found by a non-Zenoh radio/stack. `device` is set when
/// the transport already surfaced a signed [`DeviceInfo`] (e.g. a Zigbee
/// transparent-serial broadcast of the announce payload); otherwise the
/// engine resolves the peer by querying Zenoh at `address`.
#[derive(Debug, Clone)]
pub struct DiscoveredEndpoint {
    pub source: SourceKind,
    pub address: String,
    pub device: Option<DeviceInfo>,
}

pub trait DiscoverySource: Send + Sync {
    fn name(&self) -> &'static str;
    fn scan(&self) -> Vec<DiscoveredEndpoint>;
}

/// Bluetooth LE adapter placeholder.
///
/// The BLE GATT service UUID and advertisement format are reserved
/// (`maoshan` service), but scanning/permission handling is platform API
/// surface (CoreBluetooth / BlueZ / Android BluetoothAdapter) and is not yet
/// implemented in the desktop build. It returns no endpoints instead of
/// pretending to work; Zenoh multicast/router discovery remains functional.
pub struct BluetoothDiscovery;

impl DiscoverySource for BluetoothDiscovery {
    fn name(&self) -> &'static str {
        "bluetooth"
    }
    fn scan(&self) -> Vec<DiscoveredEndpoint> {
        eprintln!(
            "[maoshan] bluetooth discovery: platform BLE API not wired in this build (see README roadmap)"
        );
        Vec::new()
    }
}

/// Zigbee / serial-coordinator adapter placeholder (feature `serial`).
///
/// Enumerates candidate serial coordinator ports; actually relaying
/// announce frames over a Zigbee transparent link requires the coordinator
/// firmware profile, which is site-specific. Kept behind a feature so
/// desktop/mobile builds stay lean.
pub struct SerialIotDiscovery;

impl DiscoverySource for SerialIotDiscovery {
    fn name(&self) -> &'static str {
        "serial-iot"
    }
    fn scan(&self) -> Vec<DiscoveredEndpoint> {
        #[cfg(feature = "serial")]
        {
            match serialport::available_ports() {
                Ok(ports) => ports
                    .into_iter()
                    .map(|p| DiscoveredEndpoint {
                        source: SourceKind::Serial,
                        address: p.port_name,
                        device: None,
                    })
                    .collect(),
                Err(e) => {
                    eprintln!("[maoshan] serial port enumeration failed: {e}");
                    Vec::new()
                }
            }
        }
        #[cfg(not(feature = "serial"))]
        {
            Vec::new()
        }
    }
}
