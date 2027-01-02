//! Common actions use the host's validated target. Shell extension discovery
//! starts only when the full menu is requested.
use super::{Mode, Request};
use zsdesk_ui::menus::{self, MenuItemSpec, MenuSpec};
use zsdesk_windows::shell::{file_transfer, menu::{ContextMenuOptions, MenuOutcome, QuickMenuCommand}};

pub(super) fn enabled(request: &Request) -> bool {
    request.options.quick_first && !request.extended && matches!(request.mode, Mode::More | Mode::Background)
}

// Quick-menu paste can stay on the original Shell worker for virtual
// destinations (FTP, ZIP, MTP) or virtual source data. Never reinterpret a
// missing background target as the parent folder of a selected child.
pub(super) fn native_background_paste(request: &Request, physical_clipboard: bool) -> bool {
    request.mode == Mode::Background
        && request.view_context.is_some()
        && request.pidls.len() == 1
        && (!request.file_actions || !physical_clipboard)
}

pub(super) fn result_location(request: &Request) -> bool {
    request.mode == Mode::More && request.pidls.len() == 1
        && request.view_context.as_ref().is_some_and(|context| context.results)
        && file_transfer::paths_from_pidls(&request.pidls).is_ok_and(|paths|
            paths.len() == 1 && paths[0].is_absolute() && paths[0].file_name().is_some() && paths[0].parent().is_some())
}

pub(super) fn selected_kind(request:&Request)->(bool,bool) {
    if request.mode!=Mode::More||request.view_context.is_none()||!request.open||request.pidls.len()!=1{return (false,false);}
    let Ok(paths)=file_transfer::paths_from_pidls(&request.pidls)else{return (false,false)};
    let Some(p)=paths.first()else{return (false,false)};
    let Ok(item)=zsdesk_windows::shell::pidl::item_from_pidl(&request.pidls[0])else{return(false,false)};
    use windows::Win32::System::SystemServices::{SFGAO_FOLDER,SFGAO_STREAM,SFGAO_FILESYSTEM};
    let Ok(attrs)=(unsafe{item.GetAttributes(SFGAO_FOLDER|SFGAO_STREAM|SFGAO_FILESYSTEM)})else{return(false,false)};
    if !attrs.contains(SFGAO_FILESYSTEM){return(false,false);}
    let folder=attrs.contains(SFGAO_FOLDER)&&!attrs.contains(SFGAO_STREAM);
    (folder,!folder&&p.extension().is_some_and(|ext|ext.eq_ignore_ascii_case("exe")))
}
/// Filee accepts both files and directories. Reject a virtual selection as
/// a whole when any item lacks a filesystem path.
pub(super) fn filee_targets(request: &Request) -> bool {
    request.mode == Mode::More && request.view_context.is_some() && request.file_actions
        && !request.pidls.is_empty() && file_transfer::paths_from_pidls(&request.pidls)
            .is_ok_and(|paths| paths.iter().all(|p| p.is_absolute() && p.file_name().is_some()))
}

pub(super) fn specification(request: &Request) -> MenuSpec {
    let background = request.mode == Mode::Background;
    let files = request.file_actions && (background || file_transfer::paths_from_pidls(&request.pidls).is_ok());
    let paste = background && file_transfer::has_paste_content();
    let mut spec=command_menu(&request.options, background, request.pidls.len(), files, request.open, request.rename, paste);
    let (folder,exe)=selected_kind(request);
    let mut at=usize::from(matches!(spec.items.first(),
        Some(MenuItemSpec::Command{command:menus::UiCommand::Custom{id,..},..}) if id=="open"));
    if request.options.filee && files && !background &&
        zsdesk_windows::shell::menu::common_command_visible(&request.options,"zsdesk-filee","用 Filee 转换…") {
        spec.items.insert(at,menus::item(zsdesk_core::i18n::text("用 Filee 转换…"),"zsdesk-filee"));
        at+=1;
    }
    for (verb,label,show) in [("opennewtab","在新标签页中打开",folder),("opennewwindow","在新窗口中打开",folder),
        ("pintostartscreen","固定到“开始”",folder||exe),("taskbarpin","固定到任务栏…",exe)]{
        if show&&zsdesk_windows::shell::menu::common_command_visible(&request.options,verb,label){
            spec.items.insert(at,menus::item(zsdesk_core::i18n::text(label),verb));at+=1;
        }
    }
    if folder {
        if let Some(pin)=crate::quick_access::target(&request.pidls).and_then(|p|crate::quick_access::pinned(&p).ok()){
            let (verb,label)=if pin{("unpinfromhome","从快速访问取消固定")}else{("pintohome","固定到快速访问")};
            if zsdesk_windows::shell::menu::common_command_visible(&request.options,verb,label){
                spec.items.insert(at,menus::item(zsdesk_core::i18n::text(label),verb));at+=1;
            }
        }
    }
    if folder && request.options.pin_folder.is_some() {
        let label=if request.options.pin_folder==Some(true){"取消置顶文件夹"}else{"置顶文件夹"};
        spec.items.insert(at,menus::item(zsdesk_core::i18n::text(label),"zsdesk-folder-pin"));at+=1;
    }
    if folder && request.options.mark_color{
        spec.items.insert(at,menus::item(zsdesk_core::i18n::text("设置颜色标签…"),"zsdesk-color"));
    }
    if result_location(request) {
        let index = usize::from(matches!(spec.items.first(),
            Some(MenuItemSpec::Command { command: menus::UiCommand::Custom { id, .. }, .. }) if id == "open"));
        spec.items.insert(index, menus::item(zsdesk_core::i18n::text("打开所在文件夹"), "reveal-result"));
    }
    if request.folder.is_none(){
        spec.items.retain(|item| !matches!(item, MenuItemSpec::Command{command:menus::UiCommand::Custom{id,..},..} if id=="new-folder"));
    }
    if let Some(layout) = &request.options.quick_layout {
        return apply_layout(spec, layout, files);
    }
    spec
}

/// Only reorder commands that the live Shell target actually permits.
/// Preserve the current action for toggle pairs, and always retain More.
fn apply_layout(mut spec: MenuSpec, layout: &[QuickMenuCommand], files: bool) -> MenuSpec {
    let mut items = Vec::new();
    for action in layout {
        match action {
            QuickMenuCommand::Builtin(key) if key == "@separator" => {
                if matches!(items.last(), Some(MenuItemSpec::Command{..})) {
                    items.push(MenuItemSpec::Separator);
                }
            }
            QuickMenuCommand::Builtin(key) if key != "more" => {
                let key = key.strip_prefix("@row:").unwrap_or(key);
                if let Some(pos) = spec.items.iter().position(|row| matches!(row,
                    MenuItemSpec::Command { command: menus::UiCommand::Custom { id, .. }, .. }
                        if id == key || (key == "pintohome" && id == "unpinfromhome"))) {
                    items.push(spec.items.remove(pos));
                }
            }
            QuickMenuCommand::Custom { slot, label } if files => {
                items.push(menus::item(&label.replace('&', "&&"), &format!("quick-custom-{slot}")));
            }
            _ => {}
        }
    }
    if matches!(items.last(), Some(MenuItemSpec::Command{..})) { items.push(MenuItemSpec::Separator); }
    items.push(menus::item(zsdesk_core::i18n::text("完整右键菜单…"), "more"));
    menus::menu(items)
}

fn command_menu(options: &ContextMenuOptions, background: bool, count: usize, files: bool, open: bool, rename: bool, paste: bool) -> MenuSpec {
    let mut commands = Vec::new();
    for (available, verb, caption) in [
        (!background && count == 1 && open, "open", "打开"),
        (!background && files, "cut", "剪切"),
        (!background && files, "copy", "复制"),
        (background && files, "new-folder", "新建文件夹"),
        (paste, "paste", "粘贴"),
        (!background && count == 1 && files && rename, "rename", "重命名"),
        (!background && files, "delete", "删除"),
        (true, "properties", "属性"),
    ] {
        let label=zsdesk_core::i18n::text(caption);
        if available && zsdesk_windows::shell::menu::common_command_visible(options,verb,label) {
            commands.push(menus::item(label,verb));
        }
    }
    if !commands.is_empty() { commands.push(MenuItemSpec::Separator); }
    commands.push(menus::item(zsdesk_core::i18n::text("完整右键菜单…"),"more"));
    menus::menu(commands)
}

pub(super) fn outcome(id: &str) -> Option<MenuOutcome> {
    if let Some(slot) = id.strip_prefix("quick-custom-") {
        return slot.parse().ok().map(MenuOutcome::QuickCommand);
    }
    Some(match id {
        "zsdesk-filee" => MenuOutcome::Filee,
        "open" => MenuOutcome::Open,
        "opennewtab"=>MenuOutcome::NewTabHere,
        "opennewwindow"=>MenuOutcome::NewWindowHere,
        "pintostartscreen"=>MenuOutcome::PinInExplorer,
        "taskbarpin"=>MenuOutcome::PinTaskbar,
        "zsdesk-folder-pin"=>MenuOutcome::ToggleFolderPin,
        "zsdesk-color"=>MenuOutcome::MarkColor,
        "reveal-result" => MenuOutcome::RevealResult,
        "cut" => MenuOutcome::Cut,
        "copy" => MenuOutcome::Copy,
        "paste" => MenuOutcome::Paste,
        "rename" => MenuOutcome::Rename,
        "delete" => MenuOutcome::Delete { permanent:false },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zsdesk_ui::menus::UiCommand;

    fn ids(spec: MenuSpec) -> Vec<String> {
        spec.items.into_iter().filter_map(|row| match row {
            MenuItemSpec::Command { command: UiCommand::Custom { id,.. },.. } => Some(id),
            _ => None,
        }).collect()
    }

    #[test]
    fn quick_first_results_offer_reveal_only_for_one_real_item() -> anyhow::Result<()> {
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
        use crate::context_menu_process::MenuViewContext;
        unsafe { OleInitialize(None) }?;
        struct Com;
        impl Drop for Com { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
        let _com = Com;
        let path = std::env::current_exe()?;
        let id = zsdesk_windows::shell::pidl::location_pidl(
            &zsdesk_core::model::explorer::ShellLocation::Path(path)).unwrap();
        let mut request = Request {
            english: None, token: "query".into(), session: "test".into(), ordinal: 1,
            parent: 1, parent_created: 1, owner: 1, point: [0, 0], pidls: vec![id.clone()],
            folder: None, options: Default::default(), rename: true, open: true,
            file_actions: true, mode: Mode::More, extended: false, layout: None, probe: None,
            view_context: Some(MenuViewContext { results: true, folder: None, keyboard: false, f10: false }),
        };
        request.options.quick_first = true;
        assert_eq!(ids(specification(&request))[1], "reveal-result");
        assert!(filee_targets(&request));
        assert!(!ids(specification(&request)).contains(&"zsdesk-filee".into()));
        request.options.filee = true;
        assert!(ids(specification(&request)).contains(&"zsdesk-filee".into()));
        let exe_commands=ids(specification(&request));
        assert!(exe_commands.contains(&"taskbarpin".into()));
        assert!(!exe_commands.contains(&"paste".into()));
        let parent = std::env::temp_dir();
        let dir=zsdesk_windows::shell::pidl::location_pidl(&zsdesk_core::model::explorer::ShellLocation::Path(parent)).unwrap();
        request.pidls=vec![dir.clone(),id.clone()];
        assert!(filee_targets(&request));
        request.pidls=vec![dir];
        assert!(filee_targets(&request));
        assert!(ids(specification(&request)).contains(&"zsdesk-filee".into()));
        request.options.filee = false;
        let commands=ids(specification(&request));
        assert!(commands.contains(&"opennewtab".into())&&commands.contains(&"opennewwindow".into()));
        assert_eq!(outcome("opennewtab"),Some(MenuOutcome::NewTabHere));
        assert_eq!(outcome("opennewwindow"),Some(MenuOutcome::NewWindowHere));
        request.pidls=vec![id.clone()];
        assert_eq!(outcome("reveal-result"), Some(MenuOutcome::RevealResult));
        request.pidls.push(id);
        assert!(!ids(specification(&request)).contains(&"reveal-result".into()));
        request.pidls.pop();
        assert!(!native_background_paste(&request, false));
        request.mode = Mode::Background;
        assert!(!filee_targets(&request));
        assert!(!native_background_paste(&request, true));
        assert!(native_background_paste(&request, false));
        request.file_actions = false;
        assert!(native_background_paste(&request, true));
        request.view_context = None;
        assert!(!native_background_paste(&request, false));
        assert!(!ids(specification(&request)).contains(&"reveal-result".into()));
        Ok(())
    }

    #[test]
    fn custom_page_preserves_availability_and_cannot_hide_the_full_menu() {
        let base = || command_menu(&ContextMenuOptions::default(), false, 2, true, true, true, false);
        let mut layout = ["delete","open","copy","copy","nonexistent","more"].map(|id| QuickMenuCommand::Builtin(id.into())).to_vec();
        layout.insert(1, QuickMenuCommand::Custom { slot: 3, label: "A & B".into() });
        assert_eq!(ids(apply_layout(base(), &layout, true)), ["delete","quick-custom-3","copy","more"]);
        assert_eq!(ids(apply_layout(base(), &layout, false)), ["delete","copy","more"]);
        let empty = apply_layout(base(), &[], true);
        assert_eq!(empty.items.len(), 1);
        assert_eq!(ids(empty), ["more"]);
        assert_eq!(outcome("quick-custom-3"), Some(MenuOutcome::QuickCommand(3)));
        assert_eq!(outcome("quick-custom--1"), None);
        assert_eq!(outcome("zsdesk-filee"), Some(MenuOutcome::Filee));
    }

    #[test]
    fn common_page_respects_targets_and_visibility() {
        let mut options=ContextMenuOptions::default();
        options.hidden_verbs.push("copy".into());
        let multi=ids(command_menu(&options,false,2,true,true,true,false));
        assert_eq!(multi,["cut","delete","properties","more"]);
        let folder=ids(command_menu(&options,true,1,true,false,false,true));
        assert_eq!(folder,["new-folder","paste","properties","more"]);
        let virtual_item=ids(command_menu(&options,false,1,false,false,false,false));
        assert_eq!(virtual_item,["properties","more"]);
        assert!(outcome("more").is_none() && outcome("properties").is_none());
    }
}
