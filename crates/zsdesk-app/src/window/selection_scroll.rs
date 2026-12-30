//! Keep an ordinary point selection at the top of the same file view.
//! DefView can reveal its previous focus item while handling button-down.
//! Navigation, keyboard movement, dragging and explicit reveals own their scroll.
use super::*;
use std::time::{Duration, Instant};
use windows::{
    core::{Interface, HRESULT},
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{IFolderView2, IShellView, SVGIO_SELECTION, SVSI_ENSUREVISIBLE},
    },
};

#[derive(Default)]
pub(super) struct Click(Option<Press>);
struct Press {
    view: HWND,
    target: HWND,
    identity: pane_input::Identity,
    point: POINT,
    started: Instant,
    row: Option<usize>,
    selection_changed: bool,
    input: global_search::InputWatch,
}

fn position(list: HWND) -> Option<i32> {
    let mut info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        ..Default::default()
    };
    unsafe { GetScrollInfo(list, SB_VERT, &mut info) }.ok()?;
    (info.nMax > info.nMin
        && i64::from(info.nMax) - i64::from(info.nMin) + 1 > i64::from(info.nPage))
    .then_some(info.nPos - info.nMin)
}

// DirectUI can return E_FAIL instead of an index when the starting
// position is off screen. Probe both neighbours of the first item. Preserve
// "unsupported" for providers that do not implement GetVisibleItem.
fn first_visible(view: &IFolderView2) -> Option<bool> {
    let probe = |from, back: bool| {
        let mut index = -1;
        let status =
            unsafe { (view.vtable().GetVisibleItem)(view.as_raw(), from, back.into(), &mut index) };
        (status, index)
    };
    let (forward, next) = probe(-1, false);
    if forward == HRESULT(0) {
        return Some(next == 0);
    }
    let (back, previous) = probe(1, true);
    if back == HRESULT(0) {
        return Some(previous == 0);
    }
    let unavailable = windows::Win32::Foundation::E_FAIL;
    if forward == unavailable
        && back == unavailable
        && unsafe { view.ItemCount(windows::Win32::UI::Shell::SVGIO_ALLVIEW) }.is_ok_and(|n| n > 1)
    {
        Some(false)
    } else {
        None
    }
}

fn list_row(list: HWND, point: POINT) -> Option<usize> {
    if position(list) != Some(0) {
        return None;
    }
    let mut hit = LVHITTESTINFO {
        pt: point,
        iItem: -1,
        ..Default::default()
    };
    unsafe {
        let message = if GetWindowLongW(list, GWL_STYLE) as u32 & LVS_TYPEMASK == LVS_REPORT {
            LVM_SUBITEMHITTEST
        } else {
            LVM_HITTEST
        };
        let i = SendMessageW(
            list,
            message,
            None,
            Some(LPARAM(&mut hit as *mut _ as isize)),
        )
        .0;
        if i < 0 || hit.flags.0 & (LVHT_EX_GROUP.0 | LVHT_ONITEMSTATEICON.0) != 0 {
            return None;
        }
        let mut row = RECT {
            left: LVIR_BOUNDS as i32,
            ..Default::default()
        };
        let mut client = RECT::default();
        GetClientRect(list, &mut client).ok()?;
        if SendMessageW(
            list,
            LVM_GETITEMRECT,
            Some(WPARAM(i as usize)),
            Some(LPARAM(&mut row as *mut _ as isize)),
        )
        .0 == 0
            || row.top < 0
            || row.bottom > client.bottom
        {
            return None;
        }
        Some(i as usize)
    }
}

fn restore_list(list: HWND, row: usize) -> bool {
    if !position(list).is_some_and(|n| n > 0) {
        return false;
    }
    unsafe {
        if SendMessageW(list, LVM_GETSELECTEDCOUNT, None, None).0 != 1
            || SendMessageW(
                list,
                LVM_GETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(LVIS_SELECTED.0 as isize)),
            )
            .0 == 0
        {
            return false;
        }
        SendMessageW(list, WM_VSCROLL, Some(WPARAM(SB_TOP.0 as usize)), None);
    }
    true
}

fn restore_shell(shell: &IShellView) -> Option<bool> {
    let view: IFolderView2 = shell.cast().ok()?;
    if first_visible(&view)? || unsafe { view.ItemCount(SVGIO_SELECTION) }.ok()? != 1 {
        return Some(false);
    }
    // No focus, selection, or edit flags. Only make the first item visible.
    let item = unsafe { view.Item(0) }.ok()?;
    if item.is_null() {
        return None;
    }
    let result = unsafe { shell.SelectItem(item, SVSI_ENSUREVISIBLE.0 as u32 | 0x8000_0000) };
    unsafe { CoTaskMemFree(Some(item.cast())) };
    Some(result.is_ok())
}

#[cfg(test)]
pub(super) fn check_direct_ui(shell: &IShellView, pump: impl Fn()) -> Result<()> {
    use anyhow::ensure;
    use windows::Win32::UI::Shell::{SVSI_DESELECTOTHERS, SVSI_SELECT};
    let view: IFolderView2 = shell.cast()?;
    let select = |index, flags| -> Result<()> {
        let pidl = unsafe { view.Item(index) }?;
        ensure!(!pidl.is_null());
        let done = unsafe { shell.SelectItem(pidl, flags) };
        unsafe { CoTaskMemFree(Some(pidl.cast())) };
        done?;
        pump();
        Ok(())
    };
    ensure!(
        first_visible(&view) == Some(true),
        "DirectUI initial top {:?}",
        first_visible(&view)
    );
    select(
        145,
        (SVSI_SELECT.0
            | SVSI_DESELECTOTHERS.0
            | SVSI_ENSUREVISIBLE.0
            | windows::Win32::UI::Shell::SVSI_FOCUSED.0) as u32,
    )?;
    ensure!(
        unsafe { view.GetVisibleItem(144, false) }.ok() == Some(145),
        "DirectUI fixture did not reach the far row"
    );
    ensure!(
        first_visible(&view) == Some(false),
        "DirectUI scrolled state {:?}",
        first_visible(&view)
    );
    ensure!(
        restore_shell(shell) == Some(true),
        "DirectUI declined restoration"
    );
    pump();
    ensure!(
        first_visible(&view) == Some(true),
        "DirectUI did not return to first row: {:?}",
        first_visible(&view)
    );
    let pidl = unsafe { view.Item(145) }?;
    ensure!(!pidl.is_null());
    let state = unsafe { view.GetSelectionState(pidl) };
    unsafe { CoTaskMemFree(Some(pidl.cast())) };
    ensure!(
        state? & SVSI_SELECT.0 as u32 != 0,
        "restoring scroll cleared selection"
    );
    Ok(())
}

impl Press {
    fn begin(slot: &Slot, msg: &MSG) -> Option<Self> {
        if msg.wParam.0 & !1 != 0 || unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 {
            return None;
        }
        let mut class = [0u16; 32];
        let n = unsafe { GetClassNameW(msg.hwnd, &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if !matches!(class.as_str(), "SysListView32" | "DirectUIHWND") {
            return None;
        }
        let (view, identity, shell) = {
            let guard = slot.try_borrow().ok()?;
            let state = guard.as_ref()?;
            let (view, source) = state.file_view_for_input(msg.hwnd)?;
            if source != state.browser_source
                || state.picker.is_some()
                || state.current_location().as_path().is_none()
            {
                return None;
            }
            let shell = if class == "DirectUIHWND" {
                Some(unsafe { state.browser.as_ref()?.current_view() }.ok()?)
            } else {
                None
            };
            (view, state.identity_for_source(source)?, shell)
        };
        let row = if let Some(shell) = shell {
            // DirectUI implements its own scrollbars in the same HWND.
            // A track or thumb press does not belong to a file row.
            let mut client = RECT::default();
            unsafe { GetClientRect(msg.hwnd, &mut client) }.ok()?;
            let x = msg.lParam.0 as i16 as i32;
            let y = (msg.lParam.0 >> 16) as i16 as i32;
            let dpi = unsafe { GetDpiForWindow(msg.hwnd) }.max(96);
            if x < 0
                || y < 0
                || x >= client.right - unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) }
                || y >= client.bottom - unsafe { GetSystemMetricsForDpi(SM_CYHSCROLL, dpi) }
            {
                return None;
            }
            let folder: IFolderView2 = shell.cast().ok()?;
            if !first_visible(&folder)? {
                return None;
            }
            None
        } else {
            Some(list_row(
                msg.hwnd,
                POINT {
                    x: msg.lParam.0 as i16 as i32,
                    y: (msg.lParam.0 >> 16) as i16 as i32,
                },
            )?)
        };
        Some(Self {
            view,
            target: msg.hwnd,
            identity,
            point: msg.pt,
            started: Instant::now(),
            row,
            selection_changed: false,
            input: global_search::InputWatch::new()?,
        })
    }
    fn valid(&self, msg: &MSG) -> bool {
        self.started.elapsed() < Duration::from_millis(350)
            && !self.input.changed()
            && !matches!(
                msg.message,
                WM_CANCELMODE
                    | WM_MOUSEWHEEL
                    | WM_MOUSEHWHEEL
                    | WM_VSCROLL
                    | WM_HSCROLL
                    | WM_LBUTTONDBLCLK
                    | WM_SHELL_NAVIGATED
                    | WM_SHELL_NAVIGATION_FAILED
                    | WM_OPEN_REQUEST
                    | WM_ACTION
                    | WM_SIZE
                    | WM_DPICHANGED
                    | WM_KILLFOCUS
                    | WM_CLOSE
            )
            && (!matches!(msg.message, WM_LBUTTONUP | WM_MOUSEMOVE)
                || (self.target == msg.hwnd
                    && self.point.x.abs_diff(msg.pt.x) <= 3
                    && self.point.y.abs_diff(msg.pt.y) <= 3))
    }
}

impl Click {
    pub(super) fn before(&mut self, slot: &Slot, msg: &MSG) {
        if msg.message == WM_LBUTTONDOWN {
            self.0 = Press::begin(slot, msg);
        } else if self.0.as_ref().is_some_and(|p| !p.valid(msg)) {
            self.0 = None;
        }
    }
    pub(super) fn after(&mut self, slot: &Slot, msg: &MSG) {
        if !matches!(msg.message, WM_SHELL_SELECTION_CHANGED | WM_LBUTTONUP) {
            return;
        }
        let Some(press) = self.0.as_mut() else {
            return;
        };
        if !press.valid(msg)
            || (msg.message == WM_SHELL_SELECTION_CHANGED && msg.wParam.0 != press.identity.source)
        {
            return;
        }
        press.selection_changed |= msg.message == WM_SHELL_SELECTION_CHANGED;
        if (press.row.is_none() && !press.selection_changed)
            || unsafe { GetKeyState(VK_LBUTTON.0 as i32) } < 0
        {
            return;
        }
        let shell = {
            let Ok(guard) = slot.try_borrow() else {
                return;
            };
            let Some(state) = guard.as_ref() else {
                return;
            };
            if state.view_hwnd != press.view
                || state.file_view_for_input(press.target)
                    != Some((press.view, press.identity.source))
                || state.identity_for_source(press.identity.source) != Some(press.identity)
            {
                self.0 = None;
                return;
            }
            if press.row.is_none() {
                state
                    .browser
                    .as_ref()
                    .and_then(|b| unsafe { b.current_view() }.ok())
            } else {
                None
            }
        };
        let restored = match press.row {
            Some(row) => restore_list(press.target, row),
            None => shell.as_ref().and_then(restore_shell).unwrap_or(false),
        };
        if restored {
            self.0 = None;
        }
    }
}
