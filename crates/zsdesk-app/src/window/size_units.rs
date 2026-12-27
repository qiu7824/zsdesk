//! The Shell still owns all columns, sorting, grouping and file metadata.
//! Change only the display text of the size cells in its native list view.
use super::*;
use windows::{
    core::Interface,
    Win32::UI::Shell::{IColumnManager, CM_COLUMNINFO, CM_MASK_NAME},
};
use zsdesk_core::model::explorer::{ExplorerUi, FileSizeUnit as Unit};
use zsdesk_ui::menus;

const CHOICES: [(&str, &str, Unit); 4] = [
    ("size-system", "系统默认", Unit::System),
    ("size-auto", "自动选择 KB、MB 或 GB", Unit::Automatic),
    ("size-mb", "MB", Unit::Megabytes),
    ("size-gb", "GB", Unit::Gigabytes),
];

pub(super) fn choice(id: &str) -> Option<Unit> {
    CHOICES
        .iter()
        .find(|entry| entry.0 == id)
        .map(|entry| entry.2)
}

pub(super) fn menu(unit: Unit) -> menus::MenuItemSpec {
    menus::submenu(
        zsdesk_core::i18n::text("文件大小单位"),
        CHOICES
            .into_iter()
            .map(|(id, name, value)| {
                menus::entry(zsdesk_core::i18n::text(name), id, true, unit == value)
            })
            .collect(),
    )
}

pub(super) fn needs_list(ui: &ExplorerUi) -> bool {
    ui.interface_text_percent != 100 || needs_list_at_default_size(ui)
}

pub(super) fn needs_list_at_default_size(ui: &ExplorerUi) -> bool {
    ui.file_size_unit != Unit::System || ui.folder_color_marks || ui.thumbnail_folder_sizes
}

impl WindowState {
    pub(super) fn sync_size_unit(&mut self, unit: Unit) {
        if self.session.ui.file_size_unit == unit {
            return;
        }
        self.session.ui.file_size_unit = unit;
        // A fresh view also drops any LVIF_DI_SETITEM text cached by DefView.
        self.native_theme_dark = None;
        self.other_pane.native_theme_dark = None;
        self.rebuild_color_scheme_views();
    }
}

// The default Windows Details size is expressed in whole KiB. Only reformat
// those strings. Do not read files, resolve cloud placeholders or ask a remote
// provider for properties from a paint callback.
fn display(value: &str, unit: Unit) -> Option<String> {
    if unit == Unit::System {
        return None;
    }
    let value =
        value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}'));
    let number = ["KB", "kb", "kB", "КБ", "Ko", "ko", "千字节"]
        .iter()
        .find_map(|suffix| value.strip_suffix(suffix))?
        .trim();
    let mut kb = 0u64;
    let mut digits = 0;
    let mut grouped = false;
    for c in number.chars() {
        if c.is_ascii_digit() {
            kb = kb.checked_mul(10)?.checked_add(u64::from(c as u8 - b'0'))?;
            digits += 1;
        } else if c.is_whitespace() || matches!(c, ',' | '.' | '\'' | '\u{066c}') {
            // Do not reinterpret a provider's fractional "1.50 KB" as 150 KB.
            if digits == 0 || digits > 3 || (grouped && digits != 3) {
                return None;
            }
            digits = 0;
            grouped = true;
        } else if !matches!(c, '\u{200e}' | '\u{200f}') {
            return None;
        }
    }
    if digits == 0 || (grouped && digits != 3) {
        return None;
    }
    let (scale, suffix) = match unit {
        Unit::Automatic if kb < 1024 => return None,
        Unit::Megabytes => (1024u64, "MB"),
        Unit::Automatic if kb < 1024 * 1024 => (1024, "MB"),
        Unit::Automatic | Unit::Gigabytes => (1024 * 1024, "GB"),
        Unit::System => return None,
    };
    let n = kb as f64 / scale as f64;
    if kb > 0 && n < 0.01 {
        Some(format!("< 0.01 {suffix}"))
    } else {
        Some(format!("{n:.2} {suffix}"))
    }
}

struct ColumnText {
    list: HWND,
    unit: Unit,
    names: Vec<Vec<u16>>,
}

fn column_title(list: HWND, column: i32) -> Option<Vec<u16>> {
    let mut text = [0u16; 128];
    let mut item = LVCOLUMNW {
        mask: LVCF_TEXT,
        pszText: PWSTR(text.as_mut_ptr()),
        cchTextMax: text.len() as i32,
        ..Default::default()
    };
    let ok = unsafe {
        SendMessageW(
            list,
            LVM_GETCOLUMNW,
            Some(WPARAM(column as usize)),
            Some(LPARAM((&mut item as *mut LVCOLUMNW) as isize)),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    Some(text[..text.iter().position(|v| *v == 0)?].to_vec())
}

const SUBCLASS: usize = 0x5a53_554e;

pub(super) fn install(browser: &ExplorerBrowserHost, unit: Unit) {
    let Some(view) = browser.view_window() else {
        return;
    };
    let Some(list) = find_list(view) else {
        return;
    };
    let Ok(parent) = (unsafe { GetParent(list) }) else {
        return;
    };
    let mut old = 0;
    if unsafe {
        windows::Win32::UI::Shell::GetWindowSubclass(
            parent,
            Some(procedure),
            SUBCLASS,
            Some(&mut old),
        )
    }
    .as_bool()
    {
        if old != 0 {
            let state = unsafe { &mut *(old as *mut ColumnText) };
            state.unit = unit;
            state.list = list;
        }
        return;
    }
    let Ok(manager) =
        unsafe { browser.current_view() }.and_then(|view| view.cast::<IColumnManager>())
    else {
        return;
    };
    let mut names = Vec::new();
    for key in [
        zsdesk_windows::shell::commands::PKEY_SIZE,
        zsdesk_windows::shell::folder_totals::PKEY_TOTAL_SIZE,
    ] {
        let mut info = CM_COLUMNINFO {
            cbSize: size_of::<CM_COLUMNINFO>() as u32,
            dwMask: CM_MASK_NAME.0 as u32,
            ..Default::default()
        };
        if unsafe { manager.GetColumnInfo(&key, &mut info) }.is_ok() {
            let name = info
                .wszName
                .into_iter()
                .take_while(|c| *c != 0)
                .collect::<Vec<_>>();
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        return;
    }
    let data = Box::into_raw(Box::new(ColumnText { list, unit, names }));
    if !unsafe { SetWindowSubclass(parent, Some(procedure), SUBCLASS, data as usize) }.as_bool() {
        unsafe {
            drop(Box::from_raw(data));
        }
    } else {
        let _ = unsafe { InvalidateRect(Some(list), None, false) };
    }
}

pub(super) fn find_list(view: HWND) -> Option<HWND> {
    unsafe extern "system" fn visit(window: HWND, param: LPARAM) -> windows::core::BOOL {
        let mut name = [0u16; 32];
        let count = unsafe { GetClassNameW(window, &mut name) }.max(0) as usize;
        if "SysListView32"
            .encode_utf16()
            .eq(name[..count].iter().copied())
        {
            unsafe {
                *(param.0 as *mut HWND) = window;
            }
            return false.into();
        }
        true.into()
    }
    let mut list = HWND::default();
    let _ = unsafe {
        EnumChildWindows(
            Some(view),
            Some(visit),
            LPARAM((&mut list as *mut HWND) as isize),
        )
    };
    (!list.is_invalid()).then_some(list)
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(procedure), id);
            drop(Box::from_raw(data as *mut ColumnText));
        }
    }
    if msg != WM_NOTIFY
        || lp.0 == 0
        || unsafe { (*(lp.0 as *const NMHDR)).code } != LVN_GETDISPINFOW
    {
        return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    }
    let info = lp.0 as *mut NMLVDISPINFOW;
    let request = unsafe { (*info).item };
    let list = unsafe { (*info).hdr.hwndFrom };
    if request.iSubItem <= 0
        || request.iItem < 0
        || request.mask.0 & LVIF_TEXT.0 == 0
        || request.cchTextMax <= 1
        || request.pszText.is_null()
        || request.pszText.0 as usize == usize::MAX
        || list != unsafe { (*(data as *const ColumnText)).list }
    {
        return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    }
    // Take copies before invoking the provider; it can re-enter and tear down the view.
    let unit = unsafe { (*(data as *const ColumnText)).unit };
    let result = unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    let response = unsafe { (*info).item };
    if response.pszText.is_null() || response.pszText.0 as usize == usize::MAX {
        return result;
    }
    let mut live = 0;
    if !unsafe {
        windows::Win32::UI::Shell::GetWindowSubclass(hwnd, Some(procedure), id, Some(&mut live))
    }
    .as_bool()
        || live != data
    {
        return result;
    }
    let max = (request.cchTextMax as usize).min(96);
    let mut len = 0;
    while len < max && unsafe { *response.pszText.0.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max {
        return result;
    }
    let source =
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(response.pszText.0, len) });
    let Some(formatted) = display(&source, unit) else {
        return result;
    };
    let Some(title) = column_title(list, request.iSubItem) else {
        return result;
    };
    if !unsafe {
        windows::Win32::UI::Shell::GetWindowSubclass(hwnd, Some(procedure), id, Some(&mut live))
    }
    .as_bool()
        || live != data
        || !unsafe { &*(data as *const ColumnText) }
            .names
            .contains(&title)
    {
        return result;
    }
    let output = wide(&formatted);
    if output.len() <= request.cchTextMax as usize {
        // Never modify a provider-owned or shared string. Return the caller's
        // original writable buffer, which lives through this notification.
        unsafe {
            std::ptr::copy_nonoverlapping(output.as_ptr(), request.pszText.0, output.len());
            (*info).item.pszText = request.pszText;
            (*info).item.mask.0 &= !LVIF_DI_SETITEM.0;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_size_strings_keep_units_sort_values_and_small_nonzero_files_distinct() {
        assert_eq!(
            display("4,155,557 KB", Unit::Automatic).as_deref(),
            Some("3.96 GB")
        );
        assert_eq!(
            display("2\u{a0}048 KB", Unit::Automatic).as_deref(),
            Some("2.00 MB")
        );
        assert_eq!(
            display("1.048.576 KB", Unit::Megabytes).as_deref(),
            Some("1024.00 MB")
        );
        assert_eq!(
            display("1 KB", Unit::Gigabytes).as_deref(),
            Some("< 0.01 GB")
        );
        assert_eq!(display("0 KB", Unit::Gigabytes).as_deref(), Some("0.00 GB"));
        assert_eq!(display("225 KB", Unit::Automatic), None);
        assert_eq!(display("1.50 KB", Unit::Megabytes), None);
        assert_eq!(display("12,34 KB", Unit::Gigabytes), None);
        for s in [
            "",
            "2026-02-04",
            "1,500 KB.txt",
            "1 MB",
            "184467440737095516160 KB",
        ] {
            assert_eq!(display(s, Unit::Automatic), None);
        }
        assert_eq!(display("1,234 KB", Unit::System), None);
        for (id, _, unit) in CHOICES {
            assert_eq!(choice(id), Some(unit));
        }
    }
}

#[cfg(test)]
pub(super) fn verify_native(browser: &ExplorerBrowserHost) -> Result<()> {
    use anyhow::ensure;
    use zsdesk_windows::shell::commands::{PKEY_NAME, PKEY_SIZE};
    let shell = unsafe { browser.current_view()? };
    let columns: IColumnManager = shell.cast()?;
    unsafe {
        columns.SetColumns(&[PKEY_NAME, PKEY_SIZE])?;
    }
    let list =
        find_list(browser.view_window().context("view window")?).context("no native list")?;
    install(browser, Unit::Automatic);
    let mut text = [0u16; 128];
    let mut item = LVITEMW {
        mask: LVIF_TEXT,
        iSubItem: 1,
        pszText: PWSTR(text.as_mut_ptr()),
        cchTextMax: text.len() as i32,
        ..Default::default()
    };
    let mut labels = Vec::new();
    for row in 0..3 {
        text.fill(0);
        let count = unsafe {
            SendMessageW(
                list,
                LVM_GETITEMTEXTW,
                Some(WPARAM(row)),
                Some(LPARAM((&mut item as *mut LVITEMW) as isize)),
            )
        }
        .0
        .max(0) as usize;
        labels.push(String::from_utf16_lossy(&text[..count.min(text.len())]));
    }
    let title = column_title(list, 1).map(|v| String::from_utf16_lossy(&v));
    ensure!(
        labels.iter().any(|value| value == "2.00 MB"),
        "missing MB value, size column {title:?}, actual {labels:?}"
    );
    Ok(())
}
