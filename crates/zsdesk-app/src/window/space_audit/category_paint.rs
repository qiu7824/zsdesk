//! Win32 supplies accessibility, focus, item state and scroll positions.
//! ZSUI draws a virtual slice of the native table with the same hit bounds.
use super::*;
use crate::utility_panel::rgb;
use windows::Win32::Graphics::Gdi::*;
use zsdesk_ui::theme::Palette;

fn state_images(table: HWND) -> HIMAGELIST {
    HIMAGELIST(
        unsafe {
            SendMessageW(
                table,
                LVM_GETIMAGELIST,
                Some(WPARAM(LVSIL_STATE as usize)),
                None,
            )
        }
        .0,
    )
}
pub(super) fn checks(table: HWND, on: bool, dpi: u32, palette: Palette) {
    unsafe {
        SendMessageW(
            table,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(LVS_EX_CHECKBOXES as usize)),
            Some(LPARAM(if on { LVS_EX_CHECKBOXES as isize } else { 0 })),
        );
        if !on {
            return;
        }
        let images = state_images(table);
        if images.0 == 0 || ImageList_GetImageCount(images) != 2 {
            return;
        }
        let (mut w, mut h) = (0, 0);
        if !ImageList_GetIconSize(images, Some(&mut w), Some(&mut h)).as_bool() || w <= 0 || h <= 0
        {
            return;
        }
        let dc = GetDC(Some(table));
        if dc.is_invalid() {
            return;
        }
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, w, h);
        let _ = ReleaseDC(Some(table), dc);
        if !mem.is_invalid() && !bmp.is_invalid() {
            let old = SelectObject(mem, bmp.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            SetDCBrushColor(mem, rgb(palette.content));
            FillRect(mem, &rect, HBRUSH(GetStockObject(DC_BRUSH).0));
            let theme = OpenThemeData(Some(table), w!("Button"));
            let drawn = !theme.is_invalid()
                && DrawThemeBackground(theme, mem, BP_CHECKBOX.0, CBS_MIXEDNORMAL.0, &rect, None)
                    .is_ok();
            if !theme.is_invalid() {
                let _ = CloseThemeData(theme);
            }
            if !drawn {
                let inset = dip(1, dpi);
                let _ = InflateRect(&mut rect, -inset, -inset);
                let _ =
                    DrawFrameControl(mem, &mut rect, DFC_BUTTON, DFCS_BUTTON3STATE | DFCS_CHECKED);
            }
            SelectObject(mem, old);
            ImageList_AddMasked(images, bmp, rgb(palette.content));
        }
        if !bmp.is_invalid() {
            let _ = DeleteObject(bmp.into());
        }
        if !mem.is_invalid() {
            let _ = DeleteDC(mem);
        }
    }
}
pub(super) fn mark(table: HWND, i: usize) -> usize {
    ((unsafe {
        SendMessageW(
            table,
            LVM_GETITEMSTATE,
            Some(WPARAM(i)),
            Some(LPARAM(0xf000)),
        )
    }
    .0 as usize)
        >> 12)
        & 15
}
pub(super) fn set_mark(table: HWND, i: usize, value: usize) {
    let v = if value == 3 && unsafe { ImageList_GetImageCount(state_images(table)) } < 3 {
        1
    } else {
        value
    };
    if mark(table, i) == v {
        return;
    }
    let item = LVITEMW {
        stateMask: LVIS_STATEIMAGEMASK,
        state: LIST_VIEW_ITEM_STATE_FLAGS((v as u32) << 12),
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            table,
            LVM_SETITEMSTATE,
            Some(WPARAM(i)),
            Some(LPARAM(&item as *const _ as isize)),
        );
    }
}
impl State {
    pub(super) fn board_notify(&mut self, code: u32, lp: LPARAM) -> LRESULT {
        if self.job.is_some() {
            return LRESULT(0);
        }
        let table = self.board.list;
        match code {
            LVN_ITEMCHANGED if self.board.page == Page::Select => {
                let c = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                if c.iItem >= 0
                    && c.uOldState & 0xf000 != c.uNewState & 0xf000
                    && c.uOldState & 0xf000 != 0
                    && c.uNewState & 0xf000 != 0
                {
                    self.toggle_row(c.iItem as usize);
                }
            }
            NM_CLICK => {
                let click = unsafe { &*(lp.0 as *const NMITEMACTIVATE) };
                let mut hit = LVHITTESTINFO {
                    pt: click.ptAction,
                    ..Default::default()
                };
                let row = unsafe {
                    SendMessageW(
                        table,
                        LVM_SUBITEMHITTEST,
                        None,
                        Some(LPARAM(&mut hit as *mut _ as isize)),
                    )
                }
                .0;
                // A click in the state image has already been handled by comctl32.
                if row >= 0 && !hit.flags.contains(LVHT_ONITEMSTATEICON) {
                    let mut label = RECT {
                        left: LVIR_LABEL as i32,
                        ..Default::default()
                    };
                    let ok = unsafe {
                        SendMessageW(
                            table,
                            LVM_GETITEMRECT,
                            Some(WPARAM(row as usize)),
                            Some(LPARAM(&mut label as *mut _ as isize)),
                        )
                    }
                    .0 != 0;
                    if self.board.page != Page::Select || ok && click.ptAction.x >= label.left {
                        self.open_row(row as usize);
                    }
                }
            }
            LVN_KEYDOWN if unsafe { (*(lp.0 as *const NMLVKEYDOWN)).wVKey } == 13 => {
                if let Some(i) = list::selected(table).or_else(|| focused(table)) {
                    self.open_row(i);
                }
            }
            _ => {}
        }
        LRESULT(0)
    }
}

use std::cell::Cell;
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
};
use zsui::{
    ColorRole, Dp, Dpi, HorizontalAlign, NativeDrawCommand as Draw, NativeDrawFill as Fill,
    NativeDrawIconCommand as Icon, NativeDrawPlan, NativeIconColorMode, Rect, View, ViewLayoutCx,
    ViewPaintCx, WindowsGdiDrawSink, ZsIcon, ZsPlatformStyle, ZsTableColumn, ZsTableRow,
};
const TABLE: usize = 0x5a44;
const HEADER: usize = 0x5a45;
const LIVE_SCAN: usize = 0x5a47;
struct Control {
    visual: Rc<view::Appearance>,
    hover: Cell<isize>,
    checking: Cell<bool>,
}
fn attach(h: HWND, id: usize, visual: &Rc<view::Appearance>) -> Result<()> {
    let data = Box::into_raw(Box::new(Control {
        visual: visual.clone(),
        hover: Cell::new(-1),
        checking: Cell::new(false),
    }));
    if !unsafe { SetWindowSubclass(h, Some(control_proc), id, data as usize) }.as_bool() {
        unsafe {
            drop(Box::from_raw(data));
        }
        anyhow::bail!("无法初始化 ZSUI 控件");
    }
    Ok(())
}
pub(super) fn attach_table(h: HWND, v: &Rc<view::Appearance>) -> Result<()> {
    attach(h, TABLE, v)
}
pub(super) fn attach_header(h: HWND, v: &Rc<view::Appearance>) -> Result<()> {
    attach(header(h), HEADER, v)
}
pub(super) fn attach_scan(h: HWND, v: &Rc<view::Appearance>) -> Result<()> {
    attach(h, LIVE_SCAN, v)
}
fn send(h: HWND, m: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(h, m, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}
fn header(h: HWND) -> HWND {
    HWND(send(h, LVM_GETHEADER, 0, 0) as _)
}
fn focused(h: HWND) -> Option<usize> {
    usize::try_from(send(h, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize)).ok()
}
fn label(h: HWND, row: Option<usize>, col: usize) -> String {
    let mut buf = [0u16; 512];
    let ptr = windows::core::PWSTR(buf.as_mut_ptr());
    if let Some(i) = row {
        let mut v = LVITEMW {
            iSubItem: col as i32,
            pszText: ptr,
            cchTextMax: buf.len() as i32,
            ..Default::default()
        };
        send(h, LVM_GETITEMTEXTW, i, &mut v as *mut _ as isize);
    } else {
        let mut v = HDITEMW {
            mask: HDI_TEXT,
            pszText: ptr,
            cchTextMax: buf.len() as i32,
            ..Default::default()
        };
        send(header(h), HDM_GETITEMW, col, &mut v as *mut _ as isize);
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&v| v == 0).unwrap_or(buf.len())])
}
fn icon(plan: &mut NativeDrawPlan, kind: ZsIcon, bounds: Rect, color: ColorRole) {
    plan.push(Draw::Icon(
        Icon::new(kind, bounds, NativeIconColorMode::ThemeAware).with_color(color),
    ));
}
fn checkbox(plan: &mut NativeDrawPlan, r: Rect, dpi: Dpi, mark: usize) {
    let mut node = zsui::checkbox::<()>("", mark > 1);
    node.layout(&mut ViewLayoutCx::new(r, dpi));
    let mut cx = ViewPaintCx::new(dpi);
    node.paint(&mut cx);
    for mut cmd in cx.into_plan().commands {
        if let Draw::Icon(ref mut g) = cmd {
            if mark == 3 {
                g.icon = ZsIcon::Minimize;
            }
        }
        if let Draw::RoundRect { stroke, .. } = &mut cmd {
            if mark == 1 {
                *stroke = Some(Fill::RoleWithAlpha {
                    role: ColorRole::PrimaryText,
                    alpha: 138,
                });
            }
        }
        if !matches!(cmd, Draw::Text(_)) {
            plan.push(cmd);
        }
    }
}
fn geometry(h: HWND, idx: usize) -> Option<RECT> {
    let mut r = RECT::default();
    (send(h, LVM_GETITEMRECT, idx, &mut r as *mut _ as isize) != 0).then_some(r)
}
fn at(h: HWND, lp: LPARAM) -> isize {
    let mut hit = LVHITTESTINFO::default();
    hit.pt.x = lp.0 as i16 as i32;
    hit.pt.y = (lp.0 >> 16) as i16 as i32;
    send(h, LVM_SUBITEMHITTEST, 0, &mut hit as *mut _ as isize)
}
impl Control {
    fn paint(&self, h: HWND, id: usize, dc: HDC, r: RECT, dirty: RECT) {
        if r.right <= 0 || r.bottom <= 0 || dc.is_invalid() {
            return;
        }
        let p = self.visual.palette.get();
        let px = self.visual.scaled(unsafe { GetDpiForWindow(h) });
        // A live font change can precede the native minimum-size adjustment.
        // Scale geometry and the GDI text sink together on a small work area.
        let px = if id == LIVE_SCAN && self.visual.cleanup.try_borrow().is_ok_and(|v| v.is_some()) {
            px.min((r.right.max(0) as u32 * 96 / 610).max(1))
              .min((r.bottom.max(0) as u32 * 96 / 241).max(1))
        } else { px };
        let dpi = Dpi::new(px as f32);
        let scale = |x: i32| dip(x, px);
        let mut palette = crate::utility_panel::dialog_surface(p);
        palette.surface = p.content;
        palette.surface_raised = p.layer;
        palette.control = p.content;
        let area = Rect {
            x: 0,
            y: 0,
            width: r.right,
            height: r.bottom,
        };
        let mut draw = NativeDrawPlan::default();
        let saved = unsafe { SaveDC(dc) };
        unsafe {
            SetDCBrushColor(dc, rgb(if id == TABLE { p.content } else { p.layer }));
            FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
        }
        if id == LIVE_SCAN {
            if let Ok(cleanup) = self.visual.cleanup.try_borrow() {
                if let Some(report) = cleanup.as_ref() {
                    live_recycle::paint(report, &mut draw, area, px, &mut palette);
                } else if let Ok(snapshot) = self.visual.scan.try_borrow() {
                    live_scan::paint(&snapshot, &mut draw, area, dirty, px, &mut palette);
                }
            }
        } else {
            let table = if id == TABLE {
                h
            } else {
                unsafe { GetParent(h) }.unwrap_or_default()
            };
            let board = unsafe { GetDlgCtrlID(table) } == board::LIST as i32;
            let mut origin = [windows::Win32::Foundation::POINT::default()];
            if id == TABLE {
                unsafe {
                    MapWindowPoints(Some(header(h)), Some(h), &mut origin);
                }
            }
            let mut hr = RECT::default();
            let _ = unsafe { GetClientRect(header(table), &mut hr) };
            let top = if id == HEADER {
                0
            } else {
                (hr.bottom + origin[0].y).max(0)
            };
            let n = send(header(table), HDM_GETITEMCOUNT, 0, 0).clamp(0, 5) as usize;
            let mut labels = Vec::new();
            let mut widths = Vec::new();
            for j in 0..n {
                let width = send(table, LVM_GETCOLUMNWIDTH, j, 0) as i32;
                if width <= 0 {
                    continue;
                }
                labels.push((j, label(table, None, j)));
                widths.push(width);
            }
            let total = widths.iter().sum::<i32>();
            let mut columns = Vec::new();
            for (i, ((col, text), width)) in labels.iter().zip(&widths).enumerate() {
                let align = if i + 1 == labels.len()
                    || text.contains("大小")
                    || text.contains("空间")
                    || text.contains("已选")
                    || text.contains("项目数")
                {
                    HorizontalAlign::End
                } else {
                    HorizontalAlign::Start
                };
                columns.push(
                    ZsTableColumn::new(*col as u64, text)
                        .fixed_width(Dp::new(*width as f32 * 96. / px as f32))
                        .alignment(align),
                );
            }
            let kind = labels.first().map(|v| v.1.as_str()).unwrap_or("");
            let drives = board && kind == "本地磁盘";
            let mut first = send(table, LVM_GETTOPINDEX, 0, 0).max(0) as usize;
            let len = send(table, LVM_GETITEMCOUNT, 0, 0).max(0) as usize;
            let mut end = if id == HEADER {
                first
            } else {
                len.min(first + (send(table, LVM_GETCOUNTPERPAGE, 0, 0).max(0) as usize) + 3)
            };
            // Build text and icons only for rows intersecting the update band.
            // ListView scrolls the existing pixels and invalidates exposed rows.
            if id==TABLE {
                while first<end && geometry(table,first).is_some_and(|b|b.bottom<=dirty.top){first+=1;}
                while end>first && geometry(table,end-1).is_some_and(|b|b.top>=dirty.bottom){end-=1;}
            }
            let mut rows = Vec::new();
            for row in first..end {
                rows.push(ZsTableRow::new(
                    row as u64,
                    labels.iter().map(|(j, _)| label(table, Some(row), *j)),
                ));
            }
            let platform = ZsPlatformStyle::current();
            let mut shape = zsui::zs_table_render_plan(
                Rect {
                    x: origin[0].x,
                    y: 0,
                    width: total.max(1),
                    height: r.bottom,
                },
                &columns,
                &rows,
                None,
                None,
                platform,
                dpi,
            );
            shape.bounds = area;
            shape.radius = 0;
            shape.separator_width = 0;
            let mut overlay = NativeDrawPlan::default();
            if id == HEADER {
                shape.header_bounds = area;
                for (i, c) in shape.columns.iter_mut().enumerate() {
                    c.label_bounds.y = 0;
                    c.label_bounds.height = r.bottom;
                    if board && i + 1 == labels.len() {
                        c.label_bounds.width = c
                            .label_bounds
                            .width
                            .min(r.right - scale(28) - c.label_bounds.x)
                            .max(0);
                    }
                    if i == 0 {
                        c.label_bounds.x = scale(12);
                        c.label_bounds.width = (c.bounds.width - scale(13)).max(0);
                    }
                }
            } else {
                unsafe {
                    IntersectClipRect(dc, 0, top, r.right, r.bottom);
                }
                shape.header_bounds = Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                };
                for c in &mut shape.columns {
                    c.label_bounds.width = 0;
                    c.header.clear();
                }
                let focus = unsafe { GetFocus() } == table;
                let focus_row = focused(table);
                for (offset, row) in shape.rows.iter_mut().enumerate() {
                    let index = first + offset;
                    let Some(bounds) = geometry(table, index) else {
                        continue;
                    };
                    let height = bounds.bottom - bounds.top;
                    row.bounds = Rect {
                        x: 0,
                        y: bounds.top,
                        width: r.right,
                        height,
                    };
                    let chosen =
                        send(table, LVM_GETITEMSTATE, index, LVIS_SELECTED.0 as isize) != 0;
                    let hot = self.hover.get() == index as isize;
                    row.selected = false;
                    let mid = bounds.top + height / 2;
                    if board && index + 1 < len {
                        draw.push(Draw::FillRect {
                            rect: Rect {
                                x: scale(12),
                                y: bounds.bottom - 1,
                                width: r.right - scale(24),
                                height: 1,
                            },
                            fill: Fill::RoleWithAlpha {
                                role: ColorRole::PrimaryText,
                                alpha: 16,
                            },
                        });
                    }
                    if chosen || hot || focus && focus_row == Some(index) {
                        draw.push(Draw::RoundFill {
                            rect: Rect {
                                x: scale(3),
                                y: bounds.top + scale(2),
                                width: r.right - scale(6),
                                height: height - scale(4),
                            },
                            fill: Fill::RoleWithAlpha {
                                role: if chosen {
                                    ColorRole::Accent
                                } else {
                                    ColorRole::PrimaryText
                                },
                                alpha: if chosen { 27 } else { 14 },
                            },
                            radius: scale(5),
                        });
                        if chosen || focus && focus_row == Some(index) {
                            draw.push(Draw::RoundFill {
                                rect: Rect {
                                    x: scale(3),
                                    y: mid - scale(9),
                                    width: scale(3),
                                    height: scale(18),
                                },
                                fill: Fill::Role(ColorRole::Accent),
                                radius: scale(2),
                            });
                        }
                    }
                    let m = mark(table, index);
                    let start = origin[0].x;
                    if m != 0 {
                        checkbox(
                            &mut overlay,
                            Rect {
                                x: start + scale(10),
                                y: bounds.top,
                                width: scale(22),
                                height,
                            },
                            dpi,
                            m,
                        );
                    }
                    if board {
                        let title = row
                            .cells
                            .first()
                            .map(|cell| cell.value.as_str())
                            .unwrap_or("");
                        let sym = if drives {
                            ZsIcon::Monitor
                        } else if title.contains("安装") || title.contains("下载") {
                            ZsIcon::Save
                        } else if title.contains("日志") {
                            ZsIcon::History
                        } else if title.contains("zip")
                            || title.contains("ZIP")
                            || title.contains("压缩")
                        {
                            ZsIcon::Folder
                        } else if title.contains("应用") || title.contains("网页") {
                            ZsIcon::Window
                        } else if title.contains("版本") || title.contains("重复") {
                            ZsIcon::Copy
                        } else if title.contains("Rust")
                            || title.contains("开发")
                            || title.contains("npm")
                        {
                            ZsIcon::Code
                        } else if title.contains("系统") || title.contains("着色器") {
                            ZsIcon::Settings
                        } else {
                            ZsIcon::File
                        };
                        let x = start + scale(if m != 0 { 40 } else { 14 });
                        icon(
                            &mut overlay,
                            sym,
                            Rect {
                                x,
                                y: mid - scale(9),
                                width: scale(18),
                                height: scale(18),
                            },
                            ColorRole::SecondaryText,
                        );
                        icon(
                            &mut overlay,
                            ZsIcon::ChevronRight,
                            Rect {
                                x: r.right - scale(19),
                                y: mid - scale(6),
                                width: scale(12),
                                height: scale(12),
                            },
                            ColorRole::SecondaryText,
                        );
                    }
                    for (j, cell) in row.cells.iter_mut().enumerate() {
                        cell.bounds.y = bounds.top;
                        cell.bounds.height = height;
                        let mut pad = scale(8);
                        if j == 0 {
                            pad = scale(match (board, m != 0) {
                                (true, true) => 66,
                                (true, false) => 42,
                                (false, true) => 40,
                                _ => 12,
                            });
                        }
                        cell.text_bounds = Rect {
                            x: cell.bounds.x + pad,
                            y: bounds.top,
                            width: (cell.bounds.width - pad - scale(6)).max(0),
                            height,
                        };
                        if board && j + 1 == labels.len() {
                            cell.text_bounds.width = cell
                                .text_bounds
                                .width
                                .min(r.right - scale(28) - cell.text_bounds.x)
                                .max(0);
                        }
                        if drives && j == 1 {
                            let value = cell
                                .value
                                .trim_end_matches('%')
                                .parse::<f32>()
                                .unwrap_or(0.)
                                .clamp(0., 100.);
                            let width = (cell.bounds.width - scale(75)).max(0);
                            if width > scale(25) {
                                let bar = zsui::zs_progress_bar_render_plan(
                                    Rect {
                                        x: cell.bounds.x + scale(10),
                                        y: mid - scale(5),
                                        width,
                                        height: scale(10),
                                    },
                                    value / 100.,
                                    dpi,
                                );
                                overlay
                                    .commands
                                    .extend(zsui::zs_progress_bar_native_draw_plan(&bar).commands);
                                cell.text_bounds.x += width + scale(10);
                                cell.text_bounds.width = scale(50);
                            }
                        }
                    }
                }
            }
            let base = zsui::zs_table_native_draw_plan(&shape);
            for mut cmd in base.commands {
                match &mut cmd {
                    Draw::RoundRect { .. } => continue,
                    Draw::FillRect { rect, .. } if rect.width <= 0 || rect.height <= 0 => continue,
                    Draw::Text(t) => {
                        if t.text.is_empty() || t.bounds.width <= 0 {
                            continue;
                        }
                        if id == HEADER {
                            t.style.color = ColorRole::SecondaryText;
                        } else if t.text == "推荐清理" {
                            t.style.color = ColorRole::Accent;
                        } else if t.text == "谨慎清理" {
                            t.style.color = ColorRole::PrimaryText;
                        } else if labels.get(2).is_some_and(|v| v.1 == "清理影响")
                            && shape.columns.get(2).is_some_and(|c| {
                                t.bounds.x >= c.bounds.x && t.bounds.x < c.bounds.x + c.bounds.width
                            })
                        {
                            t.style.color = ColorRole::SecondaryText;
                        }
                    }
                    _ => {}
                }
                draw.push(cmd);
            }
            draw.commands.extend(overlay.commands);
        }
        WindowsGdiDrawSink::with_palette_contrast_and_dpi(dc.0, palette, false, dpi)
            .draw_native_plan(&draw);
        unsafe {
            let _ = RestoreDC(dc, saved);
        }
    }
}
unsafe extern "system" fn control_proc(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(h, Some(control_proc), id);
            drop(Box::from_raw(data as *mut Control));
        }
        return unsafe { DefSubclassProc(h, msg, wp, lp) };
    }
    let v = unsafe { &*(data as *const Control) };
    // Keep the accessible name, but let the next buffered paint display it.
    // The STATIC implementation would erase and repaint synchronously.
    if id == LIVE_SCAN && msg == WM_SETTEXT {
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    if !v.visual.contrast.get() {
        if id == TABLE {
            if matches!(msg, WM_MOUSEMOVE | WM_MOUSELEAVE) {
                let row = if msg == WM_MOUSELEAVE { -1 } else { at(h, lp) };
                let previous=v.hover.replace(row);
                if previous != row {
                    unsafe {
                        for index in [previous,row].into_iter().filter(|i|*i>=0){
                            if let Some(mut bounds)=geometry(h,index as usize){
                                bounds.left=0;
                                let _=InvalidateRect(Some(h),Some(&bounds),false);
                            }
                        }
                        if row >= 0 {
                            let mut track = TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: h,
                                ..Default::default()
                            };
                            let _ = TrackMouseEvent(&mut track);
                        }
                    }
                }
            }
            if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                let row = at(h, lp);
                let x = lp.0 as i16 as i32;
                if row >= 0 {
                    let dpi = v.visual.scaled(unsafe { GetDpiForWindow(h) });
                    let m = mark(h, row as usize);
                    let left = geometry(h, row as usize).map_or(0, |r| r.left);
                    if m != 0 && x >= left && x < left + dip(38, dpi) {
                        v.checking.set(true);
                        unsafe {
                            let _ = SetFocus(Some(h));
                        }
                        list::select(h, row as usize);
                        set_mark(h, row as usize, if m == 2 { 1 } else { 2 });
                        let _ = unsafe { InvalidateRect(Some(h), None, false) };
                        return LRESULT(0);
                    }
                }
                v.checking.set(false);
            }
            if msg == WM_LBUTTONUP && v.checking.replace(false) {
                return LRESULT(0);
            }
            if matches!(msg,WM_MOUSEWHEEL|WM_VSCROLL|WM_HSCROLL) {
                let old=v.hover.replace(-1);
                if old>=0 {
                    if let Some(bounds)=geometry(h,old as usize){
                        let _=unsafe{InvalidateRect(Some(h),Some(&bounds),false)};
                    }
                }
            } else if matches!(msg,WM_KILLFOCUS|WM_SETFOCUS) {
                let _=unsafe{InvalidateRect(Some(h),None,false)};
            }
        }
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if matches!(msg, WM_PAINT | WM_PRINTCLIENT) {
            let mut ps = PAINTSTRUCT::default();
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(h, &mut rect);
                let dc = if msg == WM_PAINT {
                    BeginPaint(h, &mut ps)
                } else {
                    HDC(wp.0 as _)
                };
                if msg == WM_PAINT {
                    let band = windows_sys::Win32::Foundation::RECT {
                        left: ps.rcPaint.left,
                        top: ps.rcPaint.top,
                        right: ps.rcPaint.right,
                        bottom: ps.rcPaint.bottom,
                    };
                    let buffer = zsui::WindowsBufferedPaint::begin(dc.0, &band);
                    v.paint(h, id, buffer.as_ref().map_or(dc, |b| HDC(b.hdc())), rect, ps.rcPaint);
                    drop(buffer);
                    let _ = EndPaint(h, &ps);
                } else {
                    v.paint(h, id, dc, rect, rect);
                }
            }
            return LRESULT(0);
        }
    }
    unsafe { DefSubclassProc(h, msg, wp, lp) }
}
