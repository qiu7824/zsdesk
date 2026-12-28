//! When a larger font is the only reason to leave the system file renderer,
//! retain the leading space of the Windows list and small-icon views.
use super::*;
use zsdesk_core::model::explorer::{ExplorerUi, FileListSpacing};

#[cfg(test)]
#[path = "list_icon_pixels.rs"]
mod pixels;

pub(super) fn keep_gutter(ui: &ExplorerUi) -> bool {
    ui.interface_text_percent != 100
        && ui.file_list_spacing == FileListSpacing::System
        && !size_units::needs_list_at_default_size(ui)
}

pub(super) fn inset(area: LayoutRect, mode: i32, dpi: u32) -> LayoutRect {
    // FVM_SMALLICON, FVM_LIST
    if !matches!(mode, 2 | 3) {
        return area;
    }
    // DirectUI reserves about 40 DIP before the first icon. This belongs to
    // the pane, not the font or the per-item checkbox. Cap it in narrow panes.
    let gap = scale(40, dpi).min(area.width.max(0) / 6);
    LayoutRect::new(area.x + gap, area.y, area.width - gap, area.height)
}

impl WindowState {
    pub(super) fn file_view_mode_changed(&mut self) {
        if self.session.ui.interface_text_percent != 100 || self.file_layout.enabled() {
            self.apply_content_font();
            self.schedule_file_layout();
        } else if matches!(self.view_mode.0, 2 | 4) {
            // Windows 10 can keep a classic list even at default text size.
            file_layout::refresh_view_icons(self.view_hwnd);
        }
        if keep_gutter(&self.session.ui) && self.picker.is_none() && !self.columns.active {
            self.relayout();
            self.position_children();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_text_alone_preserves_system_indent_across_dpi_and_narrow_panes() {
        let mut ui = ExplorerUi::default();
        assert!(!keep_gutter(&ui));
        for percent in [115, 130, 150] {
            ui.interface_text_percent = percent;
            assert!(keep_gutter(&ui));
            for dpi in [96, 120, 144, 192, 240] {
                for width in [0, 1, 42, 300, 1200] {
                    let base = LayoutRect::new(80, 60, width, 460);
                    for mode in [2, 3] {
                        let inner = inset(base, mode, dpi);
                        assert_eq!(inner.right(), base.right());
                        assert_eq!(inner.x - base.x, scale(40, dpi).min(width / 6));
                    }
                    for mode in [1, 4, 6, 8] {
                        assert_eq!(inset(base, mode, dpi), base);
                    }
                }
            }
        }
        ui.folder_color_marks = true;
        assert!(!keep_gutter(&ui));
        ui.folder_color_marks = false;
        for spacing in [
            FileListSpacing::Compact,
            FileListSpacing::Normal,
            FileListSpacing::Relaxed,
        ] {
            ui.file_list_spacing = spacing;
            assert!(!keep_gutter(&ui));
        }
    }

    #[test]
    fn report_rows_follow_text_scale_without_replacing_shell_images() -> Result<()> {
        use windows::core::w;
        use windows::Win32::Graphics::Gdi::{GetStockObject, DEFAULT_GUI_FONT};
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            })
            .ok()?;
            struct Window(HWND);
            impl Drop for Window {
                fn drop(&mut self) {
                    let _ = unsafe { DestroyWindow(self.0) };
                }
            }
            let view = Window(CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                500,
                350,
                None,
                None,
                None,
                None,
            )?);
            let list = CreateWindowExW(
                WS_EX_NOACTIVATE,
                WC_LISTVIEWW,
                w!(""),
                WS_CHILD | WINDOW_STYLE(LVS_REPORT),
                0,
                0,
                500,
                350,
                Some(view.0),
                None,
                None,
                None,
            )?;
            crate::report_list::heading(list, 0, "名称", 320, true);
            crate::report_list::cell(list, 0, 0, "测试文件.txt");
            crate::report_list::cell(list, 1, 0, "另一个文件.txt");
            let rect = |i, kind| {
                let mut r = RECT {
                    left: kind,
                    ..Default::default()
                };
                assert_ne!(
                    SendMessageW(
                        list,
                        LVM_GETITEMRECT,
                        Some(WPARAM(i)),
                        Some(LPARAM((&mut r as *mut RECT) as isize))
                    )
                    .0,
                    0
                );
                r
            };
            let height = || rect(1, 0).top - rect(0, 0).top;
            let images =
                |kind| SendMessageW(list, LVM_GETIMAGELIST, Some(WPARAM(kind as usize)), None).0;
            let icons = ImageList_Create(16, 16, ILC_COLOR32, 1, 1);
            SendMessageW(
                list,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(icons.0)),
            );
            let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
            let set_percent = |percent: u32| {
                let dpi = (96 * percent + 50) / 100;
                file_layout::apply(
                    view.0,
                    font,
                    dpi,
                    percent != 100,
                    Default::default(),
                    FileListSpacing::System,
                );
                dpi
            };
            for checks in [false, true, false] {
                SendMessageW(
                    list,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(LVS_EX_CHECKBOXES as usize)),
                    Some(LPARAM(if checks {
                        LVS_EX_CHECKBOXES as isize
                    } else {
                        0
                    })),
                );
                let state = images(LVSIL_STATE);
                let before = height();
                let label = rect(0, LVIR_LABEL as i32).left;
                for percent in [115, 130, 150, 115] {
                    let dpi = set_percent(percent);
                    let row = height();
                    assert!(
                        (row - scale(28, dpi)).abs() <= 2 && row > before,
                        "{percent}%: {row}"
                    );
                    assert_eq!(rect(0, LVIR_LABEL as i32).left, label);
                    assert_eq!(images(LVSIL_SMALL), icons.0);
                    assert_eq!(images(LVSIL_STATE), state);
                }
                set_percent(100);
                assert_eq!(height(), before);
                assert_eq!(rect(0, LVIR_LABEL as i32).left, label);
                assert_eq!(images(LVSIL_STATE), state);
            }
        }
        Ok(())
    }
}
