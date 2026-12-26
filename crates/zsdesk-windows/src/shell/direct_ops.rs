//! Opt-in filesystem operations. Never replay a partial batch via IFileOperation.
use super::*;
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Component, Prefix},
};
use windows::Win32::{
    Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS},
    UI::WindowsAndMessaging::*,
};

const FAST_COPY: usize = 4;
static OPTIONS: AtomicUsize = AtomicUsize::new(FAST_COPY);
#[path = "fast_copy.rs"]
mod fast_copy;

pub fn configure_fast_operations(ui: &zsdesk_core::model::explorer::ExplorerUi) {
    OPTIONS.store(
        usize::from(ui.fast_move) | (usize::from(ui.fast_delete) << 1) | (usize::from(ui.fast_copy) << 2),
        Ordering::Relaxed,
    );
}

pub(super) fn enabled(operation: Operation) -> bool {
    let bits = OPTIONS.load(Ordering::Relaxed);
    match operation {
        Operation::Copy => bits & FAST_COPY != 0,
        Operation::Move => bits & 1 != 0,
        Operation::Delete { .. } => bits & 2 != 0,
        _ => false,
    }
}

// Drive-root, UNC, device namespace, traversal and alternate data streams
// must never be passed to the direct deletion path.
fn drive(path: &Path) -> Option<u8> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        return None;
    }
    if !parts.all(|c| matches!(c,Component::Normal(n) if !n.to_string_lossy().contains(':'))) {
        return None;
    }
    Some(letter.to_ascii_uppercase())
}
fn ordinary(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & (0x400 | 0x4 | 0x1000) == 0)
}
fn supported(request: &Request) -> bool {
    if !request.direct || request.paths.is_empty() {
        return false;
    }
    let dest = match request.operation {
        Operation::Move => match request.destination.as_deref() {
            Some(p) if p.is_dir() && ordinary(p) && drive(p).is_some() => drive(p),
            _ => return false,
        },
        Operation::Delete { .. } => None,
        _ => return false,
    };
    request.paths.iter().all(|p| {
        p.file_name().is_some()
            && drive(p).is_some_and(|d| dest.is_none_or(|target| target == d))
            && ordinary(p)
    })
}

fn confirm_delete(request: &Request) -> bool {
    let owner = HWND(request.owner as *mut _);
    if !unsafe { IsWindow(Some(owner)) }.as_bool()
        || unsafe { GetWindowThreadProcessId(owner, None) } != request.thread
    {
        return false;
    }
    let mut message = if zsdesk_core::i18n::is_english() {
        format!("Permanently delete {} item(s), including folder contents?\nThis bypasses the Recycle Bin and cannot be undone.",request.paths.len())
    } else {
        format!(
            "永久删除选中的 {} 项及文件夹中的全部内容？\n不会移入回收站，无法撤销。",
            request.paths.len()
        )
    };
    for path in request.paths.iter().take(5) {
        message.push('\n');
        message.push_str(&path.to_string_lossy());
    }
    if request.paths.len() > 5 {
        message.push_str("\n…");
    }
    unsafe {
        MessageBoxW(
            Some(owner),
            &windows::core::HSTRING::from(message),
            w!("ZSDesk"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub(super) fn run(request: &Request, confirm: impl FnOnce(&Request) -> bool) -> Option<Outcome> {
    if !supported(request) {
        return None;
    }
    let mut result = Outcome {
        aborted: false,
        created: None,
        completed: 0,
        cancelled: false,
        skipped: false,
        outputs: Vec::new(),
        outputs_truncated: false,
        error: None,
    };
    if matches!(request.operation, Operation::Delete { .. }) && !confirm(request) {
        result.aborted = true;
        result.cancelled = true;
        return Some(result);
    }
    for source in &request.paths {
        let action = || -> Result<Option<PathBuf>> {
            if !ordinary(source) {
                return Err(Error::from_hresult(HRESULT(0x80070005u32 as i32)));
            }
            if request.operation == Operation::Move {
                let output = request
                    .destination
                    .as_ref()
                    .unwrap()
                    .join(source.file_name().unwrap());
                // No REPLACE_EXISTING and no COPY_ALLOWED. Even a destination
                // created between validation and rename cannot be overwritten.
                unsafe {
                    MoveFileExW(
                        PCWSTR(wide(source).as_ptr()),
                        PCWSTR(wide(&output).as_ptr()),
                        MOVE_FILE_FLAGS(0),
                    )
                }?;
                return Ok(Some(output));
            }
            let m = fs::symlink_metadata(source).map_err(io_error)?;
            if m.is_dir() {
                fs::remove_dir_all(source)
            } else {
                fs::remove_file(source)
            }
            .map_err(io_error)?;
            Ok(None)
        };
        match action() {
            Ok(output) => {
                result.completed += 1;
                if let Some(target) = output {
                    result.outputs.push(target);
                }
            }
            Err(e) => {
                result.aborted = true;
                result.error = Some(e.code());
                break;
            }
        }
    }
    Some(result)
}
fn io_error(error: std::io::Error) -> Error {
    Error::from_hresult(HRESULT::from_win32(error.raw_os_error().unwrap_or(1) as u32))
}
pub(super) fn perform(request: &Request) -> Option<Outcome> {
    if request.operation == Operation::Copy && request.direct {
        return fast_copy::perform(request);
    }
    run(request, confirm_delete)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_paths_exclude_non_disk_names() {
        for path in [
            r"\\server\share\a",
            r"C:\a\..\b",
            r"C:\a:b",
            r"\\?\C:\a",
            r"a\b",
        ] {
            assert_eq!(drive(Path::new(path)), None);
        }
        assert_eq!(drive(Path::new(r"e:\文件夹\甲")), Some(b'E'));
    }
    #[test]
    fn direct_move_never_overwrites_and_delete_requires_consent() {
        let root = std::env::temp_dir().join(format!("zsdesk-direct-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Fixture(root.clone());
        let dest = root.join("目标");
        fs::create_dir(&dest).unwrap();
        let item = root.join("a & b.txt");
        fs::write(&item, b"original").unwrap();
        let new = dest.join(item.file_name().unwrap());
        fs::write(&new, b"keep").unwrap();
        let mut request = prepare_request(
            HWND::default(),
            vec![item.clone()],
            Some(dest.clone()),
            Operation::Move,
            None,
        )
        .unwrap();
        request.direct = true;
        assert!(run(&request, |_| panic!()).unwrap().aborted);
        assert_eq!(fs::read(&new).unwrap(), b"keep");
        assert!(item.exists());
        fs::remove_file(&new).unwrap();
        let moved = run(&request, |_| panic!()).unwrap();
        assert_eq!(moved.outputs, vec![new.clone()]);
        assert!(!item.exists());
        request.paths = vec![dest.clone()];
        request.destination = None;
        request.operation = Operation::Delete { permanent: true };
        assert!(run(&request, |_| false).unwrap().cancelled);
        assert_eq!(fs::read(&new).unwrap(), b"original");
        assert_eq!(run(&request, |_| true).unwrap().completed, 1);
        assert!(!dest.exists());
    }
}
