//! Opt-in copies of small, ordinary files. All probes run on the transfer
//! worker. Only a wholly read-only preflight may return a batch to the Shell.
use super::*;
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, GetDriveTypeW, COPY_FILE_COPY_SYMLINK, COPY_FILE_FAIL_IF_EXISTS,
};

const MAX_FILES: usize = 1024;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const MAX_LANES: usize = 4;
// Multiple independent requests already have their own queue workers. Limit
// additional threads across the process, including during metadata checks.
static HELPERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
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
    let next = AtomicUsize::new(0);
    let finished = Mutex::new((Vec::with_capacity(count), None));
    let work = || loop {
        let index = next.fetch_add(1, Ordering::Relaxed);
        if index >= count {
            break;
        }
        let result = task(index);
        let mut state = finished.lock().unwrap();
        match result {
            Ok(value) => state.0.push((index, value)),
            Err(error) => {
                // Stop handing out work, but join and account for every
                // successful in-flight copy before reporting partial failure.
                next.store(count, Ordering::Relaxed);
                state.1.get_or_insert(error);
                break;
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..lanes.min(count) {
            let used = HELPERS.fetch_add(1, Ordering::Relaxed);
            let permit = Permit;
            if used >= MAX_LANES - 1 {
                break;
            }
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
    let (mut values, error) = finished.into_inner().unwrap();
    values.sort_unstable_by_key(|(i, _)| *i);
    (values.into_iter().map(|(_, v)| v).collect(), error)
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
                3 => false,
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

struct Plan {
    outputs: Vec<PathBuf>,
    lanes: usize,
}
fn plan(sources: &[PathBuf], destination: &Path) -> Option<Plan> {
    if !(1..=MAX_FILES).contains(&sources.len()) {
        return None;
    }
    let mut drives = HashMap::new();
    let mut remote = network(destination, &mut drives)?;
    let mut names = HashSet::new();
    let mut parents = HashSet::new();
    let mut outputs = Vec::with_capacity(sources.len());
    for source in sources {
        remote |= network(source, &mut drives)?;
        let leaf = source.file_name()?;
        let parent = source.parent()?;
        if parent == destination || !names.insert(leaf.to_str()?.to_uppercase()) {
            return None;
        }
        parents.insert(parent);
        outputs.push(destination.join(leaf));
    }
    check_paths(&outputs).ok()?;
    let mut verified = HashSet::new();
    if !plain_folder(destination, &mut verified)
        || !parents
            .into_iter()
            .all(|dir| plain_folder(dir, &mut verified))
    {
        return None;
    }
    let lanes = if remote {
        MAX_LANES
    } else if sources.len() >= 8 {
        2
    } else {
        1
    };
    let (sizes, failed) = batch(sources.len(), lanes, |i| {
        let m = fs::symlink_metadata(&sources[i]).map_err(|_| ())?;
        if !m.is_file()
            || !ordinary_metadata(&m)
            || m.len() > MAX_FILE
            || !matches!(fs::symlink_metadata(&outputs[i]), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(());
        }
        Ok(m.len())
    });
    if failed.is_some() || sizes.iter().sum::<u64>() > MAX_TOTAL {
        return None;
    }
    Some(Plan { outputs, lanes })
}

fn execute(sources: &[PathBuf], plan: Plan) -> Outcome {
    let (outputs, error) = batch(sources.len(), plan.lanes, |i| {
        let target = &plan.outputs[i];
        // The existence probe is only for normal collision UI. This flag
        // prevents overwrites even if someone creates the target afterwards.
        unsafe {
            CopyFileExW(
                PCWSTR(wide(&sources[i]).as_ptr()),
                PCWSTR(wide(target).as_ptr()),
                None,
                None,
                None,
                COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK,
            )
        }
        .map_err(|e| e.code())?;
        Ok::<_, HRESULT>(target.clone())
    });
    Outcome {
        aborted: error.is_some(),
        completed: outputs.len(),
        cancelled: error.is_some_and(is_cancelled),
        skipped: false,
        created: None,
        outputs,
        outputs_truncated: false,
        error,
    }
}

pub(super) fn perform(request: &Request) -> Option<Outcome> {
    let plan = plan(&request.paths, request.destination.as_deref()?)?;
    Some(execute(&request.paths, plan))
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
    fn preflight_falls_back_as_a_whole_for_conflicts_folders_and_large_files() {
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
        assert!(plan(&[first.clone(), second], &dst).is_none());
        assert!(plan(&[first.clone(), other], &dst).is_none());
        assert!(plan(std::slice::from_ref(&first), root).is_none());
        let big = root.join("large.bin");
        fs::File::create(&big)
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        assert!(plan(&[first.clone(), big], &dst).is_none());
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
        let collision = dst.join("first.txt");
        fs::write(&collision, b"keep").unwrap();
        assert!(plan(&[first], &dst).is_none());
        assert_eq!(fs::read(collision).unwrap(), b"keep");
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
        let ready = plan(&sources, &dst).unwrap();
        fs::write(dst.join("一.txt"), b"created after preflight").unwrap();
        let result = execute(&sources, ready);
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
