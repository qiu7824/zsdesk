//! Process-isolated, time-bounded visibility leases for new Explorer windows.
//! This process deliberately does not call Shell COM: a blocked Shell query in
//! the forwarding thread must never strand an invisible source window.
use std::{cell::RefCell,collections::{HashMap,HashSet},io::{BufRead,BufReader,Write},
    path::PathBuf,process::{Child,ChildStdin,Command,Stdio},sync::{Arc,Mutex,OnceLock,
    atomic::{AtomicBool,Ordering},mpsc::{self,Receiver,SyncSender}},thread::{self,JoinHandle},time::{Duration,Instant}};
use anyhow::{ensure,Context,Result};
use serde::{Deserialize,Serialize};
use windows::{core::{BOOL,PWSTR},Win32::{Foundation::{CloseHandle,COLORREF,FILETIME,HANDLE,HWND,LPARAM,WPARAM},
    Security::{GetLengthSid,GetTokenInformation,TokenUser,TOKEN_QUERY,TOKEN_USER},
    System::{SystemInformation::GetTickCount64,Threading::{GetCurrentProcess,GetProcessTimes,OpenProcess,
        OpenProcessToken,QueryFullProcessImageNameW,WaitForSingleObject,PROCESS_ACCESS_RIGHTS,
        PROCESS_NAME_WIN32,PROCESS_QUERY_LIMITED_INFORMATION}},
    UI::{Accessibility::{SetWinEventHook,UnhookWinEvent,HWINEVENTHOOK},
        Input::KeyboardAndMouse::{GetAsyncKeyState,GetLastInputInfo,IsWindowEnabled,LASTINPUTINFO,VK_SHIFT},WindowsAndMessaging::*}}};

pub(super) const LEASE_MS:u64=8000;
// An Explorer jump-list launch can show an empty frame before the Shell
// publishes a folder or creates its first tab. This is only a visual grace
// period. Navigation and close still require a confirmed Shell snapshot.
pub(super) const FIRST_PAINT_MS:u64=1000;
const FRESH_EVENT_MS:u64=120;
pub(super) const WECHAT_PAINT_MS:u64=1500;
pub(super) const CODEX_PAINT_MS:u64=1500;
const ARM_WAIT_MS:u64=20;
pub(super) const PREPARE_MS:u64=4000;
pub(super) const HEARTBEAT_TIMEOUT_MS:u64=LEASE_MS+1000;
const RESCAN_MS:u64=350;
const INITIAL_PREPARE_MS:u64=1250;
const MAX_LEASES:usize=16;
const PROPERTY:windows::core::PCWSTR=windows::core::w!("ZSDesk.ExplorerVisibilityLease.v1");
const CHANGED_STYLE:u32=WS_EX_LAYERED.0|WS_EX_TOOLWINDOW.0|WS_EX_APPWINDOW.0;

#[derive(Clone,Debug,Serialize,Deserialize,PartialEq,Eq)]
pub(super) struct Identity {pub window:isize,pub pid:u32,pub thread:u32,pub created:u64}
impl Identity {pub fn hwnd(&self)->HWND{HWND(self.window as*mut _)}}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub(super) struct Lease {pub id:u64,pub identity:Identity,pub original_style:u32,pub started:u64,pub deadline:u64,pub foreground:bool,pub origin:Origin}
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,Serialize,Deserialize)]
pub(super) enum Origin { #[default] Other, WeChat, Codex, Wps }
impl Origin {
    fn from_exe(name: &std::ffi::OsStr) -> Self {
        let matches = |names: &[&str]| names.iter().any(|candidate| name.eq_ignore_ascii_case(candidate));
        if matches(&["Weixin.exe", "WeChat.exe", "WeChatAppEx.exe"]) { Self::WeChat }
        else if matches(&["Codex.exe"]) { Self::Codex }
        else if matches(&["wps.exe", "et.exe", "wpp.exe", "wpspdf.exe", "wpscloudsvr.exe"]) { Self::Wps }
        else { Self::Other }
    }
}
impl Lease {
    pub fn live_at(&self,now:u64)->bool{now>=self.started&&now<self.deadline&&self.deadline-self.started<=LEASE_MS}
    pub fn paint_budget(&self)->u64{match self.origin{
        Origin::WeChat=>WECHAT_PAINT_MS,Origin::Codex=>CODEX_PAINT_MS,_=>FIRST_PAINT_MS
    }}
}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub(super) enum Event {Prepared(Lease),Hidden(Lease),Restored{lease:u64,reason:String},Closed{lease:u64},Skipped{origin:Origin,reason:String}}
#[derive(Debug,Serialize,Deserialize)]
enum Control {Enable(bool),Heartbeat,Arm(u64),Hide(u64),Restore(u64),Commit(u64),Shutdown}

pub(super) fn now()->u64{unsafe{GetTickCount64()}}
// Sleep is not a stalled coordinator. Existing visibility leases still
// expire on wall ticks, so a suspend can never extend a hidden window.
pub(super) fn awake_ms()->u64{
    #[link(name="kernel32")]
    unsafe extern "system"{fn QueryUnbiasedInterruptTime(ticks:*mut u64)->BOOL;}
    let mut ticks=0;
    if unsafe{QueryUnbiasedInterruptTime(&mut ticks)}.as_bool(){ticks/10_000}else{now()}
}
pub(super) fn shift_down()->bool{(unsafe{GetAsyncKeyState(VK_SHIFT.0 as i32)})<0}
struct Handle(HANDLE);
impl Drop for Handle{fn drop(&mut self){let _=unsafe{CloseHandle(self.0)};}}
fn process_created(process:HANDLE)->Option<u64>{
    let(mut begin,mut end,mut kernel,mut user)=(FILETIME::default(),FILETIME::default(),FILETIME::default(),FILETIME::default());
    unsafe{GetProcessTimes(process,&mut begin,&mut end,&mut kernel,&mut user)}.ok()?;
    Some((u64::from(begin.dwHighDateTime)<<32)|u64::from(begin.dwLowDateTime))
}
fn executable(process:HANDLE)->Option<PathBuf>{
    let mut text=vec![0u16;32768];let mut length=text.len()as u32;
    unsafe{QueryFullProcessImageNameW(process,PROCESS_NAME_WIN32,PWSTR(text.as_mut_ptr()),&mut length)}.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&text[..length as usize])))
}
fn user_sid(process:HANDLE)->Option<Vec<u8>>{
    let mut token=HANDLE::default();unsafe{OpenProcessToken(process,TOKEN_QUERY,&mut token)}.ok()?;let token=Handle(token);
    let mut bytes=0u32;let _=unsafe{GetTokenInformation(token.0,TokenUser,None,0,&mut bytes)};
    if !(1..=65536).contains(&bytes){return None;}
    let mut aligned=vec![0u64;(bytes as usize+7)/8];
    unsafe{GetTokenInformation(token.0,TokenUser,Some(aligned.as_mut_ptr().cast()),bytes,&mut bytes)}.ok()?;
    let user=unsafe{&*aligned.as_ptr().cast::<TOKEN_USER>()};let length=unsafe{GetLengthSid(user.User.Sid)}as usize;
    if !(1..=1024).contains(&length){return None;}
    Some(unsafe{std::slice::from_raw_parts(user.User.Sid.0.cast::<u8>(),length)}.to_vec())
}
fn same_user(process:HANDLE)->bool{
    static SID:OnceLock<Option<Vec<u8>>>=OnceLock::new();
    let own=SID.get_or_init(||user_sid(unsafe{GetCurrentProcess()}));
    own.as_ref().zip(user_sid(process).as_ref()).is_some_and(|(a,b)|a==b)
}
fn class(window:HWND)->String{let mut text=[0u16;128];let length=unsafe{GetClassNameW(window,&mut text)}.max(0)as usize;String::from_utf16_lossy(&text[..length])}
fn root_browser(window:HWND)->bool{
    !window.0.is_null()&&unsafe{IsWindow(Some(window))}.as_bool()&&unsafe{GetAncestor(window,GA_ROOT)}==window
        &&matches!(class(window).as_str(),"CabinetWClass"|"ExploreWClass")
        &&unsafe{GetWindow(window,GW_OWNER)}.is_err()
}
pub(super) fn identity(window:HWND)->Option<Identity>{
    if !root_browser(window){return None;}
    let mut pid=0;let thread=unsafe{GetWindowThreadProcessId(window,Some(&mut pid))};if pid==0||thread==0{return None;}
    let process=Handle(unsafe{OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid)}.ok()?);
    let expected=PathBuf::from(std::env::var_os("SystemRoot")?).join("explorer.exe");
    if !executable(process.0).is_some_and(|path|super::same_path(&path,&expected))||!same_user(process.0){return None;}
    Some(Identity{window:window.0 as isize,pid,thread,created:process_created(process.0)?})
}
pub(super) fn matches_identity(expected:&Identity)->bool{identity(expected.hwnd()).as_ref()==Some(expected)}
fn basic_identity_matches(expected:&Identity)->bool{
    if !root_browser(expected.hwnd()){return false;}
    let mut pid=0;let thread=unsafe{GetWindowThreadProcessId(expected.hwnd(),Some(&mut pid))};
    if pid!=expected.pid||thread!=expected.thread{return false;}
    let Ok(process)=(unsafe{OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid)})else{return false;};let process=Handle(process);
    process_created(process.0)==Some(expected.created)
}
fn has_popup(window:HWND)->bool{
    unsafe{GetWindow(window,GW_ENABLEDPOPUP)}.is_ok_and(|popup|popup!=window&&!popup.0.is_null())
}
fn modal(window:HWND)->bool{
    !unsafe{IsWindowEnabled(window)}.as_bool()||has_popup(window)
}
fn native_tab_count(window:HWND)->usize{
    unsafe extern "system" fn visit(window:HWND,value:LPARAM)->BOOL{
        let slot=match class(window).as_str(){"ShellTabWindowClass"=>Some(0),"FileExplorerTabWindowClass"=>Some(1),_=>None};
        if let Some(index)=slot{unsafe{(*(value.0 as*mut [usize;2]))[index]+=1;}}true.into()
    }
    let mut counts=[0usize;2];let _=unsafe{EnumChildWindows(Some(window),Some(visit),LPARAM((&mut counts as*mut [usize;2])as isize))};
    // Different Shell versions can nest both host classes around one tab.
    counts[0].max(counts[1])
}
fn hidden_style(original:u32)->u32{(original|WS_EX_LAYERED.0|WS_EX_TOOLWINDOW.0)&!WS_EX_APPWINDOW.0}
fn restored_style(current:u32,original:u32)->u32{(current&!CHANGED_STYLE)|(original&CHANGED_STYLE)}
fn refresh_frame(window:HWND){let _=unsafe{SetWindowPos(window,None,0,0,0,0,
    SWP_FRAMECHANGED|SWP_NOMOVE|SWP_NOSIZE|SWP_NOZORDER|SWP_NOACTIVATE|SWP_ASYNCWINDOWPOS)};}
fn marked(lease:&Lease)->bool{unsafe{GetPropW(lease.identity.hwnd(),PROPERTY)}.0 as usize==lease.id as usize}
fn hide(lease:&Lease)->bool{
    let window=lease.identity.hwnd();
    if !matches_identity(&lease.identity)||modal(window)||native_tab_count(window)>1||shift_down(){return false;}
    let current=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32;
    // Existing layered windows may belong to an accessibility/customization
    // tool. Never replace opacity that this application does not own.
    if current&WS_EX_LAYERED.0!=0||current&CHANGED_STYLE!=lease.original_style&CHANGED_STYLE
        ||!unsafe{GetPropW(window,PROPERTY)}.0.is_null(){return false;}
    if unsafe{SetPropW(window,PROPERTY,Some(HANDLE(lease.id as usize as*mut _)))}.is_err(){return false;}
    unsafe{SetWindowLongPtrW(window,GWL_EXSTYLE,hidden_style(current)as isize);}
    if unsafe{SetLayeredWindowAttributes(window,COLORREF(0),0,LWA_ALPHA)}.is_err(){restore(lease);return false;}
    refresh_frame(window);true
}
fn restore(lease:&Lease){
    if !basic_identity_matches(&lease.identity)||!marked(lease){return;}
    let window=lease.identity.hwnd();let current=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32;
    // Preserve unrelated style changes made by Explorer during initialization.
    if current&WS_EX_LAYERED.0!=0{let _=unsafe{SetLayeredWindowAttributes(window,COLORREF(0),255,LWA_ALPHA)};}
    unsafe{SetWindowLongPtrW(window,GWL_EXSTYLE,restored_style(current,lease.original_style)as isize);}
    let _=unsafe{RemovePropW(window,PROPERTY)};refresh_frame(window);
}

pub(super) struct Connection {
    input:Arc<Mutex<Option<ChildStdin>>>,events:Receiver<Event>,leases:Arc<Mutex<HashMap<u64,Lease>>>,
    child:Child,reader:Option<JoinHandle<()>>,
}
impl Connection {
    pub fn spawn()->Result<Self>{
        use std::os::windows::process::CommandExt;
        let parent=std::process::id();let created=process_created(unsafe{GetCurrentProcess()}).context("parent identity")?;
        let mut child=Command::new(std::env::current_exe()?).args(["--explorer-visibility-guard",&parent.to_string(),&created.to_string()])
            .creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let input=Arc::new(Mutex::new(child.stdin.take()));let stdout=child.stdout.take().context("guard output")?;
        let leases=Arc::new(Mutex::new(HashMap::<u64,Lease>::new()));let recovery=leases.clone();

        let recovery_input=input.clone();
        let coordinator=thread::current();
        let(tx,events)=mpsc::channel();
        let reader=thread::Builder::new().name("zsdesk-explorer-lease-recovery".into()).stack_size(256*1024).spawn(move||{
            for line in BufReader::new(stdout).lines(){
                let Ok(line)=line else{break;};if line.len()>65536{break;}
                let Ok(event)=serde_json::from_str::<Event>(&line)else{break;};
                match &event {
                    Event::Skipped{..}=>{},
                    Event::Prepared(lease)=>{
                        if let Ok(mut known)=recovery.lock(){
                            known.insert(lease.id,lease.clone());
                            drop(known);
                            // The independent recovery reader must own a copy
                            // before the guard changes any window styles.
                            let _=send(&recovery_input,&Control::Arm(lease.id));
                        }
                    },
                    Event::Hidden(lease)=>{if let Ok(mut known)=recovery.lock(){known.insert(lease.id,lease.clone());}},
                    Event::Restored{lease,..}|Event::Closed{lease}=>{if let Ok(mut known)=recovery.lock(){known.remove(lease);}},
                }
                if tx.send(event).is_err(){break;}
                coordinator.unpark();
            }
            // The helper can itself fail. This independent reader is never
            // blocked in Shell COM and restores every still-owned lease.
            if let Ok(mut known)=recovery.lock(){for lease in known.values(){restore(lease);}known.clear();}
        })?;
        Ok(Self{input,events,leases,child,reader:Some(reader)})
    }
    pub fn pid(&self)->u32{self.child.id()}
    pub fn enable(&self,enabled:bool)->Result<()>{send(&self.input,&Control::Enable(enabled))}
    pub fn heartbeat(&self)->Result<()>{send(&self.input,&Control::Heartbeat)}
    pub fn events(&self)->Vec<Event>{self.events.try_iter().collect()}
    pub fn active(&self,lease:&Lease)->bool{
        lease.live_at(now())&&self.leases.lock().is_ok_and(|known|known.get(&lease.id).is_some_and(|current|
            current.identity==lease.identity&&current.started==lease.started&&current.deadline==lease.deadline))
    }
    pub fn hide_supported(&self,id:u64)->Result<()>{send(&self.input,&Control::Hide(id))}
    pub fn restore(&self,id:u64){let _=send(&self.input,&Control::Restore(id));}
    pub fn commit(&self,lease:&Lease)->Result<()>{ensure!(self.active(lease),"来源窗口隐藏租约已结束");send(&self.input,&Control::Commit(lease.id))}
    pub fn exited(&mut self)->bool{
        self.reader.as_ref().is_none_or(JoinHandle::is_finished)||self.child.try_wait().ok().flatten().is_some()
    }
}
fn send(input:&Arc<Mutex<Option<ChildStdin>>>,command:&Control)->Result<()>{
    let mut lock=input.lock().map_err(|_|anyhow::anyhow!("guard command lock"))?;let stream=lock.as_mut().context("guard stopped")?;
    serde_json::to_writer(&mut *stream,command)?;stream.write_all(b"\n")?;stream.flush()?;Ok(())
}
impl Drop for Connection {
    fn drop(&mut self){
        let _=send(&self.input,&Control::Shutdown);if let Ok(mut input)=self.input.lock(){input.take();}
        let deadline=Instant::now()+Duration::from_secs(2);
        while self.child.try_wait().ok().flatten().is_none()&&Instant::now()<deadline{thread::sleep(Duration::from_millis(10));}
        if let Ok(mut known)=self.leases.lock(){for lease in known.values(){restore(lease);}known.clear();}
        // Only this connection's owned helper is stopped, after its windows
        // have been restored. Ordinary Explorer processes are never terminated.
        if self.child.try_wait().ok().flatten().is_none(){let _=self.child.kill();let _=self.child.wait();}
        if let Some(reader)=self.reader.take(){let _=reader.join();}
    }
}

fn preparation_live(lease:&Lease,stamp:u64)->bool{stamp>=lease.started&&stamp-lease.started<PREPARE_MS}
fn input_after_start(started:u64,stamp:u64,last_input:u32)->bool{
    // LASTINPUTINFO is a wrapping 32-bit tick; only compare ages within
    // this short preparation, including a preparation spanning the wrap.
    let age=stamp.saturating_sub(started);
    age>INITIAL_PREPARE_MS && u64::from((stamp as u32).wrapping_sub(last_input))<age-INITIAL_PREPARE_MS
}
fn interrupted(lease:&Lease,stamp:u64)->bool{
    if stamp.saturating_sub(lease.started)<=INITIAL_PREPARE_MS||unsafe{GetForegroundWindow()}!=lease.identity.hwnd(){return false;}
    let mut info=LASTINPUTINFO{cbSize:std::mem::size_of::<LASTINPUTINFO>() as u32,..Default::default()};
    unsafe{GetLastInputInfo(&mut info)}.as_bool()&&input_after_start(lease.started,stamp,info.dwTime)
}
type WindowKey=(isize,u32,u32);
fn window_key(window:HWND)->WindowKey{
    let mut pid=0;let tid=unsafe{GetWindowThreadProcessId(window,Some(&mut pid))};
    (window.0 as isize,pid,tid)
}
// The pre-activation foreground is a timing hint only. Never use it as
// authority to navigate, choose a file or close any window. No titles,
// paths or command lines of the launching application are retained.
fn foreground_origin(key:WindowKey)->Origin{
    let (hwnd,pid,_)=key;
    if pid==0 || window_key(HWND(hwnd as *mut _))!=key{return Origin::Other;}
    let Ok(process)=(unsafe{OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid)})else{return Origin::Other;};
    let process=Handle(process);
    executable(process.0).as_deref().and_then(std::path::Path::file_name)
        .map(Origin::from_exe).unwrap_or_default()
}
fn browser_windows()->Vec<WindowKey>{
    // Class-only lookup: no idle Shell COM, folder names or selection reads.
    let mut windows=Vec::new();
    for name in [windows::core::w!("CabinetWClass"),windows::core::w!("ExploreWClass")]{
        let mut previous=None;
        while let Ok(window)=unsafe{FindWindowExW(None,previous,name,None)}{
            previous=Some(window);
            if root_browser(window){windows.push(window_key(window));}
        }
    }
    windows
}
fn missed_show(known:bool,visible:bool,gap:u64)->bool{
    !known&&visible&&gap<=RESCAN_MS*4
}
#[derive(Default,Clone,Copy,PartialEq,Eq)]
enum Paint {#[default] Pending, Armed, Masked, Released}
struct Entry{lease:Lease,paint:Paint,hidden:bool,closing:bool}
impl Entry {
    fn masking(&self)->bool{self.hidden||self.paint==Paint::Masked}
    fn preview(&mut self,stamp:u64) {
        if self.hidden||self.paint!=Paint::Armed||stamp.saturating_sub(self.lease.started)>=self.lease.paint_budget(){return;}
        let tabs=native_tab_count(self.lease.identity.hwnd());
        if !preview_eligible(tabs){return;}
        // Zero tab hosts is also normal on Explorer versions without tabs.
        // hide() independently checks identity, owner, modal state and Shift.
        if hide(&self.lease){self.paint=Paint::Masked;}
    }
    fn release_preview(&mut self,stamp:u64){
        if !self.hidden && self.paint==Paint::Masked && stamp.saturating_sub(self.lease.started)>=self.lease.paint_budget() {
            restore(&self.lease);
            self.paint=Paint::Released;
        }
    }
}
fn preview_eligible(tabs:usize)->bool{tabs<=1}
impl Paint {
    // A delayed notification or periodic rescan can discover an Explorer
    // window that has already been visible. Skip speculative masking then.
    fn at_discovery(event_tick:Option<u32>,stamp:u32)->Self{
        if event_tick.is_some_and(|tick|u64::from(stamp.wrapping_sub(tick))<FRESH_EVENT_MS){
            Self::Pending
        }else{Self::Released}
    }
}
// During startup a frame can be disabled at its first SHOW, even with
// no modal dialog. Give only that new, unmodified frame a short retry.
const STARTUP_RETRY_MS:u64=1000;
#[derive(Clone,Copy)]
struct Starting { since:u64, origin:Origin }
impl Starting {
    fn live(self,stamp:u64,last_input:Option<u32>)->bool {
        let age=stamp.saturating_sub(self.since);
        age<STARTUP_RETRY_MS && !last_input.is_some_and(|tick|
            u64::from((stamp as u32).wrapping_sub(tick))<age)
    }
}
struct Watcher{enabled:bool,heartbeat:u64,last_scan:u64,foreground:WindowKey,known:HashSet<WindowKey>,
    starting:HashMap<WindowKey,Starting>,entries:HashMap<u64,Entry>,serial:u64,output:SyncSender<Event>}
thread_local!{
    static WATCHER:RefCell<Option<Watcher>>=const{RefCell::new(None)};
    static COMMANDS:RefCell<Option<Receiver<Control>>>=const{RefCell::new(None)};
}
fn process_commands()->bool{
    let Some(values)=COMMANDS.with(|slot|slot.borrow().as_ref().map(|rx|rx.try_iter().collect::<Vec<_>>())) else{return false;};
    for value in values{let running=WATCHER.with(|slot|slot.borrow_mut().as_mut().is_some_and(|watcher|watcher.command(value)));if !running{return false;}}true
}
unsafe extern "system" fn early_message(window:HWND,message:u32,wp:WPARAM,lp:LPARAM)->windows::Win32::Foundation::LRESULT{
    if message!=crate::early_window_hook::MESSAGE{return unsafe{DefWindowProcW(window,message,wp,lp)};}
    let source=HWND(wp.0 as*mut _);
    let pending=WATCHER.with(|slot|{
        let mut slot=slot.try_borrow_mut().ok()?;
        let watcher=slot.as_mut()?;
        watcher.observe(EVENT_OBJECT_SHOW,source,Paint::Pending);
        watcher.entries.values().find(|e|e.lease.identity.hwnd()==source && !e.masking()
            && e.paint!=Paint::Released && now().saturating_sub(e.lease.started)<e.lease.paint_budget())
            .map(|e|e.lease.id)
    });
    // Do not wait for Shell COM on a show callback.
    if let Some(id)=pending.filter(|_|preview_eligible(native_tab_count(source))){
        let until=Instant::now()+Duration::from_millis(ARM_WAIT_MS);
        while Instant::now()<until {
            let waiting=WATCHER.with(|slot|{
                let Ok(mut slot)=slot.try_borrow_mut()else{return false;};
                let Some(entry)=slot.as_mut().and_then(|watcher|watcher.entries.get_mut(&id))else{return false;};
                if entry.hidden||entry.paint==Paint::Released{return false;}
                if entry.paint==Paint::Pending{return true;}
                entry.preview(now());
                false
            });
            if !waiting { break; }
            // Wake on the actual recovery acknowledgement. A one-millisecond
            // Sleep can otherwise consume almost the entire first-paint budget.
            let command = COMMANDS.with(|slot| slot.borrow().as_ref()
                .and_then(|rx| rx.recv_timeout(until.saturating_duration_since(Instant::now())).ok()));
            let Some(command) = command else { break; };
            if matches!(command, Control::Shutdown) {
                // Let the main loop handle shutdown, even during a show callback.
                WATCHER.with(|slot| { if let Some(watcher) = slot.borrow_mut().as_mut() {
                    watcher.enable(false);
                }});
                COMMANDS.with(|slot| { slot.borrow_mut().take(); });
                break;
            }
            if !WATCHER.with(|slot|slot.borrow_mut().as_mut().is_some_and(|w|w.command(command))) { break; }
        }
    }
    windows::Win32::Foundation::LRESULT(0)
}
impl Watcher {
    fn emit(&self,event:Event)->bool{self.output.try_send(event).is_ok()}
    fn enable(&mut self,enabled:bool){
        self.heartbeat=awake_ms();if self.enabled==enabled{return;}self.restore_all("disabled");self.known.clear();self.starting.clear();self.enabled=enabled;
        if enabled{self.known.extend(browser_windows());self.last_scan=now();self.foreground=window_key(unsafe{GetForegroundWindow()});}
    }
    fn reconcile(&mut self,stamp:u64){
        let gap=stamp.saturating_sub(self.last_scan);
        if !self.enabled||gap<RESCAN_MS{return;}
        self.last_scan=stamp;
        // SHOW and foreground notifications are best effort. Never reinterpret
        // a pre-existing window, a bypassed one, or a resume gap as a new open.
        for key in browser_windows(){
            let window=HWND(key.0 as *mut _);
            if missed_show(self.known.contains(&key),unsafe{IsWindowVisible(window)}.as_bool(),gap){
                self.observe(EVENT_OBJECT_SHOW,window,Paint::at_discovery(None,stamp as u32));
            }else if gap>RESCAN_MS*4{self.starting.remove(&key);self.known.insert(key);}
        }
    }
    fn observe(&mut self,event:u32,window:HWND,paint:Paint){
        let key=window.0 as isize;
        if event==EVENT_OBJECT_DESTROY{
            self.known.retain(|(handle,_,_)|*handle!=key);
            self.starting.retain(|(handle,_,_),_|*handle!=key);
            let ids:Vec<_>=self.entries.iter().filter_map(|(id,e)|(e.lease.identity.window==key).then_some(*id)).collect();
            for id in ids{if let Some(entry)=self.entries.remove(&id){let _=self.emit(if entry.closing{Event::Closed{lease:id}}else{Event::Restored{lease:id,reason:"source-closed".into()}});}}return;
        }
        if !self.enabled||!root_browser(window){return;}
        if let Some((id,lease,hidden,masking))=self.entries.iter().find_map(|(id,entry)|(entry.lease.identity.window==key)
            .then_some((*id,entry.lease.clone(),entry.hidden,entry.masking()))){
            if !(if hidden{lease.live_at(now())}else{preparation_live(&lease,now())})||shift_down()||modal(window)||native_tab_count(window)>1{self.remove(id,"source-changed");}
            else if masking&&event==EVENT_OBJECT_SHOW&&marked(&lease){
                let current=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32;
                unsafe{SetWindowLongPtrW(window,GWL_EXSTYLE,hidden_style(current)as isize);}
                if unsafe{SetLayeredWindowAttributes(window,COLORREF(0),0,LWA_ALPHA)}.is_err(){self.remove(id,"visibility-lost");}
                else{refresh_frame(window);}
            }return;
        }
        let (_,pid,tid)=window_key(window);
        let frame=(key,pid,tid);
        if self.known.contains(&frame){self.starting.remove(&frame);return;}
        let retry=self.starting.remove(&frame);
        let stamp=now();
        let active=unsafe{GetForegroundWindow()};
        let origin=retry.map(|pending|pending.origin).unwrap_or_else(||{
            let previous=if active==window || active.0.is_null(){self.foreground}else{window_key(active)};
            if previous.1!=pid {foreground_origin(previous)} else {Origin::Other}
        });
        let skip=|watcher:&mut Self,reason:&str|{
            watcher.known.insert(frame);
            let _=watcher.emit(Event::Skipped{origin,reason:reason.to_owned()});
        };
        // Always honor intentional bypass, an active dialog, or multiple
        // tabs. Never promote a previously used Explorer window on focus.
        if shift_down(){return skip(self,"shift");}
        if self.entries.len()>=MAX_LEASES{return skip(self,"capacity");}
        if has_popup(window){return skip(self,"popup");}
        if native_tab_count(window)>1{return skip(self,"multiple-tabs");}
        if let Some(starting)=retry{
            let mut info=LASTINPUTINFO{cbSize:std::mem::size_of::<LASTINPUTINFO>() as u32,..Default::default()};
            let input=unsafe{GetLastInputInfo(&mut info)}.as_bool().then_some(info.dwTime);
            if !starting.live(stamp,input){return skip(self,"startup-timeout-or-input");}
        }
        let original_style=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32;
        // A third party can own window opacity. Never change its styles.
        if original_style&WS_EX_LAYERED.0!=0{return skip(self,"existing-layered-window");}
        let Some(identity)=identity(window).filter(|_|unsafe{IsWindowEnabled(window)}.as_bool()) else {
            if self.starting.len()>=MAX_LEASES{return skip(self,"startup-capacity");}
            self.starting.insert(frame,retry.unwrap_or(Starting{since:stamp,origin}));
            return;
        };
        self.known.insert(frame);
        self.serial=self.serial.wrapping_add(1).max(1);
        let paint=if retry.is_some(){Paint::Released}else{paint};
        let lease=Lease{id:self.serial,identity,original_style,started:stamp,deadline:stamp.saturating_add(LEASE_MS),foreground:active==window,origin};
        if self.emit(Event::Prepared(lease.clone())){self.entries.insert(lease.id,Entry{lease,paint,hidden:false,closing:false});}
    }
    fn command(&mut self,command:Control)->bool{
        match command {
            Control::Enable(enabled)=>self.enable(enabled),
            Control::Heartbeat=>self.heartbeat=awake_ms(),
            Control::Arm(id)=>{
                if let Some(entry)=self.entries.get_mut(&id){
                    if entry.paint==Paint::Pending{
                        entry.paint=Paint::Armed;
                        // A foreground WinEvent may arrive without a synchronous
                        // show callback. Limit the fallback to the same new frame.
                        let stamp=now();
                        if stamp.saturating_sub(entry.lease.started)<FRESH_EVENT_MS{entry.preview(stamp);}
                    }
                }
            }
            Control::Hide(id)=>{
                let Some(entry)=self.entries.get_mut(&id)else{return true;};
                if entry.hidden||!self.enabled{return true;}
                let stamp=now();
                if !preparation_live(&entry.lease,stamp)||interrupted(&entry.lease,stamp){self.remove(id,"preparation-expired");return true;}
                // Promoting a first-paint mask must not renew its clock.
                let accepted=if entry.paint==Paint::Masked{
                    marked(&entry.lease)&&matches_identity(&entry.lease.identity)
                        &&!modal(entry.lease.identity.hwnd())&&native_tab_count(entry.lease.identity.hwnd())<=1&&!shift_down()
                }else{
                    entry.lease.started=stamp;entry.lease.deadline=stamp.saturating_add(LEASE_MS);
                    hide(&entry.lease)
                };
                if accepted{entry.hidden=true;let event=Event::Hidden(entry.lease.clone());
                    if !self.emit(event){self.remove(id,"event-channel-full");}}
                else{
                    // Never retry a visible ineligible window on a later scan.
                    self.remove(id,"ineligible");
                }
            },
            Control::Restore(id)=>self.remove(id,"forwarding-cancelled"),
            Control::Commit(id)=>{
                let Some(entry)=self.entries.get_mut(&id)else{return true;};let window=entry.lease.identity.hwnd();
                // A late COM reply is insufficient: the guard must still own
                // the exact live lease when the close is dispatched.
                if !entry.hidden||entry.closing||!entry.lease.live_at(now())||!marked(&entry.lease)
                    ||!matches_identity(&entry.lease.identity)||modal(window)||native_tab_count(window)>1||shift_down(){self.remove(id,"commit-expired-or-changed");return true;}
                // Do not enqueue a posted close which could survive a restored
                // lease. A synchronous attempt consumes only its remaining
                // budget and is made after the UI confirmed the latest selection.
                let budget=entry.lease.deadline.saturating_sub(now()).min(200)as u32;
                if budget==0{self.remove(id,"close-expired");return true;}
                use windows::Win32::Foundation::{GetLastError,SetLastError,ERROR_SUCCESS,ERROR_TIMEOUT};
                unsafe { SetLastError(ERROR_SUCCESS); }
                let accepted=unsafe{SendMessageTimeoutW(window,WM_CLOSE,WPARAM(0),LPARAM(0),SMTO_ABORTIFHUNG|SMTO_BLOCK,budget,None)}.0!=0;
                let timed_out=!accepted && unsafe{GetLastError()}==ERROR_TIMEOUT;
                if !basic_identity_matches(&entry.lease.identity){self.entries.remove(&id);let _=self.emit(Event::Closed{lease:id});}
                else if accepted{entry.closing=true;}
                else if timed_out {
                    // Explorer may still be processing the one verified WM_CLOSE.
                    // Let the destroy event arrive without resending or extending the lease.
                    entry.closing=true;
                    entry.lease.deadline=entry.lease.deadline.min(now().saturating_add(350));
                }
                else{self.remove(id,"close-not-accepted");}
            },
            Control::Shutdown=>{self.restore_all("shutdown");return false;},
        }true
    }
    fn remove(&mut self,id:u64,reason:&str){if let Some(entry)=self.entries.remove(&id){restore(&entry.lease);let _=self.emit(Event::Restored{lease:id,reason:reason.into()});}}
    fn restore_all(&mut self,reason:&str){let ids:Vec<_>=self.entries.keys().copied().collect();for id in ids{self.remove(id,reason);}}
    fn expire(&mut self){
        let stamp=now();
        if !self.starting.is_empty(){
            let deferred:Vec<_>=self.starting.iter().map(|(k,v)|(*k,*v)).collect();
            for (frame,start) in deferred{
                let window=HWND(frame.0 as *mut _);
                if window_key(window)!=frame || !root_browser(window){self.starting.remove(&frame);continue;}
                if !start.live(stamp,None) || shift_down() || unsafe{IsWindowEnabled(window)}.as_bool(){
                    self.observe(EVENT_OBJECT_SHOW,window,Paint::Released);
                }
            }
        }
        for entry in self.entries.values_mut(){entry.release_preview(stamp);}
        let ids:Vec<_>=self.entries.iter().filter_map(|(id,entry)|
            (!(if entry.hidden{entry.lease.live_at(stamp)}else{preparation_live(&entry.lease,stamp)&&!interrupted(&entry.lease,stamp)})||!basic_identity_matches(&entry.lease.identity)||shift_down()
                ||modal(entry.lease.identity.hwnd())||native_tab_count(entry.lease.identity.hwnd())>1).then_some(*id)).collect();
        for id in ids{
            if self.entries.get(&id).is_some_and(|e|e.closing&&!basic_identity_matches(&e.lease.identity)) {
                self.entries.remove(&id);
                let _=self.emit(Event::Closed{lease:id});
            } else {
                self.remove(id,"lease-expired-or-interrupted");
            }
        }
        self.known.retain(|(handle,pid,tid)|{
            let window=HWND(*handle as*mut _);let mut current=0;let thread=unsafe{GetWindowThreadProcessId(window,Some(&mut current))};
            current==*pid&&thread==*tid&&unsafe{IsWindow(Some(window))}.as_bool()
        });
    }
}
unsafe extern "system" fn event_hook(_:HWINEVENTHOOK,event:u32,window:HWND,object:i32,child:i32,_:u32,tick:u32){
    if object!=OBJID_WINDOW.0||child!=0{return;}
    WATCHER.with(|slot|{if let Ok(mut slot)=slot.try_borrow_mut(){if let Some(watcher)=slot.as_mut(){
        watcher.observe(event,window,Paint::at_discovery(Some(tick),now() as u32));
        if event==EVENT_SYSTEM_FOREGROUND&&!window.0.is_null(){watcher.foreground=window_key(window);}
    }}});
}

pub(super) fn run_if_requested()->Option<Result<()>>{
    if std::env::args_os().nth(1).as_deref()!=Some(std::ffi::OsStr::new("--explorer-visibility-guard")){return None;}
    Some(run_guard())
}
fn run_guard()->Result<()>{
    let pid:u32=std::env::args().nth(2).context("parent pid")?.parse()?;
    let created:u64=std::env::args().nth(3).context("parent creation")?.parse()?;
    let parent=Handle(unsafe{OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|PROCESS_ACCESS_RIGHTS(0x00100000),false,pid)}?);
    ensure!(process_created(parent.0)==Some(created)&&same_user(parent.0)
        &&executable(parent.0).is_some_and(|path|std::env::current_exe().is_ok_and(|own|super::same_path(&path,&own))),"visibility guard parent mismatch");
    let(tx,commands)=mpsc::channel();let disconnected=Arc::new(AtomicBool::new(false));let input_dead=disconnected.clone();
    let guard_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    // Create the queue before the input thread can post its first wakeup.
    let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
    thread::Builder::new().name("zsdesk-explorer-guard-input".into()).stack_size(128*1024).spawn(move||{
        for line in std::io::stdin().lock().lines(){let Ok(line)=line else{break;};if line.len()>4096{break;}
            let Ok(command)=serde_json::from_str::<Control>(&line)else{break;};if tx.send(command).is_err(){break;}
            let _ = unsafe { PostThreadMessageW(guard_thread, WM_NULL, WPARAM(0), LPARAM(0)) };
        }
        input_dead.store(true,Ordering::Release);
    })?;
    let(output,events)=mpsc::sync_channel::<Event>(128);let output_dead=disconnected.clone();
    thread::Builder::new().name("zsdesk-explorer-guard-output".into()).stack_size(128*1024).spawn(move||{
        let mut stream=std::io::stdout().lock();for event in events{if serde_json::to_writer(&mut stream,&event).is_err()
            ||stream.write_all(b"\n").is_err()||stream.flush().is_err(){break;}}output_dead.store(true,Ordering::Release);
    })?;
    WATCHER.with(|slot|*slot.borrow_mut()=Some(Watcher{enabled:false,heartbeat:awake_ms(),starting:HashMap::new(),last_scan:0,foreground:(0,0,0),known:HashSet::new(),entries:HashMap::new(),serial:1,output}));
    COMMANDS.with(|slot|*slot.borrow_mut()=Some(commands));
    struct Hooks(Vec<HWINEVENTHOOK>);impl Drop for Hooks{fn drop(&mut self){for hook in self.0.drain(..){unsafe{let _=UnhookWinEvent(hook);}}}}
    struct Recovery;impl Drop for Recovery{fn drop(&mut self){WATCHER.with(|slot|{if let Some(mut watcher)=slot.borrow_mut().take(){watcher.restore_all("guard-exit");}});}}
    let _recovery=Recovery;let mut hooks=Hooks(Vec::new());
    // Out-of-context events and reconciliation still work without the
    // optional early notification (e.g. during an application upgrade).
    let _early=crate::early_window_hook::Hook::install(windows::core::w!("ZSDesk.EarlyExplorer.Guard"),Some(early_message),true).ok();
    for event in [EVENT_SYSTEM_FOREGROUND,EVENT_OBJECT_SHOW,EVENT_OBJECT_DESTROY]{
        let hook=unsafe{SetWinEventHook(event,event,None,Some(event_hook),0,0,WINEVENT_OUTOFCONTEXT|WINEVENT_SKIPOWNPROCESS)};
        if !hook.0.is_null(){hooks.0.push(hook);}
    }
    while !disconnected.load(Ordering::Acquire)&&unsafe{WaitForSingleObject(parent.0,0)}==windows::Win32::Foundation::WAIT_TIMEOUT{
        if !process_commands(){break;}
        let mut message=MSG::default();for _ in 0..256{
            if !unsafe{PeekMessageW(&mut message,None,0,0,PM_REMOVE)}.as_bool(){break;}
            unsafe{let _=TranslateMessage(&message);DispatchMessageW(&message);}
        }
        let healthy=WATCHER.with(|slot|{if let Some(watcher)=slot.borrow_mut().as_mut(){watcher.expire();
            let stamp=now();let live=!watcher.enabled||awake_ms().saturating_sub(watcher.heartbeat)<HEARTBEAT_TIMEOUT_MS;
            if live{watcher.reconcile(stamp);} live
        }else{false}});
        // A live host can still have a stuck coordinator. Stop intercepting
        // new windows until that coordinator returns and establishes a new
        // guarded connection; already-hidden windows have a fixed deadline.
        if !healthy{break;}
        // Wake for pre-show messages, WinEvents and control packets. Keep a
        // short bounded timeout for lease expiry and parent liveness.
        let wait=WATCHER.with(|slot|if slot.borrow().as_ref().is_some_and(|w|w.entries.is_empty()&&w.starting.is_empty()){150}else{15});
        unsafe { MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE); }
    }
    Ok(())
}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn origin_is_an_exact_executable_timing_hint(){
        for (name, origin) in [("WEIXIN.EXE", Origin::WeChat),("WeChat.exe",Origin::WeChat),
            ("Codex.exe",Origin::Codex),("WPS.exe",Origin::Wps),("et.exe",Origin::Wps),
            ("wpp.exe",Origin::Wps),("wpspdf.exe",Origin::Wps)] {
            assert_eq!(Origin::from_exe(std::ffi::OsStr::new(name)), origin);
        }
        for name in ["Codex-helper.exe","explorer.exe","NotWeixin.exe","WeChat.exe.bak","wps-update.exe"]{
            assert_eq!(Origin::from_exe(std::ffi::OsStr::new(name)), Origin::Other);
        }
    }
    #[test]fn deferred_startup_preserves_the_first_deadline_and_honors_user_input(){
        let start=Starting{since:u32::MAX as u64-150,origin:Origin::WeChat};
        assert!(start.live(start.since+600,Some((start.since-10)as u32)));
        assert!(!start.live(start.since+600,Some((start.since+40)as u32)));
        assert!(!start.live(start.since+STARTUP_RETRY_MS,None));
        assert!(!start.live(start.since+86_400_000,None));
        assert!(awake_ms()<=now()+100);
    }
    #[test]fn jump_list_frames_do_not_require_a_tab_or_wechat_origin(){
        assert!(preview_eligible(0));
        assert!(preview_eligible(1));
        assert!(!preview_eligible(2));
        assert!(!preview_eligible(usize::MAX));
        assert!(Paint::at_discovery(Some(10),11)==Paint::Pending);
        assert!(Paint::at_discovery(Some(u32::MAX-10),20)==Paint::Pending);
        assert!(Paint::at_discovery(Some(100),220)==Paint::Released);
        assert!(Paint::at_discovery(None,0)==Paint::Released);
        assert!(FIRST_PAINT_MS<INITIAL_PREPARE_MS);
    }
    #[test]fn recovery_only_admits_unseen_visible_windows_during_continuous_monitoring(){
        assert!(missed_show(false,true,RESCAN_MS));
        assert!(!missed_show(true,true,RESCAN_MS));
        assert!(!missed_show(false,false,RESCAN_MS));
        assert!(!missed_show(false,true,86_400_000));
        assert!(!missed_show(true,true,86_400_000));
    }
    #[test]fn slow_visible_preparation_is_bounded_and_respects_input_across_tick_wrap(){
        let start=u64::from(u32::MAX)-1400;
        let lease=Lease{id:1,identity:Identity{window:1,pid:1,thread:1,created:1},original_style:0,
            started:start,deadline:start+LEASE_MS,foreground:false,origin:Origin::Other};
        assert!(preparation_live(&lease,start+2000));
        assert!(!preparation_live(&lease,start+PREPARE_MS));
        assert!(!input_after_start(start,start+2000,(start-100) as u32));
        assert!(!input_after_start(start,start+2000,(start+1000) as u32));
        assert!(input_after_start(start,start+2000,(start+1500) as u32));
    }
    #[test]fn absolute_lease_deadline_cannot_be_extended_by_late_results(){
        let lease=Lease{id:1,identity:Identity{window:1,pid:1,thread:1,created:1},original_style:0,started:100,deadline:900,foreground:false,origin:Origin::Other};
        assert!(lease.live_at(100));assert!(lease.live_at(899));assert!(!lease.live_at(900));assert!(!lease.live_at(99));
        let invalid=Lease{deadline:100+LEASE_MS+1,..lease};assert!(!invalid.live_at(100));
    }
    #[test]fn restoring_visibility_preserves_unrelated_shell_style_changes(){
        let original=WS_EX_APPWINDOW.0|WS_EX_WINDOWEDGE.0;
        let hidden=hidden_style(original);assert_eq!(hidden&WS_EX_APPWINDOW.0,0);assert_ne!(hidden&WS_EX_LAYERED.0,0);
        let changed=(hidden&!WS_EX_WINDOWEDGE.0)|WS_EX_LAYOUTRTL.0;
        assert_eq!(restored_style(changed,original),WS_EX_APPWINDOW.0|WS_EX_LAYOUTRTL.0);
    }
    #[test]
    #[ignore="Hidden process-owned synthetic window; no Explorer windows or input"]
    fn native_expired_visibility_lease_restores_styles_and_rejects_late_commit()->Result<()>{
        use windows::Win32::{Foundation::HINSTANCE,System::LibraryLoader::GetModuleHandleW};
        unsafe extern "system" fn window_proc(window:HWND,message:u32,wp:WPARAM,lp:LPARAM)->windows::Win32::Foundation::LRESULT{
            unsafe{DefWindowProcW(window,message,wp,lp)}
        }
        let instance=HINSTANCE(unsafe{GetModuleHandleW(None)}?.0);let name=windows::core::w!("CabinetWClass");
        let class=WNDCLASSW{hInstance:instance,lpszClassName:name,lpfnWndProc:Some(window_proc),..Default::default()};
        ensure!(unsafe{RegisterClassW(&class)}!=0,"synthetic class registration");
        struct Class(HINSTANCE);impl Drop for Class{fn drop(&mut self){let _=unsafe{UnregisterClassW(windows::core::w!("CabinetWClass"),Some(self.0))};}}
        let _class=Class(instance);
        let window=unsafe{CreateWindowExW(WS_EX_APPWINDOW,name,windows::core::w!("visibility recovery fixture"),WS_OVERLAPPEDWINDOW,
            -30000,-30000,320,200,None,None,Some(instance),None)}?;
        struct Window(HWND);impl Drop for Window{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}
        let _window=Window(window);ensure!(!unsafe{IsWindowVisible(window)}.as_bool(),"test must remain hidden");
        let mut pid=0;let thread=unsafe{GetWindowThreadProcessId(window,Some(&mut pid))};ensure!(pid==std::process::id(),"test owns only its process window");
        let original=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32;
        let stamp=now();let lease=Lease{id:42,identity:Identity{window:window.0 as isize,pid,thread,
            created:process_created(unsafe{GetCurrentProcess()}).context("test process time")?},original_style:original,
            started:stamp.saturating_sub(LEASE_MS),deadline:stamp,foreground:false,origin:Origin::Other};
        // Install the lease only on this synthetic window. Production capture
        // still requires the signed-in user's real system Explorer executable.
        unsafe{SetPropW(window,PROPERTY,Some(HANDLE(lease.id as usize as*mut _)))?;
            SetWindowLongPtrW(window,GWL_EXSTYLE,hidden_style(original)as isize);
            SetLayeredWindowAttributes(window,COLORREF(0),0,LWA_ALPHA)?;}
        let(tx,rx)=mpsc::sync_channel(8);let mut watcher=Watcher{enabled:true,heartbeat:awake_ms(),starting:HashMap::new(),last_scan:0,foreground:(0,0,0),known:HashSet::new(),
            entries:HashMap::from([(lease.id,Entry{lease:lease.clone(),paint:Paint::Released,hidden:true,closing:false})]),serial:42,output:tx};
        watcher.expire();assert!(watcher.entries.is_empty());assert!(matches!(rx.try_recv(),Ok(Event::Restored{lease:42,..})));
        assert_eq!(unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32&CHANGED_STYLE,original&CHANGED_STYLE);
        assert!(!marked(&lease));assert!(watcher.command(Control::Commit(42)));
        assert!(unsafe{IsWindow(Some(window))}.as_bool(),"late commit closed a recovered window");
        // No confirmed destination: the short mask must expire independently.
        ensure!(native_tab_count(window)==0,"expected a bare Explorer frame");
        for (id,origin,budget) in [(43,Origin::Other,1000),(44,Origin::WeChat,1500),(45,Origin::Codex,1500),(46,Origin::Wps,1000)]{
            let preview=Lease{id,started:stamp,deadline:stamp+LEASE_MS,origin,..lease.clone()};
            assert_eq!(preview.paint_budget(),budget);
            unsafe{SetPropW(window,PROPERTY,Some(HANDLE(preview.id as usize as*mut _)))?;
                SetWindowLongPtrW(window,GWL_EXSTYLE,hidden_style(original)as isize);
                SetLayeredWindowAttributes(window,COLORREF(0),0,LWA_ALPHA)?;}
            let mut entry=Entry{lease:preview.clone(),paint:Paint::Masked,hidden:false,closing:false};
            for elapsed in [299,300,343,562,594,859,budget-1]{
                entry.release_preview(stamp+elapsed);
                ensure!(marked(&preview),"first paint mask released at {elapsed}ms");
            }
            entry.release_preview(stamp+budget);
            ensure!(!marked(&preview)&&!entry.masking(),"unconfirmed preview not released");
            ensure!(unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)}as u32&CHANGED_STYLE==original&CHANGED_STYLE,"preview changed flags");
            watcher.entries.insert(id,entry);
            assert!(watcher.command(Control::Commit(id)));
        }
        ensure!(unsafe{IsWindow(Some(window))}.as_bool(),"preview closed an unverified window");
        assert!(!unsafe{IsWindowVisible(window)}.as_bool(),"synthetic test window became visible");
        Ok(())
    }
}
