use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const REGISTER: &str = "/api/localsend/v2/register";
pub(crate) const MAX_INLINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub alias: String,
    pub version: String,
    pub device_model: Option<String>,
    pub device_type: Option<String>,
    pub fingerprint: String,
    #[serde(default)]
    pub download: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

impl DeviceInfo {
    pub(crate) fn local(alias: String, fingerprint: String, port: u16) -> Self {
        Self {
            alias,
            version: "2.2".into(),
            device_model: Some(std::env::consts::OS.into()),
            device_type: Some("desktop".into()),
            fingerprint,
            download: false,
            port: Some(port),
            protocol: Some("https".into()),
        }
    }

    pub(crate) fn response(&self) -> Self {
        Self {
            port: None,
            protocol: None,
            ..self.clone()
        }
    }

    pub(crate) fn supported(&self) -> bool {
        self.version
            .split_once('.')
            .is_some_and(|(major, _)| major == "2")
            && !self.alias.is_empty()
            && self.alias.len() <= 256
            && !self.fingerprint.is_empty()
            && self.fingerprint.len() <= 256
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Announcement {
    #[serde(flatten)]
    pub device: DeviceInfo,
    // v2.2 multicast is also sent without this flag.
    #[serde(default = "announce_by_default")]
    pub announce: bool,
}

fn announce_by_default() -> bool {
    true
}

#[derive(Deserialize)]
pub(crate) struct Offer {
    pub info: DeviceInfo,
    pub files: BTreeMap<String, FileMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileMetadata {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    pub file_type: String,
    pub sha256: Option<String>,
    pub preview: Option<String>,
}

impl FileMetadata {
    pub(crate) fn is_text(&self) -> bool {
        self.file_type == "text"
            || self
                .file_type
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"))
    }

    pub(crate) fn offered_file(&self) -> OfferedFile {
        let mime = match self.file_type.as_str() {
            "pdf" => "application/pdf",
            "apk" => "application/vnd.android.package-archive",
            kind if kind.contains('/') => kind,
            _ if self.is_text() => "text/plain",
            _ => "application/octet-stream",
        };
        OfferedFile {
            id: self.id.clone(),
            file_name: safe_name(&self.file_name),
            size: self.size,
            mime: mime.into(),
            sha256: self.sha256.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OfferedFile {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    pub mime: String,
    pub sha256: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadTokens {
    pub session_id: String,
    pub files: BTreeMap<String, String>,
}

/// Keep a single safe path component on Windows, Linux and macOS.
pub fn safe_name(name: &str) -> String {
    const MAX_NAME_BYTES: usize = 200;
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = shorten_name(cleaned.trim().trim_end_matches(['.', ' ']), MAX_NAME_BYTES);
    if name.is_empty() {
        return "file".into();
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        matches!(
            stem.strip_prefix(prefix),
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
    });
    if numbered_device
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        shorten_name(&format!("_{name}"), MAX_NAME_BYTES)
    } else {
        name
    }
}

fn shorten_name(name: &str, limit: usize) -> String {
    if name.len() <= limit {
        return name.to_owned();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 16 => (stem, &name[stem.len()..]),
        _ => (name, ""),
    };
    let end = stem.floor_char_boundary(limit - extension.len());
    let mut shortened = format!("{}{extension}", &stem[..end]);
    shortened.truncate(shortened.trim_end_matches(['.', ' ']).len());
    shortened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_round_trip_and_accept_extensions() {
        for announce in [true, false] {
            let device = DeviceInfo::local("Cloudwind".into(), "ABCD".into(), 44444);
            let bytes = serde_json::to_vec(&Announcement {
                device: device.clone(),
                announce,
            })
            .unwrap();
            let decoded: Announcement = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(decoded.device, device);
            assert_eq!(decoded.announce, announce);
        }

        let decoded: Announcement = serde_json::from_str(
            r#"{"alias":"Phone","version":"2.2","fingerprint":"ABCD","port":53317,"protocol":"https","extension":42}"#,
        )
        .unwrap();
        assert!(decoded.announce);
        assert!(!decoded.device.download);
        assert!(decoded.device.device_type.is_none());
    }

    #[test]
    fn safe_names_keep_extensions_and_neutralize_windows_devices() {
        assert_eq!(safe_name("C:\\dir\\COM¹ .txt"), "_COM¹ .txt");
        assert_eq!(safe_name("NUL.txt ."), "_NUL.txt");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name("x:\0?résumé"), "x___résumé");
        assert_eq!(
            safe_name(&format!("{}{}", ".".repeat(200), "x".repeat(17))),
            "file"
        );
        assert_eq!(safe_name(&format!("CON{}x", " ".repeat(200))), "_CON");
        let name = safe_name(&format!("{}.png", "猫".repeat(100)));
        assert!(name.len() <= 200);
        assert!(name.ends_with(".png"));
    }
}
