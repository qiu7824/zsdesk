//! Opt-in integration with Filee's interactive conversion wheel. Do not
//! change Explorer registration, global shortcuts or the clipboard.
use super::{Slot, WindowState};
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::HWND,
        System::{
            Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            Registry::*,
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST,
                FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::MSG,
        },
    },
};
use zsdesk_core::i18n::text;

static ENABLED: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);

pub(super) fn register(profile: &Path, enabled: bool) {
    ENABLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(profile.to_owned())
        .or_insert(enabled);
}

pub(crate) fn menu_enabled(profile: &Path) -> bool {
    ENABLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(profile)
        .copied()
        .unwrap_or(false)
}

fn installed(root: HKEY, key: PCWSTR) -> Option<PathBuf> {
    let mut value = vec![0u16; 32768];
    let mut bytes = (value.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            root,
            key,
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let n = value.iter().position(|c| *c == 0)?;
    Some(PathBuf::from(OsString::from_wide(&value[..n])).join("Filee.exe"))
}

fn valid_executable(path: &Path) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Filee.exe"))
        && path.is_file()
}
fn locate() -> Option<PathBuf> {
    // Never run an executable found relative to the folder being viewed.
    let mut paths = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for key in [w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{C8686E06-8327-40A2-B0F7-3DEDD61D9248}_is1"),
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Filee")] {
            if let Some(path)=installed(root,key){paths.push(path);}
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        paths.push(local.join(r"Programs\Filee\Filee.exe"));
        paths.push(local.join(r"Filee\current\Filee.exe"));
    }
    for dir in ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
    {
        paths.push(PathBuf::from(dir).join(r"Filee\Filee.exe"));
    }
    paths.into_iter().find(|p| valid_executable(p))
}
fn choose(owner: HWND) -> Result<Option<PathBuf>> {
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    unsafe {
        dialog.SetTitle(PCWSTR(zsdesk_core::i18n::wide("选择 Filee.exe…").as_ptr()))?;
        dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("Filee"),
            pszSpec: w!("Filee.exe"),
        }])?;
    }
    if let Err(error) = unsafe { dialog.Show(Some(owner)) } {
        if error.code().0 as u32 == 0x800704c7 {
            return Ok(None);
        }
        return Err(error.into());
    }
    let value = unsafe { dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)? };
    let path = PathBuf::from(unsafe { OsString::from_wide(value.as_wide()) });
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    ensure!(
        valid_executable(&path),
        "{}",
        text("请在系统集成中选择 Filee.exe")
    );
    Ok(Some(path))
}

fn invocation(exe: &Path, paths: &[PathBuf]) -> Result<Command> {
    ensure!(
        !paths.is_empty()
            && paths
                .iter()
                .all(|p| p.is_absolute() && p.file_name().is_some()),
        "{}",
        text("请选择本地文件或文件夹")
    );
    let length = exe.as_os_str().encode_wide().count()
        + 16
        + paths
            .iter()
            .map(|p| p.as_os_str().encode_wide().count() + 3)
            .sum::<usize>();
    ensure!(length < 32767, "{}", text("所选路径过长或过多，请分批转换"));
    let mut command = Command::new(exe);
    command.arg("--convert").args(paths);
    if let Some(folder) = exe.parent() {
        command.current_dir(folder);
    }
    Ok(command)
}

pub(crate) fn convert(profile: &Path, paths: &[PathBuf]) -> Result<()> {
    let ui = crate::storage::load(profile)?.ui;
    ensure!(ui.filee_enabled, "{}", text("请先启用 Filee 转换"));
    let exe = match ui.filee_executable {
        Some(path) => valid_executable(&path).then_some(path),
        None => locate(),
    }
    .context(text("请在系统集成中选择 Filee.exe"))?;
    invocation(&exe, paths)?
        .spawn()
        .context(text("无法启动 Filee"))?;
    Ok(())
}

impl WindowState {
    pub(super) fn configure_filee(&mut self, id: &str) {
        let chosen = if id == "filee-choose" {
            match choose(self.hwnd) {
                Ok(Some(path)) => Some(path),
                Ok(None) => return,
                Err(e) => {
                    self.show_message(e.to_string());
                    return;
                }
            }
        } else {
            None
        };
        let result = crate::storage::update_shared_ui(&self.config_path, |ui| {
            if id == "filee-enabled" {
                ui.filee_enabled = !ui.filee_enabled;
            } else {
                ui.filee_executable = chosen;
                if ui.filee_executable.is_some() {
                    ui.filee_enabled = true;
                }
            }
            (ui.filee_enabled, ui.filee_executable.clone())
        });
        match result {
            Ok((enabled, exe)) => {
                ENABLED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.config_path.clone(), enabled);
                self.session.ui.filee_enabled = enabled;
                self.session.ui.filee_executable = exe;
                if enabled && self.session.ui.filee_executable.is_none() && locate().is_none() {
                    self.show_message(text("请在系统集成中选择 Filee.exe").into());
                }
            }
            Err(e) => self.show_message(e.to_string()),
        }
    }
}

pub(super) fn shortcut(slot: &Slot, msg: &MSG) -> bool {
    let Some((profile, paths)) = slot.try_borrow().ok().and_then(|slot| {
        let state = slot.as_ref()?;
        if state.picker.is_some()
            || !menu_enabled(&state.config_path)
            || state.file_input_loading(msg.hwnd)
        {
            return None;
        }
        let (view, _) = state.file_view_for_input(msg.hwnd)?;
        let browser = if view == state.view_hwnd {
            state.browser.as_ref()?
        } else {
            state.other_pane.browser.as_ref()?
        };
        let count = browser.status().selected as usize;
        if count == 0 {
            return None;
        }
        let paths = browser
            .selection_paths_limit(8193)
            .into_iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        Some((
            state.config_path.clone(),
            (paths.len() == count).then_some(paths),
        ))
    }) else {
        return false;
    };
    if msg.lParam.0 as usize & (1usize << 30) == 0 {
        let result = paths
            .context(text("请选择本地文件或文件夹"))
            .and_then(|p| convert(&profile, &p));
        if let Err(error) = result {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.show_message(error.to_string());
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filee_uses_individual_absolute_arguments_and_never_a_shell() {
        let exe = Path::new(r"C:\Program Files\Filee\Filee.exe");
        let paths = [
            PathBuf::from(r"C:\示例目录\a & b.jpg"),
            PathBuf::from(r"E:\测试\--quit.mp4"),
        ];
        let cmd = invocation(exe, &paths).unwrap();
        assert_eq!(cmd.get_program(), exe);
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                std::ffi::OsStr::new("--convert"),
                paths[0].as_os_str(),
                paths[1].as_os_str()
            ]
        );
        assert!(invocation(exe, &[]).is_err());
        assert!(invocation(exe, &["--quit".into()]).is_err());
        assert!(invocation(exe, &[PathBuf::from(format!("C:\\{}", "a".repeat(32768)))]).is_err());
    }
    #[test]
    fn filee_defaults_off_and_is_scoped_to_the_window_profile() {
        let profile = Path::new(r"C:\fixture\Filee\enabled.json");
        register(profile, true);
        assert!(menu_enabled(profile));
        assert!(!menu_enabled(Path::new(r"C:\fixture\Filee\disabled.json")));
        assert!(!crate::storage::default_session().ui.filee_enabled);
    }
}
