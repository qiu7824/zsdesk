use std::{os::windows::ffi::OsStrExt, path::Path};

use windows::{
    core::{BSTR, Interface, Owned, Result},
    Win32::{
        Foundation::{HANDLE, LUID},
        Security::{GetTokenInformation, TokenElevation, TokenStatistics, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_STATISTICS},
        System::{
            Com::IDispatch,
            Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
            Variant::VARIANT,
        },
        UI::{
            Shell::{IShellDispatch2, IShellFolderViewDual, SVGIO_BACKGROUND},
            WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL},
        },
    },
};

fn launch_identity(process: HANDLE) -> Result<(LUID, bool)> {
    let mut token = Owned::<HANDLE>::default();
    let mut stats = TOKEN_STATISTICS::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut *token)?;
        GetTokenInformation(*token, TokenStatistics, Some((&raw mut stats).cast()),
            size_of::<TOKEN_STATISTICS>() as u32, &mut returned)?;
        GetTokenInformation(*token, TokenElevation, Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32, &mut returned)?;
    }
    Ok((stats.AuthenticationId, elevation.TokenIsElevated != 0))
}

fn desktop_shell() -> Option<IShellDispatch2> {
    // Only delegate within the same logon and elevation context as the caller.
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)) };
    let explorer = unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?) };
    if launch_identity(*explorer).ok()? != launch_identity(unsafe { GetCurrentProcess() }).ok()? {
        return None;
    }
    let view = crate::desktop::desktop_shell_view().ok()?;
    let background: IDispatch = unsafe { view.GetItemObject(SVGIO_BACKGROUND) }.ok()?;
    let folder: IShellFolderViewDual = background.cast().ok()?;
    unsafe { folder.Application() }.ok()?.cast().ok()
}

fn shell_path(path: &Path) -> BSTR {
    BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>())
}

/// Opens a program or its original shortcut through the user's desktop Explorer.
/// A caller may use its normal Shell handler only when this returns `None`.
/// Once Explorer receives a request, retrying locally could launch it twice.
pub fn try_open_program(path: &Path, verb: Option<&str>) -> Option<Result<()>> {
    let ext = path.extension()?;
    if !path.is_absolute() || !(ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("lnk"))
        || verb.is_some_and(|value| !value.eq_ignore_ascii_case("open")) || !path.is_file() {
        return None;
    }
    let shell = desktop_shell()?;
    let directory = std::env::current_dir().ok()?;
    let operation = verb.map_or_else(VARIANT::default, |name| VARIANT::from(BSTR::from(name)));
    Some(unsafe {
        shell.ShellExecute(&shell_path(path), &VARIANT::default(), &VARIANT::from(shell_path(&directory)),
            &operation, &VARIANT::from(SW_SHOWNORMAL.0))
    })
}
