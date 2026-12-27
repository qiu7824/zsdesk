//! File properties for the hover worker. Only the finished text reaches the UI.
use super::super::{folder_contents::Visibility, media_sort, paint::c, Slot, WindowState};
use std::{
    fs,
    mem::size_of,
    os::windows::fs::MetadataExt,
    path::{Component, Path, Prefix},
    time::{Duration, Instant},
};
use windows::{
    core::{w, BOOL, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, SIZE},
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION,
            MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        Storage::FileSystem::{
            GetDriveTypeW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_REPARSE_POINT,
        },
        System::Threading::GetCurrentThreadId,
        UI::{
            Controls::{TTM_GETCURRENTTOOLW, TTM_POP, TTTOOLINFOW},
            WindowsAndMessaging::*,
        },
    },
};
use zsdesk_core::i18n::text as tr;
use zsdesk_ui::{chrome::format_size, theme::glyph};
use zsdesk_windows::gfx::{RectF, Surface, TextStyle};

#[cfg(test)]
#[path = "hover_info_tests.rs"]
mod tests;
#[cfg(test)]
pub(in crate::window) use tests::check_native_card;

pub(super) struct Details {
    name: String,
    folder: bool,
    rows: Vec<(&'static str, String)>,
}

const SKIP: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0
    | FILE_ATTRIBUTE_OFFLINE.0
    | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0;

fn local_metadata(path: &Path, cancelled: &impl Fn() -> bool) -> Option<fs::Metadata> {
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return None;
    };
    let root = [u16::from(drive), 58, 92, 0];
    if !path.is_absolute()
        || path.file_name().is_none()
        || cancelled()
        || unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3
    {
        return None;
    }
    // Check from the drive down. Looking up the leaf first would follow a
    // junction in an ancestor even with symlink_metadata.
    let mut current = std::path::PathBuf::new();
    let mut last = None;
    for part in path.components() {
        if cancelled() {
            return None;
        }
        current.push(part);
        match part {
            Component::Prefix(_) => continue,
            Component::RootDir | Component::Normal(_) => {}
            _ => return None,
        }
        let meta = fs::symlink_metadata(&current).ok()?;
        if meta.file_attributes() & SKIP != 0 {
            return None;
        }
        last = Some(meta);
    }
    last
}

const ENTRY_LIMIT: usize = 128;
fn contents(path: &Path, cancelled: &impl Fn() -> bool) -> Option<String> {
    let start = Instant::now();
    let visibility = Visibility::current();
    let mut names = Vec::new();
    let mut count = 0;
    let mut partial = false;
    for (index, entry) in fs::read_dir(path).ok()?.enumerate() {
        if cancelled() {
            return None;
        }
        if index >= ENTRY_LIMIT || start.elapsed() > Duration::from_millis(60) {
            partial = true;
            break;
        }
        let entry = entry.ok()?;
        if visibility.includes(entry.metadata().ok()?.file_attributes()) {
            count += 1;
            if names.len() < 3 {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut text = if count == 1 {
        tr(if partial {
            "至少 1 个项目"
        } else {
            "1 个项目"
        })
        .to_owned()
    } else if partial {
        if count == 0 {
            return None;
        }
        zsdesk_core::tr_format!("至少 {} 个项目", count)
    } else {
        zsdesk_core::tr_format!("{} 个项目", count)
    };
    if !names.is_empty() {
        text.push_str(" · ");
        text.push_str(&names.join(" / "));
        if partial || names.len() < count {
            text.push('…');
        }
    }
    Some(text)
}

fn append_media(rows: &mut Vec<(&'static str, String)>, media: media_sort::HoverMedia) {
    if let Some((width, height)) = media.dimensions {
        rows.push(("分辨率", format!("{width} × {height}")));
    }
    if let Some(rate) = media.frame_rate_milli.filter(|&rate| rate > 0) {
        let hundredths = (u64::from(rate) + 5) / 10;
        let fps = format!("{}.{:02}", hundredths / 100, hundredths % 100);
        rows.push(("帧速率", zsdesk_core::tr_format!("{} 帧/秒", fps)));
    }
}

pub(super) fn read(path: &Path, cancelled: impl Fn() -> bool) -> Option<Details> {
    use crate::quick_search::details::date;
    let meta = local_metadata(path, &cancelled)?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let folder = meta.is_dir();
    let kind = if folder {
        tr("文件夹").into()
    } else if let Some(ext) = path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    {
        zsdesk_core::tr_format!("{} 文件", ext.to_uppercase())
    } else {
        tr("文件").into()
    };
    let mut rows = vec![("类型", kind)];
    if folder {
        if let Some(text) = contents(path, &cancelled) {
            rows.push(("内容", text));
        }
    } else {
        let bytes = meta.len();
        let mut size = format_size(bytes);
        if bytes >= 1024 {
            size.push_str(&format!("  ({} {})", bytes, tr("字节")));
        }
        rows.push(("大小", size));
        if cancelled() {
            return None;
        }
        if let Some(media) = media_sort::hover_media(path) {
            append_media(&mut rows, media);
        }
    }
    rows.push(("修改时间", date(meta.last_write_time())));
    rows.push(("创建时间", date(meta.creation_time())));
    let mut attributes = Vec::new();
    if !folder && meta.file_attributes() & FILE_ATTRIBUTE_READONLY.0 != 0 {
        attributes.push(tr("只读"));
    }
    if meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
        attributes.push(tr("隐藏"));
    }
    if !attributes.is_empty() {
        rows.push(("属性", attributes.join(" · ")));
    }
    rows.push(("所在位置", path.parent()?.to_string_lossy().into_owned()));
    (!cancelled()).then_some(Details { name, folder, rows })
}

// Only pop a visible tooltip tracking a control of this specific DefView.
// Leave other panes, the application toolbar and system preferences untouched.
pub(super) fn dismiss_shell_tip(view: HWND) {
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let view = HWND(data.0 as *mut _);
        let mut class = [0; 32];
        unsafe {
            if IsWindowVisible(hwnd).as_bool()
                && GetClassNameW(hwnd, &mut class) == 16
                && class[..16]
                    .iter()
                    .copied()
                    .eq("tooltips_class32".encode_utf16())
            {
                let mut tool = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    ..Default::default()
                };
                if SendMessageW(
                    hwnd,
                    TTM_GETCURRENTTOOLW,
                    None,
                    Some(LPARAM(&mut tool as *mut _ as isize)),
                )
                .0 != 0
                    && (tool.hwnd == view || IsChild(view, tool.hwnd).as_bool())
                {
                    SendMessageW(hwnd, TTM_POP, None, None);
                }
            }
        }
        true.into()
    }
    let _ =
        unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(visit), LPARAM(view.0 as isize)) };
}

fn render(state: &WindowState, details: &Details, work: RECT) -> Option<Surface> {
    let gfx = state.gfx.as_ref()?;
    let palette = state.palette;
    let s = |v| state.sf(v);
    let width = s(344.).round().min((work.right - work.left) as f32);
    if width < s(200.) {
        return None;
    }
    let pad = s(14.);
    let header = TextStyle::ui(s(14.)).weight(600).wrapped();
    let label = TextStyle::ui(s(12.));
    let value = TextStyle::ui(s(12.)).wrapped();
    let title_x = pad + s(29.);
    let title_width = width - title_x - pad;
    let title_height = gfx
        .measure(&details.name, &header, title_width)
        .1
        .clamp(s(24.), s(65.));
    let divider = pad + title_height + s(9.);
    let label_width = details
        .rows
        .iter()
        .map(|(key, _)| gfx.measure(tr(key), &label, width).0)
        .fold(0.0_f32, f32::max)
        .min(width * 0.38);
    let x = pad + label_width + s(16.);
    let value_width = width - pad - x;
    let mut y = divider + s(7.);
    let mut rows = Vec::new();
    for (key, text) in &details.rows {
        let height = (gfx.measure(text, &value, value_width).1 + s(5.)).clamp(s(22.), s(44.));
        rows.push((tr(key), text, y, height));
        y += height;
    }
    let height = (y + s(10.)).ceil();
    if height > (work.bottom - work.top) as f32 {
        return None;
    }
    let surface = Surface::new(width as i32, height as i32)?;
    gfx.draw(&surface, |cv| {
        let rect = RectF::new(0., 0., width, height);
        cv.round(rect, s(9.), c(palette.content));
        cv.stroke_round(
            rect,
            s(9.),
            c(palette.text_secondary).with_alpha(0.44),
            s(1.),
        );
        let symbol = if details.folder {
            glyph::FOLDER
        } else {
            glyph::PROPERTIES
        };
        cv.glyph(
            symbol,
            RectF::new(pad, pad, s(20.), title_height),
            s(18.),
            c(palette.accent),
        );
        cv.text(
            &details.name,
            RectF::new(title_x, pad, title_width, title_height),
            &header,
            c(palette.text),
        );
        cv.line(
            pad,
            divider,
            width - pad,
            divider,
            c(palette.divider),
            s(1.),
        );
        for (key, text, top, h) in rows {
            cv.text(
                key,
                RectF::new(pad, top, label_width + s(2.), h),
                &label,
                c(palette.text_secondary),
            );
            cv.text(
                text,
                RectF::new(x, top, value_width, h),
                &value,
                c(palette.text),
            );
        }
    })
    .ok()?;
    Some(surface)
}

fn position(work: RECT, point: POINT, size: SIZE, gap: i32) -> POINT {
    let below = point.y + gap;
    let y = if below + size.cy <= work.bottom {
        below
    } else {
        point.y - gap - size.cy
    };
    POINT {
        x: (point.x + gap / 2).clamp(work.left, (work.right - size.cx).max(work.left)),
        y: y.clamp(work.top, (work.bottom - size.cy).max(work.top)),
    }
}

/// Layered, click-through and never activated. Windows copies the finished
/// surface, so there is no paint callback borrowing the window or metadata.
pub(super) struct Card(HWND);
impl Card {
    pub(super) fn show(slot: &Slot, point: POINT, details: &Details) -> Option<Self> {
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().ok()?;
        let (owner, gap, surface) = {
            let guard = slot.try_borrow().ok()?;
            let state = guard.as_ref()?;
            (
                state.hwnd,
                state.s(20),
                render(state, details, info.rcWork)?,
            )
        };
        let size = SIZE {
            cx: surface.width,
            cy: surface.height,
        };
        let at = position(info.rcWork, point, size, gap);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let card = Self(
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP,
                    at.x,
                    at.y,
                    size.cx,
                    size.cy,
                    Some(owner),
                    None,
                    None,
                    None,
                )
                .ok()?,
            );
            UpdateLayeredWindow(
                card.0,
                None,
                Some(&at),
                Some(&size),
                Some(surface.dc),
                Some(&POINT::default()),
                Default::default(),
                Some(&blend),
                ULW_ALPHA,
            )
            .ok()?;
            SetWindowPos(
                card.0,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .ok()?;
            Some(card)
        }
    }
}
impl Drop for Card {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}
