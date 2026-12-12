//! A minimal Shell hierarchy for native tests on their private desktop.
use super::*;
use windows::Win32::Foundation::RECT;

pub(in crate::desktop) unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub(in crate::desktop) struct Desktop {
    pub root: HWND,
    pub view: HWND,
}

impl Desktop {
    pub(in crate::desktop) fn new() -> windows::core::Result<Self> {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        for class in [w!("WorkerW"), w!("SHELLDLL_DefView")] {
            unsafe { RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(procedure),
                hInstance: instance, lpszClassName: class, ..Default::default() }); }
        }
        let root = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("WorkerW"), None,
            WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN, -160, -80, 3200, 2000, None, None, Some(instance), None) }?;
        let mut desktop = Self { root, view: HWND::default() };
        desktop.replace_view()?;
        Ok(desktop)
    }

    pub(in crate::desktop) fn replace_view(&mut self) -> windows::core::Result<()> {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        let mut bounds = RECT::default();
        unsafe {
            GetClientRect(self.root, &mut bounds)?;
            self.view = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("SHELLDLL_DefView"), None,
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN, 0, 0, bounds.right, bounds.bottom,
                Some(self.root), None, Some(instance), None)?;
        }
        Ok(())
    }
}
impl Drop for Desktop {
    fn drop(&mut self) { let _ = unsafe { DestroyWindow(self.root) }; }
}
