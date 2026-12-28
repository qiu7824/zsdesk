//! The shell list can remove button-up in its nested marquee loop while
//! dispatching button-down. Observe only that dispatch on the current thread.
use super::*;

#[derive(Clone, Copy)]
enum Observation {
    Pressed(HWND, POINT),
    Released(MSG),
    Cancelled,
}

fn client_point(message: &MSG) -> POINT {
    POINT {
        x: message.lParam.0 as i16 as i32,
        y: (message.lParam.0 >> 16) as i16 as i32,
    }
}

impl Observation {
    fn observe(self, message: &MSG) -> Self {
        let Self::Pressed(target, start) = self else {
            return self;
        };
        match message.message {
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if message.hwnd != target
                    || message.wParam.0 & !1 != 0
                    || !BlankClicks::near(start, client_point(message))
                {
                    Self::Cancelled
                } else if message.message == WM_LBUTTONUP {
                    Self::Released(*message)
                } else {
                    self
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MBUTTONDOWN
            | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_KEYDOWN | WM_SYSKEYDOWN
            | WM_CANCELMODE | WM_KILLFOCUS => Self::Cancelled,
            _ => self,
        }
    }
}

thread_local! {
    static ACTIVE: Cell<Option<Observation>> = const { Cell::new(None) };
}

unsafe extern "system" fn observe_removed(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && wp.0 == PM_REMOVE.0 as usize && lp.0 != 0 {
        let message = unsafe { &*(lp.0 as *const MSG) };
        ACTIVE.with(|active| {
            if let Some(observation) = active.get() {
                active.set(Some(observation.observe(message)));
            }
        });
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

struct Watch(HHOOK);

impl Watch {
    fn start(down: &MSG) -> Option<Self> {
        if ACTIVE.with(Cell::get).is_some() {
            return None;
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_GETMESSAGE,
                Some(observe_removed),
                None,
                windows::Win32::System::Threading::GetCurrentThreadId(),
            )
        }
        .ok()?;
        ACTIVE.set(Some(Observation::Pressed(down.hwnd, client_point(down))));
        Some(Self(hook))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        ACTIVE.set(None);
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

impl BlankClicks {
    pub(in crate::window) fn dispatch(&mut self, slot: &Slot, message: &MSG) {
        let watch = if message.message == WM_LBUTTONDOWN && self.last.is_some() {
            Watch::start(message)
        } else {
            None
        };
        unsafe {
            DispatchMessageW(message);
        }
        if let Some(watch) = watch {
            let observed = ACTIVE.take();
            drop(watch);
            // Revalidate after native capture ends. Never dispatch an input
            // twice, and leave releases still in the outer queue untouched.
            match observed {
                Some(Observation::Released(up)) => {
                    blank_double_click(slot, &up, self);
                }
                Some(Observation::Cancelled) => self.last = None,
                _ => {}
            }
        }
    }
}
