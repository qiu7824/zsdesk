//! One confirmation per close gesture, including the last tab of a window.
use super::*;
use windows::Win32::Graphics::Gdi::{GetStockObject, SetDCBrushColor, DC_BRUSH};
use zsdesk_core::{i18n::text, model::explorer::ExplorerUi};

pub(super) const LAST_TAB: u32 = WM_APP + 194;
pub(crate) const DIALOG_ID: u16 = 270;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Tabs(usize),
    LastTab,
    Window,
    Transfer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    Tabs(usize),
    Window(usize),
}

fn prompt(ui: &ExplorerUi, action: Action, visible: usize) -> Option<Prompt> {
    match action {
        Action::Window | Action::LastTab if ui.confirm_close_window => Some(Prompt::Window(visible)),
        Action::LastTab if ui.confirm_close_tab => Some(Prompt::Tabs(1)),
        Action::Tabs(n) if n > 0 && ui.confirm_close_tab => Some(Prompt::Tabs(n)),
        _ => None,
    }
}

impl Prompt {
    fn labels(self) -> (&'static str, String) {
        match self {
            Self::Tabs(1) => (text("关闭标签页"), text("要关闭这个标签页吗？").into()),
            Self::Tabs(n) => (text("关闭多个标签页"), zsdesk_core::tr_format!("要关闭这 {} 个标签页吗？", n)),
            Self::Window(1) => (text("关闭窗口"), text("要关闭这个窗口吗？").into()),
            Self::Window(n) => (text("关闭窗口"), zsdesk_core::tr_format!("关闭此窗口中的 {} 个标签页？", n)),
        }
    }
}

impl WindowState {
    pub(super) fn is_last_window_tab(&self, id: u64) -> bool {
        self.session.ui.close_window_on_last_tab && !self.has_other_pane_tabs()
            && matches!(self.session.tabs.as_slice(), [tab] if tab.id == id && !tab.locked)
    }

    pub(super) fn allow_close(&mut self, action: Action) -> bool {
        if self.picker.is_some() || self.session_ending || crate::runtime::exiting() {
            return true;
        }
        let other = if self.has_other_pane_tabs() { self.session.secondary_pane.tabs.len() } else { 0 };
        let Some(question) = prompt(&self.session.ui, action, self.session.tabs.len() + other) else {
            return true;
        };
        let (caption, message) = question.labels();
        let state = Dialog {
            palette: self.palette, caption, message, buttons: Default::default(),
            contrast: theme::high_contrast(),
        };
        let result = unsafe {
            DialogBoxParamW(None, PCWSTR(DIALOG_ID as *const u16), Some(self.hwnd),
                Some(procedure), LPARAM(&state as *const _ as isize))
        };
        if result == -1 {
            diagnostics::record("window", "close-dialog", Some(windows::core::Error::from_thread().code().0));
            self.show_message(text("无法显示关闭提示，已取消关闭").into());
        }
        result == IDOK.0 as isize
    }
}

struct Dialog {
    palette: Palette,
    caption: &'static str,
    message: String,
    buttons: Rc<crate::utility_panel::DialogButtons>,
    contrast: bool,
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0); }
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Dialog;
    if ptr.is_null() { return 0; }
    // DialogBoxParamW owns the modal loop. The immutable state outlives that call.
    let state = unsafe { &*ptr };
    match msg {
        WM_INITDIALOG => {
            theme::set_dark_frame(hwnd, !state.contrast && state.palette.mode == Mode::Dark);
            theme::round_corners(hwnd, false);
            let _ = unsafe { SetWindowTextW(hwnd, pcwstr(&wide(state.caption))) };
            state.buttons.appearance(state.palette, unsafe { GetDpiForWindow(hwnd) });
            for (id, label) in [(271, state.message.as_str()), (IDOK.0, text("关闭")), (IDCANCEL.0, text("取消"))] {
                let _ = unsafe { SetDlgItemTextW(hwnd, id, pcwstr(&wide(label))) };
                if !state.contrast && id != 271 {
                    if let Ok(button) = unsafe { GetDlgItem(Some(hwnd), id) } {
                        let _ = state.buttons.attach(button, id);
                    }
                }
            }
            // Cancel is first in the template and owns the default Enter action.
            1
        }
        WM_DPICHANGED => {
            state.buttons.appearance(state.palette, (wp.0 & 0xffff) as u32);
            0
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN if !state.contrast => {
            let dc = HDC(wp.0 as *mut _);
            let background = COLORREF(colorref(state.palette.layer));
            unsafe {
                SetTextColor(dc, COLORREF(colorref(state.palette.text)));
                SetBkColor(dc, background);
                SetDCBrushColor(dc, background);
                GetStockObject(DC_BRUSH).0 as isize
            }
        }
        WM_COMMAND if (wp.0 >> 16) == BN_CLICKED as usize => {
            let id = (wp.0 & 0xffff) as i32;
            if id != IDOK.0 && id != IDCANCEL.0 { return 0; }
            let _ = unsafe { EndDialog(hwnd, id as isize) };
            1
        }
        WM_CLOSE => {
            let _ = unsafe { EndDialog(hwnd, IDCANCEL.0 as isize) };
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_prompt_matrix_includes_last_tab_and_transfers() {
        for tab in [false, true] {
            for window in [false, true] {
                let ui = ExplorerUi { confirm_close_tab: tab, confirm_close_window: window, ..Default::default() };
                for n in [1, 3, 7] {
                    assert_eq!(prompt(&ui, Action::Tabs(n), 8), tab.then_some(Prompt::Tabs(n)));
                    assert_eq!(prompt(&ui, Action::Window, n), window.then_some(Prompt::Window(n)));
                }
                assert_eq!(prompt(&ui, Action::LastTab, 1),
                    window.then_some(Prompt::Window(1)).or(tab.then_some(Prompt::Tabs(1))));
                assert_eq!(prompt(&ui, Action::Transfer, 1), None);
                assert_eq!(prompt(&ui, Action::Tabs(0), 2), None);
            }
        }
    }

    #[test]
    fn stale_last_tab_requests_cannot_close_another_tab() {
        let mut session = ExplorerSession::default();
        session.ui.close_window_on_last_tab = true;
        let mut state = WindowState::new(session, PathBuf::from("tab-check.json"), None, false);
        assert!(state.is_last_window_tab(1));
        assert!(!state.is_last_window_tab(2));
        state.session.tabs[0].locked = true;
        assert!(!state.is_last_window_tab(1));
        state.session.tabs[0].locked = false;
        state.session.tabs.push(ExplorerTab::new(2, ShellLocation::ThisPc));
        assert!(!state.is_last_window_tab(1));
    }

    #[test]
    fn counts_and_singular_labels_follow_language() {
        let _en = zsdesk_core::i18n::Scope::english(true);
        assert_eq!(Prompt::Window(1).labels().1, "Close this window?");
        assert_eq!(Prompt::Tabs(1).labels().1, "Close this tab?");
        assert_eq!(Prompt::Tabs(2).labels().1, "Close these 2 tabs?");
        assert_eq!(Prompt::Window(4).labels().1, "Close all 4 tabs in this window?");
    }

    #[test]
    fn linked_binary_contains_confirmation_dialog() {
        let resource = unsafe {
            windows::Win32::System::LibraryLoader::FindResourceW(None, PCWSTR(DIALOG_ID as *const u16), RT_DIALOG)
        };
        assert!(!resource.is_invalid());
    }
}
