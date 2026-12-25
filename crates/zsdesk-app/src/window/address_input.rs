//! Own Return before Shell translation and snapshot text before deferred dispatch.
use super::*;

#[derive(Clone, Copy)]
struct Editing { owner: HWND, identity: pane_input::Identity, return_down: bool, submitted: bool }
thread_local! { static EDITS: RefCell<HashMap<isize, Editing>> = RefCell::new(HashMap::new()); }

pub(super) fn begin(edit: HWND, owner: HWND, identity: pane_input::Identity) {
    EDITS.with(|edits| { edits.borrow_mut().insert(edit.0 as isize, Editing { owner, identity, return_down: false, submitted: false }); });
}
pub(super) fn end(edit: HWND) {
    EDITS.with(|edits| { edits.borrow_mut().remove(&(edit.0 as isize)); });
}
pub(super) fn delivered(edit:HWND) {
    EDITS.with(|edits| {if let Some(context)=edits.borrow_mut().get_mut(&(edit.0 as isize)){context.submitted=false;}});
}

pub(super) fn pre_translate(message: &MSG) -> bool {
    handle(message.hwnd, message.message, message.wParam)
}

pub(super) fn handle(edit: HWND, message: u32, key: WPARAM) -> bool {
    if !matches!(message, WM_KEYDOWN | WM_KEYUP | WM_CHAR) || key.0 != VK_RETURN.0 as usize { return false; }
    let Some(context) = EDITS.with(|edits| edits.borrow().get(&(edit.0 as isize)).copied()) else { return false; };
    if message == WM_KEYUP {
        EDITS.with(|edits| { if let Some(context) = edits.borrow_mut().get_mut(&(edit.0 as isize)) { context.return_down = false; } });
        return true;
    }
    if edit_composing(edit) { return false; }
    if context.return_down || context.submitted { return true; }
    if message == WM_KEYDOWN {
        EDITS.with(|edits| { if let Some(context) = edits.borrow_mut().get_mut(&(edit.0 as isize)) { context.return_down = true; } });
    }
    // No WindowState borrow is held across native EDIT calls. A focus callback
    // may hide/reset the EDIT before the owner processes its mailbox ticket.
    let text = navigation::window_text(edit);
    let identity = pane_input::identity(context.owner, context.identity.source).unwrap_or(context.identity);
    if pane_input::post(context.owner, identity, pane_input::Intent::SubmitAddress(text)) {
        EDITS.with(|edits| {if let Some(context)=edits.borrow_mut().get_mut(&(edit.0 as isize)){context.submitted=true;}});
        diagnostics::record("navigation", "address-submit-captured", None);
    } else {
        diagnostics::record("navigation", "address-mailbox-full", Some(0x800700aau32 as i32));
    }
    true
}


// EDIT also paints directly to its DC on keystrokes, selection and IME
// updates. WM_PAINT alone cannot repair those pixels on an extended glass
// frame. Give the control an opaque redirected surface only on glass.
pub(super) fn set_glass_edit(edit: HWND, glass: bool) -> bool {
    let style = unsafe { GetWindowLongPtrW(edit, GWL_EXSTYLE) };
    let layered = WS_EX_LAYERED.0 as isize;
    if !glass {
        if style & layered != 0 {
            unsafe { SetWindowLongPtrW(edit, GWL_EXSTYLE, style & !layered); }
        }
        return true;
    }
    if style & layered == 0 {
        unsafe { SetWindowLongPtrW(edit, GWL_EXSTYLE, style | layered); }
    }
    if unsafe { SetLayeredWindowAttributes(edit, COLORREF(0), 255, LWA_ALPHA) }.is_ok() {
        return true;
    }
    unsafe { SetWindowLongPtrW(edit, GWL_EXSTYLE, style & !layered); }
    false
}

// A single-line EDIT can draw the selection with zero alpha inside an
// extended DWM frame. Composite its native raster as an opaque field.
// Preserve the control's scroll offset, selection, caret, IME and hit tests.
pub(super) fn paint_selection(edit: HWND, owner: HWND, msg: u32, wp: WPARAM) -> bool {
    use windows::Win32::{Foundation::SIZE, Graphics::Gdi::{
        ExtTextOutW, FillRect, GetTextExtentPoint32W, GdiFlush, SelectObject, ETO_CLIPPED, ETO_OPAQUE, HGDIOBJ,
    }};
    if edit_composing(edit) || theme::high_contrast() { return false; }
    let focused=unsafe{GetFocus()}==edit;
    let Some(colors) = edit_colors(owner) else { return false; };
    let mut first = 0u32;
    let mut last = 0u32;
    unsafe {
        SendMessageW(edit, EM_GETSEL, Some(WPARAM(&mut first as *mut _ as usize)),
            Some(LPARAM(&mut last as *mut _ as isize)));
    }
    // A collapsed caret still needs opaque compositing on a DWM frame.
    let mut bounds = RECT::default();
    if unsafe { GetClientRect(edit, &mut bounds) }.is_err() || bounds.right <= 0 || bounds.bottom <= 0
        || bounds.right > 32768 || bounds.bottom > 512 { return false; }
    let Some(buffer) = Surface::new(bounds.right, bounds.bottom) else { return false; };
    let dc = buffer.dc;
    unsafe {
        let brush=if focused{colors.focused}else{colors.normal};
        FillRect(dc,&bounds,HBRUSH(brush as *mut _));
        SetTextColor(dc, COLORREF(colors.text));
        SetBkColor(dc, COLORREF(if focused { colors.focus_background } else { colors.background }));
        DefSubclassProc(edit, WM_PRINTCLIENT, WPARAM(dc.0 as usize), LPARAM((PRF_CLIENT | PRF_ERASEBKGND) as isize));
    }
    let length = unsafe { GetWindowTextLengthW(edit) };
    if focused && first < last && (1..=32767).contains(&length) && last <= length as u32 {
        let mut text = vec![0u16; length as usize + 1];
        let copied = unsafe { GetWindowTextW(edit, &mut text) };
        let pos = |i: u32| unsafe { SendMessageW(edit, EM_POSFROMCHAR, Some(WPARAM(i as usize)), None) }.0;
        let point = pos(first);
        if copied == length && point != -1 {
            let part = &text[first as usize..last as usize];
            let font = unsafe { SendMessageW(edit, WM_GETFONT, None, None) }.0;
            let previous = unsafe { SelectObject(dc, HGDIOBJ(font as *mut _)) };
            let mut size = SIZE::default();
            if unsafe { GetTextExtentPoint32W(dc, part, &mut size) }.as_bool() {
                let left = point as i16 as i32;
                let top = (point >> 16) as i16 as i32;
                let end = if last == length as u32 { -1 } else { pos(last) };
                let right = if end == -1 { left + size.cx } else { end as i16 as i32 };
                let mut clip = RECT::default();
                unsafe { SendMessageW(edit, EM_GETRECT, None, Some(LPARAM(&mut clip as *mut _ as isize))); }
                clip.left = clip.left.max(left);
                clip.right = clip.right.min(right);
                clip.top = clip.top.max(top);
                clip.bottom = bounds.bottom.min(top + size.cy);
                if clip.left < clip.right && clip.top < clip.bottom {
                    let (background, foreground) = selection_colors(colors.focus_background);
                    unsafe {
                        SetTextColor(dc, COLORREF(foreground));
                        SetBkColor(dc, COLORREF(background));
                        let _ = ExtTextOutW(dc, left, top, ETO_CLIPPED | ETO_OPAQUE, Some(&clip),
                            PCWSTR(part.as_ptr()), part.len() as u32, None);
                    }
                }
            }
            unsafe { SelectObject(dc, previous); }
        }
    }
    let _ = unsafe { GdiFlush() };
    let pixels = unsafe { std::slice::from_raw_parts_mut(buffer.bits, buffer.pixel_bytes() as usize) };
    for p in pixels.chunks_exact_mut(4) { p[3] = 255; }
    let mut ps = PAINTSTRUCT::default();
    let dest = if msg == WM_PAINT { unsafe { BeginPaint(edit, &mut ps) } } else { HDC(wp.0 as *mut _) };
    let copied = unsafe { BitBlt(dest, 0, 0, bounds.right, bounds.bottom, Some(dc), 0, 0, SRCCOPY) }.is_ok();
    if msg == WM_PAINT { let _ = unsafe { EndPaint(edit, &ps) }; }
    copied
}

fn selection_colors(background: u32) -> (u32, u32) {
    let [r,g,b,_] = background.to_le_bytes();
    if u32::from(r)*299 + u32::from(g)*587 + u32::from(b)*114 >= 128_000 {
        // Match the native EDIT colors used by 0.4.8, with opaque composition
        // so a glass frame never turns the selection transparent.
        use windows::Win32::Graphics::Gdi::{GetSysColor,COLOR_HIGHLIGHT,COLOR_HIGHLIGHTTEXT};
        let (fill, ink) = unsafe {(GetSysColor(COLOR_HIGHLIGHT),GetSysColor(COLOR_HIGHLIGHTTEXT))};
        readable_highlight(fill, ink)
    } else {
        (0xffcf91, 0x1c1710)
    }
}

fn readable_highlight(fill: u32, ink: u32) -> (u32, u32) {
    let luma = |c: u32| {
        let [r,g,b,_] = c.to_le_bytes();
        (u32::from(r)*299 + u32::from(g)*587 + u32::from(b)*114) / 1000
    };
    if luma(fill).abs_diff(luma(ink)) < 100 || luma(fill) > 225 {
        (0xb85c00, 0xffffff)
    } else { (fill, ink) }
}

#[test]
fn address_selection_uses_system_edit_highlight_and_retains_dark_palette() {
    use windows::Win32::Graphics::Gdi::{GetSysColor,COLOR_HIGHLIGHT,COLOR_HIGHLIGHTTEXT};
    for field in [0xffffff,0xfafafa] {
        assert_eq!(selection_colors(field),unsafe{readable_highlight(GetSysColor(COLOR_HIGHLIGHT),GetSysColor(COLOR_HIGHLIGHTTEXT))});
    }
    assert_eq!(selection_colors(0x202020),(0xffcf91,0x1c1710));
    assert_eq!(readable_highlight(0xffffea, 0xffffff), (0xb85c00, 0xffffff));
    assert_eq!(readable_highlight(0x404040, 0xffffff), (0x404040, 0xffffff));
}
