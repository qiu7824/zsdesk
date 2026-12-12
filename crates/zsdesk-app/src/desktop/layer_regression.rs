//! Check native hit testing at the moment the desktop or a dialog changes order.
use super::*;
use anyhow::{Context,Result,ensure};
use std::{ffi::c_void,thread,fs};
use windows::{core::w,Win32::{Foundation::HINSTANCE,System::{LibraryLoader::GetModuleHandleW,Ole::{OleInitialize,OleUninitialize}}}};
use super::super::layer;

#[link(name="user32")]unsafe extern "system"{
    fn CreateDesktopW(name:*const u16,device:*const u16,mode:*const c_void,flags:u32,access:u32,attributes:*const c_void)->*mut c_void;
    fn SetThreadDesktop(desktop:*mut c_void)->i32;
    fn CloseDesktop(desktop:*mut c_void)->i32;
}

struct Window(HWND);
impl Drop for Window { fn drop(&mut self) { let _ = unsafe { DestroyWindow(self.0) }; } }
fn app_window(instance: HINSTANCE, owner: Option<HWND>, rect: RECT) -> Result<Window> {
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOACTIVATE, w!("ZSDesk.Layer.Application"), None,
        WS_POPUP, rect.left, rect.top, rect.right-rect.left, rect.bottom-rect.top,
        owner, None, Some(instance), None) }?;
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    Ok(Window(hwnd))
}

fn exercise(root: &Path) -> Result<serde_json::Value> {
    unsafe { OleInitialize(None)?; }
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
    let _apartment = Apartment;
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let mut shell = layer::fixture::Desktop::new()?;
    let fence_class: Vec<u16> = FENCE_CLASS.encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(crate::desktop::fence_proc), hInstance:instance,
            lpszClassName: PCWSTR(fence_class.as_ptr()), ..Default::default() });
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(layer::fixture::procedure), hInstance:instance,
            lpszClassName: w!("ZSDesk.Layer.Application"), ..Default::default() });
    }
    let mut config = DesktopConfig::default();
    config.settings.organize = false;
    config.settings.icons_hidden_by_zsdesk = false;
    config.settings.hide_tray = true;
    let mut group = Fence::new(1, "Group", FenceSource::Desktop,
        Placement { x: 72, y: 64, width: 260, height: 180, ..Default::default() });
    group.collapsed = true;
    let initial = to_screen(&group.placement, true);
    config.fences.push(group);
    let mut host = DesktopHost::new(HWND::default(),root.join("profile/desktop-fences.json"),
        root.join("profile/explorer-session.json"),config,Gfx::new("Segoe UI")?);
    host.desktop_test_entries = Some(Vec::new());
    host.bind_desktop_view();
    let fence = host.fences[host.win_index(1).context("initial fence")?].hwnd;
    let point = POINT { x: initial.left+40, y: initial.top+14 };
    ensure!(unsafe { GetParent(fence) }? == shell.view && unsafe { GetAncestor(fence, GA_ROOT) } == shell.root,
        "painted fence escaped the Shell subtree");
    ensure!(host.fences[0].window_rect() == initial, "nonzero parent origin displaced the fence");
    ensure!(layer::under_pointer(fence, point), "visible layered child did not receive hit testing");
    let application = app_window(instance, None, initial)?;
    let hit = || unsafe { WindowFromPoint(point) };
    ensure!(hit() == application.0 && !layer::under_pointer(fence, point), "application did not cover the fence");

    // Inspect the transition itself without pumping a single host event.
    // Moving the desktop back must expose the app in the very first hit test.
    unsafe { SetWindowPos(shell.root, Some(HWND_TOP), 0,0,0,0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?; }
    ensure!(hit() == fence, "Show Desktop did not carry the interactive fence");
    unsafe { SetWindowPos(shell.root, Some(HWND_BOTTOM), 0,0,0,0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?; }
    ensure!(hit() == application.0, "fence covered the application before desktop event processing");
    let about = app_window(instance, Some(application.0), initial)?;
    ensure!(hit() == about.0, "owned dialog did not cover its application");
    drop(about);
    ensure!(hit() == application.0, "dialog dismissal exposed a fence");
    let partial = RECT { left: initial.left + 100, ..initial };
    let peer = app_window(instance, None, partial)?;
    let covered = POINT { x: partial.left + 12, y: point.y };
    let covered_hit = || unsafe { WindowFromPoint(covered) };
    // Returning to another app, a topmost overlay, a minimized peer, or a
    // still-visible strip of desktop must obey the same containment rule.
    for _ in 0..8 {
        unsafe { SetWindowPos(peer.0, Some(HWND_TOPMOST), 0,0,0,0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?; }
        ensure!(covered_hit() == peer.0 && hit() == application.0, "topmost overlay exposed a covered fence");
        let _ = unsafe { ShowWindow(peer.0, SW_HIDE) };
        ensure!(covered_hit() == application.0, "overlay dismissal exposed a covered fence");
        unsafe { SetWindowPos(peer.0, Some(HWND_NOTOPMOST), 0,0,0,0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)?; }
        let _ = unsafe { ShowWindow(application.0, SW_SHOWMINNOACTIVE) };
        ensure!(hit() == fence && covered_hit() == peer.0, "partly exposed desktop lost local occlusion");
        let _ = unsafe { ShowWindow(application.0, SW_SHOWNOACTIVATE) };
        ensure!(hit() == application.0, "application restore exposed the fence before any host event");
    }
    drop(peer);
    host.peek(1, true);
    ensure!(hit() == application.0 && host.fences[0].peek, "hover expansion escaped the desktop subtree");
    host.peek_check_observed(1,point,false);
    ensure!(!host.fences[0].peek, "covered fence retained a hover preview");
    drop(application);
    ensure!(hit() == fence && host.fences[0].window_rect() == initial, "fence hit position drifted after repaint");

    host.toggle_hidden();
    unsafe { DestroyWindow(shell.view)?; }
    host.bind_desktop_view();
    ensure!(!unsafe { IsWindow(Some(fence)) }.as_bool() && host.create_window(1,false).is_err(),
        "fence survived its parent or fell back to a top-level popup");
    shell.replace_view()?;
    host.bind_desktop_view();
    let rebuilt = &host.fences[host.win_index(1).context("rebuilt fence")?];
    ensure!(unsafe { GetParent(rebuilt.hwnd) }? == shell.view && !unsafe { IsWindowVisible(rebuilt.hwnd) }.as_bool(),
        "replacement view lost the saved hidden state");
    host.toggle_hidden();
    ensure!(hit() == host.fences[0].hwnd && host.fences[0].window_rect() == initial, "replacement view lost placement");
    host.shutdown();
    Ok(serde_json::json!({"child_of_desktop_view":true, "immediate_taskbar_restore":true,
        "immediate_owned_dialog_close":true, "show_desktop_hit":true, "covered_hover_collapses":true,
        "offset_parent_geometry":true, "shell_view_recreated":true, "hidden_state_preserved":true,
        "partial_desktop_occlusion":true, "minimize_restore_and_overlay_cycles":8}))
}

#[test]
#[ignore="Private desktop Z-order regression; requires ZSDESK_NATIVE_TEST_OUTPUT"]
fn native_desktop_layer_survives_overlay_cancel_and_app_switch()->Result<()>{
    let output=PathBuf::from(std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").context("output")?).join("desktop-layer");
    ensure!(output.is_absolute(),"absolute fixture root required");fs::create_dir_all(&output)?;
    let name:Vec<u16>=format!("ZSDesk.Layer.{}",std::process::id()).encode_utf16().chain(Some(0)).collect();
    let desktop=unsafe{CreateDesktopW(name.as_ptr(),std::ptr::null(),std::ptr::null(),0,0x000f00ff,std::ptr::null())};
    ensure!(!desktop.is_null(),"private desktop creation failed");let raw=desktop as usize;let target=output.clone();
    let result=thread::spawn(move||{ensure!(unsafe{SetThreadDesktop(raw as *mut c_void)}!=0,"private desktop attach failed");exercise(&target)}).join().map_err(|_|anyhow::anyhow!("layer regression panicked")).and_then(|r|r);
    let closed=unsafe{CloseDesktop(desktop)}!=0;
    let record=serde_json::json!({"state":if result.is_ok()&&closed{"passed"}else{"failed"},"checks":result.as_ref().map_err(|e|format!("{e:#}")),"desktop_closed":closed});
    fs::write(output.join("verification.current.json"),serde_json::to_vec_pretty(&record)?)?;println!("{record}");
    result?;ensure!(closed,"private desktop retained");Ok(())
}
