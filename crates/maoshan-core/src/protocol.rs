//! Zenoh keyspace layout (protocol v1) and payload staging helpers.

use crate::model::{ShareItem, ShareKind};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const PROTOCOL_VERSION: &str = "1";

pub mod keys {
    /// Liveliness token + queryable peer discovery root.
    pub const DEVICE_GLOB: &str = "maoshan/v1/device/*";
    pub fn announce(device_id: &str) -> String {
        format!("maoshan/v1/device/{device_id}/announce")
    }
    pub fn info(device_id: &str) -> String {
        format!("maoshan/v1/device/{device_id}/info")
    }
    pub fn transfer_glob() -> &'static str {
        "maoshan/v1/transfer/*/meta"
    }
    pub fn meta(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/meta")
    }
    pub fn hello(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/hello")
    }
    pub fn chunk_glob(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/chunk/*")
    }
    pub fn chunk(tid: &str, seq: u32) -> String {
        format!("maoshan/v1/transfer/{tid}/chunk/{seq:08}")
    }
    /// Single data key for all chunks (seq is carried in the payload
    /// header), so the sender can reuse one declared Publisher.
    pub fn chunk_data(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/chunk/data")
    }
    pub fn done(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/done")
    }
    pub fn ack(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/ack")
    }
    pub fn progress(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/progress")
    }
    pub fn nack(tid: &str) -> String {
        format!("maoshan/v1/transfer/{tid}/nack")
    }
    pub fn chat_glob() -> &'static str {
        "maoshan/v1/chat/**"
    }
    pub fn chat_private(device_id: &str) -> String {
        format!("maoshan/v1/chat/private/{device_id}")
    }
    pub fn chat_group(group_id: &str) -> String {
        format!("maoshan/v1/chat/group/{group_id}")
    }
    pub fn parse_chunk_seq(key: &str) -> Option<u32> {
        key.rsplit('/').next().and_then(|s| s.parse().ok())
    }
    pub fn parse_device_id(key: &str) -> Option<String> {
        // maoshan/v1/device/<id>/announce
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() >= 5 && parts[2] == "device" {
            Some(parts[3].to_string())
        } else {
            None
        }
    }
}

/// A staged byte stream ready to be chunked and sent.
pub struct StagedPayload {
    pub kind: ShareKind,
    pub display_name: String,
    /// Backing file (real file, temp tar, or temp text file).
    pub path: PathBuf,
    pub total_bytes: u64,
    pub sha256: String,
    /// Temp artifacts to delete after sending.
    pub cleanup: Vec<PathBuf>,
}

impl StagedPayload {
    pub fn open(&self) -> std::io::Result<std::fs::File> {
        std::fs::File::open(&self.path)
    }
}

fn sha256_of_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Turn a [`ShareItem`] into a streamable payload. Folders are packed as tar.
pub fn stage(item: &ShareItem) -> Result<StagedPayload, crate::CoreError> {
    let unique = uuid::Uuid::new_v4().to_string();
    match item {
        ShareItem::File(p) => {
            let sha = sha256_of_file(p)?;
            Ok(StagedPayload {
                kind: ShareKind::File,
                display_name: item.display_name(),
                path: p.clone(),
                total_bytes: std::fs::metadata(p)?.len(),
                sha256: sha,
                cleanup: vec![],
            })
        }
        ShareItem::Folder(p) => {
            let tar_path = std::env::temp_dir().join(format!("maoshan-{unique}.tar"));
            {
                let file = std::fs::File::create(&tar_path)?;
                let mut ar = tar::Builder::new(file);
                let root_name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "folder".into());
                ar.append_dir_all(&root_name, p)
                    .map_err(|e| crate::CoreError::Io(e))?;
                ar.finish().map_err(|e| crate::CoreError::Io(e))?;
            }
            Ok(StagedPayload {
                kind: ShareKind::Folder,
                display_name: format!("{}.tar", item.display_name()),
                path: tar_path.clone(),
                total_bytes: std::fs::metadata(&tar_path)?.len(),
                sha256: sha256_of_file(&tar_path)?,
                cleanup: vec![tar_path],
            })
        }
        ShareItem::Text(s) | ShareItem::Clipboard(s) => {
            let path = std::env::temp_dir().join(format!("maoshan-{unique}.txt"));
            std::fs::write(&path, s)?;
            let bytes = s.as_bytes();
            Ok(StagedPayload {
                kind: item.kind(),
                display_name: item.display_name(),
                path: path.clone(),
                total_bytes: bytes.len() as u64,
                sha256: crate::crypto::sha256_hex(bytes),
                cleanup: vec![path],
            })
        }
        ShareItem::ClipboardImage(bytes) => {
            let path = std::env::temp_dir().join(format!("maoshan-{unique}.png"));
            std::fs::write(&path, bytes)?;
            Ok(StagedPayload {
                kind: ShareKind::Clipboard,
                display_name: item.display_name(),
                path: path.clone(),
                total_bytes: bytes.len() as u64,
                sha256: crate::crypto::sha256_hex(bytes),
                cleanup: vec![path],
            })
        }
    }
}

/// One regular file collected from a folder tree for streamed sending.
#[derive(Debug, Clone)]
pub struct FolderFile {
    /// Path relative to the folder root, '/' separators.
    pub rel: String,
    pub path: PathBuf,
    pub size: u64,
}

/// Collect regular files under `root` (following file symlinks), sorted
/// by relative path. Directories themselves are implicit in rel paths.
pub fn collect_folder_files(root: &Path) -> Vec<FolderFile> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(md) = std::fs::metadata(&path) else {
                continue;
            };
            if md.is_dir() {
                stack.push(path);
            } else if md.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(FolderFile {
                        rel: rel.to_string_lossy().replace('\\', "/"),
                        size: md.len(),
                        path,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

/// SHA-256 over the concatenation of the given files' contents, in order.
pub fn sha256_of_files(files: &[FolderFile]) -> Result<String, crate::CoreError> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    for f in files {
        let mut file = std::fs::File::open(&f.path)?;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
    }
    Ok(hex::encode(h.finalize()))
}

/// Unpack a received folder tar into `dest_dir/<name>/`, guarding against
/// path traversal (tar entries must stay inside the target directory).
pub fn unpack_folder_tar(
    tar_path: &Path,
    display_name: &str,
    dest_dir: &Path,
) -> Result<PathBuf, crate::CoreError> {
    let folder_name = display_name.strip_suffix(".tar").unwrap_or(display_name);
    let target_root = dest_dir.join(folder_name);
    std::fs::create_dir_all(&target_root)?;
    let file = std::fs::File::open(tar_path)?;
    let mut ar = tar::Archive::new(file);
    for entry in ar.entries().map_err(crate::CoreError::Io)? {
        let mut entry = entry.map_err(crate::CoreError::Io)?;
        let rel = entry.path().map_err(crate::CoreError::Io)?.to_path_buf();
        // Reject absolute / parent-escaping entries.
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        // Sender packs with a `<folder>/` prefix; strip it so the result is
        // `dest/<folder>/…` instead of `dest/<folder>/<folder>/…`.
        let rel = rel
            .strip_prefix(folder_name)
            .map(|p| p.to_path_buf())
            .unwrap_or(rel);
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = target_root.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        entry.unpack(&dest).map_err(crate::CoreError::Io)?;
    }
    // Silence unused warning for Write importers on some cfgs.
    let _ = std::io::sink().flush();
    Ok(target_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_parsing() {
        assert_eq!(
            keys::parse_device_id("maoshan/v1/device/abc-123/announce").as_deref(),
            Some("abc-123")
        );
        assert_eq!(
            keys::parse_chunk_seq("maoshan/v1/transfer/t/chunk/00000042"),
            Some(42)
        );
        assert_eq!(keys::chunk("t", 42), "maoshan/v1/transfer/t/chunk/00000042");
    }

    #[test]
    fn stage_text_and_folder_roundtrip() {
        let item = ShareItem::Text("你好，茅山".into());
        let staged = stage(&item).unwrap();
        assert_eq!(staged.kind, ShareKind::Text);
        assert_eq!(staged.total_bytes, "你好，茅山".len() as u64);
        assert_eq!(
            std::fs::read(&staged.path).unwrap(),
            "你好，茅山".as_bytes()
        );

        let dir = std::env::temp_dir().join(format!("maoshan-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), b"AAA").unwrap();
        let staged = stage(&ShareItem::Folder(dir.clone())).unwrap();
        assert_eq!(staged.kind, ShareKind::Folder);
        assert!(staged.display_name.ends_with(".tar"));

        let out = std::env::temp_dir().join(format!("maoshan-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&out).unwrap();
        let root = unpack_folder_tar(&staged.path, &staged.display_name, &out).unwrap();
        let found = root.join("sub/a.txt");
        assert_eq!(std::fs::read(found).unwrap(), b"AAA");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&out);
    }
}
