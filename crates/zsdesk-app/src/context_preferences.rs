//! Application-local context menu preferences shared by Explorer and fences.
use std::path::Path;
use zsdesk_core::model::explorer::{ContextMenuMode,ContextMenuPreferences};
use zsdesk_windows::shell::menu::{ContextMenuOptions,set_context_menu_options};
static SHARED:std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf,ContextMenuPreferences>>>=std::sync::OnceLock::new();
pub fn register(profile:&Path,options:&ContextMenuPreferences){SHARED.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner()).entry(profile.into()).or_insert_with(||options.clone());}
pub fn publish(profile:&Path,options:&ContextMenuPreferences){SHARED.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner()).insert(profile.into(),options.clone());}
pub fn current(profile:&Path)->Option<ContextMenuPreferences>{SHARED.get()?.lock().unwrap_or_else(|e|e.into_inner()).get(profile).cloned()}
pub fn native(options:&ContextMenuPreferences)->ContextMenuOptions {
    let mut hidden=Vec::new();
    for (show,verbs) in [
        (options.show_cut_copy_paste,&["cut","copy","paste","pastelink"][..]),
        (options.show_copy_path,&["copyaspath","copypath"][..]),
        (options.show_rename,&["rename"][..]),(options.show_delete,&["delete"][..]),
        (options.show_properties,&["properties"][..]),(options.show_share,&["share","windows.modernshare"][..]),
        (options.show_new,&["new"][..]),
    ] {if !show {hidden.extend(verbs.iter().map(|v|(*v).to_string()));}}
    hidden.extend(options.hidden_commands.iter().cloned());
    ContextMenuOptions{color_scheme:zsdesk_windows::theme::menu_scheme(),quick_first:options.quick_first,hide_shortcuts:options.hide_shortcuts,pin_folder:None,mark_color:false,native_first_page_apps:Some(options.native_first_page_apps.clone()),modern:modern(options),drawn:modern(options),hidden_verbs:hidden,shown_verbs:options.shown_commands.clone(),show_seven_zip:options.show_seven_zip,show_wps:options.show_wps,..Default::default()}
}
/// Visual style is independent of registered commands and customization rules.
pub fn modern(options:&ContextMenuPreferences)->bool{
    matches!(options.mode,ContextMenuMode::Windows11|ContextMenuMode::DrawnWindows11)
}
pub fn apply_from_profile(profile:&Path){if let Ok(session)=crate::storage::load(profile){set_context_menu_options(native(&session.ui.context_menu));}}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_options_keep_the_requesting_windows_color_scheme() {
        use zsdesk_core::model::explorer::ColorScheme;
        use zsdesk_windows::theme;
        for scheme in [ColorScheme::Dark, ColorScheme::Light, ColorScheme::System] {
            theme::configure_color_scheme(scheme);
            let serialized = serde_json::to_vec(&native(&ContextMenuPreferences::default())).unwrap();
            let options = serde_json::from_slice::<ContextMenuOptions>(&serialized).unwrap();
            assert_eq!(options.color_scheme, scheme);
            let dark = theme::configure_color_scheme(options.color_scheme);
            assert_eq!(theme::menus_dark(), dark);
        }
    }

    #[test]
    fn shortcut_display_survives_profile_and_worker_round_trips() {
        let mut settings:ContextMenuPreferences=serde_json::from_str(r#"{"mode":"windows11"}"#).unwrap();
        assert!(!settings.hide_shortcuts);
        assert!(!serde_json::to_string(&settings).unwrap().contains("hide_shortcuts"));
        settings.hide_shortcuts=true;
        let saved:ContextMenuPreferences=serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        let request:ContextMenuOptions=serde_json::from_slice(&serde_json::to_vec(&native(&saved)).unwrap()).unwrap();
        assert!(request.hide_shortcuts && request.drawn && request.hidden_verbs.is_empty());
    }
    #[test]
    fn only_explicit_quick_first_changes_the_first_page() {
        for mode in [ContextMenuMode::Original,ContextMenuMode::Windows11,ContextMenuMode::DrawnWindows11] {
            for quick_first in [false,true] {
                let options=ContextMenuPreferences{mode,quick_first,..Default::default()};
                assert_eq!(native(&options).quick_first,quick_first);
            }
        }
    }
}
