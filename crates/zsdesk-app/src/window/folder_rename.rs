//! Track open folders across renames by other file managers. Shell events
//! cover all tabs, including restored ones. A local file ID covers managers
//! using raw filesystem calls without a Shell notification.
use super::*;
use crate::explorer_forwarder::same_path;
use std::{
    fs::File,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, Prefix},
};
use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
use zsdesk_windows::shell::notify::{read_change, ChangeNotify};

pub(super) const CHANGED: u32 = WM_APP + 0x4d2;

#[derive(Default)]
pub(super) struct Tracker {
    subscription: Option<ChangeNotify>,
    tabs: HashMap<u64, Folder>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Id(u32, u64);
struct Folder {
    path: PathBuf,
    id: Id,
}

fn open(path: &Path) -> Option<File> {
    File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
        .ok()
}
fn identity(file: &File) -> Option<Id> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let flags = info.dwFileAttributes;
    (index != 0
        && flags & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT).0
            == FILE_ATTRIBUTE_DIRECTORY.0)
        .then_some(Id(info.dwVolumeSerialNumber, index))
}

fn drive(path: &Path) -> Option<[u16; 4]> {
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    let root = [letter as u16, 58, 92, 0];
    (path.is_absolute() && unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == 3).then_some(root)
}

impl Folder {
    fn capture(path: &Path) -> Option<Self> {
        if path.parent().is_none() || !file_layout::ordinary_folder(path) {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            id: identity(&open(path)?)?,
        })
    }

    fn relocated(&self) -> Option<(PathBuf, PathBuf)> {
        // The volume hint can be an ordinary directory handle. Never open
        // a raw volume, retain directory handles, scan siblings or poll.
        let root = drive(&self.path)?;
        let root = open(Path::new(&String::from_utf16_lossy(&root[..3])))?;
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                FileId: self.id.1 as i64,
            },
        };
        let handle = unsafe {
            OpenFileById(
                HANDLE(root.as_raw_handle()),
                &desc,
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        }
        .ok()?;
        let found = unsafe { File::from_raw_handle(handle.0) };
        if identity(&found)? != self.id {
            return None;
        }
        let actual = crate::fast_search::path_key_native(&rename_follow::final_path(&found)?);
        if actual == self.path || !usable(&actual) || drive(&actual)? != drive(&self.path)? {
            return None;
        }
        let (mut from, mut to) = (self.path.as_path(), actual.as_path());
        // If an ancestor was renamed, repair other tabs below it as well.
        // A child moved between two still-existing parents is only a move
        // of that child, regardless of its unchanged basename.
        while from.file_name() == to.file_name() {
            let (Some(a), Some(b)) = (from.parent(), to.parent()) else {
                break;
            };
            if a.parent().is_none() || b.parent().is_none() || !matches!(a.try_exists(), Ok(false))
            {
                break;
            }
            (from, to) = (a, b);
        }
        Some((from.to_owned(), to.to_owned()))
    }
}

fn usable(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

struct Rename<'a> {
    old: &'a Path,
    new: &'a Path,
    depth: usize,
}
impl Rename<'_> {
    fn map(&self, path: &Path) -> Option<PathBuf> {
        let prefix = path
            .ancestors()
            .nth(path.components().count().checked_sub(self.depth)?)?;
        if !same_path(prefix, self.old) {
            return None;
        }
        let tail = path.strip_prefix(prefix).ok()?;
        let replaced = if tail.as_os_str().is_empty() {
            self.new.to_owned()
        } else {
            self.new.join(tail)
        };
        (replaced != path).then_some(replaced)
    }
    fn location(&self, value: &mut ShellLocation) {
        if let ShellLocation::Path(path)
        | ShellLocation::Search {
            scope: Some(path), ..
        } = value
        {
            if let Some(next) = self.map(path) {
                *path = next;
            }
        }
    }
    fn affects(&self, tab: &ExplorerTab) -> bool {
        match tab.current() {
            ShellLocation::Path(path)
            | ShellLocation::Search {
                scope: Some(path), ..
            } => self.map(path).is_some(),
            _ => false,
        }
    }
}

impl WindowState {
    pub(super) fn track_shown_folder(&mut self) {
        self.folder_watch = None;
        if self.picker.is_some() {
            return;
        }
        let tracker = &mut self.folder_renames;
        if tracker.subscription.is_none() {
            tracker.subscription = ChangeNotify::folder_renames(self.hwnd, CHANGED);
        }
        let Some(id) = self.shown_tab else { return };
        let Some(tab) = self.session.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if let Some(folder) = tab.current().as_path().and_then(Folder::capture) {
            self.folder_watch = folder.path.parent().and_then(folder_sizes::FilesystemWatch::directory_names);
            tracker.tabs.insert(id, folder);
        } else {
            tracker.tabs.remove(&id);
        }
        if tracker.tabs.len() > self.session.tabs.len() + self.session.secondary_pane.tabs.len() + 8
        {
            tracker.tabs.retain(|id, _| {
                self.session
                    .tabs
                    .iter()
                    .chain(&self.session.secondary_pane.tabs)
                    .any(|tab| tab.id == *id)
            });
        }
    }

    /// Raw renames need not produce a Shell event, and an already focused
    /// window need not get WM_ACTIVATE. Sample just the kernel signal on
    /// the existing status tick. There is at most one watch per live pane.
    pub(super) fn check_folder_signals(&mut self) {
        fn signalled(watch: &mut Option<folder_sizes::FilesystemWatch>) -> bool {
            match watch.as_ref().map(|handle|handle.changed()) {
                Some(Ok(changed)) => changed,
                Some(Err(_)) => { *watch=None; true }
                None => false,
            }
        }
        let primary = signalled(&mut self.folder_watch);
        let secondary = signalled(&mut self.other_pane.folder_watch);
        if primary || secondary {
            self.reconcile_visible_folders();
        }
    }

    pub(super) fn reconcile_tab_folder(&mut self, index: usize) -> bool {
        let Some(tab) = self.session.tabs.get(index) else {
            return false;
        };
        let Some((old, new)) = self
            .folder_renames
            .tabs
            .get(&tab.id)
            .filter(|f| tab.current().as_path() == Some(f.path.as_path()))
            .and_then(Folder::relocated)
        else {
            return false;
        };
        self.rebind_folders(&old, &new);
        true
    }

    pub(super) fn reconcile_visible_folders(&mut self) {
        if self.folder_renames.tabs.is_empty() {
            return;
        }
        self.reconcile_tab_folder(self.session.active_tab);
        if self.session.ui.dual_pane && self.other_pane.browser.is_some() {
            if let Some((old, new)) = self
                .session
                .secondary_pane
                .tabs
                .get(self.session.secondary_pane.active_tab)
                .and_then(|tab| {
                    self.folder_renames
                        .tabs
                        .get(&tab.id)
                        .filter(|f| tab.current().as_path() == Some(f.path.as_path()))
                })
                .and_then(Folder::relocated)
            {
                self.rebind_folders(&old, &new);
            }
        }
    }

    pub(super) fn folder_renamed(&mut self, wp: WPARAM, lp: LPARAM) {
        let event = read_change(wp, lp);
        if !event.is_rename() {
            return;
        }
        if let (Some(old), Some(new)) = (event.first, event.second) {
            let (old, new) = (Path::new(&old), Path::new(&new));
            if old == new || !usable(old) || !usable(new) {
                return;
            }
            // A late duplicate event must not steal a tab newly opened on
            // a replacement folder with the original name.
            if let Some(known) = self
                .folder_renames
                .tabs
                .values()
                .find(|f| same_path(&f.path, old))
            {
                if Folder::capture(new).is_some_and(|f| f.id != known.id) {
                    return;
                }
            }
            self.rebind_folders(old, new);
        }
    }

    fn rebind_folders(&mut self, old: &Path, new: &Path) {
        let rename = Rename {
            old,
            new,
            depth: old.components().count(),
        };
        let mut changed = self.rebind_pane(&rename);
        if self.other_pane.browser.is_some() {
            let background = self.background_pane;
            self.swap_pane_runtime();
            self.background_pane = !background;
            changed |= self.rebind_pane(&rename);
            self.swap_pane_runtime();
            self.background_pane = background;
        } else {
            for tab in &mut self.session.secondary_pane.tabs {
                changed |= tab.remap_folders(|path| rename.map(path));
            }
        }
        if !changed {
            return;
        }
        for folder in self.folder_renames.tabs.values_mut() {
            if let Some(next) = rename.map(&folder.path) {
                folder.path = next;
            }
        }
        self.crumbs_for = None;
        unsafe {
            self.rebuild_tabs();
        }
        self.position_children();
        self.invalidate();
        if unsafe { SetTimer(Some(self.hwnd), TIMER_NAV_SAVE, 420, None) } == 0 {
            self.save();
        }
    }

    fn rebind_pane(&mut self, rename: &Rename<'_>) -> bool {
        let active = self.session.active_tab();
        let shown_changed = self.shown_tab == Some(active.id) && rename.affects(active);
        let pending_changed = self
            .pending
            .as_ref()
            .is_some_and(|p| rename.affects(&p.tab));
        let mut changed = false;
        for tab in &mut self.session.tabs {
            changed |= tab.remap_folders(|path| rename.map(path));
        }
        for request in self.pending.iter_mut().chain(self.queued.iter_mut()) {
            changed |= request.tab.remap_folders(|path| rename.map(path));
        }
        if !changed {
            return false;
        }
        for controls in self.search_panel.tabs.values_mut() {
            if let Some(scope) = &mut controls.scope {
                if let Some(next) = rename.map(scope) {
                    *scope = next;
                }
            }
            if let Some(origin) = &mut controls.origin {
                rename.location(origin);
            }
        }
        for location in self
            .search_scope
            .iter_mut()
            .chain(self.search_result.iter_mut())
        {
            rename.location(location);
        }
        if pending_changed || (shown_changed && self.pending.is_none()) {
            // Retire the stale DefView and its source before replaying the
            // latest destination. A late parent/failure callback cannot
            // overwrite the new path or strand a queued tab switch.
            let request = self
                .queued
                .take()
                .or_else(|| self.pending.take())
                .unwrap_or_else(|| NavigationRequest::new(self.session.active_tab().clone()));
            self.pending = None;
            self.shown_tab = None;
            self.browser = None;
            unsafe {
                self.request_navigation(request);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_prefix_preserves_boundaries_case_history_and_search_scope() {
        let old = Path::new(r"C:\项目\旧名");
        let rename = Rename {
            old,
            new: Path::new(r"C:\项目\新名"),
            depth: old.components().count(),
        };
        let mut tab = ExplorerTab::new(8, ShellLocation::Path(r"c:\项目\旧名\子目录".into()));
        tab.locked = true;
        tab.navigate(ShellLocation::Path(r"C:\项目\旧名-相似".into()));
        tab.navigate(ShellLocation::Search {
            query: "合同".into(),
            scope: Some(old.into()),
        });
        tab.go_back();
        assert!(tab.remap_folders(|p| rename.map(p)));
        assert_eq!(
            tab.current().as_path(),
            Some(Path::new(r"C:\项目\旧名-相似"))
        );
        assert_eq!(
            tab.go_back().unwrap().as_path(),
            Some(Path::new(r"C:\项目\新名\子目录"))
        );
        tab.go_forward();
        assert!(
            matches!(tab.go_forward(),Some(ShellLocation::Search{scope:Some(p),..})if p==rename.new)
        );
        assert!(tab.locked && !tab.remap_folders(|p| rename.map(p)));
        let case = Rename {
            old: Path::new(r"C:\Old"),
            new: Path::new(r"C:\OLD"),
            depth: 3,
        };
        assert_eq!(
            case.map(Path::new(r"C:\Old\a")).as_deref(),
            Some(Path::new(r"C:\OLD\a"))
        );
        assert!(case.map(Path::new(r"C:\OLD\a")).is_none());
        assert!(!usable(Path::new(r"C:\$Recycle.Bin\SID\old")));
        assert!(!usable(Path::new(r"C:\")));
        assert!(drive(Path::new(r"\\host\share\test")).is_none());
    }

    #[test]
    fn raw_rename_reopens_identity_even_when_old_name_is_reused() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("zsdesk-folder-rename-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for name in ["上一级", "外部改名"] {
                    let _ = std::fs::remove_dir(self.0.join(name).join("子目录"));
                    let _ = std::fs::remove_dir(self.0.join(name));
                }
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let old = dir.join("上一级");
        let new = dir.join("外部改名");
        std::fs::create_dir_all(old.join("子目录"))?;
        let Some(folder) = Folder::capture(&old.join("子目录")) else {
            return Ok(());
        };
        assert!(folder.relocated().is_none());
        std::fs::rename(&old, &new)?;
        assert_eq!(folder.relocated(), Some((old.clone(), new.clone())));
        std::fs::create_dir_all(old.join("子目录"))?;
        assert_eq!(
            folder.relocated(),
            Some((old.join("子目录"), new.join("子目录")))
        );
        Ok(())
    }
}
