//! On-demand Shell warning diagnostics. Never put paths, URLs or raw stream
//! contents into the report or the event log. Do not probe network shares.
use std::{
    fs,
    io::{ErrorKind, Read},
    os::windows::fs::MetadataExt,
    path::{Component, Path, Prefix},
};
use windows::{core::PCWSTR, Win32::Storage::FileSystem::GetDriveTypeW};

fn zone_id(bytes: &[u8]) -> Option<u8> {
    let mut section = false;
    for line in bytes.split(|&b| b == b'\n') {
        let line = line
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(line)
            .trim_ascii();
        if line.starts_with(b"[") {
            section = line.eq_ignore_ascii_case(b"[ZoneTransfer]");
        } else if section {
            let Some(at) = line.iter().position(|&c| c == b'=') else {
                continue;
            };
            if line[..at].trim_ascii().eq_ignore_ascii_case(b"ZoneId") {
                return match line[at + 1..].trim_ascii() {
                    [id @ b'0'..=b'4'] => Some(id - b'0'),
                    _ => None,
                };
            }
        }
    }
    None
}

fn describe(path: &Path) -> serde_json::Value {
    use serde_json::json;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return json!("unknown");
    };
    let drive = match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return json!("network"),
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
        _ => return json!("other"),
    };
    let root = [u16::from(drive), 58, 92, 0];
    match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
        3 => {}
        2 => return json!("removable"),
        4 => return json!("network"),
        _ => return json!("other"),
    }
    if !path
        .parent()
        .is_some_and(super::super::file_layout::ordinary_folder)
        || !fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_file() && m.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) == 0
        })
    {
        return json!("fixed-unchecked");
    }
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut bytes = Vec::new();
    let zone = match fs::File::open(stream).and_then(|f| f.take(4096).read_to_end(&mut bytes)) {
        Ok(_) => zone_id(&bytes).map_or(json!("unknown"), |id| json!(id)),
        Err(error) if error.kind() == ErrorKind::NotFound => json!("absent"),
        Err(_) => json!("unavailable"),
    };
    json!({"drive":"fixed", "ZoneId":zone})
}

pub(super) fn summary(selected: Option<&Path>) -> String {
    let info = serde_json::json!({
        "windows_build": zsdesk_windows::theme::os_build(),
        "admin": unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool(),
        "app": std::env::current_exe().ok().as_deref().map(describe),
        "selection": selected.map(describe),
    });
    format!(
        "{}\r\n{info}",
        zsdesk_core::i18n::text("文件来源检查（只读）")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reading_zone_does_not_change_or_report_the_download_url() -> std::io::Result<()> {
        let file = std::env::temp_dir().join(format!("zsdesk-origin-{}.txt", std::process::id()));
        fs::File::create_new(&file)?;
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _fixture = Fixture(file.clone());
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let marker = b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/private\r\n";
        fs::write(&stream, marker)?;
        let details = describe(&file);
        assert_eq!(details["ZoneId"], 3);
        assert!(!details.to_string().contains("private"));
        assert_eq!(fs::read(stream)?, marker);
        Ok(())
    }

    #[test]
    fn origin_report_uses_only_bounded_zone_numbers_and_never_probes_unc() {
        assert_eq!(
            zone_id(b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=private"),
            Some(3)
        );
        assert_eq!(zone_id(b"[Other]\nZoneId=3"), None);
        assert_eq!(zone_id(b"[ZoneTransfer]\nZoneId=3 private"), None);
        let remote = Path::new(r"\\private-server\private-share\secret.zip");
        assert_eq!(describe(remote), "network");
        let text = summary(Some(remote));
        assert!(!text.contains("private") && !text.contains("secret"));
    }
}
