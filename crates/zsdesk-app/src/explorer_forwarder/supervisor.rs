//! The resident STA already has a timer. It must be able to restart forwarding
//! even when the forwarding STA itself is blocked in a foreign Shell call.
use super::{
    run_forwarder, same_path,
    visibility_guard::{awake_ms as now, HEARTBEAT_TIMEOUT_MS},
};
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};
use windows::Win32::System::{
    Com::{CoCancelCall, CoDisableCallCancellation, CoEnableCallCancellation},
    Threading::GetCurrentThreadId,
};

const STOPPED: u64 = u64::MAX;
const CANCEL_MS: u64 = 4500;
const REPLACE_MS: u64 = HEARTBEAT_TIMEOUT_MS + 2000;

pub(super) struct Progress {
    pulse: AtomicU64,
    // Cleared before thread exit, under the cancellation lock, to prevent
    // calling CoCancelCall on a recycled Windows thread ID.
    thread_id: Mutex<u32>,
}

impl Progress {
    fn new(stamp: u64) -> Self {
        Self {
            pulse: AtomicU64::new(stamp),
            thread_id: Mutex::new(0),
        }
    }
    pub(super) fn pulse(&self) -> bool {
        let previous = self.pulse.load(Ordering::Acquire);
        previous != STOPPED
            && self
                .pulse
                .compare_exchange(previous, now(), Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }
    pub(super) fn stopped(&self) -> bool {
        self.pulse.load(Ordering::Acquire) == STOPPED
    }
    pub(super) fn enable_cancellation(&self) -> impl Drop + '_ {
        struct Registration<'a>(&'a Progress, bool);
        impl Drop for Registration<'_> {
            fn drop(&mut self) {
                if self.1 {
                    *self.0.thread_id.lock().unwrap_or_else(|e| e.into_inner()) = 0;
                    let _ = unsafe { CoDisableCallCancellation(None) };
                }
            }
        }
        let enabled = unsafe { CoEnableCallCancellation(None) }.is_ok();
        if enabled {
            *self.thread_id.lock().unwrap_or_else(|e| e.into_inner()) =
                unsafe { GetCurrentThreadId() };
        }
        Registration(self, enabled)
    }
    fn cancel(&self) {
        if let Ok(id) = self.thread_id.try_lock() {
            if *id != 0 {
                let _ = unsafe { CoCancelCall(*id, 0) };
            }
        }
    }
}

struct Worker {
    progress: Arc<Progress>,
    handle: JoinHandle<()>,
}
impl Worker {
    fn start(profile: PathBuf) -> Result<Self> {
        let progress = Arc::new(Progress::new(now()));
        let signal = progress.clone();
        let handle = thread::Builder::new()
            .name("zsdesk-explorer-forwarding".into())
            .stack_size(512 * 1024)
            .spawn(move || run_forwarder(profile, signal))?;
        Ok(Self { progress, handle })
    }
}

#[derive(Default)]
struct Watch {
    suspect: Option<u64>,
    cancelled: bool,
}
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Wait,
    Cancel,
    Replace,
}
impl Watch {
    fn check(&mut self, stamp: u64, last: u64, spare: bool) -> Action {
        let age = stamp.saturating_sub(last);
        if age < CANCEL_MS || self.suspect != Some(last) {
            // A single long gap may be sleep/resume. Require another timer
            // sample with no progress before taking any action.
            self.suspect = (age >= CANCEL_MS).then_some(last);
            self.cancelled = false;
            return Action::Wait;
        }
        if !self.cancelled {
            self.cancelled = true;
            return Action::Cancel;
        }
        if age >= REPLACE_MS && spare {
            Action::Replace
        } else {
            Action::Wait
        }
    }
}

pub struct Bridge {
    profile: PathBuf,
    worker: Option<Worker>,
    retired: Option<JoinHandle<()>>,
    watch: Watch,
    retry_at: u64,
}
impl Bridge {
    pub fn start(profile: &Path) -> Result<Option<Self>> {
        if !same_path(
            &std::path::absolute(profile)?,
            &std::path::absolute(crate::storage::config_path())?,
        ) {
            return Ok(None);
        }
        Ok(Some(Self {
            profile: profile.to_owned(),
            worker: Some(Worker::start(profile.to_owned())?),
            retired: None,
            watch: Watch::default(),
            retry_at: now() + 2000,
        }))
    }

    pub fn poll(&mut self) {
        self.poll_at(now());
    }
    fn poll_at(&mut self, stamp: u64) {
        if self.retired.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(done) = self.retired.take() {
                let _ = done.join();
            }
        }
        if let Some(worker) = &self.worker {
            if worker.handle.is_finished() {
                if let Some(done) = self.worker.take() {
                    let _ = done.handle.join();
                }
                crate::window::diagnostics::record("explorer-forwarding", "worker-exited", None);
            } else {
                let last = worker.progress.pulse.load(Ordering::Acquire);
                match self.watch.check(stamp, last, self.retired.is_none()) {
                    Action::Wait => return,
                    Action::Cancel => {
                        worker.progress.cancel();
                        crate::window::diagnostics::record(
                            "explorer-forwarding",
                            "worker-cancel-requested",
                            None,
                        );
                        return;
                    }
                    Action::Replace => {
                        // The guard has its own shorter fail-open deadline. Do not
                        // replace a worker that has made progress in the meantime.
                        if worker
                            .progress
                            .pulse
                            .compare_exchange(last, STOPPED, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                        {
                            return;
                        }
                        self.retired = self.worker.take().map(|w| w.handle);
                        crate::window::diagnostics::record(
                            "explorer-forwarding",
                            "worker-replaced",
                            None,
                        );
                    }
                }
            }
        }
        if stamp < self.retry_at {
            return;
        }
        self.retry_at = stamp.saturating_add(2000);
        self.watch = Watch::default();
        match Worker::start(self.profile.clone()) {
            Ok(worker) => self.worker = Some(worker),
            Err(_) => crate::window::diagnostics::record(
                "explorer-forwarding",
                "worker-start-failed",
                None,
            ),
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.progress.pulse.store(STOPPED, Ordering::Release);
            worker.progress.cancel();
            if worker.handle.is_finished() {
                let _ = worker.handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overnight_pause_with_a_live_worker_does_not_trigger_recovery() {
        let mut watch = Watch::default();
        let day = 86_400_000;
        assert_eq!(watch.check(day, 1, true), Action::Wait);
        assert_eq!(watch.check(day + 250, day + 200, true), Action::Wait);
        for i in 0..50_000 {
            let t = day + i * 2000;
            assert_eq!(watch.check(t + 200, t, true), Action::Wait);
        }
    }

    #[test]
    fn blocked_worker_is_cancelled_then_replaced_only_after_guard_expiry() {
        let mut watch = Watch::default();
        let last = 86_400_000;
        assert_eq!(watch.check(last + CANCEL_MS, last, true), Action::Wait);
        assert_eq!(
            watch.check(last + CANCEL_MS + 250, last, true),
            Action::Cancel
        );
        assert_eq!(
            watch.check(last + HEARTBEAT_TIMEOUT_MS, last, true),
            Action::Wait
        );
        assert_eq!(watch.check(last + REPLACE_MS, last, false), Action::Wait);
        assert_eq!(watch.check(last + REPLACE_MS, last, true), Action::Replace);
        let old = Progress::new(last);
        old.pulse.store(STOPPED, Ordering::Release);
        assert!(!old.pulse());
        assert!(old.stopped());
    }

    #[test]
    fn retired_thread_cannot_reenter_after_a_late_result() {
        let progress = Arc::new(Progress::new(now().saturating_sub(REPLACE_MS)));
        let stalled = progress.clone();
        let (release, wait) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            if wait.recv().is_ok() {
                assert!(!stalled.pulse());
            }
        });
        let mut bridge = Bridge {
            profile: PathBuf::new(),
            worker: Some(Worker {
                progress: progress.clone(),
                handle,
            }),
            retired: None,
            watch: Watch::default(),
            retry_at: u64::MAX, // Keep this fixture independent of the installed profile.
        };
        let stamp = progress.pulse.load(Ordering::Acquire) + REPLACE_MS;
        bridge.poll_at(stamp);
        bridge.poll_at(stamp + 250);
        assert!(!progress.stopped());
        bridge.poll_at(stamp + 500);
        assert!(progress.stopped());
        assert!(bridge.worker.is_none());
        release.send(()).unwrap();
        bridge.retired.take().unwrap().join().unwrap();
    }
}
