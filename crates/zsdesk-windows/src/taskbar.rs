//! Per-window taskbar identity.
//!
//! A process-wide AppUserModelID is not enough for pinning: a pin created
//! from a running window without relaunch properties (portable copies, or a
//! shortcut made before the ID existed) records only the executable, so the
//! next launch shows a second button beside the pin. Windows that carry their
//! own ID and relaunch command group with every pin made from them.
use std::{
    collections::HashMap,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Mutex, TryLockError},
};
use windows::{core::{PCWSTR, PWSTR}, Win32::{Foundation::{HWND, PROPERTYKEY},
    System::{Com::{CoTaskMemAlloc, StructuredStorage::{PropVariantClear, PROPVARIANT}}, Variant::{VT_EMPTY, VT_LPWSTR}},
    UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow}}};

const APP_USER_MODEL: windows::core::GUID = windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3);
const fn key(pid: u32) -> PROPERTYKEY { PROPERTYKEY { fmtid: APP_USER_MODEL, pid } }
const RELAUNCH_COMMAND: PROPERTYKEY = key(2);
const RELAUNCH_ICON: PROPERTYKEY = key(3);
const RELAUNCH_NAME: PROPERTYKEY = key(4);
const ID: PROPERTYKEY = key(5);

pub struct Identity<'a> { pub app_id: &'a str, pub relaunch_command: &'a str, pub display_name: &'a str, pub icon: &'a str }

struct Value(PROPVARIANT);
impl Value {
    fn text(text: &str) -> windows::core::Result<Self> {
        let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let memory = unsafe { CoTaskMemAlloc(units.len() * 2) }.cast::<u16>();
        if memory.is_null() { return Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x8007000Eu32 as i32))); }
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), memory, units.len()); }
        let mut value = PROPVARIANT::default();
        unsafe {
            (*value.Anonymous.Anonymous).vt = VT_LPWSTR;
            (*value.Anonymous.Anonymous).Anonymous.pwszVal = PWSTR(memory);
        }
        Ok(Self(value))
    }
    fn empty() -> Self { let mut value = PROPVARIANT::default(); unsafe { (*value.Anonymous.Anonymous).vt = VT_EMPTY; } Self(value) }
}
impl Drop for Value { fn drop(&mut self) { let _ = unsafe { PropVariantClear(&mut self.0) }; } }

/// Relaunch properties are written before the ID that refers to them.
pub fn set_identity(hwnd: HWND, identity: &Identity<'_>) -> windows::core::Result<()> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd)? };
    for (key, text) in [(RELAUNCH_COMMAND, identity.relaunch_command), (RELAUNCH_NAME, identity.display_name),
        (RELAUNCH_ICON, identity.icon), (ID, identity.app_id)] {
        let value = Value::text(text)?;
        unsafe { store.SetValue(&key, &value.0)?; }
    }
    unsafe { store.Commit() }
}

/// Windows requires these properties to be removed before the window goes away.
pub fn clear_identity(hwnd: HWND) {
    let Ok(store) = (unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) }) else { return };
    let empty = Value::empty();
    for key in [ID, RELAUNCH_COMMAND, RELAUNCH_NAME, RELAUNCH_ICON] { let _ = unsafe { store.SetValue(&key, &empty.0) }; }
    let _ = unsafe { store.Commit() };
}

#[derive(Default)]
struct PinCache {
    executable: PathBuf,
    app_id: String,
    // Directory enumeration supplies these without opening every shortcut.
    checked: HashMap<PathBuf, (u64, u64, u64)>,
}

impl PinCache {
    fn scan(
        &mut self,
        directory: &Path,
        executable: &Path,
        app_id: &str,
        mut inspect: impl FnMut(&Path, &str, &str) -> windows::core::Result<bool>,
    ) -> windows::core::Result<usize> {
        let mut previous = std::mem::take(&mut self.checked);
        if self.executable != executable || self.app_id != app_id {
            previous.clear();
            self.executable = executable.to_owned();
            self.app_id = app_id.to_owned();
        }
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(windows::core::Error::from_hresult(
                windows::core::HRESULT::from_win32(e.raw_os_error().unwrap_or(1) as u32),
            )),
        };
        let mut wanted = None;
        let mut changed = 0;
        let mut failure = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
                continue;
            }
            let stamp = (meta.creation_time(), meta.last_write_time(), meta.file_size());
            if previous.get(&path) != Some(&stamp) {
                let target = wanted.get_or_insert_with(|| normalized_target(executable));
                match inspect(&path, target, app_id) {
                    // A successful write changes the stamp. Re-read this link
                    // once on the next launch in case Explorer rewrote it too.
                    Ok(true) => { changed += 1; continue; }
                    Ok(false) => {}
                    Err(error) => { failure = Some(error); continue; }
                }
            }
            self.checked.insert(path, stamp);
        }
        if let Some(error) = failure.filter(|_| changed == 0) { return Err(error); }
        Ok(changed)
    }
}

/// Recheck new or replaced pins even when the host stays in the tray. Never
/// block a second STA waiting for one that is inside a Shell callback.
pub fn repair_taskbar_shortcuts(executable: &Path, app_id: &str) -> windows::core::Result<usize> {
    static CACHE: std::sync::LazyLock<Mutex<PinCache>> = std::sync::LazyLock::new(Default::default);
    let Some(appdata) = std::env::var_os("APPDATA") else { return Ok(0) };
    let directory = PathBuf::from(appdata)
        .join("Microsoft/Internet Explorer/Quick Launch/User Pinned/TaskBar");
    let mut cache = match CACHE.try_lock() {
        Ok(cache) => cache,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return Ok(0),
    };
    cache.scan(&directory, executable, app_id, repair_link)
}

/// Change only the ID of a link that points to this exact executable.
fn repair_link(path: &Path, wanted: &str, app_id: &str) -> windows::core::Result<bool> {
    use windows::{core::Interface,Win32::{System::Com::{CoCreateInstance,IPersistFile,CLSCTX_INPROC_SERVER,STGM_READWRITE},
        UI::Shell::{IShellLinkW,ShellLink,SLGP_RAWPATH,SHChangeNotify,SHCNE_UPDATEITEM,SHCNF_PATHW}}};
    let units: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let name = PCWSTR(units.as_ptr());
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let file: IPersistFile = link.cast()?;
    unsafe { file.Load(name, STGM_READWRITE)?; }
    let mut target = vec![0u16; 32768];
    unsafe { link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?; }
    let length = target.iter().position(|unit| *unit == 0).unwrap_or(target.len());
    let target = PathBuf::from(String::from_utf16_lossy(&target[..length]));
    // Avoid resolving other apps' targets (including unavailable network
    // shares). A matching filename alone is never sufficient for a write.
    let same_name = target.file_name().zip(Path::new(wanted).file_name())
        .is_some_and(|(a,b)| a.eq_ignore_ascii_case(b));
    if !same_name || !target.is_absolute() || normalized_target(&target) != wanted { return Ok(false); }
    let store: IPropertyStore = link.cast()?;
    let old = Value(unsafe { store.GetValue(&ID)? });
    let current = unsafe {
        let value = &*old.0.Anonymous.Anonymous;
        if value.vt == VT_LPWSTR && !value.Anonymous.pwszVal.is_null() {
            PCWSTR(value.Anonymous.pwszVal.0).to_string().ok()
        } else { None }
    };
    if current.as_deref() == Some(app_id) { return Ok(false); }
    let value = Value::text(app_id)?;
    unsafe {
        store.SetValue(&ID, &value.0)?;
        store.Commit()?;
        file.Save(name, true)?;
        SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(name.0.cast()), None);
    }
    Ok(true)
}
fn normalized_target(path:&std::path::Path)->String{
    std::fs::canonicalize(path).unwrap_or_else(|_|path.to_path_buf()).to_string_lossy().trim_start_matches(r"\\?\").replace('/',"\\").to_lowercase()
}

/// Reads the window's own ID; `None` when it inherits the process ID.
pub fn window_app_id(hwnd: HWND) -> Option<String> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd) }.ok()?;
    let value = Value(unsafe { store.GetValue(&ID) }.ok()?);
    unsafe {
        let inner = &*value.0.Anonymous.Anonymous;
        (inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null()).then(|| PCWSTR(inner.Anonymous.pwszVal.0).to_string().ok()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE};
    #[test]
    fn resident_host_rechecks_added_replaced_and_busy_pins() -> anyhow::Result<()> {
        use std::fs;
        let root = tempfile::tempdir()?;
        let pins = root.path().join("TaskBar");
        let exe = root.path().join("ZSDesk.exe");
        let mut cache = PinCache::default();
        let mut calls = Vec::new();
        let mut scan = |busy: bool| {
            calls.clear();
            let result = cache.scan(&pins, &exe, "ZSDesk.Native", |path, _, _| {
                calls.push(path.to_owned());
                if busy {
                    return Err(windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(32)));
                }
                Ok(false)
            });
            (result, calls.clone())
        };
        assert!(scan(false).1.is_empty());
        fs::create_dir(&pins)?;
        fs::write(pins.join("desktop.ini"), b"")?;
        let first = pins.join("older.lnk");
        fs::write(&first, b"first")?;
        assert_eq!(scan(false).1, [first]);
        assert!(scan(false).1.is_empty());
        let added = pins.join("新固定 图标.LNK");
        fs::write(&added, b"new")?;
        assert!(scan(true).0.is_err());
        assert_eq!(scan(false).1, [added.clone()]);
        assert!(scan(false).1.is_empty());
        fs::write(&added, b"replacement")?;
        assert_eq!(scan(false).1, [added.clone()]);
        fs::remove_file(&added)?;
        assert!(scan(false).1.is_empty());
        fs::write(&added, b"replacement")?;
        assert_eq!(scan(false).1, [added]);
        Ok(())
    }

    #[test]
    fn repairs_only_this_executables_pin_and_preserves_arguments() -> anyhow::Result<()> {
        use windows::{core::Interface,Win32::{System::Com::{CoCreateInstance,CoInitializeEx,CoUninitialize,
            IPersistFile,CLSCTX_INPROC_SERVER,COINIT_APARTMENTTHREADED,STGM_READ},
            UI::Shell::{IShellLinkW,ShellLink}}};
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        struct Apartment;
        impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize() } } }
        let _apartment=Apartment;
        let dir=tempfile::tempdir()?;
        let root=dir.path();
        let exe=root.join("ZSDesk.exe");
        let other=root.join("other").join("ZSDesk.exe");
        std::fs::create_dir(root.join("other"))?;
        let mut cache=PinCache::default();
        let scan=|cache:&mut PinCache|cache.scan(root,&exe,"ZSDesk.Native",repair_link);
        assert_eq!(scan(&mut cache)?,0);
        let pin=root.join("固定 图标.lnk");
        let foreign=root.join("other.lnk");
        let wide=|p:&Path|p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let args=windows::core::w!("--profile-dir \"C:\\test profile\"");
        for (path,target) in [(&pin,&exe),(&foreign,&other)] {
            std::fs::write(target,b"fixture")?;
            let link:IShellLinkW=unsafe{CoCreateInstance(&ShellLink,None,CLSCTX_INPROC_SERVER)?};
            unsafe{
                link.SetPath(PCWSTR(wide(target).as_ptr()))?;
                link.SetArguments(args)?;
                link.cast::<IPersistFile>()?.Save(PCWSTR(wide(path).as_ptr()),true)?;
            }
        }
        let original=std::fs::read(&foreign)?;
        assert_eq!(scan(&mut cache)?,1);
        assert_eq!(scan(&mut cache)?,0);
        assert_eq!(original,std::fs::read(&foreign)?);
        let link:IShellLinkW=unsafe{CoCreateInstance(&ShellLink,None,CLSCTX_INPROC_SERVER)?};
        let mut buf=[0u16;256];
        unsafe{
            link.cast::<IPersistFile>()?.Load(PCWSTR(wide(&pin).as_ptr()),STGM_READ)?;
            link.GetArguments(&mut buf)?;
            assert_eq!(PCWSTR(buf.as_ptr()).to_string()?,args.to_string()?);
            let value=Value(link.cast::<IPropertyStore>()?.GetValue(&ID)?);
            let inner=&*value.0.Anonymous.Anonymous;
            assert_eq!(inner.vt,VT_LPWSTR);
            assert_eq!(inner.Anonymous.pwszVal.to_string()?,"ZSDesk.Native");
        }
        Ok(())
    }

    #[test]
    fn window_identity_round_trips_and_is_removed() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), windows::core::w!("STATIC"), windows::core::w!("taskbar identity"),
            WS_OVERLAPPEDWINDOW, 0, 0, 10, 10, None, None, None, None) }.unwrap();
        assert_eq!(window_app_id(hwnd), None);
        set_identity(hwnd, &Identity { app_id: "ZSDesk.Test.Identity", relaunch_command: "\"C:\\ZSDesk\\ZSDesk.exe\"",
            display_name: "ZSDesk", icon: "C:\\ZSDesk\\ZSDesk.exe,0" }).unwrap();
        assert_eq!(window_app_id(hwnd).as_deref(), Some("ZSDesk.Test.Identity"));
        clear_identity(hwnd);
        assert_eq!(window_app_id(hwnd), None);
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
