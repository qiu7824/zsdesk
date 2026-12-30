//! A single UI process per profile; opening another path forwards to its window.
use std::{path::Path, hash::{Hash,Hasher},collections::hash_map::DefaultHasher,time::{Duration,Instant}};
use anyhow::{Result,bail};
use windows::{core::{PCWSTR,w},Win32::{Foundation::{HANDLE,HWND,CloseHandle,GetLastError,ERROR_ALREADY_EXISTS},System::Threading::CreateMutexW,UI::WindowsAndMessaging::*}};
use zsdesk_core::model::explorer::ShellLocation;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;

pub struct Instance(HANDLE);
impl Drop for Instance {fn drop(&mut self){let _=unsafe {CloseHandle(self.0)};}}
/// A surviving independent window can own future session saves after the
/// original primary closes. A live owner always wins; this never sends input.
pub(crate) fn try_own_session(path:&Path)->Result<Option<Instance>>{
    let key=property(path);
    let handle=unsafe{CreateMutexW(None,false,PCWSTR(key.as_ptr()))}?;
    let existed=unsafe{GetLastError()}==ERROR_ALREADY_EXISTS;
    let owner=Instance(handle);
    Ok((!existed).then_some(owner))
}
pub const OPEN_MAGIC:usize=0x5a534432;
/// The UI is pumping Shell callbacks while holding its state. No request was queued.
pub const OPEN_BUSY:usize=2;
pub const DIAGNOSTICS_MAGIC:usize=0x5a534449;
pub const ACTIVATE_MAGIC:usize=0x5a534441;
pub const FOCUS_SEARCH_MAGIC:usize=0x5a534453;

pub fn focus_search(profile:&Path,settings:bool)->Result<bool>{
    let key=property(profile);let mut previous=None;
    while let Ok(hwnd)=unsafe{FindWindowExW(None,previous,w!("ZSDesk.Native.Explorer"),None)}{
        previous=Some(hwnd);if unsafe{GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize!=1{continue;}
        let flags=u8::from(settings);let data=COPYDATASTRUCT{dwData:FOCUS_SEARCH_MAGIC,cbData:1,lpData:(&flags as*const u8).cast_mut().cast()};let mut accepted=0;
        let sent=unsafe{SendMessageTimeoutW(hwnd,WM_COPYDATA,windows::Win32::Foundation::WPARAM(0),windows::Win32::Foundation::LPARAM(&data as*const _ as isize),SMTO_ABORTIFHUNG,2500,Some(&mut accepted))};
        if sent.0==0||accepted!=1{bail!("文件窗口暂时无法接收搜索请求");}
        let _=request_activation(hwnd);return Ok(true);
    }Ok(false)
}

fn show_command(visible:bool,iconic:bool,preferred:isize)->SHOW_WINDOW_CMD{
    if iconic {SW_RESTORE}
    else if !visible && preferred==SW_SHOWMAXIMIZED.0 as isize {SW_SHOWMAXIMIZED}
    else if !visible {SW_SHOWNORMAL}
    else {SW_SHOW}
}

/// Called by the receiving window's UI thread after accepting a real open request.
/// Windows remains responsible for deciding whether foreground activation is allowed.
pub unsafe fn activate(hwnd:HWND)->bool{
    let preferred=unsafe {GetPropW(hwnd,w!("ZSDesk.PreferredShow"))}.0 as isize;
    let command=show_command(unsafe {IsWindowVisible(hwnd)}.as_bool(),unsafe {IsIconic(hwnd)}.as_bool(),preferred);
    unsafe {
        let _=ShowWindow(hwnd,command);
        let _=SetForegroundWindow(hwnd);
        IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
    }
}

/// Delegate the permission to the actual receiver and let that process activate.
/// Forwarding permission and then activating from the sender would revoke the
/// sender's inherited permission before it could use it.
pub fn request_activation(hwnd:HWND)->bool{
    request_activation_with_budget(hwnd,1500)
}
pub(crate) fn request_activation_with_budget(hwnd:HWND,timeout_ms:u32)->bool{
    unsafe {
        if GetPropW(hwnd,w!("ZSDesk.Activate.v1")).0 as usize==1{
            let mut pid=0;GetWindowThreadProcessId(hwnd,Some(&mut pid));
            if pid==0{return false;}
            let _=AllowSetForegroundWindow(pid);
            let data=COPYDATASTRUCT{dwData:ACTIVATE_MAGIC,cbData:0,lpData:std::ptr::null_mut()};
            let mut accepted=0;
            let sent=SendMessageTimeoutW(hwnd,WM_COPYDATA,windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(&data as *const _ as isize),
                SMTO_ABORTIFHUNG,timeout_ms,Some(&mut accepted));
            sent.0!=0 && accepted==1
        }else{
            // Older receivers do not implement the activation message. Keep
            // the sender's foreground permission for that compatibility path.
            let preferred=GetPropW(hwnd,w!("ZSDesk.PreferredShow")).0 as isize;
            let _=ShowWindowAsync(hwnd,show_command(IsWindowVisible(hwnd).as_bool(),IsIconic(hwnd).as_bool(),preferred));
            SetForegroundWindow(hwnd).as_bool()
        }
    }
}
#[derive(serde::Serialize,serde::Deserialize)]
pub struct DiagnosticRequest{pub output:std::path::PathBuf,pub request_id:u64}
pub fn diagnose(profile:&Path,output:&Path)->Result<()>{
    let key=property(profile);let mut previous=None;let mut target=None;
    while let Ok(hwnd)=unsafe{FindWindowExW(None,previous,w!("ZSDesk.Native.Explorer"),None)}{
        previous=Some(hwnd);if unsafe{GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize==1{target=Some(hwnd);break;}
    }
    let Some(hwnd)=target else{bail!("此配置的文件管理器未运行");};
    let request_id=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos() as u64 ^ (u64::from(std::process::id())<<32);
    let request=DiagnosticRequest{output:output.to_path_buf(),request_id};let bytes=serde_json::to_vec(&request)?;
    let data=COPYDATASTRUCT{dwData:DIAGNOSTICS_MAGIC,cbData:bytes.len()as u32,lpData:bytes.as_ptr()as *mut _};let mut accepted=0;
    let sent=unsafe{SendMessageTimeoutW(hwnd,WM_COPYDATA,windows::Win32::Foundation::WPARAM(0),windows::Win32::Foundation::LPARAM(&data as *const _ as isize),SMTO_ABORTIFHUNG,2500,Some(&mut accepted))};
    if sent.0==0 || accepted!=1{bail!("文件管理器未接受诊断请求");}
    let deadline=Instant::now()+Duration::from_secs(5);
    while Instant::now()<deadline{
        if let Ok(bytes)=std::fs::read(output){if let Ok(value)=serde_json::from_slice::<serde_json::Value>(&bytes){if value["request_id"].as_u64()==Some(request_id){return Ok(());}}}
        std::thread::sleep(Duration::from_millis(20));
    }
    bail!("诊断报告尚未生成")
}
pub fn property(path:&Path)->Vec<u16>{
    // Use the same Windows spelling as the runtime and routing profile keys.
    let mut h=DefaultHasher::new();path.to_string_lossy().replace('/', "\\").to_lowercase().hash(&mut h);
    format!("Local\\ZSDesk.Profile.{:016x}",h.finish()).encode_utf16().chain(Some(0)).collect()
}
/// The host can post a known folder or explicit selection in arrival order
/// without opening a second COM apartment. Never synchronously query another
/// file window here. A false result means nothing entered the inbox.
pub(crate) fn post_local_open(profile:&Path, request:OpenRequest, args:&[std::ffi::OsString])->bool {
    post_local(profile,Some(request),args)
}
pub(crate) fn post_local_activation(profile:&Path)->bool {
    post_local(profile,None,&[])
}
fn post_local(profile:&Path,request:Option<OpenRequest>,args:&[std::ffi::OsString])->bool {
    let key=property(profile);
    let mut previous=None;
    while let Ok(hwnd)=unsafe{FindWindowExW(None,previous,w!("ZSDesk.Native.Explorer"),None)} {
        previous=Some(hwnd);
        if unsafe{GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize!=1 {continue;}
        let mut pid=0;
        unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));}
        let token=unsafe{GetPropW(hwnd,crate::window::open_inbox::MARKER)}.0 as usize;
        if pid!=std::process::id() || token==0 {return false;}
        return crate::window::open_inbox::deliver(hwnd,token,profile,request,args)==Some(true);
    }
    false
}
/// Fast path for absolute --select requests from launchers such as Listary.
/// Only an explicit rejection may fall through to normal startup. A timeout
/// is indeterminate and must never duplicate an already accepted reveal.
pub fn forward_selection(profile:&Path,file:&Path)->Result<bool>{
    let Some(folder)=file.parent().filter(|_|file.is_absolute() && file.file_name().is_some())else{return Ok(false);};
    let Some(bytes)=crate::reveal::encode(folder,&[file.to_owned()])else{return Ok(false);};
    let key=property(profile);
    let mut previous=None;
    while let Ok(hwnd)=unsafe{FindWindowExW(None,previous,w!("ZSDesk.Native.Explorer"),None)}{
        previous=Some(hwnd);
        if unsafe{GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize!=1{continue;}
        // A current host has a worker-side mailbox. Hand the launcher off to
        // its runtime STA instead of blocking on an Explorer STA for 1 s.
        // No request has been sent yet, so this cannot replay a timed-out send.
        let token=unsafe{GetPropW(hwnd,crate::window::open_inbox::MARKER)}.0 as usize;
        if token!=0 {
            let mut pid=0;unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));}
            if pid!=std::process::id(){return Ok(false);}
            let Some(dir)=profile.parent() else{return Ok(false);};
            let args=["--profile-dir".into(),dir.as_os_str().to_owned(),"--select".into(),file.as_os_str().to_owned()];
            let request=OpenRequest{location:ShellLocation::Path(folder.to_owned()),selection:file.file_name().map(|v|v.to_owned()),selections:Vec::new()};
            return Ok(crate::window::open_inbox::deliver(hwnd,token,profile,Some(request),&args).unwrap_or(false));
        }
        let data=COPYDATASTRUCT{dwData:crate::reveal::COPYDATA_TAG,cbData:bytes.len() as u32,lpData:bytes.as_ptr()as*mut _};
        let mut reply=0;
        let sent=unsafe{SendMessageTimeoutW(hwnd,WM_COPYDATA,windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(&data as*const _ as isize),SMTO_ABORTIFHUNG,1000,Some(&mut reply))};
        if sent.0==0{bail!("文件定位请求未能确认");}
        if reply!=1{return Ok(false);}
        let _=request_activation_with_budget(hwnd,150);
        return Ok(true);
    }
    Ok(false)
}
pub fn enter(path:&Path,target:Option<&ShellLocation>,selection:Option<&std::ffi::OsStr>,args:&[std::ffi::OsString])->Result<Option<Instance>>{
    enter_for_class(path, target, selection, w!("ZSDesk.Native.Explorer"),args)
}
fn enter_for_class(path:&Path,target:Option<&ShellLocation>,selection:Option<&std::ffi::OsStr>,class:PCWSTR,args:&[std::ffi::OsString])->Result<Option<Instance>>{
    let key=property(path);
    let deadline=Instant::now()+Duration::from_secs(3);
    let mut busy_since = None;
    loop {
        // A detached window remains a valid receiver even if the primary has
        // closed and no subsequent session save has claimed the mutex yet.
        // Reserve the cold-start slot, but check for a receiver before using it.
        let mut owner = try_own_session(path)?;
        let mut previous=None;
        while let Ok(hwnd)=unsafe {FindWindowExW(None,previous,class,None)} {
            previous=Some(hwnd);
            if unsafe {GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize!=1 {continue;}
            // Let the receiver take ownership as soon as it saves the new tab.
            drop(owner.take());
            let token=unsafe{GetPropW(hwnd,crate::window::open_inbox::MARKER)}.0 as usize;
            let mut pid=0;unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));}
            if pid==std::process::id() && token!=0 {
                let request=target.map(|location|OpenRequest {
                    location:location.clone(),selection:selection.map(|name|name.to_owned()),selections:Vec::new(),
                });
                match crate::window::open_inbox::deliver(hwnd,token,path,request,args){
                    Some(true)=>return Ok(None),
                    Some(false)=>bail!("打开请求过多，请稍后重试"),
                    // The receiver retired or was replaced before admission.
                    // Retry discovery only. Nothing was posted to that HWND.
                    None=>break,
                }
            }
            let bytes=serde_json::to_vec(&(target,selection.map(|s|s.to_string_lossy().into_owned())))?;
            let data=COPYDATASTRUCT{dwData:OPEN_MAGIC,cbData:bytes.len() as u32,lpData:bytes.as_ptr() as *mut _};
            let mut accepted=0;
            let sent=unsafe {SendMessageTimeoutW(hwnd,WM_COPYDATA,windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM((&data as *const COPYDATASTRUCT) as isize),
                SMTO_ABORTIFHUNG,2500,Some(&mut accepted))};
            // A timeout is indeterminate. Only retry an explicit "not queued"
            // reply from a view still inside its native initialization callback.
            if sent.0 != 0 && accepted == OPEN_BUSY
                && busy_since.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(350)
            {
                break;
            }
            if sent.0==0||accepted!=1{bail!("已打开的 ZSDesk 暂时无法接收请求");}
            // Acceptance is final: an activation failure must not repeat the
            // already accepted folder open through Windows Explorer.
            let _=request_activation(hwnd);
            return Ok(None);
        }
        if owner.is_some() { return Ok(owner); }
        if Instant::now()>=deadline {bail!("ZSDesk 正在启动，请稍后重试");}
        std::thread::sleep(Duration::from_millis(25));
    }
}
pub struct OpenRequest{pub location:ShellLocation,pub selection:Option<std::ffi::OsString>,pub selections:Vec<std::ffi::OsString>}

#[cfg(test)]mod tests{
    use super::*;
    #[test]
    fn session_identity_agrees_with_runtime_for_mixed_windows_separators() {
        let profile = Path::new(r"C:\Profiles\下载\explorer-session.json");
        let alias = Path::new("c:/profiles/下载/explorer-session.json");
        assert_eq!(property(profile), property(alias));
        assert_ne!(property(profile), property(Path::new(r"D:\Profiles\下载\explorer-session.json")));
    }
    #[test]
    fn folder_launch_reuses_a_surviving_window_before_its_first_session_save() -> Result<()> {
        use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        const CLASS: PCWSTR = w!("ZSDesk.Test.SurvivingFileWindow");
        unsafe extern "system" fn receiver(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if message != WM_COPYDATA || lp.0 == 0 { return unsafe { DefWindowProcW(hwnd, message, wp, lp) }; }
            let packet = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            if packet.dwData == ACTIVATE_MAGIC { return LRESULT(1); }
            if packet.dwData != OPEN_MAGIC || packet.lpData.is_null() { return LRESULT(0); }
            let bytes = unsafe { std::slice::from_raw_parts(packet.lpData.cast::<u8>(), packet.cbData as usize) };
            let Ok((Some(ShellLocation::Path(folder)), name)) =
                serde_json::from_slice::<(Option<ShellLocation>, Option<String>)>(bytes) else { return LRESULT(0); };
            let accepted = folder == Path::new(r"C:\Downloads") && name.as_deref() == Some("下载.zip");
            if accepted { unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1); } }
            LRESULT(accepted as isize)
        }
        let module = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        unsafe { RegisterClassW(&WNDCLASSW { hInstance: module, lpfnWndProc: Some(receiver), lpszClassName: CLASS, ..Default::default() }); }
        let hwnd = unsafe { CreateWindowExW(WS_EX_NOACTIVATE, CLASS, w!(""), WS_POPUP,
            0, 0, 1, 1, None, None, Some(module), None)? };
        struct Fixture(HWND);
        impl Drop for Fixture { fn drop(&mut self) { let _ = unsafe { DestroyWindow(self.0) }; } }
        let _window = Fixture(hwnd);
        let profile = std::env::temp_dir().join(format!("zsdesk-surviving-{}.json", std::process::id()));
        let key = property(&profile);
        unsafe {
            SetPropW(hwnd, PCWSTR(key.as_ptr()), Some(HANDLE(1usize as _)))?;
            SetPropW(hwnd, w!("ZSDesk.Activate.v1"), Some(HANDLE(1usize as _)))?;
        }
        let folder = ShellLocation::Path(r"C:\Downloads".into());
        let name = std::ffi::OsStr::new("下载.zip");
        let other = profile.with_extension("other.json");
        assert!(enter_for_class(&other, Some(&folder), Some(name), CLASS,&[])?.is_some());
        assert_eq!(unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }, 0);
        assert!(enter_for_class(&profile, Some(&folder), Some(name), CLASS,&[])?.is_none());
        assert_eq!(unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }, 1);
        assert!(try_own_session(&profile)?.is_some());
        Ok(())
    }
    #[test]
    fn retiring_owner_cannot_strand_the_first_new_request() -> Result<()> {
        let profile = std::env::temp_dir().join(format!("zsdesk-retiring-{}.json", std::process::id()));
        let owner = try_own_session(&profile)?.expect("fixture profile already owned");
        let next = profile.clone();
        let waiter = std::thread::spawn(move || enter(&next, None, None,&[]).map(|v| v.is_some()));
        std::thread::sleep(Duration::from_millis(80));
        drop(owner);
        assert!(waiter.join().unwrap()?);
        Ok(())
    }
    #[test]fn real_request_restores_hidden_and_saved_maximized_windows(){
        assert_eq!(show_command(false,false,1),SW_SHOWNORMAL);
        assert_eq!(show_command(false,false,3),SW_SHOWMAXIMIZED);
        assert_eq!(show_command(false,true,3),SW_RESTORE);
        assert_eq!(show_command(true,true,1),SW_RESTORE);
        assert_eq!(show_command(true,false,3),SW_SHOW);
    }
}
