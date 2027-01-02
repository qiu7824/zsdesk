use super::*;
use crate::shell::{
    menu::{set_context_menu_options, ShellMenu},
    ExplorerBrowserHost, Panes,
};
use anyhow::{ensure, Context};
use std::{fs, path::PathBuf};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
#[test]
#[ignore = "Hidden Shell view, generated files, no commands invoked"]
fn native_first_page_rasters() -> anyhow::Result<()> {
    let root = PathBuf::from(std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").context("test output")?)
        .join("right-click");
    ensure!(root.is_absolute());
    let dir = root.join("sample");
    fs::create_dir_all(dir.join("Folder"))?;
    fs::write(dir.join("Note.txt"), b"right-click fixture")?;
    unsafe {
        OleInitialize(None)?;
    }
    struct Apt;
    impl Drop for Apt {
        fn drop(&mut self) {
            unsafe { OleUninitialize() };
        }
    }
    let _apt = Apt;
    let owner = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Menu QA"),
            WS_OVERLAPPEDWINDOW,
            -30000,
            -30000,
            850,
            620,
            None,
            None,
            None,
            None,
        )
    }?;
    struct Owner(HWND);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    let _owner = Owner(owner);
    let browser = unsafe {
        ExplorerBrowserHost::create_transient(
            owner,
            RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            false,
            Panes::default(),
        )?
    };
    unsafe {
        browser.navigate(&zsdesk_core::model::explorer::ShellLocation::Path(
            dir.clone(),
        ))?;
    }
    let end = Instant::now() + Duration::from_secs(15);
    while browser.settled_item_count() != Some(2) {
        let mut msg = MSG::default();
        for _ in 0..64 {
            if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        ensure!(Instant::now() < end, "view did not settle");
        std::thread::sleep(Duration::from_millis(12));
    }
    let view = unsafe { browser.current_view() }?;
    register_class()?;
    let gfx = graphics()?;
    for (target, stem) in [
        ("Note.txt", "file"),
        ("Note.txt", "no-shortcuts"),
        ("Folder", "folder"),
        ("", "background"),
        ("Note.txt", "custom"),
    ] {
        let bg = target.is_empty();
        if bg {
            browser.select_all(false);
        } else {
            browser.select_child(std::ffi::OsStr::new(target))?;
        }
        let mut options = ContextMenuOptions::default();
        options.hide_shortcuts = stem == "no-shortcuts";
        if stem == "custom" {
            options.quick_layout = Some(vec![
                Entry::Builtin("copy".into()),
                Entry::Builtin("cut".into()),
                Entry::Hidden("delete".into()),
                Entry::Builtin("open".into()),
                Entry::Custom {
                    slot: 0,
                    label: "项目工具".into(),
                },
                Entry::Builtin("@separator".into()),
                Entry::Builtin("@row:rename".into()),
                Entry::Builtin("properties".into()),
                Entry::OpenWith {
                    slot: 1,
                    label: "Sample editor".into(),
                },
            ]);
        }
        set_context_menu_options(options.clone());
        let ctx = crate::shell::compact_commands::create(&view, bg);
        let menu = if bg {
            ShellMenu::new_background(ctx.clone())?
        } else {
            ShellMenu::new(ctx.clone())?
        };
        menu.populate(!bg, false)?;
        if stem == "folder" {
            menu.file_manager_commands_with_pin(true, false, &options, Some(false))?;
        }
        if bg {
            menu.expose_new_folder();
        }
        let provider = Provider {
            context: ctx,
            options,
            root: menu.hmenu(),
            filter: true,
            new_root: false,
        };
        let mut level = open_level(
            &provider,
            &gfx,
            owner,
            menu.hmenu(),
            0,
            Place::Root(POINT { x: 100, y: 100 }),
            false,
            None,
        )?
        .context("empty menu")?;
        let visible = level
            .items
            .iter()
            .filter(|i| i.selectable())
            .collect::<Vec<_>>();
        ensure!(visible.last().is_some_and(|i| i.more_page()));
        if stem == "no-shortcuts" {
            ensure!(
                level.accelerator_width == 0.
                    && level.items.iter().all(|item| item.accelerator.is_empty())
            );
            ensure!(visible
                .iter()
                .any(|item| item.raw_label.contains("\tCtrl+Shift+C")));
        } else if stem == "file" {
            ensure!(
                level.accelerator_width > 0.
                    && visible.iter().any(|i| i.accelerator == "Ctrl+Shift+C")
            );
        }
        println!(
            "{stem}: {:?}",
            visible.iter().map(|i| (&i.label, i.id)).collect::<Vec<_>>()
        );
        if stem == "custom" {
            ensure!(level.items[level.toolbar[0]].action == Some(Action::Copy));
            ensure!(
                visible.iter().any(|i| i.id == CUSTOM)
                    && !visible.iter().any(|i| i.action == Some(Action::Delete))
            );
            let open_with = visible
                .iter()
                .find(|i| i.layout_key() == "openas")
                .context("Open with missing")?;
            let mut children = Vec::new();
            add_open_with(&provider, open_with.submenu, &mut children);
            ensure!(children
                .iter()
                .any(|i| i.id == CUSTOM + 1 && i.label == "Sample editor"));
            let mut unrelated = Vec::new();
            add_open_with(&provider, visible.last().unwrap().submenu, &mut unrelated);
            ensure!(unrelated.is_empty(), "custom app escaped Open with");
        }
        for item in &mut level.items {
            if let Some(wic) = &item.wic {
                item.image = gfx.upload(wic).map(|img| (gfx.generation(), img));
            }
        }
        let shadow = level.metrics.px(geometry::SHADOW_DIP) as i32;
        let (w, h) = (
            level.body.width() + 2 * shadow,
            level.body.height() + 2 * shadow,
        );
        let surface = Surface::new(w, h).context("menu raster")?;
        for dark in [false, true] {
            gfx.draw(&surface, |cv| paint(cv, &level, &palette(dark)))?;
            let _ = unsafe { GdiFlush() };
            let pixels =
                unsafe { std::slice::from_raw_parts(surface.bits, surface.pixel_bytes() as usize) };
            let mut bmp = Vec::new();
            bmp.extend(b"BM");
            bmp.extend((54 + pixels.len() as u32).to_le_bytes());
            bmp.extend([0; 4]);
            bmp.extend(54u32.to_le_bytes());
            bmp.extend(40u32.to_le_bytes());
            bmp.extend(w.to_le_bytes());
            bmp.extend((-h).to_le_bytes());
            bmp.extend(1u16.to_le_bytes());
            bmp.extend(32u16.to_le_bytes());
            bmp.extend([0; 4]);
            bmp.extend((pixels.len() as u32).to_le_bytes());
            bmp.extend([0; 16]);
            bmp.extend(pixels);
            fs::write(
                root.join(format!(
                    "{stem}-{}.bmp",
                    if dark { "dark" } else { "light" }
                )),
                bmp,
            )?;
        }
        provider.uninitialize(level.menu);
        unsafe {
            DestroyWindow(level.hwnd)?;
        }
    }
    Ok(())
}
