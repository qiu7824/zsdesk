//! Per-target common menus. The Shell worker receives display data only.
//! The initiating window owns a snapshot of the selected commands until the
//! menu closes, so editing another window cannot redirect a pending click.
use super::detail_columns::{check, checked};
use super::*;
use crate::report_list;
use zsdesk_core::i18n::text as tr;
use zsdesk_core::model::explorer::{
    CustomCommand, QuickMenuAction as Action, QuickMenuLayouts, QuickMenuRow as Row,
};
use zsdesk_windows::shell::menu::{ContextMenuOptions, QuickMenuCommand as DisplayCommand};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Files,
    Folder,
    Background,
}
const GROUPS: [(Group, &str); 3] = [
    (Group::Files, "文件或多选"),
    (Group::Folder, "单个文件夹"),
    (Group::Background, "文件夹空白处"),
];
const BUILTINS: &[(&str, &str, u8)] = &[
    ("open", "打开", 3),
    ("reveal-result", "打开所在文件夹", 3),
    ("zsdesk-filee", "用 Filee 转换…", 3),
    ("opennewtab", "在新标签页中打开", 2),
    ("opennewwindow", "在新窗口中打开", 2),
    ("pintostartscreen", "固定到“开始”", 3),
    ("taskbarpin", "固定到任务栏…", 1),
    ("pintohome", "固定或取消固定到快速访问", 2),
    ("zsdesk-folder-pin", "置顶或取消置顶文件夹", 2),
    ("zsdesk-color", "设置颜色标签…", 2),
    ("cut", "剪切", 3),
    ("copy", "复制", 3),
    ("new-folder", "新建文件夹", 4),
    ("paste", "粘贴", 4),
    ("rename", "重命名", 3),
    ("delete", "删除", 3),
    ("properties", "属性", 7),
];
impl Group {
    fn rows(self, layouts: &mut QuickMenuLayouts) -> &mut Vec<Row> {
        match self {
            Self::Files => &mut layouts.files,
            Self::Folder => &mut layouts.folder,
            Self::Background => &mut layouts.background,
        }
    }
    fn defaults(self) -> Vec<Row> {
        let bit = match self {
            Self::Files => 1,
            Self::Folder => 2,
            Self::Background => 4,
        };
        BUILTINS
            .iter()
            .filter(|(_, _, mask)| mask & bit != 0)
            .map(|&(key, _, _)| Row {
                action: Action::Builtin(key.into()),
                hidden: false,
            })
            .collect()
    }
    fn complete(self, rows: &mut Vec<Row>) {
        let mut defaults = self.defaults();
        rows.retain(|row| match &row.action {
            Action::Custom(_) => true,
            action => {
                if let Some(i) = defaults.iter().position(|r| &r.action == action) {
                    defaults.remove(i);
                    true
                } else {
                    false
                }
            }
        });
        rows.extend(defaults);
    }
}

/// The command text never crosses the process boundary. The host later maps
/// the returned slot to this exact vector after verifying the target again.
pub(super) fn prepare(
    options: &mut ContextMenuOptions,
    mut layouts: QuickMenuLayouts,
    background: bool,
    folder: bool,
    can_run: bool,
) -> Vec<CustomCommand> {
    let group = if background {
        Group::Background
    } else if folder {
        Group::Folder
    } else {
        Group::Files
    };
    let rows = group.rows(&mut layouts);
    if rows.is_empty() {
        return Vec::new();
    }
    group.complete(rows);
    let mut custom = Vec::new();
    let mut display = Vec::new();
    for row in rows.drain(..).filter(|row| !row.hidden) {
        match row.action {
            Action::Builtin(key) => display.push(DisplayCommand::Builtin(key)),
            Action::Custom(command)
                if can_run
                    && !command.command.trim().is_empty()
                    && (!background || !custom_commands::needs_selection(&command.command)) =>
            {
                let label = command.name.trim().replace(['\r', '\n', '\t', '\0'], " ");
                if label.is_empty() {
                    continue;
                }
                display.push(DisplayCommand::Custom {
                    slot: custom.len() as u32,
                    label,
                });
                custom.push(command);
            }
            _ => {}
        }
    }
    options.quick_layout = Some(display);
    custom
}

pub(super) fn has_custom(layouts: &QuickMenuLayouts) -> bool {
    layouts
        .files
        .iter()
        .chain(&layouts.folder)
        .chain(&layouts.background)
        .any(|row| matches!(row.action, Action::Custom(_)))
}
pub(super) fn confirm_reset(owner: HWND) -> bool {
    let question = wide(tr("恢复默认会移除自定义的右键命令。继续吗？"));
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(question.as_ptr()),
            PCWSTR(wide(tr("右键菜单")).as_ptr()),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

struct Dialog {
    layouts: QuickMenuLayouts,
    group: Group,
    dark: bool,
}
impl WindowState {
    pub(super) fn edit_quick_menu(&mut self) {
        match edit(
            self.hwnd,
            self.session.ui.context_menu.quick_layouts.clone(),
        ) {
            Ok(Some(layouts)) => {
                self.session.ui.context_menu.quick_layouts = layouts;
                self.session.ui.context_menu.quick_first = true;
                if !self.persist_context_menu() {
                    return;
                }
                let options = crate::context_preferences::native(&self.session.ui.context_menu);
                zsdesk_windows::shell::menu::set_context_menu_options(options.clone());
                if let Some(browser) = &self.browser {
                    browser.set_context_menu_options(options);
                }
            }
            Err(error) => self.show_message(error.to_string()),
            Ok(None) => {}
        }
    }
}

fn edit(owner: HWND, mut layouts: QuickMenuLayouts) -> Result<Option<QuickMenuLayouts>> {
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        })
        .ok()?;
    }
    for (group, _) in GROUPS {
        group.complete(group.rows(&mut layouts));
    }
    let dark = theme::menus_dark() && !theme::high_contrast();
    let state = RefCell::new(Dialog {
        layouts,
        group: Group::Files,
        dark,
    });
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    let result = unsafe {
        DialogBoxParamW(
            Some(instance),
            PCWSTR(330 as *const u16),
            Some(owner),
            Some(procedure),
            LPARAM(&state as *const _ as isize),
        )
    };
    anyhow::ensure!(result != -1, "{}", windows::core::Error::from_thread());
    if result != 1 {
        return Ok(None);
    }
    let mut layouts = state.into_inner().layouts;
    for (group, _) in GROUPS {
        let rows = group.rows(&mut layouts);
        if *rows == group.defaults() {
            rows.clear();
        }
    }
    Ok(Some(layouts))
}

fn buttons(hwnd: HWND, rows: &[Row], selected: Option<usize>) {
    let custom = selected
        .and_then(|index| rows.get(index))
        .is_some_and(|r| matches!(r.action, Action::Custom(_)));
    for (id, enabled) in [
        (334, selected.is_some_and(|i| i > 0)),
        (335, selected.is_some_and(|i| i + 1 < rows.len())),
        (337, custom),
        (338, custom),
    ] {
        if let Ok(child) = unsafe { GetDlgItem(Some(hwnd), id) } {
            let _ = unsafe { EnableWindow(child, enabled) };
        }
    }
}
fn populate(hwnd: HWND, list: HWND, rows: &[Row], selected: usize) {
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
    }
    report_list::clear(list);
    for (i, row) in rows.iter().enumerate() {
        let label = match &row.action {
            Action::Builtin(key) => tr(BUILTINS
                .iter()
                .find(|(id, _, _)| *id == key)
                .map_or(key.as_str(), |(_, label, _)| *label))
            .to_owned(),
            Action::Custom(cmd) => format!("{} · {}", cmd.name, tr("自定义命令")),
        };
        report_list::cell(list, i, 0, &label);
        check(list, i, !row.hidden);
    }
    let selected = selected.min(rows.len().saturating_sub(1));
    report_list::select(list, selected);
    unsafe {
        SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(selected)), None);
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = InvalidateRect(Some(list), None, false);
    }
    buttons(hwnd, rows, Some(selected));
}
fn initialize(hwnd: HWND, list: HWND, dark: bool) {
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide(tr("自定义常用命令")).as_ptr()));
        for (id, text) in [
            (331, "右键位置"),
            (334, "上移"),
            (335, "下移"),
            (336, "添加命令…"),
            (337, "编辑命令…"),
            (338, "移除命令"),
            (339, "恢复此组默认"),
            (
                340,
                "勾选要显示的命令。仅显示当前位置可用的命令，底部保留完整右键菜单。",
            ),
            (1, "保存并启用"),
            (2, "取消"),
        ] {
            let _ = SetDlgItemTextW(hwnd, id, PCWSTR(wide(tr(text)).as_ptr()));
        }
        if let Ok(combo) = GetDlgItem(Some(hwnd), 332) {
            for (_, label) in GROUPS {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    None,
                    Some(LPARAM(wide(tr(label)).as_ptr() as isize)),
                );
            }
            SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(0)), None);
            theme::theme_control(combo, dark);
        }
        theme::set_dark_frame(hwnd, dark);
        theme::theme_control(list, dark);
        crate::utility_panel::themed_actions(
            hwnd,
            dark,
            1,
            &[1, 2, 334, 335, 336, 337, 338, 339],
            &[],
        );
        if dark {
            report_list::style(list, COLORREF(0x202020), COLORREF(0xf3f3f3));
        }
        let mut rect = RECT::default();
        let _ = GetClientRect(list, &mut rect);
        report_list::heading(
            list,
            0,
            "",
            rect.right - GetSystemMetricsForDpi(SM_CXVSCROLL, GetDpiForWindow(hwnd)),
            true,
        );
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            None,
            Some(LPARAM(
                (LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP)
                    as isize,
            )),
        );
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
        }
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Dialog>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut state) = unsafe { &*ptr }.try_borrow_mut() else {
        return 0;
    };
    let Ok(list) = (unsafe { GetDlgItem(Some(hwnd), 333) }) else {
        if msg == WM_INITDIALOG {
            let _ = unsafe { EndDialog(hwnd, -1) };
        }
        return 0;
    };
    match msg {
        WM_INITDIALOG => {
            initialize(hwnd, list, state.dark);
            populate(hwnd, list, &state.layouts.files, 0);
            #[cfg(test)]
            {
                drop(state);
                tests::before_show(hwnd);
            }
            1
        }
        WM_NOTIFY if lp.0 != 0 => {
            let header = unsafe { &*(lp.0 as *const NMHDR) };
            if header.hwndFrom == list && header.code == LVN_ITEMCHANGED {
                let change = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                let rows = state.group.rows(&mut state.layouts);
                if let Ok(index) = usize::try_from(change.iItem) {
                    if let Some(row) = rows.get_mut(index) {
                        row.hidden = !checked(list, index);
                    }
                }
                buttons(hwnd, rows, report_list::selected(list));
            }
            0
        }
        WM_COMMAND => {
            let id = wp.0 & 0xffff;
            if id == 1 || id == 2 {
                let _ = unsafe { EndDialog(hwnd, id as isize) };
                return 1;
            }
            if id == 332 && wp.0 >> 16 == CBN_SELCHANGE as usize {
                let idx = unsafe { SendMessageW(HWND(lp.0 as *mut _), CB_GETCURSEL, None, None) }.0
                    as usize;
                if let Some(&(group, _)) = GROUPS.get(idx) {
                    state.group = group;
                    populate(hwnd, list, group.rows(&mut state.layouts), 0);
                }
                return 1;
            }
            let group = state.group;
            let rows = group.rows(&mut state.layouts);
            let selected = report_list::selected(list).filter(|i| *i < rows.len());
            let next = match (id, selected) {
                (334, Some(i)) if i > 0 => {
                    rows.swap(i, i - 1);
                    i - 1
                }
                (335, Some(i)) if i + 1 < rows.len() => {
                    rows.swap(i, i + 1);
                    i + 1
                }
                (336, _) | (337, Some(_)) => {
                    let adding = id == 336;
                    let initial = if adding {
                        CustomCommand::default()
                    } else {
                        let Some(Row {
                            action: Action::Custom(cmd),
                            ..
                        }) = selected.and_then(|i| rows.get(i))
                        else {
                            return 1;
                        };
                        cmd.clone()
                    };
                    let mut current = initial;
                    loop {
                        let Some(cmd) = custom_commands::edit_menu_command(hwnd, &current, adding)
                        else {
                            return 1;
                        };
                        if group != Group::Background
                            || !custom_commands::needs_selection(&cmd.command)
                        {
                            current = cmd;
                            break;
                        }
                        current = cmd;
                        unsafe {
                            MessageBoxW(
                                Some(hwnd),
                                PCWSTR(
                                    wide(tr("空白处没有选中项，请改用当前文件夹变量 {dir}。"))
                                        .as_ptr(),
                                ),
                                PCWSTR(wide(tr("自定义命令")).as_ptr()),
                                MB_OK | MB_ICONINFORMATION,
                            );
                        }
                    }
                    if adding {
                        rows.push(Row {
                            action: Action::Custom(current),
                            hidden: false,
                        });
                        rows.len() - 1
                    } else {
                        let Some(i) = selected else {
                            return 1;
                        };
                        rows[i].action = Action::Custom(current);
                        i
                    }
                }
                (338, Some(i)) if matches!(rows[i].action, Action::Custom(_)) => {
                    rows.remove(i);
                    i
                }
                (339, _) => {
                    if rows
                        .iter()
                        .any(|row| matches!(row.action, Action::Custom(_)))
                        && !confirm_reset(hwnd)
                    {
                        return 1;
                    }
                    *rows = group.defaults();
                    0
                }
                _ => return 0,
            };
            populate(hwnd, list, rows, next);
            1
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX if state.dark => {
            use windows::Win32::Graphics::Gdi::{GetStockObject, SetDCBrushColor, DC_BRUSH};
            let dc = HDC(wp.0 as *mut _);
            let bg = COLORREF(0x202020);
            unsafe {
                SetTextColor(dc, COLORREF(0xf3f3f3));
                SetBkColor(dc, bg);
                SetDCBrushColor(dc, bg);
                GetStockObject(DC_BRUSH).0 as isize
            }
        }
        WM_CLOSE => {
            let _ = unsafe { EndDialog(hwnd, 2) };
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::ensure;

    thread_local! {
        static PROBE: Cell<Option<fn(HWND) -> Result<usize>>> = const { Cell::new(None) };
        static RESPONSE: RefCell<Option<Result<()>>> = const { RefCell::new(None) };
    }

    // Complete the modal dialog during WM_INITDIALOG, before Windows shows
    // it. Only this thread's explicitly armed test dialog receives messages.
    pub(super) fn before_show(hwnd: HWND) {
        let Some(run) = PROBE.with(|slot| slot.take()) else {
            return;
        };
        let result = run(hwnd);
        let button = result.as_ref().copied().unwrap_or(2);
        let _ = RESPONSE.with(|slot| slot.replace(Some(result.map(|_| ()))));
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(button)), None);
        }
    }
    fn drive(
        layouts: QuickMenuLayouts,
        run: fn(HWND) -> Result<usize>,
    ) -> Result<Option<QuickMenuLayouts>> {
        PROBE.with(|slot| slot.set(Some(run)));
        let answer = edit(HWND::default(), layouts);
        PROBE.with(|slot| slot.set(None));
        let answer = answer?;
        RESPONSE
            .with(|slot| slot.take())
            .context("dialog did not initialize")??;
        Ok(answer)
    }
    fn change_group(hwnd: HWND, index: usize) -> Result<()> {
        unsafe {
            let combo = GetDlgItem(Some(hwnd), 332)?;
            ensure!(
                SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(index)), None).0 == index as isize
            );
            SendMessageW(
                hwnd,
                WM_COMMAND,
                Some(WPARAM(332 | ((CBN_SELCHANGE as usize) << 16))),
                Some(LPARAM(combo.0 as isize)),
            );
        }
        Ok(())
    }
    fn click(hwnd: HWND, id: usize) {
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(id)), None);
        }
    }

    #[test]
    #[ignore = "Hidden Win32 resource dialog, using a unique temporary profile only"]
    fn native_quick_menu_editor_round_trip() -> Result<()> {
        use std::fs;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0.join("profile.json"));
                let _ = fs::remove_dir(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!(
            "zsdesk-menu-editor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&root)?;
        let dir = Fixture(root);
        let path = dir.0.join("profile.json");
        let changed = drive(QuickMenuLayouts::default(), |hwnd| {
            ensure!(
                !unsafe { IsWindowVisible(hwnd) }.as_bool(),
                "dialog became visible"
            );
            let list = unsafe { GetDlgItem(Some(hwnd), 333) }?;
            ensure!(
                report_list::selected(list) == Some(0) && checked(list, 0),
                "initial state"
            );
            check(list, 0, false);
            click(hwnd, 335);
            ensure!(
                report_list::selected(list) == Some(1) && !checked(list, 1),
                "move checked row"
            );
            change_group(hwnd, 1)?;
            ensure!(checked(list, 0), "independent folder page");
            check(list, 0, false);
            click(hwnd, 339);
            ensure!(checked(list, 0), "folder reset");
            change_group(hwnd, 2)?;
            ensure!(
                unsafe { SendMessageW(list, LVM_GETITEMCOUNT, None, None) }.0 as usize
                    == Group::Background.defaults().len(),
                "background page"
            );
            change_group(hwnd, 0)?;
            ensure!(!checked(list, 1), "edits lost when switching groups");
            Ok(1)
        })?
        .context("save was cancelled")?;
        assert!(changed.folder.is_empty() && changed.background.is_empty());
        assert!(changed.files[1].hidden);
        assert_eq!(changed.files[1].action, Action::Builtin("open".into()));
        let mut prefs = storage::default_session().ui.context_menu;
        prefs.quick_first = true;
        prefs.quick_layouts = changed;
        storage::save_context_menu(&path, &prefs)?;
        let saved = storage::load(&path)?.ui.context_menu;
        assert_eq!(saved, prefs);
        let cancelled = drive(saved.quick_layouts, |hwnd| {
            let list = unsafe { GetDlgItem(Some(hwnd), 333) }?;
            ensure!(!checked(list, 1), "saved state did not reopen");
            click(hwnd, 339);
            ensure!(checked(list, 1), "reset did not update the list");
            Ok(2)
        })?;
        assert!(cancelled.is_none());
        assert_eq!(storage::load(&path)?.ui.context_menu, prefs);
        Ok(())
    }

    #[test]
    fn layout_is_local_to_the_target_and_never_sends_shell_text_to_workers() {
        let command = CustomCommand {
            name: "Inspect".into(),
            command: "secret-command {file}".into(),
            ..Default::default()
        };
        let mut layouts = QuickMenuLayouts::default();
        layouts.files = Group::Files.defaults();
        layouts.files.reverse();
        layouts.files[0].hidden = true;
        layouts.files.insert(
            1,
            Row {
                action: Action::Custom(command.clone()),
                hidden: false,
            },
        );
        layouts.files.push(Row {
            action: Action::Builtin("copy".into()),
            hidden: false,
        });
        layouts.background = layouts.files.clone();
        let mut options = ContextMenuOptions::default();
        assert_eq!(
            prepare(&mut options, layouts.clone(), false, false, true),
            [command]
        );
        let projected = options.quick_layout.as_ref().unwrap();
        assert!(matches!(
            projected.first(),
            Some(DisplayCommand::Custom { slot: 0, .. })
        ));
        assert_eq!(
            projected
                .iter()
                .filter(|c| matches!(c,DisplayCommand::Builtin(k) if k=="copy"))
                .count(),
            1
        );
        assert!(!projected.contains(&DisplayCommand::Builtin("properties".into())));
        assert!(!serde_json::to_string(&options)
            .unwrap()
            .contains("secret-command"));
        let mut options = ContextMenuOptions::default();
        assert!(prepare(&mut options, layouts.clone(), false, true, true).is_empty());
        assert_eq!(options.quick_layout, None);
        assert!(prepare(&mut options, layouts, true, false, true).is_empty());
    }
    #[test]
    fn old_preferences_inherit_defaults_and_customizations_round_trip() {
        use zsdesk_core::model::explorer::ContextMenuPreferences;
        let mut prefs: ContextMenuPreferences =
            serde_json::from_str(r#"{"quick_first":true}"#).unwrap();
        assert_eq!(prefs.quick_layouts, QuickMenuLayouts::default());
        prefs.quick_layouts.folder = Group::Folder.defaults();
        prefs.quick_layouts.folder.swap(0, 1);
        prefs.quick_layouts.folder[0].hidden = true;
        let encoded = serde_json::to_vec(&prefs).unwrap();
        assert_eq!(
            serde_json::from_slice::<ContextMenuPreferences>(&encoded).unwrap(),
            prefs
        );
    }
}
