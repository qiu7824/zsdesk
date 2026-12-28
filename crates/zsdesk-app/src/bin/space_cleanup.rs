//! Small Win32 entry point for the portable cleanup shortcut. The full scanner
//! lives in the sibling ZSDesk.exe. The process never resolves a target via PATH.
#![windows_subsystem = "windows"]
#![cfg_attr(not(test), no_main)]
#![cfg_attr(
    all(
        not(test),
        target_arch = "x86_64",
        target_env = "msvc",
        panic = "abort"
    ),
    no_std
)]

// The packaged shortcut uses only Win32 calls and stack buffers. Keep the
// regular CRT entry point for test builds and the normal unwind profile.
#[cfg(all(
    not(test),
    target_arch = "x86_64",
    target_env = "msvc",
    panic = "abort"
))]
mod compact {
    use windows_sys::Win32::System::Threading::ExitProcess;

    // LLVM can lower buffer initialization to memset. Link the static MSVC
    // implementation without requiring a redistributable DLL on the target.
    #[link(name = "libvcruntime", kind = "static", modifiers = "-bundle")]
    extern "C" {}

    #[export_name = "mainCRTStartup"]
    pub extern "system" fn start() -> ! {
        let status = super::main(0, core::ptr::null_mut());
        unsafe { ExitProcess(status as u32) }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        super::report_error();
        unsafe { ExitProcess(1) }
    }
}

const LIMIT: usize = 32768;
fn prepare(module: &mut [u16], n: usize, folder: Option<&[u16]>, cmd: &mut [u16]) -> Option<()> {
    let split = module.get(..n)?.iter().rposition(|&c| c == b'\\' as u16)? + 1;
    let mut pos = split;
    for c in "ZSDesk.exe".encode_utf16() {
        *module.get_mut(pos)? = c;
        pos += 1;
    }
    *module.get_mut(pos)? = 0;
    let mut w = cmd.iter_mut();
    let quote = b'"' as u16;
    *w.next()? = quote;
    for &c in module.get(..pos)? {
        *w.next()? = c;
    }
    for c in "\" --cleanup".encode_utf16() {
        *w.next()? = c;
    }
    if let Some(folder) = folder {
        *w.next()? = 32;
        *w.next()? = quote;
        // A literal quote is not legal in a Windows path. Double the trailing
        // backslashes so even a volume root parses as one exact argument.
        let mut trailing = 0;
        for &ch in folder {
            if ch == 0 || ch == quote {
                return None;
            }
            *w.next()? = ch;
            trailing = if ch == 92 { trailing + 1 } else { 0 };
        }
        for _ in 0..trailing {
            *w.next()? = 92;
        }
        *w.next()? = quote;
    }
    *w.next()? = 0;
    Some(())
}

#[cfg(not(test))]
fn launch() -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree},
        System::{
            Environment::GetCommandLineW,
            LibraryLoader::GetModuleFileNameW,
            Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW},
        },
        UI::Shell::CommandLineToArgvW,
    };
    let mut module = [0u16; LIMIT];
    let mut cmd = [0u16; LIMIT];
    unsafe {
        let n =
            GetModuleFileNameW(core::ptr::null_mut(), module.as_mut_ptr(), LIMIT as u32) as usize;
        if n == 0 || n >= LIMIT {
            return false;
        }
        let mut count = 0;
        let args = CommandLineToArgvW(GetCommandLineW(), &mut count);
        if args.is_null() {
            return false;
        }
        let folder = if count > 1 {
            let s = *args.add(1);
            let mut len = 0;
            while len < LIMIT && *s.add(len) != 0 {
                len += 1;
            }
            Some(core::slice::from_raw_parts(s, len))
        } else {
            None
        };
        let ok = prepare(&mut module, n, folder, &mut cmd).is_some();
        LocalFree(args.cast());
        if !ok {
            return false;
        }
        let mut startup: STARTUPINFOW = core::mem::zeroed();
        startup.cb = core::mem::size_of::<STARTUPINFOW>() as u32;
        let mut child: PROCESS_INFORMATION = core::mem::zeroed();
        if CreateProcessW(
            module.as_ptr(),
            cmd.as_mut_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            0,
            0,
            core::ptr::null(),
            core::ptr::null(),
            &startup,
            &mut child,
        ) == 0
        {
            return false;
        }
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
    }
    true
}

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *mut *mut u8) -> i32 {
    if launch() {
        return 0;
    }
    report_error();
    1
}

#[cfg(not(test))]
fn report_error() {
    use windows_sys::{
        w,
        Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK},
    };
    unsafe {
        MessageBoxW(
            core::ptr::null_mut(),
            w!("请完整解压便携包，将“空间清理.exe”和 ZSDesk.exe 放在同一目录。"),
            w!("ZSDesk"),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[test]
fn cleanup_shortcut_preserves_one_quoted_unicode_path() {
    for (path, suffix) in [
        (None, ""),
        (Some("D:\\"), " \"D:\\\\\""),
        (Some("E:\\项目 A"), " \"E:\\项目 A\""),
    ] {
        let mut module = [0; LIMIT];
        let mut cmd = [0; LIMIT];
        let src = "E:\\测试 安装\\空间清理.exe";
        let n = src.encode_utf16().count();
        for (v, c) in module.iter_mut().zip(src.encode_utf16()) {
            *v = c;
        }
        let folder = path.map(|s| s.encode_utf16().collect::<Vec<_>>());
        prepare(&mut module, n, folder.as_deref(), &mut cmd).unwrap();
        let text =
            |s: &[u16]| String::from_utf16_lossy(&s[..s.iter().position(|x| *x == 0).unwrap()]);
        assert_eq!(text(&module), "E:\\测试 安装\\ZSDesk.exe");
        assert_eq!(
            text(&cmd),
            format!("\"E:\\测试 安装\\ZSDesk.exe\" --cleanup{suffix}")
        );
        assert!(prepare(&mut module, n, Some(&[34]), &mut cmd).is_none());
        assert!(prepare(&mut module, n, None, &mut cmd[..8]).is_none());
    }
}
