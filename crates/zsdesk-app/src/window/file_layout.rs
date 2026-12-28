//! File list density and scaled text. DefView still owns the row rectangles,
//! images, editing, selection and input.
use super::*;
use std::path::{Component, Path, Prefix};
use windows::Win32::{
    Graphics::Gdi::{
        GetDC, GetObjectW, GetTextMetricsW, ReleaseDC, SelectObject, LOGFONTW, TEXTMETRICW,
    },
    UI::Shell::GetWindowSubclass,
};
use zsdesk_core::model::explorer::{ExplorerUi, FileListSpacing as Spacing};

pub(super) fn inset(area: LayoutRect, margin: i32) -> LayoutRect {
    let x = margin.min(area.width.saturating_sub(1).max(0) / 2);
    let y = margin.min(area.height.saturating_sub(1).max(0) / 2);
    LayoutRect::new(
        area.x + x,
        area.y + y,
        area.width - 2 * x,
        area.height - 2 * y,
    )
}

#[derive(Default, Clone, Copy)]
pub(super) struct Policy {
    opted_in: bool,
    enabled: bool,
    use_list: bool,
    restore_checks: Option<bool>,
}

fn row_view(mode: i32) -> bool {
    matches!(mode, 2..=4) // FVM_SMALLICON, FVM_LIST, FVM_DETAILS
}

pub(super) fn ordinary_folder(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::*;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    let root = [letter as u16, 58, 92, 0];
    if !path.is_absolute() || unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
        return false;
    }
    // Check ancestors in order. Never follow a junction to test the next component.
    let skip = FILE_ATTRIBUTE_REPARSE_POINT.0
        | FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_PINNED.0
        | FILE_ATTRIBUTE_UNPINNED.0;
    let mut name = Vec::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) => name.extend_from_slice(&root[..2]),
            Component::RootDir => continue,
            Component::Normal(s) => {
                name.push(92);
                name.extend(s.encode_wide());
                name.push(0);
                let flags = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
                if flags == INVALID_FILE_ATTRIBUTES
                    || flags & skip != 0
                    || flags & FILE_ATTRIBUTE_DIRECTORY.0 == 0
                {
                    return false;
                }
                name.pop();
            }
            _ => return false,
        }
    }
    true
}

impl Policy {
    pub(super) fn for_folder(
        ui: &ExplorerUi,
        picker: bool,
        target: &ShellLocation,
        mode: Option<i32>,
    ) -> Self {
        let enabled = !picker
            && ui.file_list_spacing != Spacing::System
            && matches!(target, ShellLocation::Path(path) if ordinary_folder(path));
        Self {
            opted_in: ui.file_list_spacing != Spacing::System,
            enabled,
            use_list: size_units::needs_list(ui) || (enabled && mode.is_none_or(row_view)),
            restore_checks: None,
        }
    }
    pub(super) fn use_list(self) -> bool {
        self.use_list
    }
    pub(super) fn enabled(self) -> bool {
        self.enabled
    }
    pub(super) fn restore(&mut self, browser: Option<&ExplorerBrowserHost>) {
        if let (Some(checked), Some(browser)) = (self.restore_checks.take(), browser) {
            if browser.checkboxes() != checked {
                let _ = browser.set_checkboxes(checked);
            }
        }
    }
    fn needs_switch(self, browser: &ExplorerBrowserHost, ui: &ExplorerUi) -> bool {
        self.enabled
            && !size_units::needs_list(ui)
            && browser
                .view_mode()
                .is_some_and(|(mode, _)| mode > 0 && row_view(mode) != self.use_list)
    }
}

impl WindowState {
    pub(super) fn schedule_file_layout(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_SHELL_HEADER, 100, None);
        }
    }

    pub(super) fn sync_file_spacing(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let ui = &self.session.ui;
        // The new policy is committed on navigation. Updating an existing
        // ListView's measurements does not require recreating its Shell view.
        let mut active = false;
        let mut other = false;
        if let Some(browser) = self
            .browser
            .as_ref()
            .filter(|_| self.pending.is_none() && self.queued.is_none())
        {
            let next = Policy::for_folder(
                ui,
                false,
                self.current_location(),
                browser.view_mode().map(|v| v.0),
            );
            active = next.use_list != self.file_layout.use_list;
            self.file_layout.opted_in = next.opted_in;
            self.file_layout.enabled = next.enabled;
        }
        let pane = &self.session.secondary_pane;
        if let (Some(browser), Some(tab)) = (
            self.other_pane
                .browser
                .as_ref()
                .filter(|_| self.other_pane.ready_for_columns()),
            pane.tabs.get(pane.active_tab),
        ) {
            let next =
                Policy::for_folder(ui, false, tab.current(), browser.view_mode().map(|v| v.0));
            other = next.use_list != self.other_pane.file_layout.use_list;
            self.other_pane.file_layout.opted_in = next.opted_in;
            self.other_pane.file_layout.enabled = next.enabled;
        }
        self.switch_file_layout(active, other);
        self.apply_content_font();
        // The system gutter can change even if both choices use SysListView32.
        self.relayout();
        self.position_children();
    }

    pub(super) fn settle_file_layout(&mut self) {
        if self.picker.is_some() || self.destroyed || self.session_ending {
            return;
        }
        let ui = &self.session.ui;
        let opted_in = ui.file_list_spacing != Spacing::System;
        // A second window may have changed this preference during a browse.
        if (self.pending.is_none()
            && self.queued.is_none()
            && self.browser.is_some()
            && self.file_layout.opted_in != opted_in)
            || (ui.dual_pane
                && self.other_pane.ready_for_columns()
                && self.other_pane.file_layout.opted_in != opted_in)
        {
            self.sync_file_spacing();
            return;
        }
        let active = self.pending.is_none()
            && self.queued.is_none()
            && self
                .browser
                .as_ref()
                .is_some_and(|browser| self.file_layout.needs_switch(browser, ui));
        let other = self.session.ui.dual_pane
            && self.other_pane.ready_for_columns()
            && self
                .other_pane
                .browser
                .as_ref()
                .is_some_and(|browser| self.other_pane.file_layout.needs_switch(browser, ui));
        self.switch_file_layout(active, other);
        if self.file_layout.enabled
            || self.other_pane.file_layout.enabled
            || self.session.ui.interface_text_percent != 100
        {
            self.apply_content_font();
        }
    }

    pub(super) fn switch_file_layout(&mut self, active: bool, other: bool) {
        if !active && !other {
            return;
        }
        let checks = self
            .browser
            .as_ref()
            .filter(|_| active)
            .map(|b| b.checkboxes());
        let other_checks = self
            .other_pane
            .browser
            .as_ref()
            .filter(|_| other)
            .map(|b| b.checkboxes());
        if active {
            self.native_theme_dark = None;
        }
        if other {
            self.other_pane.native_theme_dark = None;
        }
        self.rebuild_color_scheme_views();
        if active {
            self.file_layout.restore_checks = checks;
        }
        if other {
            self.other_pane.file_layout.restore_checks = other_checks;
        }
    }
}

const ID: usize = 0x5a53_5246;
struct RowFont {
    list: HWND,
    label: HFONT,
    metrics: HFONT,
    height: i32,
    mode: u32,
}
impl Drop for RowFont {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.metrics.into()) };
    }
}

unsafe extern "system" fn notify(
    parent: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(parent, Some(notify), id);
            drop(Box::from_raw(data as *mut RowFont));
        }
        return unsafe { DefSubclassProc(parent, msg, w, l) };
    }
    if msg != WM_NOTIFY || l.0 == 0 {
        return unsafe { DefSubclassProc(parent, msg, w, l) };
    }
    let header = unsafe { *(l.0 as *const NMHDR) };
    let result = unsafe { DefSubclassProc(parent, msg, w, l) };
    let mut current = 0;
    if !unsafe { GetWindowSubclass(parent, Some(notify), id, Some(&mut current)) }.as_bool()
        || data != current
    {
        return result;
    }
    let rows = unsafe { &*(data as *const RowFont) };
    if header.hwndFrom != rows.list {
        return result;
    }
    let label = rows.label;
    let list_mode = rows.mode == LV_VIEW_LIST;
    if header.code == NM_CUSTOMDRAW {
        let draw = unsafe { &*(l.0 as *const NMCUSTOMDRAW) };
        if draw.dwDrawStage == CDDS_PREPAINT {
            return LRESULT(result.0 | CDRF_NOTIFYITEMDRAW as isize);
        }
        if list_mode && draw.dwDrawStage == CDDS_ITEMPOSTPAINT {
            center_list_icon(header.hwndFrom, draw);
        }
        if draw.dwDrawStage.0 & CDDS_ITEMPREPAINT.0 == CDDS_ITEMPREPAINT.0 {
            unsafe {
                SelectObject(draw.hdc, label.into());
            }
            let post = if list_mode { CDRF_NOTIFYPOSTPAINT } else { 0 };
            return LRESULT(result.0 | (CDRF_NEWFONT | post) as isize);
        }
    } else if matches!(header.code, LVN_BEGINLABELEDITW | LVN_BEGINLABELEDITA) {
        set_child_font(header.hwndFrom, LVM_GETEDITCONTROL, label);
    }
    result
}

// In LV_VIEW_LIST only, ComCtl32 anchors the image at the top of a taller
// item. Move the rendered icon with its Shell overlay at 1:1 scale. The empty
// bottom band supplies the background, including the native selection color.
fn center_list_icon(list: HWND, draw: &NMCUSTOMDRAW) {
    let mut icon = RECT {
        left: LVIR_ICON as i32,
        ..Default::default()
    };
    unsafe {
        if SendMessageW(
            list,
            LVM_GETITEMRECT,
            Some(WPARAM(draw.dwItemSpec)),
            Some(LPARAM(&mut icon as *mut _ as isize)),
        )
        .0 == 0
        {
            return;
        }
        let images = HIMAGELIST(
            SendMessageW(
                list,
                LVM_GETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                None,
            )
            .0,
        );
        let (mut width, mut height) = (0, 0);
        if images.0 == 0
            || !ImageList_GetIconSize(images, Some(&mut width), Some(&mut height)).as_bool()
            || width != icon.right - icon.left
            || height <= 0
        {
            return;
        }
        let edge =
            i32::from(draw.uItemState.0 & (CDIS_SELECTED.0 | CDIS_HOT.0 | CDIS_FOCUS.0) != 0);
        let offset = (icon.bottom - icon.top - height - 2 * edge) / 2;
        if offset <= 0 {
            return;
        }
        let mut clip = RECT::default();
        let _ = windows::Win32::Graphics::Gdi::GetClipBox(draw.hdc, &mut clip);
        if clip.left > icon.left
            || clip.right < icon.right
            || clip.top > icon.top
            || clip.bottom < icon.bottom
        {
            return;
        }
        let top = icon.top + edge;
        if BitBlt(
            draw.hdc,
            icon.left,
            top + offset,
            width,
            height - edge,
            Some(draw.hdc),
            icon.left,
            top,
            SRCCOPY,
        )
        .is_ok()
        {
            let _ = BitBlt(
                draw.hdc,
                icon.left,
                top,
                width,
                offset,
                Some(draw.hdc),
                icon.left,
                icon.bottom - offset - edge,
                SRCCOPY,
            );
        }
    }
}

fn set_child_font(list: HWND, query: u32, font: HFONT) {
    let child = HWND(unsafe { SendMessageW(list, query, None, None) }.0 as *mut _);
    if !child.is_invalid() {
        unsafe {
            SendMessageW(
                child,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}

fn set_font(list: HWND, font: HFONT) {
    unsafe {
        SendMessageW(
            list,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

pub(super) fn refresh_view_icons(view: HWND) {
    if view.is_invalid() {
        return;
    }
    if let Some(list) = size_units::find_list(view) {
        let mode = unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32;
        refresh_stale_icon_metrics(list, mode);
    }
}

// Some versions of ComCtl32 retain the height of a former state image
// after it is detached. Details and Small Icons then reuse that height for
// the small icon, even though the actual Shell image is still square.
// A tall LVIR_ICON rect alone is normal; never use it as a bitmap size.
fn refresh_stale_icon_metrics(list: HWND, mode: u32) {
    if !matches!(mode, LV_VIEW_DETAILS | LV_VIEW_SMALLICON) {
        return;
    }
    unsafe {
        let query = |msg, arg| SendMessageW(list, msg, Some(WPARAM(arg)), None).0;
        if GetWindowLongW(list, GWL_STYLE) as u32 & LVS_OWNERDRAWFIXED != 0
            || query(LVM_GETIMAGELIST, LVSIL_STATE as usize) != 0
            || query(LVM_GETEXTENDEDLISTVIEWSTYLE, 0) as u32 & LVS_EX_CHECKBOXES != 0
        {
            return;
        }
        let images = HIMAGELIST(query(LVM_GETIMAGELIST, LVSIL_SMALL as usize));
        let (mut width, mut height) = (0, 0);
        if images.0 == 0
            || !ImageList_GetIconSize(images, Some(&mut width), Some(&mut height)).as_bool()
            || width <= 0
            || width != height
        {
            return;
        }
        let row = ((query(LVM_GETITEMSPACING, 1) as u32) >> 16) as i32;
        let padding = scale(4, GetDpiForWindow(list).max(96));
        if row == 0xffff || row <= height + padding {
            return;
        }
        // Exclude intentional spacing and accessibility font sizes. Measure
        // only when applying layout, never in a per-item draw callback.
        let font = HFONT(query(WM_GETFONT, 0) as *mut _);
        let dc = GetDC(Some(list));
        if dc.is_invalid() {
            return;
        }
        let previous = (!font.is_invalid()).then(|| SelectObject(dc, font.into()));
        let mut metrics = TEXTMETRICW::default();
        let measured = GetTextMetricsW(dc, &mut metrics).as_bool();
        if let Some(old) = previous {
            SelectObject(dc, old);
        }
        let _ = ReleaseDC(Some(list), dc);
        if !measured
            || row <= metrics.tmHeight + padding
            || query(LVM_GETIMAGELIST, LVSIL_SMALL as usize) != images.0
        {
            return;
        }
        // Re-read dimensions from the very same list. Do not replace,
        // resize, draw over, or release any of the Shell's images.
        SendMessageW(
            list,
            LVM_SETIMAGELIST,
            Some(WPARAM(LVSIL_SMALL as usize)),
            Some(LPARAM(images.0)),
        );
    }
}

fn height(mode: u32, spacing: Spacing, dpi: u32, custom_text: bool) -> Option<i32> {
    if !matches!(mode, LV_VIEW_DETAILS | LV_VIEW_SMALLICON | LV_VIEW_LIST) {
        return None;
    }
    let dip = match spacing {
        // At 100% Windows draws its own DirectUI rows. A larger label needs
        // SysListView32, whose default row is only as tall as its glyphs.
        Spacing::System if !custom_text => return None,
        Spacing::System if mode != LV_VIEW_DETAILS => 32,
        Spacing::System => 28,
        Spacing::Compact => 22,
        Spacing::Normal => 28,
        Spacing::Relaxed => 36,
    };
    Some(
        scale(dip, dpi)
            .saturating_sub(if mode == LV_VIEW_LIST { 1 } else { 4 })
            .max(1),
    )
}

// A tall state image also stretches Shell icons on some common-controls
// versions. Let the control measure a font instead. The original app font
// is selected for all labels, column headers and the rename editor.
pub(super) fn apply(
    view: HWND,
    font: HFONT,
    dpi: u32,
    custom: bool,
    policy: Policy,
    spacing: Spacing,
) {
    let Some(list) = size_units::find_list(view) else {
        apply_view_font(view, font, custom);
        return;
    };
    let Ok(parent) = (unsafe { GetParent(list) }) else {
        return;
    };
    let mode = unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32;
    refresh_stale_icon_metrics(list, mode);
    let spacing = if policy.enabled {
        spacing
    } else {
        Spacing::System
    };
    let target = height(mode, spacing, dpi, custom);
    let mut data = 0;
    if unsafe { GetWindowSubclass(parent, Some(notify), ID, Some(&mut data)) }.as_bool() {
        let existing = unsafe { &*(data as *const RowFont) };
        let active = existing.list == list
            && unsafe { SendMessageW(list, WM_GETFONT, None, None) }.0
                == existing.metrics.0 as isize;
        if active
            && existing.label == font
            && existing.mode == mode
            && target == Some(existing.height)
        {
            return;
        }
        if !unsafe { RemoveWindowSubclass(parent, Some(notify), ID) }.as_bool() {
            return;
        }
        let old = unsafe { Box::from_raw(data as *mut RowFont) };
        if active {
            let reset = if custom || target.is_some() {
                font
            } else {
                HFONT::default()
            };
            set_font(list, reset);
            set_child_font(list, LVM_GETHEADER, reset);
        }
        drop(old);
    }
    let Some(height) = target else {
        apply_view_font(view, font, custom);
        return;
    };
    let mut desc = LOGFONTW::default();
    unsafe {
        if GetObjectW(
            font.into(),
            size_of::<LOGFONTW>() as i32,
            Some((&mut desc as *mut LOGFONTW).cast()),
        ) == 0
        {
            return;
        }
        desc.lfHeight = height;
        desc.lfWidth = scale(6, dpi);
        let metrics = CreateFontIndirectW(&desc);
        if metrics.is_invalid() {
            return;
        }
        let data = Box::into_raw(Box::new(RowFont {
            list,
            label: font,
            metrics,
            height,
            mode,
        }));
        if !SetWindowSubclass(parent, Some(notify), ID, data as usize).as_bool() {
            drop(Box::from_raw(data));
            return;
        }
        set_font(list, metrics);
        set_child_font(list, LVM_GETHEADER, font);
        set_child_font(list, LVM_GETEDITCONTROL, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_stays_out_of_other_views_and_locations() {
        let mut ui = ExplorerUi::default();
        let dir = ShellLocation::Path(std::env::temp_dir());
        assert!(!Policy::for_folder(&ui, false, &dir, Some(4)).enabled());
        ui.file_list_spacing = Spacing::Relaxed;
        assert!(!Policy::for_folder(&ui, true, &dir, Some(4)).enabled());
        for location in [
            ShellLocation::ThisPc,
            ShellLocation::Path(PathBuf::from(r"\\server\share\folder")),
        ] {
            assert!(!Policy::for_folder(&ui, false, &location, Some(3)).use_list());
        }
        for mode in [1, 6, 8] {
            assert!(!row_view(mode));
        }
        for mode in [2, 3, 4] {
            assert!(row_view(mode));
        }
        for mode in [LV_VIEW_ICON, LV_VIEW_TILE] {
            assert_eq!(height(mode, Spacing::Relaxed, 96, false), None);
            assert_eq!(height(mode, Spacing::System, 144, true), None);
        }
        for mode in [LV_VIEW_LIST, LV_VIEW_SMALLICON, LV_VIEW_DETAILS] {
            assert_eq!(height(mode, Spacing::System, 96, false), None);
            for dpi in [96, 120, 144, 192, 240] {
                let sizes = [Spacing::Compact, Spacing::Normal, Spacing::Relaxed]
                    .map(|s| height(mode, s, dpi, false).unwrap());
                assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2]);
                let mut previous = 0;
                for percent in [115, 130, 150] {
                    ui.interface_text_percent = percent;
                    let scaled = ui.interface_dpi(dpi);
                    let system = height(mode, Spacing::System, scaled, true).unwrap();
                    assert!(system > previous);
                    assert!(system >= height(mode, Spacing::Normal, scaled, true).unwrap());
                    assert!(system > height(mode, Spacing::Compact, scaled, true).unwrap());
                    previous = system;
                }
            }
        }
    }

    #[test]
    fn margins_are_symmetric_and_cannot_collapse_small_panes() {
        for width in [0, 1, 2, 9, 20, 240, 1800] {
            let base = LayoutRect::new(100, 50, width, 320);
            assert_eq!(inset(base, 0), base);
            let inner = inset(base, 24);
            assert_eq!(inner.x - base.x, base.right() - inner.right());
            assert_eq!(inner.y - base.y, 24);
            assert_eq!(inner.bottom(), base.bottom() - 24);
            assert_eq!(inner.width > 0, width > 0);
        }
    }
}
