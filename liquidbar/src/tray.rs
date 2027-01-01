//! System tray icons.
//!
//! Programs hand their icon to whichever window is called `Shell_TrayWnd`.
//! While LiquidBar replaces the taskbar it puts a window of that name in
//! front of Explorer's, notes the icons that come by, and passes every
//! message on unchanged, so Explorer stays complete and nothing is lost when
//! LiquidBar closes. This is how replacement shells have always done it.
use crate::bar::Event;
use crate::canvas::Mips;
use crate::{apps, queue_all, sys};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone)]
pub struct Icon {
    /// Our own number for it, stable while it exists.
    pub key: u32,
    hwnd: isize,
    id: u32,
    guid: Option<[u8; 16]>,
    msg: u32,
    version: u32,
    pub tip: String,
    pub img: Option<Rc<Mips>>,
    hidden: bool,
    /// Shown on the bar itself rather than behind the arrow, as set in Windows.
    pub front: bool,
}

#[derive(Default)]
struct State {
    hwnd: Option<HWND>,
    icons: Vec<Icon>,
    next: u32,
    /// Where each icon is drawn, for programs that ask.
    rects: Vec<(u32, RECT)>,
    clicked: Option<(u32, Instant)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static SHOUTED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Icons to draw, in arrival order.
pub fn icons() -> Vec<Icon> {
    STATE.with(|s| s.borrow().icons.iter().filter(|i| !i.hidden && i.img.is_some()).cloned().collect())
}

pub fn set_rects(v: Vec<(u32, RECT)>) {
    STATE.with(|s| s.borrow_mut().rects = v);
}

/// True if a "taskbar was created" broadcast is our own.
pub fn just_shouted() -> bool {
    SHOUTED.get().is_some_and(|t| t.elapsed() < Duration::from_secs(4))
}

pub fn run(on: bool, inst: HINSTANCE) {
    let have = STATE.with(|s| s.borrow().hwnd);
    unsafe {
        match (on, have) {
            (true, None) => {
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: w!("Shell_TrayWnd"), ..Default::default() });
                let h = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    w!("Shell_TrayWnd"), None, WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None,
                );
                if let Ok(h) = h {
                    STATE.with(|s| s.borrow_mut().hwnd = Some(h));
                    raise(h);
                    // Programs answer this by adding their icons again.
                    SHOUTED.set(Some(Instant::now()));
                    let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
                }
            }
            (false, Some(h)) => {
                STATE.with(|s| *s.borrow_mut() = State::default());
                let _ = DestroyWindow(h);
                queue_all(Event::Tray);
            }
            _ => {}
        }
    }
}

unsafe fn raise(h: HWND) {
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING);
}

/// Runs `f` with Explorer's taskbar first in line. Shell calls that hand over
/// memory go wrong otherwise: they see a taskbar in our own process, pass a
/// plain pointer, and Explorer cannot read that once we send it on.
pub fn aside(f: impl FnOnce()) {
    let h = STATE.with(|s| s.borrow().hwnd);
    unsafe {
        if let Some(h) = h {
            let _ = SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING);
        }
        f();
        if let Some(h) = h {
            raise(h);
        }
    }
}

/// Once a second: stay first in line, and drop icons of programs that died.
pub fn tick() {
    unsafe {
        let Some(h) = STATE.with(|s| s.borrow().hwnd) else { return };
        if FindWindowW(w!("Shell_TrayWnd"), None).ok() != Some(h) {
            raise(h);
        }
        let gone = STATE.with(|s| {
            let i = &mut s.borrow_mut().icons;
            let n = i.len();
            i.retain(|i| IsWindow(Some(HWND(i.hwnd as _))).as_bool());
            n != i.len()
        });
        if gone {
            queue_all(Event::Tray);
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_COPYDATA {
        let c = &*(lp.0 as *const COPYDATASTRUCT);
        let d = std::slice::from_raw_parts(c.lpData as *const u8, if c.lpData.is_null() { 0 } else { c.cbData as usize });
        if c.dwData == 3 {
            if let Some(r) = place_of(d) {
                return r;
            }
        }
        let r = forward(m, wp, lp);
        if c.dwData == 1 {
            // Explorer may already have an icon that is being announced to us.
            if let Some(ok) = note(d) {
                return LRESULT((ok || r.0 != 0) as isize);
            }
        }
        return r;
    }
    if m == WM_COMMAND || m >= WM_USER && m < 0xC000 {
        return forward(m, wp, lp);
    }
    DefWindowProcW(h, m, wp, lp)
}

unsafe fn forward(m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let mut out = 0usize;
    if let Some(t) = sys::explorer_tray() {
        SendMessageTimeoutW(t, m, wp, lp, SMTO_ABORTIFHUNG, 1500, Some(&mut out));
    }
    LRESULT(out as isize)
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}
fn text_at(d: &[u8], o: usize, n: usize) -> Option<String> {
    let w: Vec<u16> = d.get(o..o + n * 2)?.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&w))
}

/// A Shell_NotifyIcon call: signature, command, then NOTIFYICONDATA with
/// 32-bit handles whatever the sender is. Fields the sender left out (older,
/// shorter structures) are simply absent.
unsafe fn note(d: &[u8]) -> Option<bool> {
    let (cmd, n) = (u32_at(d, 4)?, d.get(8..)?);
    let (hwnd, id, flags) = (u32_at(n, 4)? as i32 as isize, u32_at(n, 8)?, u32_at(n, 12)?);
    let guid = if flags & 0x20 != 0 { n.get(936..952).and_then(|g| g.try_into().ok()) } else { None };
    let changed = STATE.with(|s| -> Option<bool> {
        let mut s = s.borrow_mut();
        let at = s.icons.iter().position(|i| match (guid, i.guid) {
            (Some(a), Some(b)) => a == b,
            _ => i.hwnd == hwnd && i.id == id,
        });
        match cmd {
            0 | 1 => {
                let at = match at {
                    Some(i) => i,
                    // A change to an icon we never saw arrive is as good as new.
                    None => {
                        s.next += 1;
                        let key = s.next;
                        let exe = apps::exe_of(HWND(hwnd as _));
                        let front = sys::tray_promoted(&exe);
                        let tip = std::path::Path::new(&exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        s.icons.push(Icon { key, hwnd, id, guid, msg: 0, version: 0, tip, img: None, hidden: false, front });
                        s.icons.len() - 1
                    }
                };
                let i = &mut s.icons[at];
                (i.hwnd, i.id) = (hwnd, id);
                if flags & 1 != 0 {
                    i.msg = u32_at(n, 16)?;
                }
                if flags & 2 != 0 {
                    i.img = apps::icon_bits(HICON(u32_at(n, 20)? as i32 as isize as _), 32).map(Rc::new);
                }
                if flags & 4 != 0 {
                    // Older callers send a 64-character tip.
                    let t = text_at(n, 24, if n.len() >= 280 { 128 } else { 64 })?;
                    if !t.trim().is_empty() {
                        i.tip = t.replace(['\r', '\n'], " ");
                    }
                }
                if flags & 8 != 0 && u32_at(n, 284)? & 1 != 0 {
                    i.hidden = u32_at(n, 280)? & 1 != 0;
                }
                Some(flags & 15 != 0)
            }
            2 => at.map(|i| {
                s.icons.remove(i);
                true
            }),
            4 => {
                if let Some(i) = at {
                    s.icons[i].version = u32_at(n, 800)?;
                }
                Some(false)
            }
            _ => None,
        }
    });
    if changed == Some(true) {
        queue_all(Event::Tray);
    }
    changed.map(|_| true)
}

/// Shell_NotifyIconGetRect: the top-left corner first, then the size.
fn place_of(d: &[u8]) -> Option<LRESULT> {
    let (part, hwnd, id) = (u32_at(d, 4)?, u32_at(d, 16)? as i32 as isize, u32_at(d, 20)?);
    STATE.with(|s| {
        let s = s.borrow();
        let key = s.icons.iter().find(|i| i.hwnd == hwnd && i.id == id)?.key;
        let r = s.rects.iter().find(|r| r.0 == key)?.1;
        let (x, y) = if part == 1 { (r.left, r.top) } else { (r.right - r.left, r.bottom - r.top) };
        Some(LRESULT((x as u16 as u32 | (y as u16 as u32) << 16) as isize))
    })
}

#[derive(Clone, Copy, PartialEq)]
pub enum Press {
    Left,
    Right,
    Hover,
}

/// Tells the icon's program what the mouse did, in the dialect it asked for.
pub fn press(key: u32, how: Press) {
    let Some(i) = STATE.with(|s| s.borrow().icons.iter().find(|i| i.key == key).cloned()) else { return };
    if i.msg == 0 {
        return;
    }
    let h = HWND(i.hwnd as _);
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let send = |m: u32| {
            let (w, l) = if i.version >= 4 {
                ((p.x as u16 as usize) | (p.y as u16 as usize) << 16, (m | i.id << 16) as isize)
            } else {
                (i.id as usize, m as isize)
            };
            let _ = PostMessageW(Some(h), i.msg, WPARAM(w), LPARAM(l));
        };
        if how != Press::Hover {
            // We hold the last click; let the program open its window or menu.
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
        }
        match how {
            Press::Hover => send(WM_MOUSEMOVE),
            Press::Left => {
                let limit = Duration::from_millis(GetDoubleClickTime() as u64);
                let again = STATE.with(|s| {
                    let c = &mut s.borrow_mut().clicked;
                    let again = c.is_some_and(|(k, t)| k == key && t.elapsed() < limit);
                    *c = if again { None } else { Some((key, Instant::now())) };
                    again
                });
                send(if again { WM_LBUTTONDBLCLK } else { WM_LBUTTONDOWN });
                send(WM_LBUTTONUP);
                if i.version >= 3 && !again {
                    send(WM_USER); // NIN_SELECT
                }
            }
            Press::Right => {
                send(WM_RBUTTONDOWN);
                send(WM_RBUTTONUP);
                if i.version >= 3 {
                    send(WM_CONTEXTMENU);
                }
            }
        }
    }
}
