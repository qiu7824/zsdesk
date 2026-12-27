use super::*;
use crate::window::{
    hover_preview::{self, Hit, Target, Work, Worker},
    thumbnail_regression::png,
};
use anyhow::{ensure, Context, Result};
use windows::core::Interface;
use windows::Win32::{
    Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory},
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    UI::Shell::{IFolderView2, IShellItem, SIGDN_NORMALDISPLAY, SVGIO_ALLVIEW},
};

#[test]
fn hover_video_uses_shell_rate_even_when_dimensions_are_missing() {
    let _language = zsdesk_core::i18n::Scope::english(false);
    let rows = |dimensions, frame_rate_milli| {
        let mut rows = Vec::new();
        append_media(
            &mut rows,
            media_sort::HoverMedia {
                dimensions,
                frame_rate_milli,
            },
        );
        rows
    };
    assert_eq!(
        rows(Some((1920, 1080)), Some(30_000)),
        [
            ("分辨率", "1920 × 1080".into()),
            ("帧速率", "30.00 帧/秒".into())
        ]
    );
    for (rate, expected) in [(29_970, "29.97"), (23_976, "23.98"), (59_995, "60.00")] {
        assert_eq!(
            rows(None, Some(rate)),
            [("帧速率", format!("{expected} 帧/秒"))]
        );
    }
    assert!(rows(None, Some(0)).is_empty());
    assert_eq!(rows(Some((80, 32)), None), [("分辨率", "80 × 32".into())]);
    let _english = zsdesk_core::i18n::Scope::english(true);
    assert_eq!(tr("帧速率"), "Frame rate");
    assert_eq!(rows(None, Some(25_000)), [("帧速率", "25.00 fps".into())]);
}

#[test]
fn respects_work_area_on_negative_and_scaled_displays() {
    let area = RECT {
        left: -1920,
        top: -200,
        right: 0,
        bottom: 840,
    };
    let size = SIZE { cx: 688, cy: 360 };
    for p in [
        POINT { x: -1, y: 839 },
        POINT { x: -1920, y: -200 },
        POINT { x: -172, y: 500 },
    ] {
        let origin = position(area, p, size, 40);
        assert!(origin.x >= area.left && origin.x + size.cx <= area.right);
        assert!(origin.y >= area.top && origin.y + size.cy <= area.bottom);
        assert!(origin.y > p.y || origin.y + size.cy <= p.y);
    }
}

#[test]
fn ignores_network_links_placeholders_and_cancelled_requests() {
    for path in [
        r"\\server\share\file",
        r"\\?\UNC\server\share\folder",
        r"C:relative",
        r"C:\",
        "a.txt",
    ] {
        assert!(read(Path::new(path), || false).is_none());
    }
    assert!(read(&std::env::current_exe().unwrap(), || true).is_none());
    for flag in [0x400, 0x1000, 0x40000, 0x400000] {
        assert_ne!(flag & SKIP, 0);
    }
}

#[test]
fn folder_summary_is_bounded_and_only_counts_direct_children() -> Result<()> {
    let _language = zsdesk_core::i18n::Scope::english(true);
    let root = std::env::temp_dir().join(format!("hover-card-{}", std::process::id()));
    fs::create_dir(&root)?;
    let folder = root.join("子目录");
    fs::create_dir(&folder)?;
    fs::write(folder.join("nested.txt"), b"")?;
    assert_eq!(
        contents(&root, &|| false).as_deref(),
        Some("1 item · 子目录")
    );
    for i in 0..ENTRY_LIMIT {
        fs::write(root.join(format!("{i}.txt")), b"")?;
    }
    let summary = contents(&root, &|| false).context("folder summary")?;
    assert!(summary.starts_with("At least ") && summary.ends_with('…'));
    assert_eq!(summary.matches(" / ").count(), 2);
    assert!(contents(&root, &|| true).is_none());
    for i in 0..ENTRY_LIMIT {
        fs::remove_file(root.join(format!("{i}.txt")))?;
    }
    fs::remove_file(folder.join("nested.txt"))?;
    fs::remove_dir(folder)?;
    fs::remove_dir(root)?;
    Ok(())
}

pub(in crate::window) fn check_native_card(slot: &Slot, dir: &Path, output: &Path) -> Result<()> {
    let _language = zsdesk_core::i18n::Scope::english(false);
    let selection = || {
        slot.borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .selection_paths_limit(8)
    };
    let before = selection();
    let owner = slot.borrow().as_ref().unwrap().hwnd;
    let shell = unsafe {
        slot.borrow()
            .as_ref()
            .unwrap()
            .browser
            .as_ref()
            .unwrap()
            .current_view()?
    };
    let view: IFolderView2 = shell.cast()?;
    ensure!(
        unsafe { view.ItemCount(SVGIO_ALLVIEW)? } == 2,
        "expected two Shell items"
    );
    let worker = Worker::new(owner, hover_preview::READY).context("hover worker")?;
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
    let area = RECT {
        left: 0,
        top: 0,
        right: 2500,
        bottom: 1600,
    };
    let from_worker = |generation: u64, name: String, path| -> Result<Details> {
        let hit = Hit {
            name,
            bounds: area,
            info: None,
        };
        worker.submit(generation, Work::ReadInfo(hit, path));
        let start = Instant::now();
        loop {
            if let Some(reply) = worker.take() {
                ensure!(reply.generation == generation);
                return reply.hit.and_then(|hit| hit.info).context("metadata reply");
            }
            ensure!(start.elapsed() < Duration::from_secs(5), "worker deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for index in 0..2 {
        let item: IShellItem = unsafe { view.GetItem(index)? };
        let label =
            hover_preview::take_string(unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY)? })
                .context("display label")?;
        let path =
            hover_preview::resolve_item(&shell, &label, Target::Any).context("Shell path")?;
        ensure!(path.parent() == Some(dir));
        let folder = path.is_dir();
        ensure!(hover_preview::resolve_item(&shell, &label, Target::Folder).is_some() == folder);
        ensure!(hover_preview::resolve_item(&shell, &label, Target::File).is_some() != folder);
        let details = from_worker(index as u64, label, path)?;
        ensure!(details.folder == folder);
        if folder {
            ensure!(details
                .rows
                .iter()
                .any(|(k, v)| *k == "内容" && v.contains("明细表.txt")));
            ensure!(details.rows.iter().all(|(k, _)| *k != "大小"));
        } else {
            ensure!(details.name.ends_with(".txt"));
            ensure!(details
                .rows
                .iter()
                .any(|(k, v)| *k == "大小" && v.contains("1536")));
        }
        let stem = if folder { "folder" } else { "file" };
        {
            let mut guard = slot.borrow_mut();
            let state = guard.as_mut().unwrap();
            state.palette = if folder {
                zsdesk_ui::theme::Palette::dark()
            } else {
                zsdesk_ui::theme::Palette::light()
            };
            let surface = render(state, &details, area).context("card render")?;
            let pixels =
                unsafe { std::slice::from_raw_parts(surface.bits, surface.pixel_bytes() as usize) };
            png(
                &factory,
                &output.join(format!("{stem}.png")),
                surface.width as u32,
                surface.height as u32,
                pixels,
            )?;
        }
        let mut hover = hover_preview::HoverPreview::new(owner);
        let card =
            Card::show(slot, POINT { x: 200, y: 220 }, &details).context("display info card")?;
        let hwnd = card.0;
        ensure!(unsafe { IsWindowVisible(hwnd) }.as_bool());
        let flags = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        ensure!(flags & WS_EX_NOACTIVATE.0 != 0 && flags & WS_EX_TRANSPARENT.0 != 0);
        hover.card = Some(card);
        hover.shown = Some(area);
        let mut preview = None;
        let event = MSG {
            hwnd: owner,
            message: WM_MOUSEWHEEL,
            ..Default::default()
        };
        ensure!(!hover.process(&event, slot, &mut preview));
        ensure!(!unsafe { IsWindow(Some(hwnd)) }.as_bool() && preview.is_none());
        ensure!(selection() == before, "hover changed the selection");
    }
    let image = output.join("sample.png");
    png(&factory, &image, 80, 32, &vec![255; 80 * 32 * 4])?;
    let picture = read(&image, || false).context("image metadata")?;
    ensure!(picture.rows.iter().all(|(name, _)| *name != "帧速率"));
    ensure!(
        picture
            .rows
            .iter()
            .any(|(name, value)| *name == "分辨率" && value == "80 × 32"),
        "image dimensions unavailable"
    );
    if let Some(path) = std::env::var_os("ZSDESK_MEDIA_TEST_VIDEO") {
        let movie = from_worker(2, "video".into(), path.into())?;
        let fps = std::env::var("ZSDESK_MEDIA_TEST_FPS").unwrap_or_else(|_| "30.00".into());
        ensure!(
            movie
                .rows
                .iter()
                .any(|(k, v)| *k == "帧速率" && v == &format!("{fps} 帧/秒")),
            "unexpected video metadata: {:?}",
            movie.rows
        );
        let guard = slot.borrow();
        let surface = render(guard.as_ref().unwrap(), &movie, area).context("video card")?;
        let pixels =
            unsafe { std::slice::from_raw_parts(surface.bits, surface.pixel_bytes() as usize) };
        png(
            &factory,
            &output.join("video.png"),
            surface.width as u32,
            surface.height as u32,
            pixels,
        )?;
    }
    Ok(())
}
