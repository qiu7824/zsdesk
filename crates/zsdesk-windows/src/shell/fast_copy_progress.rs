//! A copy batch owns one delayed, modeless progress dialog. Only its private
//! STA touches the dialog; copy callbacks and parallel lanes update counters.
use std::{
    ffi::OsString,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
            Ole::{IOleWindow, OleInitialize, OleUninitialize},
            Threading::{CreateEventW, SetEvent, WaitForSingleObject},
        },
        UI::{
            Shell::{CLSID_ProgressDialog, IProgressDialog, PROGDLG_NOTIME},
            WindowsAndMessaging::{
                DispatchMessageW, GetWindowThreadProcessId, IsWindowVisible,
                MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
                MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
            },
        },
    },
};
use zsdesk_core::i18n;

const SHOW_DELAY_MS: u32 = 280;
const UPDATE: Duration = Duration::from_millis(80);

struct Totals {
    files: u64,
    bytes: u64,
    started: Instant,
}

#[derive(Default)]
struct Shared {
    scanned_files: AtomicU64,
    scanned_bytes: AtomicU64,
    totals: OnceLock<Totals>,
    files: AtomicU64,
    bytes: AtomicU64,
    name: Mutex<OsString>,
    cancelled: AtomicBool,
}

pub(super) struct CopyProgress {
    shared: Arc<Shared>,
    worker: Option<(OwnedHandle, JoinHandle<()>)>,
}

impl CopyProgress {
    pub(super) fn start() -> Self {
        // Ordinary unit tests must not put a progress window on the user's desktop.
        #[cfg(test)]
        if std::env::var("ZSDESK_COPY_PROGRESS_TEST_UI").as_deref() != Ok("1") {
            return Self::silent();
        }
        let shared = Arc::new(Shared::default());
        let worker = spawn(shared.clone());
        Self { shared, worker }
    }

    #[cfg(test)]
    pub(super) fn silent() -> Self {
        Self {
            shared: Arc::new(Shared::default()),
            worker: None,
        }
    }

    #[cfg(test)]
    pub(super) fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Release);
    }

    pub(super) fn cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::Acquire)
    }

    /// Callers may finish scans out of order. Never move the count backwards.
    pub(super) fn scanned(&self, files: u64, bytes: u64) {
        self.shared
            .scanned_files
            .fetch_max(files, Ordering::Relaxed);
        self.shared
            .scanned_bytes
            .fetch_max(bytes, Ordering::Relaxed);
    }

    pub(super) fn begin(&self, files: u64, bytes: u64) {
        let _ = self.shared.totals.set(Totals {
            files,
            bytes,
            started: Instant::now(),
        });
    }

    pub(super) fn file(&self, path: &Path) {
        // The label is advisory. Never queue a lane behind another lane's UI work.
        if let Ok(mut label) = self.shared.name.try_lock() {
            label.clear();
            if let Some(name) = path.file_name() {
                label.push(name);
            }
        }
    }

    pub(super) fn advance(&self, delta: u64) {
        self.shared.bytes.fetch_add(delta, Ordering::Relaxed);
    }

    pub(super) fn completed(&self) {
        self.shared.files.fetch_add(1, Ordering::Relaxed);
    }

    /// Called by the transfer worker before any fallback to IFileOperation.
    /// Observe even a last-moment click and close the progress UI before a
    /// conflict prompt can appear. Cancellation is scoped to this batch.
    pub(super) fn finish(mut self) -> bool {
        self.close();
        self.cancelled()
    }

    fn close(&mut self) {
        if let Some((event, job)) = self.worker.take() {
            let _ = unsafe { SetEvent(HANDLE(event.as_raw_handle())) };
            let _ = job.join();
        }
    }
}

impl Drop for CopyProgress {
    fn drop(&mut self) {
        self.close();
    }
}

fn spawn(shared: Arc<Shared>) -> Option<(OwnedHandle, JoinHandle<()>)> {
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
    // The owning worker keeps this handle alive until the UI has joined.
    let owned = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let raw = owned.as_raw_handle() as usize;
    let english = i18n::is_english();
    let job = thread::Builder::new()
        .name("zsdesk-copy-progress".into())
        .spawn(move || {
            let stop = HANDLE(raw as *mut _);
            // No COM initialization, dialog creation or fixed sleep for a quick job.
            if unsafe { WaitForSingleObject(stop, SHOW_DELAY_MS) } != WAIT_TIMEOUT {
                return;
            }
            let _language = i18n::Scope::english(english);
            let _ = show(&shared, stop);
        })
        .ok()?;
    Some((owned, job))
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return zsdesk_core::tr_format!("{bytes} 字节", bytes = bytes);
    }
    let mut value = bytes as f64;
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    for unit in units {
        value /= 1024.0;
        if value < 1024.0 {
            return if value >= 100.0 {
                format!("{value:.0} {unit}")
            } else if value >= 10.0 {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.2} {unit}")
            };
        }
    }
    unreachable!("a u64 byte count fits in 16 EB")
}

#[derive(Default)]
struct Speed {
    previous: Option<(Instant, u64)>,
    per_second: u64,
}

impl Speed {
    fn sample(&mut self, started: Instant, now: Instant, count: u64) -> u64 {
        let (at, bytes) = self.previous.unwrap_or((started, 0));
        let elapsed = now.saturating_duration_since(at);
        if elapsed >= Duration::from_millis(400) || (self.previous.is_none() && elapsed >= UPDATE) {
            self.per_second = (count.saturating_sub(bytes) as f64 / elapsed.as_secs_f64()) as u64;
            self.previous = Some((now, count));
        }
        self.per_second
    }
}

struct Frame {
    lines: [String; 3],
    fraction: Option<(u64, u64)>,
}

fn frame(shared: &Shared, speed: &mut Speed, now: Instant) -> Frame {
    let name = shared
        .name
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .to_string_lossy()
        .into_owned();
    let Some(total) = shared.totals.get() else {
        let files = shared.scanned_files.load(Ordering::Relaxed);
        let bytes = shared.scanned_bytes.load(Ordering::Relaxed);
        return Frame {
            lines: [
                i18n::text("正在扫描要复制的项目…").into(),
                zsdesk_core::tr_format!("已找到 {} 个文件，共 {}", files, size(bytes)),
                name,
            ],
            fraction: None,
        };
    };
    let files = shared.files.load(Ordering::Relaxed).min(total.files);
    let bytes = shared.bytes.load(Ordering::Relaxed).min(total.bytes);
    let (done, all) = if total.bytes != 0 {
        (bytes, total.bytes)
    } else {
        (files, total.files.max(1))
    };
    let percent = 100u128 * u128::from(done) / u128::from(all);
    let label = zsdesk_core::tr_format!("已复制 {} / {} 个文件", files, total.files);
    let rate = speed.sample(total.started, now, bytes);
    Frame {
        lines: [
            name,
            format!("{label}  ·  {percent}%"),
            format!(
                "{} / {}  ·  {}/s",
                size(bytes),
                size(total.bytes),
                size(rate)
            ),
        ],
        fraction: Some((done, all)),
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}
struct Dialog(IProgressDialog);
impl Dialog {
    fn finish(self) {
        // Shell may run the window on another thread and return from Stop
        // before that thread handles its close message. Identify only this
        // operation's window. No caption matching, input or forced close.
        let target = self
            .0
            .cast::<IOleWindow>()
            .ok()
            .and_then(|ole| unsafe { ole.GetWindow() }.ok())
            .and_then(|hwnd| {
                let mut pid = 0;
                let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                (tid != 0 && pid == std::process::id()).then_some((hwnd, tid))
            });
        drop(self); // Stop and release COM before waiting for the Shell UI.
        let Some((hwnd, tid)) = target else {
            return;
        };
        let started = Instant::now();
        let visible = || {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid)) == tid
                    && pid == std::process::id()
                    && IsWindowVisible(hwnd).as_bool()
            }
        };
        #[cfg(test)]
        let pending = visible();
        while visible() && started.elapsed() < Duration::from_millis(600) {
            // Only the dedicated progress STA may wait. Keep it responsive
            // to late messages while Windows tears down the native dialog.
            unsafe {
                MsgWaitForMultipleObjectsEx(None, 10, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            if !pump() {
                break;
            }
        }
        #[cfg(test)]
        eprintln!(
            "copy UI: visible immediately after stop={pending}, teardown_ms={}, visible_now={}",
            started.elapsed().as_millis(),
            visible()
        );
    }
}
impl Drop for Dialog {
    fn drop(&mut self) {
        let result = unsafe { self.0.StopProgressDialog() };
        #[cfg(test)]
        eprintln!("copy UI: StopProgressDialog returned {result:?}");
        #[cfg(not(test))]
        let _ = result;
    }
}

fn pump() -> bool {
    let mut msg = MSG::default();
    for _ in 0..64 {
        if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            break;
        }
        if msg.message == WM_QUIT {
            return false;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

fn show(shared: &Shared, stop: HANDLE) -> windows::core::Result<()> {
    unsafe { OleInitialize(None) }?;
    let _apartment = Apartment;
    let dialog: IProgressDialog =
        unsafe { CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER) }?;
    unsafe {
        dialog.SetTitle(PCWSTR(i18n::wide("正在复制文件").as_ptr()))?;
        dialog.SetCancelMsg(
            PCWSTR(i18n::wide("正在取消复制并清理临时文件…").as_ptr()),
            None,
        )?;
        if WaitForSingleObject(stop, 0) != WAIT_TIMEOUT {
            return Ok(());
        }
        // No cross-thread owner: the file manager and both panes stay usable.
        // Avoid a permanent marquee because the scan can become determinate.
        dialog.StartProgressDialog(None, None, PROGDLG_NOTIME, None)?;
    }
    let dialog = Dialog(dialog);
    let mut speed = Speed::default();
    let mut next = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next {
            next = now + UPDATE;
            if unsafe { dialog.0.HasUserCancelled() }.as_bool() {
                shared.cancelled.store(true, Ordering::Release);
            }
            if !shared.cancelled.load(Ordering::Acquire) {
                let current = frame(shared, &mut speed, now);
                for (i, line) in current.lines.iter().enumerate() {
                    let wide: Vec<_> = line.encode_utf16().chain(Some(0)).collect();
                    let _ = unsafe {
                        dialog
                            .0
                            .SetLine((i + 1) as u32, PCWSTR(wide.as_ptr()), i == 0, None)
                    };
                }
                if let Some((done, total)) = current.fraction {
                    let _ = unsafe { dialog.0.SetProgress64(done, total) };
                }
            }
        }
        let timeout = next
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1) as u32;
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[stop]), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if wait == WAIT_OBJECT_0 || wait == WAIT_FAILED {
            break;
        }
        if wait != WAIT_TIMEOUT && !pump() {
            break;
        }
    }
    if unsafe { dialog.0.HasUserCancelled() }.as_bool() {
        shared.cancelled.store(true, Ordering::Release);
    }
    dialog.finish();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_and_parallel_lanes_report_one_64_bit_total_and_speed() {
        let _scope = i18n::Scope::english(false);
        let progress = CopyProgress::silent();
        progress.scanned(25, 5 << 30);
        progress.scanned(10, 3 << 30);
        let mut speed = Speed::default();
        let scan = frame(&progress.shared, &mut speed, Instant::now());
        assert_eq!(scan.fraction, None);
        assert_eq!(scan.lines[1], "已找到 25 个文件，共 5.00 GB");
        progress.begin(32, 8 << 30);
        progress.file(Path::new(r"E:\测试\大文件 甲.bin"));
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..4 {
                        progress.advance(256 << 20);
                        progress.completed();
                    }
                });
            }
        });
        let start = progress.shared.totals.get().unwrap().started;
        let copy = frame(&progress.shared, &mut speed, start + Duration::from_secs(2));
        assert_eq!(copy.fraction, Some((4 << 30, 8 << 30)));
        assert_eq!(copy.lines[0], "大文件 甲.bin");
        assert_eq!(copy.lines[1], "已复制 16 / 32 个文件  ·  50%");
        assert_eq!(copy.lines[2], "4.00 GB / 8.00 GB  ·  2.00 GB/s");
        let stalled = frame(&progress.shared, &mut speed, start + Duration::from_secs(3));
        assert!(stalled.lines[2].ends_with("0 字节/s"));
        assert!(!progress.finish());
    }

    #[test]
    fn empty_files_use_counts_and_cancel_belongs_to_one_copy_only() {
        let progress = CopyProgress::silent();
        progress.begin(2, 0);
        progress.completed();
        let snapshot = frame(&progress.shared, &mut Speed::default(), Instant::now());
        assert_eq!(snapshot.fraction, Some((1, 2)));
        assert!(snapshot.lines[1].ends_with("50%"));
        progress.cancel();
        assert!(progress.cancelled());
        assert!(progress.finish());
        let next = CopyProgress::silent();
        assert!(!next.cancelled());
        assert!(!next.finish());
    }

    #[test]
    #[ignore = "Requires a fresh ZSDesk.* desktop and ZSDESK_COPY_PROGRESS_TEST_UI=1"]
    fn native_copy_progress_and_cancel() -> anyhow::Result<()> {
        use anyhow::ensure;
        use windows::{
            core::{w, BOOL},
            Win32::{
                Foundation::{HWND, LPARAM, WPARAM},
                System::Threading::GetCurrentThreadId,
                UI::WindowsAndMessaging::*,
            },
        };
        #[link(name = "user32")]
        extern "system" {
            fn GetThreadDesktop(id: u32) -> *mut core::ffi::c_void;
            fn GetUserObjectInformationW(
                object: *mut core::ffi::c_void,
                index: i32,
                buffer: *mut core::ffi::c_void,
                size: u32,
                needed: *mut u32,
            ) -> i32;
        }
        ensure!(std::env::var("ZSDESK_COPY_PROGRESS_TEST_UI").as_deref() == Ok("1"));
        let mut desktop = [0u16; 260];
        let mut needed = 0;
        unsafe {
            let handle = GetThreadDesktop(GetCurrentThreadId());
            ensure!(
                !handle.is_null()
                    && GetUserObjectInformationW(
                        handle,
                        2,
                        desktop.as_mut_ptr().cast(),
                        std::mem::size_of_val(&desktop) as u32,
                        &mut needed
                    ) != 0
            );
        }
        ensure!(
            String::from_utf16_lossy(&desktop).starts_with("ZSDesk."),
            "private test desktop required"
        );

        // Restrict every dialog and nested button to this test process. Newer
        // Windows versions put Cancel under another container with ID zero.
        fn owned(window: HWND) -> bool {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
            }
            pid == std::process::id() && unsafe { IsWindowVisible(window) }.as_bool()
        }
        unsafe extern "system" fn button(hwnd: HWND, out: LPARAM) -> BOOL {
            if !owned(hwnd) {
                return true.into();
            }
            let mut value = [0u16; 64];
            let n = unsafe { GetClassNameW(hwnd, &mut value) }.max(0) as usize;
            if String::from_utf16_lossy(&value[..n]) != "Button" {
                return true.into();
            }
            let n = unsafe { GetWindowTextW(hwnd, &mut value) }.max(0) as usize;
            let label = String::from_utf16_lossy(&value[..n])
                .replace('&', "")
                .to_lowercase();
            if unsafe { GetDlgCtrlID(hwnd) } == IDCANCEL.0
                || matches!(label.as_str(), "取消" | "cancel")
            {
                unsafe {
                    *(out.0 as *mut HWND) = hwnd;
                }
                return false.into();
            }
            true.into()
        }
        fn dialog_and_cancel() -> Option<(HWND, HWND)> {
            let mut after = None;
            while let Ok(h) = unsafe { FindWindowExW(None, after, w!("#32770"), None) } {
                after = Some(h);
                if !owned(h) {
                    continue;
                }
                let mut value = [0u16; 160];
                let n = unsafe { GetWindowTextW(h, &mut value) }.max(0) as usize;
                if !String::from_utf16_lossy(&value[..n]).contains(i18n::text("正在复制文件"))
                {
                    continue;
                }
                let mut handle = HWND::default();
                let _ = unsafe {
                    EnumChildWindows(
                        Some(h),
                        Some(button),
                        LPARAM(&mut handle as *mut _ as isize),
                    )
                };
                if !handle.is_invalid()
                    && owned(handle)
                    && unsafe { GetAncestor(handle, GA_ROOT) } == h
                {
                    return Some((h, handle));
                }
            }
            None
        }
        let _scope = i18n::Scope::english(false);
        let progress = CopyProgress::start();
        progress.scanned(32, 8 << 30);
        let deadline = Instant::now() + Duration::from_secs(12);
        let (dialog, cancel) = loop {
            if let Some(pair) = dialog_and_cancel() {
                break pair;
            }
            ensure!(
                Instant::now() < deadline,
                "native scan dialog did not appear"
            );
            thread::sleep(Duration::from_millis(40));
        };
        progress.begin(32, 8 << 30);
        progress.file(Path::new("测试文件.bin"));
        progress.advance(3 << 30);
        progress.completed();
        thread::sleep(UPDATE * 3);
        ensure!(owned(dialog) && owned(cancel));
        unsafe {
            PostMessageW(Some(cancel), BM_CLICK, WPARAM(0), LPARAM(0))?;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !progress.cancelled() {
            ensure!(Instant::now() < deadline, "native cancel was not received");
            thread::sleep(Duration::from_millis(20));
        }
        let stopping = Instant::now();
        ensure!(progress.finish(), "last native cancel was lost");
        let joined = stopping.elapsed();
        let visible_after_join = owned(dialog);
        // Some Shell versions hide asynchronously even after COM teardown.
        // Fail on a lingering dialog, not on the scheduling of its final frame.
        while owned(dialog) && stopping.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        eprintln!(
            "copy UI: join_ms={}, visible_after_join={visible_after_join}, hidden_ms={}",
            joined.as_millis(),
            stopping.elapsed().as_millis()
        );
        ensure!(!owned(dialog), "cancel dialog outlived its batch after 2s");
        let next = CopyProgress::start();
        next.begin(1, 4096);
        next.advance(4096);
        next.completed();
        let quick = Instant::now();
        ensure!(!next.finish(), "a cancelled copy affected the next task");
        let delay = quick.elapsed();
        eprintln!("copy UI: quick completion {} us", delay.as_micros());
        ensure!(
            delay < Duration::from_millis(SHOW_DELAY_MS as u64),
            "quick copy paid the full progress startup delay"
        );
        ensure!(
            !owned(dialog) && dialog_and_cancel().is_none(),
            "a stale or quick-copy dialog is visible"
        );
        Ok(())
    }
}
