//! The pin shelf occupies its own band above the active native view. The
//! Shell still owns the list, thumbnails, selection, sorting and drag/drop.
use super::paint::c;
use super::*;
use std::path::Path;
use zsdesk_core::i18n::text as tr;
use zsdesk_ui::{chrome::CommandId, menus};
use zsdesk_windows::{
    gfx::{Align, Canvas, RectF, TextStyle},
    shell::commands::Column,
};

const FIELDS: [Column; 5] = [
    Column::Name,
    Column::Modified,
    Column::Type,
    Column::Size,
    Column::Created,
];
const LABELS: [&str; 5] = ["名称", "修改日期", "类型", "文件大小", "创建日期"];
fn media_field(index: usize) -> Option<media_sort::Field> {
    media_sort::Field::ALL.get(index.checked_sub(FIELDS.len())?).copied()
}
fn sort_label(index: usize) -> &'static str {
    tr(media_field(index).map_or_else(|| LABELS[index], |field| field.label()))
}
const MORE: usize = usize::MAX;
#[derive(Default)]
pub(super) struct Organizer {
    pub bar: LayoutRect,
    pins: Vec<(usize, LayoutRect, String, PathBuf)>,
    buttons: Vec<(usize, LayoutRect)>,
    order: Option<(usize, bool)>,
}
fn same(a: &Path, b: &Path) -> bool {
    crate::explorer_forwarder::same_path(a, b)
}
fn label_tint(tint: COLORREF, dark: bool) -> COLORREF {
    let [r,g,b,_]=tint.0.to_le_bytes();
    let [r,g,b]=if dark { [r,g,b].map(|v|v+((255-u16::from(v))*2/5) as u8) }
    else { [r,g,b].map(|v|(u16::from(v)*3/4) as u8) };
    COLORREF(u32::from_le_bytes([r,g,b,0]))
}
fn rect(r: LayoutRect) -> RectF {
    RectF::new(r.x as f32, r.y as f32, r.width as f32, r.height as f32)
}
impl Organizer {
    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        self.buttons
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(i, _)| Hit::QuickSort(*i))
            .or_else(|| {
                self.pins
                    .iter()
                    .find(|(_, r, _, _)| r.contains(x, y))
                    .map(|(i, ..)| Hit::PinnedFolder(*i))
            })
    }
    pub fn pin_hint(&self, index: usize) -> (String, LayoutRect) {
        self.pins
            .iter()
            .find(|(i, ..)| *i == index)
            .map(|(_, r, _, path)| {
                (
                    if index == MORE {
                        tr("全部置顶文件夹").into()
                    } else {
                        path.to_string_lossy().into_owned()
                    },
                    *r,
                )
            })
            .unwrap_or_default()
    }
    pub fn sort_hint(&self, index: usize) -> (String, LayoutRect) {
        self.buttons
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, r)| {
                (
                    format!("{} · {}", sort_label(index), tr("再次点击反转顺序")),
                    *r,
                )
            })
            .unwrap_or_default()
    }
}
fn children(ui: &zsdesk_core::model::explorer::ExplorerUi, parent: &Path) -> Vec<(usize, PathBuf)> {
    ui.pinned_folders
        .iter()
        .enumerate()
        .filter(|(_, p)| p.parent().is_some_and(|v| same(v, parent)))
        .map(|(i, p)| (i, p.clone()))
        .collect()
}
impl WindowState {
    pub(super) fn layout_organizer(&mut self) {
        self.organizer.bar = LayoutRect::default();
        self.organizer.pins.clear();
        self.organizer.buttons.clear();
        if self.picker.is_some() {
            return;
        }
        let parent = self.current_location().as_path().map(Path::to_owned);
        let ui = &self.session.ui;
        let l = &self.layout;
        let row = l.command_row;
        let searching = matches!(self.current_location(), ShellLocation::Search {..});
        if ui.quick_sort_bar && !row.is_empty() && l.status.height > 0 && (parent.is_some() || searching) {
            let pane =
                |id: &CommandId| matches!(id, CommandId::PreviewPane | CommandId::DetailsPane);
            let y = row.y + (row.height - self.s(30)) / 2;
            let mut x = l
                .commands
                .iter()
                .filter(|(id, _)| !pane(id))
                .map(|(_, r)| r.right())
                .max()
                .unwrap_or(row.x)
                + self.s(12);
            let right = l
                .commands
                .iter()
                .filter(|(id, _)| pane(id))
                .map(|(_, r)| r.x)
                .min()
                .unwrap_or(row.right())
                - self.s(8);
            let mut order = if searching { vec![0, 1, 3] } else { vec![0, 1, 2, 3, 4] };
            if ui.media_resolution && !searching {
                order.splice(2..2, FIELDS.len()..FIELDS.len()+media_sort::Field::ALL.len());
            }
            if row.height <= self.s(50) {
                for i in order {
                    let label = sort_label(i);
                    let width = self.s(if label.is_ascii() {
                        (label.len() as i32 * 8 + 29).max(60)
                    } else {
                        label.chars().count() as i32 * 14 + 28
                    });
                    if x + width > right {
                        break;
                    }
                    let r = LayoutRect::new(x, y, width, self.s(30));
                    self.organizer.buttons.push((i, r));
                    x += width + self.s(2);
                }
            }
        }
        let Some(parent) = parent else {
            return;
        };
        if !ui.folder_pin_bar {
            return;
        }
        let area = self.layout.browser;
        let h = self.s(34);
        if area.height < h + self.s(72) || area.width < self.s(80) {
            return;
        }
        let folders = children(ui, &parent);
        if folders.is_empty() {
            return;
        }
        self.organizer.bar = LayoutRect::new(area.x, area.y, area.width, h);
        self.layout.browser.y += h;
        self.layout.browser.height -= h;
        let mut x = area.x + self.s(6);
        let end = area.right() - self.s(6);
        for (n, (index, path)) in folders.iter().enumerate() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let reserve = if n + 1 < folders.len() { self.s(40) } else { 0 };
            let width = self
                .s((name
                    .chars()
                    .map(|c| if c.is_ascii() { 8 } else { 14 })
                    .sum::<i32>()
                    + 39)
                    .clamp(70, 210))
                .min(end - x - reserve);
            if width < self.s(64) {
                self.organizer.pins.push((
                    MORE,
                    LayoutRect::new(
                        x,
                        area.y + self.s(3),
                        (end - x).min(self.s(38)),
                        h - self.s(6),
                    ),
                    "…".into(),
                    PathBuf::new(),
                ));
                break;
            }
            self.organizer.pins.push((
                *index,
                LayoutRect::new(x, area.y + self.s(3), width, h - self.s(6)),
                name,
                path.clone(),
            ));
            x += width + self.s(4);
        }
    }
    pub(super) fn paint_pins(&self, cv: &Canvas) {
        let bar = self.organizer.bar;
        if bar.is_empty() {
            return;
        }
        let p = &self.palette;
        cv.fill(rect(bar), c(p.layer));
        cv.line(
            bar.x as f32,
            bar.bottom() as f32 - 0.5,
            bar.right() as f32,
            bar.bottom() as f32 - 0.5,
            c(p.divider),
            1.,
        );
        for (id, r, name, path) in &self.organizer.pins {
            let rr = rect(*r);
            cv.round(
                rr,
                self.sf(5.),
                c(if self.hover == Hit::PinnedFolder(*id) {
                    p.pressed
                } else {
                    p.hover
                }),
            );
            if *id == MORE {
                cv.text(name, rr, &self.ui_style().align(Align::Center), c(p.text));
                continue;
            }
            let ui = &self.session.ui;
            let tint = ui
                .file_colors
                .get(path)
                .filter(|_| ui.folder_color_marks && !ui.hide_file_colors)
                .and_then(|v| file_colors::color(*v))
                .map(|(_, rgb)| zsdesk_windows::gfx::Color::rgba8(rgb[0], rgb[1], rgb[2], 255))
                .unwrap_or(c(p.accent));
            cv.glyph(
                "\u{e718}",
                RectF::new(rr.x + self.sf(8.), rr.y, self.sf(15.), rr.h),
                self.sf(12.),
                tint,
            );
            cv.text(
                name,
                RectF::new(
                    rr.x + self.sf(27.),
                    rr.y,
                    (rr.w - self.sf(33.)).max(1.),
                    rr.h,
                ),
                &self.ui_style(),
                c(p.text),
            );
        }
    }
    pub(super) fn pin_click(&mut self, id: usize, right: bool) {
        let path = if id == MORE {
            let Some(parent) = self.current_location().as_path() else {
                return;
            };
            let options = children(&self.session.ui, parent);
            let items = options
                .iter()
                .map(|(i, path)| {
                    menus::item(
                        &path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .replace('&', "&&"),
                        &i.to_string(),
                    )
                })
                .collect();
            let Some(choice) = input::popup(
                self.hwnd,
                &menus::menu(items),
                Some(self.organizer.pin_hint(id).1),
            ) else {
                return;
            };
            let Some((_, path)) = options.into_iter().find(|(i, _)| i.to_string() == choice) else {
                return;
            };
            path
        } else {
            let Some((_, _, _, path)) = self.organizer.pins.iter().find(|(i, ..)| *i == id) else {
                return;
            };
            path.clone()
        };
        if right {
            let entries = vec![menus::item(tr("取消置顶文件夹"), "unpin"),
                menus::item(tr("设置颜色标签…"), "color")];
            if let Some(choice) = input::popup(self.hwnd, &menus::menu(entries), None) {
                self.mark_folder(path, choice == "unpin");
            }
        } else if self.pending.is_none() {
            unsafe {
                self.open_folder(ShellLocation::Path(path), FolderSource::Files);
            }
        }
    }
    pub(super) fn mark_folder(&mut self, path: PathBuf, pin: bool) {
        if self.picker.is_some() || !path.is_absolute() || path.file_name().is_none() {
            return;
        }
        let choice = if pin {
            None
        } else {
            let mut items = (0..6u8)
                .filter_map(|id| {
                    file_colors::color(id).map(|(label, _)| {
                        menus::entry(
                            tr(label),
                            &id.to_string(),
                            true,
                            self.session.ui.file_colors.iter().any(|(p,c)|same(p,&path) && *c==id),
                        )
                    })
                })
                .collect::<Vec<_>>();
            items.push(menus::MenuItemSpec::Separator);
            items.push(menus::item(tr("移除颜色标签"), "clear"));
            let Some(action) = input::popup(self.hwnd, &menus::menu(items), None) else {
                return;
            };
            action.parse::<u8>().ok().filter(|id| *id < 6)
        };
        self.apply_folder_mark(path,pin,choice);
    }
    pub(super) fn apply_folder_mark(&mut self,path:PathBuf,pin:bool,choice:Option<u8>){
        if self.picker.is_some() || !path.is_absolute() || path.file_name().is_none()
            || choice.is_some_and(|i|file_colors::color(i).is_none()){return;}
        let result = storage::update_shared_ui(&self.config_path, |ui| {
            if pin {
                if let Some(i) = ui.pinned_folders.iter().position(|p| same(p, &path)) {
                    ui.pinned_folders.remove(i);
                } else if ui.pinned_folders.len() < 1024 {
                    ui.pinned_folders.push(path.clone());
                    ui.folder_pin_bar=true;
                } else {
                    return None;
                }
            } else if let Some(index) = choice {
                if !ui.file_colors.keys().any(|p|same(p,&path)) && ui.file_colors.len() >= 8192 {
                    return None;
                }
                ui.file_colors.retain(|p,_|!same(p,&path));
                ui.file_colors.insert(path.clone(), index);
                ui.folder_color_marks=true;
                ui.hide_file_colors = false;
            } else {
                ui.file_colors.retain(|p,_|!same(p,&path));
            }
            Some(ui.clone())
        });
        match result {
            Ok(Some(ui)) => {
                self.sync_tree_input(&ui);
                self.refresh_color();
                self.publish_input_preferences();
            }
            Ok(None) => self.show_message(tr("标记数量已达到上限").into()),
            Err(e) => self.show_message(e.to_string()),
        }
    }
    pub(super) fn paint_sort_buttons(&self, cv: &Canvas) {
        for &(i, r) in &self.organizer.buttons {
            let selected = self.organizer.order.filter(|(id, _)| *id == i);
            let p = &self.palette;
            let rr = rect(r);
            if selected.is_some() || self.hover == Hit::QuickSort(i) {
                cv.round(
                    rr,
                    self.sf(5.),
                    c(if selected.is_some() {
                        p.pressed
                    } else {
                        p.hover
                    }),
                );
            }
            let mut title = sort_label(i).to_owned();
            if let Some((_, ascending)) = selected {
                title.push_str(if ascending { " ↑" } else { " ↓" });
            }
            cv.text(
                &title,
                rr,
                &TextStyle::ui(self.sf(13.)).align(Align::Center),
                c(p.text),
            );
        }
    }
    pub(super) fn refresh_sort_buttons(&mut self) {
        self.media.sync_order(self.browser.as_ref());
        if !self.session.ui.quick_sort_bar {
            return;
        }
        let order = self.media.order().map(|(field, asc)| (FIELDS.len() + field as usize, asc)).or_else(|| {
            self.browser
                .as_ref()?
                .sort()
                .and_then(|(col, asc)| FIELDS.iter().position(|v| *v == col).map(|i| (i, asc)))
        });
        if order != self.organizer.order {
            self.organizer.order = order;
            self.invalidate_rect(self.layout.command_row);
        }
    }
    pub(super) fn quick_sort(&mut self, index: usize) {
        if self.pending.is_some()
            || self.picker.is_some()
            || (self.current_location().as_path().is_none()
                && !(matches!(self.current_location(), ShellLocation::Search {..}) && matches!(index,0|1|3)))
        {
            return;
        }
        self.refresh_sort_buttons();
        let asc = self
            .organizer
            .order
            .filter(|(i, _)| *i == index)
            .map_or(!matches!(index, 1 | 3 | 4), |(_, a)| !a);
        if let Some(field) = media_field(index) {
            self.sort_media(field, asc);
        } else if let Some(&column) = FIELDS.get(index) {
            self.media.cancel();
            self.shell_result(self.browser.as_ref().map(|b| b.set_sort(column, asc)));
            self.sync_search_sort();
            self.refresh_sort_buttons();
        }
    }
    pub(super) fn sync_organizer(&mut self) {
        if !self.session.ui.media_resolution {
            self.media.cancel();
            self.other_pane.media.cancel();
        }
        if !self.background_pane {
            self.refresh_sort_buttons();
        }
        if self.picker.is_some() {
            return;
        }
        let ui = &self.session.ui;
        if ui.folder_color_marks || ui.thumbnail_folder_sizes {
            if let Some(browser) = self.browser.as_ref() {
                install_colors(
                    browser,
                    self.current_location(),
                    ui,
                    self.folder_sizes.captions.clone(),
                );
            }
            if let (Some(browser), Some(tab)) = (
                self.other_pane.browser.as_ref(),
                self.session
                    .secondary_pane
                    .tabs
                    .get(self.session.secondary_pane.active_tab),
            ) {
                install_colors(
                    browser,
                    tab.current(),
                    ui,
                    self.other_pane.folder_sizes.captions.clone(),
                );
            }
        }
    }
}

// Tint the native item label without replacing the Shell's renderer or icons.
const COLOR_HOOK: usize = 0x5a53_434c;
struct Marks {
    list: HWND,
    dark: bool,
    view: windows::Win32::UI::Shell::IFolderView2,
    colors: HashMap<String, u8>,
    reading: std::cell::Cell<bool>,
    active: Cell<Option<(usize, COLORREF, bool)>>,
    icon_buffer: RefCell<Option<Surface>>,
    captions: Rc<thumbnail_sizes::Captions>,
    caption: RefCell<Option<(usize, Rc<[u16]>)>>,
}
fn install_colors(
    browser: &ExplorerBrowserHost,
    location: &ShellLocation,
    ui: &zsdesk_core::model::explorer::ExplorerUi,
    captions: Rc<thumbnail_sizes::Captions>,
) {
    use windows::core::Interface;
    let Some(list) = browser.view_window().and_then(size_units::find_list) else {
        return;
    };
    let Ok(parent) = (unsafe { GetParent(list) }) else {
        return;
    };
    let mut old = 0;
    if unsafe {
        windows::Win32::UI::Shell::GetWindowSubclass(
            parent,
            Some(mark_proc),
            COLOR_HOOK,
            Some(&mut old),
        )
    }
    .as_bool()
        && old != 0
    {
        if !unsafe { RemoveWindowSubclass(parent, Some(mark_proc), COLOR_HOOK) }.as_bool() {
            return;
        }
        unsafe {
            drop(Box::from_raw(old as *mut Rc<Marks>));
        }
    }
    let _ = unsafe { InvalidateRect(Some(list), None, false) };
    let Some(dir) = location.as_path() else {
        return;
    };
    if theme::high_contrast() {
        return;
    }
    let colors: HashMap<_, _> = if !ui.folder_color_marks || ui.hide_file_colors {
        HashMap::new()
    } else {
        ui.file_colors
            .iter()
            .filter(|(p, _)| p.parent().is_some_and(|v| same(v, dir)))
            .map(|(p, i)| (p.to_string_lossy().to_lowercase(), *i))
            .collect()
    };
    if colors.is_empty() && !ui.thumbnail_folder_sizes {
        return;
    }
    let Ok(view) = unsafe { browser.current_view() }.and_then(|v| v.cast()) else {
        return;
    };
    let data = Box::into_raw(Box::new(Rc::new(Marks {
        list,
        dark: zsdesk_windows::theme::menus_dark(),
        view,
        colors,
        captions,
        caption: RefCell::new(None),
        reading: std::cell::Cell::new(false),
        active: Cell::new(None),
        icon_buffer: RefCell::new(None),
    })));
    if !unsafe { SetWindowSubclass(parent, Some(mark_proc), COLOR_HOOK, data as usize) }.as_bool() {
        unsafe {
            drop(Box::from_raw(data));
        }
    }
}
// Recolor only the yellow pixels of a normal small Shell folder icon.
// Preserve its shading, selection background, overlays and original image
// list. Custom icons, thumbnails and files retain their native appearance.
fn tint_folder(marks:&Marks,dc:HDC,rect:RECT,tint:COLORREF)->bool{
    use windows::Win32::Graphics::Gdi::{GetClipBox,GdiFlush};
    let (w,h)=(rect.right-rect.left,rect.bottom-rect.top);
    if !(12..=64).contains(&w) || !(12..=120).contains(&h){return false;}
    let mut clip=RECT::default();
    unsafe{let _=GetClipBox(dc,&mut clip);}
    if clip.left>rect.left || clip.top>rect.top || clip.right<rect.right || clip.bottom<rect.bottom{return false;}
    let Ok(mut buffer)=marks.icon_buffer.try_borrow_mut() else{return false;};
    let Some(surface)=Surface::ensure(&mut buffer,w,h) else{return false;};
    if unsafe{BitBlt(surface.dc,0,0,w,h,Some(dc),rect.left,rect.top,SRCCOPY)}.is_err(){return false;}
    unsafe{let _=GdiFlush();}
    let bytes=unsafe{std::slice::from_raw_parts_mut(surface.bits,(w*h*4)as usize)};
    let [red,green,blue,_]=tint.0.to_le_bytes();
    let mut changed=0;
    for p in bytes.chunks_exact_mut(4){
        let (r,g,b)=(p[2],p[1],p[0]);
        if r>=160 && g>=93 && g<=r && r.saturating_sub(b)>50 && g.saturating_sub(b)>32{
            let shade=|v:u8|->u8{
                let light=(i32::from(g)-181).clamp(-80,72);
                if light>=0 {(i32::from(v)+(255-i32::from(v))*light/135)as u8}
                else {(i32::from(v)*(225+light)/225)as u8}
            };
            p[..3].copy_from_slice(&[shade(blue),shade(green),shade(red)]);
            changed+=1;
        }
    }
    if changed<w*w/5{return false;}
    unsafe{BitBlt(dc,rect.left,rect.top,w,h,Some(surface.dc),0,0,SRCCOPY)}.is_ok()
}

fn swatch(marks:&Marks, dc: HDC, index: usize, tint: COLORREF,folder:bool) {
    let list=marks.list;
    use windows::Win32::Graphics::Gdi::{
        Ellipse, GetStockObject, RestoreDC, SaveDC, SelectObject, SetDCBrushColor, DC_BRUSH,
        NULL_PEN,
    };
    let mut bounds = RECT {
        left: LVIR_ICON as i32,
        ..Default::default()
    };
    if unsafe {
        SendMessageW(
            list,
            LVM_GETITEMRECT,
            Some(WPARAM(index)),
            Some(LPARAM((&mut bounds as *mut RECT) as isize)),
        )
    }
    .0 == 0
    {
        return;
    }
    let diameter = ((unsafe { GetDpiForWindow(list) } as i32 * 9 + 48) / 96).clamp(7, 24);
    if folder && matches!(unsafe{SendMessageW(list,LVM_GETVIEW,None,None)}.0 as u32,
        LV_VIEW_DETAILS | LV_VIEW_SMALLICON | LV_VIEW_LIST) && tint_folder(marks,dc,bounds,tint) {
        return;
    }
    if bounds.right - bounds.left < diameter || bounds.bottom - bounds.top < diameter {
        return;
    }
    let right = bounds.right;
    let bottom = bounds.bottom;
    unsafe {
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, COLORREF(0xffffff));
        let _ = Ellipse(
            dc,
            right - diameter - 1,
            bottom - diameter - 1,
            right + 1,
            bottom + 1,
        );
        SetDCBrushColor(dc, tint);
        let _ = Ellipse(dc, right - diameter, bottom - diameter, right, bottom);
        let _ = RestoreDC(dc, saved);
    }
}
unsafe extern "system" fn mark_proc(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    use windows::Win32::UI::Shell::{IShellItem, SIGDN_FILESYSPATH};
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(h, Some(mark_proc), id);
            drop(Box::from_raw(data as *mut Rc<Marks>));
        }
        return unsafe { DefSubclassProc(h, msg, wp, lp) };
    }
    if msg != WM_NOTIFY || lp.0 == 0 {
        return unsafe { DefSubclassProc(h, msg, wp, lp) };
    }
    let header = unsafe { &*(lp.0 as *const NMHDR) };
    let marks = unsafe { &*(data as *const Rc<Marks>) };
    if header.hwndFrom != marks.list || header.code != NM_CUSTOMDRAW {
        return unsafe { DefSubclassProc(h, msg, wp, lp) };
    }
    let marks = marks.clone();
    let result = unsafe { DefSubclassProc(h, msg, wp, lp) };
    let draw = lp.0 as *mut NMLVCUSTOMDRAW;
    let stage = unsafe { (*draw).nmcd.dwDrawStage };
    if stage == CDDS_PREPAINT {
        return LRESULT(result.0 | CDRF_NOTIFYITEMDRAW as isize);
    }
    let index = unsafe { (*draw).nmcd.dwItemSpec };
    let selected = unsafe { (*draw).nmcd.uItemState.0 } & CDIS_SELECTED.0 != 0;
    if stage == CDDS_ITEMPOSTPAINT {
        let caption = marks.caption.borrow_mut().take();
        if let Some((_, text)) = caption.filter(|(i, _)| *i == index) {
            marks
                .captions
                .draw(marks.list, unsafe { (*draw).nmcd.hdc }, index, &text);
        }
        if let Some((_, tint,folder)) = marks.active.take().filter(|(row, ..)| *row == index) {
            swatch(&marks, unsafe { (*draw).nmcd.hdc }, index, tint,folder);
        }
        return result;
    }
    if !selected
        && stage.0 == (CDDS_ITEMPREPAINT.0 | CDDS_SUBITEM.0)
        && unsafe { (*draw).iSubItem } == 0
    {
        if let Some((_, tint,_)) = marks.active.get().filter(|(row, ..)| *row == index) {
            let tint=label_tint(tint,marks.dark);
            unsafe {
                (*draw).clrText = tint;
                SetTextColor((*draw).nmcd.hdc, tint);
            }
            return LRESULT(result.0 | CDRF_NEWFONT as isize);
        }
    }
    if stage == CDDS_ITEMPREPAINT {
        if marks.colors.is_empty() && !marks.captions.has_values() {
            return result;
        }
        if marks.reading.replace(true) {
            return result;
        }
        struct Reset<'a>(&'a std::cell::Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reset = Reset(&marks.reading);
        marks.active.set(None);
        marks.caption.borrow_mut().take();
        if let Ok(item) = unsafe { marks.view.GetItem::<IShellItem>(index as i32) } {
            if let Ok(value) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) } {
                let path = unsafe { value.to_string() }
                    .unwrap_or_default()
                    .to_lowercase();
                unsafe {
                    windows::Win32::System::Com::CoTaskMemFree(Some(value.0.cast()));
                }
                let caption = marks.captions.get(&path);
                let has_caption = caption.is_some();
                *marks.caption.borrow_mut() = caption.map(|text| (index, text));
                if let Some((_, [r, g, b])) =
                    marks.colors.get(&path).and_then(|v| file_colors::color(*v))
                {
                    let tint = COLORREF(u32::from_le_bytes([r, g, b, 0]));
                    use windows::Win32::System::SystemServices::{SFGAO_FOLDER,SFGAO_STREAM,SFGAO_LINK};
                    let folder=unsafe{item.GetAttributes(SFGAO_FOLDER|SFGAO_STREAM|SFGAO_LINK)}
                        .is_ok_and(|v|v.contains(SFGAO_FOLDER)&&v.0&(SFGAO_STREAM|SFGAO_LINK).0==0);
                    marks.active.set(Some((index, tint,folder)));
                    // Preserve the native selection text and draw just the badge.
                    if selected {
                        return LRESULT(result.0 | CDRF_NOTIFYPOSTPAINT as isize);
                    }
                    let tint=label_tint(tint,marks.dark);
                    unsafe {
                        (*draw).clrText = tint;
                        SetTextColor((*draw).nmcd.hdc, tint);
                    }
                    return LRESULT(
                        result.0
                            | (CDRF_NEWFONT | CDRF_NOTIFYPOSTPAINT | CDRF_NOTIFYSUBITEMDRAW)
                                as isize,
                    );
                }
                if has_caption {
                    return LRESULT(result.0 | CDRF_NOTIFYPOSTPAINT as isize);
                }
            }
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shelf_filters_by_exact_parent_and_preserves_user_order() {
        let mut ui = zsdesk_core::model::explorer::ExplorerUi::default();
        ui.pinned_folders = vec![
            r"C:\Art\B".into(),
            r"C:\Art2\C".into(),
            r"C:\Art\A".into(),
            r"C:\Art\A\Z".into(),
        ];
        assert_eq!(
            children(&ui, Path::new(r"c:\ART"))
                .iter()
                .map(|p| p.0)
                .collect::<Vec<_>>(),
            [0, 2]
        );
    }
}
