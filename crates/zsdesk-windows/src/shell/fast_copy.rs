//! Rust copies for ordinary files and trees. Only a read-only preflight can
//! return a batch to the Shell. A failed or cancelled job is never replayed.
use super::*;
use std::{
    ffi::OsString,
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[path = "fast_copy_io.rs"]
mod fast_copy_io;
#[path = "fast_copy_progress.rs"]
mod progress;
use progress::CopyProgress;

const MAX_LANES: usize = 4;
const BLOCK_SIZE: usize = 2 * 1024 * 1024;
const CANCELLED: HRESULT = HRESULT(0x800704c7u32 as i32);
// Multiple independent requests already have their own queue workers. Limit
// additional threads across the process, including during metadata checks.
static HELPERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Permit {
    fn acquire() -> Option<Self> {
        let used = HELPERS.fetch_add(1, Ordering::Relaxed);
        (used < MAX_LANES - 1).then_some(Self)
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        HELPERS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn batch<T: Send, E: Send>(
    count: usize,
    lanes: usize,
    task: impl Fn(usize) -> std::result::Result<T, E> + Sync,
) -> (Vec<T>, Option<E>) {
    batch_with(count, lanes, |i, _| task(i))
}

#[derive(Default)]
struct Lane {
    buffer: Vec<u8>,
    pinned: Option<(usize, Vec<fs::File>)>,
}
impl Lane {
    fn buffer(&mut self, len: u64) -> &mut [u8] {
        let needed = len.clamp(64 * 1024, BLOCK_SIZE as u64) as usize;
        if self.buffer.len() < needed {
            self.buffer.resize(needed, 0);
        }
        &mut self.buffer
    }
}

fn batch_with<T: Send, E: Send>(
    count: usize,
    lanes: usize,
    task: impl Fn(usize, &mut Lane) -> std::result::Result<T, E> + Sync,
) -> (Vec<T>, Option<E>) {
    let finished = Mutex::new(Vec::with_capacity(count));
    let error = for_each_lane(count, lanes, |i, lane| {
        let value = task(i, lane)?;
        finished.lock().unwrap().push((i, value));
        Ok(())
    });
    let mut values = finished.into_inner().unwrap();
    values.sort_unstable_by_key(|(i, _)| *i);
    (values.into_iter().map(|(_, v)| v).collect(), error)
}

// Nested files do not need per-item result storage. Only top-level items
// are returned to the selection and completion machinery.
fn for_each_lane<E: Send>(
    count: usize,
    lanes: usize,
    task: impl Fn(usize, &mut Lane) -> std::result::Result<(), E> + Sync,
) -> Option<E> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let work = || {
        let mut lane = Lane::default();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count {
                break;
            }
            if let Err(error) = task(index, &mut lane) {
                // Join all in-flight copies before cleanup or reporting.
                next.store(count, Ordering::Relaxed);
                failure.lock().unwrap().get_or_insert(error);
                break;
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..lanes.min(count) {
            let Some(permit) = Permit::acquire() else {
                break;
            };
            let run = &work;
            // If a helper cannot start, the caller still drains the batch.
            let _ = thread::Builder::new()
                .name("zsdesk-copy".into())
                .spawn_scoped(scope, move || {
                    let _permit = permit;
                    run();
                });
        }
        work();
    });
    failure.into_inner().unwrap()
}

fn regular_name(s: &std::ffi::OsStr) -> bool {
    let Some(s) = s.to_str() else {
        return false;
    };
    if s.is_empty()
        || s.ends_with(['.', ' '])
        || s.contains([':', '?', '*', '<', '>', '|', '"'])
        || s.chars().any(char::is_control)
    {
        return false;
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|v| {
            matches!(
                v,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

// None means Shell-only. UNC and mapped network drives use the same file
// APIs as local paths. Never reinterpret a Shell parsing name as a path.
fn network(path: &Path, drives: &mut HashMap<u8, bool>) -> Option<bool> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    if !matches!(parts.next(), Some(Component::RootDir))
        || !parts.all(|c| matches!(c, Component::Normal(n) if regular_name(n)))
    {
        return None;
    }
    match prefix.kind() {
        Prefix::Disk(letter) => {
            if let Some(remote) = drives.get(&letter) {
                return Some(*remote);
            }
            let root = [letter as u16, 58, 92, 0];
            let remote = match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
                2 | 3 => false,
                4 => true,
                _ => return None,
            };
            drives.insert(letter, remote);
            Some(remote)
        }
        Prefix::UNC(host, share) if regular_name(host) && regular_name(share) => Some(true),
        _ => None,
    }
}

fn ordinary_metadata(m: &fs::Metadata) -> bool {
    // System, reparse, offline, encrypted and recall-on-open/data-access.
    m.file_attributes() & (0x4 | 0x400 | 0x1000 | 0x4000 | 0x40000 | 0x400000) == 0
}

fn plain_folder(dir: &Path, verified: &mut HashSet<PathBuf>) -> bool {
    // Check each shared ancestor once per batch, never once per file.
    let pending: Vec<_> = dir
        .ancestors()
        .take_while(|p| !verified.contains(*p))
        .collect();
    for folder in pending.into_iter().rev() {
        if !fs::symlink_metadata(folder)
            .is_ok_and(|m| m.is_dir() && (folder.file_name().is_none() || ordinary_metadata(&m)))
        {
            return false;
        }
        verified.insert(folder.to_owned());
    }
    true
}

type CopyResult<T> = std::result::Result<T, HRESULT>;

fn code(error: io::Error) -> HRESULT {
    if matches!(error.raw_os_error(), Some(1235 | 1223)) {
        CANCELLED
    } else {
        io_error(error).code()
    }
}

fn check_cancel(progress: &CopyProgress) -> CopyResult<()> {
    if progress.cancelled() {
        Err(CANCELLED)
    } else {
        Ok(())
    }
}

fn lanes(remote: bool, count: usize) -> usize {
    if remote {
        MAX_LANES
    } else if count >= 8 {
        2
    } else {
        1
    }
}

// Directory handles disallow rename and deletion for the lifetime of a
// traversal. Reopening each component with OPEN_REPARSE_POINT also detects a
// junction substituted between enumeration and the transfer.
fn pin(path: &Path) -> CopyResult<fs::File> {
    let file = fs::File::options()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .map_err(code)?;
    let meta = file.metadata().map_err(code)?;
    if !meta.is_dir() || (path.file_name().is_some() && !ordinary_metadata(&meta)) {
        return Err(HRESULT::from_win32(1920));
    }
    Ok(file)
}

type FileId = (u32, u64);
fn identity(file: &fs::File) -> Option<FileId> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0).then_some((info.dwVolumeSerialNumber, index))
}

struct Tree {
    // Store the path of each directory once. A million siblings do not
    // need a million copies of the same absolute source and target prefixes.
    dirs: Vec<PathBuf>,
    entries: Vec<Member>,
}
struct Member {
    dir: usize,
    name: OsString,
    size: u64,
}
struct Root {
    output: PathBuf,
    size: u64,
    tree: Option<Tree>,
}
struct Plan {
    roots: Vec<Root>,
    remote: bool,
    files: u64,
    bytes: u64,
}
impl Plan {
    fn count(&mut self, len: u64, progress: &CopyProgress) -> CopyResult<()> {
        self.bytes = self
            .bytes
            .checked_add(len)
            .ok_or(HRESULT::from_win32(534))?;
        self.files += 1;
        progress.scanned(self.files, self.bytes);
        Ok(())
    }
}

fn scan_tree(
    source: &Path,
    plan: &mut Plan,
    progress: &CopyProgress,
    target_streams: bool,
) -> CopyResult<Option<Tree>> {
    let mut tree = Tree {
        dirs: vec![PathBuf::new()],
        entries: Vec::new(),
    };
    let mut index = 0;
    while index < tree.dirs.len() {
        check_cancel(progress)?;
        let relative = tree.dirs[index].clone();
        let here = source.join(&relative);
        progress.file(&here);
        let _pin = pin(&here)?;
        for entry in fs::read_dir(&here).map_err(code)? {
            check_cancel(progress)?;
            let entry = entry.map_err(code)?;
            let name = entry.file_name();
            // On Windows DirEntry::metadata uses the data returned by
            // directory enumeration, without a separate round trip per file.
            let meta = entry.metadata().map_err(code)?;
            if !regular_name(&name)
                || !ordinary_metadata(&meta)
                || (!target_streams && !fast_copy_io::streamless(&entry.path()))
            {
                return Ok(None);
            }
            if meta.is_dir() {
                tree.dirs.push(relative.join(name));
            } else if meta.is_file() {
                plan.count(meta.len(), progress)?;
                tree.entries.push(Member {
                    dir: index,
                    name,
                    size: meta.len(),
                });
            } else {
                return Ok(None);
            }
        }
        index += 1;
    }
    Ok(Some(tree))
}

fn plan(
    sources: &[PathBuf],
    destination: &Path,
    progress: &CopyProgress,
) -> CopyResult<Option<Plan>> {
    plan_for_volume(sources, destination, progress, |dir| {
        fast_copy_io::has_streams(dir).unwrap_or(false)
    })
}

fn plan_for_volume(
    sources: &[PathBuf],
    destination: &Path,
    progress: &CopyProgress,
    supports_streams: impl FnOnce(&fs::File) -> bool,
) -> CopyResult<Option<Plan>> {
    if sources.is_empty() {
        return Ok(None);
    }
    progress.file(&sources[0]);
    let mut drives = HashMap::new();
    let Some(mut remote) = network(destination, &mut drives) else {
        return Ok(None);
    };
    let mut names = HashSet::new();
    let mut parents = HashSet::new();
    let mut outputs = Vec::with_capacity(sources.len());
    for source in sources {
        check_cancel(progress)?;
        let Some(is_network) = network(source, &mut drives) else {
            return Ok(None);
        };
        remote |= is_network;
        let (Some(leaf), Some(parent)) = (source.file_name(), source.parent()) else {
            return Ok(None);
        };
        if parent == destination || !names.insert(leaf.to_string_lossy().to_uppercase()) {
            return Ok(None);
        }
        parents.insert(parent);
        outputs.push(destination.join(leaf));
    }
    if check_paths(&outputs).is_err() {
        return Ok(None);
    }
    let mut verified = HashSet::new();
    if !plain_folder(destination, &mut verified) {
        return Ok(None);
    }
    for dir in parents {
        check_cancel(progress)?;
        if !plain_folder(dir, &mut verified) {
            return Ok(None);
        }
    }
    // Query once per destination. Only FAT/exFAT and other destinations
    // without confirmed ADS support need the extra per-source checks.
    let Ok(dir) = pin(destination) else {
        return Ok(None);
    };
    let target_streams = supports_streams(&dir);
    let (metadata, failed) = batch(sources.len(), lanes(remote, sources.len()), |i| {
        if progress.cancelled() {
            return Err(());
        }
        let m = fs::symlink_metadata(&sources[i]).map_err(|_| ())?;
        if !ordinary_metadata(&m)
            || (!m.is_file() && !m.is_dir())
            || (!target_streams && !fast_copy_io::streamless(&sources[i]))
        {
            return Err(());
        }
        let absent = matches!(fs::symlink_metadata(&outputs[i]), Err(e) if e.kind()==io::ErrorKind::NotFound);
        Ok((m, absent))
    });
    check_cancel(progress)?;
    if failed.is_some() {
        return Ok(None);
    }
    // Checking every destination ancestor by volume/file ID catches spelling,
    // short-name and mapped-drive aliases of the selected source directory.
    if metadata.iter().any(|(m, _)| m.is_dir()) {
        let mut ancestors = HashSet::new();
        for dir in destination.ancestors() {
            check_cancel(progress)?;
            let file = pin(dir)?;
            if let Some(id) = identity(&file) {
                ancestors.insert(id);
            }
        }
        let canonical = fs::canonicalize(destination).unwrap_or_else(|_| destination.to_owned());
        let dest_key = PathBuf::from(canonical.to_string_lossy().to_uppercase());
        for (src, _) in sources
            .iter()
            .zip(&metadata)
            .filter(|(_, (m, _))| m.is_dir())
        {
            let file = pin(src)?;
            let actual = fs::canonicalize(src).unwrap_or_else(|_| src.clone());
            if identity(&file).is_some_and(|id| ancestors.contains(&id))
                || dest_key.starts_with(PathBuf::from(actual.to_string_lossy().to_uppercase()))
            {
                return Err(COPYENGINE_E_DEST_SUBTREE);
            }
        }
    }
    // Keep Windows' existing replace/rename prompts for real conflicts only.
    if metadata.iter().any(|(_, absent)| !*absent) {
        return Ok(None);
    }
    let mut plan = Plan {
        roots: Vec::with_capacity(outputs.len()),
        remote,
        files: 0,
        bytes: 0,
    };
    for ((source, output), (meta, _)) in sources.iter().zip(outputs).zip(metadata) {
        let tree = if meta.is_dir() {
            let Some(tree) = scan_tree(source, &mut plan, progress, target_streams)? else {
                return Ok(None);
            };
            Some(tree)
        } else {
            plan.count(meta.len(), progress)?;
            None
        };
        plan.roots.push(Root {
            output,
            size: meta.len(),
            tree,
        });
    }
    Ok(Some(plan))
}

fn copy_one(
    source: &Path,
    target: &Path,
    size: u64,
    lane: &mut Lane,
    progress: &CopyProgress,
) -> CopyResult<()> {
    check_cancel(progress)?;
    progress.file(source);
    fast_copy_io::copy_file(source, target, lane.buffer(size), |delta| {
        if delta != 0 {
            progress.advance(delta);
        }
        !progress.cancelled()
    })
    .map_err(code)?;
    progress.completed();
    Ok(())
}

fn pin_chain(root: &Path, relative: &Path) -> CopyResult<Vec<fs::File>> {
    let mut pins = Vec::new();
    let mut path = root.to_owned();
    for component in relative.components() {
        path.push(component);
        pins.push(pin(&path)?);
    }
    Ok(pins)
}

fn copy_tree(
    source: &Path,
    output: &Path,
    tree: &Tree,
    remote: bool,
    progress: &CopyProgress,
) -> CopyResult<()> {
    let parent = output.parent().ok_or(HRESULT::from_win32(87))?;
    let _source = pin(source)?;
    let stage = tempfile::Builder::new()
        .prefix(".zsdesk-copy-")
        .tempdir_in(parent)
        .map_err(code)?;
    let dir = stage.path();
    let result = (|| {
        let _stage = pin(dir)?;
        for relative in &tree.dirs[1..] {
            check_cancel(progress)?;
            let _guard = pin_chain(dir, relative.parent().unwrap_or(Path::new("")))?;
            fs::create_dir(dir.join(relative)).map_err(code)?;
        }
        let error = for_each_lane(
            tree.entries.len(),
            lanes(remote, tree.entries.len()),
            |i, lane| {
                let member = &tree.entries[i];
                let relative = &tree.dirs[member.dir];
                if lane.pinned.as_ref().map(|v| v.0) != Some(member.dir) {
                    let mut held = pin_chain(source, relative)?;
                    held.extend(pin_chain(dir, relative)?);
                    lane.pinned = Some((member.dir, held));
                }
                copy_one(
                    &source.join(relative).join(&member.name),
                    &dir.join(relative).join(&member.name),
                    member.size,
                    lane,
                    progress,
                )
            },
        );
        if let Some(error) = error {
            return Err(error);
        }
        let mut lane = Lane::default();
        for relative in tree.dirs.iter().rev() {
            check_cancel(progress)?;
            let _src = pin_chain(source, relative)?;
            let _dst = pin_chain(dir, relative)?;
            fast_copy_io::finish_directory(
                &source.join(relative),
                &dir.join(relative),
                lane.buffer(0),
                || !progress.cancelled(),
            )
            .map_err(code)?;
        }
        Ok(())
    })();
    result?;
    check_cancel(progress)?;
    // MoveFileEx without REPLACE_EXISTING cannot replace a late collision.
    unsafe {
        MoveFileExW(
            PCWSTR(wide(dir).as_ptr()),
            PCWSTR(wide(output).as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| e.code())?;
    let _ = stage.keep();
    Ok(())
}

fn outcome(outputs: Vec<PathBuf>, error: Option<HRESULT>) -> Outcome {
    let cancelled = error.is_some_and(is_cancelled);
    Outcome {
        aborted: error.is_some(),
        completed: outputs.len(),
        cancelled,
        skipped: false,
        created: None,
        outputs,
        outputs_truncated: false,
        error: error.filter(|_| !cancelled),
    }
}

fn execute(sources: &[PathBuf], plan: Plan, progress: &CopyProgress) -> Outcome {
    progress.begin(plan.files, plan.bytes);
    let mut outputs = Vec::with_capacity(sources.len());
    let result = (|| {
        let _destination = pin(plan.roots[0].output.parent().unwrap())?;
        let mut start = 0;
        while start < sources.len() {
            check_cancel(progress)?;
            let item = &plan.roots[start];
            if let Some(tree) = &item.tree {
                copy_tree(&sources[start], &item.output, tree, plan.remote, progress)?;
                outputs.push(item.output.clone());
                start += 1;
                continue;
            }
            let count = plan.roots[start..]
                .iter()
                .take_while(|item| item.tree.is_none())
                .count();
            let (finished, error) = batch_with(count, lanes(plan.remote, count), |i, lane| {
                let root = &plan.roots[start + i];
                copy_one(&sources[start + i], &root.output, root.size, lane, progress)?;
                Ok::<_, HRESULT>(root.output.clone())
            });
            outputs.extend(finished);
            if let Some(error) = error {
                return Err(error);
            }
            start += count;
        }
        Ok::<(), HRESULT>(())
    })();
    outcome(outputs, result.err())
}

pub(super) fn perform(request: &Request) -> Option<Outcome> {
    let destination = request.destination.as_deref()?;
    let progress = CopyProgress::start();
    let plan = match plan(&request.paths, destination, &progress) {
        Ok(Some(plan)) => plan,
        Ok(None) => {
            return progress
                .finish()
                .then(|| outcome(Vec::new(), Some(CANCELLED)))
        }
        Err(error) => return Some(outcome(Vec::new(), Some(error))),
    };
    let result = execute(&request.paths, plan, &progress);
    // A click after the final publication cannot revoke a successful copy.
    progress.finish();
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_unc_and_mapped_drives_without_contacting_a_server() {
        let mut drives = HashMap::from([(b'C', false), (b'Z', true)]);
        for p in [r"\\nas\设计\零件.txt", r"\\nas\共享", r"Z:\资料\文件.txt"] {
            assert_eq!(network(Path::new(p), &mut drives), Some(true), "{p}");
        }
        assert_eq!(
            network(Path::new(r"C:\work\test.bin"), &mut drives),
            Some(false)
        );
        for p in [
            r"ftp://host/pub/a",
            r"\\?\C:\data",
            r"\\.\C:\tmp",
            r"folder\file",
            r"C:\tmp\file:stream",
            r"C:\tmp\..\other",
            r"Z:\CON.txt",
            r"C:\tmp\file.",
            r"\\nas\share\LPT1",
            r"C:\tmp\name ",
        ] {
            assert_eq!(network(Path::new(p), &mut drives), None, "{p}");
        }
    }

    #[test]
    fn only_conflicts_fall_back_not_large_files_or_folders() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dst = root.join("目标");
        let other = root.join("other");
        fs::create_dir(&dst).unwrap();
        fs::create_dir(&other).unwrap();
        let first = root.join("first.txt");
        let second = other.join("FIRST.txt");
        for p in [&first, &second] {
            fs::write(p, b"test").unwrap();
        }
        let progress = CopyProgress::silent();
        assert!(plan(&[first.clone(), second], &dst, &progress)
            .unwrap()
            .is_none());
        assert!(plan(&[first.clone(), other], &dst, &progress)
            .unwrap()
            .is_some());
        assert!(plan(std::slice::from_ref(&first), root, &progress)
            .unwrap()
            .is_none());
        let big = root.join("large.bin");
        fs::File::create(&big)
            .unwrap()
            .set_len(8 * 1024 * 1024 + 1)
            .unwrap();
        assert!(plan(&[first.clone(), big], &dst, &progress)
            .unwrap()
            .is_some());
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
        let collision = dst.join("first.txt");
        fs::write(&collision, b"keep").unwrap();
        assert!(plan(&[first], &dst, &progress).unwrap().is_none());
        assert_eq!(fs::read(collision).unwrap(), b"keep");
    }

    #[test]
    fn streamless_destination_defers_the_whole_batch_before_writing() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = tmp.path().join("资料");
        let nested = folder.join("子目录");
        let dest = tmp.path().join("out");
        let plain = tmp.path().join("普通文件");
        let download = nested.join("下载.txt");
        fs::create_dir_all(&nested)?;
        fs::create_dir(&dest)?;
        fs::write(&plain, b"plain")?;
        fs::write(&download, b"content")?;
        // Override only the destination capability, not the stream enumeration.
        let can_copy = |sources: &[PathBuf]| {
            plan_for_volume(sources, &dest, &CopyProgress::silent(), |_| false)
                .unwrap()
                .is_some()
        };
        let batch = [plain.clone(), folder.clone()];
        assert!(can_copy(&batch));
        if !fast_copy_io::has_streams(&fs::File::open(&plain)?)? {
            return Ok(());
        }
        let zone = nested.join("下载.txt:Zone.Identifier");
        fs::write(&zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        assert!(!can_copy(&[plain, download]));
        assert!(!can_copy(&batch));
        fs::remove_file(zone)?;
        assert!(can_copy(&batch));
        fs::write(tmp.path().join("资料:备注"), b"root ADS")?;
        assert!(!can_copy(&batch));
        assert_eq!(fs::read_dir(&dest)?.count(), 0);

        let progress = CopyProgress::silent();
        let roots = std::slice::from_ref(&folder);
        let ready = plan(roots, &dest, &progress).unwrap().unwrap();
        let done = execute(roots, ready, &progress);
        assert!(!done.aborted, "{done:?}");
        assert_eq!(fs::read(dest.join("资料:备注"))?, b"root ADS");
        assert_eq!(fs::read(dest.join(r"资料\子目录\下载.txt"))?, b"content");
        Ok(())
    }

    #[test]
    fn recursive_copy_rejects_descendants_and_preserves_unrelated_siblings() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("项目");
        let nested = source.join("附件").join("二级");
        let dest = tmp.path().join("项目-归档");
        fs::create_dir_all(&nested)?;
        fs::create_dir(&dest)?;
        fs::write(source.join("清单.txt"), "样本")?;
        let sources = std::slice::from_ref(&source);
        for invalid in [&source, &nested] {
            let result = plan(sources, invalid, &CopyProgress::silent());
            assert!(matches!(result,Err(e) if e==COPYENGINE_E_DEST_SUBTREE));
        }
        let progress = CopyProgress::silent();
        let ready = plan(sources, &dest, &progress).unwrap().unwrap();
        let done = execute(sources, ready, &progress);
        assert!(!done.aborted, "{done:?}");
        assert_eq!(done.outputs, [dest.join("项目")]);
        assert!(dest.join(r"项目\附件\二级").is_dir());
        assert_eq!(fs::read_to_string(dest.join(r"项目\清单.txt"))?, "样本");
        assert_eq!(fs::read_dir(&dest)?.count(), 1);
        Ok(())
    }

    #[test]
    fn cancelled_or_interrupted_trees_never_publish_or_replace_a_folder() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("tree");
        let dest = tmp.path().join("out");
        fs::create_dir_all(source.join("nested"))?;
        fs::create_dir(&dest)?;
        let keep = source.join("a.txt");
        fs::write(&keep, b"keep")?;
        let mut perms = keep.metadata()?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&keep, perms)?;
        let vanishing = source.join("nested").join("b.txt");
        fs::write(&vanishing, b"later")?;
        let sources = std::slice::from_ref(&source);

        let progress = CopyProgress::silent();
        let ready = plan(sources, &dest, &progress).unwrap().unwrap();
        progress.cancel();
        let cancelled = execute(sources, ready, &progress);
        assert!(cancelled.aborted && cancelled.cancelled && cancelled.error.is_none());
        assert_eq!(fs::read_dir(&dest)?.count(), 0);

        let progress = CopyProgress::silent();
        let ready = plan(sources, &dest, &progress).unwrap().unwrap();
        fs::remove_file(&vanishing)?;
        let failed = execute(sources, ready, &progress);
        assert!(failed.aborted && !failed.cancelled && failed.completed == 0);
        assert_eq!(
            fs::read_dir(&dest)?.count(),
            0,
            "private staging tree leaked"
        );

        let progress = CopyProgress::silent();
        let ready = plan(sources, &dest, &progress).unwrap().unwrap();
        fs::create_dir(dest.join("tree"))?;
        fs::write(dest.join(r"tree\a.txt"), b"late collision")?;
        let collision = execute(sources, ready, &progress);
        assert!(collision.aborted && collision.completed == 0);
        assert_eq!(fs::read_dir(&dest)?.count(), 1);
        assert_eq!(fs::read(dest.join(r"tree\a.txt"))?, b"late collision");
        assert_eq!(fs::read(&keep)?, b"keep");
        assert!(keep.metadata()?.permissions().readonly());
        Ok(())
    }

    #[test]
    fn more_than_1024_direct_files_and_nested_files_stay_in_rust() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = tmp.path().join("source");
        let destination = tmp.path().join("target");
        fs::create_dir(&folder)?;
        fs::create_dir(&destination)?;
        let mut paths = Vec::new();
        for i in 0..1030u32 {
            let path = folder.join(format!("n-{i:04}"));
            fs::write(&path, i.to_le_bytes())?;
            paths.push(path);
        }
        let progress = CopyProgress::silent();
        let direct = plan(&paths, &destination, &progress).unwrap().unwrap();
        assert_eq!(direct.files, 1030);
        let roots = std::slice::from_ref(&folder);
        let tree = plan(roots, &destination, &progress).unwrap().unwrap();
        assert_eq!((tree.files, tree.bytes), (1030, 4120));
        let result = execute(roots, tree, &progress);
        assert_eq!(result.completed, 1, "{result:?}");
        assert_eq!(fs::read_dir(destination.join("source"))?.count(), 1030);
        for i in [0u32, 512, 1029] {
            assert_eq!(
                fs::read(destination.join("source").join(format!("n-{i:04}")))?,
                i.to_le_bytes()
            );
        }
        Ok(())
    }

    #[test]
    fn a_late_collision_stops_the_copy_and_preserves_successful_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let dst = temp.path().join("out");
        fs::create_dir(&dst).unwrap();
        let sources: Vec<_> = ["零.txt", "一.txt", "二.txt"]
            .iter()
            .map(|s| temp.path().join(s))
            .collect();
        for path in &sources {
            fs::write(path, b"original").unwrap();
        }
        let progress = CopyProgress::silent();
        let ready = plan(&sources, &dst, &progress).unwrap().unwrap();
        fs::write(dst.join("一.txt"), b"created after preflight").unwrap();
        let result = execute(&sources, ready, &progress);
        assert!(result.aborted && result.error.is_some());
        assert_eq!(result.completed, 1);
        assert_eq!(result.outputs, vec![dst.join("零.txt")]);
        assert_eq!(
            fs::read(dst.join("一.txt")).unwrap(),
            b"created after preflight"
        );
        assert!(!dst.join("二.txt").exists());
        assert!(sources.iter().all(|p| fs::read(p).unwrap() == b"original"));
    }

    #[test]
    fn parallel_batch_copies_each_file_once_in_selection_order() {
        let temp = tempfile::tempdir().unwrap();
        let dst = temp.path().join("new");
        fs::create_dir(&dst).unwrap();
        let sources: Vec<_> = (0..48)
            .map(|i| {
                let p = temp.path().join(format!("数据 {i}.bin"));
                fs::write(&p, vec![i as u8; i * 100]).unwrap();
                p
            })
            .collect();
        let mut request = prepare_request(
            HWND::default(),
            sources.clone(),
            Some(dst.clone()),
            Operation::Copy,
            None,
        )
        .unwrap();
        request.direct = false;
        assert!(direct_ops::perform(&request).is_none());
        request.direct = true;
        let done = super::super::super::perform(&request, false).unwrap();
        assert!(!done.aborted && !done.outputs_truncated && done.error.is_none());
        assert_eq!(done.completed, sources.len());
        assert_eq!(done.outputs.len(), sources.len());
        for (p, output) in sources.iter().zip(done.outputs) {
            assert_eq!(output, dst.join(p.file_name().unwrap()));
            assert_eq!(fs::read(output).unwrap(), fs::read(p).unwrap());
        }
    }

    #[test]
    fn batch_propagates_error_and_joins_in_flight_work() {
        let successes = AtomicUsize::new(0);
        let (done, error) = batch(128, MAX_LANES, |i| {
            if i == 5 {
                return Err("interrupted");
            }
            successes.fetch_add(1, Ordering::Relaxed);
            Ok(i)
        });
        assert_eq!(error, Some("interrupted"));
        assert_eq!(done.len(), successes.load(Ordering::Relaxed));
        assert!(!done.contains(&5));
        assert!(done.windows(2).all(|v| v[0] < v[1]));
    }
}
