use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Foundation::HWND,
        System::{
            Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER},
            Ole::{OleInitialize, OleUninitialize},
            Threading::CREATE_NO_WINDOW,
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId},
        },
    },
};
use zsdesk_core::model::explorer::ShellLocation;

// The windowless executable records what Windows reports about its own creation.
const PROBE: &str = r#"
using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
class LaunchProbe {
    [StructLayout(LayoutKind.Sequential)]
    struct ProcessBasicInformation {
        public IntPtr ExitStatus, Peb, AffinityMask, BasePriority, ProcessId, ParentProcessId;
    }
    [DllImport("ntdll.dll")]
    static extern int NtQueryInformationProcess(IntPtr process, int type, out ProcessBasicInformation data,
                                                int length, out int returned);
    static int Main(string[] args) {
        try {
            ProcessBasicInformation info;
            int returned;
            int status = NtQueryInformationProcess(new IntPtr(-1), 0, out info,
                Marshal.SizeOf(typeof(ProcessBasicInformation)), out returned);
            if (status != 0) return 1;
            int pid = Process.GetCurrentProcess().Id;
            string record = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, pid + ".record");
            File.WriteAllLines(record + ".tmp", new string[] {
                info.ParentProcessId.ToInt64().ToString(),
                args.Length == 0 ? "direct" : String.Join("|", args),
                Directory.GetCurrentDirectory()
            });
            File.Move(record + ".tmp", record);
            return 0;
        } catch {
            return 2;
        }
    }
}
"#;

fn build_probe(root: &Path) -> Result<PathBuf> {
    let source = root.join("probe.cs");
    let exe = root.join("Launch Probe.exe");
    fs::write(&source, PROBE)?;
    let system = PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot")?);
    let compiler = system.join(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
    let output = Command::new(compiler)
        .current_dir(root)
        .env("TEMP", root)
        .env("TMP", root)
        .args(["/nologo", "/target:winexe", "/out:Launch Probe.exe"])
        .arg(source)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .context("compile windowless launch probe with the .NET Framework compiler")?;
    ensure!(
        output.status.success(),
        "probe compilation failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(exe)
}

fn wide(path: &OsStr) -> Vec<u16> {
    path.encode_wide().chain(Some(0)).collect()
}

fn create_shortcut(path: &Path, target: &Path, working_dir: &Path) -> Result<()> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        link.SetPath(PCWSTR(wide(target.as_os_str()).as_ptr()))?;
        link.SetArguments(windows::core::w!("\"via shortcut\""))?;
        link.SetWorkingDirectory(PCWSTR(wide(working_dir.as_os_str()).as_ptr()))?;
        link.cast::<IPersistFile>()?
            .Save(PCWSTR(wide(path.as_os_str()).as_ptr()), true)?;
    }
    Ok(())
}

fn records(root: &Path) -> Result<Vec<String>> {
    let mut messages = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension() == Some(OsStr::new("record")) {
            messages.push(fs::read_to_string(path)?);
        }
    }
    Ok(messages)
}

#[test]
#[ignore = "Requires a logged-on Explorer desktop and ZSDESK_NATIVE_TEST_OUTPUT; launches only windowless probes"]
fn external_launches_are_parented_to_explorer_once() -> Result<()> {
    let output =
        std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").context("ZSDESK_NATIVE_TEST_OUTPUT")?;
    let fixture = tempfile::Builder::new()
        .prefix("launch ownership ")
        .tempdir_in(output)?;
    let root = fixture.path();
    let program = build_probe(root)?;
    let working_dir = root.join("shortcut working directory");
    fs::create_dir(&working_dir)?;
    unsafe { OleInitialize(None)? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { OleUninitialize() }
        }
    }
    let _apartment = Apartment;
    let mut explorer = 0;
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut explorer)) };
    ensure!(
        explorer != 0 && explorer != std::process::id(),
        "Explorer desktop is unavailable"
    );
    let shortcut = root.join("Probe shortcut.lnk");
    create_shortcut(&shortcut, &program, &working_dir)?;
    let pidl =
        super::pidl::location_pidl(&ShellLocation::Path(shortcut)).context("shortcut PIDL")?;

    for _ in 0..2 {
        unsafe { super::open_path(HWND::default(), &program) };
        crate::desktop::open(HWND::default(), &pidl, None)?;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while records(root)?.len() < 4 {
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for the four requested launches"
        );
        thread::sleep(Duration::from_millis(50));
    }
    // Allow extra asynchronously dispatched launches to publish their records.
    thread::sleep(Duration::from_secs(1));
    let messages = records(root)?;
    ensure!(
        messages.len() == 4,
        "expected four probe processes, observed {}",
        messages.len()
    );
    let mut kinds = Vec::new();
    for record in &messages {
        let mut fields = record.lines();
        let parent = fields
            .next()
            .context("missing parent PID")?
            .parse::<u32>()?;
        ensure!(
            parent == explorer,
            "probe parent {parent} differs from desktop Explorer {explorer}"
        );
        let kind = fields.next().context("missing launch arguments")?;
        if kind == "via shortcut" {
            ensure!(
                Path::new(fields.next().context("missing working directory")?) == working_dir,
                "shortcut working directory was lost"
            );
        }
        kinds.push(kind);
    }
    kinds.sort_unstable();
    ensure!(
        kinds == ["direct", "direct", "via shortcut", "via shortcut"],
        "unexpected probe arguments {kinds:?}"
    );
    eprintln!("Explorer PID {explorer} created two direct and two shortcut probe processes");
    Ok(())
}
