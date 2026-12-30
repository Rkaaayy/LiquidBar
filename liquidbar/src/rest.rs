//! Covers one monitor in black, which on an OLED switches its pixels off.
//! Moving the mouse on that monitor, or clicking it, brings the picture back.
use crate::bar::Event;
use crate::{queue_all, real, sys};
use std::cell::RefCell;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Cover {
    hwnd: HWND,
    mon: RECT,
    since: Instant,
    from: Option<(i32, i32)>,
}
thread_local! {
    static COVERS: RefCell<Vec<Cover>> = const { RefCell::new(vec![]) };
}

pub fn on(mon: RECT) -> bool {
    COVERS.with(|c| c.borrow().iter().any(|c| c.mon == mon))
}

pub fn start(mon: RECT) {
    if on(mon) {
        return;
    }
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("LiquidRest"),
            ..Default::default()
        });
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("LiquidRest"), None, WS_POPUP, mon.left, mon.top, mon.right - mon.left, mon.bottom - mon.top, None, None, Some(inst), None,
        );
        if let Ok(hwnd) = h {
            COVERS.with(|c| c.borrow_mut().push(Cover { hwnd, mon, since: Instant::now(), from: None }));
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            queue_all(Event::Woke);
        }
    }
}

pub fn wake(mon: RECT) {
    let h = COVERS.with(|c| {
        let mut c = c.borrow_mut();
        c.iter().position(|c| c.mon == mon).map(|i| c.remove(i).hwnd)
    });
    if let Some(h) = h {
        unsafe {
            let _ = DestroyWindow(h);
        }
        queue_all(Event::Woke);
    }
}

pub fn wake_all() {
    sys::monitors().iter().for_each(|m| wake(m.rect));
    COVERS.with(|c| std::mem::take(&mut *c.borrow_mut())).iter().for_each(|c| unsafe {
        let _ = DestroyWindow(c.hwnd);
    });
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_SETCURSOR => {
            SetCursor(None);
            return LRESULT(1);
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE if real(wp) => {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let up = COVERS.with(|c| {
                let mut c = c.borrow_mut();
                let c = c.iter_mut().find(|c| c.hwnd == h)?;
                if c.since.elapsed().as_millis() < 800 {
                    return None; // the hand is still leaving the button
                }
                let f = *c.from.get_or_insert((x, y));
                ((f.0 - x).abs() + (f.1 - y).abs() > 12).then_some(c.mon)
            });
            if let Some(mon) = up {
                wake(mon);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let mon = COVERS.with(|c| c.borrow().iter().find(|c| c.hwnd == h).map(|c| c.mon));
            if let Some(mon) = mon {
                wake(mon);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, m, wp, lp)
}
