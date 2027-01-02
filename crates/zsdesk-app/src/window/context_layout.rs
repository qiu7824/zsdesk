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
pub(super) enum Group {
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
    ("opencontaining", "打开文件所在的位置", 1),
    ("runas", "以管理员身份运行", 1),
    ("openas", "打开方式", 1),
    ("extract", "全部解压缩…", 1),
    ("setdesktopwallpaper", "设置为桌面背景", 1),
    ("rotate90", "向右旋转", 1),
    ("rotate270", "向左旋转", 1),
    ("pintostartscreen", "固定到“开始”", 3),
    ("taskbarpin", "固定到任务栏…", 1),
    ("pintohome", "固定或取消固定到快速访问", 2),
    ("pintohomefile", "添加到收藏夹", 1),
    ("sharewith", "共享对象", 1),
    ("compressto", "压缩到…", 3),
    ("copyaspath", "复制文件地址", 3),
    ("cut", "剪切", 3),
    ("copy", "复制", 3),
    ("rename", "重命名", 3),
    ("windows.modernshare", "共享", 1),
    ("delete", "删除", 3),
    ("view", "查看", 4),
    ("arrange", "排序方式", 4),
    ("groupby", "分组依据", 4),
    ("refresh", "刷新", 4),
    ("paste", "粘贴", 4),
    ("new-folder", "新建文件夹", 4),
    ("newfolder", "新建", 4),
    ("display", "显示设置", 4),
    ("personalize", "个性化", 4),
    ("properties", "属性", 7),
    ("@extensions", "已选应用扩展", 7),
];
const DIVIDER: &str = "@separator";
const ROW: &str = "@row:";
fn builtin(row: &Row) -> Option<&str> {
    let Action::Builtin(key) = &row.action else {
        return None;
    };
    Some(key.strip_prefix(ROW).unwrap_or(key))
}
fn toolbar(key: &str) -> bool {
    matches!(
        key,
        "cut" | "copy" | "rename" | "windows.modernshare" | "delete"
    )
}
fn in_toolbar(row: &Row) -> bool {
    matches!(&row.action,Action::Builtin(key) if toolbar(key))
}
fn separator() -> Row {
    Row {
        action: Action::Builtin(DIVIDER.into()),
        hidden: false,
    }
}
pub(super) fn shell_key(item: &zsdesk_windows::shell::menu::MenuCatalogItem) -> Option<String> {
    let verb = item.verb.as_deref()?.to_ascii_lowercase();
    if item.submenu
        || !item.path.is_empty()
        || !item.manageable
        || item.truncated
        || verb.len() > 120
        || verb.is_empty()
        || !verb
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        || BUILTINS.iter().any(|(key, _, _)| *key == verb)
        || item.label.contains(['\t', '\r', '\n', '\0'])
    {
        return None;
    }
    Some(format!("@shell:{verb}\t{}", item.label))
}
fn shell_binding(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("@shell:")?
        .split_once('\t')
        .filter(|(verb, label)| !verb.is_empty() && !label.is_empty())
}
impl Group {
    pub(super) fn for_selection(background: bool, folder: bool) -> Self {
        if background {
            Self::Background
        } else if folder {
            Self::Folder
        } else {
            Self::Files
        }
    }
    pub(super) fn pinned(self, layouts: &QuickMenuLayouts, key: &str) -> bool {
        let rows = match self {
            Self::Files => &layouts.files,
            Self::Folder => &layouts.folder,
            Self::Background => &layouts.background,
        };
        rows.iter().any(|row| {
            builtin(row).and_then(shell_binding).map(|(v, _)| v)
                == shell_binding(key).map(|(v, _)| v)
                && shell_binding(key).is_some()
        })
    }
    pub(super) fn toggle_pin(self, layouts: &mut QuickMenuLayouts, key: String) {
        let Some((verb, _)) = shell_binding(&key) else {
            return;
        };
        let rows = self.rows(layouts);
        if let Some(i) = rows.iter().position(|row| {
            builtin(row)
                .and_then(shell_binding)
                .is_some_and(|(v, _)| v == verb)
        }) {
            rows.remove(i);
        } else if rows.len() < 512 {
            self.complete(rows);
            let at = rows
                .iter()
                .position(|r| builtin(r) == Some("@extensions"))
                .unwrap_or(rows.len());
            rows.insert(
                at,
                Row {
                    action: Action::Builtin(key),
                    hidden: false,
                },
            );
        }
    }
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
        let mut rows: Vec<_> = BUILTINS
            .iter()
            .filter(|(_, _, mask)| mask & bit != 0)
            .map(|&(key, _, _)| Row {
                action: Action::Builtin(key.into()),
                hidden: false,
            })
            .collect();
        rows.sort_by_key(|row| !in_toolbar(row));
        for key in [
            "extract",
            "pintohomefile",
            "refresh",
            "new-folder",
            "properties",
            "@extensions",
        ] {
            if let Some(i) = rows.iter().position(|row| builtin(row) == Some(key)) {
                if i > 0 && !in_toolbar(&rows[i - 1]) {
                    rows.insert(i, separator());
                }
            }
        }
        rows
    }
    fn complete(self, rows: &mut Vec<Row>) {
        let mut defaults = self.defaults();
        if rows.is_empty() {
            *rows = defaults;
            return;
        }
        defaults.retain(|row| builtin(row) != Some(DIVIDER));
        rows.retain(|row| match builtin(row) {
            None | Some(DIVIDER) => true,
            Some(key) if shell_binding(key).is_some() => true,
            Some(key) => {
                if let Some(i) = defaults.iter().position(|r| builtin(r) == Some(key)) {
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
) -> Vec<Action> {
    let group = Group::for_selection(background, folder);
    let rows = group.rows(&mut layouts);
    if rows.is_empty() {
        return Vec::new();
    }
    group.complete(rows);
    let mut custom = Vec::new();
    let mut display = Vec::new();
    for row in rows.drain(..) {
        if row.hidden {
            if let Some(key) = builtin(&row).filter(|key| *key != DIVIDER) {
                if shell_binding(key).is_none() {
                    display.push(DisplayCommand::Hidden(key.into()));
                }
            }
            continue;
        }
        match row.action {
            Action::Builtin(key) => {
                if let Some((verb, _)) = shell_binding(&key) {
                    display.push(DisplayCommand::Builtin(format!("@shell:{verb}")));
                } else {
                    display.push(DisplayCommand::Builtin(key));
                }
            }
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
                custom.push(Action::Custom(command));
            }
            Action::OpenWith(exe)
                if can_run
                    && group == Group::Files
                    && exe.is_absolute()
                    && exe
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("exe")) =>
            {
                let Some(label) = exe.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                display.push(DisplayCommand::OpenWith {
                    slot: custom.len() as u32,
                    label: label.into(),
                });
                custom.push(Action::OpenWith(exe));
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
        .any(|row| matches!(row.action, Action::Custom(_) | Action::OpenWith(_)))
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
    drag: Option<usize>,
    drop_at: Option<usize>,
    preview: Vec<(usize, RECT)>,
    hide_shortcuts: bool,
}
fn choose_program(hwnd: HWND) -> windows::core::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::w,
        Win32::{
            System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST,
                FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
        },
    };
    let dlg: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    unsafe {
        dlg.SetTitle(PCWSTR(wide(tr("添加到“打开方式”")).as_ptr()))?;
        dlg.SetOptions(FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST)?;
        dlg.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("*.exe"),
            pszSpec: w!("*.exe"),
        }])?;
        if let Err(e) = dlg.Show(Some(hwnd)) {
            if e.code().0 as u32 == 0x800704c7 {
                return Ok(None);
            }
            return Err(e);
        }
        let raw = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        Ok((path.is_absolute()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe")))
        .then_some(path))
    }
}
impl WindowState {
    pub(super) fn edit_quick_menu(&mut self) {
        match edit(
            self.hwnd,
            self.session.ui.context_menu.quick_layouts.clone(),
            self.session.ui.context_menu.hide_shortcuts,
        ) {
            Ok(Some(layouts)) => {
                self.session.ui.context_menu.quick_layouts = layouts;
                // Edit the actual compact Shell menu. Classic mode still has
                // its separate common-command page for custom actions.
                self.session.ui.context_menu.quick_first =
                    !crate::context_preferences::modern(&self.session.ui.context_menu);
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

fn edit(
    owner: HWND,
    mut layouts: QuickMenuLayouts,
    hide_shortcuts: bool,
) -> Result<Option<QuickMenuLayouts>> {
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
        drag: None,
        drop_at: None,
        preview: Vec::new(),
        hide_shortcuts,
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
    let row = selected.and_then(|i| rows.get(i));
    let is_divider = row.and_then(builtin) == Some(DIVIDER);
    let on_bar = row.is_some_and(in_toolbar);
    unsafe {
        let _ = SetDlgItemTextW(
            hwnd,
            342,
            PCWSTR(
                wide(tr(if on_bar {
                    "移到菜单正文"
                } else {
                    "移到图标栏"
                }))
                .as_ptr(),
            ),
        );
        if let Ok(preview) = GetDlgItem(Some(hwnd), 344) {
            let _ = InvalidateRect(Some(preview), None, false);
        }
    }
    for (id, enabled) in [
        (334, selected.is_some_and(|i| i > 0)),
        (335, selected.is_some_and(|i| i + 1 < rows.len())),
        (337, custom),
        (
            338,
            custom
                || is_divider
                || row.and_then(builtin).and_then(shell_binding).is_some()
                || row.is_some_and(|r| matches!(r.action, Action::OpenWith(_))),
        ),
        (342, row.and_then(builtin).is_some_and(toolbar)),
        (341, rows.len() < 512),
        (336, rows.len() < 512),
        (
            345,
            rows.len() < 512 && rows.iter().any(|r| builtin(r) == Some("openas")),
        ),
    ] {
        if let Ok(child) = unsafe { GetDlgItem(Some(hwnd), id) } {
            let _ = unsafe { EnableWindow(child, enabled) };
        }
    }
}
fn row_label(row: &Row) -> String {
    match &row.action {
        Action::Custom(cmd) => cmd.name.clone(),
        Action::OpenWith(exe) => format!(
            "{}  ›  {}",
            tr("打开方式"),
            exe.file_stem().unwrap_or_default().to_string_lossy()
        ),
        Action::Builtin(_) => {
            let key = builtin(row).unwrap_or_default();
            if let Some((_, label)) = shell_binding(key) {
                return label.into();
            }
            if key == DIVIDER {
                return tr("分隔线").into();
            }
            tr(BUILTINS
                .iter()
                .find(|(id, _, _)| *id == key)
                .map_or(key, |(_, label, _)| *label))
            .into()
        }
    }
}
fn move_row(rows: &mut Vec<Row>, from: usize, to: usize) -> Option<usize> {
    if from >= rows.len() || to >= rows.len() {
        return None;
    }
    let row = rows.remove(from);
    rows.insert(to, row);
    Some(to)
}
const PREVIEW_DRAG: u32 = WM_APP + 1;
unsafe extern "system" fn editor_child(
    child: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let owner = HWND(data as *mut _);
    if msg == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(child, Some(editor_child), id) };
    } else if id == 344 && msg == WM_LBUTTONDOWN {
        return unsafe { SendMessageW(owner, PREVIEW_DRAG, Some(wp), Some(lp)) };
    } else if id == 333 && msg == WM_SYSKEYDOWN && (lp.0 & (1 << 29)) != 0 {
        let command = match wp.0 as u16 {
            k if k == VK_UP.0 => 334,
            k if k == VK_DOWN.0 => 335,
            _ => 0,
        };
        if command != 0 {
            post(owner, WM_COMMAND, command, 0);
            return LRESULT(0);
        }
    }
    unsafe { DefSubclassProc(child, msg, wp, lp) }
}
fn preview_hit(hits: &[(usize, RECT)], pt: POINT) -> Option<usize> {
    hits.iter().find_map(|(i, r)| {
        (pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom).then_some(*i)
    })
}
fn drop_target(hwnd: HWND, list: HWND, state: &Dialog, lp: LPARAM) -> Option<usize> {
    if let Some(i) = point_in_list(hwnd, list, lp) {
        return Some(i);
    }
    let mut pt = POINT {
        x: x_lparam(lp.0),
        y: y_lparam(lp.0),
    };
    unsafe {
        ClientToScreen(hwnd, &mut pt).ok().ok()?;
        ScreenToClient(GetDlgItem(Some(hwnd), 344).ok()?, &mut pt)
            .ok()
            .ok()?;
    }
    preview_hit(&state.preview, pt)
}
fn drag_row(rows: &mut Vec<Row>, from: usize, to: usize) -> Option<usize> {
    let bar = in_toolbar(rows.get(to)?);
    if let Some(key) = builtin(rows.get(from)?).filter(|k| toolbar(k)) {
        let value = if bar {
            key.to_owned()
        } else {
            format!("{ROW}{key}")
        };
        rows[from].action = Action::Builtin(value);
    } else if bar {
        return None;
    }
    move_row(rows, from, to)
}
fn point_in_list(hwnd: HWND, list: HWND, lp: LPARAM) -> Option<usize> {
    let mut pt = POINT {
        x: x_lparam(lp.0),
        y: y_lparam(lp.0),
    };
    unsafe {
        ClientToScreen(hwnd, &mut pt).ok().ok()?;
        ScreenToClient(list, &mut pt).ok().ok()?;
        let mut area = RECT::default();
        GetClientRect(list, &mut area).ok()?;
        if pt.x < 0 || pt.x >= area.right || pt.y < 0 || pt.y >= area.bottom {
            return None;
        }
        let mut hit = LVHITTESTINFO {
            pt,
            ..Default::default()
        };
        let index = SendMessageW(
            list,
            LVM_HITTEST,
            None,
            Some(LPARAM((&mut hit as *mut LVHITTESTINFO) as isize)),
        )
        .0;
        usize::try_from(index).ok()
    }
}
fn drop_hint(list: HWND, index: Option<usize>) {
    let mut hint = LVINSERTMARK {
        cbSize: size_of::<LVINSERTMARK>() as u32,
        iItem: index.map_or(-1, |i| i as i32),
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            list,
            LVM_SETINSERTMARK,
            None,
            Some(LPARAM((&mut hint as *mut LVINSERTMARK) as isize)),
        );
    }
}
fn populate(hwnd: HWND, list: HWND, rows: &[Row], selected: usize) {
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
    }
    report_list::clear(list);
    for (i, row) in rows.iter().enumerate() {
        let mut label = row_label(row);
        if in_toolbar(row) {
            label = format!("{}  ·  {label}", tr("图标栏"));
        } else if builtin(row) == Some(DIVIDER) {
            label = format!("────  {label}  ────");
        } else if matches!(row.action, Action::Custom(_)) {
            label = format!("{}  ·  {label}", tr("自定义命令"));
        }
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
        for id in [333, 344] {
            if let Ok(child) = GetDlgItem(Some(hwnd), id) {
                let _ = SetWindowSubclass(child, Some(editor_child), id as usize, hwnd.0 as usize);
            }
        }
        let _ = SetWindowTextW(hwnd, PCWSTR(wide(tr("自定义右键菜单")).as_ptr()));
        for (id, text) in [
            (331, "右键位置"),
            (334, "上移"),
            (335, "下移"),
            (336, "添加命令…"),
            (337, "编辑命令…"),
            (338, "移除命令"),
            (339, "恢复此组默认"),
            (341, "添加分隔线"),
            (343, "首屏预览"),
            (345, "添加到“打开方式”"),
            (
                340,
                "拖动或按 Alt+↑ / ↓ 排序，空格切换显示。预览包含条件命令，实际菜单按选中内容和隐藏规则显示。",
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
            &[1, 2, 334, 335, 336, 337, 338, 339, 341, 342, 345],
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
        PREVIEW_DRAG => {
            let pt = POINT {
                x: x_lparam(lp.0),
                y: y_lparam(lp.0),
            };
            if let Some(index) = preview_hit(&state.preview, pt) {
                report_list::select(list, index);
                unsafe {
                    SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(index)), None);
                    SetCapture(hwnd);
                }
                if unsafe { GetCapture() } == hwnd {
                    state.drag = Some(index);
                }
                let group = state.group;
                buttons(hwnd, group.rows(&mut state.layouts), Some(index));
            }
            1
        }
        WM_DRAWITEM if wp.0 == 344 && lp.0 != 0 => {
            let draw = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
            let dark = state.dark;
            let group = state.group;
            let rows = group.rows(&mut state.layouts);
            let entries = rows
                .iter()
                .map(|row| {
                    let id = match &row.action {
                        Action::Builtin(key) => key.clone(),
                        Action::Custom(_) => "zsdesk.custom".to_owned(),
                        Action::OpenWith(_) => "@openwith".to_owned(),
                    };
                    (id, row_label(row), row.hidden)
                })
                .collect::<Vec<_>>();
            state.preview = zsdesk_windows::shell::menu::paint_menu_preview(
                draw.hDC,
                draw.rcItem,
                unsafe { GetDpiForWindow(hwnd) }.max(96),
                dark,
                &entries,
                state.drop_at.or_else(|| report_list::selected(list)),
                state.hide_shortcuts,
            )
            .unwrap_or_default();
            1
        }
        WM_MOUSEMOVE if state.drag.is_some() => {
            let to = drop_target(hwnd, list, &state, lp);
            if state.drop_at != to {
                state.drop_at = to;
                drop_hint(list, to);
                if let Ok(preview) = unsafe { GetDlgItem(Some(hwnd), 344) } {
                    let _ = unsafe { InvalidateRect(Some(preview), None, false) };
                }
                if let Some(i) = to {
                    unsafe {
                        SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(i)), None);
                    }
                }
            }
            1
        }
        WM_LBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED if state.drag.is_some() => {
            let from = state.drag.take().unwrap();
            state.drop_at = None;
            drop_hint(list, None);
            if unsafe { GetCapture() } == hwnd {
                let _ = unsafe { ReleaseCapture() };
            }
            if msg == WM_LBUTTONUP {
                if let Some(to) = drop_target(hwnd, list, &state, lp) {
                    let group = state.group;
                    let rows = group.rows(&mut state.layouts);
                    if let Some(next) = drag_row(rows, from, to) {
                        populate(hwnd, list, rows, next);
                    }
                }
            }
            1
        }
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
            if header.hwndFrom == list && header.code == LVN_BEGINDRAG {
                let event = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                if let Ok(index) = usize::try_from(event.iItem) {
                    unsafe {
                        SetCapture(hwnd);
                    }
                    if unsafe { GetCapture() } == hwnd {
                        state.drag = Some(index);
                    }
                }
                return 1;
            }
            if header.hwndFrom == list && header.code == LVN_KEYDOWN {
                let key = unsafe { (*(lp.0 as *const NMLVKEYDOWN)).wVKey };
                let id = if key == VK_DELETE.0 {
                    Some(338)
                } else if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 && key == VK_UP.0 {
                    Some(334)
                } else if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 && key == VK_DOWN.0 {
                    Some(335)
                } else {
                    None
                };
                if let Some(id) = id {
                    post(hwnd, WM_COMMAND, id, 0);
                    return 1;
                }
            }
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
            if id == 2 && state.drag.take().is_some() {
                state.drop_at = None;
                drop_hint(list, None);
                if unsafe { GetCapture() } == hwnd {
                    let _ = unsafe { ReleaseCapture() };
                }
                return 1;
            }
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
                (345, _) if group == Group::Files && rows.len() < 512 => {
                    let path = match choose_program(hwnd) {
                        Ok(Some(path)) => path,
                        Ok(None) => return 1,
                        Err(e) => {
                            unsafe {
                                MessageBoxW(
                                    Some(hwnd),
                                    PCWSTR(wide(&e.to_string()).as_ptr()),
                                    PCWSTR(wide(tr("打开方式")).as_ptr()),
                                    MB_OK | MB_ICONERROR,
                                );
                            };
                            return 1;
                        }
                    };
                    if let Some(i)=rows.iter().position(|r|matches!(&r.action,Action::OpenWith(old) if crate::explorer_forwarder::same_path(old,&path))) {
                        rows[i].hidden=false;i
                    } else {
                        let at=rows.iter().rposition(|r|builtin(r)==Some("openas")||matches!(r.action,Action::OpenWith(_))).map_or(rows.len(),|i|i+1);
                        rows.insert(at,Row{action:Action::OpenWith(path),hidden:false});at
                    }
                }
                (341, _) if rows.len() < 512 => {
                    let i = selected.map_or(rows.len(), |i| i + 1);
                    rows.insert(i, separator());
                    i
                }
                (342, Some(i)) if builtin(&rows[i]).is_some_and(toolbar) => {
                    let was = in_toolbar(&rows[i]);
                    let key = builtin(&rows[i]).unwrap().to_owned();
                    rows[i].action = Action::Builtin(if was { format!("{ROW}{key}") } else { key });
                    let to = rows
                        .iter()
                        .filter(|r| in_toolbar(r))
                        .count()
                        .saturating_sub(usize::from(!was));
                    move_row(rows, i, to).unwrap_or(i)
                }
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
                        let at = selected
                            .map_or(rows.len(), |i| i + 1)
                            .max(rows.iter().take_while(|r| in_toolbar(r)).count());
                        rows.insert(
                            at,
                            Row {
                                action: Action::Custom(current),
                                hidden: false,
                            },
                        );
                        at
                    } else {
                        let Some(i) = selected else {
                            return 1;
                        };
                        rows[i].action = Action::Custom(current);
                        i
                    }
                }
                (338, Some(i))
                    if matches!(rows[i].action, Action::Custom(_) | Action::OpenWith(_))
                        || builtin(&rows[i]) == Some(DIVIDER)
                        || builtin(&rows[i]).and_then(shell_binding).is_some() =>
                {
                    rows.remove(i);
                    i
                }
                (339, _) => {
                    if rows
                        .iter()
                        .any(|row| matches!(row.action, Action::Custom(_) | Action::OpenWith(_)))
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
        let answer = edit(HWND::default(), layouts, false);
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
        unsafe {
            OleInitialize(None)?;
        }
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { OleUninitialize() };
            }
        }
        let _apt = Apartment;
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
            if let Some(out) = std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT") {
                use windows::Win32::{
                    Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory},
                    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
                };
                let factory: IWICImagingFactory = unsafe {
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                }?;
                let mut bounds = RECT::default();
                unsafe {
                    GetWindowRect(hwnd, &mut bounds)?;
                }
                bounds.right -= bounds.left;
                bounds.bottom -= bounds.top;
                let surface =
                    Surface::new(bounds.right, bounds.bottom).context("dialog surface")?;
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_PRINT,
                        Some(WPARAM(surface.dc.0 as usize)),
                        Some(LPARAM(
                            (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND | PRF_NONCLIENT) as isize,
                        )),
                    );
                    let _ = windows::Win32::Graphics::Gdi::GdiFlush();
                }
                let pixels = unsafe {
                    std::slice::from_raw_parts_mut(surface.bits, surface.pixel_bytes() as usize)
                };
                for p in pixels.chunks_exact_mut(4) {
                    p[3] = 255;
                }
                thumbnail_regression::png(
                    &factory,
                    &PathBuf::from(out).join("menu-editor.png"),
                    bounds.right as u32,
                    bounds.bottom as u32,
                    pixels,
                )?;
                let preview = unsafe { GetDlgItem(Some(hwnd), 344) }?;
                let point = |index: usize| -> Result<POINT> {
                    let ptr =
                        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Dialog>;
                    let state = unsafe { &*ptr }.borrow();
                    let rect = state
                        .preview
                        .iter()
                        .find(|(i, _)| *i == index)
                        .context("missing preview row")?
                        .1;
                    Ok(POINT {
                        x: (rect.left + rect.right) / 2,
                        y: (rect.top + rect.bottom) / 2,
                    })
                };
                let drag = |from: usize, to: usize| -> Result<()> {
                    let start = point(from)?;
                    let mut end = point(to)?;
                    let pack = |p: POINT| {
                        LPARAM(((p.x as u32 & 65535) | ((p.y as u32 & 65535) << 16)) as isize)
                    };
                    unsafe {
                        ClientToScreen(preview, &mut end).ok()?;
                        ScreenToClient(hwnd, &mut end).ok()?;
                        SendMessageW(preview, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(pack(start)));
                        ensure!(GetCapture() == hwnd, "preview didn't capture");
                        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(pack(end)));
                        SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pack(end)));
                        ensure!(
                            GetCapture() != hwnd && report_list::selected(list) == Some(to),
                            "preview drop"
                        );
                    }
                    Ok(())
                };
                drag(0, 1)?;
                drag(1, 0)?;
            }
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
            click(hwnd, 341);
            ensure!(
                report_list::selected(list) == Some(2),
                "separator inserted below selection"
            );
            click(hwnd, 338);
            report_list::select(list, 1);
            click(hwnd, 342);
            ensure!(report_list::selected(list) == Some(4), "toolbar to body");
            click(hwnd, 342);
            ensure!(report_list::selected(list) == Some(4), "body to toolbar");
            for _ in 0..3 {
                click(hwnd, 334);
            }
            ensure!(
                report_list::selected(list) == Some(1) && !checked(list, 1),
                "icon visibility was lost"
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
        assert_eq!(changed.files[1].action, Action::Builtin("cut".into()));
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
    fn dragging_across_the_icon_row_changes_presentation_not_command_identity() {
        let mut rows = Group::Files.defaults();
        let open = rows
            .iter()
            .position(|r| builtin(r) == Some("open"))
            .unwrap();
        assert_eq!(drag_row(&mut rows, 0, open), Some(open));
        assert_eq!(builtin(&rows[open]), Some("cut"));
        assert!(!in_toolbar(&rows[open]));
        assert_eq!(drag_row(&mut rows, open, 0), Some(0));
        assert!(in_toolbar(&rows[0]));
        assert_eq!(drag_row(&mut rows, open, 0), None);
        assert_eq!(builtin(&rows[open]), Some("open"));
    }

    #[test]
    fn open_with_program_stays_in_the_host_and_uses_a_separate_slot() {
        let mut layouts = QuickMenuLayouts::default();
        let app = Action::OpenWith(PathBuf::from(r"C:\My tools\Viewer.exe"));
        layouts.files.push(Row {
            action: app.clone(),
            hidden: false,
        });
        let mut options = ContextMenuOptions::default();
        assert_eq!(
            prepare(&mut options, layouts.clone(), false, false, true),
            [app]
        );
        assert!(options
            .quick_layout
            .as_ref()
            .unwrap()
            .contains(&DisplayCommand::OpenWith {
                slot: 0,
                label: "Viewer".into()
            }));
        assert!(!serde_json::to_string(&options)
            .unwrap()
            .contains("My tools"));
        assert!(prepare(&mut options, layouts, false, false, false).is_empty());
    }

    #[test]
    fn shell_pins_and_icon_placement_follow_the_target_and_preserve_slots() {
        let mut layouts = QuickMenuLayouts::default();
        let pin = "@shell:edit\t编辑".to_string();
        Group::Files.toggle_pin(&mut layouts, pin.clone());
        assert!(Group::Files.pinned(&layouts, &pin));
        assert!(!Group::Folder.pinned(&layouts, &pin));
        let first = layouts
            .files
            .iter()
            .position(|r| builtin(r) == Some("copy"))
            .unwrap();
        assert_eq!(move_row(&mut layouts.files, first, 0), Some(0));
        assert_eq!(move_row(&mut layouts.files, 0, 999), None);
        layouts.files[0].action = Action::Builtin("@row:copy".into());
        let mut options = ContextMenuOptions::default();
        assert!(prepare(&mut options, layouts.clone(), false, false, true).is_empty());
        let projected = options.quick_layout.unwrap();
        assert!(projected.contains(&DisplayCommand::Builtin("@shell:edit".into())));
        assert!(projected.contains(&DisplayCommand::Builtin("@row:copy".into())));
        assert!(!projected.contains(&DisplayCommand::Builtin("copy".into())));
        Group::Files.toggle_pin(&mut layouts, pin.clone());
        assert!(!Group::Files.pinned(&layouts, &pin));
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
        layouts
            .files
            .iter_mut()
            .find(|r| builtin(r) == Some("properties"))
            .unwrap()
            .hidden = true;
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
            [Action::Custom(command)]
        );
        let projected = options.quick_layout.as_ref().unwrap();
        assert!(matches!(
            projected.get(1),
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
    fn folder_layout_drops_navigation_only_marks_but_keeps_other_choices() {
        let mut rows = vec![
            Row { action: Action::Builtin("zsdesk-folder-pin".into()), hidden: false },
            Row { action: Action::Builtin("opennewtab".into()), hidden: true },
            Row { action: Action::Builtin("zsdesk-color".into()), hidden: false },
        ];
        Group::Folder.complete(&mut rows);
        assert_eq!(builtin(&rows[0]), Some("opennewtab"));
        assert!(rows[0].hidden);
        assert!(rows.iter().any(|r| builtin(r) == Some("pintohome")));
        for layout in [rows, Group::Folder.defaults()] {
            assert!(!layout.iter().any(|r| matches!(
                builtin(r),
                Some("zsdesk-folder-pin" | "zsdesk-color")
            )));
        }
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
