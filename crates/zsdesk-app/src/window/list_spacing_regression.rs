//! Native file list geometry in a transient Shell host on a private desktop.
use super::*;
use windows::Win32::{
    Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory},
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
};

fn item(list: HWND, index: usize, part: u32) -> Result<RECT> {
    let mut rect = RECT {
        left: part as i32,
        ..Default::default()
    };
    ensure!(
        unsafe {
            SendMessageW(
                list,
                LVM_GETITEMRECT,
                Some(WPARAM(index)),
                Some(LPARAM(&mut rect as *mut _ as isize)),
            )
        }
        .0 != 0,
        "missing item {index}"
    );
    Ok(rect)
}

fn capture(runner: &Runner, dir: &Path, label: &str) -> Result<()> {
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    let shell = unsafe {
        runner
            .slot
            .borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .current_view()?
    };
    let (width, height, pixels) = thumbnail_regression::capture(&shell)?;
    if label.ends_with("-list") {
        // Retain just the first column and six rows for side-by-side review.
        let dpi = runner.slot.borrow().as_ref().unwrap().dpi;
        let w = width.min(scale(170, dpi) as u32);
        let h = height.min(scale(230, dpi) as u32);
        let sample: Vec<u8> = pixels
            .chunks_exact(width as usize * 4)
            .take(h as usize)
            .flat_map(|row| row[..w as usize * 4].iter().copied())
            .collect();
        return thumbnail_regression::png(
            &factory,
            &dir.join(format!("{label}.png")),
            w,
            h,
            &sample,
        );
    }
    thumbnail_regression::png(
        &factory,
        &dir.join(format!("{label}.png")),
        width,
        height,
        &pixels,
    )
}

fn settle(runner: &Runner) -> Result<()> {
    settled(runner)?;
    pump(runner.hwnd, 360);
    settled(runner)?;
    pump(runner.hwnd, 130);
    Ok(())
}
fn choose(runner: &Runner, id: &str) -> Result<()> {
    runner
        .slot
        .borrow_mut()
        .as_mut()
        .unwrap()
        .apply_interface_choice(id);
    settle(runner)
}
fn mode(runner: &Runner, mode: i32, icon: i32) -> Result<()> {
    runner
        .slot
        .borrow_mut()
        .as_mut()
        .unwrap()
        .set_view_dimensions(mode, icon);
    settle(runner)?;
    let actual = runner
        .slot
        .borrow()
        .as_ref()
        .unwrap()
        .browser
        .as_ref()
        .unwrap()
        .view_mode();
    ensure!(
        actual.map(|v| v.0) == Some(mode),
        "mode {mode} became {actual:?}"
    );
    Ok(())
}
fn check_tip_font(runner: &Runner, list: HWND) -> Result<()> {
    let tip = HWND(unsafe { SendMessageW(list, LVM_GETTOOLTIPS, None, None) }.0 as *mut _);
    ensure!(!tip.is_invalid(), "missing native file tooltip");
    let font = |hwnd| unsafe { SendMessageW(hwnd, WM_GETFONT, None, None) }.0;
    let label = runner.slot.borrow().as_ref().unwrap().font.0 as isize;
    let metrics = font(list);
    let actual = font(tip);
    ensure!(
        metrics != label && metrics != 0,
        "row font was not installed"
    );
    ensure!(
        actual == label,
        "file tooltip uses {actual:#x}, expected label {label:#x}, row metrics {metrics:#x}"
    );
    Ok(())
}

fn check_rows(list: HWND) -> Result<i32> {
    let b = item(list, 0, LVIR_BOUNDS)?;
    let icon = item(list, 0, LVIR_ICON)?;
    let label = item(list, 0, LVIR_LABEL)?;
    println!("row={b:?} icon={icon:?} label={label:?}");
    for index in 0..6 {
        let label = item(list, index, LVIR_LABEL)?;
        let mut hit = LVHITTESTINFO {
            pt: POINT {
                x: label.left + 4,
                y: (label.top + label.bottom) / 2,
            },
            ..Default::default()
        };
        let found = unsafe {
            SendMessageW(
                list,
                LVM_HITTEST,
                None,
                Some(LPARAM(&mut hit as *mut _ as isize)),
            )
        }
        .0;
        ensure!(found == index as isize, "row {index} hit {found}");
    }
    Ok(b.bottom - b.top)
}

fn check_document_icons(runner: &Runner, root: &Path) -> Result<serde_json::Value> {
    runner
        .slot
        .borrow()
        .as_ref()
        .unwrap()
        .browser
        .as_ref()
        .unwrap()
        .set_checkboxes(false)?;
    let folder = root.join("文档");
    fs::create_dir_all(&folder)?;
    for name in [
        "01 报告.docx",
        "02 清单.xlsx",
        "03 说明.pdf",
        "04 目录.txt",
        "A设计清单.xlsx",
        "中文Project.docx",
    ] {
        fs::write(folder.join(name), b"")?;
    }
    go(runner, &folder)?;
    settle(runner)?;
    let mut rows = Vec::new();
    // Use actual Shell icons as well as the deterministic pixel fixtures.
    // Switch back to a normal label after testing a much taller row.
    for (text, spacing) in [
        (115, "system"),
        (130, "system"),
        (100, "relaxed"),
        (100, "compact"),
    ] {
        choose(runner, &format!("file-spacing-{spacing}"))?;
        choose(runner, &format!("interface-text-{text}"))?;
        for (kind, caption) in [(4, "details"), (2, "small")] {
            mode(runner, kind, 16)?;
            let list = size_units::find_list(view(runner)?).context("file list")?;
            check_tip_font(runner, list)?;
            let images = HIMAGELIST(
                unsafe {
                    SendMessageW(
                        list,
                        LVM_GETIMAGELIST,
                        Some(WPARAM(LVSIL_SMALL as usize)),
                        None,
                    )
                }
                .0,
            );
            let (mut width, mut height) = (0, 0);
            ensure!(
                images.0 != 0
                    && unsafe {
                        ImageList_GetIconSize(images, Some(&mut width), Some(&mut height))
                    }
                    .as_bool()
            );
            ensure!(
                width == height && width > 0,
                "invalid Shell image list: {width}x{height}"
            );
            let area = item(list, 0, LVIR_BOUNDS)?;
            ensure!(
                area.bottom - area.top >= height,
                "icon is clipped by the row"
            );
            capture(runner, root, &format!("{caption}-{text}-{spacing}"))?;
            rows.push((kind, text, spacing, width, height, area.bottom - area.top));
        }
    }
    choose(runner, "file-spacing-system")?;
    mode(runner, 4, 16)?;
    capture(runner, root, "details-restored")?;
    Ok(serde_json::json!({"views":rows,"restored":true}))
}

#[test]
#[ignore = "Private desktop, real Shell list, generated documents and synthetic selection drift"]
fn native_selection_preserves_top_without_undoing_wheel() -> Result<()> {
    isolated_navigation("selection-scroll", |root| {
        unsafe {
            OleInitialize(None)?;
        }
        let _apartment = Apartment;
        let runner = create(root)?;
        let folder = root.join("项目文件");
        fs::create_dir_all(&folder)?;
        for i in 0..160 {
            fs::write(folder.join(format!("{i:03} 中文A.txt")), b"fixture")?;
        }
        go(&runner, &folder)?;
        mode(&runner, 4, 16)?;
        if size_units::find_list(view(&runner)?).is_none() {
            let shell = unsafe {
                runner
                    .slot
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .browser
                    .as_ref()
                    .unwrap()
                    .current_view()
            }?;
            selection_scroll::check_direct_ui(&shell, || pump(runner.hwnd, 180))?;
        }
        choose(&runner, "interface-text-115")?;
        mode(&runner, 4, 16)?;
        let list = size_units::find_list(view(&runner)?).context("expected details list")?;
        let scroll = |command: SCROLLBAR_COMMAND| unsafe {
            SendMessageW(list, WM_VSCROLL, Some(WPARAM(command.0 as usize)), None)
        };
        let top = || unsafe { SendMessageW(list, LVM_GETTOPINDEX, None, None) }.0;
        let click = |index: usize| -> Result<MSG> {
            let r = item(list, index, LVIR_LABEL)?;
            let mut point = POINT {
                x: r.left + 5,
                y: (r.top + r.bottom) / 2,
            };
            let l = LPARAM((point.x | (point.y << 16)) as isize);
            unsafe { ClientToScreen(list, &mut point) }.ok()?;
            Ok(MSG {
                hwnd: list,
                message: WM_LBUTTONDOWN,
                wParam: WPARAM(1),
                lParam: l,
                pt: point,
                ..Default::default()
            })
        };
        let mut guard = selection_scroll::Click::default();
        for index in [1, 4, 7] {
            scroll(SB_TOP);
            ensure!(top() == 0);
            let press = click(index)?;
            guard.before(&runner.slot, &press);
            let mut state = LVITEMW {
                stateMask: LVIS_SELECTED,
                state: LIST_VIEW_ITEM_STATE_FLAGS(0),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    list,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(usize::MAX)),
                    Some(LPARAM(&mut state as *mut _ as isize)),
                );
            }
            state.state = LVIS_SELECTED;
            unsafe {
                SendMessageW(
                    list,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut state as *mut _ as isize)),
                );
            }
            // Model a provider revealing its old focus during a plain click.
            scroll(SB_LINEDOWN);
            ensure!(top() > 0, "test did not scroll");
            let up = MSG {
                message: WM_LBUTTONUP,
                wParam: WPARAM(0),
                ..press
            };
            guard.before(&runner.slot, &up);
            guard.after(&runner.slot, &up);
            ensure!(top() == 0, "top moved on row {index}");
            ensure!(
                unsafe {
                    SendMessageW(
                        list,
                        LVM_GETITEMSTATE,
                        Some(WPARAM(index)),
                        Some(LPARAM(LVIS_SELECTED.0 as isize)),
                    )
                }
                .0 != 0
            );
            guard.before(&runner.slot, &press);
            guard.before(
                &runner.slot,
                &MSG {
                    message: WM_MOUSEWHEEL,
                    ..press
                },
            );
            scroll(SB_LINEDOWN);
            guard.after(&runner.slot, &up);
            ensure!(top() > 0, "wheel was cancelled");
            let press = click(index + 1)?;
            guard.before(&runner.slot, &press);
            scroll(SB_LINEDOWN);
            guard.after(
                &runner.slot,
                &MSG {
                    message: WM_LBUTTONUP,
                    wParam: WPARAM(0),
                    ..press
                },
            );
            ensure!(top() >= 2, "selection away from top was changed");
        }
        Ok(
            serde_json::json!({"top_restored":true,"kept_selection":true,"wheel":true,"away_from_top":true}),
        )
    })
}

#[test]
#[ignore = "Unswitched desktop with generated local folders"]
fn native_file_list_spacing() -> Result<()> {
    isolated_navigation("file-spacing", |root| {
        unsafe {
            OleInitialize(None)?;
        }
        let _apartment = Apartment;
        let runner = create(root)?;
        let folder = root.join("文件列表");
        for title in [
            "01 合同资料",
            "02 施工图纸",
            "03 工程量清单",
            "04 现场照片",
            "05 验收记录",
            "06 竣工资料",
        ] {
            fs::create_dir_all(folder.join(title))?;
        }
        go(&runner, &folder)?;
        settle(&runner)?;
        mode(&runner, 3, 16)?;
        capture(&runner, root, "system-list")?;
        runner
            .slot
            .borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .select_all(true);
        pump(runner.hwnd, 70);
        let initial = runner.slot.borrow().as_ref().unwrap().layout.browser;
        let dpi = runner.slot.borrow().as_ref().unwrap().dpi;
        let mut rows = Vec::new();
        for (index, id) in ["compact", "normal", "relaxed"].into_iter().enumerate() {
            choose(&runner, &format!("file-spacing-{id}"))?;
            let list = size_units::find_list(view(&runner)?).context("expected a native list")?;
            check_tip_font(&runner, list)?;
            let height = check_rows(list)?;
            ensure!(
                height > rows.last().copied().unwrap_or(0),
                "density did not increase"
            );
            rows.push(height);
            ensure!(
                item(list, 0, LVIR_ICON)?.left <= scale(12, dpi),
                "extra leading status area"
            );
            if index == 0 {
                let selected = runner
                    .slot
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .browser
                    .as_ref()
                    .unwrap()
                    .status()
                    .selected;
                ensure!(selected == 6, "renderer change lost selection {selected}");
                runner
                    .slot
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .browser
                    .as_ref()
                    .unwrap()
                    .select_all(false);
                pump(runner.hwnd, 80);
            }
            capture(&runner, root, &format!("{id}-list"))?;
            if index == 0 {
                choose(&runner, "file-margin-8")?;
                let inset = runner.slot.borrow().as_ref().unwrap().layout.browser;
                ensure!(
                    inset == file_layout::inset(initial, scale(8, dpi)),
                    "incorrect margins: {initial:?} -> {inset:?}"
                );
            }
        }
        runner
            .slot
            .borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .select_all(true);
        pump(runner.hwnd, 80);
        capture(&runner, root, "selected-list")?;
        runner
            .slot
            .borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .select_all(false);
        mode(&runner, 2, 16)?;
        check_rows(size_units::find_list(view(&runner)?).context("small icons")?)?;
        capture(&runner, root, "small")?;
        mode(&runner, 4, 16)?;
        let row = check_rows(size_units::find_list(view(&runner)?).context("details")?)?;
        capture(&runner, root, "details")?;
        {
            let list = size_units::find_list(view(&runner)?).context("rename list")?;
            let edit = HWND(
                unsafe { SendMessageW(list, LVM_EDITLABELW, Some(WPARAM(0)), None) }.0 as *mut _,
            );
            ensure!(!edit.is_invalid(), "inline rename did not open");
            let actual = unsafe { SendMessageW(edit, WM_GETFONT, None, None) }.0;
            let metrics = unsafe { SendMessageW(list, WM_GETFONT, None, None) }.0;
            unsafe {
                SendMessageW(list, LVM_CANCELEDITLABEL, None, None);
            }
            ensure!(actual != metrics, "rename inherited the row measuring font");
        }
        {
            let guard = runner.slot.borrow();
            let browser = guard.as_ref().unwrap().browser.as_ref().unwrap();
            browser.set_checkboxes(true)?;
            browser.select_all(true);
        }
        choose(&runner, "file-spacing-compact")?;
        let compact =
            check_rows(size_units::find_list(view(&runner)?).context("compact details")?)?;
        ensure!(row > compact);
        capture(&runner, root, "checked")?;
        {
            let guard = runner.slot.borrow();
            let state = guard.as_ref().unwrap();
            let browser = state.browser.as_ref().unwrap();
            ensure!(
                browser.checkboxes() && browser.status().selected == 6,
                "checkboxes or selection lost"
            );
            browser.select_all(false);
            let ui = storage::load(&state.config_path)?.ui;
            ensure!(
                ui.file_area_margin == 8
                    && ui.file_list_spacing
                        == zsdesk_core::model::explorer::FileListSpacing::Compact
            );
        }
        mode(&runner, 8, 32)?;
        ensure!(
            size_units::find_list(view(&runner)?).is_none(),
            "content view did not return to Windows"
        );
        capture(&runner, root, "content")?;
        {
            let guard = runner.slot.borrow();
            let browser = guard.as_ref().unwrap().browser.as_ref().unwrap();
            ensure!(browser.checkboxes(), "renderer switch disabled checkboxes");
            browser.set_checkboxes(false)?;
        }
        mode(&runner, 1, 96)?;
        ensure!(
            size_units::find_list(view(&runner)?).is_none(),
            "icon view did not return to Windows"
        );
        mode(&runner, 4, 16)?;
        ensure!(
            size_units::find_list(view(&runner)?).is_some(),
            "density lost after view switch"
        );
        choose(&runner, "interface-text-130")?;
        let enlarged = check_rows(size_units::find_list(view(&runner)?).context("larger text")?)?;
        ensure!(enlarged > compact, "row height did not scale with text");
        capture(&runner, root, "large-text")?;
        choose(&runner, "interface-text-100")?;
        runner
            .slot
            .borrow_mut()
            .as_mut()
            .unwrap()
            .toggle_dual_pane();
        settle(&runner)?;
        choose(&runner, "file-spacing-normal")?;
        {
            let guard = runner.slot.borrow();
            let state = guard.as_ref().unwrap();
            ensure!(state.session.ui.dual_pane);
            let other = state
                .other_pane
                .browser
                .as_ref()
                .context("second browser")?;
            let other_list = other
                .view_window()
                .and_then(size_units::find_list)
                .context("other list")?;
            let left = check_rows(size_units::find_list(state.view_hwnd).context("first list")?)?;
            let right = check_rows(other_list)?;
            ensure!(
                left.abs_diff(right) <= 2,
                "different row heights {left} and {right}"
            );
            let margin = scale(8, dpi);
            ensure!(
                state.layout.browser.right() + margin == state.layout.pane_splitter.x
                    && state.layout.other_browser.x == state.layout.pane_splitter.right() + margin
            );
        }
        runner
            .slot
            .borrow_mut()
            .as_mut()
            .unwrap()
            .toggle_dual_pane();
        settle(&runner)?;
        choose(&runner, "file-spacing-system")?;
        choose(&runner, "file-margin-0")?;
        ensure!(
            size_units::find_list(view(&runner)?).is_none(),
            "system view did not return"
        );
        ensure!(
            runner.slot.borrow().as_ref().unwrap().layout.browser == initial,
            "margins did not reset"
        );
        mode(&runner, 3, 16)?;
        runner
            .slot
            .borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .set_checkboxes(true)?;
        let mut system_rows = Vec::new();
        for percent in [115, 130, 150] {
            choose(&runner, &format!("interface-text-{percent}"))?;
            let list = size_units::find_list(view(&runner)?).context("scaled list")?;
            check_tip_font(&runner, list)?;
            let rect = item(list, 0, LVIR_BOUNDS)?;
            let row = rect.bottom - rect.top;
            let left = item(list, 0, LVIR_ICON)?.left;
            {
                let guard = runner.slot.borrow();
                let state = guard.as_ref().unwrap();
                ensure!(
                    state.browser.as_ref().unwrap().checkboxes(),
                    "text change lost checkboxes"
                );
                ensure!(
                    row >= scale(30, state.interface_dpi()),
                    "{percent}% became compact: {row}"
                );
                ensure!(row > system_rows.last().copied().unwrap_or(0));
            }
            system_rows.push(row);
            if percent == 115 {
                capture(&runner, root, "system-115-list")?;
                let system_area = runner.slot.borrow().as_ref().unwrap().layout.browser;
                choose(&runner, "file-spacing-compact")?;
                let compact_area = runner.slot.borrow().as_ref().unwrap().layout.browser;
                ensure!(
                    system_area == list_spacing::inset(compact_area, 3, dpi),
                    "system indent lost at 115%: {system_area:?}, compact={compact_area:?}"
                );
                let list = size_units::find_list(view(&runner)?).context("scaled compact list")?;
                let compact_rect = item(list, 0, LVIR_BOUNDS)?;
                ensure!(compact_rect.bottom - compact_rect.top < row);
                ensure!(item(list, 0, LVIR_ICON)?.left == left, "checkbox shifted");
                choose(&runner, "file-spacing-system")?;
                ensure!(runner.slot.borrow().as_ref().unwrap().layout.browser == system_area);
            }
        }
        choose(&runner, "interface-text-100")?;
        ensure!(
            size_units::find_list(view(&runner)?).is_none(),
            "scaled list persisted"
        );
        ensure!(runner.slot.borrow().as_ref().unwrap().layout.browser == initial);
        let documents = check_document_icons(&runner, root)?;
        Ok(
            serde_json::json!({"heights":rows,"dpi":dpi,"details":[compact,row],"enlarged":enlarged,"system_rows":system_rows,"dual_pane":true,"content_native":true,"restored":true,"documents":documents}),
        )
    })
}
