//! One application host per profile. Each native UI keeps its own STA/thread.
use std::{cell::{Cell,RefCell},collections::VecDeque,ffi::OsString,path::{Path,PathBuf},sync::{mpsc,OnceLock},thread,time::{Duration,Instant}};
use anyhow::{bail,Context,Result};
use serde::{Deserialize,Serialize};
use windows::{core::{w,PCWSTR},Win32::{Foundation::{CloseHandle,GetLastError,HANDLE,HWND,LPARAM,LRESULT,WPARAM,ERROR_ALREADY_EXISTS},System::{DataExchange::COPYDATASTRUCT,LibraryLoader::GetModuleHandleW,Threading::CreateMutexW},UI::WindowsAndMessaging::*}};

const CLASS:PCWSTR=w!("ZSDesk.Native.Runtime");
const MAGIC:usize=0x5a535254;
const WAKE:u32=WM_APP+110;
const DONE:u32=WM_APP+111;
const POOL_WAKE:u32=WM_APP+112;
const REFRESH_TRAY:u32=WM_APP+113;
static EXIT_REQUESTED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
// A pool job can merely forward an open to another window. Only a completed
// file-window loop can opt this profile into stopping its resident listeners.
thread_local! {
    static FILE_WINDOW_CLOSED: Cell<bool> = const { Cell::new(false) };
    static RECOVERING: Cell<bool> = const { Cell::new(false) };
}
pub(crate) fn recovering_open() -> bool { RECOVERING.get() }
pub(crate) fn file_window_closed() { FILE_WINDOW_CLOSED.set(true); }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Background { Owned, Idle, ExitAfterClose }
fn background_state(file_work: bool, desktop: bool, resident: bool, exit_after_close: bool) -> Background {
    if file_work || desktop { Background::Owned }
    else if exit_after_close { Background::ExitAfterClose }
    else if resident { Background::Owned }
    else { Background::Idle }
}
static WINDOW_BACKGROUND:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(Background::Owned as u8);
static WINDOW_BACKGROUND_STOPPED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
fn can_stop_background(mode: u8, window_scoped: bool, dialog_busy: bool) -> bool {
    !dialog_busy && (mode == Background::ExitAfterClose as u8 || (mode == Background::Idle as u8 && window_scoped))
}
pub(crate) fn stop_unowned_background(window_scoped: bool)->bool{
    use std::sync::atomic::Ordering;
    if !can_stop_background(WINDOW_BACKGROUND.load(Ordering::Acquire), window_scoped, crate::file_dialog_takeover::has_active_dialog()){return false;}
    WINDOW_BACKGROUND_STOPPED.store(true,Ordering::Release);true
}
pub fn exiting()->bool{EXIT_REQUESTED.load(std::sync::atomic::Ordering::Acquire)}
pub fn refresh_tray(){if let Some((_,window,_))=LOCAL.get(){let _=unsafe{PostMessageW(Some(HWND(*window as*mut _)),REFRESH_TRAY,WPARAM(0),LPARAM(0))};}}
const MAX_PACKET:usize=128*1024;
const MAX_WINDOW_THREADS:usize=16;
const MAX_IDLE_WINDOW_THREADS:usize=1;
const WINDOW_IDLE_TIMEOUT:Duration=Duration::from_secs(10);
fn idle_retirees(mut idle:Vec<(usize,Duration)>)->Vec<usize>{
    idle.sort_by_key(|(_,age)|*age);
    idle.into_iter().enumerate().filter_map(|(rank,(index,age))|(rank>=MAX_IDLE_WINDOW_THREADS||age>=WINDOW_IDLE_TIMEOUT).then_some(index)).collect()
}
const MAX_QUEUED_WINDOWS:usize=64;
static LOCAL:OnceLock<(PathBuf,isize,mpsc::Sender<Notice>)>=OnceLock::new();

// A closing file window can return only its still-undelivered launches.
// Send before WindowReturned on this same channel so an idle host cannot
// terminate between the close and its pending work.
pub(crate) fn recover_opens(profile:&Path, requests:Vec<Vec<OsString>>) {
    if requests.is_empty() || exiting() { return; }
    if let Some((owned,window,tx))=LOCAL.get(){
        if crate::explorer_forwarder::same_path(profile,owned) {
            notify(*window,tx,Notice::Recover(requests));
        }
    }
}
#[derive(Serialize,Deserialize)]
struct Request{args:Vec<OsString>}
struct Ingress{profile:PathBuf,tx:mpsc::SyncSender<Request>,accepting:Cell<bool>,tray:RefCell<crate::explorer_tray::Tray>,quit:Cell<bool>}
struct Kernel(HANDLE);
impl Drop for Kernel{fn drop(&mut self){let _=unsafe{CloseHandle(self.0)};}}
struct HostWindow(HWND);
impl Drop for HostWindow{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}
struct Apartment;
impl Drop for Apartment{fn drop(&mut self){unsafe{windows::Win32::System::Ole::OleUninitialize();}}}
fn wide(value:&str)->Vec<u16>{value.encode_utf16().chain(Some(0)).collect()}
fn property(profile:&Path)->Vec<u16>{wide(&format!("Local\\ZSDesk.Runtime.{}",crate::quick_search::control::key(profile)))}
fn find(profile:&Path)->Option<HWND>{
    let key=property(profile);let mut previous=None;
    while let Ok(hwnd)=unsafe{FindWindowExW(None,previous,CLASS,None)}{
        if unsafe{GetPropW(hwnd,PCWSTR(key.as_ptr()))}.0 as usize==1{return Some(hwnd);}previous=Some(hwnd);
    }None
}
fn send(hwnd:HWND,args:&[OsString])->Result<bool>{
    let bytes=serde_json::to_vec(&Request{args:args.to_vec()})?;if bytes.len()>MAX_PACKET{bail!("启动请求过长");}
    let mut pid=0;unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));let _=AllowSetForegroundWindow(pid);}
    let data=COPYDATASTRUCT{dwData:MAGIC,cbData:bytes.len()as u32,lpData:bytes.as_ptr()as*mut _};let mut accepted=0;
    let sent=unsafe{SendMessageTimeoutW(hwnd,WM_COPYDATA,WPARAM(0),LPARAM(&data as*const _ as isize),SMTO_ABORTIFHUNG,2500,Some(&mut accepted))};
    if sent.0==0{bail!("ZSDesk 启动请求未能确认，请稍后重试");}Ok(accepted==1)
}
/// Product actions can reuse the host directly instead of starting a launcher.
pub fn enqueue_local(profile:&Path,mut args:Vec<OsString>)->Result<bool>{
    let Some((owned,window,_))=LOCAL.get()else{return Ok(false);};
    if !crate::explorer_forwarder::same_path(profile,owned){return Ok(false);}
    if !args.iter().any(|arg|arg=="--profile-dir"){
        args.extend(["--profile-dir".into(),profile.parent().context(zsdesk_core::i18n::text("缺少配置目录"))?.as_os_str().to_owned()]);
    }
    if !send(HWND(*window as*mut _),&args)?{bail!("ZSDesk 暂时无法接收启动请求");}Ok(true)
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{
        let create=unsafe{&*(lp.0 as*const CREATESTRUCTW)};unsafe{SetWindowLongPtrW(hwnd,GWLP_USERDATA,create.lpCreateParams as isize);}return LRESULT(1);
    }
    if message==WM_COPYDATA&&lp.0!=0{
        let data=unsafe{&*(lp.0 as*const COPYDATASTRUCT)};
        let state=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Ingress;
        if state.is_null()||data.dwData!=MAGIC||data.cbData==0||data.cbData as usize>MAX_PACKET||data.lpData.is_null(){return LRESULT(0);}
        let state=unsafe{&*state};let bytes=unsafe{std::slice::from_raw_parts(data.lpData as*const u8,data.cbData as usize)};
        if !state.accepting.get(){return LRESULT(0);}
        if let Ok(request)=serde_json::from_slice::<Request>(bytes){
            if crate::app::runtime_profile(&request.args).ok().flatten().is_some_and(|p|crate::explorer_forwarder::same_path(&p,&state.profile))
                &&state.tx.try_send(request).is_ok(){let _=unsafe{PostMessageW(Some(hwnd),WAKE,WPARAM(0),LPARAM(0))};return LRESULT(1);}
        }return LRESULT(0);
    }
    let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Ingress;
    if !pointer.is_null(){
        let state=unsafe{&*pointer};
        if message==crate::update_shutdown::message()||(message==WM_ENDSESSION&&wp.0!=0){state.quit.set(true);return LRESULT(0);}
        if message==WM_QUERYENDSESSION{return LRESULT(1);}
        let recreated=message==unsafe{RegisterWindowMessageW(w!("TaskbarCreated"))};
        if message==REFRESH_TRAY||recreated{
            let enabled=!crate::edition::desktop_only()&&!state.quit.get()&&crate::storage::load_ui(&state.profile).is_ok_and(|ui|ui.explorer_tray);
            let mut tray=state.tray.borrow_mut();if recreated{tray.recreated();}tray.update(hwnd,enabled);return LRESULT(0);
        }
        if message==crate::explorer_tray::MESSAGE{
            let action={state.tray.borrow().action(wp,lp)};
            let choice=match action{Some(crate::explorer_tray::Action::Open)=>1,Some(crate::explorer_tray::Action::Menu)=>crate::explorer_tray::menu(hwnd),None=>0};
            if choice==3{state.quit.set(true);}else if choice==1||choice==2{
                let mut args=vec!["--profile-dir".into(),state.profile.parent().unwrap().as_os_str().to_owned()];if choice==2{args.push("--new-window".into());}
                let _=state.tx.try_send(Request{args});
            }
            state.tray.borrow().focus();return LRESULT(0);
        }
    }
    if message==WM_CLOSE{return LRESULT(0);}
    unsafe{DefWindowProcW(hwnd,message,wp,lp)}
}
struct Worker{id:u64,kind:&'static str,ending:bool,thread:thread::JoinHandle<()>}
struct WindowJob{id:u64,args:Vec<OsString>,recovered:bool,queued_at:Instant}
impl WindowJob {
    fn new(id:u64,args:Vec<OsString>,recovered:bool)->Self {
        Self{id,args,recovered,queued_at:Instant::now()}
    }
}

// Only a forwarded launch returns while another window is still in use.
// A file-window lifetime must not be mistaken for a slow folder request.
fn open_diagnostic(wait:Duration,work:Duration,closed:bool,failed:bool,recovered:bool)->Option<String> {
    let slow = Duration::from_millis(250);
    if closed && !failed {
        return (wait>=slow).then(||format!("queue-delay wait_ms={}",wait.as_millis()));
    }
    if !failed && !recovered && wait.saturating_add(work)<slow { return None; }
    let result=if failed{"failed"}else if recovered{"recovered"}else{"slow"};
    Some(format!("{result} wait_ms={} dispatch_ms={}",wait.as_millis(),work.as_millis()))
}
enum PoolCommand{Run(WindowJob),Stop}
struct WindowWorker{
    id:u64,thread_id:Option<u32>,job:Option<u64>,requests:u64,ending:bool,idle_since:Option<Instant>,
    commands:mpsc::SyncSender<PoolCommand>,thread:thread::JoinHandle<()>,
}
enum Notice{
    Recover(Vec<Vec<OsString>>),
    ComponentReturned(u64,Option<String>),
    PoolReady(u64,u32),
    WindowReturned(u64,u64,Option<String>,bool),
    PoolReturned(u64,Option<String>),
}
fn notify(destination:isize,sender:&mpsc::Sender<Notice>,notice:Notice){
    let _=sender.send(notice);
    let _=unsafe{PostMessageW(Some(HWND(destination as*mut _)),DONE,WPARAM(0),LPARAM(0))};
}
fn wake_pool(worker:&WindowWorker)->Result<()>{
    if let Some(id)=worker.thread_id{
        unsafe{PostThreadMessageW(id,POOL_WAKE,WPARAM(0),LPARAM(0))}?;
    }
    // Before PoolReady the thread checks its already-populated queue itself.
    Ok(())
}
fn run_window_pool(id:u64,destination:isize,commands:mpsc::Receiver<PoolCommand>,sender:&mpsc::Sender<Notice>)->Result<()>{
    // Keep this STA alive across serial windows. Shell's per-thread menu
    // runtime then has a bounded lifetime instead of being recreated per open.
    unsafe{windows::Win32::System::Ole::OleInitialize(None)}?;let _apartment=Apartment;
    let mut message=MSG::default();
    let _=unsafe{PeekMessageW(&mut message,None,0,0,PM_NOREMOVE)};
    notify(destination,sender,Notice::PoolReady(id,unsafe{windows::Win32::System::Threading::GetCurrentThreadId()}));
    loop{
        loop{match commands.try_recv(){
            Ok(PoolCommand::Stop)=>{zsdesk_windows::shell::file_transfer::persist_thread_clipboard()?;return Ok(());},
            Ok(PoolCommand::Run(job))=>{
                trace(&format!("window-job-start {} pool={id}",job.id));
                let started=Instant::now();
                RECOVERING.set(job.recovered);
                let result=std::panic::catch_unwind(||crate::app::run_arguments(job.args,true));
                RECOVERING.set(false);
                let closed=FILE_WINDOW_CLOSED.replace(false);
                if let Some(phase)=open_diagnostic(started.saturating_duration_since(job.queued_at),
                    started.elapsed(),closed,!matches!(result,Ok(Ok(()))),job.recovered) {
                    crate::window::diagnostics::record("window-open",&phase,None);
                }
                zsdesk_windows::flyout::release_thread_resources();
                trace(&format!("window-job-return {} pool={id}",job.id));
                let panicked=result.is_err();
                let error=match result{Ok(Ok(()))=>None,Ok(Err(error))=>Some(format!("{error:#}")),Err(_)=>Some("文件窗口线程异常退出".into())};
                notify(destination,sender,Notice::WindowReturned(id,job.id,error,closed));
                if panicked{bail!("文件窗口线程状态不可复用");}
                // A destroyed window posts WM_QUIT for its nested message loop.
                // It must not end the next window started on this same STA.
                while unsafe{PeekMessageW(&mut message,None,WM_QUIT,WM_QUIT,PM_REMOVE)}.as_bool(){}
            }
            Err(mpsc::TryRecvError::Empty)=>break,
            Err(mpsc::TryRecvError::Disconnected)=>return Ok(()),
        }}
        // An idle thread still pumps COM/window messages, but consumes no CPU
        // and performs no disk polling while it waits for a new window job.
        let result=unsafe{GetMessageW(&mut message,None,0,0)}.0;
        if result<0{return Err(windows::core::Error::from_thread().into());}
        if result==0{continue;}
        if message.hwnd.0.is_null()&&message.message==POOL_WAKE{continue;}
        unsafe{let _=TranslateMessage(&message);DispatchMessageW(&message);}
    }
}
fn spawn_window_pool(id:u64,job:WindowJob,destination:isize,sender:mpsc::Sender<Notice>)->Result<WindowWorker>{
    let (commands,receiver)=mpsc::sync_channel(1);let job_id=job.id;
    commands.try_send(PoolCommand::Run(job)).map_err(|_|anyhow::anyhow!("文件窗口请求未入队"))?;
    let thread=thread::Builder::new().name(format!("zsdesk-window-sta-{id}")).spawn(move||{
        let result=std::panic::catch_unwind(||run_window_pool(id,destination,receiver,&sender));
        let error=match result{Ok(Ok(()))=>None,Ok(Err(error))=>Some(format!("{error:#}")),Err(_)=>Some("文件窗口线程池异常退出".into())};
        notify(destination,&sender,Notice::PoolReturned(id,error));
    })?;
    Ok(WindowWorker{id,thread_id:None,job:Some(job_id),requests:1,ending:false,idle_since:None,commands,thread})
}
pub(crate) fn trace(stage:&str){
    if let Some(path)=std::env::var_os("ZSDESK_RUNTIME_TRACE"){
        let path=PathBuf::from(path);if !path.is_absolute(){return;}
        if let Ok(mut file)=std::fs::OpenOptions::new().create(true).append(true).open(path){
            use std::io::Write;let _=writeln!(file,"{} {} {stage}",std::process::id(),unsafe{windows::Win32::System::Threading::GetCurrentThreadId()});
        }
    }
}
#[derive(Default)]
struct RuntimeStatus {
    payload: Vec<u8>,
    retry_after: Option<Instant>,
}
impl RuntimeStatus {
    fn publish(&mut self, now: Instant, bytes: Vec<u8>, write: impl FnOnce(&[u8]) -> Result<()>) {
        // A locked status file must not create a fresh temporary file on
        // every 25 ms shutdown tick. A real state change is always immediate.
        if self.payload == bytes && self.retry_after.is_none_or(|at| now < at) { return; }
        self.retry_after = write(&bytes).err().map(|_| now + Duration::from_secs(30));
        self.payload = bytes;
    }
}
fn status(profile:&Path,workers:&[Worker],pool:&[WindowWorker],queued:usize,error:Option<&str>,previous:&mut RuntimeStatus){
    let mut components=workers.iter().filter(|worker|!worker.ending).map(|worker|worker.kind).collect::<Vec<_>>();
    components.extend(pool.iter().filter(|worker|worker.job.is_some()&&!worker.ending).map(|_|"window"));
    let value=serde_json::json!({"schema":1,"pid":std::process::id(),"version":env!("CARGO_PKG_VERSION"),"components":components,"last_error":error,
        "window_pool":pool.iter().map(|worker|serde_json::json!({"id":worker.id,"thread_id":worker.thread_id,"active":worker.job.is_some(),"requests":worker.requests,"stopping":worker.ending})).collect::<Vec<_>>(),
        "queued_window_requests":queued,"max_window_threads":MAX_WINDOW_THREADS,"max_idle_window_threads":MAX_IDLE_WINDOW_THREADS,"window_idle_timeout_seconds":WINDOW_IDLE_TIMEOUT.as_secs(),"retiring_menu_threads":crate::desktop::pending_menu_threads(),
        "pending_file_operations":zsdesk_windows::shell::file_transfer::pending_operations(),"pending_extension_workers":crate::context_menu_process::pending_workers(),
        "pending_search_workers":crate::fast_search::pending_workers()});
    if let Ok(bytes)=serde_json::to_vec(&value){
        previous.publish(Instant::now(), bytes, |data|
            crate::quick_search::control::atomic_write(&profile.with_file_name("runtime-status.json"),data));
    }
}
pub fn run(profile:PathBuf,args:Vec<OsString>)->Result<()>{
    let key=property(&profile);let deadline=Instant::now()+Duration::from_secs(5);
    let _instance=loop{
        let handle=unsafe{CreateMutexW(None,false,PCWSTR(key.as_ptr()))}?;
        let existed=unsafe{GetLastError()}==ERROR_ALREADY_EXISTS;let instance=Kernel(handle);
        if !existed{break instance;}
        // Do not keep a retiring host's named object alive from this launcher.
        // Only a confirmed rejection is retried; an unacknowledged send is
        // returned as an error so a launch can never be submitted twice.
        drop(instance);
        if let Some(hwnd)=find(&profile){if send(hwnd,&args)?{return Ok(());}}
        if Instant::now()>=deadline{bail!("ZSDesk 正在完成窗口切换，请稍后重试");}
        thread::sleep(Duration::from_millis(25));
    };
    // Only the primary host owns these reports. A short-lived forwarding
    // process or Shell helper must not replace the host's crash information.
    crate::window::diagnostics::install_host_reports();
    // A secondary launcher (including Listary) forwards before reading a
    // potentially large session. The actual profile owner initializes it once.
    crate::storage::portable::apply_pending(&profile);
    crate::profile_sync::apply_pending(&profile);
    // Only retain the preferences needed by the host. The window owns its
    // session, which may contain large histories and saved Shell selections.
    let (language,tray)=crate::storage::load_ui(&profile)
        .map(|ui|(ui.language,ui.explorer_tray))
        .unwrap_or((crate::language::LanguagePreference::System,false));
    crate::language::apply(language);
    // COM's first STA must outlive the other STAs. The host pumps messages
    // until every component has released its Shell/Office interfaces.
    unsafe{windows::Win32::System::Ole::OleInitialize(None)}?;let _apartment=Apartment;
    let _menus=zsdesk_windows::shell::menu::SharedMenuRuntime::new();
    let (tx,rx)=mpsc::sync_channel(64);let mut ingress=Box::new(Ingress{profile:profile.clone(),tx,accepting:Cell::new(true),tray:RefCell::new(Default::default()),quit:Cell::new(false)});
    let module=unsafe{GetModuleHandleW(None)}?;let instance=windows::Win32::Foundation::HINSTANCE(module.0);
    unsafe{RegisterClassW(&WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,lpszClassName:CLASS,..Default::default()});}
    let window=HostWindow(unsafe{CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,CLASS,w!("ZSdesk"),WS_POPUP,0,0,0,0,None,None,Some(instance),Some((&mut*ingress as*mut Ingress).cast()))}?);
    let hwnd=window.0;unsafe{SetPropW(hwnd,PCWSTR(key.as_ptr()),Some(HANDLE(1usize as*mut _)))}?;
    let (finished_tx,finished_rx)=mpsc::channel::<Notice>();
    LOCAL.set((profile.clone(),hwnd.0 as isize,finished_tx.clone())).map_err(|_|anyhow::anyhow!("应用宿主已初始化"))?;
    let folder_dde=match crate::folder_dde::Server::start(&profile){
        Ok(server)=>server,
        Err(error)=>{crate::window::diagnostics::record("folder-dde","startup-failed",None);trace(&format!("folder DDE startup: {error:#}"));None},
    };
    ingress.tray.borrow_mut().update(hwnd,!crate::edition::desktop_only()&&tray);
    ingress.tx.try_send(Request{args}).context("初始启动请求失败")?;
    let mut workers:Vec<Worker>=Vec::new();let mut pool:Vec<WindowWorker>=Vec::new();
    let mut queued:VecDeque<WindowJob>=VecDeque::new();let mut last_error=None;let mut serial=0u64;let mut shutting_down=false;let mut previous_status=RuntimeStatus::default();let mut accepted_request=None;let mut quit_started=false;
    let mut explicit_resident=false;
    let mut exit_after_close=false;
    let mut exit_desktop_pending=false;
    loop{
        if ingress.quit.get()&&!quit_started{
            quit_started=true;EXIT_REQUESTED.store(true,std::sync::atomic::Ordering::Release);ingress.accepting.set(false);
            ingress.tray.borrow_mut().remove();queued.clear();accepted_request=None;while rx.try_recv().is_ok(){}
            let _=crate::quick_search::control::signal(&profile,"stop");
            if let Ok(exe)=std::env::current_exe(){crate::update_shutdown::request_windows(&exe);}
            crate::context_menu_process::shutdown_idle_worker();
        }
        while !quit_started&&queued.len()<MAX_QUEUED_WINDOWS{let Some(request)=accepted_request.take().or_else(||rx.try_recv().ok())else{break;};
            // Draining extension dialogs or STA finalizers must not leave a
            // profile permanently rejecting new file windows. Retiring workers
            // remain retired; the new request gets a live/fresh worker.
            shutting_down=false;
            if request.args.iter().any(|a|a=="--background"){explicit_resident=true;exit_after_close=false;exit_desktop_pending=false;}
            let kind=if request.args.iter().any(|a|a=="--desktop"){"desktop"}else if request.args.iter().any(|a|a=="--background"||a=="--window-background"||a=="--quick-search"||a=="--quick-search-settings"){"background"}else{"window"};
            let destination=hwnd.0 as isize;let finished=finished_tx.clone();serial+=1;let id=serial;
            if kind=="window"{
                // No second STA, shortcut scan or session load for a hot
                // Win+E. Cold starts and independent windows keep their path.
                if queued.is_empty() && crate::app::direct_activation(&request.args)
                    && crate::instance::post_local_activation(&profile) {continue;}
                // Dispatch consecutive /select requests from one owner in
                // order. No file probing or synchronous Shell calls here.
                if queued.is_empty() && crate::app::direct_selection(&request.args)
                    .is_some_and(|item|crate::instance::post_local_open(&profile,item,&request.args)) {
                    continue;
                }
                queued.push_back(WindowJob::new(id,request.args,false));continue;
            }
            let worker=thread::Builder::new().name(format!("zsdesk-{kind}")).spawn(move||{
                trace(&format!("component-start {id} {kind}"));
                let result=std::panic::catch_unwind(||crate::app::run_arguments(request.args,true));
                trace(&format!("component-return {id} {kind}"));
                let error=match result{Ok(Ok(()))=>None,Ok(Err(e))=>Some(format!("{e:#}")),Err(_)=>Some(format!("{kind} 组件异常退出"))};
                notify(destination,&finished,Notice::ComponentReturned(id,error));
            });
            match worker{Ok(thread)=>workers.push(Worker{id,kind,ending:false,thread}),Err(error)=>last_error=Some(error.to_string())}
        }
        while let Ok(notice)=finished_rx.try_recv(){match notice{
            Notice::Recover(requests)=>{
                if !quit_started {
                    shutting_down=false;
                    for args in requests {
                        serial+=1;
                        queued.push_back(WindowJob::new(serial,args,true));
                    }
                }
            }
            Notice::ComponentReturned(id,error)=>{
                if error.is_some(){last_error=error;}
                if let Some(worker)=workers.iter_mut().find(|worker|worker.id==id){worker.ending=true;}
            }
            Notice::PoolReady(id,thread_id)=>if let Some(worker)=pool.iter_mut().find(|worker|worker.id==id){worker.thread_id=Some(thread_id);},
            Notice::WindowReturned(id,job,error,closed)=>{
                if error.is_some(){last_error=error;}
                if closed {
                    let ui=crate::storage::load_ui(&profile).ok();
                    exit_after_close=ui.as_ref().is_some_and(|ui|ui.exit_on_last_window);
                    exit_desktop_pending=exit_after_close && ui.is_some_and(|ui|ui.exit_desktop_on_last_window);
                }
                if let Some(worker)=pool.iter_mut().find(|worker|worker.id==id&&worker.job==Some(job)){worker.job=None;worker.idle_since=Some(Instant::now());}
            }
            Notice::PoolReturned(id,error)=>{
                if error.is_some(){last_error=error;}
                if let Some(worker)=pool.iter_mut().find(|worker|worker.id==id){worker.job=None;worker.ending=true;}
            }
        }}
        let mut index=0;while index<workers.len(){if workers[index].thread.is_finished(){let worker=workers.swap_remove(index);let _=worker.thread.join();}else{index+=1;}}
        let mut retired_window = false;
        let mut index = 0;
        while index < pool.len() {
            if pool[index].thread.is_finished() {
                let worker = pool.swap_remove(index);
                let _ = worker.thread.join();
                retired_window = true;
            } else {
                index += 1;
            }
        }
        // After join, COM and TLS have released the worker's allocations.
        // Skip heap work while dispatching windows or completing an update.
        if retired_window && !shutting_down && !quit_started && queued.is_empty()
            && (pool.iter().any(|w| w.job.is_some()) || !workers.is_empty())
            && zsdesk_windows::shell::file_transfer::pending_operations() == 0
        {
            zsdesk_windows::gfx::reclaim_after_window_exit();
        }
        while !shutting_down&&!queued.is_empty(){
            if let Some(index)=pool.iter().position(|worker|worker.job.is_none()&&!worker.ending){
                let job=queued.pop_front().unwrap();let id=job.id;let worker=&mut pool[index];
                match worker.commands.try_send(PoolCommand::Run(job)){
                    Ok(())=>{worker.job=Some(id);worker.idle_since=None;worker.requests+=1;if let Err(error)=wake_pool(worker){last_error=Some(format!("文件窗口唤醒失败：{error:#}"));}}
                    Err(error)=>{
                        let command=match error{mpsc::TrySendError::Full(command)|mpsc::TrySendError::Disconnected(command)=>command};
                        if let PoolCommand::Run(job)=command{queued.push_front(job);}
                        worker.ending=true;
                    }
                }
            }else if pool.len()<MAX_WINDOW_THREADS{
                let job=queued.pop_front().unwrap();serial+=1;
                match spawn_window_pool(serial,job,hwnd.0 as isize,finished_tx.clone()){
                    Ok(worker)=>pool.push(worker),Err(error)=>last_error=Some(format!("无法创建文件窗口线程：{error:#}")),
                }
            }else{break;}
        }
        let file_work=!queued.is_empty() || pool.iter().any(|w|w.job.is_some()&&!w.ending);
        let desktop=workers.iter().any(|w|w.kind=="desktop"&&!w.ending);
        if !desktop {exit_desktop_pending=false;}
        if exit_desktop_pending && !file_work && !quit_started && crate::desktop::request_local_quit(&profile){
            exit_desktop_pending=false;
        }
        // A newly started desktop worker may still be registering its HWND.
        unsafe{if exit_desktop_pending&&!file_work&&!quit_started{SetTimer(Some(hwnd),3,250,None);}else{let _=KillTimer(Some(hwnd),3);}}
        let background=background_state(
            file_work,
            desktop,
            explicit_resident || ingress.tray.borrow().enabled(), exit_after_close,
        );
        WINDOW_BACKGROUND.store(background as u8,std::sync::atomic::Ordering::Release);
        if !quit_started && !workers.iter().any(|w|w.kind=="background") &&
            WINDOW_BACKGROUND_STOPPED.swap(false,std::sync::atomic::Ordering::AcqRel) && background==Background::Owned{
            let _=crate::quick_search::start_if_enabled(&profile);
        }
        let idle=pool.iter().enumerate().filter(|(_,worker)|worker.job.is_none()&&!worker.ending)
            .filter_map(|(index,worker)|worker.idle_since.map(|since|(index,since.elapsed()))).collect();
        for index in idle_retirees(idle){
            let worker=&mut pool[index];worker.ending=true;let _=worker.commands.try_send(PoolCommand::Stop);
            if let Err(error)=wake_pool(worker){last_error=Some(format!("文件窗口线程退出通知失败：{error:#}"));}
        }
        unsafe{if pool.iter().any(|worker|worker.job.is_none()&&!worker.ending&&worker.idle_since.is_some()){SetTimer(Some(hwnd),2,1000,None);}else{let _=KillTimer(Some(hwnd),2);}}
        // Idle STAs stay reusable while a desktop/background component or
        // another window remains alive. Once the last component ends, retire
        // the pool while the host's first STA continues pumping COM messages.
        let tray_keeps_host = background != Background::ExitAfterClose && ingress.tray.borrow().enabled();
        if !shutting_down&&!tray_keeps_host&&workers.is_empty()&&queued.is_empty()&&pool.iter().all(|worker|worker.job.is_none()){
            shutting_down=true;
            crate::context_menu_process::shutdown_idle_worker();
            for worker in &mut pool{
                if !worker.ending{
                    worker.ending=true;let _=worker.commands.try_send(PoolCommand::Stop);
                    if let Err(error)=wake_pool(worker){last_error=Some(format!("文件窗口线程退出通知失败：{error:#}"));}
                }
            }
        }
        // COM/TLS finalizers can still need the first STA after component code
        // returns. Keep pumping while the OS thread finishes; never block it.
        if shutting_down{crate::context_menu_process::shutdown_idle_worker();}
        let retiring_menus=crate::window::archive_actions::pending_operations()+crate::desktop::pending_menu_threads()+zsdesk_windows::shell::file_transfer::pending_operations()+crate::context_menu_process::pending_workers()+zsdesk_windows::shell::pending_packaged_state_workers()
            +if shutting_down{crate::fast_search::pending_workers()}else{0};
        unsafe{if workers.iter().any(|worker|worker.ending)||pool.iter().any(|worker|worker.ending)||retiring_menus>0{SetTimer(Some(hwnd),1,25,None);}else{let _=KillTimer(Some(hwnd),1);}}
        status(&profile,&workers,&pool,queued.len(),last_error.as_deref(),&mut previous_status);
        if shutting_down&&workers.is_empty()&&pool.is_empty()&&retiring_menus==0{
            // Win32/COM calls above may dispatch an incoming WM_COPYDATA.
            // Preserve an already-acknowledged request before closing ingress.
            if let Ok(request)=rx.try_recv(){accepted_request=Some(request);continue;}
            ingress.accepting.set(false);break;
        }
        let mut message=MSG::default();let received=unsafe{GetMessageW(&mut message,None,0,0)}.0;
        // Component WM_QUIT belongs to its UI thread. Only component lifetime
        // accounting may end this host, including after COM pumps a quit.
        if received==0{continue;}
        if received<0{last_error=Some(format!("应用消息循环失败：{}",windows::core::Error::from_thread()));continue;}
        unsafe{let _=TranslateMessage(&message);DispatchMessageW(&message);}
    }
    drop(folder_dde);
    crate::context_menu_process::shutdown_idle_worker();
    crate::window::diagnostics::flush_at_shutdown();
    ingress.tray.borrow_mut().remove();drop(window);drop(ingress);
    if let Some(error)=last_error{bail!("{error}");}Ok(())
}

#[cfg(test)]mod idle_pool_tests{
    use super::*;
    #[test]
    fn reveal_timings_separate_a_busy_host_from_a_slow_receiver() {
        let ms=Duration::from_millis;
        assert_eq!(open_diagnostic(ms(1),ms(30),false,false,false),None);
        assert_eq!(open_diagnostic(ms(1),ms(20000),true,false,false),None);
        assert_eq!(open_diagnostic(ms(350),ms(20000),true,false,false).as_deref(),Some("queue-delay wait_ms=350"));
        assert_eq!(open_diagnostic(ms(10),ms(240),false,false,false).as_deref(),Some("slow wait_ms=10 dispatch_ms=240"));
        assert_eq!(open_diagnostic(ms(2),ms(3),false,true,false).as_deref(),Some("failed wait_ms=2 dispatch_ms=3"));
        assert_eq!(open_diagnostic(ms(2),ms(3),false,false,true).as_deref(),Some("recovered wait_ms=2 dispatch_ms=3"));
    }
    #[test]
    fn runtime_status_backs_off_on_failure_and_publishes_real_changes_immediately() {
        let mut status = RuntimeStatus::default();
        let now = Instant::now();
        status.publish(now, vec![1], |_| bail!("locked"));
        status.publish(now + Duration::from_secs(29), vec![1], |_| panic!("busy retry"));
        status.publish(now + Duration::from_secs(30), vec![1], |_| Ok(()));
        assert!(status.retry_after.is_none());
        status.publish(now + Duration::from_secs(90), vec![1], |_| panic!("idle rewrite"));
        status.publish(now + Duration::from_secs(91), vec![2], |_| bail!("locked"));
        status.publish(now + Duration::from_secs(92), vec![3], |_| Ok(()));
        assert!(status.retry_after.is_none());
        assert_eq!(status.payload, [3]);
    }
    #[test]
    fn closing_the_last_window_can_override_resident_services_but_not_live_work() {
        for resident in [false, true] {
            assert_eq!(background_state(true, false, resident, true), Background::Owned);
            assert_eq!(background_state(false, true, resident, true), Background::Owned);
            assert_eq!(background_state(false, false, resident, true), Background::ExitAfterClose);
        }
        assert_eq!(background_state(false, false, true, false), Background::Owned);
        assert_eq!(background_state(false, false, false, false), Background::Idle);
        for scoped in [false, true] {
            assert!(!can_stop_background(Background::Owned as u8, scoped, false));
            assert_eq!(can_stop_background(Background::Idle as u8, scoped, false), scoped);
            assert!(can_stop_background(Background::ExitAfterClose as u8, scoped, false));
            assert!(!can_stop_background(Background::ExitAfterClose as u8, scoped, true));
        }
    }
    #[test]fn retain_one_recent_idle_sta_and_retire_only_the_idle_candidates(){
        assert_eq!(idle_retirees(vec![(7,Duration::from_secs(4)),(2,Duration::from_secs(1)),(9,Duration::from_secs(8))]),vec![7,9]);
        assert!(idle_retirees(vec![(3,Duration::from_secs(9))]).is_empty());
        assert_eq!(idle_retirees(vec![(3,Duration::from_secs(10))]),vec![3]);
        assert!(idle_retirees(Vec::new()).is_empty());
    }
}
