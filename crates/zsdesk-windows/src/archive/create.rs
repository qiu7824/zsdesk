//! Stream one member at a time. Only the publication move makes a ZIP visible
//! under its final name, including when cancellation races the last write.
use super::*;
use std::time::{Duration, Instant};

const CHUNK: usize = 256 * 1024;
const INTERVAL: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipPhase {
    Scanning,
    Writing,
    Finishing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipProgress {
    /// Uncompressed input bytes already passed to the encoder.
    pub processed_bytes: u64,
    /// None for directory trees, which are enumerated only once.
    pub total_bytes: Option<u64>,
    pub current_name: String,
    pub phase: ZipPhase,
    pub completed_files: u64,
}

struct Progress<F> {
    snapshot: ZipProgress,
    callback: F,
    last: Instant,
}

impl<F: FnMut(&ZipProgress) -> bool> Progress<F> {
    fn report(&mut self, force: bool) -> bool {
        if !force && self.last.elapsed() < INTERVAL {
            return true;
        }
        self.last = Instant::now();
        (self.callback)(&self.snapshot)
    }

    fn item(&mut self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.snapshot.current_name.clear();
        self.snapshot.current_name.push_str(&name);
    }
}

// ZIP32 reserves 0xffffffff for both lengths. Incompressible input may
// expand under Deflate, and the local header must be sized before writing.
fn needs_zip64(length: u64) -> bool {
    length
        .saturating_add(length.div_ceil(16))
        .saturating_add(64)
        >= u64::from(u32::MAX)
}

fn metadata(path: &Path) -> Result<fs::Metadata> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("无法读取 {}", path.display()))?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
        "不支持将重解析点作为普通文件压缩：{}",
        path.display()
    );
    Ok(meta)
}

// Advance one entry, retaining a directory iterator only for each ancestor.
// This also bounds the interval between cancellation checks in wide folders.
fn next_path(
    roots: &mut std::slice::Iter<'_, PathBuf>,
    stack: &mut Vec<fs::ReadDir>,
) -> io::Result<Option<PathBuf>> {
    while let Some(entries) = stack.last_mut() {
        if let Some(entry) = entries.next() {
            return Ok(Some(entry?.path()));
        }
        stack.pop();
    }
    Ok(roots.next().cloned())
}

fn write_members(
    paths: &[PathBuf],
    parent: &Path,
    output: &Path,
    progress: &mut Progress<impl FnMut(&ZipProgress) -> bool>,
) -> Result<bool> {
    let mut writer = ZipWriter::new(BufWriter::with_capacity(CHUNK, File::create_new(output)?));
    let mut roots = paths.iter();
    let mut stack = Vec::new();
    let mut buffer = vec![0; CHUNK];
    progress.snapshot.phase = ZipPhase::Writing;
    progress.item(&paths[0]);
    if !progress.report(true) {
        return Ok(false);
    }
    while let Some(path) = next_path(&mut roots, &mut stack)? {
        progress.item(&path);
        if !progress.report(false) {
            return Ok(false);
        }
        let member = (|| -> Result<bool> {
            let meta = metadata(&path)?;
            let name = path
                .strip_prefix(parent)?
                .to_str()
                .context("ZIP 文件名无法表示为 Unicode")?
                .replace('\\', "/");
            let mut options = SimpleFileOptions::default();
            if let Some(date) = timestamp(&meta) {
                options = options.last_modified_time(date);
            }
            if meta.is_dir() {
                progress.snapshot.total_bytes = None;
                writer.add_directory(name, options)?;
                stack.push(fs::read_dir(&path)?);
                return Ok(true);
            }
            ensure!(meta.is_file(), "不支持此文件类型");
            let mut file = File::options().read(true).share_mode(1).open(&path)?;
            let expected = file.metadata()?.len();
            writer.start_file(name, options.large_file(needs_zip64(expected)))?;
            let mut copied = 0;
            loop {
                let count = match file.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                };
                writer.write_all(&buffer[..count])?;
                copied += count as u64;
                let first = progress.snapshot.processed_bytes == 0;
                progress.snapshot.processed_bytes = progress
                    .snapshot
                    .processed_bytes
                    .checked_add(count as u64)
                    .context("压缩数据量过大")?;
                if !progress.report(first) {
                    return Ok(false);
                }
            }
            ensure!(copied == expected, "压缩期间文件大小改变");
            progress.snapshot.completed_files += 1;
            Ok(true)
        })();
        if !member.with_context(|| format!("压缩失败：{}", path.display()))? {
            return Ok(false);
        }
    }
    progress.snapshot.phase = ZipPhase::Finishing;
    progress.snapshot.total_bytes = Some(progress.snapshot.processed_bytes);
    if !progress.report(true) {
        return Ok(false);
    }
    let mut finished = writer.finish()?;
    finished.flush()?;
    if !progress.report(false) {
        return Ok(false);
    }
    finished.get_ref().sync_all()?;
    Ok(true)
}

pub fn compress_zip(paths: &[PathBuf]) -> Result<PathBuf> {
    compress_zip_with_progress(paths, |_| true)?.context("压缩已取消")
}

/// The callback runs on the caller's worker thread. Return false to cancel.
/// Ok(None) means no ZIP was published. Never cancel after a successful move.
pub fn compress_zip_with_progress(
    paths: &[PathBuf],
    callback: impl FnMut(&ZipProgress) -> bool,
) -> Result<Option<PathBuf>> {
    let first = paths.first().context("请选择要压缩的文件或文件夹")?;
    let parent = first.parent().context("无法在此处生成 ZIP")?;
    ensure!(
        paths.iter().all(|p| p.parent() == Some(parent)),
        "所选项目需要位于同一文件夹"
    );
    let mut progress = Progress {
        snapshot: ZipProgress {
            processed_bytes: 0,
            total_bytes: None,
            current_name: String::new(),
            phase: ZipPhase::Scanning,
            completed_files: 0,
        },
        callback,
        last: Instant::now(),
    };
    progress.item(first);
    if !progress.report(true) {
        return Ok(None);
    }
    // Only stat the immediate selection. Do not prewalk a tree to calculate a
    // percentage, including on slow shares. Recheck each member when opened.
    let mut total = Some(0u64);
    for path in paths {
        progress.item(path);
        if !progress.report(false) {
            return Ok(None);
        }
        let meta = metadata(path)?;
        if meta.is_dir() {
            total = None;
            break;
        }
        total = total.and_then(|n| n.checked_add(meta.len()));
    }
    progress.snapshot.total_bytes = total;
    let stem = if paths.len() > 1 {
        parent.file_name()
    } else if total.is_none() {
        first.file_name()
    } else {
        first.file_stem()
    }
    .unwrap_or(OsStr::new("Archive"));
    let stage = tempfile::Builder::new()
        .prefix(".zsdesk-zip-")
        .tempdir_in(parent)?;
    let output = stage.path().join("archive.zip");
    let result = write_members(paths, parent, &output, &mut progress).and_then(|ready| {
        if !ready || !progress.report(true) {
            return Ok(None);
        }
        publish_if(&output, parent, stem, ".zip", || progress.report(false))
    });
    if matches!(result, Ok(None)) {
        stage.close().context("无法清理取消的压缩任务")?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip64_covers_both_size_fields_and_deflate_expansion() {
        let limit = u64::from(u32::MAX);
        assert!(!needs_zip64(0));
        assert!(!needs_zip64(3 << 30));
        for n in [
            limit - (1 << 20),
            limit - 1,
            limit,
            limit + 1,
            5 << 30,
            u64::MAX,
        ] {
            assert!(needs_zip64(n), "{n}");
        }
    }
}
