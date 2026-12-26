//! The local recently-closed list belongs to the profile, not the last
//! window to save its open tabs. Store oldest first and consume by stable ID.
use super::{write_atomic, SAVE_LOCK};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
use zsdesk_core::model::explorer::{ExplorerTab, ShellLocation};

#[derive(Default, Serialize, Deserialize)]
struct History {
    serial: u64,
    tabs: Vec<ExplorerTab>,
}

pub(crate) enum Change {
    Refresh,
    Trim,
    Close(Vec<ExplorerTab>),
    Window(Vec<ExplorerTab>),
    Reopen(Option<u64>),
}

pub(crate) fn edit(
    profile: &Path,
    limit: usize,
    change: Change,
    cache: &mut Vec<ExplorerTab>,
) -> Result<Option<ExplorerTab>> {
    let _guard = SAVE_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("history lock"))?;
    let file = profile.with_extension("closed-tabs.json");
    let mut history: History = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => History::default(),
        Err(e) => return Err(e.into()),
    };
    let limit = limit.clamp(1, 100);
    let original_len = history.tabs.len();
    for tab in &mut history.tabs {
        tab.normalize();
        history.serial = history.serial.max(tab.id);
    }
    let is_window = matches!(change, Change::Window(_));
    let mut changed = false;
    let mut restored = None;
    match change {
        Change::Refresh => {}
        Change::Trim => changed = original_len > limit,
        Change::Close(tabs) | Change::Window(tabs) => {
            for mut tab in tabs {
                if tab.locked || !tab.can_remember_closed() {
                    continue;
                }
                // Repeated exits after restoring a session should not crowd
                // out all the other closed folders with identical entries.
                if is_window {
                    if matches!(tab.current(), ShellLocation::ThisPc) {
                        continue;
                    }
                    history
                        .tabs
                        .retain(|other| other.current() != tab.current());
                }
                history.serial = history
                    .serial
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("history id overflow"))?;
                tab.id = history.serial;
                history.tabs.push(tab);
                changed = true;
            }
        }
        Change::Reopen(id) => {
            let at = history
                .tabs
                .iter()
                .rposition(|tab| id.is_none_or(|id| tab.id == id));
            if let Some(index) = at {
                restored = Some(history.tabs.remove(index));
                changed = true;
            }
        }
    }
    history
        .tabs
        .drain(..history.tabs.len().saturating_sub(limit));
    if changed {
        ensure!(
            profile.is_absolute(),
            "history needs an absolute profile path"
        );
        write_atomic(&file, &serde_json::to_vec(&history)?)?;
    }
    *cache = history.tabs;
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zsdesk_core::model::explorer::{ExplorerSession, ExplorerUi};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(1);
            let dir = std::env::temp_dir().join(format!(
                "zsdesk-history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir.join("explorer-session.json"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.with_extension("closed-tabs.json"));
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_dir(self.0.parent().unwrap());
        }
    }
    fn folder(index: usize) -> ExplorerTab {
        // Different windows can allocate the same live tab ID.
        let mut tab = ExplorerTab::new(1, ShellLocation::ThisPc);
        tab.navigate(ShellLocation::Path(format!(r"C:\测试\{index}\同名").into()));
        tab
    }

    #[test]
    fn closed_tabs_survive_restart_and_restore_an_exact_entry_with_back_history() -> Result<()> {
        let f = Fixture::new();
        let mut a = Vec::new();
        let ui: ExplorerUi = serde_json::from_str("{}")?;
        assert_eq!(ui.closed_tab_limit, 10);
        assert!(ui.fast_copy);
        edit(
            &f.0,
            10,
            Change::Close((1..=20).map(folder).collect()),
            &mut a,
        )?;
        assert_eq!(a.len(), 10);
        assert_eq!(a[0].current(), folder(11).current());
        let selected = a[3].id;
        let latest = a.last().unwrap().id;
        drop(a);
        let mut restarted = Vec::new();
        edit(&f.0, 10, Change::Refresh, &mut restarted)?;
        assert_eq!(restarted.len(), 10);
        let mut tab = edit(&f.0, 10, Change::Reopen(Some(selected)), &mut restarted)?.unwrap();
        assert_eq!(tab.current(), folder(14).current());
        assert_eq!(tab.go_back(), Some(&ShellLocation::ThisPc));
        assert_eq!(restarted.len(), 9);
        assert_eq!(restarted.last().unwrap().id, latest);
        let mut second = Vec::new();
        assert!(edit(&f.0, 10, Change::Reopen(Some(selected)), &mut second)?.is_none());
        assert_eq!(
            edit(&f.0, 10, Change::Reopen(None), &mut second)?
                .unwrap()
                .id,
            latest
        );
        edit(&f.0, 10, Change::Refresh, &mut restarted)?;
        assert_eq!(restarted.len(), 8);
        Ok(())
    }
    #[test]
    fn closed_tabs_merge_windows_and_trim_without_resurrecting_stale_entries() -> Result<()> {
        let f = Fixture::new();
        let mut a = Vec::new();
        let mut b = Vec::new();
        edit(&f.0, 37, Change::Close(vec![folder(0)]), &mut a)?;
        edit(
            &f.0,
            37,
            Change::Window((1..=25).map(folder).collect()),
            &mut b,
        )?;
        edit(
            &f.0,
            37,
            Change::Window(vec![folder(24), folder(25)]),
            &mut a,
        )?;
        assert_eq!(a.len(), 26);
        assert_eq!(a.last().unwrap().current(), folder(25).current());
        edit(&f.0, 5, Change::Trim, &mut b)?;
        super::super::save(&f.0, &ExplorerSession::default())?;
        edit(&f.0, 37, Change::Refresh, &mut a)?;
        assert_eq!(a.len(), 5);
        assert_eq!(a[0].current(), folder(21).current());
        assert_eq!(a.last().unwrap().current(), folder(25).current());
        let mut locked = folder(30);
        locked.locked = true;
        let mut sensitive = ExplorerTab::new(
            2,
            ShellLocation::Shell {
                parsing_name: "ftp://user:secret@server/".into(),
                title: "FTP".into(),
                pidl: None,
            },
        );
        sensitive.navigate(ShellLocation::ThisPc);
        edit(
            &f.0,
            37,
            Change::Window(vec![locked, ExplorerTab::new(1, ShellLocation::ThisPc)]),
            &mut b,
        )?;
        edit(&f.0, 37, Change::Close(vec![sensitive]), &mut b)?;
        assert_eq!(a, b);
        assert!(!fs::read_to_string(f.0.with_extension("closed-tabs.json"))?.contains("secret"));
        Ok(())
    }
    #[test]
    fn closed_tabs_do_not_replace_a_damaged_history_file() -> Result<()> {
        let f = Fixture::new();
        let path = f.0.with_extension("closed-tabs.json");
        fs::write(&path, b"{")?;
        assert!(edit(&f.0, 10, Change::Close(vec![folder(1)]), &mut Vec::new()).is_err());
        assert_eq!(fs::read(path)?, b"{");
        Ok(())
    }
}
