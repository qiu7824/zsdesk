//! The Shell continues to own every native menu item. Reorder only the
//! presentation and retain the original position for callbacks and dispatch.
use super::*;
use crate::shell::menu::{QuickMenuCommand as Entry, EXPOSED_NEW_FOLDER};

pub(super) const CUSTOM: u32 = 0x1_0000;

pub(in super::super) fn custom_slot(id: u32, options: &ContextMenuOptions) -> Option<u32> {
    let slot = id.checked_sub(CUSTOM)?;
    (options.drawn
        && !options.quick_first
        && slot < 512
        && options
            .quick_layout
            .as_ref()?
            .iter()
            .any(|e| matches!(e,Entry::Custom{slot:s,..}|Entry::OpenWith{slot:s,..} if *s==slot)))
    .then_some(slot)
}

impl Item {
    pub(super) fn synthetic(&self) -> bool {
        self.position == u32::MAX
    }

    fn local(command: Option<(u32, &str)>) -> Self {
        let (id, text) = command.unwrap_or_default();
        Self {
            position: u32::MAX,
            id,
            raw_label: text.into(),
            label: text.into(),
            mnemonic: None,
            accelerator: String::new(),
            kind: if command.is_some() {
                RowKind::Item
            } else {
                RowKind::Separator
            },
            enabled: command.is_some(),
            checked: false,
            radio: false,
            default: false,
            submenu: HMENU::default(),
            item_data: 0,
            owner_draw: false,
            bitmap: HBITMAP::default(),
            measured: None,
            wic: None,
            image: None,
            action: None,
            verb: command.map(|_| "zsdesk.custom".into()),
            hidden: false,
            variants: false,
        }
    }

    fn layout_key(&self) -> &str {
        if self.id == EXPOSED_NEW_FOLDER {
            return "new-folder";
        }
        match self.verb.as_deref().unwrap_or("") {
            "unpinfromhome" => "pintohome",
            "unpinfromstart" | "unpinfromstartscreen" => "pintostartscreen",
            "taskbarunpin" | "unpinfromtaskbar" => "taskbarpin",
            key => key,
        }
    }
}

pub(super) fn add_open_with(provider: &Provider, menu: HMENU, items: &mut Vec<Item>) {
    let Some(layout) = provider
        .options
        .quick_layout
        .as_ref()
        .filter(|_| !provider.options.quick_first)
    else {
        return;
    };
    if !layout.iter().any(|e| matches!(e, Entry::OpenWith { .. })) {
        return;
    }
    let root = provider.root;
    let is_open_with = (0..unsafe { GetMenuItemCount(Some(root)) }.max(0)).any(|pos| {
        (unsafe { GetSubMenu(root, pos) }) == menu
            && read_raw(root, pos as u32).is_ok_and(|(row, _)| {
                super::super::canonical_verb(&provider.context, row.wID)
                    .is_some_and(|v| v.eq_ignore_ascii_case("openas"))
            })
    });
    if !is_open_with {
        return;
    }
    let mut apps = Vec::new();
    for entry in layout.iter().take(512) {
        if let Entry::OpenWith { slot, label } = entry {
            if *slot < 512 && !label.trim().is_empty() {
                apps.push(Item::local(Some((CUSTOM + slot, label))));
            }
        }
    }
    if apps.is_empty() {
        return;
    }
    let at = items
        .iter()
        .position(|i| {
            i.id == super::super::SHELL_FIRST + 32
                || matches!(
                    i.label.trim_end_matches(['…', '.']).to_lowercase().as_str(),
                    "选择其他应用" | "choose another app"
                )
        })
        .unwrap_or(items.len());
    apps.push(Item::local(None));
    items.splice(at..at, apps);
}

fn section(key: &str) -> usize {
    match key {
        "cut" | "copy" | "rename" | "windows.modernshare" | "delete" => 0,
        "open" | "openas" | "runas" | "opencontaining" | "opennewtab" | "opennewwindow"
        | "view" | "arrange" | "groupby" => 1,
        "refresh" | "paste" | "extract" | "rotate90" | "rotate270" | "setdesktopwallpaper" => 2,
        "pintohome" | "pintohomefile" | "pintostartscreen" | "taskbarpin" | "sharewith"
        | "compressto" | "new-folder" | "newfolder" => 3,
        "properties" | "copyaspath" | "display" | "personalize" => 4,
        "zsdesk.more" => 6,
        _ => 5,
    }
}

fn append_group(out: &mut Vec<Item>, group: Vec<Item>) {
    if group.iter().any(|i| !i.hidden && i.kind == RowKind::Item) && !out.is_empty() {
        out.push(Item::local(None));
    }
    out.extend(group);
}

pub(super) fn arrange(items: &mut Vec<Item>, options: &ContextMenuOptions) {
    if !items.iter().any(Item::more_page) {
        return;
    }
    let mut rest = Vec::new();
    let mut more = Vec::new();
    let mut skipped = Vec::new();
    for mut item in items.drain(..) {
        if item.kind == RowKind::Separator || item.hidden {
            item.hidden = true;
            skipped.push(item);
        } else if item.more_page() {
            more.push(item);
        } else {
            if let Some(verb) = &mut item.verb {
                verb.make_ascii_lowercase();
            }
            if !item.owner_draw && item.accelerator.is_empty() {
                item.accelerator = match item.layout_key() {
                    "cut" => "Ctrl+X",
                    "copy" => "Ctrl+C",
                    "rename" => "F2",
                    "delete" => "Del",
                    "refresh" => "F5",
                    "new-folder" => "Ctrl+Shift+N",
                    _ => "",
                }
                .into();
            }
            rest.push(item);
        }
    }
    let layout = options
        .quick_layout
        .as_deref()
        .filter(|_| !options.quick_first);
    if let Some(layout) = layout {
        let mut extensions = None;
        for entry in layout.iter().take(512) {
            match entry {
                Entry::Builtin(key) if key == "@separator" => items.push(Item::local(None)),
                Entry::Builtin(key) if key == "@extensions" => {
                    extensions = Some((items.len(), true))
                }
                Entry::Hidden(key) if key == "@extensions" => {
                    extensions = Some((items.len(), false))
                }
                Entry::Custom { slot, label } if *slot < 512 && !label.trim().is_empty() => {
                    items.push(Item::local(Some((CUSTOM + slot, label))));
                }
                Entry::Builtin(key) | Entry::Hidden(key) => {
                    let body = key.starts_with("@row:");
                    let key = key.strip_prefix("@row:").unwrap_or(key);
                    let key = key.strip_prefix("@shell:").unwrap_or(key);
                    if let Some(at) = rest.iter().position(|item| item.layout_key() == key) {
                        let mut item = rest.remove(at);
                        if body {
                            item.action = None;
                        }
                        item.hidden = matches!(entry, Entry::Hidden(_));
                        items.push(item);
                    }
                }
                _ => {}
            }
        }
        if let Some((at, visible)) = extensions {
            let mut ext = Vec::new();
            let mut other = Vec::new();
            for mut item in rest {
                if section(item.layout_key()) == 5 && item.id < super::super::APP_FIRST {
                    item.hidden = !visible;
                    ext.push(item);
                } else {
                    other.push(item);
                }
            }
            items.splice(at..at, ext);
            rest = other;
        }
        // Keep unrecognized and provider-owned entries reachable.
        append_group(items, rest);
    } else {
        let mut groups: [Vec<Item>; 6] = Default::default();
        for item in rest {
            groups[section(item.layout_key()).min(5)].push(item);
        }
        for group in groups {
            append_group(items, group);
        }
    }
    append_group(items, more);
    items.extend(skipped);
}

/// The editor reuses the popup layout and its exact hit rectangles. It
/// never activates Shell extensions or commands while previewing a layout.
pub fn paint_menu_preview(
    dc: HDC,
    area: RECT,
    dpi: u32,
    dark: bool,
    rows: &[(String, String, bool)],
    selected: Option<usize>,
    hide_shortcuts: bool,
) -> Result<Vec<(usize, RECT)>> {
    let gfx = graphics()?;
    let metrics = Metrics::new(dpi);
    let shadow = metrics.px(geometry::SHADOW_DIP) as i32;
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    if width <= 2 * shadow || height <= 2 * shadow || width > 4096 || height > 4096 {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut highlight = None;
    for (index, (id, label, hidden)) in rows.iter().enumerate().take(512) {
        if *hidden || id == "@openwith" {
            continue;
        }
        if id == "@separator" {
            let mut separator = Item::local(None);
            separator.id = index as u32;
            items.push(separator);
            continue;
        }
        let key = id.strip_prefix("@row:").unwrap_or(id);
        let mut item = Item::local(Some((index as u32, label)));
        item.verb = Some(key.into());
        if key == id {
            item.action = Action::from_verb(key);
        }
        item.accelerator = match key {
            "open" => "Enter",
            "properties" => "Alt+Enter",
            "copyaspath" => "Ctrl+Shift+C",
            "paste" => "Ctrl+V",
            "new-folder" => "Ctrl+Shift+N",
            "refresh" => "F5",
            "cut" => "Ctrl+X",
            "copy" => "Ctrl+C",
            "rename" => "F2",
            "delete" => "Del",
            _ => "",
        }
        .into();
        if hide_shortcuts {
            item.accelerator.clear();
        }
        item.variants = matches!(
            key,
            "openas"
                | "sharewith"
                | "compressto"
                | "view"
                | "arrange"
                | "groupby"
                | "newfolder"
                | "@extensions"
        );
        if Some(index) == selected {
            highlight = Some(items.len());
        }
        items.push(item);
    }
    let editable = items.len();
    items.push(Item::local(None));
    let mut more = Item::local(Some((0, zsdesk_core::i18n::text("显示更多选项"))));
    more.verb = Some("zsdesk.more".into());
    items.push(more);
    let (mut layout, mut toolbar, accelerator_width) =
        measure_items(&items, &gfx, metrics, false, SHELL_ROOT_TEXT_LEFT_DIP);
    toolbar.sort_unstable();
    layout.width = (width - 2 * shadow) as f32;
    let h = (layout.content_height.ceil() as i32).min(height - 2 * shadow);
    let mut level = Level {
        menu: HMENU::default(),
        hwnd: HWND::default(),
        frame_id: 0,
        body: Bounds::new(0, 0, width - 2 * shadow, h),
        metrics,
        layout,
        items,
        toolbar,
        accelerator_width,
        text_left_dip: SHELL_ROOT_TEXT_LEFT_DIP,
        keyboard_focus: false,
        variant_label: None,
        suspended: false,
        scroll: 0.,
        highlight,
        pressed: None,
        open_child: None,
        surface: None,
        initialized: false,
    };
    if let Some(row) = highlight {
        level.ensure_visible(row);
    }
    let surface = Surface::new(width, height).ok_or_else(Error::from_thread)?;
    let colors = palette(dark);
    gfx.draw(&surface, |cv| {
        cv.fill(
            RectF::new(0., 0., width as f32, height as f32),
            if dark {
                Color::rgba8(32, 32, 32, 255)
            } else {
                Color::rgba8(243, 243, 243, 255)
            },
        );
        paint(cv, &level, &colors);
    })?;
    unsafe {
        BitBlt(
            dc,
            area.left,
            area.top,
            width,
            height,
            Some(surface.dc),
            0,
            0,
            SRCCOPY,
        )
    }?;
    let mut hits = Vec::new();
    for i in 0..editable {
        let r = if let Some(slot) = level.toolbar.iter().position(|&row| row == i) {
            level.toolbar_rect(slot)
        } else {
            let row = &level.layout.rows[i];
            let y = (row.y - level.scroll).max(level.toolbar_height());
            let bottom = (row.y + row.h - level.scroll).min(h as f32);
            if bottom <= y {
                continue;
            }
            RectF::new(0., y, level.body.width() as f32, bottom - y)
        };
        hits.push((
            level.items[i].id as usize,
            RECT {
                left: shadow + r.x.round() as i32,
                top: shadow + r.y.round() as i32,
                right: shadow + r.right().round() as i32,
                bottom: shadow + r.bottom().round() as i32,
            },
        ));
    }
    Ok(hits)
}

#[cfg(test)]
#[path = "first_page_raster.rs"]
mod raster;
#[cfg(test)]
mod tests {
    use super::*;
    fn native(key: &str, id: u32) -> Item {
        let mut i = Item::local(Some((id, key)));
        i.position = id - 1;
        i.verb = Some(key.into());
        i.action = Action::from_verb(key);
        if key == "zsdesk.more" {
            i.submenu = HMENU(1usize as *mut _);
        }
        i
    }
    #[test]
    fn order_changes_only_the_presentation_and_never_rebinds_native_ids() {
        let mut rows = vec![
            native("cut", 1),
            native("copy", 2),
            native("delete", 3),
            native("open", 4),
            native("properties", 5),
            native("zsdesk.more", 6),
            native("rename", 7),
            native("extension", 8),
        ];
        let options = ContextMenuOptions {
            quick_layout: Some(vec![
                Entry::Builtin("copy".into()),
                Entry::Builtin("cut".into()),
                Entry::Builtin("@row:delete".into()),
                Entry::Hidden("open".into()),
                Entry::Builtin("@separator".into()),
                Entry::Custom {
                    slot: 3,
                    label: "Test".into(),
                },
                Entry::Builtin("@extensions".into()),
                Entry::Builtin("properties".into()),
            ]),
            ..Default::default()
        };
        arrange(&mut rows, &options);
        assert_eq!(
            toolbar_items(&rows)
                .iter()
                .map(|&i| rows[i].id)
                .collect::<Vec<_>>(),
            [2, 1, 7]
        );
        assert!(rows.iter().find(|i| i.id == 3).unwrap().action.is_none());
        assert!(rows.iter().find(|i| i.id == 4).unwrap().hidden);
        assert!(rows
            .iter()
            .filter(|i| !i.synthetic())
            .all(|i| i.position == i.id - 1));
        let visible = rows
            .iter()
            .filter(|i| i.selectable())
            .map(|i| i.id)
            .collect::<Vec<_>>();
        assert_eq!(visible, [2, 1, 3, CUSTOM + 3, 8, 5, 7, 6]);
        assert_eq!(custom_slot(CUSTOM + 3, &options), Some(3));
        assert_eq!(custom_slot(CUSTOM + 4, &options), None);
        assert_eq!(custom_slot(2, &options), None);
    }
    #[test]
    fn untouched_classic_and_customized_empty_page_keep_shell_fallback() {
        let mut classic = vec![native("open", 1), native("copy", 2)];
        let options = ContextMenuOptions {
            quick_layout: Some(vec![
                Entry::Hidden("open".into()),
                Entry::Hidden("copy".into()),
            ]),
            ..Default::default()
        };
        arrange(&mut classic, &options);
        assert!(classic.iter().all(Item::selectable));
        classic.push(native("zsdesk.more", 3));
        arrange(&mut classic, &options);
        assert_eq!(classic.iter().filter(|i| i.selectable()).count(), 1);
        assert!(classic.iter().find(|i| i.selectable()).unwrap().more_page());
    }
}
