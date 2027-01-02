//! A read-only, per-pane metadata pass. Windows supplies dimensions and frame rates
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
pub(super) const WIDTH: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 3,
};
pub(super) const HEIGHT: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 4,
};
pub(super) const DIMENSIONS: PROPERTYKEY = PROPERTYKEY {
    fmtid: IMAGE,
    pid: 13,
};
pub(super) const FRAME_RATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: VIDEO,
    pid: 6,
};
pub(super) const COLUMNS: [PROPERTYKEY; 4] = [DIMENSIONS, WIDTH, HEIGHT, FRAME_RATE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Resolution,
    Width,
    Height,
    FrameRate,
}
impl Field {
    pub const ALL: [Self; 4] = [Self::Resolution, Self::Width, Self::Height, Self::FrameRate];
    pub fn label(self) -> &'static str {
        match self {
            Self::Resolution => "分辨率",
            Self::Width => "宽度",
            Self::Height => "高度",
            Self::FrameRate => "帧率",
        }
    }
    pub fn command(self) -> &'static str {
        match self {
            Self::Resolution => "sort-resolution",
            Self::Width => "sort-width",
            Self::Height => "sort-height",
            Self::FrameRate => "sort-frame-rate",
        }
    }
    fn keys(self, asc: bool) -> Vec<SORTCOLUMN> {
        let direction = if asc { SORT_ASCENDING } else { SORT_DESCENDING };
        let properties: &[PROPERTYKEY] = match self {
            Self::Resolution => &[WIDTH, HEIGHT],
            Self::Width => &[WIDTH],
            Self::Height => &[HEIGHT],
            Self::FrameRate => &[FRAME_RATE],
        };
        properties
            .iter()
            .map(|&propkey| SORTCOLUMN { propkey, direction })
            .chain([SORTCOLUMN {
                propkey: zsdesk_windows::shell::commands::PKEY_NAME,
                direction: SORT_ASCENDING,
            }])
            .collect()
    }
    fn from_sort(sort: &[SORTCOLUMN]) -> Option<(Self, bool)> {
        let first = sort.first()?;
        let field = if first.propkey == WIDTH {
            if sort
                .get(1)
                .is_some_and(|s| s.propkey == HEIGHT && s.direction == first.direction)
            {
                Self::Resolution
            } else {
                Self::Width
            }
        } else if first.propkey == HEIGHT {
            Self::Height
        } else if first.propkey == FRAME_RATE {
            Self::FrameRate
        } else {
            return None;
        };
        Some((field, first.direction == SORT_ASCENDING))
    }
}
static READERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        READERS.fetch_sub(1, Ordering::AcqRel);
    }
}
type Row = (std::ffi::OsString, HoverMedia);
#[derive(Default, Clone, Copy)]
struct Counts {
    dimensions: usize,
    rates: usize,
}
impl Counts {
    fn matching(self, field: Field) -> usize {
        if field == Field::FrameRate {
            self.rates
        } else {
            self.dimensions
        }
    }
}
struct Reader {
    rx: mpsc::Receiver<Row>,
    stop: Arc<AtomicBool>,
    folder: PathBuf,
    view: HWND,
    applied: Counts,
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
#[derive(Default)]
pub(super) struct MediaSort {
    reader: Option<Reader>,
    order: Option<(Field, bool)>,
    loaded: Option<Counts>,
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
    read_media(path, kind(path)?)
}
fn read_media(path: &Path, fmtid: GUID) -> Option<HoverMedia> {
    let item = shell_item(path)?;
    // System.Video.FrameRate is a UI4 in thousandths of a frame per second.
    // A handler may expose it independently of the two dimension properties.
    let frame_rate_milli = if fmtid == VIDEO {
        unsafe { item.GetUInt32(&FRAME_RATE) }
            .ok()
            .filter(|&rate| rate > 0)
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
                if let Some(media) = read_media(&path, fmtid) {
                    if (media.dimensions.is_some() || media.frame_rate_milli.is_some())
                        && tx.send((entry.file_name(), media)).is_err()
                    {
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
        applied: Counts::default(),
    })
}
fn visible_columns(manager: &IColumnManager) -> windows::core::Result<Vec<PROPERTYKEY>> {
    let count = unsafe { manager.GetColumnCount(CM_ENUM_VISIBLE) }?;
    if count == 0 || count > 128 {
        return Ok(Vec::new());
    }
    let mut current = vec![DIMENSIONS; count as usize];
    unsafe { manager.GetColumns(CM_ENUM_VISIBLE, &mut current) }?;
    Ok(current)
}
fn add_columns(current: &mut Vec<PROPERTYKEY>) -> bool {
    if current.is_empty() {
        return false;
    }
    let before = current.len();
    let mut at = 1;
    for key in COLUMNS {
        if let Some(index) = current.iter().position(|&k| k == key) {
            at = at.max(index + 1);
        } else {
            current.insert(at, key);
            at += 1;
        }
    }
    current.len() != before
}
fn show_columns(view: &IFolderView2) -> windows::core::Result<()> {
    let manager: IColumnManager = view.cast()?;
    let mut current = visible_columns(&manager)?;
    if add_columns(&mut current) {
        unsafe { manager.SetColumns(&current) }?;
    }
    Ok(())
}
fn apply(
    view: &IFolderView2,
    parent: &IShellFolder,
    (name, media): Row,
    applied: &mut Counts,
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
    let set_number = |key: PROPERTYKEY, value: u32| {
        let mut prop = PROPVARIANT::default();
        unsafe {
            (*prop.Anonymous.Anonymous).vt = VT_UI4;
            (*prop.Anonymous.Anonymous).Anonymous.ulVal = value;
            view.SetViewProperty(pidl, &key, &prop)
        }
    };
    if let Some((w, h)) = media.dimensions {
        if set_number(WIDTH, w).is_ok() && set_number(HEIGHT, h).is_ok() {
            applied.dimensions += 1;
        }
        let text = PROPVARIANT::from(format!("{w} × {h}").as_str());
        let _ = unsafe { view.SetViewProperty(pidl, &DIMENSIONS, &text) };
    }
    if let Some(rate) = media.frame_rate_milli {
        // Keep thousandths as UI4. Shell formats localized fps and sorts
        // numerically, including rates that round to the same display value.
        if set_number(FRAME_RATE, rate).is_ok() {
            applied.rates += 1;
        }
    }
    unsafe { CoTaskMemFree(Some(pidl.cast())) };
    Ok(())
}
impl MediaSort {
    pub fn order(&self) -> Option<(Field, bool)> {
        self.order
    }
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
    // Native column-header clicks bypass the menus and command bar.
    pub fn sync_order(&mut self, browser: Option<&ExplorerBrowserHost>) {
        if self.reader.is_some() || self.loaded.is_none() {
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
        if !(1..=16).contains(&count) {
            self.order = None;
            return;
        }
        let mut sort = vec![SORTCOLUMN::default(); count as usize];
        if unsafe { view.GetSortColumns(&mut sort) }.is_err() {
            return;
        }
        self.order = Field::from_sort(&sort);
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
                    let _ = apply(&view, &parent, row, &mut reading.applied);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let counts = reading.applied;
                    self.reader = None;
                    self.loaded = (counts.dimensions != 0 || counts.rates != 0).then_some(counts);
                    let (field, asc) = self.order?;
                    return Some(self.apply_order(&view, field, asc, counts));
                }
            }
            if started.elapsed() >= Duration::from_millis(5) {
                break;
            }
        }
        None
    }
    fn apply_order(
        &mut self,
        view: &IFolderView2,
        field: Field,
        asc: bool,
        counts: Counts,
    ) -> String {
        let count = counts.matching(field);
        let label = zsdesk_core::i18n::text(field.label());
        if count == 0 {
            self.order = None;
            return zsdesk_core::tr_format!("没有可读取{}的媒体文件", label);
        }
        if let Err(e) = unsafe { view.SetSortColumns(&field.keys(asc)) } {
            self.order = None;
            return e.to_string();
        }
        self.order = Some((field, asc));
        zsdesk_core::tr_format!("已按{}排序，共 {} 项", label, count)
    }
}
impl WindowState {
    // SetViewProperty values belong to a single Shell view. Refill them when
    // a tab restores the media layout, without changing its columns or sort.
    pub(super) fn restore_media_columns(&mut self) {
        if !self.session.ui.media_resolution
            || self.picker.is_some()
            || self.media.reader.is_some()
            || self.media.loaded.is_some()
        {
            return;
        }
        let Some(folder) = self.current_location().as_path() else {
            return;
        };
        let Some(browser) = &self.browser else { return };
        let Some(view) = browser.view_window() else {
            return;
        };
        let columns = unsafe { browser.current_view() }
            .and_then(|shell| shell.cast::<IColumnManager>())
            .and_then(|manager| visible_columns(&manager));
        if columns.is_ok_and(|columns| COLUMNS.iter().all(|key| columns.contains(key)))
            && file_layout::ordinary_folder(folder)
        {
            let _ = self.start_media_reader(folder.to_owned(), view, None);
        }
    }

    fn start_media_reader(
        &mut self,
        folder: PathBuf,
        view: HWND,
        order: Option<(Field, bool)>,
    ) -> anyhow::Result<()> {
        let job = reader(folder, view)?;
        if unsafe { SetTimer(Some(self.hwnd), TIMER, 30, None) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        self.media = MediaSort {
            reader: Some(job),
            order,
            loaded: None,
        };
        Ok(())
    }

    pub(super) fn sort_media(&mut self, field: Field, asc: bool) {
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
        let Some(shell) = self
            .browser
            .as_ref()
            .and_then(|b| unsafe { b.current_view() }.ok())
            .and_then(|v| v.cast::<IFolderView2>().ok())
        else {
            return;
        };
        if let Err(error) = show_columns(&shell) {
            self.show_message(error.to_string());
            return;
        }
        if let Some(counts) = self
            .media
            .loaded
            .filter(|counts| counts.matching(field) > 0)
        {
            let message = self.media.apply_order(&shell, field, asc, counts);
            self.show_message(message);
        } else if self.media.reader.is_some() {
            self.media.order = Some((field, asc));
        } else {
            if let Err(e) = self.start_media_reader(folder, view, Some((field, asc))) {
                self.show_message(e.to_string());
                return;
            }
            self.show_message(zsdesk_core::i18n::text("正在读取图片和视频属性…").into());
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
    fn added_columns_keep_the_existing_layout_and_never_duplicate_keys() {
        let name = zsdesk_windows::shell::commands::PKEY_NAME;
        let mut columns = vec![name, DIMENSIONS, FRAME_RATE];
        assert!(add_columns(&mut columns));
        assert_eq!(columns, [name, DIMENSIONS, WIDTH, HEIGHT, FRAME_RATE]);
        assert!(!add_columns(&mut columns));
        let mut custom = vec![name, HEIGHT, DIMENSIONS, WIDTH];
        assert!(add_columns(&mut custom));
        assert_eq!(custom, [name, HEIGHT, DIMENSIONS, WIDTH, FRAME_RATE]);
        assert!(!add_columns(&mut vec![]));
    }
    #[test]
    fn media_fields_round_trip_with_numeric_keys_and_independent_rates() {
        for field in Field::ALL {
            for asc in [true, false] {
                let keys = field.keys(asc);
                assert_eq!(Field::from_sort(&keys), Some((field, asc)));
                assert_eq!(
                    keys.last().unwrap().propkey,
                    zsdesk_windows::shell::commands::PKEY_NAME
                );
                assert_eq!(keys.last().unwrap().direction, SORT_ASCENDING);
                if field != Field::Resolution {
                    assert_eq!(keys.len(), 2);
                    assert_eq!(Field::from_sort(&keys[..1]), Some((field, asc)));
                }
            }
        }
        let rates_only = Counts {
            dimensions: 0,
            rates: 3,
        };
        assert_eq!(rates_only.matching(Field::FrameRate), 3);
        assert_eq!(rates_only.matching(Field::Width), 0);
        assert_eq!(Field::FrameRate.keys(true)[0].propkey, FRAME_RATE);
        assert_eq!(Field::Height.keys(false)[0].propkey, HEIGHT);
        assert_eq!(Field::from_sort(&[]), None);
    }
    #[test]
    fn media_width_then_height_preserves_numeric_order_and_ignores_nonmedia() {
        assert_eq!(kind(Path::new("a.MP4")), Some(VIDEO));
        assert_eq!(kind(Path::new("图.JPG")), Some(IMAGE));
        assert_eq!(kind(Path::new("x.mp4.lnk")), None);
        for asc in [true, false] {
            let order = Field::Resolution.keys(asc);
            assert_eq!(order[0].propkey, WIDTH);
            assert_eq!(order[1].propkey, HEIGHT);
            assert_eq!(
                order[0].direction,
                if asc { SORT_ASCENDING } else { SORT_DESCENDING }
            );
        }
    }
}
