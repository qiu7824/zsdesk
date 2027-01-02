//! Profile-local Quick access ordering. Never unpin/re-pin folders or touch Jump Lists.
use super::*;
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
};
use windows::{
    core::BSTR,
    Win32::{
        Foundation::POINT,
        Graphics::Gdi::*,
        System::{
            Com::{CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED},
            Variant::VARIANT,
        },
        UI::{
            Controls::*,
            Input::KeyboardAndMouse::{
                GetCapture, GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_DOWN,
                VK_ESCAPE, VK_UP,
            },
            Shell::{IShellDispatch, Shell, SIGDN_FILESYSPATH},
            WindowsAndMessaging::*,
        },
    },
};
const TIMER: usize = 0x50494e;

// PinnedFill is the interior of Pinned. Draw both layers on the same
// baseline with the font's natural width, including at fractional DPI.
fn pin_font(dpi: u32) -> HFONT {
    let mut font = LOGFONTW {
        lfHeight: -scale(11, dpi),
        lfQuality: ANTIALIASED_QUALITY,
        ..Default::default()
    };
    for (unit, ch) in font
        .lfFaceName
        .iter_mut()
        .zip("Segoe MDL2 Assets".encode_utf16())
    {
        *unit = ch;
    }
    unsafe { CreateFontIndirectW(&font) }
}

fn draw_pin(dc: HDC, x: i32, y: i32, dpi: u32) {
    let half = scale(8, dpi);
    let mut bounds = RECT {
        left: x - half,
        top: y - half,
        right: x + half,
        bottom: y + half,
    };
    for glyph in [0xe842, 0xe840] {
        unsafe {
            DrawTextW(
                dc,
                &mut [glyph],
                &mut bounds,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            )
        };
    }
}

#[derive(Default)]
pub(super) struct Pins {
    profile: RefCell<Option<PathBuf>>,
    loading: RefCell<Option<mpsc::Receiver<Vec<(String, String)>>>>,
    records: RefCell<Vec<(String, String)>>,
    rows: RefCell<Vec<Row>>,
    drag: Cell<isize>,
    attempts: Cell<u8>,
    tree: RefCell<Option<INameSpaceTreeControl>>,
    refresh_pending: Cell<bool>,
    retries: Cell<u8>,
}
#[derive(Clone, PartialEq, Eq)]
struct Row {
    node: isize,
    param: isize,
    key: Option<String>,
}
fn pinned() -> Result<Vec<(String, String)>> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    let _apt = Apartment;
    let shell: IShellDispatch = unsafe { CoCreateInstance(&Shell, None, CLSCTX_ALL) }?;
    let folder = unsafe { shell.NameSpace(&VARIANT::from(BSTR::from(QUICK_ACCESS))) }?;
    let items = unsafe { folder.Items() }?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for i in 0..unsafe { items.Count()? }.clamp(0, 512) {
        let Ok(item) = (unsafe { items.Item(&VARIANT::from(i)) }) else {
            continue;
        };
        if !unsafe { item.IsFolder() }.is_ok_and(|v| v.as_bool()) {
            continue;
        }
        let Ok(name) = unsafe { item.Name() }.map(|v| v.to_string().to_lowercase()) else {
            continue;
        };
        if super::super::quick_access_pin_state(&item) != Some(true) {
            continue;
        }
        if let Ok(path) = unsafe { item.Path() } {
            let key = path.to_string().to_lowercase();
            if !key.is_empty() && seen.insert(key.clone()) {
                out.push((name, key));
            }
        }
    }
    Ok(out)
}
fn get(window: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(window, msg, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}
fn next(w: HWND, how: u32, h: isize) -> isize {
    get(w, TVM_GETNEXTITEM, how as usize, h)
}
fn rect(w: HWND, h: isize) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        std::ptr::write_unaligned((&mut r as *mut RECT).cast::<isize>(), h);
    }
    (get(w, TVM_GETITEMRECT, 0, &mut r as *mut _ as isize) != 0).then_some(r)
}
// Match the physical Shell identity when Windows localizes a label or
// several paths have the same display name. Never infer a pin from the
// row's position, and never display it on the drive tree below Quick access.
fn node_path(w: HWND, node: isize, tree: &INameSpaceTreeControl) -> Option<String> {
    let mut label = RECT::default();
    unsafe {
        std::ptr::write_unaligned((&mut label as *mut RECT).cast::<isize>(), node);
        if get(w, TVM_GETITEMRECT, 1, &mut label as *mut _ as isize) == 0 {
            return None;
        }
        let pt = POINT {
            x: label.left + 2,
            y: (label.top + label.bottom) / 2,
        };
        let mut screen = pt;
        if !ClientToScreen(w, &mut screen).as_bool() {
            return None;
        }
        for probe in [screen, pt] {
            let Ok(item) = tree.HitTest(&probe) else {
                continue;
            };
            if !tree
                .GetItemRect(&item)
                .is_ok_and(|r| r.top <= screen.y && screen.y < r.bottom)
            {
                continue;
            }
            let Ok(raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let path = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0.cast()));
            return path.map(|v| v.trim_end_matches('\\').to_lowercase());
        }
    }
    None
}
fn match_key(records: &[(String, String)], label: &str, path: Option<&str>) -> Option<String> {
    if let Some(path) = path {
        return records
            .iter()
            .find(|(_, id)| id.trim_end_matches('\\') == path)
            .map(|(_, id)| id.clone());
    }
    let mut alternatives = records.iter().filter(|(name, _)| name == label);
    let first = alternatives.next()?;
    alternatives.next().is_none().then(|| first.1.clone())
}
fn read_rows(
    w: HWND,
    records: &[(String, String)],
    tree: Option<&INameSpaceTreeControl>,
) -> Option<(isize, Vec<Row>)> {
    let root = next(w, TVGN_ROOT, 0);
    if root == 0 {
        return None;
    }
    let mut node = next(w, TVGN_CHILD, root);
    let mut rows = Vec::new();
    while node != 0 {
        if rows.len() >= 512 {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut info = TVITEMW {
            mask: TVIF_TEXT | TVIF_PARAM,
            hItem: HTREEITEM(node),
            pszText: PWSTR(buf.as_mut_ptr()),
            cchTextMax: buf.len() as i32,
            ..Default::default()
        };
        if get(w, TVM_GETITEMW, 0, &mut info as *mut _ as isize) == 0 {
            return None;
        }
        let label =
            String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
                .to_lowercase();
        let path = tree.and_then(|tree| node_path(w, node, tree));
        let key = match_key(records, &label, path.as_deref());
        rows.push(Row {
            node,
            param: info.lParam.0,
            key,
        });
        node = next(w, TVGN_NEXT, node);
    }
    let mut seen = HashSet::new();
    let ambiguous = rows
        .iter()
        .filter_map(|r| r.key.clone())
        .filter(|k| !seen.insert(k.clone()))
        .collect::<HashSet<_>>();
    for r in &mut rows {
        if r.key.as_ref().is_some_and(|k| ambiguous.contains(k)) {
            r.key = None;
        }
    }
    Some((root, rows))
}
fn order(rows: &mut [Row], saved: &[String]) {
    let mut pins = rows
        .iter()
        .filter(|r| r.key.is_some())
        .cloned()
        .collect::<Vec<_>>();
    pins.sort_by_key(|r| {
        saved
            .iter()
            .position(|k| Some(k) == r.key.as_ref())
            .unwrap_or(usize::MAX)
    });
    for (r, pin) in rows.iter_mut().filter(|r| r.key.is_some()).zip(pins) {
        *r = pin;
    }
}
fn reorder(keys: &mut Vec<String>, from: usize, at: usize, after: bool) -> bool {
    if from == at || from >= keys.len() || at >= keys.len() {
        return false;
    }
    let index = at + usize::from(after) - usize::from(from < at);
    if from == index {
        return false;
    }
    let item = keys.remove(from);
    keys.insert(index, item);
    true
}
fn save(path: &Path, order: &[String]) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let mut f = tempfile::NamedTempFile::new_in(parent)?;
    f.write_all(&serde_json::to_vec(order)?)?;
    f.persist(path).map_err(|e| e.error)?;
    Ok(())
}
unsafe extern "system" fn compare(a: LPARAM, b: LPARAM, data: LPARAM) -> i32 {
    let ranks = unsafe { &*(data.0 as *const HashMap<isize, usize>) };
    ranks.get(&a.0).cmp(&ranks.get(&b.0)) as i32
}
fn sorted(w: HWND, root: isize, rows: &[Row]) -> bool {
    let ranks: HashMap<isize, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| (row.param, i))
        .collect();
    // Some tree providers reuse item data. Painting by node is still safe,
    // but a sort callback can only distinguish unique lParam values.
    if ranks.len() != rows.len() {
        return false;
    }
    let cmp = TVSORTCB {
        hParent: HTREEITEM(root),
        lpfnCompare: Some(compare),
        lParam: LPARAM(&ranks as *const _ as isize),
    };
    get(w, TVM_SORTCHILDRENCB, 0, &cmp as *const _ as isize) != 0
}
impl Pins {
    pub(super) fn attach(&self, w: HWND, path: PathBuf, tree: &INameSpaceTreeControl) {
        if w.is_invalid() {
            return;
        }
        *self.profile.borrow_mut() = Some(path);
        *self.tree.borrow_mut() = Some(tree.clone());
        self.refresh(w);
    }
    pub(super) fn refresh(&self, w: HWND) {
        if self.profile.borrow().is_none() || w.is_invalid() {
            return;
        }
        self.cancel(w);
        self.rows.borrow_mut().clear();
        self.retries.set(0);
        self.start_read(w);
    }
    fn start_read(&self, w: HWND) {
        // A namespace notification burst must not create one worker per event.
        if self.loading.borrow().is_some() {
            self.refresh_pending.set(true);
            self.schedule(w);
            return;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("zsdesk-quick-pins".into())
            .spawn(move || {
                let _ = tx.send(pinned().unwrap_or_default());
            })
            .is_ok()
        {
            *self.loading.borrow_mut() = Some(rx);
            self.schedule(w);
        }
    }
    fn schedule(&self, w: HWND) {
        self.attempts.set(0);
        unsafe {
            SetTimer(Some(w), TIMER, 140, None);
        }
    }
    fn tick(&self, w: HWND) {
        let _ = unsafe { KillTimer(Some(w), TIMER) };
        let left = self.attempts.get();
        self.attempts.set(left.saturating_add(1));
        let retry = || {
            if left < 28 {
                unsafe {
                    SetTimer(Some(w), TIMER, 150, None);
                }
            }
        };
        if self.drag.get() != 0 {
            return retry();
        }
        let answer = self.loading.borrow().as_ref().map(|rx| rx.try_recv());
        match answer {
            Some(Ok(records)) => {
                self.loading.borrow_mut().take();
                *self.records.borrow_mut() = records;
            }
            Some(Err(mpsc::TryRecvError::Empty)) => {
                // A redirected folder may take longer than the initial 4 s.
                // Keep the single in-flight read and back off while it is busy.
                if left < 28 {
                    return retry();
                }
                unsafe {
                    SetTimer(Some(w), TIMER, 1500, None);
                }
                return;
            }
            Some(Err(_)) => {
                self.loading.borrow_mut().take();
                return;
            }
            None => {}
        }
        if self.refresh_pending.replace(false) {
            self.start_read(w);
            return;
        }
        let records = self.records.borrow().clone();
        if records.is_empty() {
            if self.retries.get() < 2 && next(w, TVGN_CHILD, next(w, TVGN_ROOT, 0)) != 0 {
                self.retries.set(self.retries.get() + 1);
                self.start_read(w);
            }
            return;
        }
        let tree = self.tree.borrow().clone();
        let Some((root, mut rows)) = read_rows(w, &records, tree.as_ref()) else {
            return retry();
        };
        let Some(path) = self.profile.borrow().clone() else {
            return;
        };
        let saved = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.len() <= 128 * 1024)
            .and_then(|_| std::fs::read(path).ok())
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default();
        let before = rows.iter().map(|x| x.node).collect::<Vec<_>>();
        order(&mut rows, &saved);
        if before.iter().copied().ne(rows.iter().map(|x| x.node)) && !sorted(w, root, &rows) {
            rows.sort_by_key(|row| before.iter().position(|&id| row.node == id));
        }
        let pins: Vec<_> = rows.into_iter().filter(|r| r.key.is_some()).collect();
        if pins.len() < records.len() && left < 12 {
            retry();
        }
        if *self.rows.borrow() != pins {
            *self.rows.borrow_mut() = pins;
            let _ = unsafe { InvalidateRect(Some(w), None, false) };
        }
    }
    fn move_to(&self, w: HWND, from: isize, to: isize, after: bool) {
        let Some(path) = self.profile.borrow().clone() else {
            return;
        };
        let records = self.records.borrow().clone();
        let tree = self.tree.borrow().clone();
        let Some((root, mut rows)) = read_rows(w, &records, tree.as_ref()) else {
            return;
        };
        let actual: Vec<_> = rows.iter().filter(|r| r.key.is_some()).cloned().collect();
        let valid = |node| {
            actual.iter().position(|r| {
                r.node == node
                    && self
                        .rows
                        .borrow()
                        .iter()
                        .any(|old| old.node == node && old.key == r.key)
            })
        };
        let (Some(a), Some(b)) = (valid(from), valid(to)) else {
            return;
        };
        let mut keys: Vec<_> = actual.iter().filter_map(|r| r.key.clone()).collect();
        if !reorder(&mut keys, a, b, after) {
            return;
        }
        order(&mut rows, &keys);
        if sorted(w, root, &rows) {
            *self.rows.borrow_mut() = rows.into_iter().filter(|r| r.key.is_some()).collect();
            if save(&path, &keys).is_err() {
                self.schedule(w);
            }
            let _ = unsafe { InvalidateRect(Some(w), None, false) };
        }
    }
    fn cancel(&self, w: HWND) {
        if self.drag.replace(0) != 0 {
            get(w, TVM_SETINSERTMARK, 0, 0);
            if unsafe { GetCapture() } == w {
                let _ = unsafe { ReleaseCapture() };
            }
        }
    }
    fn hit(&self, w: HWND, lp: LPARAM) -> Option<(isize, bool)> {
        let x = lp.0 as i16 as i32;
        let y = (lp.0 >> 16) as i16 as i32;
        let mut client = RECT::default();
        unsafe { GetClientRect(w, &mut client) }.ok()?;
        if x < 0 || x >= client.right || y < 0 || y >= client.bottom {
            return None;
        }
        if self.drag.get() == 0 && x < client.right - scale(26, unsafe { GetDpiForWindow(w) }) {
            return None;
        }
        let rows = self.rows.borrow().clone();
        rows.iter().find_map(|row| {
            rect(w, row.node)
                .filter(|r| y >= r.top && y < r.bottom)
                .map(|r| (row.node, y >= (r.top + r.bottom) / 2))
        })
    }
    fn draw(&self, w: HWND, dc: HDC) {
        let rows = self.rows.borrow().clone();
        if rows.is_empty() {
            return;
        }
        let mut client = RECT::default();
        if unsafe { GetClientRect(w, &mut client) }.is_err() {
            return;
        }
        let dpi = unsafe { GetDpiForWindow(w) };
        unsafe {
            let prev = SaveDC(dc);
            if prev == 0 {
                return;
            }
            let mut background = get(w, TVM_GETBKCOLOR, 0, 0) as u32;
            if background == u32::MAX {
                background = GetSysColor(COLOR_WINDOW);
            }
            let dark = ((background & 255) * 3
                + ((background >> 8) & 255) * 6
                + ((background >> 16) & 255))
                < 1280;
            let ink = if dark {
                COLORREF(0xbfbfbf)
            } else {
                COLORREF(0x858585)
            };
            let font = pin_font(dpi);
            if font.is_invalid() {
                let _ = RestoreDC(dc, prev);
                return;
            }
            SelectObject(dc, font.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, ink);
            for row in rows {
                let Some(r) = rect(w, row.node) else {
                    continue;
                };
                if r.bottom <= 0 || r.top >= client.bottom {
                    continue;
                }
                draw_pin(
                    dc,
                    client.right - scale(14, dpi),
                    (r.top + r.bottom) / 2,
                    dpi,
                );
            }
            let _ = RestoreDC(dc, prev);
            let _ = DeleteObject(font.into());
        }
    }
    pub(super) fn message(&self, w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.profile.borrow().is_none() {
            return None;
        }
        match msg {
            WM_TIMER if wp.0 == TIMER => {
                self.tick(w);
                return Some(LRESULT(0));
            }
            TVM_INSERTITEMW | TVM_INSERTITEMA | TVM_DELETEITEM | TVM_EXPAND => self.schedule(w),
            WM_NCDESTROY => {
                self.cancel(w);
                let _ = unsafe { KillTimer(Some(w), TIMER) };
            }
            WM_PAINT | WM_PRINTCLIENT => {
                let value = unsafe { DefSubclassProc(w, msg, wp, lp) };
                if !self.rows.borrow().is_empty() {
                    let dc = if msg == WM_PAINT {
                        unsafe { GetDC(Some(w)) }
                    } else {
                        HDC(wp.0 as *mut _)
                    };
                    if !dc.is_invalid() {
                        self.draw(w, dc);
                        if msg == WM_PAINT {
                            unsafe {
                                ReleaseDC(Some(w), dc);
                            }
                        }
                    }
                }
                return Some(value);
            }
            WM_LBUTTONDOWN if self.drag.get() == 0 => {
                if let Some((node, _)) = self.hit(w, lp) {
                    unsafe {
                        SetCapture(w);
                    }
                    if unsafe { GetCapture() } == w {
                        self.drag.set(node);
                    }
                    return Some(LRESULT(0));
                }
            }
            WM_MOUSEMOVE if self.drag.get() != 0 => {
                let (to, after) = self.hit(w, lp).unwrap_or((0, false));
                get(w, TVM_SETINSERTMARK, after as usize, to);
                return Some(LRESULT(0));
            }
            WM_LBUTTONUP if self.drag.get() != 0 => {
                let from = self.drag.get();
                let dest = self.hit(w, lp);
                self.cancel(w);
                if let Some((to, after)) = dest {
                    self.move_to(w, from, to, after);
                }
                return Some(LRESULT(0));
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => self.cancel(w),
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize && self.drag.get() != 0 => {
                self.cancel(w);
                return Some(LRESULT(0));
            }
            WM_KEYDOWN
                if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
                    && (wp.0 == VK_UP.0 as usize || wp.0 == VK_DOWN.0 as usize) =>
            {
                let node = next(w, TVGN_CARET, 0);
                let down = wp.0 == VK_DOWN.0 as usize;
                let pins = self.rows.borrow().clone();
                if let Some(index) = pins.iter().position(|r| r.node == node) {
                    if let Some(other) = index
                        .checked_add_signed(if down { 1 } else { -1 })
                        .and_then(|i| pins.get(i))
                    {
                        self.move_to(w, node, other.node, down);
                    }
                    return Some(LRESULT(0));
                }
            }
            _ => {}
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quick_pin_ink_stays_square_at_fractional_scaling() {
        let surface = crate::gfx::Surface::new(64, 64).unwrap();
        for dpi in [96, 120, 144, 168, 192] {
            unsafe {
                let dc = surface.dc;
                let font = pin_font(dpi);
                assert!(!font.is_invalid());
                let old = SelectObject(dc, font.into());
                FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: 64,
                        bottom: 64,
                    },
                    HBRUSH(GetStockObject(WHITE_BRUSH).0),
                );
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x858585));
                draw_pin(dc, 32, 32, dpi);
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                let _ = GdiFlush();
                let (mut left, mut top, mut right, mut bottom) = (64, 64, 0, 0);
                for y in 0..64 {
                    for x in 0..64 {
                        if GetPixel(dc, x, y).0 & 255 < 230 {
                            left = left.min(x);
                            right = right.max(x);
                            top = top.min(y);
                            bottom = bottom.max(y);
                        }
                    }
                }
                assert!(
                    right - left >= scale(7, dpi) && (right - left).abs_diff(bottom - top) <= 1,
                    "dpi={dpi}, ink=({left},{top})..({right},{bottom})"
                );
            }
        }
    }
    #[test]
    fn real_paths_disambiguate_translated_and_duplicate_names() {
        let pins = vec![
            ("software".into(), r"c:\software".into()),
            ("software".into(), r"d:\software".into()),
        ];
        assert_eq!(match_key(&pins, "software", None), None);
        assert_eq!(
            match_key(&pins, "软件", Some(r"d:\software")),
            Some(r"d:\software".into())
        );
        assert_eq!(match_key(&pins, "software", Some(r"e:\software")), None);
        assert_eq!(
            match_key(&pins[..1], "software", None),
            Some(r"c:\software".into())
        );
    }
    #[test]
    fn pinned_rows_keep_frequent_entries_in_place() {
        let mut rows = vec![
            Row {
                node: 1,
                param: 1,
                key: Some("a".into()),
            },
            Row {
                node: 2,
                param: 2,
                key: None,
            },
            Row {
                node: 3,
                param: 3,
                key: Some("b".into()),
            },
        ];
        order(&mut rows, &["b".into(), "a".into()]);
        assert_eq!(rows.iter().map(|r| r.node).collect::<Vec<_>>(), [3, 2, 1]);
        let mut keys = vec!["a".into(), "b".into(), "c".into()];
        assert!(reorder(&mut keys, 0, 2, true));
        assert_eq!(keys, ["b", "c", "a"]);
        assert!(reorder(&mut keys, 2, 0, false));
        assert_eq!(keys, ["a", "b", "c"]);
    }
    #[test]
    #[ignore = "Read only Quick access metadata. No paths or labels are logged."]
    fn native_pin_property_count() {
        println!("confirmed pins={}", pinned().unwrap().len());
    }
}

#[cfg(test)]
#[test]
#[ignore = "Read-only Shell pins, isolated local ordering on hidden namespace control; no changes to Quick access"]
fn native_visible_pin_roles_and_local_order() -> anyhow::Result<()> {
    use anyhow::Context;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
    unsafe {
        OleInitialize(None)?;
    }
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                OleUninitialize();
            }
        }
    }
    let _com = Com;
    let out =
        PathBuf::from(std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").unwrap()).join("pin-profile");
    std::fs::create_dir_all(&out)?;
    let win = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            windows::core::w!("STATIC"),
            windows::core::w!("Pins"),
            WS_POPUP,
            -29000,
            -29000,
            370,
            930,
            None,
            None,
            None,
            None,
        )?
    };
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    let _owned = Window(win);
    let host = unsafe {
        NamespaceTreeHost::create_for_location(
            win,
            RECT {
                left: 0,
                top: 0,
                right: 350,
                bottom: 900,
            },
            &ShellLocation::ThisPc,
        )?
    };
    host.enable_quick_order(&out.join("test-session.json"));
    let view = host.pending_sync.native_tree.get();
    let pins = &host.pending_sync.pins;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !pins.records.borrow().is_empty()
            && pins.rows.borrow().len() == pins.records.borrow().len()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let rows = pins.rows.borrow().clone();
    let expected = pins.records.borrow().len();
    println!("pinned metadata={expected} visible={}", rows.len());
    anyhow::ensure!(
        expected >= 2 && rows.len() == expected,
        "native pinned row count mismatch"
    );
    let before = rows[0].node;
    // Verify the actual post-paint marker, not just its backing metadata.
    let surface = crate::gfx::Surface::new(370, 930).context("pin canvas")?;
    let mut client = RECT::default();
    unsafe {
        GetClientRect(view, &mut client)?;
        get(
            view,
            WM_PRINTCLIENT,
            surface.dc.0 as usize,
            (PRF_CLIENT | PRF_ERASEBKGND) as isize,
        );
        let _ = GdiFlush();
    }
    let dpi = unsafe { GetDpiForWindow(view) };
    let x = client.right - scale(14, dpi);
    for row in &rows {
        let r = rect(view, row.node).context("missing pin row")?;
        if r.top < 0 || r.bottom > client.bottom {
            continue;
        }
        let y = (r.top + r.bottom) / 2;
        let ink = unsafe { GetPixel(surface.dc, x, y) }.0;
        anyhow::ensure!(
            matches!(ink, 0x858585 | 0xbfbfbf),
            "pin did not paint at right edge: {ink:#x}"
        );
    }
    let moving = rows[1].node;
    pins.move_to(view, moving, before, false);
    let (_, after) = read_rows(view, &pins.records.borrow(), Some(&host.tree)).unwrap();
    anyhow::ensure!(
        after.iter().find(|r| r.key.is_some()).map(|r| r.node) == Some(moving),
        "sort was not applied"
    );
    anyhow::ensure!(
        out.join("quick-access-order.json").is_file(),
        "order not saved"
    );
    let current = pinned()?;
    anyhow::ensure!(current == *pins.records.borrow(), "Windows pins changed");
    println!("native sorting OK, profile saved, Windows order unchanged");
    Ok(())
}
