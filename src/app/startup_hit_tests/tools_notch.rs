//! Real Tools Notch HWND + actual worker inbox and painted conversion actions.
//! Guarded non-input desktop and private executable/data directory only.
use super::*;
use crate::tools::{News, convert::{self,To}, panel::ToolAction};
use std::{fs, path::PathBuf, time::{Duration,Instant}};
use windows::Win32::UI::WindowsAndMessaging as win;
struct Own(HWND, HWND);
impl Drop for Own { fn drop(&mut self) { unsafe { let _=DestroyWindow(self.0); let _=DestroyWindow(self.1); } } }

fn state<T>(hwnd: HWND, copy: impl FnOnce(&App)->T) -> T {
    let ptr = unsafe { win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) } as *const App;
    assert!(!ptr.is_null());
    // All messages below are synchronous and on this same thread. Release
    // this borrow before dispatching anything into the real window procedure.
    copy(unsafe { &*ptr })
}
fn click(hwnd: HWND, sx: i32, sy: i32, lp: LPARAM, phase: &str) {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    let mut actual = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
    assert!(unsafe { ClientToScreen(hwnd, &mut actual) }.as_bool());
    assert_eq!((actual.x,actual.y),(sx,sy),"{phase}: rendered point must agree with the OS client transform");
    let expanded=state(hwnd, |a|a.size == SizeClass::Expanded);
    if expanded {
        // Windows gives no physical cursor to a non-input desktop. Supply only
        // that environmental sample to one real WM_TIMER poll, not the hit HWND,
        // click-through bit, active control, keyboard, or application dispatch.
        use crate::app::watching::QA_POLL_SAMPLE;
        struct Clear; impl Drop for Clear { fn drop(&mut self){ QA_POLL_SAMPLE.set(None); } }
        assert!(QA_POLL_SAMPLE.replace(Some((hwnd.0 as isize,sx,sy))).is_none());
        let _clear=Clear;
        unsafe { SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POLL)),Some(LPARAM(0))); }
    }
    let hit=unsafe { WindowFromPoint(actual) };
    let (ready,bounded,visible,frame,target)=state(hwnd, |a|(a.startup_presented,a.rest_region.bounded(),unsafe { IsWindowVisible(hwnd) }.as_bool(),a.window_rect,a.target_rect));
    let ex=unsafe { win::GetWindowLongPtrW(hwnd,win::GWL_EXSTYLE) };
    assert_eq!(hit, hwnd,"{phase}: OS hit at ({sx},{sy}), expanded={expanded} ready={ready} visible={visible} bounded={bounded} ex={ex:x} frame={frame:?} target={target:?}");
    unsafe {
        SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
        SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
    }
}
fn packed(x:i32,y:i32)->LPARAM {
    assert!(i16::try_from(x).is_ok() && i16::try_from(y).is_ok());
    LPARAM(((y as i16 as u16 as usize)<<16 | (x as i16 as u16 as usize)) as isize)
}
fn press(hwnd:HWND, target:&ToolAction) {
    let (sx,sy,lp)=state(hwnd,|a| {
        let h=a.hits.iter().find(|h| h.action==Action::Tool(target.clone())).expect("expected real painted Tools hit");
        assert!(h.rect.w>0.0 && h.rect.h>0.0 && !h.drag);
        let (ox,oy)=a.island_origin();
        let x=ox+((h.rect.x+h.rect.w*0.5)*a.monitor.scale).round() as i32;
        let y=oy+((h.rect.y+h.rect.h*0.5)*a.monitor.scale).round() as i32;
        (a.window_rect.left+x,a.window_rect.top+y,packed(x,y))
    });
    click(hwnd,sx,sy,lp,&format!("{target:?}"));
}
fn has(hwnd:HWND,target:ToolAction)->bool {
    state(hwnd,|a| a.hits.iter().any(|h|h.action==Action::Tool(target.clone())))
}
fn pump(hwnd:HWND) {
    use crate::app::watching::QA_POLL_SAMPLE;
    let (x,y)=state(hwnd,|a|(a.target_rect.left+a.target_rect.width()/2,a.target_rect.top+a.target_rect.height()/2));
    struct Clear; impl Drop for Clear {fn drop(&mut self){ QA_POLL_SAMPLE.set(None); }}
    assert!(QA_POLL_SAMPLE.replace(Some((hwnd.0 as isize,x,y))).is_none());
    let _clear=Clear;
    let mut msg=win::MSG::default();
    for _ in 0..128 {
        unsafe{
            if !win::PeekMessageW(&mut msg,None,0,0,win::PM_REMOVE).as_bool(){break;}
            if msg.message!=win::WM_QUIT {win::DispatchMessageW(&msg);}
        }
    }
}
fn wait(hwnd:HWND,why:&str,mut done:impl FnMut()->bool) {
    let start=Instant::now();
    loop {
        pump(hwnd);
        if done(){return;}
        assert!(start.elapsed()<Duration::from_secs(15),"Tools native timeout: {why}");
        std::thread::sleep(Duration::from_millis(12));
    }
}
fn drain(hwnd:HWND) {
    let start=Instant::now();
    while start.elapsed()<Duration::from_millis(300){
        pump(hwnd);std::thread::sleep(Duration::from_millis(12));
    }
}
fn open()->(Own,EventSender) {
    let bg=overlay::create().unwrap();
    let hwnd=overlay::create().unwrap();
    let own=Own(hwnd,bg);
    let (tx,rx)=EventSender::new(hwnd);
    let (mut cfg,_) = ConfigHolder::startup(Ok("panels = [\"tools\"]\npanels_version = 1".to_owned()));
    cfg.current.general.show_tray_icon=false;
    cfg.current.general.updates=false;
    cfg.current.general.start_with_windows=false;
    cfg.current.taskbar.enabled=false;
    cfg.current.popups.volume=false;
    cfg.current.screenshots.copy=false;
    cfg.current.island.open_on=OpenOn::Click;
    cfg.current.island.dodge=Dodge::Off;
    cfg.current.island.expanded_w=560.0;
    let mut a=App::hidden(cfg,tx.clone(),rx).unwrap();
    assert_eq!(a.panels.iter().map(|p|p.id()).collect::<Vec<_>>(),[PanelId::Tools]);
    a.resize_content().unwrap();
    a.place(SizeClass::Collapsed,false).unwrap();
    a.redraw();
    let (frame,r)=(a.window_rect,a.target_rect);
    unsafe {win::SetWindowPos(bg,Some(win::HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),win::SWP_NOACTIVATE|win::SWP_SHOWWINDOW)}.unwrap();
    assert_eq!(unsafe{WindowFromPoint(POINT{x:frame.left+1,y:frame.bottom-1})},bg);
    overlay::attach(hwnd,Box::new(a));
    let (x,y)=(r.left+r.width()/2,r.top+r.height()/2);
    click(hwnd,x,y,packed(x-frame.left,y-frame.top),"initial closed Tools target");
    assert!(state(hwnd,|a|a.size==SizeClass::Expanded&&a.content_shown));
    wait(hwnd,"real Choose action",||has(hwnd,ToolAction::Choose));
    (own,tx)
}
struct Files{dir:PathBuf,txt:PathBuf,bad:PathBuf,existing:PathBuf,made:PathBuf}
impl Drop for Files {
    fn drop(&mut self) {
        for p in [&self.txt,&self.bad,&self.existing,&self.made] {let _=fs::remove_file(p);}
        // Only the exact new directory; leave unexpected evidence for QA.
        let _=fs::remove_dir(&self.dir);
    }
}
#[test]
#[ignore="private non-input desktop and private executable/data root only; native Tools control and real worker"]
fn owned_tools_notch_real_converter_preserves_originals(){
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};
    let original=desktop_name(input);
    assert_eq!(desktop_name(ours),expected);assert_ne!(original,expected);
    unsafe{CloseDesktop(input);}
    let root=fs::canonicalize(std::env::var_os("DESKMATE_QA_NOTES_PRIVATE_DIR").expect("private runner directory")).unwrap();
    let temp=fs::canonicalize(std::env::temp_dir()).unwrap();
    assert_eq!(root.file_name().unwrap(),"native-final-owned");
    let parent=root.parent().unwrap();
    assert!(parent.file_name().unwrap().to_string_lossy().starts_with("DeskmateNotesFormatQA-"));
    assert_eq!(parent.parent(),Some(temp.as_path()));
    // Opening Tools reads screenshot thumbnails. Never read the live app's
    // data folder, even accidentally from a test executable run elsewhere.
    let exe=fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    assert!(exe.starts_with(parent),"copy the standalone test executable to the private runner root");
    assert!(crate::store::folder().is_none(),"no packaged app data");
    let expected_data=exe.parent().unwrap().join("data");
    let actual_data=fs::canonicalize(crate::config::data_dir()).unwrap();
    assert_eq!(actual_data,fs::canonicalize(expected_data).unwrap());
    assert!(actual_data.starts_with(parent));
    let screenshots=actual_data.join("screenshots");
    if screenshots.exists(){assert_eq!(fs::read_dir(screenshots).unwrap().count(),0,"real screenshots are forbidden in QA");}
    let dir=root.join(format!("tools-native-{}-{}",std::process::id(),App::now_ms()));
    fs::create_dir(&dir).unwrap();
    let f=Files{txt:dir.join("sample.txt"),bad:dir.join("bad.png"),existing:dir.join("sample.rtf"),made:dir.join("sample (2).rtf"),dir};
    let original_bytes="first line\nCaf\u{00e9} {escaped} \\path".as_bytes();
    fs::write(&f.txt,original_bytes).unwrap();
    fs::write(&f.bad,b"not a PNG").unwrap();
    fs::write(&f.existing,b"existing sibling must remain").unwrap();
    let _queue=crate::ui_thread().unwrap();
    let (own,tx)=open();let hwnd=own.0;
    let select=|files:Vec<String>|tx.send(AppEvent::Tool(News::Files(files)));
    let str_path=|p:&PathBuf|p.to_string_lossy().into_owned();
    // Simulate the returned picker selection, not an actual file-dialog UI.
    select(vec![str_path(&f.txt),str_path(&f.bad)]);
    drain(hwnd);
    assert!(has(hwnd,ToolAction::Choose)&&!has(hwnd,ToolAction::Convert(To::Rtf)));
    assert!(!f.made.exists());
    select(vec![str_path(&f.bad)]);
    wait(hwnd,"invalid image rejected after capability worker",||has(hwnd,ToolAction::Clear)&&!has(hwnd,ToolAction::Cancel));
    for to in [To::Jpg,To::Pdf,To::Bmp,To::Tiff] {assert!(!has(hwnd,ToolAction::Convert(to)));}
    press(hwnd,&ToolAction::Clear);
    wait(hwnd,"clear invalid input",||has(hwnd,ToolAction::Choose));
    select(vec![str_path(&f.txt)]);
    wait(hwnd,"native text capability enables actual RTF hit",||has(hwnd,ToolAction::Convert(To::Rtf)));
    // Stale completion from the rejected image probe cannot replace the
    // current text capability or manufacture a media action.
    tx.send(AppEvent::Tool(News::Inspected{job:1,capability:convert::Capability{choices:vec![To::Mp3],..Default::default()}}));
    drain(hwnd);
    assert!(has(hwnd,ToolAction::Convert(To::Rtf))&&!has(hwnd,ToolAction::Convert(To::Mp3)));
    press(hwnd,&ToolAction::Convert(To::Rtf));
    wait(hwnd,"native converter outcome published to real Tools Done",||f.made.exists()&&has(hwnd,ToolAction::Show));
    let made=fs::read_to_string(&f.made).unwrap();
    assert!(made.starts_with("{\\rtf1")&&made.ends_with('}')&&made.contains("first line")&&made.contains("\\u233?")&&made.contains("\\{escaped\\}")&&made.contains("\\\\path"));
    assert_eq!(fs::read(&f.txt).unwrap(),original_bytes);
    assert_eq!(fs::read(&f.existing).unwrap(),b"existing sibling must remain");
    assert_eq!(fs::read(&f.bad).unwrap(),b"not a PNG");
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(),4,"no partial output");
    press(hwnd,&ToolAction::Clear);wait(hwnd,"clear text result",||has(hwnd,ToolAction::Choose));
    let picture=f.dir.join("advanced.png");let output=f.dir.join("advanced - 1080px.webp");
    let wic=crate::render::picture::factory().unwrap();let px=vec![240u8;1200*600*4];
    let original_picture=crate::render::picture::encode(&wic,1200,600,&px,crate::render::picture::Format::Png).unwrap();fs::write(&picture,&original_picture).unwrap();
    select(vec![str_path(&picture)]);wait(hwnd,"quick converter includes more options",||has(hwnd,ToolAction::Options(true)));
    assert!(!has(hwnd,ToolAction::Convert(To::Webp1080)));
    press(hwnd,&ToolAction::Options(true));
    for page in 1..4 {if has(hwnd,ToolAction::Convert(To::Webp1080)){break;}wait(hwnd,"advanced next page",||has(hwnd,ToolAction::OptionPage(page)));press(hwnd,&ToolAction::OptionPage(page));}
    wait(hwnd,"real advanced WebP resize hit",||has(hwnd,ToolAction::Convert(To::Webp1080)));
    press(hwnd,&ToolAction::Convert(To::Webp1080));wait(hwnd,"advanced WebP output and done UI",||output.exists()&&has(hwnd,ToolAction::Show));
    let dec=image_webp::WebPDecoder::new(std::io::BufReader::new(fs::File::open(&output).unwrap())).unwrap();assert_eq!(dec.dimensions(),(1080,540));assert_eq!(fs::read(&picture).unwrap(),original_picture);assert_eq!(fs::read_dir(&f.dir).unwrap().count(),6);
    fs::remove_file(output).unwrap();fs::remove_file(picture).unwrap();
    drop(own);
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop_name(input),original);unsafe{CloseDesktop(input);}
    eprintln!("private native Tools: mixed/wrong-content refused, stale result refused, painted RTF and Advanced paged WebP 1080 hit -> worker -> Done; originals and preexisting sibling unchanged");
}