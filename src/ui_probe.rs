//! Owned EC probe UI. Hardware commands still use the main client's guarded routes.
use super::*;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

const PROP: &str = "paveconel.probe.window";
const CLASS: &str = "paveconel_ec_probe";
const WIDTH: i32 = 500;
const HEIGHT: i32 = 284;
struct State { main: HWND, dpi: u32, fonts: [HFONT; 2], background: HBRUSH }
impl Drop for State {
    fn drop(&mut self) { unsafe {
        for font in self.fonts { DeleteObject(font); }
        DeleteObject(self.background);
    } }
}
unsafe fn state(hwnd: HWND) -> *mut State { GetWindowLongPtrW(hwnd,GWLP_USERDATA) as *mut State }
fn scale(value: i32,dpi: u32) -> i32 { ((value as i64*dpi as i64+48)/96) as i32 }
fn controls() -> Vec<(i32,&'static str,&'static str,u32,[i32;4])> {
    vec![
        (810,"STATIC","EC probe",0,[20,12,300,30]),
        (chrome::CLOSE,"BUTTON","Close",WS_TABSTOP|BS_OWNERDRAW as u32,[WIDTH-52,12,32,28]),
        (ID_REG_LBL,"STATIC","Register",0,[20,52,220,22]),
        (710,"STATIC","Value",0,[260,52,220,22]),
        (ID_REG_EDIT,"EDIT","",WS_TABSTOP|WS_BORDER|ES_AUTOHSCROLL as u32,[20,78,220,28]),
        (ID_VAL_EDIT,"EDIT","",WS_TABSTOP|WS_BORDER|ES_AUTOHSCROLL as u32,[260,78,220,28]),
        (ID_READ,"BUTTON","&Read",WS_TABSTOP|BS_OWNERDRAW as u32,[20,116,220,30]),
        (ID_WRITE,"BUTTON","&Write",WS_TABSTOP|BS_OWNERDRAW as u32,[260,116,220,30]),
        (708,"STATIC","Hex 00-FF. Writes change hardware state.",0,[20,156,WIDTH-40,36]),
        (ID_RESULT,"STATIC","No request sent.",0,[20,196,WIDTH-40,68]),
    ]
}
unsafe fn layout(hwnd: HWND) {
    let p=state(hwnd); if p.is_null() {return;}
    let dpi=(*p).dpi;
    for (id,_,_,_,[x,y,w,h]) in controls() {
        MoveWindow(GetDlgItem(hwnd,id),scale(x,dpi),scale(y,dpi),scale(w,dpi),scale(h,dpi),1);
        SendMessageW(GetDlgItem(hwnd,id),WM_SETFONT,(*p).fonts[if id==810 {1}else{0}] as usize,1);
    }
}
pub(super) unsafe fn sync(main: HWND) {
    let hwnd=GetPropW(main,wide(PROP).as_ptr()) as HWND;
    if hwnd.is_null() {return;}
    let enabled=app(main).is_some_and(|s|!control_commands_read_only(s.read_only,crate::READ_ONLY)
        &&s.actions_available());
    for id in [ID_REG_EDIT,ID_VAL_EDIT,ID_READ,ID_WRITE] {
        EnableWindow(GetDlgItem(hwnd,id),enabled as i32);
    }
}
pub(super) unsafe fn destroy(main: HWND) {
    let hwnd=RemovePropW(main,wide(PROP).as_ptr()) as HWND;
    if !hwnd.is_null() {DestroyWindow(hwnd);}
}
pub(super) unsafe fn open(main: HWND) -> std::io::Result<()> {
    let Some(app)=app(main) else {return Err(std::io::Error::other("probe host unavailable"));};
    if control_commands_read_only(app.read_only,crate::READ_ONLY) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,"read-only client"));
    }
    let existing=GetPropW(main,wide(PROP).as_ptr()) as HWND;
    if !existing.is_null() && IsWindow(existing)!=0 {
        ShowWindow(existing,SW_SHOWNOACTIVATE); return Ok(());
    }
    let class=wide(CLASS);
    let instance=GetModuleHandleW(std::ptr::null());
    if RegisterClassW(&WNDCLASSW {lpfnWndProc:Some(wndproc),hInstance:instance,
        hCursor:LoadCursorW(std::ptr::null_mut(),IDC_ARROW),lpszClassName:class.as_ptr(),..std::mem::zeroed()})==0
        &&GetLastError()!=windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error());
    }
    let dpi=GetDpiForWindow(main).max(96);
    let hwnd=CreateWindowExW(0,class.as_ptr(),wide("paveconel / EC probe").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU|WS_CLIPCHILDREN,CW_USEDEFAULT,CW_USEDEFAULT,
        scale(WIDTH,dpi),scale(HEIGHT,dpi),main,std::ptr::null_mut(),instance,main.cast());
    if hwnd.is_null() {return Err(std::io::Error::last_os_error());}
    if SetPropW(main,wide(PROP).as_ptr(),hwnd)==0 {
        let error=std::io::Error::last_os_error();DestroyWindow(hwnd);return Err(error);
    }
    sync(main);
    ShowWindow(hwnd,SW_SHOWNOACTIVATE);
    Ok(())
}
unsafe extern "system" fn wndproc(hwnd: HWND,msg: u32,w: WPARAM,l: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE=>chrome::calculate_client(hwnd,w,l),
        WM_NCHITTEST=>chrome::hit_test(hwnd,l,false),
        WM_CREATE=>{
            let main=(*(l as *const CREATESTRUCTW)).lpCreateParams as HWND;
            let dpi=GetDpiForWindow(main).max(96);
            let state=Box::new(State {main,dpi,fonts:[theme::font(15,dpi),theme::font(22,dpi)],background:CreateSolidBrush(theme::BG)});
            if state.background.is_null() || state.fonts.iter().any(|f|f.is_null()) {return -1;}
            SetWindowLongPtrW(hwnd,GWLP_USERDATA,Box::into_raw(state) as isize);
            for (id,class,text,style,_) in controls() {
                let child=CreateWindowExW(0,wide(class).as_ptr(),wide(text).as_ptr(),WS_CHILD|WS_VISIBLE|style,
                    0,0,1,1,hwnd,id as usize as HMENU,GetModuleHandleW(std::ptr::null()),std::ptr::null());
                if child.is_null() {return -1;}
                if class=="BUTTON" {widgets::install(child);}
                if class=="EDIT" {SendMessageW(child,0xC5,4,0);}
            }
            layout(hwnd);
            SendMessageW(hwnd,WM_SETICON,ICON_BIG as usize,icons::taskbar_icon(true) as isize);
            SendMessageW(hwnd,WM_CHANGEUISTATE,(UIS_SET|(UISF_HIDEACCEL|UISF_HIDEFOCUS)<<16) as usize,0);
            0
        }
        WM_COMMAND=>{
            if w>>16!=0 || chrome::command(hwnd,w&0xffff) {return 0;}
            let p=state(hwnd); if p.is_null() {return 0;}
            let main=(*p).main;
            if matches!(w as i32,ID_READ|ID_WRITE) {
                for id in [ID_REG_EDIT,ID_VAL_EDIT] {set_label(main,id,&get_text(hwnd,id));}
                SendMessageW(main,WM_COMMAND,w&0xffff,0);
                set_label(hwnd,ID_RESULT,&get_text(main,ID_RESULT));
            }
            0
        }
        WM_DRAWITEM=>{panel::button(&*(l as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT));1}
        WM_CTLCOLORSTATIC|WM_CTLCOLOREDIT|WM_CTLCOLORBTN=>{
            let p=state(hwnd);if p.is_null() {return 0;}
            let dc=w as HDC;
            SetTextColor(dc,theme::TEXT);SetBkColor(dc,theme::BG);(*p).background as isize
        }
        WM_PAINT=>{
            let mut ps:PAINTSTRUCT=std::mem::zeroed();let dc=BeginPaint(hwnd,&mut ps);
            let p=state(hwnd);
            if !p.is_null() {let mut r=std::mem::zeroed();GetClientRect(hwnd,&mut r);FillRect(dc,&r,(*p).background);chrome::paint_frame(hwnd,dc);}
            EndPaint(hwnd,&ps);0
        }
        WM_ERASEBKGND=>1,
        WM_DPICHANGED=>{
            let p=state(hwnd);if !p.is_null() {
                let dpi=(w as u32&0xffff).clamp(96,768);let old=(*p).fonts;
                (*p).dpi=dpi;(*p).fonts=[theme::font(15,dpi),theme::font(22,dpi)];layout(hwnd);
                for font in old {DeleteObject(font);}
                let r=&*(l as *const RECT);
                SetWindowPos(hwnd,std::ptr::null_mut(),r.left,r.top,r.right-r.left,r.bottom-r.top,SWP_NOZORDER|SWP_NOACTIVATE);
            }0
        }
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        WM_NCDESTROY=>{
            let p=state(hwnd);SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);
            if !p.is_null() {
                if GetPropW((*p).main,wide(PROP).as_ptr()) as HWND==hwnd {RemovePropW((*p).main,wide(PROP).as_ptr());}
                drop(Box::from_raw(p));
            }
            DefWindowProcW(hwnd,msg,w,l)
        }
        _=>DefWindowProcW(hwnd,msg,w,l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    struct Host { hwnd: HWND, state: Box<Arc<AppState>> }
    impl Host {
        unsafe fn new() -> Self {
            let state=Box::new(Arc::new(AppState::new()));
            state.running.store(true,Ordering::SeqCst);
            state.telemetry_ready.store(true,Ordering::SeqCst);
            let hwnd=CreateWindowExW(0,wide("STATIC").as_ptr(),wide("probe geometry test").as_ptr(),
                WS_OVERLAPPED,0,0,500,284,std::ptr::null_mut(),std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),std::ptr::null());
            assert!(!hwnd.is_null());
            SetWindowLongPtrW(hwnd,GWLP_USERDATA,&*state as AppPtr as isize);
            Self {hwnd,state}
        }
    }
    impl Drop for Host {
        fn drop(&mut self) { unsafe {
            destroy(self.hwnd);
            SetWindowLongPtrW(self.hwnd,GWLP_USERDATA,0);
            DestroyWindow(self.hwnd);
        } }
    }

    #[test]
    fn compact_auxiliary_copy_avoids_repeating_hex_on_both_fields() {
        let inventory = controls();
        for (id, label) in [(ID_REG_LBL, "Register"), (710, "Value")] {
            assert_eq!(inventory.iter().find(|c| c.0 == id).unwrap().2, label);
        }
        assert_eq!(inventory.iter().find(|c| c.0 == 708).unwrap().2,
            "Hex 00-FF. Writes change hardware state.");
    }

    #[test]
    fn compact_probe_preserves_hex_inputs_actions_and_write_warning() {
        let inventory=controls();
        for id in [ID_REG_EDIT,ID_VAL_EDIT] {
            let control=inventory.iter().find(|c|c.0==id).expect("hex input missing");
            assert_eq!(control.1,"EDIT");
            assert_eq!(control.3,WS_TABSTOP|WS_BORDER|ES_AUTOHSCROLL as u32);
            assert_eq!(control.4[2],220,"compact geometry must retain the existing input width");
        }
        for (id,text) in [(ID_READ,"&Read"),(ID_WRITE,"&Write")] {
            let control=inventory.iter().find(|c|c.0==id).expect("probe action missing");
            assert_eq!((control.1,control.2),("BUTTON",text));
            assert_eq!(control.3,WS_TABSTOP|BS_OWNERDRAW as u32);
        }
        assert_eq!(inventory.iter().find(|c|c.0==708).unwrap().2,
            "Hex 00-FF. Writes change hardware state.");
    }

    #[test]
    fn compact_probe_preserves_room_for_multiline_results() {
        let inventory=controls();
        let result=inventory.iter().find(|c|c.0==ID_RESULT).expect("probe result missing");
        assert!(result.4[3]>=68,"tightening margins must not remove the existing multiline result capacity");
        assert!(result.4[1]+result.4[3]<=HEIGHT-20,"result must fit above the bottom margin");
    }

    #[test]
    fn compact_probe_fits_existing_controls_and_text_at_supported_dpis() {
        if crate::READ_ONLY {return;}
        unsafe {
            let host=Host::new();
            let foreground=GetForegroundWindow();
            open(host.hwnd).unwrap();
            let hwnd=GetPropW(host.hwnd,wide(PROP).as_ptr()) as HWND;
            ShowWindow(hwnd,SW_HIDE);
            assert!(!hwnd.is_null());
            assert_eq!(GetForegroundWindow(),foreground,"probe must not steal activation");
            assert_eq!(GetWindow(hwnd,GW_OWNER),host.hwnd);
            let dpi=GetDpiForWindow(host.hwnd).max(96);
            let mut initial:RECT=std::mem::zeroed();
            GetWindowRect(hwnd,&mut initial);
            assert_eq!((initial.right-initial.left,initial.bottom-initial.top),
                (scale(500,dpi),scale(284,dpi)),"probe still has oversized empty margins");
            let expected=[810,chrome::CLOSE,ID_REG_LBL,710,ID_REG_EDIT,ID_VAL_EDIT,ID_READ,ID_WRITE,708,ID_RESULT];
            assert_eq!(controls().iter().map(|c|c.0).collect::<Vec<_>>(),expected);
            let dc=CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            for dpi in [96,120,144,192] {
                let proposed=RECT {left:0,top:0,right:scale(500,dpi),bottom:scale(284,dpi)};
                SendMessageW(hwnd,WM_DPICHANGED,(dpi|dpi<<16) as usize,&proposed as *const _ as isize);
                let mut client:RECT=std::mem::zeroed();
                GetClientRect(hwnd,&mut client);
                let mut rectangles=Vec::new();
                for (id,class,text,style,_) in controls() {
                    let child=GetDlgItem(hwnd,id);
                    assert!(!child.is_null(),"probe lost control {id}");
                    assert_eq!(get_text(hwnd,id),text,"probe copy changed for control {id}");
                    assert_eq!(GetWindowLongW(child,GWL_STYLE) as u32 & WS_TABSTOP,style & WS_TABSTOP);
                    let mut rect:RECT=std::mem::zeroed();
                    GetWindowRect(child,&mut rect);
                    MapWindowPoints(std::ptr::null_mut(),hwnd,&mut rect as *mut _ as *mut POINT,2);
                    assert!(rect.left>=scale(16,dpi) && rect.top>=scale(8,dpi)
                        && rect.right<=client.right-scale(16,dpi) && rect.bottom<=client.bottom-scale(16,dpi),
                        "probe control {id} clips at {dpi} DPI");
                    for (other,previous) in &rectangles {
                        let previous:&RECT=previous;
                        assert!(rect.right<=previous.left || rect.left>=previous.right
                            || rect.bottom<=previous.top || rect.top>=previous.bottom,
                            "probe controls {id} and {other} overlap at {dpi} DPI");
                    }
                    rectangles.push((id,rect));
                    if id!=chrome::CLOSE {
                        let old=SelectObject(dc,SendMessageW(child,WM_GETFONT,0,0) as HFONT);
                        let mut measured=RECT {left:0,top:0,right:rect.right-rect.left,bottom:0};
                        let value=wide(text);
                        DrawTextW(dc,value.as_ptr(),value.len() as i32-1,&mut measured,DT_CALCRECT|DT_NOPREFIX
                            |if class=="STATIC" {DT_WORDBREAK}else{DT_SINGLELINE});
                        SelectObject(dc,old);
                        assert!(measured.right<=rect.right-rect.left && measured.bottom<=rect.bottom-rect.top,
                            "probe text {id} clips at {dpi} DPI");
                    }
                }
                let tab_order=[chrome::CLOSE,ID_REG_EDIT,ID_VAL_EDIT,ID_READ,ID_WRITE];
                for index in 0..tab_order.len() {
                    let current=GetDlgItem(hwnd,tab_order[index]);
                    let next=GetDlgItem(hwnd,tab_order[(index+1)%tab_order.len()]);
                    assert_eq!(GetNextDlgTabItem(hwnd,current,0),next,"probe Tab order changed");
                    assert_ne!(IsWindowEnabled(current),0);
                }
                for id in [ID_REG_EDIT,ID_VAL_EDIT] {
                    assert_eq!(SendMessageW(GetDlgItem(hwnd,id),0x00D5,0,0),4,"hex edit limit changed");
                }
            }
            DeleteDC(dc);
            assert!(host.state.client.lock().unwrap().is_none(),"geometry must not connect to hardware");
            SendMessageW(hwnd,WM_CLOSE,0,0);
            assert_eq!(IsWindow(hwnd),0);
            assert!(GetPropW(host.hwnd,wide(PROP).as_ptr()).is_null());
            assert_ne!(IsWindowEnabled(host.hwnd),0);
        }
    }
}
