//! Check the actual per-button hover pixels, including the material path.
use super::*;
use windows::Win32::{
    Graphics::{
        Gdi::GdiFlush,
        Imaging::{CLSID_WICImagingFactory, IWICImagingFactory},
    },
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
};
use zsdesk_core::model::explorer::ColorScheme;

fn capture(runner: &Runner, rect: LayoutRect) -> Result<Vec<u8>> {
    let mut slot = runner.slot.borrow_mut();
    let state = slot.as_mut().context("window closed")?;
    let surface = Surface::new(rect.right(), rect.bottom()).context("caption surface")?;
    state.paint_update(surface.dc, win_rect(rect));
    let _ = unsafe { GdiFlush() };
    let pixels = unsafe {
        std::slice::from_raw_parts(surface.bits, (surface.width * surface.height * 4) as usize)
    };
    Ok(pixels
        .chunks_exact(surface.width as usize * 4)
        .flat_map(|line| line[rect.x as usize * 4..].iter().copied())
        .collect())
}

fn screen_point(hwnd: HWND, x: i32, y: i32) -> Result<LPARAM> {
    let mut point = POINT { x, y };
    unsafe { ClientToScreen(hwnd, &mut point) }.ok()?;
    Ok(LPARAM(
        ((point.x as u16 as u32) | ((point.y as u16 as u32) << 16)) as isize,
    ))
}

#[test]
#[ignore = "Private desktop, synthetic nonclient hover, no system input or user windows"]
fn native_maximized_caption_hover_pixels() -> Result<()> {
    isolated_navigation("caption-pixels", |root| {
        unsafe {
            OleInitialize(None)?;
        }
        let _apt = Apartment;
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        let mut cases = Vec::new();
        let runner = create_with_scheme(root, Some(ColorScheme::Dark))?;
        for (key, scheme) in [("dark", ColorScheme::Dark), ("light", ColorScheme::Light)] {
            if scheme == ColorScheme::Light {
                let mut slot = runner.slot.borrow_mut();
                let state = slot.as_mut().context("missing test window")?;
                state.session.ui.appearance.color_scheme = scheme;
                state.apply_theme();
                state.relayout();
                state.invalidate();
            }
            let h = runner.hwnd;
            pump(h, 120);
            ensure!(runner.slot.borrow().as_ref().unwrap().dark == (scheme == ColorScheme::Dark));
            let normal = caption_rects(h).context("normal geometry")?;
            let native = native_caption(h);
            unsafe {
                let _ = ShowWindow(h, SW_SHOWMAXIMIZED);
            }
            pump(h, 200);
            ensure!(
                unsafe { IsZoomed(h) }.as_bool() && !native_caption(h),
                "DWM still owns maximized buttons"
            );
            let buttons = caption_rects(h).context("maximized geometry")?;
            let dpi = unsafe { GetDpiForWindow(h) }.max(96);
            let width = scale(46, dpi);
            let height = scale(30, dpi);
            let (right, _) = runner.slot.borrow().as_ref().unwrap().client_size();
            let area = LayoutRect::new(right - 3 * width, 0, 3 * width, scale(40, dpi));
            ensure!(
                buttons[2].right() == right
                    && buttons
                        .iter()
                        .all(|b| b.width == width && b.height == height && b.y == 0)
            );
            unsafe {
                SendMessageW(h, WM_NCMOUSELEAVE, None, None);
            }
            let idle = capture(&runner, area)?;
            // Measure the icon itself independently from the full hover fill.
            let mut ink = (width, height, 0, 0);
            let bg = &idle[..3];
            for y in 0..height {
                for x in 0..width {
                    let i = ((y * area.width + width * 2 + x) * 4) as usize;
                    if idle[i..i + 3]
                        .iter()
                        .zip(bg)
                        .any(|(a, b)| a.abs_diff(*b) > 60)
                    {
                        ink = (
                            ink.0.min(x),
                            ink.1.min(y),
                            ink.2.max(x + 1),
                            ink.3.max(y + 1),
                        );
                    }
                }
            }
            ensure!(
                ink.2 > ink.0
                    && ink.3 > ink.1
                    && (ink.0 + ink.2 - width).abs() <= 2
                    && (ink.1 + ink.3 - height).abs() <= 3,
                "close glyph not centered: {ink:?}"
            );
            let mut strip = Vec::new();
            for (button, code) in buttons.into_iter().zip([HTMINBUTTON, HTMAXBUTTON, HTCLOSE]) {
                let x = button.x + width / 2;
                for (left, top) in [
                    (button.x, 0),
                    (button.right() - 1, height - 1),
                    (x, height / 2),
                ] {
                    let pt = screen_point(h, left, top)?;
                    ensure!(
                        unsafe { SendMessageW(h, WM_NCHITTEST, None, Some(pt)) }.0 == code as isize,
                        "incorrect button edge"
                    );
                }
                let pt = screen_point(h, x, height / 2)?;
                unsafe {
                    SendMessageW(h, WM_NCMOUSEMOVE, Some(WPARAM(code as usize)), Some(pt));
                }
                let painted = capture(&runner, area)?;
                let mut bounds = (i32::MAX, i32::MAX, 0, 0);
                for (i, (a, b)) in idle
                    .chunks_exact(4)
                    .zip(painted.chunks_exact(4))
                    .enumerate()
                {
                    if a != b {
                        let x = area.x + i as i32 % area.width;
                        let y = i as i32 / area.width;
                        bounds = (
                            bounds.0.min(x),
                            bounds.1.min(y),
                            bounds.2.max(x + 1),
                            bounds.3.max(y + 1),
                        );
                    }
                }
                ensure!(
                    bounds == (button.x, 0, button.right(), height),
                    "hover clipped or shifted: {bounds:?}, expected {button:?}"
                );
                ensure!(
                    painted.chunks_exact(4).all(|p| p[3] == 255),
                    "DWM glyph could show through"
                );
                strip.extend(painted);
            }
            thumbnail_regression::png(
                &factory,
                &root.join(format!("{key}.png")),
                area.width as u32,
                3 * area.height as u32,
                &strip,
            )?;
            super::super::interaction_regression::caption_click_at(h, 1, None)?;
            pump(h, 160);
            ensure!(
                !unsafe { IsZoomed(h) }.as_bool() && native_caption(h) == native,
                "restore failed"
            );
            ensure!(caption_rects(h) == Some(normal), "restored caption drifted");
            cases.push(serde_json::json!({"scheme":key,"restored_native":native,"dpi":dpi,"hover_width":width,"hover_height":height,"close_ink":ink}));
        }
        Ok(serde_json::json!({"cases":cases}))
    })
}
