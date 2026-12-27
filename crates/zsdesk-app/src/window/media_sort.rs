//! A read-only, per-pane metadata pass. Windows supplies the actual dimensions
//! via property handlers. Only the current view receives temporary values.
use super::*;
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, GUID},
    Win32::{
        Foundation::PROPERTYKEY,
        System::{
            Com::{CoTaskMemFree, StructuredStorage::PROPVARIANT},
            Variant::VT_UI4,
        },
        UI::Shell::{
            IColumnManager, IFolderView2, IShellFolder, IShellItem2, SHCreateItemFromParsingName,
            CM_ENUM_VISIBLE, SORTCOLUMN, SORT_ASCENDING, SORT_DESCENDING,
        },
    },
};

pub(super) const TIMER: usize = 0x5b55;
const _: () = assert!(TIMER != super::TIMER_NAME_FIT);
const IMAGE: GUID = GUID::from_u128(0x6444048f_4c8b_11d1_8b70_080036b11a03);
const VIDEO: GUID = GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03);
const WIDTH: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 3,
};
const HEIGHT: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 4,
};
pub(super) const DIMENSIONS: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 13,
};
static READERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        READERS.fetch_sub(1, Ordering::AcqRel);
    }
}
type Row = (std::ffi::OsString, u32, u32);
struct Reader {
    rx: mpsc::Receiver<Row>,
    stop: Arc<AtomicBool>,
    folder: PathBuf,
    view: HWND,
    applied: usize,
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
#[derive(Default)]
pub(super) struct MediaSort {
    reader: Option<Reader>,
    ascending: Option<bool>,
}
fn kind(path: &Path) -> Option<GUID> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "avif"
        | "heic" | "heif" | "jxl" | "dng" | "arw" | "nef" | "cr2" | "cr3" | "orf" | "rw2"
        | "raf" | "psd" => Some(IMAGE),
        "mp4" | "mov" | "mkv" | "webm" | "m4v" | "avi" | "wmv" | "mpg" | "mpeg" | "mts"
        | "m2ts" | "ts" | "3gp" | "flv" | "asf" | "vob" => Some(VIDEO),
        _ => None,
    }
}
fn shell_item(path: &Path) -> Option<IShellItem2> {
    let units: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { SHCreateItemFromParsingName(PCWSTR(units.as_ptr()), None) }.ok()
}
fn dimensions(item: &IShellItem2, fmtid: GUID) -> Option<(u32, u32)> {
    let w = unsafe { item.GetUInt32(&PROPERTYKEY { fmtid, pid: 3 }) }.ok()?;
    let h = unsafe { item.GetUInt32(&PROPERTYKEY { fmtid, pid: 4 }) }.ok()?;
    (w > 0 && h > 0).then_some((w, h))
}
pub(super) struct HoverMedia {
    pub dimensions: Option<(u32, u32)>,
    pub frame_rate_milli: Option<u32>,
}
pub(super) fn hover_media(path: &Path) -> Option<HoverMedia> {
    let fmtid = kind(path)?;
    let item = shell_item(path)?;
    // System.Video.FrameRate is a UI4 in thousandths of a frame per second.
    // A handler may expose it independently of the two dimension properties.
    let frame_rate_milli = if fmtid == VIDEO {
        unsafe { item.GetUInt32(&PROPERTYKEY { fmtid, pid: 6 }) }.ok()
    } else {
        None
    };
    Some(HoverMedia {
        dimensions: dimensions(&item, fmtid),
        frame_rate_milli,
    })
}
fn reader(dir: PathBuf, view: HWND) -> anyhow::Result<Reader> {
    use std::os::windows::fs::MetadataExt;
    READERS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < 4).then_some(n + 1)
        })
        .map_err(|_| anyhow::anyhow!(zsdesk_core::i18n::text("媒体尺寸读取任务繁忙")))?;
    let permit = Permit;
    let (tx, rx) = mpsc::sync_channel(96);
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    let folder = dir.clone();
    std::thread::Builder::new()
        .name("zsdesk-media-properties".into())
        .spawn(move || {
            let _permit = permit;
            if unsafe { OleInitialize(None) }.is_err() {
                return;
            }
            struct Com;
            impl Drop for Com {
                fn drop(&mut self) {
                    unsafe { OleUninitialize() };
                }
            }
            let _com = Com;
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return;
            };
            for entry in entries.flatten() {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let path = entry.path();
                let Some(fmtid) = kind(&path) else {
                    continue;
                };
                // Avoid hydration, links and recursion. Only inspect local file metadata.
                if !entry.metadata().is_ok_and(|m| {
                    m.is_file() && m.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) == 0
                }) {
                    continue;
                }
                if let Some((w, h)) = shell_item(&path).and_then(|item| dimensions(&item, fmtid)) {
                    if tx.send((entry.file_name(), w, h)).is_err() {
                        break;
                    }
                }
            }
        })?;
    Ok(Reader {
        rx,
        stop,
        folder,
        view,
        applied: 0,
    })
}
fn keys(asc: bool) -> [SORTCOLUMN; 3] {
    let direction = if asc { SORT_ASCENDING } else { SORT_DESCENDING };
    [
        SORTCOLUMN {
            propkey: WIDTH,
            direction,
        },
        SORTCOLUMN {
            propkey: HEIGHT,
            direction,
        },
        SORTCOLUMN {
            propkey: zsdesk_windows::shell::commands::PKEY_NAME,
            direction: SORT_ASCENDING,
        },
    ]
}
fn show_dimensions(view: &IFolderView2) -> windows::core::Result<()> {
    let manager: IColumnManager = view.cast()?;
    let count = unsafe { manager.GetColumnCount(CM_ENUM_VISIBLE) }?;
    if count == 0 || count > 128 {
        return Ok(());
    }
    let mut current = vec![DIMENSIONS; count as usize];
    unsafe { manager.GetColumns(CM_ENUM_VISIBLE, &mut current) }?;
    if !current.contains(&DIMENSIONS) {
        current.insert(1, DIMENSIONS);
        unsafe { manager.SetColumns(&current) }?;
    }
    Ok(())
}
fn apply(
    view: &IFolderView2,
    parent: &IShellFolder,
    (name, w, h): Row,
) -> windows::core::Result<()> {
    let units: Vec<u16> = name.encode_wide().chain(Some(0)).collect();
    let mut pidl = std::ptr::null_mut();
    unsafe {
        parent.ParseDisplayName(
            HWND::default(),
            None,
            PCWSTR(units.as_ptr()),
            None,
            &mut pidl,
            std::ptr::null_mut(),
        )?;
    }
    if pidl.is_null() {
        return Err(windows::Win32::Foundation::E_FAIL.into());
    }
    let result = (|| -> windows::core::Result<()> {
        for (key, value) in [(WIDTH, w), (HEIGHT, h)] {
            let mut prop = PROPVARIANT::default();
            unsafe {
                (*prop.Anonymous.Anonymous).vt = VT_UI4;
                (*prop.Anonymous.Anonymous).Anonymous.ulVal = value;
                view.SetViewProperty(pidl, &key, &prop)?;
            }
        }
        let text = PROPVARIANT::from(format!("{w} × {h}").as_str());
        let _ = unsafe { view.SetViewProperty(pidl, &DIMENSIONS, &text) };
        Ok(())
    })();
    unsafe { CoTaskMemFree(Some(pidl.cast())) };
    result
}
impl MediaSort {
    pub fn enabled(&self) -> bool {
        self.ascending.is_some()
    }
    pub fn ascending(&self) -> Option<bool> {
        self.ascending
    }
    pub fn cancel(&mut self) {
        self.reader = None;
        self.ascending = None;
    }
    // Native column-header clicks bypass the menus and command bar.
    pub fn sync_order(&mut self, browser: Option<&ExplorerBrowserHost>) {
        if self.reader.is_some() || !self.enabled() {
            return;
        }
        let Some(browser) = browser else {
            self.cancel();
            return;
        };
        let Ok(view) = unsafe { browser.current_view() }.and_then(|v| v.cast::<IFolderView2>())
        else {
            return;
        };
        let Ok(count) = (unsafe { view.GetSortColumnCount() }) else {
            return;
        };
        if !(2..=16).contains(&count) {
            self.cancel();
            return;
        }
        let mut sort = vec![SORTCOLUMN::default(); count as usize];
        if unsafe { view.GetSortColumns(&mut sort) }.is_err() {
            return;
        }
        if sort[0].propkey != WIDTH
            || sort[1].propkey != HEIGHT
            || sort[0].direction != sort[1].direction
        {
            self.cancel();
        } else {
            self.ascending = Some(sort[0].direction == SORT_ASCENDING);
        }
    }
    fn poll(
        &mut self,
        browser: Option<&ExplorerBrowserHost>,
        location: Option<&Path>,
    ) -> Option<String> {
        let reading = self.reader.as_mut()?;
        let Some(browser) = browser.filter(|b| {
            b.view_window() == Some(reading.view)
                && location
                    .is_some_and(|p| crate::explorer_forwarder::same_path(p, &reading.folder))
        }) else {
            self.cancel();
            return None;
        };
        let Ok(view) = unsafe { browser.current_view() }.and_then(|v| v.cast::<IFolderView2>())
        else {
            self.cancel();
            return None;
        };
        let Ok(parent) = (unsafe { view.GetFolder::<IShellFolder>() }) else {
            self.cancel();
            return None;
        };
        let started = Instant::now();
        for _ in 0..48 {
            match reading.rx.try_recv() {
                Ok(row) => {
                    if apply(&view, &parent, row).is_ok() {
                        reading.applied += 1;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let n = reading.applied;
                    self.reader = None;
                    if n == 0 {
                        self.cancel();
                        return Some(
                            zsdesk_core::i18n::text("没有可读取分辨率的图片或视频").into(),
                        );
                    }
                    let _ = show_dimensions(&view);
                    if let Err(e) =
                        unsafe { view.SetSortColumns(&keys(self.ascending.unwrap_or(true))) }
                    {
                        self.cancel();
                        return Some(e.to_string());
                    }
                    return Some(zsdesk_core::tr_format!("已按分辨率排序，共 {} 项", n));
                }
            }
            if started.elapsed() >= Duration::from_millis(5) {
                break;
            }
        }
        None
    }
}
impl WindowState {
    pub(super) fn sort_media(&mut self, asc: bool) {
        if self.pending.is_some() || self.picker.is_some() || !self.session.ui.media_resolution {
            return;
        }
        let Some((folder, view)) = self
            .current_location()
            .as_path()
            .zip(self.browser.as_ref().and_then(|b| b.view_window()))
        else {
            return;
        };
        let folder = folder.to_owned();
        if self.media.enabled() {
            self.media.ascending = Some(asc);
            if self.media.reader.is_none() {
                let result = self.browser.as_ref().map(|b| unsafe {
                    b.current_view()?
                        .cast::<IFolderView2>()?
                        .SetSortColumns(&keys(asc))
                });
                self.shell_result(result);
            }
        } else {
            match reader(folder, view) {
                Err(e) => {
                    self.show_message(e.to_string());
                    return;
                }
                Ok(job) => {
                    self.media = MediaSort {
                        reader: Some(job),
                        ascending: Some(asc),
                    };
                    if unsafe { SetTimer(Some(self.hwnd), TIMER, 30, None) } == 0 {
                        self.media.cancel();
                        self.show_message(std::io::Error::last_os_error().to_string());
                        return;
                    }
                    self.show_message(zsdesk_core::i18n::text("正在读取图片和视频尺寸…").into());
                }
            }
        }
        self.refresh_sort_buttons();
    }
    pub(super) fn poll_media(&mut self) {
        let path = self.current_location().as_path().map(Path::to_owned);
        let msg = self.media.poll(self.browser.as_ref(), path.as_deref());
        let other = self
            .session
            .secondary_pane
            .tabs
            .get(self.session.secondary_pane.active_tab)
            .and_then(|t| t.current().as_path());
        let _ = self
            .other_pane
            .media
            .poll(self.other_pane.browser.as_ref(), other);
        if self.media.reader.is_none() && self.other_pane.media.reader.is_none() {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER) };
        }
        if let Some(message) = msg {
            self.show_message(message);
            self.refresh_sort_buttons();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn media_width_then_height_preserves_numeric_order_and_ignores_nonmedia() {
        assert_eq!(kind(Path::new("a.MP4")), Some(VIDEO));
        assert_eq!(kind(Path::new("图.JPG")), Some(IMAGE));
        assert_eq!(kind(Path::new("x.mp4.lnk")), None);
        for asc in [true, false] {
            let order = keys(asc);
            assert_eq!(order[0].propkey, WIDTH);
            assert_eq!(order[1].propkey, HEIGHT);
            assert_eq!(
                order[0].direction,
                if asc { SORT_ASCENDING } else { SORT_DESCENDING }
            );
        }
    }
}
