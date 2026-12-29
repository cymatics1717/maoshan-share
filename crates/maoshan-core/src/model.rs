//! Wire models (protocol v1). Everything crossing the Zenoh keyspace is
//! defined here so desktop / mobile / web clients interoperate.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Content kinds a user can share (mirrors the requirement list).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareKind {
    File,
    Folder,
    Text,
    Clipboard,
}

impl ShareKind {
    pub fn label(&self) -> &'static str {
        match self {
            ShareKind::File => "文件",
            ShareKind::Folder => "文件夹",
            ShareKind::Text => "文本",
            ShareKind::Clipboard => "剪贴板",
        }
    }
}

/// One user-selected item queued for sending.
#[derive(Debug, Clone)]
pub enum ShareItem {
    File(PathBuf),
    Folder(PathBuf),
    Text(String),
    Clipboard(String),
    /// Clipboard image encoded as PNG bytes.
    ClipboardImage(Vec<u8>),
}

impl ShareItem {
    pub fn kind(&self) -> ShareKind {
        match self {
            ShareItem::File(_) => ShareKind::File,
            ShareItem::Folder(_) => ShareKind::Folder,
            ShareItem::Text(_) => ShareKind::Text,
            ShareItem::Clipboard(_) | ShareItem::ClipboardImage(_) => ShareKind::Clipboard,
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            ShareItem::File(p) | ShareItem::Folder(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "item".into()),
            ShareItem::Text(_) => "maoshan-text.txt".into(),
            ShareItem::Clipboard(_) => "maoshan-clipboard.txt".into(),
            ShareItem::ClipboardImage(_) => "maoshan-clipboard.png".into(),
        }
    }

    /// Human-readable size estimate (before tar packing for folders).
    pub fn approx_bytes(&self) -> u64 {
        match self {
            ShareItem::File(p) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            ShareItem::Folder(p) => dir_bytes(p),
            ShareItem::Text(s) | ShareItem::Clipboard(s) => s.len() as u64,
            ShareItem::ClipboardImage(b) => b.len() as u64,
        }
    }
}

fn dir_bytes(root: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&p) {
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(m) = e.metadata() {
                    total += m.len();
                }
            }
        }
    }
    total
}

/// A nearby device as announced via Zenoh liveliness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    /// e.g. "macOS · x86_64" / "Android · aarch64"
    pub model: String,
    /// SHA-256 hex of the Ed25519 identity public key (TOFU pinning).
    pub fingerprint: String,
    /// Base64 Ed25519 public key.
    pub identity_pubkey: String,
    /// All non-loopback NIC addresses of the device.
    pub ips: Vec<String>,
    /// Zenoh listen endpoints, e.g. "tcp/192.168.1.20:17447".
    pub endpoints: Vec<String>,
    /// True when reached through a zenohd router (cross-LAN / WAN).
    pub via_router: bool,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub version: String,
}

/// Signed announce payload carried by the liveliness token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedDeviceInfo {
    pub device: DeviceInfo,
    /// Base64 Ed25519 signature over the canonical JSON of `device`.
    pub signature: String,
}

impl SignedDeviceInfo {
    pub fn canonical_bytes(device: &DeviceInfo) -> Vec<u8> {
        serde_json::to_vec(device).unwrap_or_default()
    }
}

/// Transfer metadata published on `maoshan/v1/transfer/<tid>/meta`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferMeta {
    pub tid: String,
    pub from_id: String,
    pub from_name: String,
    pub from_fingerprint: String,
    /// Base64 Ed25519 public key of the sender (verified against fingerprint).
    pub from_identity_pubkey: String,
    pub kind: ShareKind,
    /// File name to save as (folders are sent as `<name>.tar`).
    pub display_name: String,
    pub total_bytes: u64,
    pub chunk_count: u32,
    /// SHA-256 hex of the plaintext stream.
    pub sha256: String,
    /// Base64 ephemeral X25519 public key for this transfer's session key.
    pub ephemeral_pubkey: String,
    /// Base64 Ed25519 signature over canonical JSON of this meta sans signature.
    pub signature: String,
    /// Folder streaming manifest (empty for non-folder transfers and for
    /// legacy tar-based folder transfers from older peers).
    /// Omitted from the signed canonical JSON when empty, so peers built
    /// before this field existed (which never saw the key) still verify.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifest: Vec<ManifestEntry>,
}

/// One file inside a streamed folder transfer (path relative to the
/// folder root, '/' separators, size in bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub name: String,
    pub size: u64,
}

impl TransferMeta {
    pub fn canonical_bytes(&self) -> Vec<u8> {
        // Sign everything except the signature field itself.
        let mut clone = self.clone();
        clone.signature = String::new();
        serde_json::to_vec(&clone).unwrap_or_default()
    }

    /// Every canonical form a peer may have signed, newest first.
    /// Peers built while `manifest` was always serialized signed the
    /// form with `"manifest":[]` included even for non-folder transfers;
    /// older peers signed the form without the key, which is also what
    /// `canonical_bytes` produces now when the manifest is empty.
    /// (Folder transfers with a non-empty manifest have only one form;
    /// pre-manifest peers cannot verify those, nor handle them.)
    pub fn canonical_candidates(&self) -> Vec<Vec<u8>> {
        let primary = self.canonical_bytes();
        if !self.manifest.is_empty() {
            return vec![primary];
        }
        let mut with_empty_manifest = primary.clone();
        if with_empty_manifest.last() == Some(&b'}') {
            with_empty_manifest.pop();
            with_empty_manifest.extend_from_slice(b",\"manifest\":[]}");
        }
        vec![primary, with_empty_manifest]
    }
}

/// A chat message published on `maoshan/v1/chat/private/<to_id>` (1:1)
/// or `maoshan/v1/chat/group/<group_id>` (group broadcast).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub from_id: String,
    pub from_name: String,
    pub from_fingerprint: String,
    pub from_identity_pubkey: String,
    /// Private chats: target device id. Group chats: None.
    pub to_id: Option<String>,
    /// Group chats: group id (currently always "all"). Private: None.
    pub group: Option<String>,
    pub text: String,
    /// Unix epoch milliseconds (sender clock; display only).
    pub ts_ms: i64,
    /// Base64 Ed25519 signature over canonical JSON sans signature.
    pub signature: String,
}

impl ChatMessage {
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut clone = self.clone();
        clone.signature = String::new();
        serde_json::to_vec(&clone).unwrap_or_default()
    }
}

/// Receiver -> sender handshake reply on `.../hello`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloReply {
    pub tid: String,
    pub accept: bool,
    pub reason: Option<String>,
    /// Base64 ephemeral X25519 public key (present when accepted).
    pub ephemeral_pubkey: Option<String>,
}

/// Sender -> receiver completion notice on `.../done`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoneNotice {
    pub tid: String,
    pub sha256: String,
    pub chunk_count: u32,
}

/// Receiver -> sender cumulative progress on `.../progress` (flow control).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressNotice {
    pub tid: String,
    /// Contiguous chunks written so far.
    pub received: u32,
}

/// Receiver -> sender retransmission request on `.../nack`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NackNotice {
    pub tid: String,
    pub missing: Vec<u32>,
}

/// Receiver -> sender acknowledgement on `.../ack`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AckNotice {
    pub tid: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// Parsed QR invite: `maoshan://v1?router=tcp://host:7447&device=<id>&fp=<hex>`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShareInvite {
    pub router: Option<String>,
    pub device_id: Option<String>,
    pub fingerprint: Option<String>,
}

impl ShareInvite {
    pub fn to_url(&self) -> String {
        let mut q = String::from("maoshan://v1?");
        let mut first = true;
        let mut push = |k: &str, v: &str| {
            if !first {
                q.push('&');
            }
            first = false;
            q.push_str(&url_encode(k));
            q.push('=');
            q.push_str(&url_encode(v));
        };
        if let Some(r) = &self.router {
            push("router", r);
        }
        if let Some(d) = &self.device_id {
            push("device", d);
        }
        if let Some(f) = &self.fingerprint {
            push("fp", f);
        }
        q
    }

    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        let query = input.split_once('?')?.1;
        let mut inv = ShareInvite {
            router: None,
            device_id: None,
            fingerprint: None,
        };
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let v = url_decode(v);
                match k {
                    "router" => inv.router = Some(v),
                    "device" => inv.device_id = Some(v),
                    "fp" => inv.fingerprint = Some(v),
                    _ => {}
                }
            }
        }
        if inv.router.is_none() && inv.device_id.is_none() {
            None
        } else {
            Some(inv)
        }
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b':' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_roundtrip() {
        let inv = ShareInvite {
            router: Some("tcp://203.0.113.7:7447".into()),
            device_id: Some("dev-1".into()),
            fingerprint: Some("ab12".into()),
        };
        let url = inv.to_url();
        assert!(url.starts_with("maoshan://v1?"));
        assert_eq!(ShareInvite::parse(&url), Some(inv));
    }

    fn sample_meta(manifest: Vec<ManifestEntry>) -> (TransferMeta, crate::crypto::Identity) {
        let id = crate::crypto::Identity::from_seed([7u8; 32]);
        let meta = TransferMeta {
            tid: "t1".into(),
            from_id: "dev-1".into(),
            from_name: "Sender".into(),
            from_fingerprint: id.fingerprint(),
            from_identity_pubkey: id.public_key_b64(),
            kind: ShareKind::File,
            display_name: "a.txt".into(),
            total_bytes: 3,
            chunk_count: 1,
            sha256: "00".repeat(32),
            ephemeral_pubkey: "eph".into(),
            signature: String::new(),
            manifest,
        };
        (meta, id)
    }

    fn any_candidate_verifies(meta: &TransferMeta) -> bool {
        meta.canonical_candidates()
            .iter()
            .any(|b| crate::crypto::verify(&meta.from_identity_pubkey, b, &meta.signature))
    }

    #[test]
    fn empty_manifest_omits_key_from_canonical() {
        let (mut meta, id) = sample_meta(Vec::new());
        let primary = meta.canonical_bytes();
        assert!(!String::from_utf8_lossy(&primary).contains("\"manifest\""));
        meta.signature = id.sign(&primary);
        assert!(any_candidate_verifies(&meta));
    }

    #[test]
    fn intermediate_empty_manifest_signature_still_verifies() {
        // Signature over the form that includes "manifest":[] (peers built
        // between the field's introduction and its skip-if-empty fix).
        let (mut meta, id) = sample_meta(Vec::new());
        let with_empty = meta.canonical_candidates().pop().unwrap();
        assert!(String::from_utf8_lossy(&with_empty).contains("\"manifest\":[]"));
        meta.signature = id.sign(&with_empty);
        assert!(any_candidate_verifies(&meta));
    }

    #[test]
    fn device_info_without_version_field_deserializes() {
        let dev = DeviceInfo {
            id: "d".into(),
            name: "N".into(),
            model: "macOS".into(),
            fingerprint: "fp".into(),
            identity_pubkey: "pk".into(),
            ips: Vec::new(),
            endpoints: Vec::new(),
            via_router: false,
            capabilities: Vec::new(),
            version: "0.1.0".into(),
        };
        let canonical = SignedDeviceInfo::canonical_bytes(&dev);
        let mut value: serde_json::Value = serde_json::from_slice(&canonical).unwrap();
        value.as_object_mut().unwrap().remove("version");
        let back: DeviceInfo = serde_json::from_value(value).unwrap();
        assert_eq!(back.version, "");
        assert_eq!(back.id, "d");
    }

    #[test]
    fn folder_manifest_is_signed_and_tamperproof() {
        let (mut meta, id) = sample_meta(vec![ManifestEntry {
            name: "sub/b.txt".into(),
            size: 5,
        }]);
        meta.kind = ShareKind::Folder;
        meta.signature = id.sign(&meta.canonical_bytes());
        assert_eq!(meta.canonical_candidates().len(), 1);
        assert!(any_candidate_verifies(&meta));
        meta.manifest[0].size = 6;
        assert!(!any_candidate_verifies(&meta));
    }
}
