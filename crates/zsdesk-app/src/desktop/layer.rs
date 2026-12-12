//! Desktop surfaces share Explorer's desktop view as their native parent.
use super::*;
use windows::Win32::{
    Foundation::RECT,
    Graphics::Gdi::ScreenToClient,
    UI::{HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
         Input::KeyboardAndMouse::{GetFocus, SetFocus}},
};

#[cfg(test)]
#[path = "layer_fixture.rs"]
pub(super) mod fixture;

/// Only accept the view beneath the Shell desktop, never a folder window.
pub(super) fn view() -> Option<HWND> {
    let view = desktop::desktop_defview()?;
    let root = unsafe { GetAncestor(view, GA_ROOT) };
    let mut root_process = 0;
    let mut view_process = 0;
    unsafe {
        GetWindowThreadProcessId(root, Some(&mut root_process));
        GetWindowThreadProcessId(view, Some(&mut view_process));
    }
    #[cfg(not(test))]
    let shell_process = {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)); }
        pid
    };
    // Native regression tests run on a private desktop with their own Shell view.
    #[cfg(test)]
    let shell_process = std::process::id();
    (shell_process != 0 && root_process == shell_process && view_process == shell_process).then_some(view)
}

pub(super) fn create_child(parent: HWND, class: PCWSTR, title: PCWSTR, style: WINDOW_EX_STYLE,
                           rect: RECT, instance: Option<HINSTANCE>) -> windows::core::Result<HWND> {
    // Match the Shell parent's DPI context for cross-process creation. Restore
    // the thread before placing the new child in the caller's screen coordinates.
    let previous = unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(parent)) };
    if previous.0.is_null() { return Err(windows::core::Error::from_thread()); }
    let created = unsafe { CreateWindowExW(style | WS_EX_NOPARENTNOTIFY, class, title,
        WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 1, 1, Some(parent), None, instance, None) };
    unsafe { SetThreadDpiAwarenessContext(previous); }
    let hwnd = created?;
    if let Err(error) = move_child(hwnd, rect) {
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(error);
    }
    Ok(hwnd)
}

pub(super) fn move_child(hwnd: HWND, rect: RECT) -> windows::core::Result<()> {
    let mut origin = POINT { x: rect.left, y: rect.top };
    unsafe {
        let parent = GetParent(hwnd)?;
        ScreenToClient(parent, &mut origin).ok()?;
        SetWindowPos(hwnd, None, origin.x, origin.y, rect.right - rect.left, rect.bottom - rect.top,
                     SWP_NOZORDER | SWP_NOACTIVATE)
    }
}

// Keyboard input goes to the child. Foreground activation belongs to the
// desktop root and may only be requested for an explicit user action.
pub(super) fn focus(hwnd: HWND) {
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.is_invalid() { return; }
    unsafe {
        if GetForegroundWindow() != root { let _ = SetForegroundWindow(root); }
        if GetForegroundWindow() == root && GetFocus() != hwnd { let _ = SetFocus(Some(hwnd)); }
    }
}

pub(super) fn press_target(point: POINT) -> HWND {
    let hit = unsafe { WindowFromPoint(point) };
    if super::class_name(hit) == host::FENCE_CLASS { hit } else { unsafe { GetAncestor(hit, GA_ROOT) } }
}

pub(super) fn under_pointer(hwnd: HWND, point: POINT) -> bool {
    let hit = unsafe { WindowFromPoint(point) };
    hit == hwnd || unsafe { IsChild(hwnd, hit) }.as_bool()
}

pub(super) fn has_focus(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == GetAncestor(hwnd, GA_ROOT) && GetFocus() == hwnd }
}
