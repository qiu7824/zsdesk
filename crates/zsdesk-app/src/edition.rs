//! Keep the installation/update identity stable while changing active modules.
//! The six historical packages supply presets. A local installation can select
//! any combination without creating a new release channel or moving profiles.
use anyhow::{bail, ensure, Context, Result};
use std::{fs, io, path::Path, sync::OnceLock};

const DESKTOP_BOX: bool = cfg!(feature = "desktop-box");
const THEME_CHANNEL: bool = cfg!(feature = "themed") && !DESKTOP_BOX;
const FILE: &str = "zsdesk-modules.ini";
const MAX_MANIFEST: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Modules {
    pub core: bool,
    pub desktop: bool,
    pub network: bool,
    pub theme: bool,
}

impl Modules {
    pub fn preset(edition: &str) -> Option<Self> {
        Self::from_bits(match edition {
            "standard" => 1,
            "desktop" => 3,
            "network" => 5,
            "full" => 7,
            "themed" => 15,
            "desktop-box" => 2,
            _ => return None,
        })
    }

    pub fn from_bits(bits: u8) -> Option<Self> {
        if bits > 15 || (bits & 1 == 0 && bits != 2) {
            return None;
        }
        Some(Self {
            core: bits & 1 != 0,
            desktop: bits & 2 != 0,
            network: bits & 4 != 0,
            theme: bits & 8 != 0,
        })
    }

    pub fn bits(self) -> u8 {
        self.core as u8
            | (self.desktop as u8) << 1
            | (self.network as u8) << 2
            | (self.theme as u8) << 3
    }

    fn parse(text: &str) -> Option<Self> {
        let mut seen = 0;
        let mut bits = 0;
        let mut in_section = false;
        for raw in text.trim_start_matches('\u{feff}').lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with([';', '#']) {
                continue;
            }
            if line.starts_with('[') {
                in_section = line.eq_ignore_ascii_case("[Modules]");
                continue;
            }
            if !in_section {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let flag = match key.trim().to_ascii_lowercase().as_str() {
                "version" if value.trim() == "1" => 16,
                "version" => return None,
                "core" => 1,
                "desktop" => 2,
                "network" => 4,
                "theme" => 8,
                _ => continue,
            };
            if seen & flag != 0 {
                return None;
            }
            seen |= flag;
            match value.trim() {
                "0" => {}
                "1" => bits |= flag,
                _ => return None,
            }
        }
        if seen != 31 {
            return None;
        }
        Self::from_bits(bits & 15)
    }

    fn ini(self) -> String {
        format!(
            "[Modules]\r\nVersion=1\r\nCore={}\r\nDesktop={}\r\nNetwork={}\r\nTheme={}\r\n",
            self.core as u8, self.desktop as u8, self.network as u8, self.theme as u8
        )
    }
}

fn bounded_text(path: &Path) -> Result<Option<String>> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let mut text = String::new();
    file.take(MAX_MANIFEST + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= MAX_MANIFEST,
        "The module manifest exceeds the size limit"
    );
    Ok(Some(text))
}

/// Used by setup before a replacement. Do not infer the old preset from the
/// new installer's filename, and do not run an executable from the target path.
pub(crate) fn installed(dir: &Path) -> Result<Option<Modules>> {
    if let Some(text) = bounded_text(&dir.join(FILE))? {
        return Ok(Some(
            Modules::parse(&text).context("Invalid zsdesk-modules.ini")?,
        ));
    }
    let Some(text) = bounded_text(&dir.join("manifest.json"))? else {
        return Ok(None);
    };
    let manifest: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    ensure!(
        manifest["product"] == "ZSDesk",
        "Different product in install directory"
    );
    Ok(Some(
        Modules::preset(manifest["edition"].as_str().unwrap_or_default())
            .context("Unknown ZSDesk preset")?,
    ))
}

/// Write a new file in the installer's staging area. Setup includes the file in
/// its normal install transaction, so rollback restores the previous choices.
pub(crate) fn stage(dir: &Path, bits: u8) -> Result<()> {
    use std::io::Write;
    let modules = Modules::from_bits(bits).context("Invalid module selection")?;
    if DESKTOP_BOX && modules.core {
        bail!("Desktop Box requires the desktop-only preset");
    }
    let mut file = fs::File::create_new(dir.join(FILE))?;
    file.write_all(modules.ini().as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn default_modules() -> Modules {
    if THEME_CHANNEL {
        return Modules {
            core: true,
            desktop: cfg!(feature = "desktop"),
            network: cfg!(feature = "network"),
            theme: true,
        };
    }
    Modules::preset(key()).expect("every ZSDesk channel has a preset")
}

fn read_active() -> Modules {
    let preset = default_modules();
    if cfg!(test) {
        return preset;
    }
    let Ok(exe) = std::env::current_exe() else {
        return preset;
    };
    let Some(dir) = exe.parent() else {
        return preset;
    };
    let path = dir.join(FILE);
    match bounded_text(&path) {
        Ok(Some(text)) => Modules::parse(&text)
            .filter(|m| !DESKTOP_BOX || !m.core)
            .unwrap_or(preset),
        Ok(None) => {
            // Existing ZIPs have a package manifest but no module file. First
            // ordinary launch records the preset without touching any session.
            if !crate::app::is_import_cli()
                && dir.join("manifest.json").is_file()
                && exe
                    .file_name()
                    .is_some_and(|v| v.eq_ignore_ascii_case("ZSDesk.exe"))
            {
                let _ = stage(dir, preset.bits());
            }
            preset
        }
        Err(_) => preset,
    }
}

pub(crate) fn active() -> Modules {
    static ACTIVE: OnceLock<Modules> = OnceLock::new();
    *ACTIVE.get_or_init(read_active)
}

pub fn desktop_only() -> bool {
    let selected=active();
    DESKTOP_BOX || !selected.core
}
pub fn desktop() -> bool {
    DESKTOP_BOX || active().desktop
}
pub fn network() -> bool {
    !DESKTOP_BOX && active().network
}
pub fn themed() -> bool {
    !DESKTOP_BOX && active().theme
}

// These identifiers belong to an installation, never to an optional module.
pub const fn profile_name() -> &'static str {
    if DESKTOP_BOX {
        "ZSDesk-DesktopBox"
    } else if THEME_CHANNEL {
        "ZSDesk-Theme"
    } else {
        "ZSDesk"
    }
}
pub const fn application_id() -> &'static str {
    if DESKTOP_BOX {
        "ZSDesk.DesktopBox"
    } else if THEME_CHANNEL {
        "ZSDesk.Theme"
    } else {
        "ZSDesk.Native"
    }
}
pub const fn desktop_startup_value() -> &'static str {
    if DESKTOP_BOX {
        "ZSDesk.DesktopBox.Desktop"
    } else if THEME_CHANNEL {
        "ZSDesk.Theme.Desktop"
    } else {
        "ZSDesk.Desktop"
    }
}
pub const fn application_mutex() -> &'static str {
    if DESKTOP_BOX {
        "Local\\ZSDesk.DesktopBox.Application"
    } else if THEME_CHANNEL {
        "Local\\ZSDesk.Theme.Application"
    } else {
        "Local\\ZSDesk.Native.Application"
    }
}
pub const fn key() -> &'static str {
    if DESKTOP_BOX {
        return "desktop-box";
    }
    if THEME_CHANNEL {
        return "themed";
    }
    match (cfg!(feature = "network"), cfg!(feature = "desktop")) {
        (true, true) => "full",
        (true, false) => "network",
        (false, true) => "desktop",
        (false, false) => "standard",
    }
}

pub fn name() -> &'static str {
    zsdesk_core::i18n::text(match active().bits() {
        1 => "标准版",
        2 => "桌面盒子独立版",
        3 => "桌面版",
        5 => "网络版",
        7 => "全量版",
        15 => "主题版",
        9 => "文件管理与主题",
        11 => "文件管理、桌面与主题",
        13 => "文件管理、网络与主题",
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_module_sets_round_trip_and_invalid_combinations_are_refused() {
        for bits in 0..=255u8 {
            let modules = Modules::from_bits(bits);
            assert_eq!(
                modules.is_some(),
                matches!(bits, 1 | 2 | 3 | 5 | 7 | 9 | 11 | 13 | 15)
            );
            if let Some(m) = modules {
                assert_eq!(m.bits(), bits);
                assert_eq!(Modules::parse(&m.ini()), Some(m));
                assert_eq!(Modules::parse(&(m.ini() + "Core=1\n")), None);
                assert_eq!(
                    Modules::parse(&m.ini().replace("Version=1", "Version=2")),
                    None
                );
            }
        }
        let only_theme = Modules::from_bits(9).unwrap();
        assert!(only_theme.core && only_theme.theme && !only_theme.desktop && !only_theme.network);
    }

    #[test]
    fn upgrade_prefers_saved_choice_and_leaves_sessions_and_backups_untouched() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "zsdesk-upgrade-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        let records = [
            "explorer-session.json",
            "desktop-fences.json",
            "takeover-backup.json",
        ];
        for name in records {
            fs::write(dir.join(name), b"preserve")?;
        }
        for (channel, bits) in [
            ("standard", 1),
            ("desktop", 3),
            ("network", 5),
            ("full", 7),
            ("themed", 15),
            ("desktop-box", 2),
        ] {
            fs::write(
                dir.join("manifest.json"),
                format!("\u{feff}{{\"product\":\"ZSDesk\",\"edition\":\"{channel}\"}}"),
            )?;
            assert_eq!(installed(&dir)?.unwrap().bits(), bits);
            let saved = if DESKTOP_BOX { 2 } else { 9 };
            stage(&dir, saved)?;
            assert_eq!(installed(&dir)?.unwrap().bits(), saved);
            assert!(stage(&dir, bits).is_err());
            assert_eq!(installed(&dir)?.unwrap().bits(), saved);
            fs::remove_file(dir.join(FILE))?;
        }
        fs::write(dir.join(FILE), b"[Modules]\nCore=1")?;
        assert!(installed(&dir).is_err());
        for name in records {
            assert_eq!(fs::read(dir.join(name))?, b"preserve");
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
