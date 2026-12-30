use super::*;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

fn sample(runner: &Runner, root: &Path, name: &str) -> Result<()> {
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
    let (w, h, pixels) = thumbnail_regression::capture(&shell)?;
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    thumbnail_regression::png(&factory, &root.join(format!("{name}.png")), w, h, &pixels)?;
    let dark = pixels
        .chunks_exact(4)
        .filter(|p| p[..3].iter().all(|c| *c < 98))
        .count();
    let bright = pixels
        .chunks_exact(4)
        .enumerate()
        .filter(|(i, p)| {
            *i / w as usize > 28
                && *i % w as usize > 32
                && *i % (w as usize) < 240
                && p[..3].iter().all(|c| *c > 145)
        })
        .count();
    println!("{name} {w}x{h} dark={dark} bright={bright}");
    ensure!(dark > (w * h / 2) as usize, "{name} had a light background");
    ensure!(bright > 15, "{name} lost readable file names");
    if name.starts_with("marked") {
        let blue = pixels
            .chunks_exact(4)
            .enumerate()
            .filter(|(i, p)| {
                *i % (w as usize) < 33 && p[0] > 150 && p[0].saturating_sub(p[2]) > 70 && p[1] > 65
            })
            .count();
        ensure!(
            blue > 76,
            "{name} did not paint the folder icon in blue: {blue}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "Private desktop, generated folders and an isolated profile"]
fn native_dark_refresh_pin_and_color_without_setup() -> Result<()> {
    isolated_navigation("dark-refresh", |root| {
        unsafe { OleInitialize(None) }?;
        let _apt = Apartment;
        let runner = create(root)?;
        let parent = root.join("项目");
        let folder = parent.join("重要目录 test");
        fs::create_dir_all(&folder)?;
        for i in 0..9 {
            fs::create_dir_all(parent.join(format!("Folder {i:02} 中文")))?;
        }
        go(&runner, &parent)?;
        let profile = runner.slot.borrow().as_ref().unwrap().config_path.clone();
        {
            let ui = storage::update_shared_ui(&profile, |ui| {
                ui.appearance.color_scheme = zsdesk_core::model::explorer::ColorScheme::Dark;
                ui.folder_pin_bar = false;
                ui.folder_color_marks = false;
                ui.clone()
            })?;
            let mut guard = runner.slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            state.session.ui.appearance = ui.appearance;
            state.apply_theme();
            state.rebuild_color_scheme_views();
        }
        settled(&runner)?;
        pump(runner.hwnd, 350);
        {
            let mut guard = runner.slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            ensure!(
                state.dark
                    && !state.session.ui.folder_pin_bar
                    && !state.session.ui.folder_color_marks
            );
            state.set_view_dimensions(4, 16);
        }
        pump(runner.hwnd, 380);
        sample(&runner, root, "native-before")?;
        unsafe {
            runner
                .slot
                .borrow_mut()
                .as_mut()
                .unwrap()
                .execute(Command::Refresh);
        }
        pump(runner.hwnd, 430);
        sample(&runner, root, "native-after")?;
        {
            let mut guard = runner.slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            state.mark_folder(folder.clone(), true);
            ensure!(state.session.ui.folder_pin_bar && !state.organizer.bar.is_empty());
            state.apply_folder_mark(folder.clone(), false, Some(4));
        }
        settled(&runner)?;
        pump(runner.hwnd, 450);
        let saved = storage::load(&profile)?;
        ensure!(saved.ui.folder_color_marks && saved.ui.file_colors.get(&folder) == Some(&4));
        ensure!(saved.ui.pinned_folders.contains(&folder));
        sample(&runner, root, "marked-before")?;
        for _ in 0..3 {
            let list = size_units::find_list(view(&runner)?).context("native marked list")?;
            unsafe {
                SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0xffffff)));
                SendMessageW(list, LVM_SETTEXTCOLOR, None, Some(LPARAM(0)));
                SendMessageW(list, WM_MOUSEMOVE, None, Some(LPARAM((80 << 16) | 90)));
                runner
                    .slot
                    .borrow_mut()
                    .as_mut()
                    .unwrap()
                    .execute(Command::Refresh);
            }
            pump(runner.hwnd, 320);
            let list = size_units::find_list(view(&runner)?).context("refreshed list")?;
            let bg = unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None) }.0 as u32;
            let fg = unsafe { SendMessageW(list, LVM_GETTEXTCOLOR, None, None) }.0 as u32;
            ensure!(
                fg == 0xffffff && (bg & 255) < 96,
                "refreshed palette: {fg:x} on {bg:x}"
            );
        }
        sample(&runner, root, "marked-after")?;
        {
            let mut guard = runner.slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            state.apply_folder_mark(folder.clone(), false, None);
            state.mark_folder(folder.clone(), true);
            ensure!(state.organizer.bar.is_empty());
        }
        let saved = storage::load(&profile)?;
        ensure!(
            !saved.ui.file_colors.contains_key(&folder)
                && !saved.ui.pinned_folders.contains(&folder)
        );
        ensure!(folder.is_dir());
        {
            let mut guard = runner.slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            state.session.ui.confirm_close_window = false;
            state.session.ui.confirm_close_tab = false;
        }
        let child = view(&runner)?;
        // Observe the real close order at the last possible point before
        // Explorer tears down the native renderer.
        unsafe extern "system" fn close_probe(
            h: HWND,
            m: u32,
            w: WPARAM,
            l: LPARAM,
            id: usize,
            data: usize,
        ) -> LRESULT {
            if m == WM_DESTROY {
                let root = unsafe { GetAncestor(h, GA_ROOT) };
                unsafe {
                    (*(data as *const Cell<Option<bool>>))
                        .set(Some(IsWindowVisible(root).as_bool()));
                }
            }
            if m == WM_NCDESTROY {
                let _ = unsafe { RemoveWindowSubclass(h, Some(close_probe), id) };
            }
            unsafe { DefSubclassProc(h, m, w, l) }
        }
        let at_destroy = Cell::new(None::<bool>);
        unsafe {
            SetWindowSubclass(
                child,
                Some(close_probe),
                0x77a2,
                &at_destroy as *const _ as usize,
            )
        }
        .ok()?;
        unsafe {
            SendMessageW(runner.hwnd, WM_CLOSE, None, None);
        }
        if unsafe { IsWindow(Some(child)) }.as_bool() {
            let _ = unsafe { RemoveWindowSubclass(child, Some(close_probe), 0x77a2) };
        }
        ensure!(
            at_destroy.get() == Some(false),
            "Shell teardown exposed the owner: {:?}",
            at_destroy.get()
        );
        ensure!(
            !unsafe { IsWindow(Some(runner.hwnd)) }.as_bool(),
            "test window still open"
        );
        Ok(
            serde_json::json!({"folder_refresh":true,"classic_refresh":true,"direct_pin":true,"direct_color":true,"undo":true}),
        )
    })
}
