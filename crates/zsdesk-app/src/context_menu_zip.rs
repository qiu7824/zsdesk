//! The isolated menu STA owns only the progress UI. The encoder receives
//! ordinary paths and a single replaceable progress snapshot, never Shell COM
//! objects. Closing the source file window does not cancel a committed job.
use super::{pump, wait_signal, wide};
use anyhow::{Context, Result};
use std::{
    os::windows::io::AsRawHandle,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Shell::{
            CLSID_ProgressDialog, IProgressDialog, PROGDLG_MARQUEEPROGRESS, PROGDLG_NOTIME,
        },
    },
};
use zsdesk_core::i18n::text;
use zsdesk_ui::chrome::format_size;
use zsdesk_windows::archive::{compress_zip_with_progress, ZipPhase, ZipProgress};

const SHOW_DELAY: Duration = Duration::from_millis(300);
const UPDATE_PERIOD: Duration = Duration::from_millis(80);

#[derive(Default)]
struct State {
    cancelled: AtomicBool,
    latest: Mutex<Option<ZipProgress>>,
}

impl State {
    fn report(&self, progress: &ZipProgress) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return false;
        }
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(progress.clone());
        true
    }
}

struct Dialog(IProgressDialog);

impl Drop for Dialog {
    fn drop(&mut self) {
        let _ = unsafe { self.0.StopProgressDialog() };
    }
}

fn description(progress: &ZipProgress) -> String {
    match progress.phase {
        ZipPhase::Scanning => text("正在检查要压缩的项目…").into(),
        ZipPhase::Finishing => text("正在写入 ZIP 目录并保存…").into(),
        ZipPhase::Writing => {
            let bytes = format_size(progress.processed_bytes);
            if let Some(total) = progress
                .total_bytes
                .filter(|&n| n > 0 && n >= progress.processed_bytes)
            {
                format!("{bytes} / {}", format_size(total))
            } else {
                zsdesk_core::tr_format!(
                    "已处理 {}，已完成 {} 个文件",
                    bytes,
                    progress.completed_files
                )
            }
        }
    }
}

impl Dialog {
    fn open(progress: &ZipProgress) -> windows::core::Result<Self> {
        let dialog: IProgressDialog =
            unsafe { CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER) }?;
        let marquee = progress.total_bytes.unwrap_or(0) == 0;
        let flags = PROGDLG_NOTIME | if marquee { PROGDLG_MARQUEEPROGRESS } else { 0 };
        unsafe {
            dialog.SetTitle(PCWSTR(wide(text("正在压缩到 ZIP 文件")).as_ptr()))?;
            dialog.SetCancelMsg(
                PCWSTR(wide(text("正在取消压缩并清理临时文件…")).as_ptr()),
                None,
            )?;
            // No modal flag or cross-process owner. The user can keep using
            // either pane while the operation is in progress.
            dialog.StartProgressDialog(None, None, flags, None)?;
        }
        Ok(Self(dialog))
    }

    fn update(&self, progress: &ZipProgress) -> bool {
        unsafe {
            if self.0.HasUserCancelled().as_bool() {
                return false;
            }
            let filename = if progress.phase == ZipPhase::Finishing {
                ""
            } else {
                &progress.current_name
            };
            let _ = self
                .0
                .SetLine(1, PCWSTR(wide(filename).as_ptr()), true, None);
            let _ = self.0.SetLine(
                2,
                PCWSTR(wide(&description(progress)).as_ptr()),
                false,
                None,
            );
            if let Some(total) = progress.total_bytes.filter(|&n| n > 0) {
                let _ = self
                    .0
                    .SetProgress64(progress.processed_bytes.min(total), total);
            }
        }
        true
    }
}

// Wait on the worker's thread handle and the message queue together. Never
// join a running encoder on the STA, including during a slow disk flush.
fn drive(
    work: impl FnOnce(&State) -> Result<Option<PathBuf>> + Send + 'static,
    mut update: impl FnMut(&ZipProgress) -> bool,
) -> Result<Option<PathBuf>> {
    let state = Arc::new(State::default());
    let worker = state.clone();
    let job = std::thread::Builder::new()
        .name("zsdesk-zip".into())
        .spawn(move || work(&worker))
        .context("无法启动 ZIP 压缩任务")?;
    let handle = job.as_raw_handle() as usize;
    let mut last = Instant::now();
    loop {
        let timeout = UPDATE_PERIOD
            .saturating_sub(last.elapsed())
            .as_millis()
            .max(1) as u32;
        if wait_signal(&[handle], timeout) == Some(0) {
            break;
        }
        pump(0);
        if last.elapsed() >= UPDATE_PERIOD {
            last = Instant::now();
            if !state.cancelled.load(Ordering::Acquire) {
                let current = state
                    .latest
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current.as_ref().is_some_and(|progress| !update(progress)) {
                    state.cancelled.store(true, Ordering::Release);
                }
            }
        }
    }
    job.join()
        .map_err(|_| anyhow::anyhow!("ZIP 压缩任务异常退出"))?
}

pub(super) fn run(paths: Vec<PathBuf>) -> Result<Option<PathBuf>> {
    let start = Instant::now();
    let mut dialog = None;
    let mut attempted = false;
    drive(
        move |state| compress_zip_with_progress(&paths, |value| state.report(value)),
        |progress| {
            if !attempted && start.elapsed() >= SHOW_DELAY {
                attempted = true;
                match Dialog::open(progress) {
                    Ok(value) => dialog = Some(value),
                    Err(error) => crate::window::diagnostics::record(
                        "zip",
                        "progress-unavailable",
                        Some(error.code().0),
                    ),
                }
            }
            dialog.as_ref().is_none_or(|value| value.update(progress))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(processed: u64, total: Option<u64>) -> ZipProgress {
        ZipProgress {
            phase: ZipPhase::Writing,
            current_name: "视频 片段.dat".to_owned(),
            processed_bytes: processed,
            total_bytes: total,
            completed_files: 7,
        }
    }

    #[test]
    fn byte_counts_remain_64_bit_and_folders_never_show_a_false_total() {
        let _language = zsdesk_core::i18n::Scope::english(false);
        assert_eq!(
            description(&progress(5 << 30, Some(8 << 30))),
            "5.00 GB / 8.00 GB"
        );
        assert_eq!(
            description(&progress(5 << 30, None)),
            "已处理 5.00 GB，已完成 7 个文件"
        );
        let mut done = progress(5 << 30, Some(5 << 30));
        done.phase = ZipPhase::Finishing;
        assert!(description(&done).contains("保存"));
    }

    #[test]
    fn ui_can_cancel_while_the_encoder_is_waiting_for_input() -> Result<()> {
        let ui = std::thread::current().id();
        let mut delivered = false;
        let result = drive(
            move |state| {
                assert_ne!(std::thread::current().id(), ui);
                let value = progress(1 << 30, None);
                let deadline = Instant::now() + Duration::from_secs(5);
                while state.report(&value) {
                    anyhow::ensure!(Instant::now() < deadline, "cancel never reached worker");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(None)
            },
            |value| {
                assert_eq!(std::thread::current().id(), ui);
                assert_eq!(value.processed_bytes, 1 << 30);
                delivered = true;
                false
            },
        )?;
        assert!(delivered && result.is_none());
        Ok(())
    }
}
