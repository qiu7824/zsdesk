use super::*;

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
    let mut zip = ZipWriter::new(File::create(path)?);
    for (name, bytes) in entries {
        if name.ends_with('/') {
            zip.add_directory(*name, SimpleFileOptions::default())?;
        } else {
            zip.start_file(*name, SimpleFileOptions::default())?;
            zip.write_all(bytes)?;
        }
    }
    zip.finish()?;
    Ok(())
}

#[test]
fn extraction_uses_the_archive_root_and_keeps_existing_folders() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let zip = temp.path().join("资料.zip");
    for (entries, expected) in [
        (vec![("规程/一.txt", &b"a"[..])], "规程"),
        (vec![("规程/", &b""[..])], "规程 (2)"),
        (vec![("一.txt", &b"a"[..]), ("二.txt", b"b")], "资料"),
        (vec![("a/b.txt", &b"a"[..]), ("c/", b"")], "资料 (2)"),
        (vec![("a/b.txt", &b"a"[..]), ("c.txt", b"")], "资料 (3)"),
        (vec![], "资料 (4)"),
    ] {
        make_zip(&zip, &entries)?;
        assert_eq!(extract_here(&zip, temp.path())?, temp.path().join(expected));
    }
    assert_eq!(fs::read(temp.path().join("规程/一.txt"))?, b"a");
    Ok(())
}

#[test]
fn rejected_member_leaves_no_partial_extraction() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let zip = temp.path().join("test.zip");
    for name in [
        "../outside",
        "X:/path",
        "item:stream",
        "dir/NUL.txt",
        "dir/alias.",
    ] {
        make_zip(&zip, &[("valid.txt", b"ok"), (name, b"bad")])?;
        assert!(extract_here(&zip, temp.path()).is_err());
        assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn full_selection_preserves_files_and_nested_empty_directories() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("标准");
    fs::create_dir_all(dir.join("附录/空目录"))?;
    fs::write(dir.join("附录/细则.txt"), b"contents")?;
    for index in 0..20 {
        fs::write(dir.join(format!("规范／💡 {index}.pdf")), [index; 255])?;
    }
    let selected = fs::read_dir(&dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    let zip = compress_zip(&selected)?;
    assert_eq!(zip, dir.join("标准.zip"));
    assert_eq!(compress_zip(&selected)?, dir.join("标准 (2).zip"));
    let out = extract_here(&zip, temp.path())?;
    assert_eq!(out, temp.path().join("标准 (2)"));
    assert!(out.join("附录/空目录").is_dir());
    assert_eq!(fs::read(out.join("附录/细则.txt"))?, b"contents");
    for index in 0..20 {
        assert_eq!(
            fs::read(out.join(format!("规范／💡 {index}.pdf")))?,
            [index; 255]
        );
    }
    Ok(())
}

#[test]
fn zip_progress_reports_input_bytes_and_round_trips_long_names() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("待压缩");
    fs::create_dir(&folder)?;
    let first = folder.join("资料 1.bin");
    let last = folder.join("空文件.txt");
    let data = vec![0x5au8; 768 * 1024 + 19];
    fs::write(&first, &data)?;
    fs::write(&last, [])?;
    let mut snapshots = Vec::new();
    let zip = compress_zip_with_progress(&[first, last], |p| {
        snapshots.push(p.clone());
        true
    })?
    .unwrap();
    assert_eq!(zip, folder.join("待压缩.zip"));
    assert_eq!(snapshots[0].phase, ZipPhase::Scanning);
    assert!(snapshots
        .windows(2)
        .all(|p| p[0].processed_bytes <= p[1].processed_bytes));
    let total = data.len() as u64;
    assert!(snapshots.iter().any(|p| p.phase == ZipPhase::Writing
        && p.current_name == "资料 1.bin"
        && p.total_bytes == Some(total)
        && p.processed_bytes > 0
        && p.processed_bytes < total));
    let done = snapshots.last().unwrap();
    assert_eq!(done.phase, ZipPhase::Finishing);
    assert_eq!(done.completed_files, 2);
    assert_eq!(done.processed_bytes, total);
    let mut archive = ZipArchive::new(File::open(zip)?)?;
    let mut actual = Vec::new();
    archive.by_name("资料 1.bin")?.read_to_end(&mut actual)?;
    assert_eq!(actual, data);
    assert_eq!(archive.by_name("空文件.txt")?.size(), 0);
    Ok(())
}

#[test]
fn cancellation_never_publishes_a_partial_zip_or_replaces_an_existing_file() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("视频.bin");
    let existing = path.with_extension("zip");
    fs::write(&existing, b"original")?;
    fs::write(&path, vec![42u8; 600 * 1024])?;
    for phase in [ZipPhase::Scanning, ZipPhase::Writing, ZipPhase::Finishing] {
        let mut finishing = 0;
        let result = compress_zip_with_progress(std::slice::from_ref(&path), |p| {
            if p.phase != phase {
                return true;
            }
            match phase {
                ZipPhase::Scanning => false,
                ZipPhase::Writing => p.processed_bytes == 0,
                ZipPhase::Finishing => {
                    // Let ZIP finalization run, then cancel before publication.
                    finishing += 1;
                    finishing < 2
                }
            }
        })?;
        assert!(result.is_none(), "{phase:?}");
        assert_eq!(fs::read_dir(temp.path())?.count(), 2);
        assert_eq!(fs::read(&existing)?, b"original");
        assert_eq!(path.metadata()?.len(), 600 * 1024);
    }
    Ok(())
}

#[test]
fn streaming_tree_can_cancel_and_late_failure_releases_stage() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("图纸.第二版");
    fs::create_dir_all(dir.join("空目录"))?;
    fs::write(dir.join("图纸.bin"), b"example")?;
    let selected = std::slice::from_ref(&dir);
    assert!(compress_zip_with_progress(selected, |p| {
        if p.phase == ZipPhase::Writing {
            assert_eq!(p.total_bytes, None);
            return p.processed_bytes == 0;
        }
        true
    })?
    .is_none());
    assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    let zip = compress_zip(selected)?;
    assert_eq!(zip, temp.path().join("图纸.第二版.zip"));
    let before = fs::read(&zip)?;
    let mut started = false;
    let missing = temp.path().join("消失.txt");
    fs::write(&missing, b"gone")?;
    let result = compress_zip_with_progress(&[dir, missing.clone()], |p| {
        if !started && p.phase == ZipPhase::Writing {
            started = true;
            fs::remove_file(&missing).unwrap();
        }
        true
    });
    assert!(started && result.is_err());
    assert_eq!(fs::read(&zip)?, before);
    assert_eq!(fs::read_dir(temp.path())?.count(), 2);
    Ok(())
}

fn set_sparse(input: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
    let mut bytes = 0;
    // Never allocate the multi-GiB test file on a volume without sparse files.
    if unsafe {
        DeviceIoControl(
            input.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut bytes,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[test]
fn over_four_gibibytes_reports_the_real_length_and_cancels_after_one_chunk() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("大文件.bin");
    let size = (1u64 << 32) + 119;
    let input = File::create_new(&path)?;
    if let Err(error) = set_sparse(&input) {
        if matches!(error.raw_os_error(), Some(1 | 50)) {
            return Ok(());
        }
        return Err(error.into());
    }
    input.set_len(size)?;
    drop(input);
    let mut seen = false;
    let result = compress_zip_with_progress(std::slice::from_ref(&path), |p| {
        if p.phase == ZipPhase::Writing && p.processed_bytes > 0 {
            assert_eq!(p.total_bytes, Some(size));
            assert!(p.processed_bytes <= 256 * 1024);
            seen = true;
            return false;
        }
        true
    })?;
    assert!(seen && result.is_none());
    assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    Ok(())
}

#[test]
#[ignore = "Full ZIP64 encode/decode of a sparse 4 GiB fixture; requires ZSDESK_NATIVE_TEST_OUTPUT"]
fn native_zip64_streaming_round_trip() -> Result<()> {
    use std::io::{Seek, SeekFrom};
    use windows::Win32::Storage::FileSystem::{GetCompressedFileSizeW, GetDiskFreeSpaceExW};
    let output = PathBuf::from(
        std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").context("dedicated test output required")?,
    );
    ensure!(
        output.is_absolute()
            && output
                .parent()
                .is_some_and(|parent| parent.parent().is_some())
            && !output
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "dedicated absolute output required"
    );
    for path in output.ancestors() {
        if path.try_exists()? {
            let meta = fs::symlink_metadata(path)?;
            ensure!(
                meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
                "test output must use real directories"
            );
        }
    }
    fs::create_dir_all(&output)?;
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let mut available = 0;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide(&output).as_ptr()),
            Some(&mut available),
            None,
            None,
        )
    }?;
    ensure!(
        available >= 10 * 1024u64.pow(3),
        "less than 10 GiB free on fixture drive"
    );

    let tmp = tempfile::Builder::new()
        .prefix("native-zip64-")
        .tempdir_in(output)?;
    let source = tmp.path().join("跨越 4 GiB.bin");
    let boundary = 1u64 << 32;
    let length = boundary + 119;
    let mut input = File::create_new(&source)?;
    set_sparse(&input)?;
    input.set_len(length)?;
    input.write_all(b"begin")?;
    input.seek(SeekFrom::Start(boundary - 5))?;
    input.write_all(b"ZIP64 boundary")?;
    input.seek(SeekFrom::End(-3))?;
    input.write_all(b"end")?;
    input.sync_all()?;
    drop(input);
    let mut high = 0;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(wide(&source).as_ptr()), Some(&mut high)) };
    let allocated = (u64::from(high) << 32) | u64::from(low);
    ensure!(allocated < 1024 * 1024, "fixture not sparse: {allocated}");

    let mut last = 0;
    let mut reports = 0;
    let path = compress_zip_with_progress(std::slice::from_ref(&source), |p| {
        if p.phase != ZipPhase::Scanning {
            assert_eq!(p.total_bytes, Some(length));
        }
        assert!((last..=length).contains(&p.processed_bytes));
        last = p.processed_bytes;
        reports += 1;
        true
    })?
    .context("ZIP64 operation cancelled")?;
    ensure!(last == length && reports > 3);
    let mut zip = ZipArchive::new(BufReader::new(File::open(&path)?))?;
    ensure!(zip.len() == 1);
    let mut entry = zip.by_name("跨越 4 GiB.bin")?;
    ensure!(
        entry.size() == length,
        "truncated ZIP64 size: {}",
        entry.size()
    );
    let mut original = File::open(&source)?;
    let mut actual = vec![0u8; 256 * 1024];
    let mut expected = vec![0u8; actual.len()];
    let mut checked = 0u64;
    loop {
        let n = entry.read(&mut actual)?;
        if n == 0 {
            break;
        }
        original.read_exact(&mut expected[..n])?;
        ensure!(
            actual[..n] == expected[..n],
            "ZIP64 data differs at block offset {checked}"
        );
        checked += n as u64;
    }
    ensure!(checked == length && original.read(&mut expected[..1])? == 0);
    eprintln!("ZIP64 verified {checked} bytes, sparse allocation {allocated}, ZIP {} bytes, {reports} progress callbacks",path.metadata()?.len());
    drop(original);
    drop(entry);
    drop(zip);
    tmp.close()?;
    Ok(())
}

#[test]
fn tar_extraction_uses_the_same_layout_rules() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("bundle.tar");
    let mut writer = tar::Builder::new(File::create(&archive)?);
    let mut header = tar::Header::new_gnu();
    header.set_size(3);
    header.set_mode(0o644);
    writer.append_data(&mut header, "folder/标准.txt", &b"abc"[..])?;
    drop(writer.into_inner()?);
    let out = extract_here(&archive, temp.path())?;
    assert_eq!(out, temp.path().join("folder"));
    assert_eq!(fs::read(out.join("标准.txt"))?, b"abc");
    Ok(())
}

#[test]
#[ignore = "Reads an existing ZIP and compares its files with an external fixture directory"]
fn existing_zip_and_selected_files_round_trip() -> Result<()> {
    let folder =
        PathBuf::from(std::env::var_os("ZSDESK_ARCHIVE_SOURCE").context("fixture directory")?);
    let existing = PathBuf::from(std::env::var_os("ZSDESK_ARCHIVE_ZIP").context("reference zip")?);
    let temp = tempfile::tempdir()?;
    let extracted = extract_here(&existing, temp.path())?;
    let files = fs::read_dir(&folder)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut selected = Vec::new();
    for file in &files {
        let local = extracted.join(file.file_name().unwrap());
        assert_eq!(fs::read(&local)?, fs::read(file)?);
        selected.push(local);
    }
    let result = compress_zip(&selected)?;
    let round_trip = extract_here(&result, temp.path())?;
    assert_eq!(fs::read_dir(&round_trip)?.count(), files.len());
    for file in files {
        assert_eq!(
            fs::read(round_trip.join(file.file_name().unwrap()))?,
            fs::read(file)?
        );
    }
    Ok(())
}
