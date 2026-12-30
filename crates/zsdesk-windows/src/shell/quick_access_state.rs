//! One read-only source of truth for the sidebar, menus and change detection.
use windows::{
    core::{Interface, BSTR},
    Win32::{
        System::Variant::{VARIANT, VT_EMPTY, VT_NULL},
        UI::Shell::{FolderItem, FolderItem2},
    },
};

pub fn quick_access_pin_state(item: &FolderItem) -> Option<bool> {
    let property = unsafe {
        item.cast::<FolderItem2>()
            .and_then(|i| i.ExtendedProperty(&BSTR::from("System.Home.IsPinned")))
    }
    .ok();
    // Variant conversion accepts VT_EMPTY as false on some providers. An
    // absent flag must fall through to the folder's verbs, not mean "unpinned".
    if let Some(state) = property
        .as_ref()
        .filter(|v| !matches!(v.vt(), VT_EMPTY | VT_NULL))
        .and_then(|v| bool::try_from(v).ok())
    {
        return Some(state);
    }
    let verbs = unsafe { item.Verbs() }.ok()?;
    for index in 0..unsafe { verbs.Count() }.ok()?.clamp(0, 256) {
        let Ok(name) = (unsafe { verbs.Item(&VARIANT::from(index)).and_then(|v| v.Name()) }) else {
            continue;
        };
        if let Some(state) = label_state(&name.to_string()) {
            return Some(state);
        }
    }
    None
}

fn label_state(text: &str) -> Option<bool> {
    let text = text
        .split('\t')
        .next()?
        .split(['(', '（'])
        .next()?
        .replace(['&', '“', '”', '"', ' ', '「', '」'], "")
        .to_lowercase();
    match text.as_str() {
        "从快速访问取消固定"
        | "从快速访问中取消固定"
        | "從快速存取取消釘選"
        | "從快速存取中取消釘選"
        | "unpinfromquickaccess" => Some(true),
        "固定到快速访问" | "釘選到快速存取" | "pintoquickaccess" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pin_labels_never_choose_delete_or_unrelated_targets() {
        assert_eq!(label_state("从“快速访问”取消固定(&Q)"), Some(true));
        assert_eq!(label_state("Pin to Quick access"), Some(false));
        for label in [
            "从快速访问中删除",
            "删除",
            "固定到开始",
            "Pin to taskbar",
            "remove from recent",
        ] {
            assert_eq!(label_state(label), None);
        }
    }
}
