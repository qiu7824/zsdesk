//! Sequential, no-replace copies for the file-transfer workers. The plan
//! validates the parent directories; each file is checked again on its handle.
use std::{
    ffi::{OsStr, OsString},
    fs::{File, Metadata},
    io::{self, Read, Write},
    mem::{offset_of, size_of_val},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::Win32::System::SystemServices::FILE_NAMED_STREAMS;
use windows_sys::Win32::{
    Foundation::{
        ERROR_BUFFER_OVERFLOW, ERROR_FILE_INVALID, ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER,
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED,
        ERROR_REQUEST_ABORTED,
    },
    Storage::FileSystem::*,
};

const FLAGS: u32 = FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT;
const PRESERVE: u32 = FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
    | FILE_ATTRIBUTE_TEMPORARY;

fn error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

fn check_kind(file: &File, directory: bool) -> io::Result<Metadata> {
    let info = file.metadata()?;
    let unsafe_flags = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_ENCRYPTED
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if info.is_dir() != directory || info.file_attributes() & unsafe_flags != 0 {
        return Err(error(ERROR_NOT_SUPPORTED));
    }
    Ok(info)
}

fn open_source(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FLAGS)
        .open(path)
}

fn set_info<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, value: &T) -> io::Result<()> {
    // SAFETY: Both callers pass the complete repr(C) struct for this class.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            (value as *const T).cast(),
            size_of_val(value) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// A failed CREATE_NEW never constructs this guard. Delete the newly created
// object by handle, never by a path which might have been replaced.
struct Output {
    file: File,
    committed: bool,
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.committed {
            let _ = set_info(
                &self.file,
                FileDispositionInfo,
                &FILE_DISPOSITION_INFO { DeleteFile: 1 },
            );
        }
    }
}

impl Output {
    fn create(path: &Path) -> io::Result<Self> {
        let file = File::options()
            .write(true)
            .create_new(true)
            .access_mode(FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE)
            .share_mode(0)
            .custom_flags(FLAGS)
            .open(path)?;
        Ok(Self {
            file,
            committed: false,
        })
    }

    fn commit(mut self, source: &Metadata) -> io::Result<()> {
        // Apply read-only last, once all streams have closed, so rollback
        // remains possible at any point before the final update.
        finish_metadata(&self.file, source, 0)?;
        self.committed = true;
        Ok(())
    }
}

fn finish_metadata(file: &File, source: &Metadata, inherited: u32) -> io::Result<()> {
    let attrs = (source.file_attributes() | inherited) & PRESERVE;
    let info = FILE_BASIC_INFO {
        CreationTime: source.creation_time() as i64,
        LastWriteTime: source.last_write_time() as i64,
        LastAccessTime: 0,
        ChangeTime: 0,
        FileAttributes: if attrs == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            attrs
        },
    };
    set_info(file, FileBasicInfo, &info)
}

pub(super) fn has_streams(file: &File) -> io::Result<bool> {
    let mut flags = 0;
    if unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(flags & FILE_NAMED_STREAMS != 0)
}

type Streams = Vec<(OsString, u64)>;

// Only accept the exact ":name:$DATA" form. Keep the raw UTF-16 name,
// including the stream type, without allowing an alternate filesystem path.
fn decode_streams(mut bytes: &[u8]) -> io::Result<Streams> {
    const HEADER: usize = offset_of!(FILE_STREAM_INFO, StreamName);
    let invalid = || error(ERROR_FILE_INVALID);
    let mut result = Vec::new();
    loop {
        let head = bytes.get(..HEADER).ok_or_else(invalid)?;
        let next = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        let len = i64::from_le_bytes(head[8..16].try_into().unwrap());
        if len < 0 || size % 2 != 0 || size > bytes.len() - HEADER {
            return Err(invalid());
        }
        let raw = &bytes[HEADER..HEADER + size];
        if raw != b":\0:\0$\0D\0A\0T\0A\0" {
            let name: Vec<u16> = raw
                .chunks_exact(2)
                .map(|v| u16::from_le_bytes([v[0], v[1]]))
                .collect();
            if name.len() <= 7
                || name[0] != 58
                || !name.ends_with(&[58, 36, 68, 65, 84, 65])
                || name[1..name.len() - 6]
                    .iter()
                    .any(|u| matches!(*u, 0 | 47 | 58 | 92))
            {
                return Err(error(ERROR_NOT_SUPPORTED));
            }
            result.push((OsString::from_wide(&name), len as u64));
        }
        if next == 0 {
            break;
        }
        if next < HEADER + size || next >= bytes.len() {
            return Err(invalid());
        }
        bytes = &bytes[next..];
    }
    result.sort_unstable();
    Ok(result)
}

fn streams(file: &File) -> io::Result<Streams> {
    // FileStreamInfo is handle-based and includes Zone.Identifier. Most
    // files need only the fixed stack buffer. Never copy a truncated list.
    let mut stack = [0u64; 64];
    let mut grown: Vec<u64> = Vec::new();
    loop {
        let buf = if grown.is_empty() {
            &mut stack[..]
        } else {
            grown.as_mut_slice()
        };
        let bytes = size_of_val(buf);
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStreamInfo,
                buf.as_mut_ptr().cast(),
                bytes as u32,
            )
        } != 0
        {
            // SAFETY: the entire aligned buffer was initialized, and the
            // decoder bounds every variable-size record before using it.
            return decode_streams(unsafe {
                std::slice::from_raw_parts(buf.as_ptr().cast(), bytes)
            });
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error().map(|n| n as u32) {
            Some(ERROR_HANDLE_EOF) => return Ok(Vec::new()),
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER | ERROR_BUFFER_OVERFLOW)
                if bytes < 1 << 20 =>
            {
                grown.resize(bytes * 2 / 8, 0);
            }
            Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
                if !has_streams(file)? =>
            {
                return Ok(Vec::new());
            }
            _ => return Err(e),
        }
    }
}

/// A destination without named streams needs the Shell's metadata-loss
/// prompt if the source has streams or if we cannot safely enumerate them.
pub(super) fn streamless(path: &Path) -> bool {
    File::options()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .and_then(|file| streams(&file))
        .is_ok_and(|named| named.is_empty())
}

fn stream_path(file: &Path, name: &OsStr) -> PathBuf {
    // Joining the empty relative path of the tree root adds a trailing
    // separator. An ADS belongs to "folder:stream", never "folder\:stream".
    let mut path = match (file.parent(), file.file_name()) {
        (Some(parent), Some(leaf)) => parent.join(leaf).into_os_string(),
        _ => file.as_os_str().to_owned(),
    };
    path.push(name);
    path.into()
}

fn copy_bytes(
    input: &mut impl Read,
    output: &mut impl Write,
    mut remaining: u64,
    buffer: &mut [u8],
    mut report: impl FnMut(u64) -> bool,
) -> io::Result<()> {
    loop {
        let count = match input.read(buffer) {
            Ok(0) if remaining == 0 => return output.flush(),
            Ok(0) => return Err(error(ERROR_FILE_INVALID)),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        remaining = remaining
            .checked_sub(count as u64)
            .ok_or_else(|| error(ERROR_FILE_INVALID))?;
        output.write_all(&buffer[..count])?;
        if !report(count as u64) {
            return Err(error(ERROR_REQUEST_ABORTED));
        }
    }
}

fn enable_sparse(file: &File) -> bool {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
    let mut bytes = 0;
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            null_mut(),
            0,
            null_mut(),
            0,
            &mut bytes,
            null_mut(),
        ) != 0
    }
}

// Preserve holes on volumes which support sparse files. Preallocating the
// logical length would otherwise inflate a small sparse image to many GiB.
fn copy_sparse(
    input: &mut File,
    output: &mut File,
    len: u64,
    buffer: &mut [u8],
    report: &mut impl FnMut(u64) -> bool,
) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut offset = 0;
    while offset < len {
        let n = (len - offset).min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n])?;
        if buffer[..n].iter().any(|&b| b != 0) {
            output.seek(SeekFrom::Start(offset))?;
            output.write_all(&buffer[..n])?;
        }
        offset += n as u64;
        if !report(n as u64) {
            return Err(error(ERROR_REQUEST_ABORTED));
        }
    }
    output.set_len(len)
}

// Disk and SMB reads can overlap writes without sharing the file offset
// between threads. The two buffers are borrowed from the current lane and
// recycled, so even a multi-GiB file consumes the same amount of memory.
fn copy_main_stream(
    input: &mut File,
    output: &mut File,
    len: u64,
    buffer: &mut [u8],
    report: &mut impl FnMut(u64) -> bool,
) -> io::Result<()> {
    use std::sync::mpsc::sync_channel;
    if len < 16 * 1024 * 1024 || buffer.len() < 128 * 1024 {
        return copy_bytes(input, output, len, buffer, report);
    }
    // Reserve space without growing the visible file or relying on
    // uninitialized data. Volumes without preallocation still work.
    if let Ok(bytes) = i64::try_from(len) {
        let _ = set_info(
            output,
            FileAllocationInfo,
            &FILE_ALLOCATION_INFO {
                AllocationSize: bytes,
            },
        );
    }
    let Some(permit) = super::Permit::acquire() else {
        return copy_bytes(input, output, len, buffer, report);
    };
    let result = std::thread::scope(|scope| {
        let (recycle, free) = sync_channel(2);
        let (send, ready) = sync_channel(2);
        let (first, second) = buffer.split_at_mut(buffer.len() / 2);
        recycle.send(first).ok()?;
        recycle.send(second).ok()?;
        let reader = &mut *input;
        let handle = std::thread::Builder::new()
            .name("zsdesk-copy-read".into())
            .spawn_scoped(scope, move || -> io::Result<()> {
                let _permit = permit;
                let mut left = len;
                while left != 0 {
                    let Ok(block) = free.recv() else {
                        return Ok(());
                    };
                    let n = left.min(block.len() as u64) as usize;
                    reader.read_exact(&mut block[..n])?;
                    if send.send((block, n)).is_err() {
                        return Ok(());
                    }
                    left -= n as u64;
                }
                Ok(())
            })
            .ok()?;
        let copied = (|| -> io::Result<u64> {
            let mut count = 0;
            while let Ok((block, n)) = ready.recv() {
                output.write_all(&block[..n])?;
                if !report(n as u64) {
                    return Err(error(ERROR_REQUEST_ABORTED));
                }
                count += n as u64;
                let _ = recycle.send(block);
            }
            Ok(count)
        })();
        // A failed write or a cancellation must wake a reader waiting
        // for a free buffer. Do not fall back after a byte was written.
        drop(recycle);
        drop(ready);
        let read = handle
            .join()
            .unwrap_or_else(|_| Err(error(ERROR_FILE_INVALID)));
        Some(copied.and_then(|n| {
            read?;
            if n != len {
                return Err(error(ERROR_FILE_INVALID));
            }
            output.flush()
        }))
    });
    match result {
        Some(done) => done,
        None => copy_bytes(input, output, len, buffer, report),
    }
}

fn check_args(source: &Path, target: &Path, buffer: &[u8]) -> io::Result<()> {
    if buffer.is_empty()
        || [source, target].iter().any(|p| {
            !p.is_absolute()
                || p.file_name()
                    .is_none_or(|leaf| leaf.encode_wide().any(|u| u == 58 || u == 0))
        })
    {
        return Err(error(ERROR_INVALID_PARAMETER));
    }
    Ok(())
}

fn copy_streams(
    source: &Path,
    target: &Path,
    named: &Streams,
    buffer: &mut [u8],
    mut keep_going: impl FnMut() -> bool,
) -> io::Result<()> {
    for (name, len) in named {
        if !keep_going() {
            return Err(error(ERROR_REQUEST_ABORTED));
        }
        let mut src = open_source(&stream_path(source, name))?;
        if src.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(error(ERROR_NOT_SUPPORTED));
        }
        let mut dst = File::options()
            .write(true)
            .create_new(true)
            .custom_flags(FLAGS)
            .share_mode(FILE_SHARE_DELETE)
            .open(stream_path(target, name))?;
        copy_bytes(&mut src, &mut dst, *len, buffer, |_| keep_going())?;
    }
    Ok(())
}

/// Called post-order, on private staging directories only. No merge or overwrite.
/// The enclosing tree transaction owns cleanup if a directory stream fails.
pub(super) fn finish_directory(
    source: &Path,
    target: &Path,
    buffer: &mut [u8],
    mut keep_going: impl FnMut() -> bool,
) -> io::Result<()> {
    check_args(source, target, buffer)?;
    if !keep_going() {
        return Err(error(ERROR_REQUEST_ABORTED));
    }
    let open = |path: &Path, access| {
        File::options()
            .read(true)
            .access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    };
    let input = open(source, FILE_READ_ATTRIBUTES)?;
    let meta = check_kind(&input, true)?;
    let output = open(target, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)?;
    let dest = check_kind(&output, true)?;
    let named = streams(&input)?;
    if !named.is_empty() {
        if !has_streams(&output)? {
            return Err(error(ERROR_NOT_SUPPORTED));
        }
        copy_streams(source, target, &named, buffer, &mut keep_going)?;
        if streams(&input)? != named || streams(&output)? != named {
            return Err(error(ERROR_FILE_INVALID));
        }
    }
    if !keep_going() {
        return Err(error(ERROR_REQUEST_ABORTED));
    }
    finish_metadata(&output, &meta, dest.file_attributes())
}

pub(super) fn copy_file(
    source: &Path,
    target: &Path,
    buffer: &mut [u8],
    mut on_bytes: impl FnMut(u64) -> bool,
) -> io::Result<()> {
    check_args(source, target, buffer)?;
    if !on_bytes(0) {
        return Err(error(ERROR_REQUEST_ABORTED));
    }
    let mut input = open_source(source)?;
    let meta = check_kind(&input, false)?;
    let named = streams(&input)?;
    let mut output = Output::create(target)?;
    if !named.is_empty() && !has_streams(&output.file)? {
        return Err(error(ERROR_NOT_SUPPORTED));
    }
    if meta.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0 && enable_sparse(&output.file) {
        copy_sparse(
            &mut input,
            &mut output.file,
            meta.len(),
            buffer,
            &mut on_bytes,
        )?;
    } else {
        copy_main_stream(
            &mut input,
            &mut output.file,
            meta.len(),
            buffer,
            &mut on_bytes,
        )?;
    }
    copy_streams(source, target, &named, buffer, || on_bytes(0))?;
    let after = input.metadata()?;
    if after.len() != meta.len()
        || after.last_write_time() != meta.last_write_time()
        || (!named.is_empty() && (streams(&input)? != named || streams(&output.file)? != named))
    {
        return Err(error(ERROR_FILE_INVALID));
    }
    if !on_bytes(0) {
        return Err(error(ERROR_REQUEST_ABORTED));
    }
    output.commit(&meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interrupted_large_pipeline_joins_reader_and_discards_only_its_own_output() -> io::Result<()>
    {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let target = root.path().join("destination");
        let block = vec![45; 1024 * 1024];
        let mut stream = File::create_new(&source)?;
        for _ in 0..17 {
            stream.write_all(&block)?;
        }
        drop(stream);
        let mut bytes = 0;
        let err = copy_file(&source, &target, &mut vec![0; 2 * 1024 * 1024], |n| {
            bytes += n;
            bytes < 3 * 1024 * 1024
        })
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_REQUEST_ABORTED as i32));
        assert!(!target.exists() && source.metadata()?.len() == 17 * 1024 * 1024);
        assert!(bytes >= 3 * 1024 * 1024 && bytes <= 4 * 1024 * 1024);
        Ok(())
    }

    #[test]
    #[ignore = "Read back a complete sparse file across the 4 GiB boundary in an isolated directory"]
    fn native_sparse_copy_over_4gib() -> anyhow::Result<()> {
        use std::io::{Seek, SeekFrom};
        let dir =
            PathBuf::from(std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").expect("test directory"));
        anyhow::ensure!(
            dir.is_absolute()
                && dir.is_dir()
                && dir.ancestors().all(|p| fs::symlink_metadata(p)
                    .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0))
        );
        let root = tempfile::tempdir_in(dir)?;
        let source = root.path().join("测试 镜像.bin");
        let target = root.path().join("副本.bin");
        let len = (1u64 << 32) + 119;
        let mut file = File::create_new(&source)?;
        anyhow::ensure!(enable_sparse(&file));
        file.set_len(len)?;
        file.write_all(b"start")?;
        file.seek(SeekFrom::Start((1u64 << 32) - 8))?;
        file.write_all(b"cross-boundary-test")?;
        drop(file);
        let mut buf = vec![0; 2 * 1024 * 1024];
        let mut copied = 0;
        copy_file(&source, &target, &mut buf, |n| {
            copied += n;
            true
        })?;
        anyhow::ensure!(copied == len && target.metadata()?.len() == len);
        anyhow::ensure!(target.metadata()?.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0);
        let mut a = File::open(&source)?;
        let mut b = File::open(&target)?;
        let mut check = vec![0; buf.len()];
        let mut compared = 0;
        loop {
            let n = a.read(&mut buf)?;
            if n == 0 {
                break;
            }
            b.read_exact(&mut check[..n])?;
            anyhow::ensure!(buf[..n] == check[..n]);
            compared += n as u64;
        }
        anyhow::ensure!(compared == len && b.read(&mut check)? == 0);
        eprintln!("Compared {compared} bytes, sparse attribute retained");
        drop((a, b));
        root.close()?;
        Ok(())
    }

    #[test]
    fn directory_finalization_preserves_times_attributes_and_named_streams() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("源目录");
        let dst = root.path().join("目标目录");
        fs::create_dir(&src)?;
        fs::create_dir(&dst)?;
        let directory = |p: &Path| {
            File::options()
                .read(true)
                .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(p)
        };
        let stream = OsStr::new(":目录信息");
        let ads = has_streams(&directory(&src)?)?;
        if ads {
            fs::write(stream_path(&src, stream), b"directory data")?;
        }
        let basic = FILE_BASIC_INFO {
            CreationTime: 132_600_000_000_000_000,
            LastWriteTime: 133_700_000_000_000_000,
            LastAccessTime: 0,
            ChangeTime: 0,
            FileAttributes: FILE_ATTRIBUTE_HIDDEN,
        };
        set_info(&directory(&src)?, FileBasicInfo, &basic)?;
        set_info(
            &directory(&dst)?,
            FileBasicInfo,
            &FILE_BASIC_INFO {
                FileAttributes: FILE_ATTRIBUTE_ARCHIVE,
                CreationTime: 0,
                LastWriteTime: 0,
                ..basic
            },
        )?;
        fs::write(dst.join("child"), b"copied first")?;
        let e = finish_directory(&src, &dst, &mut [0; 4], || false).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(1235));
        finish_directory(&src, &dst, &mut [0; 4], || true)?;
        let from = fs::metadata(&src)?;
        let to = fs::metadata(&dst)?;
        assert_eq!(from.creation_time(), to.creation_time());
        assert_eq!(from.last_write_time(), to.last_write_time());
        assert_ne!(to.file_attributes() & FILE_ATTRIBUTE_HIDDEN, 0);
        assert_ne!(to.file_attributes() & FILE_ATTRIBUTE_ARCHIVE, 0);
        if ads {
            assert_eq!(fs::read(stream_path(&dst, stream))?, b"directory data");
        }
        assert_eq!(fs::read(dst.join("child"))?, b"copied first");
        Ok(())
    }

    #[test]
    fn chunk_progress_and_original_times_and_attributes() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("中文 1.bin");
        let dst = root.path().join("中文 2.bin");
        let data: Vec<_> = (0..8195).map(|i| (i * 37) as u8).collect();
        fs::write(&src, &data)?;
        let basic = FILE_BASIC_INFO {
            CreationTime: 132_600_000_000_000_000,
            LastWriteTime: 133_700_000_000_000_000,
            LastAccessTime: 0,
            ChangeTime: 0,
            FileAttributes: FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN,
        };
        set_info(
            &File::options().write(true).open(&src)?,
            FileBasicInfo,
            &basic,
        )?;
        let reader = File::open(&src)?;
        let mut deltas = Vec::new();
        copy_file(&src, &dst, &mut [0; 4096], |n| {
            if n != 0 {
                deltas.push(n);
            }
            true
        })?;
        assert_eq!(deltas, [4096, 4096, 3]);
        assert_eq!(fs::read(&dst)?, data);
        let from = reader.metadata()?;
        let to = fs::metadata(&dst)?;
        assert_eq!(from.creation_time(), to.creation_time());
        assert_eq!(from.last_write_time(), to.last_write_time());
        assert_eq!(
            from.file_attributes() & PRESERVE,
            to.file_attributes() & PRESERVE
        );
        drop(reader);
        for path in [src, dst] {
            let mut permissions = fs::metadata(&path)?.permissions();
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }

    #[test]
    fn cancellation_keeps_source_and_never_removes_an_existing_target() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        fs::write(&src, b"abcdefgh")?;
        fs::write(&dst, b"existing")?;
        assert!(copy_file(&src, &dst, &mut [0; 3], |_| true).is_err());
        assert_eq!(fs::read(&dst)?, b"existing");
        fs::remove_file(&dst)?;
        let mut seen = 0;
        let e = copy_file(&src, &dst, &mut [0; 3], |n| {
            seen += n;
            seen < 6
        })
        .unwrap_err();
        assert_eq!(seen, 6);
        assert_eq!(e.raw_os_error(), Some(1235));
        assert!(!dst.try_exists()?);
        assert_eq!(fs::read(&src)?, b"abcdefgh");
        assert!(copy_file(&src, &dst, &mut [], |_| true).is_err());
        fs::write(&src, b"")?;
        copy_file(&src, &dst, &mut [0; 4], |_| true)?;
        assert_eq!(fs::metadata(dst)?.len(), 0);
        Ok(())
    }

    #[test]
    fn downloaded_files_keep_all_streams_without_inflating_progress() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("download.bin");
        let dst = root.path().join("copy.bin");
        fs::write(&src, b"file")?;
        if !has_streams(&File::open(&src)?)? {
            return Ok(());
        }
        let zone = OsStr::new(":Zone.Identifier");
        let extra = OsStr::new(":测试");
        let value = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        fs::write(stream_path(&src, zone), value)?;
        fs::write(stream_path(&src, extra), b"another stream")?;
        let mut seen = 0;
        let mut polls = 0;
        let cancelled = copy_file(&src, &dst, &mut [0; 3], |n| {
            seen += n;
            if n == 0 && seen == 4 {
                polls += 1;
            }
            polls < 3
        })
        .unwrap_err();
        assert_eq!(cancelled.raw_os_error(), Some(1235));
        assert!(!dst.try_exists()?);
        let mut bytes = 0;
        copy_file(&src, &dst, &mut [0; 3], |n| {
            bytes += n;
            true
        })?;
        assert_eq!(bytes, 4);
        assert_eq!(fs::read(&dst)?, b"file");
        assert_eq!(fs::read(stream_path(&dst, zone))?, value);
        assert_eq!(fs::read(stream_path(&dst, extra))?, b"another stream");
        Ok(())
    }

    #[test]
    fn changed_stream_size_and_invalid_stream_names_are_rejected() {
        for len in [2, 4] {
            let e = copy_bytes(&mut &b"abc"[..], &mut io::sink(), len, &mut [0; 2], |_| {
                true
            })
            .unwrap_err();
            assert_eq!(e.raw_os_error(), Some(ERROR_FILE_INVALID as i32));
        }
        for name in [
            ":..\\file:$DATA",
            ":../file:$DATA",
            ":name:$INDEX_ALLOCATION",
            ":a:b:$DATA",
        ] {
            let encoded: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let mut raw = vec![0u8; offset_of!(FILE_STREAM_INFO, StreamName)];
            raw[4..8].copy_from_slice(&(encoded.len() as u32).to_le_bytes());
            raw.extend_from_slice(&encoded);
            assert!(decode_streams(&raw).is_err());
        }
    }
}
