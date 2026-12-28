//! Maoshan Share core: wire protocol, identity/crypto, discovery trait.
//! Intentionally free of UI and transport implementations so the same code
//! builds for desktop, Android (aarch64-linux-android), iOS and WASM.

pub mod alias;
pub mod crypto;
pub mod discovery;
pub mod model;
pub mod protocol;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("crypto: {0}")]
    Crypto(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

pub type CoreResult<T> = Result<T, CoreError>;

pub fn new_device_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Display name for an OS token from `std::env::consts::OS`.
fn os_display_name(os: &str) -> &str {
    match os {
        "macos" => "macOS",
        "ios" => "iOS",
        "android" => "Android",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// Marketing codename for an OS version string, e.g. "15.2" -> "Sequoia"
/// (Ubuntu-style codenames for Linux come from os-release, see below).
pub fn os_codename(version: &str) -> &'static str {
    let nums: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    match nums.first().copied() {
        Some(10) => match nums.get(1).copied() {
            Some(15) => "Catalina",
            Some(14) => "Mojave",
            Some(13) => "High Sierra",
            _ => "",
        },
        Some(11) => "Big Sur",
        Some(12) => "Monterey",
        Some(13) => "Ventura",
        Some(14) => "Sonoma",
        Some(15) => "Sequoia",
        Some(26) => "Tahoe",
        _ => "",
    }
}

fn format_os(os: &str, version: &str, codename: &str, arch: &str) -> String {
    let mut os_part = os_display_name(os).to_string();
    if !version.is_empty() {
        os_part.push(' ');
        os_part.push_str(version);
    }
    if !codename.is_empty() {
        os_part.push(' ');
        os_part.push_str(codename);
    }
    format!("{os_part} · {arch}")
}

/// (version, codename) for the running OS, best-effort per platform.
fn os_version_info() -> (String, String) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
        {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !v.is_empty() {
                return (v.clone(), os_codename(&v).to_string());
            }
        }
        (String::new(), String::new())
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
            let mut version = String::new();
            let mut codename = String::new();
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("VERSION_ID=") {
                    version = v.trim().trim_matches('"').to_string();
                }
                if let Some(v) = line.strip_prefix("VERSION=") {
                    let v = v.trim().trim_matches('"');
                    if let Some((_, inside)) = v.split_once('(') {
                        codename = inside.trim_end_matches(')').to_string();
                    }
                }
            }
            return (version, codename);
        }
        (String::new(), String::new())
    }
    #[cfg(target_os = "android")]
    {
        if let Ok(out) = std::process::Command::new("/system/bin/getprop")
            .arg("ro.build.version.release")
            .output()
        {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (v, String::new());
        }
        (String::new(), String::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        (String::new(), String::new())
    }
}

/// Platform model string including OS version and codename when known,
/// e.g. `macOS 15.2 Sequoia · x86_64`, `Linux 24.04 Noble Numbat · x86_64`.
pub fn platform_model() -> String {
    let (version, codename) = os_version_info();
    format_os(
        std::env::consts::OS,
        &version,
        &codename,
        std::env::consts::ARCH,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codename_mapping() {
        assert_eq!(os_codename("15.2"), "Sequoia");
        assert_eq!(os_codename("13.5.1"), "Ventura");
        assert_eq!(os_codename("10.15.7"), "Catalina");
        assert_eq!(os_codename("26.0"), "Tahoe");
        assert_eq!(os_codename("99.0"), "");
        assert_eq!(os_codename(""), "");
    }

    #[test]
    fn format_includes_version_and_codename() {
        assert_eq!(
            format_os("macos", "15.2", "Sequoia", "x86_64"),
            "macOS 15.2 Sequoia · x86_64"
        );
        assert_eq!(format_os("windows", "", "", "x86_64"), "Windows · x86_64");
        assert!(platform_model().contains(std::env::consts::ARCH));
    }
}
