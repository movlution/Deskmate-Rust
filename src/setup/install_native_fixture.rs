//! Actual installer process-exit gate against private dummy processes only.
use super::*;
use std::{cell::Cell, ffi::c_void};
use windows::Win32::Foundation::LRESULT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThreadId, OpenSemaphoreW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging as win;

const DUMMY: PCWSTR = w!("DeskmateInstallerNativeDummyQaOnly");
const MODE: &str = "DESKMATE_QA_SETUP_NATIVE_MODE";
thread_local! { static KIND: Cell<u8> = const { Cell::new(0) }; }

#[link(name="user32")]
unsafe extern "system" {
    fn GetThreadDesktop(id:u32) -> *mut c_void;
    fn OpenInputDesktop(flags:u32, inherit:i32, access:u32) -> *mut c_void;
    fn CloseDesktop(h:*mut c_void) -> i32;
    fn GetUserObjectInformationW(h:*mut c_void,index:i32,data:*mut c_void,len:u32,needed:*mut u32)->i32;
}
fn name(h:*mut c_void)->String {
    assert!(!h.is_null());
    let mut buf=[0u16;128];let mut n=0;
    assert_ne!(unsafe{GetUserObjectInformationW(h,2,buf.as_mut_ptr().cast(),size_of_val(&buf) as u32,&mut n)},0);
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c|c==0).unwrap_or(buf.len())])
}
fn private_desktop() {
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private QA desktop");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let own=unsafe{GetThreadDesktop(GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};
    assert_eq!(name(own),expected);
    assert_ne!(name(input),expected);
    unsafe{CloseDesktop(input);}
}
unsafe extern "system" fn dummy(h:HWND,m:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    match m {
        WM_APP_SETUP_CLOSE_QUERY => LRESULT(if KIND.get()==2 {0} else {SETUP_CLOSE_READY as isize}),
        WM_APP_SETUP_CLOSE_REQUEST => {
            let kind=KIND.get();
            if kind==1 {return LRESULT(SETUP_CLOSE_BLOCKED as isize)}
            if kind==3 {return LRESULT(SETUP_CLOSE_ACCEPTED as isize)} // false ACK: no claim, no exit
            if kind==4 {std::thread::sleep(Duration::from_millis(5500));}
            // Claim only the real request ticket; an expired/cancelled request
            // must not close even when the dummy finishes its delayed work.
            let fresh=wp.0.wrapping_sub(unsafe{GetTickCount64()} as usize);
            let mut claimed=false;
            if (1..=5000).contains(&fresh) {
                let name=setup_close_gate_name(std::process::id(),wp.0);
                if let Ok(ticket)=unsafe{OpenSemaphoreW(SYNCHRONIZATION_SYNCHRONIZE,false,&name)} {
                    claimed=unsafe{WaitForSingleObject(ticket,0)}==WAIT_OBJECT_0;
                    unsafe{let _=CloseHandle(ticket);}
                }
            }
            if !claimed {return LRESULT(SETUP_CLOSE_BLOCKED as isize)}
            if kind!=5 {unsafe{let _=win::DestroyWindow(h);}}
            LRESULT(SETUP_CLOSE_ACCEPTED as isize)
        }
        win::WM_CLOSE | win::WM_TIMER => {unsafe{let _=win::DestroyWindow(h);} LRESULT(0)}
        win::WM_DESTROY => {unsafe{win::PostQuitMessage(0);} LRESULT(0)}
        _ => unsafe {win::DefWindowProcW(h,m,wp,lp)},
    }
}
#[test]
#[ignore="child invoked only by private installer gate parent QA"]
fn owned_dummy_receiver_child() {
    private_desktop();
    let kind=std::env::var(MODE).expect("fixture child only").parse::<u8>().unwrap();
    assert!(kind<=5);
    KIND.set(kind);
    unsafe {
        let instance=GetModuleHandleW(None).unwrap();
        let wc=win::WNDCLASSEXW{cbSize:size_of::<win::WNDCLASSEXW>() as u32,
            lpfnWndProc:Some(dummy),hInstance:instance.into(),lpszClassName:DUMMY,..Default::default()};
        assert_ne!(win::RegisterClassExW(&wc),0);
        let hwnd=win::CreateWindowExW(win::WINDOW_EX_STYLE(0),DUMMY,w!("QA dummy installer receiver"),
            win::WS_POPUP,0,0,10,10,None,None,Some(instance.into()),None).unwrap();
        // Independently self-closes after a generous bounded duration even
        // when a test assertion panics in the parent; never force termination.
        assert_ne!(win::SetTimer(Some(hwnd),1,30000,None),0);
        let mut msg=win::MSG::default();
        while win::GetMessageW(&mut msg,None,0,0).as_bool() {win::DispatchMessageW(&msg);}
    }
}
fn wait_child(c:&mut std::process::Child, ms:u64)->bool {
    let start=Instant::now();
    loop {
        if let Some(status)=c.try_wait().unwrap() {assert!(status.success());return true}
        if start.elapsed()>=Duration::from_millis(ms) {return false}
        std::thread::sleep(Duration::from_millis(15));
    }
}
#[test]
#[ignore="private non-input desktop, dummy subprocesses only; no install/registry/setup mutex"]
fn native_installer_gate_requires_exact_process_ticket_and_exit() {
    private_desktop();
    assert!(std::env::var_os(MODE).is_none());
    let exe=std::env::current_exe().unwrap();
    assert!(running(DUMMY).is_none(), "fixture class already occupied");
    for kind in [0u8,1,2,3,4,5] {
        let mut child=Command::new(&exe).args(["--exact","setup::install::install_native_fixture::owned_dummy_receiver_child",
            "--ignored","--nocapture","--test-threads=1"]).env(MODE,kind.to_string()).spawn().unwrap();
        let start=Instant::now();
        let hwnd=loop {
            if let Some(w)=running(DUMMY) {
                assert_eq!(window_pid(w),child.id(), "only owned target allowed");
                break w
            }
            assert!(child.try_wait().unwrap().is_none(),"receiver child exited");
            assert!(start.elapsed()<Duration::from_secs(5),"private child window absent");
            std::thread::sleep(Duration::from_millis(15));
        };
        // A real existing path with the wrong file identity (directory, not
        // the receiver's executable) must never send a close request.
        assert!(end(hwnd,DUMMY,exe.parent().unwrap(),true).is_err());
        assert!(child.try_wait().unwrap().is_none());
        let result=end(hwnd,DUMMY,&exe,true);
        if kind==0 {
            assert!(result.is_ok(),"legitimate owned receiver should exit: {result:?}");
            assert!(wait_child(&mut child,2000));
        } else {
            assert!(result.is_err(),"mode {kind} unexpectedly approved replacement");
            assert!(child.try_wait().unwrap().is_none(),"mode {kind} must remain alive");
            if kind==4 {
                // Let delayed receiver finish and discover the revoked/expired
                // ticket; if it closed now, the cancellation mechanism failed.
                std::thread::sleep(Duration::from_millis(900));
                assert!(child.try_wait().unwrap().is_none());
            }
            assert_eq!(running(DUMMY),Some(hwnd));
            assert_eq!(window_pid(hwnd),child.id());
            unsafe{win::PostMessageW(Some(hwnd),win::WM_CLOSE,WPARAM(0),LPARAM(0)).unwrap();}
            assert!(wait_child(&mut child,3000),"owned dummy did not close normally");
        }
        assert!(running(DUMMY).is_none());
        eprintln!("native installer gate mode {kind}: exact identity and required process-exit result verified");
    }
}

