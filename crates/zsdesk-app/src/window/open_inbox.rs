//! One FIFO for the runtime workers and the public WM_COPYDATA receiver.
//! Only owned data crosses threads. The UI takes a request out of the FIFO
//! before invoking Shell, so a slow Shell callback never holds this lock.
use super::*;
use crate::instance::OpenRequest;
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, LazyLock, Mutex, Weak,
    },
    time::{Duration, Instant},
};

pub(super) const LIMIT: usize = 32;
pub(crate) const MARKER: PCWSTR = windows::core::w!("ZSDesk.AsyncOpen.v1");
type Registry = HashMap<isize, (PathBuf, Weak<Mutex<Queue>>)>;
static WINDOWS: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

#[derive(Default)]
pub(super) struct Inbox(Arc<Mutex<Queue>>);

#[derive(Default)]
struct Queue {
    posted: VecDeque<Pending>,
    reservations: Arc<AtomicUsize>,
    serial: u64,
    token: usize,
    closed: bool,
    received_local: bool,
}

// The reservation follows a request into either pane's navigation queue.
// Dropping a dispatched or coalesced entry releases its slot exactly once.
struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
pub(super) struct Pending {
    pub request: OpenRequest,
    activate: bool,
    retry: Option<Vec<OsString>>,
    serial: u64,
    posted_at: Instant,
    _reservation: Reservation,
}
impl Pending {
    pub(super) fn merge(&mut self, newer: &mut Self) {
        self.activate |= newer.activate;
        if self.retry.is_none() {
            self.retry = newer.retry.take();
        }
    }
}
impl Queue {
    fn reserve(&mut self, request: OpenRequest, local: Option<&[OsString]>) -> Option<Pending> {
        if self.closed || self.reservations.load(Ordering::Relaxed) >= LIMIT {
            return None;
        }
        self.serial += 1;
        self.reservations.fetch_add(1, Ordering::Relaxed);
        Some(Pending {
            request,
            activate: local.is_some(),
            retry: local
                .filter(|_| !crate::runtime::recovering_open())
                .map(|args| args.to_vec()),
            serial: self.serial,
            posted_at: Instant::now(),
            _reservation: Reservation(self.reservations.clone()),
        })
    }
    fn post(
        &mut self,
        request: OpenRequest,
        local: Option<&[OsString]>,
        notify: impl FnOnce() -> bool,
    ) -> bool {
        if self.closed {
            return false;
        }
        if let Some(last) = self
            .posted
            .back_mut()
            .filter(|last| last.request.repeats(&request))
        {
            // Preserve the first timestamp when adjacent reveals coalesce.
            if let Some(args) = local {
                last.activate = true;
                if !crate::runtime::recovering_open() && last.retry.is_none() {
                    last.retry = Some(args.to_vec());
                }
            }
            return true;
        }
        let Some(entry) = self.reserve(request, local) else {
            return false;
        };
        self.posted.push_back(entry);
        if notify() {
            return true;
        }
        self.posted.pop_back();
        false
    }

    // One observation for the first local message of each burst, at initial
    // UI receipt only. Pane navigation and subsequent retries are separate.
    fn receive(&mut self, now: Instant) -> Option<(Pending, Option<Duration>)> {
        let entry = self.posted.pop_front()?;
        let first = entry.activate && !self.received_local;
        self.received_local = !self.posted.is_empty() && (self.received_local || entry.activate);
        let wait = now.saturating_duration_since(entry.posted_at);
        Some((
            entry,
            (first && wait >= Duration::from_millis(250)).then_some(wait),
        ))
    }
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn is_empty(&self) -> bool {
        self.lock().posted.is_empty()
    }
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().posted.len()
    }
    #[cfg(test)]
    pub(super) fn pop_front(&self) -> Option<Pending> {
        self.lock().receive(Instant::now()).map(|(entry, _)| entry)
    }
    pub(super) fn reserve(&self, request: OpenRequest) -> Option<Pending> {
        self.lock().reserve(request, None)
    }
    pub(super) fn submit(&self, request: OpenRequest, notify: impl FnOnce() -> bool) -> bool {
        self.lock().post(request, None, notify)
    }
    pub(super) fn register(&self, hwnd: HWND, profile: &Path) -> Result<()> {
        let token = NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1);
        self.lock().token = token;
        WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).insert(
            hwnd.0 as isize,
            (profile.to_owned(), Arc::downgrade(&self.0)),
        );
        unsafe {
            SetPropW(
                hwnd,
                MARKER,
                Some(windows::Win32::Foundation::HANDLE(token as *mut _)),
            )?;
        }
        Ok(())
    }
    fn close(&self, hwnd: HWND) -> VecDeque<Pending> {
        let mut queue = self.lock();
        queue.closed = true;
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        if windows
            .get(&(hwnd.0 as isize))
            .is_some_and(|(_, weak)| weak.ptr_eq(&Arc::downgrade(&self.0)))
        {
            windows.remove(&(hwnd.0 as isize));
            let _ = unsafe { RemovePropW(hwnd, MARKER) };
        }
        std::mem::take(&mut queue.posted)
    }
}

/// Called on an existing runtime worker, never on the receiving Shell STA.
/// None means the HWND was retired or reused between discovery and posting.
pub(crate) fn deliver(
    hwnd: HWND,
    token: usize,
    profile: &Path,
    request: Option<OpenRequest>,
    args: &[OsString],
) -> Option<bool> {
    let queue = {
        let windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        let (registered, queue) = windows.get(&(hwnd.0 as isize))?;
        if !crate::explorer_forwarder::same_path(registered, profile) {
            return None;
        }
        queue.upgrade()?
    };
    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    if queue.closed || queue.token != token {
        return None;
    }
    let activate_only = usize::from(request.is_none());
    let notify = || {
        unsafe {
            PostMessageW(
                Some(hwnd),
                WM_OPEN_REQUEST,
                WPARAM(token),
                LPARAM(activate_only as isize),
            )
        }
        .is_ok()
    };
    Some(match request {
        Some(request) => queue.post(request, Some(args), notify),
        None => notify(),
    })
}

impl WindowState {
    pub(super) unsafe fn receive_open(&mut self, token: usize, activate_only: bool) {
        if self.session_ending || self.destroyed || self.picker.is_some() {
            return;
        }
        if token != 0 && self.open_inbox.lock().token != token {
            return;
        }
        if activate_only {
            if token != 0 {
                unsafe {
                    crate::instance::activate(self.hwnd);
                }
            }
            return;
        }
        let next = self.open_inbox.lock().receive(Instant::now());
        if let Some((entry, delay)) = next {
            if let Some(wait) = delay {
                diagnostics::record(
                    "window-open",
                    &format!("ui-queue-delay wait_ms={}", wait.as_millis()),
                    None,
                );
            }
            if entry.activate {
                unsafe {
                    crate::instance::activate(self.hwnd);
                }
            }
            unsafe {
                self.dispatch_open(entry);
            }
        }
    }

    fn take_undelivered(&mut self) -> Vec<Vec<OsString>> {
        let mut waiting = self.open_inbox.close(self.hwnd);
        waiting.append(&mut self.open_requests);
        waiting.append(&mut self.other_pane.open_requests);
        if self.session_ending || crate::runtime::exiting() {
            return Vec::new();
        }
        waiting.make_contiguous().sort_by_key(|entry| entry.serial);
        waiting
            .into_iter()
            .filter_map(|entry| entry.retry)
            .collect()
    }
    pub(super) fn retire_open_inbox(&mut self) {
        let requests = self.take_undelivered();
        crate::runtime::recover_opens(&self.config_path, requests);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn folder(n: usize) -> OpenRequest {
        OpenRequest {
            location: ShellLocation::Path(format!(r"C:\Inbox\{n}").into()),
            selection: None,
            selections: Vec::new(),
        }
    }
    #[test]
    fn only_a_slow_first_delivery_reports_and_merging_keeps_the_original_time() {
        let mut queue = Queue::default();
        assert!(queue.post(folder(1), Some(&[]), || true));
        let start = Instant::now();
        queue.posted.front_mut().unwrap().posted_at = start;
        assert!(queue.post(folder(1), Some(&[]), || panic!("duplicate wake")));
        assert!(queue.post(folder(2), Some(&[]), || true));
        let threshold = Duration::from_millis(250);
        assert_eq!(queue.receive(start + threshold).unwrap().1, Some(threshold));
        assert_eq!(
            queue.receive(start + Duration::from_secs(2)).unwrap().1,
            None
        );
        assert!(queue.post(folder(3), Some(&[]), || true));
        queue.posted.front_mut().unwrap().posted_at = start;
        assert_eq!(
            queue.receive(start + Duration::from_millis(249)).unwrap().1,
            None
        );
        assert!(queue.post(folder(4), Some(&[]), || true));
        queue.posted.front_mut().unwrap().posted_at = start;
        assert_eq!(queue.receive(start + threshold).unwrap().1, Some(threshold));
    }
    #[test]
    fn close_returns_only_undispatched_local_launches_in_order_once() {
        let mut state = WindowState::new(ExplorerSession::default(), PathBuf::new(), None, false);
        for n in [1, 2, 2, 3, 4] {
            let args = [OsString::from(n.to_string())];
            assert!(state
                .open_inbox
                .lock()
                .post(folder(n), Some(&args), || true));
        }
        assert!(state.open_inbox.submit(folder(5), || true));
        assert_eq!(state.open_inbox.len(), 5);
        drop(state.open_inbox.pop_front()); // the first request has started
        state
            .other_pane
            .open_requests
            .push_back(state.open_inbox.pop_front().unwrap());
        state
            .open_requests
            .push_back(state.open_inbox.pop_front().unwrap());
        let expected: Vec<_> = ["2", "3", "4"]
            .into_iter()
            .map(|a| vec![OsString::from(a)])
            .collect();
        assert_eq!(state.take_undelivered(), expected);
        assert!(state.take_undelivered().is_empty());
        assert!(!state
            .open_inbox
            .submit(folder(6), || panic!("closed receiver")));
    }
    #[test]
    fn local_and_copydata_requests_share_capacity_and_adjacent_deduplication() {
        let inbox = Inbox::default();
        assert!(!inbox.lock().post(folder(0), Some(&[]), || false));
        assert!(inbox.submit(folder(1), || true));
        assert!(inbox
            .lock()
            .post(folder(1), Some(&[]), || panic!("duplicate")));
        let held = inbox.pop_front().unwrap();
        assert!(held.activate && held.retry.is_some());
        for i in 2..=LIMIT {
            assert!(inbox.submit(folder(i), || true));
        }
        assert!(!inbox
            .lock()
            .post(folder(50), Some(&[]), || panic!("queue full")));
        drop(held);
        assert!(inbox.lock().post(folder(50), Some(&[]), || true));
        assert_eq!(inbox.len(), LIMIT);
    }
    #[test]
    fn explicit_shutdown_does_not_restart_an_accepted_launch() {
        let mut state = WindowState::new(ExplorerSession::default(), PathBuf::new(), None, false);
        assert!(state.open_inbox.lock().post(folder(1), Some(&[]), || true));
        state.session_ending = true;
        assert!(state.take_undelivered().is_empty());
    }
}
