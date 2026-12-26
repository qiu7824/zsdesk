//! DefView switches to SysListView32 for custom text sizes. A native list
//! sizes report rows to the tallest of its text and image slots. Use only
//! the otherwise empty state slot, never the Shell's actual small icons.
use super::*;
use windows::Win32::UI::Shell::GetWindowSubclass;

const ID: usize = 0x5a53_5248;
fn state_list(h: HWND) -> HIMAGELIST {
    HIMAGELIST(
        unsafe {
            SendMessageW(
                h,
                LVM_GETIMAGELIST,
                Some(WPARAM(LVSIL_STATE as usize)),
                None,
            )
        }
        .0,
    )
}
fn checkboxes(h: HWND) -> bool {
    unsafe { SendMessageW(h, LVM_GETEXTENDEDLISTVIEWSTYLE, None, None) }.0 as u32
        & LVS_EX_CHECKBOXES
        != 0
}

fn detach(h: HWND, owned: HIMAGELIST) {
    unsafe {
        if !RemoveWindowSubclass(h, Some(procedure), ID).as_bool() {
            return;
        }
        // Detach before destruction even if DefView uses LVS_SHAREIMAGELISTS.
        // Do not touch a state list that the Shell has since replaced.
        if state_list(h) == owned {
            SendMessageW(
                h,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_STATE as usize)),
                None,
            );
            let _ = ImageList_Destroy(Some(owned));
            // Common Controls caches the tallest state image in its small
            // image metrics. Re-read the SAME list to reset those metrics.
            let icons = SendMessageW(
                h,
                LVM_GETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                None,
            );
            SendMessageW(
                h,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(icons.0)),
            );
        }
    }
}
unsafe extern "system" fn procedure(
    h: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let replaces_state = msg == LVM_SETIMAGELIST && w.0 == LVSIL_STATE as usize;
    let adds_checkboxes = msg == LVM_SETEXTENDEDLISTVIEWSTYLE
        && (w.0 == 0 || w.0 as u32 & LVS_EX_CHECKBOXES != 0)
        && l.0 as u32 & LVS_EX_CHECKBOXES != 0;
    if msg == WM_DESTROY || replaces_state || adds_checkboxes {
        detach(h, HIMAGELIST(data as isize));
    }
    unsafe { DefSubclassProc(h, msg, w, l) }
}

pub(super) fn sync(list: HWND, scaled_dpi: Option<u32>) {
    let mode = unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32;
    let target = scaled_dpi
        .filter(|_| {
            matches!(mode, LV_VIEW_DETAILS | LV_VIEW_LIST | LV_VIEW_SMALLICON) && !checkboxes(list)
        })
        .map(|dpi| scale(28, dpi).saturating_sub(1).max(1));
    let mut saved = 0usize;
    if unsafe { GetWindowSubclass(list, Some(procedure), ID, Some(&mut saved)) }.as_bool() {
        let owned = HIMAGELIST(saved as isize);
        let (mut width, mut height) = (0, 0);
        if state_list(list) == owned
            && unsafe { ImageList_GetIconSize(owned, Some(&mut width), Some(&mut height)) }
                .as_bool()
            && target == Some(height)
        {
            return;
        }
        detach(list, owned);
    }
    let Some(height) = target else {
        return;
    };
    if state_list(list).0 != 0 {
        return;
    }
    unsafe {
        let pad = ImageList_Create(1, height, ILC_COLOR32, 1, 1);
        if pad.0 == 0 {
            return;
        }
        let original = SendMessageW(
            list,
            LVM_SETIMAGELIST,
            Some(WPARAM(LVSIL_STATE as usize)),
            Some(LPARAM(pad.0)),
        );
        if original.0 != 0
            || state_list(list) != pad
            || !SetWindowSubclass(list, Some(procedure), ID, pad.0 as usize).as_bool()
        {
            if state_list(list) == pad {
                SendMessageW(
                    list,
                    LVM_SETIMAGELIST,
                    Some(WPARAM(LVSIL_STATE as usize)),
                    Some(LPARAM(original.0)),
                );
            }
            let _ = ImageList_Destroy(Some(pad));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_rows_follow_text_scale_without_replacing_shell_images() -> Result<()> {
        use windows::core::w;
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            })
            .ok()?;
            let list = CreateWindowExW(
                WS_EX_NOACTIVATE,
                WC_LISTVIEWW,
                w!(""),
                WS_POPUP | WINDOW_STYLE(LVS_REPORT),
                0,
                0,
                500,
                350,
                None,
                None,
                None,
                None,
            )?;
            struct Window(HWND);
            impl Drop for Window {
                fn drop(&mut self) {
                    let _ = unsafe { DestroyWindow(self.0) };
                }
            }
            let _window = Window(list);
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
            let initial = height();
            let indent = rect(0, LVIR_LABEL as i32).left;
            let icons = ImageList_Create(16, 16, ILC_COLOR32, 1, 1);
            SendMessageW(
                list,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(icons.0)),
            );
            let baseline = height();
            let label = rect(0, LVIR_LABEL as i32).left;
            let mut first_indent = None;
            for percent in [115, 130, 150, 115] {
                let dpi = (96 * percent + 50) / 100;
                sync(list, Some(dpi));
                let row = height();
                println!(
                    "text {percent}% row={row} baseline={baseline} label_offset={}",
                    rect(0, LVIR_LABEL as i32).left - label
                );
                assert!((row - scale(28, dpi)).abs() <= 1 && row > baseline);
                // Common Controls may add a 3px gutter beside a state image.
                let left = rect(0, LVIR_LABEL as i32).left;
                assert!((0..=scale(4, GetDpiForWindow(list).max(96))).contains(&(left - label)));
                assert_eq!(*first_indent.get_or_insert(left), left);
                let owned = state_list(list);
                sync(list, Some(dpi));
                assert_eq!(state_list(list), owned);
                assert_eq!(
                    SendMessageW(
                        list,
                        LVM_GETIMAGELIST,
                        Some(WPARAM(LVSIL_SMALL as usize)),
                        None
                    )
                    .0,
                    icons.0
                );
            }
            sync(list, None);
            assert_eq!(height(), baseline);
            assert_eq!(rect(0, LVIR_LABEL as i32).left, label);
            assert_eq!(state_list(list).0, 0);
            sync(list, Some(125));
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(LVS_EX_CHECKBOXES as usize)),
                Some(LPARAM(LVS_EX_CHECKBOXES as isize)),
            );
            let boxes = state_list(list);
            sync(list, Some(144));
            assert_eq!(state_list(list), boxes);
            println!("native height={initial}, label offset={indent}");
        }
        Ok(())
    }
}
