use super::*;
use windows::Win32::UI::Shell::{
    SHChangeNotify, SHCNE_RENAMEFOLDER, SHCNF_FLUSHNOWAIT, SHCNF_PATHW,
};

fn wait_for(runner: &Runner, target: &Path, other: Option<&Path>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        pump(runner.hwnd, 25);
        let slot = runner.slot.borrow();
        let state = slot.as_ref().context("window closed")?;
        let ready = |browser: &Option<ExplorerBrowserHost>, expected: &Path| {
            browser
                .as_ref()
                .and_then(|b| unsafe { b.current_view() }.ok())
                .and_then(|v| zsdesk_windows::shell::file_transfer::folder_path(&v).ok())
                .is_some_and(|p| crate::explorer_forwarder::same_path(&p, expected))
        };
        if state.pending.is_none()
            && state.queued.is_none()
            && state.shown_tab == Some(state.session.active_tab().id)
            && state.current_location().as_path() == Some(target)
            && ready(&state.browser, target)
            && other.is_none_or(|expected| {
                state.other_pane.ready_for_columns() && ready(&state.other_pane.browser, expected)
            })
        {
            return Ok(());
        }
        ensure!(Instant::now()<deadline,"rename did not settle: expected={target:?}, actual={:?}, pending={}, queued={}, status={}",
            state.current_location(),state.pending.is_some(),state.queued.is_some(),state.status);
    }
}

#[test]
#[ignore = "Private desktop, renamed local folders, split views and restored tab history"]
fn native_external_folder_rename_preserves_tabs_and_both_panes() -> Result<()> {
    isolated_navigation("external-folder-rename", |root| {
        unsafe {
            OleInitialize(None)?;
        }
        let _apartment = Apartment;
        let root = root.join(format!("run-{}", std::process::id()));
        let runner = create(&root)?;
        let old = root.join("第一层 中文");
        let new = root.join("管理器重命名");
        let child = old.join("子目录");
        fs::create_dir(&child)?;
        fs::write(child.join("实际文件.txt"), b"rename test")?;
        go(&runner, &child)?;
        {
            let mut slot = runner.slot.borrow_mut();
            let s = slot.as_mut().unwrap();
            s.session.tabs[0].locked = true;
            unsafe {
                s.fresh_tab(ShellLocation::Path(old.clone()));
            }
        }
        wait_for(&runner, &old, None)?;
        // Keep the descendant in an inactive tab. A live DefView directory
        // monitor below the rename target prevents the rename on Windows.
        {
            let mut slot = runner.slot.borrow_mut();
            let s = slot.as_mut().unwrap();
            s.session.ui.dual_pane = true;
            s.ensure_dual_pane();
        }
        wait_for(&runner, &old, Some(&old))?;
        pump(runner.hwnd, 500);
        let old_source = runner.slot.borrow().as_ref().unwrap().browser_source;
        fs::rename(&old, &new).context("rename directory displayed in both panes")?;
        let before = wide(&old.to_string_lossy());
        let after = wide(&new.to_string_lossy());
        unsafe {
            SHChangeNotify(
                SHCNE_RENAMEFOLDER,
                SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
                Some(before.as_ptr().cast()),
                Some(after.as_ptr().cast()),
            );
        }
        let moved = new.join("子目录");
        wait_for(&runner, &new, Some(&new))?;
        {
            let mut slot = runner.slot.borrow_mut();
            let s = slot.as_mut().unwrap();
            ensure!(s.session.tabs.len() == 2 && s.session.tabs[0].locked);
            ensure!(s.session.tabs[0].current().as_path() == Some(moved.as_path()));
            ensure!(s.browser_source != old_source);
            // A late failure from the retired view cannot undo the rename.
            post(s.hwnd, WM_SHELL_NAVIGATION_FAILED, old_source, 0);
            unsafe {
                s.select_tab(0);
            }
        }
        wait_for(&runner, &moved, Some(&new))?;
        unsafe {
            runner.slot.borrow_mut().as_mut().unwrap().travel(true);
        }
        wait_for(&runner, &new, Some(&new))?;
        unsafe {
            runner.slot.borrow_mut().as_mut().unwrap().travel(false);
        }
        wait_for(&runner, &moved, Some(&new))?;
        // Simulate a manager using a raw filesystem call. Recreate the old
        // name immediately. No Shell message, focus change or mouse input.
        let final_name = new.join("原始 API 改名");
        fs::rename(&moved, &final_name).context("rename active directory by raw API")?;
        fs::create_dir(&moved)?;
        wait_for(&runner, &final_name, Some(&new))?;
        let endpoint = folder_text(runner.hwnd)?;
        ensure!(
            crate::explorer_forwarder::same_path(Path::new(&endpoint), &final_name),
            "wrong Listary path"
        );
        pump(runner.hwnd, 550);
        let saved = storage::load(&runner.slot.borrow().as_ref().unwrap().config_path)?;
        ensure!(saved.current_location().as_path() == Some(final_name.as_path()));
        Ok(
            serde_json::json!({"shell_rename":true,"parent_and_inactive_tab":true,"both_panes":true,
            "history":true,"raw_rename_with_reused_name":true,"session_persisted":true}),
        )
    })
}
