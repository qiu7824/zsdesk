//! One click-through outline for the pending tab tear-off. Use exactly the
//! same monitor-relative calculation on mouse move and on button release.
use super::*;
use windows::Win32::{
    Graphics::Gdi::{
        CombineRgn, CreateRectRgn, FillRect, GetMonitorInfoW, MonitorFromPoint, SetWindowRgn,
        MONITORINFO, MONITOR_DEFAULTTONEAREST, RGN_DIFF, RGN_ERROR,
    },
    System::SystemInformation::GetTickCount64,
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
};
use zsdesk_core::model::explorer::TabPlacement;

fn fit(
    work: RECT,
    screen: POINT,
    size: (i32, i32),
    anchor: POINT,
    dpi: u32,
) -> Option<WindowPlacement> {
    let w = work.right.checked_sub(work.left)?.min(32767);
    let h = work.bottom.checked_sub(work.top)?.min(32767);
    if w < 480 || h < 320 {
        return None;
    }
    let width = size.0.clamp(scale(640, dpi).min(w), w);
    let height = size.1.clamp(scale(420, dpi).min(h), h);
    Some(WindowPlacement {
        x: screen
            .x
            .saturating_sub(anchor.x.clamp(0, width - 1))
            .clamp(work.left, work.right - width),
        y: screen
            .y
            .saturating_sub(anchor.y.clamp(0, height - 1))
            .clamp(work.top, work.bottom - height),
        width,
        height,
        maximized: false,
    })
}

impl WindowState {
    pub(super) fn detached_placement(&self, drag: TabDrag) -> Option<WindowPlacement> {
        let mut screen = drag.point;
        if !unsafe { ClientToScreen(self.hwnd, &mut screen) }.as_bool() {
            return None;
        }
        let monitor = unsafe { MonitorFromPoint(screen, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return None;
        }
        let mut dpi = self.dpi.max(96);
        let mut dy = dpi;
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy) };
        let dpi = dpi.max(96);
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rect) }.ok()?;
        if unsafe { IsZoomed(self.hwnd) }.as_bool() || self.fullscreen_restore.is_some() {
            let mut normal = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if let Some(full) = self.fullscreen_restore {
                normal = full.placement;
            } else {
                unsafe { GetWindowPlacement(self.hwnd, &mut normal) }.ok()?;
            }
            rect = normal.rcNormalPosition;
        }
        let convert = |x: i32| {
            ((i64::from(x) * i64::from(dpi)) / i64::from(self.dpi.max(96))).clamp(0, 32767) as i32
        };
        let work = info.rcWork;
        let size = (
            convert(rect.right - rect.left),
            convert(rect.bottom - rect.top),
        );
        let slot = self
            .layout
            .tabs
            .iter()
            .find(|s| s.index == drag.index)?
            .rect;
        let grab_x = convert(drag.start.x - slot.x);
        let grab_y = convert(drag.start.y - slot.y);
        let anchor = match self.session.ui.tab_placement {
            TabPlacement::Top => POINT {
                x: scale(12, dpi) + grab_x,
                y: convert(drag.start.y),
            },
            TabPlacement::Left => POINT {
                x: convert(drag.start.x),
                y: scale(48, dpi) + grab_y,
            },
            TabPlacement::Right => POINT {
                x: size.0.min(work.right - work.left)
                    - convert(self.client_size().0 - drag.start.x),
                y: scale(48, dpi) + grab_y,
            },
        };
        fit(work, screen, size, anchor, dpi)
    }

    pub(super) fn preview_detached_tab(&mut self, drag: TabDrag) {
        let mut screen = drag.point;
        if !unsafe { ClientToScreen(self.hwnd, &mut screen) }.as_bool() {
            self.tab_outline = None;
            return;
        }
        let peer = unsafe { GetAncestor(WindowFromPoint(screen), GA_ROOT) };
        if peer != self.hwnd
            && !peer.is_invalid()
            && tab_transfer::profile_window(peer, &self.config_path)
        {
            self.tab_outline = None;
            return;
        }
        let Some(bounds) = self.detached_placement(drag) else {
            self.tab_outline = None;
            return;
        };
        if self.tab_outline.is_none() {
            self.tab_outline = Outline::new(self.hwnd, colorref(self.palette.accent));
        }
        if let Some(outline) = self.tab_outline.as_mut() {
            if !outline.place(bounds) {
                self.tab_outline = None;
            }
        }
    }
}

pub(super) struct Outline {
    hwnd: HWND,
    last: Option<WindowPlacement>,
}

const FADE: usize = 1;
const OPACITY: u8 = 220;
unsafe extern "system" fn paint(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    color: usize,
    started: usize,
) -> LRESULT {
    unsafe {
        match message {
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let brush = CreateSolidBrush(COLORREF(color as u32));
                if !brush.is_invalid() {
                    let _ = FillRect(dc, &ps.rcPaint, brush);
                    let _ = DeleteObject(brush.into());
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == FADE => {
                let age = GetTickCount64().saturating_sub(started as u64).min(120);
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 100 + age as u8, LWA_ALPHA);
                if age == 120 {
                    let _ = KillTimer(Some(hwnd), FADE);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(paint), color);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wp, lp)
    }
}

impl Outline {
    fn new(owner: HWND, color: u32) -> Option<Self> {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
                windows::core::w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                None,
                None,
            )
            .ok()?;
            let result = Self { hwnd, last: None };
            SetWindowSubclass(hwnd, Some(paint), color as usize, GetTickCount64() as usize)
                .ok()
                .ok()?;
            let mut animate = 0i32;
            let _ = SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut animate as *mut i32).cast()),
                Default::default(),
            );
            let fade = animate != 0
                && !theme::high_contrast()
                && SetTimer(Some(hwnd), FADE, 16, None) != 0;
            SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0),
                if fade { 100 } else { OPACITY },
                LWA_ALPHA,
            )
            .ok()?;
            Some(result)
        }
    }
    fn place(&mut self, b: WindowPlacement) -> bool {
        if self.last == Some(b) {
            return true;
        }
        unsafe {
            if self
                .last
                .is_none_or(|p| p.width != b.width || p.height != b.height)
            {
                let edge = scale(3, GetDpiForWindow(self.hwnd));
                let outer = CreateRectRgn(0, 0, b.width, b.height);
                let inner = CreateRectRgn(edge, edge, b.width - edge, b.height - edge);
                let ready = !outer.is_invalid()
                    && !inner.is_invalid()
                    && CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF) != RGN_ERROR;
                if !inner.is_invalid() {
                    let _ = DeleteObject(inner.into());
                }
                if !ready || SetWindowRgn(self.hwnd, Some(outer), false) == 0 {
                    if !outer.is_invalid() {
                        let _ = DeleteObject(outer.into());
                    }
                    return false;
                }
            }
            if SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                b.x,
                b.y,
                b.width,
                b.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            )
            .is_err()
            {
                return false;
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.last = Some(b);
        true
    }
}
impl Drop for Outline {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_uses_cursor_and_clamps_to_negative_monitor_work_area() {
        let work = RECT {
            left: -1920,
            top: 32,
            right: 0,
            bottom: 1100,
        };
        let p = fit(
            work,
            POINT { x: -1200, y: 128 },
            (960, 650),
            POINT { x: 92, y: 20 },
            120,
        )
        .unwrap();
        assert_eq!(
            (p.x, p.y, p.width, p.height, p.maximized),
            (-1292, 108, 960, 650, false)
        );
        let p = fit(
            work,
            POINT { x: -2, y: 1098 },
            (960, 650),
            POINT { x: 92, y: 20 },
            120,
        )
        .unwrap();
        assert_eq!((p.x + p.width, p.y + p.height), (0, 1100));
        let p = fit(
            work,
            POINT { x: -1999, y: 0 },
            (3600, 2200),
            POINT { x: 72, y: 14 },
            144,
        )
        .unwrap();
        assert_eq!((p.x, p.y, p.width, p.height), (-1920, 32, 1920, 1068));
    }
    #[test]
    #[ignore = "Isolated tool window, synthetic mouse positions only"]
    fn native_tear_off_outline_is_transparent_and_released() -> Result<()> {
        use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_STANDARD_CLASSES,
            })
            .ok()?;
            let owner = CreateWindowExW(
                WS_EX_NOACTIVATE,
                windows::core::w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                400,
                300,
                None,
                None,
                None,
                None,
            )?;
            let mut outline = Outline::new(owner, 0x663300).context("outline")?;
            let hwnd = outline.hwnd;
            let b = WindowPlacement {
                x: 200,
                y: 70,
                width: 640,
                height: 410,
                maximized: false,
            };
            anyhow::ensure!(outline.place(b));
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r)?;
            assert_eq!((r.left, r.top, r.right, r.bottom), (200, 70, 840, 480));
            let region = CreateRectRgn(0, 0, 0, 0);
            let got = GetWindowRgn(hwnd, region);
            let border = PtInRegion(region, 1, 1).as_bool();
            let center = PtInRegion(region, 100, 100).as_bool();
            let _ = DeleteObject(region.into());
            assert_ne!(got, RGN_ERROR);
            assert!(border && !center);
            assert_eq!(
                SendMessageW(hwnd, WM_NCHITTEST, None, None).0,
                HTTRANSPARENT as isize
            );
            assert_ne!(GetForegroundWindow(), hwnd);
            drop(outline);
            assert!(!IsWindow(Some(hwnd)).as_bool());
            DestroyWindow(owner)?;
        }
        Ok(())
    }
}
