//! A tall LVIR_ICON slot is normal. Measure the pixels ComCtl32 actually
//! paints, without relying on Explorer's icon cache or the user's file types.
use super::*;
use anyhow::ensure;
use windows::{
    core::w,
    Win32::Graphics::Gdi::{
        CreateDIBSection, GdiFlush, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    },
};

struct Images(HIMAGELIST);
impl Drop for Images {
    fn drop(&mut self) {
        let _ = unsafe { ImageList_Destroy(Some(self.0)) };
    }
}
struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}
struct Font(HFONT);
impl Drop for Font {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

fn square(side: i32) -> Result<Images> {
    let images = Images(unsafe { ImageList_Create(side, side, ILC_COLOR32, 1, 1) });
    ensure!(images.0 .0 != 0, "create square image list");
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }?;
    // An opaque pink outline and cyan centre expose both clipping and stretch.
    let pixels =
        unsafe { std::slice::from_raw_parts_mut(bits.cast::<u32>(), (side * side) as usize) };
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let (x, y) = (index as i32 % side, index as i32 / side);
        *pixel = if (2..side - 2).contains(&x) && (2..side - 2).contains(&y) {
            0xff08e7de
        } else {
            0xfffb08cf
        };
    }
    let index = unsafe { ImageList_Add(images.0, bitmap, None) };
    let _ = unsafe { DeleteObject(bitmap.into()) };
    ensure!(index == 0, "insert square image");
    Ok(images)
}

fn painted_size(list: HWND, surface: &Surface) -> (i32, i32) {
    let (mut left, mut top, mut right, mut bottom) = (surface.width, surface.height, -1, -1);
    unsafe {
        // Clear the previous frame. GDI's high byte is not an alpha contract.
        std::ptr::write_bytes(surface.bits, 0xff, surface.pixel_bytes() as usize);
        SendMessageW(
            list,
            WM_PRINTCLIENT,
            Some(WPARAM(surface.dc.0 as usize)),
            Some(LPARAM((PRF_CLIENT | PRF_ERASEBKGND) as isize)),
        );
        let _ = GdiFlush();
        let raw = std::slice::from_raw_parts(surface.bits, surface.pixel_bytes() as usize);
        for (i, px) in raw.chunks_exact(4).enumerate() {
            if px[2] > 200 && px[1] < 64 && px[0] > 155 {
                let (x, y) = (i as i32 % surface.width, i as i32 / surface.width);
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
        }
    }
    ((right - left + 1).max(0), (bottom - top + 1).max(0))
}

const W: i32 = 380;
const H: i32 = 160;

fn fixture(icons: &Images) -> Result<(Window, HWND)> {
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        })
        .ok()?;
    }
    let view = Window(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            W,
            H,
            None,
            None,
            None,
            None,
        )
    }?);
    let list = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            WC_LISTVIEWW,
            None,
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(LVS_REPORT | LVS_AUTOARRANGE | LVS_SHAREIMAGELISTS),
            0,
            0,
            W,
            H,
            Some(view.0),
            None,
            None,
            None,
        )
    }?;
    let msg = |m, w, l| unsafe { SendMessageW(list, m, Some(WPARAM(w)), Some(LPARAM(l))).0 };
    msg(LVM_SETIMAGELIST, LVSIL_SMALL as usize, icons.0 .0);
    msg(LVM_SETBKCOLOR, 0, 0x00ffffff);
    msg(LVM_SETTEXTCOLOR, 0, 0);
    crate::report_list::heading(list, 0, "名称", 300, true);
    let mut label = wide("报告.pdf");
    let mut item = LVITEMW {
        mask: LVIF_TEXT | LVIF_IMAGE,
        pszText: PWSTR(label.as_mut_ptr()),
        iImage: 0,
        ..Default::default()
    };
    ensure!(msg(LVM_INSERTITEMW, 0, &mut item as *mut _ as isize) == 0);
    Ok((view, list))
}

#[test]
fn removing_legacy_state_padding_restores_native_metrics_and_pixels() -> Result<()> {
    let surface = Surface::new(W, H).context("create test canvas")?;
    for (side, height) in [(16, 34), (20, 43)] {
        let icons = square(side)?;
        let pad = Images(unsafe { ImageList_Create(1, height, ILC_COLOR32, 1, 1) });
        ensure!(pad.0 .0 != 0, "create legacy test padding");
        let (view, list) = fixture(&icons)?;
        let msg = |m, w, l| unsafe { SendMessageW(list, m, Some(WPARAM(w)), Some(LPARAM(l))).0 };
        for mode in [LV_VIEW_DETAILS, LV_VIEW_SMALLICON] {
            msg(LVM_SETVIEW, mode as usize, 0);
            ensure!(msg(LVM_GETVIEW, 0, 0) == mode as isize);
            let sample = || {
                let spacing = msg(LVM_GETITEMSPACING, 1, 0) as u32;
                (
                    painted_size(list, &surface),
                    (spacing & 0xffff, spacing >> 16),
                )
            };
            let before = sample();
            // Both lists are private objects created by this test. Do not
            // modify any image list obtained from the Shell or a live view.
            ensure!(msg(LVM_GETIMAGELIST, LVSIL_STATE as usize, 0) == 0);
            msg(LVM_SETIMAGELIST, LVSIL_STATE as usize, pad.0 .0);
            let padded = sample();
            msg(LVM_SETIMAGELIST, LVSIL_STATE as usize, 0);
            let detached = sample();
            let font = HFONT(msg(WM_GETFONT, 0, 0) as *mut _);
            file_layout::apply(
                view.0,
                font,
                96,
                false,
                Default::default(),
                FileListSpacing::System,
            );
            let reset = sample();
            eprintln!("view={mode} icon={side}x{side} pad=1x{height} (painted_px,small_spacing) before={before:?} padded={padded:?} detached={detached:?} reset={reset:?}");
            ensure!(
                before.0 == (side, side) && reset == before,
                "did not recover the native image and row dimensions"
            );
            ensure!(msg(LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0) == icons.0 .0);
            ensure!(msg(LVM_GETIMAGELIST, LVSIL_STATE as usize, 0) == 0);
        }
    }
    Ok(())
}

#[test]
fn details_and_small_icons_keep_native_pixel_aspect() -> Result<()> {
    let surface = Surface::new(W, H).context("create test canvas")?;
    for dpi in [96, 120] {
        let side = scale(16, dpi);
        let icons = square(side)?;
        // Keep every label font alive until both native controls are destroyed.
        let mut fonts = Vec::new();
        let (view, list) = fixture(&icons)?;
        let msg = |m, w, l| unsafe { SendMessageW(list, m, Some(WPARAM(w)), Some(LPARAM(l))).0 };
        // Simulate the native message font independently of the ZSDesk
        // text setting. No changes to the desktop DPI or accessibility prefs.
        for system in [100, 125] {
            for percent in [100, 115, 130, 150, 100] {
                let ui = ExplorerUi {
                    interface_text_percent: percent,
                    ..Default::default()
                };
                let scaled = ui.interface_dpi(dpi);
                let mut metrics = NONCLIENTMETRICSW {
                    cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                    ..Default::default()
                };
                unsafe {
                    SystemParametersInfoForDpi(
                        SPI_GETNONCLIENTMETRICS.0,
                        metrics.cbSize,
                        Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
                        0,
                        dpi,
                    )
                }?;
                metrics.lfMessageFont.lfHeight =
                    metrics.lfMessageFont.lfHeight * system * i32::from(percent) / 10000;
                let font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
                ensure!(!font.is_invalid());
                fonts.push(Font(font));
                for checks in [false, true] {
                    msg(
                        LVM_SETEXTENDEDLISTVIEWSTYLE,
                        LVS_EX_CHECKBOXES as usize,
                        if checks {
                            LVS_EX_CHECKBOXES as isize
                        } else {
                            0
                        },
                    );
                    for mode in [LV_VIEW_DETAILS, LV_VIEW_SMALLICON, LV_VIEW_DETAILS] {
                        msg(LVM_SETVIEW, mode as usize, 0);
                        ensure!(
                            msg(LVM_GETVIEW, 0, 0) == mode as isize,
                            "native mode {mode}"
                        );
                        let state = msg(LVM_GETIMAGELIST, LVSIL_STATE as usize, 0);
                        if percent == 100 {
                            msg(WM_SETFONT, font.0 as usize, 0);
                        }
                        file_layout::apply(
                            view.0,
                            font,
                            scaled,
                            percent != 100,
                            Default::default(),
                            FileListSpacing::System,
                        );
                        let size = painted_size(list, &surface);
                        ensure!(size==(side,side),
                            "dpi={dpi} system={system}% app={percent}% checks={checks} view={mode}: painted={size:?}, expected {side}x{side}");
                        ensure!(msg(LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0) == icons.0 .0);
                        ensure!(msg(LVM_GETIMAGELIST, LVSIL_STATE as usize, 0) == state);
                    }
                }
            }
        }
    }
    Ok(())
}
