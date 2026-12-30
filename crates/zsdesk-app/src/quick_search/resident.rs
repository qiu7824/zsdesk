//! Native command/hotkey receiver and modeless search-panel lifetime.
use super::{Action,control};
use std::path::{Path,PathBuf};
use anyhow::{Context,Result};
use windows::{core::w,Win32::{Foundation::{HWND,LPARAM,LRESULT,WPARAM,HINSTANCE},System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*,WindowsAndMessaging::*}}};
const EVENT:u32=WM_APP+75;
const HOTKEY:i32=0x5a53;
const LIFETIME_TIMER:usize=1;
struct State{profile:PathBuf,registered:bool,registration_id:i32,hotkey:String,error:Option<String>,persistent:bool,start_with_windows:bool,resident_integration:bool,visible:bool,lifetime_check:std::time::Instant}

// A future Open dialog needs the watcher even when no dialog is active.
// Temporary Explorer forwarding still ends with the last file window.
fn resident_integration(profile: &Path) -> bool {
    super::dialog_enabled(profile) || crate::explorer_forwarder::permanent_enabled(profile)
}

fn chord(text:&str)->Result<(HOT_KEY_MODIFIERS,u32)>{control::native_hotkey(text)}
fn focus_main(profile:&Path,settings:bool)->Result<()>{
    if !settings{return super::popup::show(profile);}
    if crate::instance::focus_search(profile,settings)?{return Ok(());}
    let args=vec![if settings{"--search-settings"}else{"--focus-search"}.into(),"--profile-dir".into(),profile.parent().context(zsdesk_core::i18n::text("配置目录缺失"))?.as_os_str().to_owned()];
    if !crate::runtime::enqueue_local(profile,args.clone())?{
        use std::os::windows::process::CommandExt;
        std::process::Command::new(std::env::current_exe()?).args(args).creation_flags(0x08000000).spawn()?;
    }
    Ok(())
}
fn configure(hwnd:HWND,state:&mut State)->Result<bool>{
    let prefs=control::load(&state.profile)?.preferences;
    state.start_with_windows=prefs.enabled&&prefs.start_with_windows;
    state.resident_integration=resident_integration(&state.profile);
    let requested=if prefs.enabled{Some(chord(&prefs.hotkey)?)}else{None};
    state.error=None;
    if state.registered&&prefs.enabled&&state.hotkey.eq_ignore_ascii_case(&prefs.hotkey){
        control::write_status(&state.profile,None,false,&state.hotkey,true);return Ok(true);
    }
    if let Some((mods,key))=requested{
        let next_id=if state.registered && state.registration_id==HOTKEY{HOTKEY+1}else{HOTKEY};
        match unsafe{RegisterHotKey(Some(hwnd),next_id,mods,key)}{
            Ok(())=>{
                if state.registered {
                    if let Err(error)=unsafe{UnregisterHotKey(Some(hwnd),state.registration_id)}{
                        let _=unsafe{UnregisterHotKey(Some(hwnd),next_id)};return Err(error.into());
                    }
                }
                state.registration_id=next_id;state.registered=true;state.hotkey=prefs.hotkey.clone();
                crate::fast_search::prime_shortcut(&state.profile);
            },
            Err(error)=>{
                let reason=match error.code().0 as u32{
                    0x80070581=>zsdesk_core::i18n::text("已被其他程序占用"),
                    0x800705b3=>zsdesk_core::i18n::text("需要在已登录用户的交互式会话中运行"),
                    _=>zsdesk_core::i18n::text("系统未接受注册"),
                };
                state.error=Some(zsdesk_core::tr_format!("快捷键 {} 未注册（{reason}）：{error}" , prefs.hotkey, reason=reason, error=error));
                if state.registered{
                    state.error.as_mut().unwrap().push_str(zsdesk_core::i18n::text("；原快捷键仍可使用"));
                    if let Err(e)=control::restore_rejected_chord(&state.profile,&prefs.hotkey,&state.hotkey){
                        state.error=Some(format!("{} ({e:#})",state.error.take().unwrap_or_default()));
                    }
                }
                if !state.registered{state.hotkey=prefs.hotkey.clone();}
            },
        }
    }else{if state.registered{unsafe{UnregisterHotKey(Some(hwnd),state.registration_id)}?;state.registered=false;crate::fast_search::release_shortcut_layout(&state.profile);}state.hotkey=prefs.hotkey.clone();}
    control::write_status(&state.profile,state.error.as_deref(),false,&state.hotkey,state.registered);
    Ok(state.resident_integration||prefs.enabled||super::needs_background(&state.profile))
}
fn window_scoped(visible:bool,login:bool,resident_integration:bool)->bool{
    !visible && !login && !resident_integration
}

// A search shortcut does not by itself require any shell hooks. Reuse the
// resident STA's settings tick, including when a switch is enabled at runtime.
#[derive(Default)]
struct Integrations {
    win_e: Option<crate::win_e_bridge::Bridge>,
    dialogs: Option<crate::file_dialog_takeover::Bridge>,
    inactive_dialogs: Option<(bool,bool)>,
    folders: Option<crate::explorer_forwarder::Bridge>,
    inactive: crate::explorer_forwarder::ForwardingStatus,
}
impl Integrations {
    fn refresh(&mut self, state: &mut State) -> Result<()> {
        use crate::explorer_forwarder as folders;
        let profile = &state.profile;
        let default = folders::same_path(&std::path::absolute(profile)?, &std::path::absolute(crate::storage::config_path())?);
        let registered = default && folders::owns_integration(profile);
        let options = crate::storage::background_options(profile);
        let dialogs = options.open || options.save;
        let forwarding = default && folders::enabled_for(profile,registered,options);
        if self.dialogs.as_ref().is_some_and(|bridge|bridge.finished()) {
            self.dialogs = None;
        }
        if self.dialogs.is_none() {
            use crate::file_dialog_takeover::Bridge;
            if dialogs && !Bridge::occupied() {
                self.dialogs = Bridge::start(profile)?;
                self.inactive_dialogs = None;
            } else if self.inactive_dialogs != Some((options.open,options.save)) {
                self.inactive_dialogs = Some((options.open,options.save));
                let _=Bridge::inactive(profile,options);
            }
        }
        // Let the dialog worker drain in-flight confirmations on disable.
        // Forwarding has its own fail-open guard and can be stopped directly.
        if forwarding {
            if self.folders.is_none() {
                self.folders = folders::Bridge::start(profile)?;
                self.inactive = Default::default();
            }
        } else if default {
            self.folders = None;
            self.inactive.disabled(profile);
        }
        let win_e = default && std::env::current_exe().is_ok_and(|exe|crate::win_e_bridge::owned(&exe));
        if !win_e {
            self.win_e = None;
        } else if self.win_e.is_none() {
            self.win_e = crate::win_e_bridge::Bridge::start(profile).unwrap_or_else(|error| {
                crate::win_e_bridge::report_error(profile, &format!("{error:#}")); None
            });
        }
        state.resident_integration = dialogs || (registered && forwarding);
        state.persistent = dialogs || registered || forwarding ||
            control::load(profile).is_ok_and(|c|c.preferences.enabled);
        Ok(())
    }
}
unsafe extern "system" fn proc(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{
        let create=unsafe{&*(lp.0 as*const CREATESTRUCTW)};unsafe{SetWindowLongPtrW(hwnd,GWLP_USERDATA,create.lpCreateParams as isize)};return LRESULT(1);
    }
    let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*mut State;
    if pointer.is_null(){return unsafe{DefWindowProcW(hwnd,message,wp,lp)};}
    if message==WM_HOTKEY&&unsafe{(*pointer).registered&&wp.0==(*pointer).registration_id as usize}{
        if super::shortcut::dialog_active() || crate::utility_panel::hide_search_if_foreground(){return LRESULT(0);}
        super::timing::wake();let profile=unsafe{&*pointer}.profile.clone();let result=focus_main(&profile,false);
        let state=unsafe{&mut*pointer};state.error=result.err().map(|error|zsdesk_core::tr_format!("无法打开快速搜索：{error:#}", error=error));state.visible=super::popup::is_open();
        control::write_status(&profile,state.error.as_deref(),state.visible,&state.hotkey,state.registered);return LRESULT(0);
    }
    if message==EVENT{
        let profile=unsafe{&*pointer}.profile.clone();let action=control::action_for_index(wp.0);
        match action{
            Some("stop")=>{let _=unsafe{DestroyWindow(hwnd)};},
            Some("reload")=>{
                crate::utility_panel::refresh_search_colors();
                let result=configure(hwnd,unsafe{&mut*pointer});
                match result{Ok(persistent)=>{
                    unsafe{&mut*pointer}.persistent=persistent;
                    if !persistent&&!super::popup::is_open(){let _=unsafe{DestroyWindow(hwnd)};}
                },Err(error)=>{
                    let state=unsafe{&*pointer};control::write_status(&profile,Some(&error.to_string()),false,&state.hotkey,state.registered);
                }}
            }
            Some("open"|"settings"|"rebuild")=>{
                let result=focus_main(&profile,action!=Some("open"));let state=unsafe{&mut*pointer};
                state.error=result.err().map(|error|zsdesk_core::tr_format!("无法打开搜索窗口：{error:#}" , error=error));state.visible=super::popup::is_open();
                control::write_status(&profile,state.error.as_deref(),state.visible,&state.hotkey,state.registered);
            },_=>{}
        }return LRESULT(0);
    }
    if message==WM_TIMER&&wp.0==LIFETIME_TIMER{
        let state=unsafe{&mut*pointer};let visible=super::popup::is_open();
        let scoped = window_scoped(visible, state.start_with_windows, state.resident_integration);
        if !visible && crate::runtime::stop_unowned_background(scoped){
            let _=unsafe{DestroyWindow(hwnd)};return LRESULT(0);
        }
        if state.visible!=visible{state.visible=visible;control::write_status(&state.profile,state.error.as_deref(),visible,&state.hotkey,state.registered);}
        if !unsafe{&*pointer}.persistent&&!super::popup::is_open(){let _=unsafe{DestroyWindow(hwnd)};}
        return LRESULT(0);
    }
    if message==WM_DESTROY{
        let state=unsafe{&*pointer};crate::fast_search::release_shortcut_layout(&state.profile);
        super::popup::close();let _=unsafe{KillTimer(Some(hwnd),LIFETIME_TIMER)};
        let state=unsafe{&mut*pointer};if state.registered{let _=unsafe{UnregisterHotKey(Some(hwnd),state.registration_id)};state.registered=false;}
        control::write_status(&state.profile,state.error.as_deref(),false,&state.hotkey,false);unsafe{PostQuitMessage(0)};return LRESULT(0);
    }
    unsafe{DefWindowProcW(hwnd,message,wp,lp)}
}
pub(super) fn run(profile:PathBuf,action:Action,instance:&control::Instance)->Result<()>{
    unsafe{windows::Win32::System::Ole::OleInitialize(None)}?;
    struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{windows::Win32::System::Ole::OleUninitialize();}}}let _apartment=Apartment;
    let configuration=control::load(&profile)?;
    if action!=Action::Resident{focus_main(&profile,action==Action::Settings)?;}
    // An explicitly opened modeless popup still needs its STA message pump
    // when the user deliberately keeps the global shortcut disabled.
    if action!=Action::Open&&!configuration.preferences.enabled&&!super::needs_background(&profile){return Ok(());}
    let module=HINSTANCE(unsafe{GetModuleHandleW(None)}?.0);let class=w!("ZSDesk.SearchHotkey");
    unsafe{RegisterClassW(&WNDCLASSW{hInstance:module,lpfnWndProc:Some(proc),lpszClassName:class,..Default::default()});}
    let mut state=Box::new(State{profile,registered:false,registration_id:HOTKEY,hotkey:String::new(),error:None,persistent:false,start_with_windows:false,resident_integration:false,visible:false,lifetime_check:std::time::Instant::now()});
    let hwnd=unsafe{CreateWindowExW(WS_EX_TOOLWINDOW,class,w!("ZSdesk"),WS_POPUP,0,0,0,0,None,None,Some(module),Some((&mut*state as*mut State).cast()))}?;
    struct Window(HWND);impl Drop for Window{fn drop(&mut self){if unsafe{IsWindow(Some(self.0))}.as_bool(){let _=unsafe{DestroyWindow(self.0)};}}}let _window=Window(hwnd);
    state.persistent=configure(hwnd,&mut state)?;
    let mut integrations=Integrations::default();
    integrations.refresh(&mut state)?;
    let commands=instance.command_handles();
    unsafe{SetTimer(Some(hwnd),LIFETIME_TIMER,250,None);}
    // The same STA services the named command events and its message queue.
    // Drain bounded batches so neither continuous input nor a command burst
    // can starve the other source.
    let mut msg=MSG::default();
    'pump: loop {
        let result=unsafe{MsgWaitForMultipleObjectsEx(Some(&commands),u32::MAX,QS_ALLINPUT,MWMO_INPUTAVAILABLE)};
        if result==windows::Win32::Foundation::WAIT_FAILED {return Err(windows::core::Error::from_thread().into());}
        if (result.0 as usize)<commands.len() {
            unsafe{PostMessageW(Some(hwnd),EVENT,WPARAM(result.0 as usize),LPARAM(0))?;}
        }
        for _ in 0..64 {
            if !unsafe{PeekMessageW(&mut msg,None,0,0,PM_REMOVE)}.as_bool(){break;}
            if msg.message==WM_QUIT{break 'pump;}
            if msg.hwnd==hwnd {
                let tick=msg.message==WM_TIMER && msg.wParam.0==LIFETIME_TIMER;
                let reload=msg.message==EVENT && control::action_for_index(msg.wParam.0)==Some("reload");
                if reload || (tick && state.lifetime_check.elapsed()>=std::time::Duration::from_secs(1)) {
                    state.lifetime_check=std::time::Instant::now();
                    if let Err(error)=integrations.refresh(&mut state) {
                        control::write_status(&state.profile,Some(&error.to_string()),state.visible,&state.hotkey,state.registered);
                    }
                }
                if tick {if let Some(bridge)=integrations.folders.as_mut(){bridge.poll();}}
            }
            unsafe{let _=TranslateMessage(&msg);DispatchMessageW(&msg);}
        }
    }
    drop(integrations);
    zsdesk_windows::shell::file_transfer::persist_thread_clipboard()?;Ok(())
}

#[cfg(test)]mod tests{
    use super::*;
    #[test]
    fn resident_commands_share_the_sta_wait_and_retain_action_order() -> Result<()> {
        let profile=std::env::temp_dir().join(format!("zsdesk-command-wait-{}.json",std::process::id()));
        let owner=control::Instance::acquire(&profile)?.context("command owner")?;
        let handles=owner.command_handles();
        for (i,action) in ["open","settings","rebuild","reload","stop"].iter().enumerate(){
            anyhow::ensure!(control::signal(&profile,action)?);
            let ready=unsafe{MsgWaitForMultipleObjectsEx(Some(&handles),1000,QS_ALLINPUT,MWMO_INPUTAVAILABLE)};
            assert_eq!(ready.0 as usize,i);
            assert_eq!(control::action_for_index(i),Some(*action));
        }
        drop(owner);
        assert!(!control::running(&profile));
        assert!(!control::signal(&profile,"open")?);
        Ok(())
    }
    #[test]
    fn file_dialog_takeover_on_first_launch_and_after_settings_changes() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("zsdesk-picker-lifetime-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0.join("explorer-session.json"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let fixture = Fixture(dir);
        let profile = fixture.0.join("explorer-session.json");
        let check = |enabled: bool| {
            assert_eq!(crate::quick_search::dialog_enabled(&profile), enabled);
            assert_eq!(crate::quick_search::needs_background(&profile), enabled);
            assert_eq!(window_scoped(false, false, resident_integration(&profile)), !enabled);
        };
        let supported = !crate::edition::desktop_only();
        check(false);
        assert!(!profile.exists(), "checking defaults must not create a session");
        crate::storage::save(&profile, &crate::storage::default_session())?;
        check(false);
        crate::storage::update_shared_ui(&profile,|ui|ui.save_dialog_takeover=true)?;
        check(supported);
        crate::storage::update_shared_ui(&profile,|ui|ui.save_dialog_takeover=false)?;
        check(false);
        crate::storage::save_file_dialog_takeover(&profile, true)?;
        check(supported);
        crate::storage::save_file_dialog_takeover(&profile, false)?;
        check(false);
        std::fs::write(&profile, b"{invalid")?;
        check(false);
        assert_eq!(std::fs::read(&profile)?, b"{invalid");
        Ok(())
    }
    #[test]fn permanent_folder_forwarding_survives_window_close_without_login_startup(){
        assert!(!window_scoped(false,false,true));
        assert!(window_scoped(false,false,false));
        assert!(!window_scoped(true,false,false));
        assert!(!window_scoped(false,true,false));
    }
    #[test]fn hotkey_translation_keeps_modifiers_and_reserved_keys(){
        let (mods,key)=chord("Ctrl+Alt+Space").unwrap();assert!(mods.contains(MOD_CONTROL)&&mods.contains(MOD_ALT));assert_eq!(key,VK_SPACE.0 as u32);
        assert!(chord("Ctrl+F12").is_err());assert_eq!(chord("Alt+F10").unwrap().1,VK_F10.0 as u32);
    }
    #[test]
    #[ignore="Native hotkey rollback on an unswitched private desktop; requires ZSDESK_NATIVE_TEST_OUTPUT"]
    fn native_search_hotkey_reload_preserves_previous_registration()->Result<()>{
        use std::{ffi::c_void,fs,thread};
        #[link(name="user32")]unsafe extern "system"{
            fn GetThreadDesktop(thread:u32)->*mut c_void;
            fn CreateDesktopW(name:*const u16,device:*const u16,mode:*const c_void,flags:u32,access:u32,security:*const c_void)->*mut c_void;
            fn SetThreadDesktop(desktop:*mut c_void)->i32;
            fn CloseDesktop(desktop:*mut c_void)->i32;
        }
        let root=PathBuf::from(std::env::var_os("ZSDESK_NATIVE_TEST_OUTPUT").context("native output")?).join("hotkey-registration");
        anyhow::ensure!(root.is_absolute(),"absolute fixture required");fs::create_dir_all(&root)?;
        let name:Vec<_>=format!("ZSDesk.Hotkey.{}",std::process::id()).encode_utf16().chain(Some(0)).collect();
        // RegisterHotKey requires WinSta0 (0x800705B3 on a noninteractive
        // window station). Keep this test on an unswitched private desktop
        // with only owned HWNDs and rare chords; never send physical input.
        let original=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
        anyhow::ensure!(!original.is_null()&&unsafe{SetThreadDesktop(original)}!=0,"original desktop unavailable");
        let desktop=unsafe{CreateDesktopW(name.as_ptr(),std::ptr::null(),std::ptr::null(),0,0x000f00ff,std::ptr::null())};
        anyhow::ensure!(!desktop.is_null(),"private desktop unavailable");
        let handle=desktop as usize;let output=root.clone();
        let result=thread::spawn(move||->Result<()>{
            anyhow::ensure!(unsafe{SetThreadDesktop(handle as*mut c_void)}!=0,"private desktop selection failed");
            struct Window(HWND);impl Drop for Window{fn drop(&mut self){for id in [HOTKEY,HOTKEY+1]{let _=unsafe{UnregisterHotKey(Some(self.0),id)};}let _=unsafe{DestroyWindow(self.0)};}}
            let make=||->Result<Window>{Ok(Window(unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),None,WS_POPUP,0,0,1,1,None,None,None,None)}?))};
            let owner=make()?;let blocker=make()?;let probe=make()?;
            let profile=output.join("explorer-session.json");let config=profile.with_file_name("quick-search.json");
            let write=|enabled:bool,hotkey:&str|->Result<()>{fs::write(&config,serde_json::to_vec(&control::Configuration{preferences:zsdesk_core::model::explorer::QuickSearchPreferences{enabled,hotkey:hotkey.into(),start_with_windows:false},startup_command:None})?)?;Ok(())};
            let mut state=State{profile,registered:false,registration_id:HOTKEY,hotkey:String::new(),error:None,persistent:false,start_with_windows:false,resident_integration:false,visible:false,lifetime_check:std::time::Instant::now()};
            write(true,"Ctrl+Alt+Shift+F23")?;let initial=configure(owner.0,&mut state)?;
            let (old_mods,old_key)=chord("Ctrl+Alt+Shift+F23")?;
            let initial_status=serde_json::json!({"stage":"initial-registration","hwnd":owner.0.0 as usize,"modifiers":old_mods.0,"vk":old_key,
                "owner_thread":unsafe{GetWindowThreadProcessId(owner.0,None)},"calling_thread":unsafe{windows::Win32::System::Threading::GetCurrentThreadId()},
                "registered":state.registered,"error":state.error,"physical_input_generated":false});
            fs::write(output.join("registration.current.json"),serde_json::to_vec_pretty(&initial_status)?)?;
            anyhow::ensure!(initial&&state.registered,"initial hotkey registration failed: {initial_status}");
            let (blocked_mods,blocked_key)=chord("Ctrl+Alt+Shift+F24")?;unsafe{RegisterHotKey(Some(blocker.0),HOTKEY+1,blocked_mods,blocked_key)}?;
            write(true,"Ctrl+Alt+Shift+F24")?;configure(owner.0,&mut state)?;
            assert!(state.registered&&state.hotkey=="Ctrl+Alt+Shift+F23"&&state.error.is_some());
            assert!(unsafe{RegisterHotKey(Some(probe.0),HOTKEY,old_mods,old_key)}.is_err(),"old key was lost during rejected replacement");
            write(true,"Ctrl+UnknownKey")?;assert!(configure(owner.0,&mut state).is_err());assert!(state.registered);
            write(false,"Ctrl+Alt+Shift+F24")?;configure(owner.0,&mut state)?;assert!(!state.registered);
            unsafe{RegisterHotKey(Some(probe.0),HOTKEY,old_mods,old_key)}?;
            fs::write(output.join("verification.current.json"),serde_json::to_vec_pretty(&serde_json::json!({"state":"passed","private_desktop":true,"desktop_switched":false,"failed_replacement_preserves_old_key":true,"invalid_preferences_preserve_registration":true,"disable_releases_key":true,"physical_input_generated":false}))?)?;
            Ok(())
        }).join().map_err(|_|anyhow::anyhow!("hotkey test panicked")).and_then(|value|value);
        let restored=unsafe{SetThreadDesktop(original)}!=0;
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(2);
        let closed=loop{if unsafe{CloseDesktop(desktop)}!=0{break true;}if std::time::Instant::now()>=deadline{break false;}std::thread::sleep(std::time::Duration::from_millis(20));};
        result?;anyhow::ensure!(restored&&closed,"private desktop cleanup failed");Ok(())
    }
}
