//! LiquidBar: a small liquid-glass taskbar.
//!
//! One thread owns the window. Messages only queue events; the main loop
//! handles them, advances the springs, paints if something changed, and then
//! sleeps until Windows has news.
#![windows_subsystem = "windows"]

mod apps;
mod audio;
mod bar;
mod battery;
mod canvas;
mod drop;
mod glass;
mod glow;
mod hdr;
mod jump;
mod keys;
mod media;
mod opts;
mod panel;
mod rest;
mod sensors;
mod shelf;
mod sys;
mod text;
mod timer;
mod tray;
mod update;
mod wic;
mod wifi;
mod work;

use bar::{Bar, Event, PanelEvent};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Ole::{OleInitialize, RevokeDragDrop};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_VOLUME: u32 = WM_APP + 1;
pub const WM_DEVICE: u32 = WM_APP + 2;
pub const WM_MEDIA: u32 = WM_APP + 3;
pub const WM_SENSORS: u32 = WM_APP + 20;
pub const WM_WORK: u32 = WM_APP + 4;
/// The Windows key was used: 0 alone, else the key pressed with it.
pub const WM_KEYS: u32 = WM_APP + 5;

/// Hidden window that receives everything not aimed at one particular bar.
static HWND_HUB: AtomicIsize = AtomicIsize::new(0);
/// Set by LIQUIDBAR_TEST: lets scripted input drive the bar without the mouse.
static TEST: AtomicBool = AtomicBool::new(false);
/// LIQUIDBAR_TEST=nohdr shows the bar as on a display without HDR.
pub fn pretend(what: &str) -> bool {
    test_value().is_some_and(|v| v == what)
}
pub fn test_value() -> Option<String> {
    TEST.load(Relaxed).then(|| std::env::var("LIQUIDBAR_TEST").ok()).flatten()
}
static MSG_SHELL: AtomicU32 = AtomicU32::new(0);
static MSG_TASKBAR: AtomicU32 = AtomicU32::new(0);

/// Wake the UI thread from a callback thread.
pub fn post(msg: u32) {
    post_with(msg, 0);
}
pub fn post_with(msg: u32, w: usize) {
    let h = HWND_HUB.load(Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), msg, WPARAM(w), LPARAM(0));
        }
    }
}

type Targets = (RECT, Vec<(isize, RECT)>);

#[derive(Clone, Copy)]
enum To {
    All,
    Bar(usize),
    /// The bar in use or under the game being played, else where the mouse is.
    Cursor,
}

thread_local! {
    static QUEUE: RefCell<Vec<(To, Event)>> = const { RefCell::new(vec![]) };
    /// (bar, panel) window handles, in the order of the bars.
    static WINDOWS: RefCell<Vec<(isize, isize)>> = const { RefCell::new(vec![]) };
    /// Per monitor: where each window's icon is; the first is the fallback.
    static TARGETS: RefCell<Vec<Targets>> = const { RefCell::new(vec![]) };
}

fn send(to: To, e: Event) {
    QUEUE.with(|q| q.borrow_mut().push((to, e)));
}
pub fn queue_all(e: Event) {
    send(To::All, e);
}
pub fn queue_bar(i: usize, e: Event) {
    send(To::Bar(i), e);
}
pub fn queue_cursor(e: Event) {
    send(To::Cursor, e);
}

pub fn set_targets(mon: RECT, v: Vec<(isize, RECT)>) {
    TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        t.retain(|x| x.0 != mon);
        t.push((mon, v));
    });
}

/// Windows asks where a window should shrink to (or grow from) just before it
/// animates, and waits for the answer. The rectangle is four 16-bit values.
unsafe fn min_rect(info: LPARAM) -> LRESULT {
    let hwnd = *(info.0 as *const isize);
    TARGETS.with(|t| {
        // Several bars may show the window; use the one on its own monitor.
        let mon = sys::monitor(MonitorFromWindow(HWND(hwnd as _), MONITOR_DEFAULTTONEAREST)).rcMonitor;
        let t = t.borrow();
        let Some((_, t)) = t.iter().find(|x| x.0 == mon).or(t.first()) else { return LRESULT(0) };
        let Some((_, r)) = t.iter().find(|x| x.0 == hwnd).or(t.first()) else { return LRESULT(0) };
        let out = (info.0 as *mut i16).add(4);
        for (i, v) in [r.left, r.top, r.right, r.bottom].into_iter().enumerate() {
            *out.add(i) = v as i16;
        }
        LRESULT(1)
    })
}

unsafe fn panel_proc(i: usize, h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let push = |e| send(To::Bar(i), Event::Panel(e));
    let (x, y) = (lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
    match m {
        WM_MOUSEMOVE if real(wp) => {
            track(h);
            push(PanelEvent::Move(x, y));
        }
        WM_MOUSELEAVE if !TEST.load(Relaxed) => push(PanelEvent::Leave),
        WM_LBUTTONDOWN => {
            SetCapture(h);
            push(PanelEvent::Down(x, y));
        }
        WM_LBUTTONUP => {
            push(PanelEvent::Up(x, y));
            let _ = ReleaseCapture();
        }
        WM_RBUTTONUP => push(PanelEvent::Right(x, y)),
        WM_MOUSEWHEEL => push(PanelEvent::Wheel((wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_KEYDOWN => push(PanelEvent::Key(wp.0 as u16)),
        WM_CHAR => {
            if let Some(c) = char::from_u32(wp.0 as u32) {
                push(PanelEvent::Char(c));
            }
        }
        WM_ACTIVATE if wp.0 & 0xffff == 0 => push(PanelEvent::Blur),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

/// In test mode only marked, scripted movement counts, not the user's mouse.
pub fn real(wp: WPARAM) -> bool {
    !TEST.load(Relaxed) || wp.0 == 0x7777
}

unsafe fn track(h: HWND) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: h,
        dwHoverTime: 0,
    };
    let _ = TrackMouseEvent(&mut t);
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let id = h.0 as isize;
    if id == HWND_HUB.load(Relaxed) {
        return hub_proc(h, m, wp, lp);
    }
    let Some((i, panel)) = WINDOWS.with(|w| w.borrow().iter().enumerate().find_map(|(i, w)| {
        (w.0 == id || w.1 == id).then_some((i, w.1 == id))
    })) else {
        return DefWindowProcW(h, m, wp, lp);
    };
    if panel {
        return panel_proc(i, h, m, wp, lp);
    }
    let push = |e| send(To::Bar(i), e);
    let (x, y) = (lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
    match m {
        WM_MOUSEMOVE if real(wp) => {
            track(h);
            push(Event::Move(x, y));
        }
        WM_MOUSELEAVE if !TEST.load(Relaxed) => push(Event::Leave),
        WM_LBUTTONDOWN => {
            SetCapture(h);
            push(Event::Down(x, y));
        }
        WM_LBUTTONUP => {
            push(Event::Up(x, y)); // before the release, which queues `Released`
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => push(Event::Released),
        WM_RBUTTONUP => push(Event::Menu(x, y)),
        WM_MBUTTONUP => push(Event::Middle(x, y)),
        WM_MOUSEWHEEL => push(Event::Wheel((wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => push(Event::Quit),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

unsafe fn hub_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let push = queue_all;
    match m {
        WM_VOLUME => push(Event::Volume),
        WM_DEVICE => push(Event::Device),
        WM_MEDIA => push(Event::Media),
        WM_SENSORS => push(Event::Sensors),
        WM_WORK => push(Event::Work),
        WM_KEYS => queue_cursor(match wp.0 {
            0 => Event::StartKey,
            k => Event::PanelKey(k as u8 as char),
        }),
        WM_DISPLAYCHANGE => push(Event::Display),
        WM_SETTINGCHANGE if wp.0 as u32 == SPI_SETDESKWALLPAPER.0 => push(Event::Wallpaper),
        WM_CLOSE => push(Event::Quit),
        WM_ENDSESSION if wp.0 != 0 => {
            // Windows ends us as soon as this returns, so don't leave it to the queue.
            bar::restore_stock();
            push(Event::Quit);
        }
        _ if m != 0 && m == MSG_SHELL.load(Relaxed) && wp.0 == 5 => return min_rect(lp),
        _ if m != 0 && m == MSG_SHELL.load(Relaxed) => push(Event::Shell(wp.0 as u32, lp.0)),
        _ if m != 0 && m == MSG_TASKBAR.load(Relaxed) => {
            if !tray::just_shouted() {
                push(Event::ExplorerRestarted);
            }
        }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if has("--guard") {
            sys::guard(&args[1..].iter().filter_map(|a| a.parse().ok()).collect::<Vec<_>>());
            return;
        }
        if args.first().is_some_and(|a| a == shelf::ARG) {
            shelf::update(args[1..].to_vec());
            return;
        }
        if has("--quit") {
            if let Some(h) = sys::find_bar() {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let _ = OleInitialize(None); // COM, plus drag and drop

        if let Some(out) = val("--snapshot") {
            let hover = val("--hover").unwrap_or_default();
            Bar::new(HWND::default(), HWND::default(), String::new()).snapshot(&out, &hover, has("--media"));
            return;
        }

        TEST.store(std::env::var_os("LIQUIDBAR_TEST").is_some(), Relaxed);
        if let Some(pid) = val("--after") {
            update::after(&pid);
        }
        let class = text::wide(&sys::instance_name());
        let class = PCWSTR(class.as_ptr());
        let _one = CreateMutexW(None, true, class);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hub = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!("LiquidBar"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None)
            .expect("window");
        RegisterClassW(&WNDCLASSW { lpszClassName: w!("LiquidStrip"), ..wc });
        RegisterClassW(&WNDCLASSW { lpszClassName: w!("LiquidPanel"), ..wc });
        HWND_HUB.store(hub.0 as isize, Relaxed);
        MSG_SHELL.store(RegisterWindowMessageW(w!("SHELLHOOK")), Relaxed);
        MSG_TASKBAR.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        let _ = RegisterShellHookWindow(hub);
        // Be told about a shutdown before Explorer is.
        let _ = SetProcessShutdownParameters(0x3ff, 0);

        bar::MAY_REPLACE.store(!has("--keep-taskbar"), Relaxed);
        let mut bars = build(inst);
        if let Some(b) = bars.first().filter(|_| shelf::Shelf::load().is_none_or(|s| s.old)) {
            shelf::refresh(b.0.info.start.clone(), Duration::from_secs(10));
        }
        sensors::start();
        let _hook = keys::Hook::new();
        let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).unwrap_or_default();
        let mut last = Instant::now();
        let mut second = Instant::now();
        // Monitors come and go in several steps; act once they settle.
        let mut displays: Option<Instant> = None;
        let mut msg = MSG::default();
        'run: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'run;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let ev = QUEUE.with(|q| std::mem::take(&mut *q.borrow_mut()));
            for (to, e) in ev {
                let pick = match to {
                    _ if matches!(e, Event::Display | Event::Rebuild) => {
                        displays = Some(Instant::now() + Duration::from_millis(600));
                        continue;
                    }
                    To::All => None,
                    To::Bar(i) => Some(i),
                    To::Cursor if bars.iter().any(|b| b.0.behind_game() || b.0.has_focus()) => {
                        bars.iter().position(|b| b.0.behind_game() || b.0.has_focus())
                    }
                    To::Cursor => {
                        let mut p = POINT::default();
                        let _ = GetCursorPos(&mut p);
                        let mon = sys::monitor(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcMonitor;
                        Some(bars.iter().position(|b| b.0.is_on(mon)).unwrap_or(0))
                    }
                };
                for (i, b) in bars.iter_mut().enumerate() {
                    if pick.is_none_or(|p| p == i) && !b.0.event(e) {
                        break 'run;
                    }
                }
            }
            if displays.is_some_and(|t| Instant::now() >= t) {
                displays = None;
                if wanted().iter().map(|m| &m.device).eq(bars.iter().map(|b| b.0.device())) {
                    bars.iter_mut().for_each(|b| {
                        b.0.event(Event::Display);
                    });
                } else {
                    tear_down(std::mem::take(&mut bars));
                    bars = build(inst);
                }
            }
            if second.elapsed() >= Duration::from_secs(1) {
                second = Instant::now();
                tray::tick();
                bars.iter_mut().for_each(|b| b.0.keep_space());
                update::tick(auto(&bars));
                if timer::rings() {
                    sys::alarm();
                    queue_all(Event::Repaint);
                }
            }
            // Not in the middle of a film, a countdown or while kept awake.
            let away = || pretend("update") || sys::idle() >= 300 && timer::state().is_none() && !bar::awake() && !bars.iter().any(|b| b.0.is_hidden());
            if update::restart(auto(&bars), away) {
                break 'run;
            }
            tray::run(bars.iter().any(|b| b.0.replacing()), inst);
            let now = Instant::now();
            let dt = (now - last).as_secs_f32();
            last = now;
            let mut wait = Duration::from_secs(1);
            for b in &mut bars {
                wait = wait.min(b.0.frame(dt));
            }
            if displays.is_some() {
                wait = wait.min(Duration::from_millis(100));
            }
            // Sleep: ~8 ms while moving, ~40 ms for the equaliser, else up to 1 s.
            let left = wait.saturating_sub(now.elapsed()).as_nanos() as i64 / 100;
            let _ = SetWaitableTimer(timer, &(-left.max(5_000)), 0, None, None, false);
            MsgWaitForMultipleObjectsEx(Some(&[timer]), 1500, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        rest::wake_all();
        glow::free();
        tray::run(false, inst);
        let _ = DeregisterShellHookWindow(hub);
        tear_down(bars);
        HWND_HUB.store(0, Relaxed);
        let _ = DestroyWindow(hub);
    }
}

/// Monitors that should have a bar.
fn wanted() -> Vec<sys::Monitor> {
    let mut m = sys::monitors();
    if !sys::Config::load().everywhere {
        m.truncate(1);
    }
    m
}

type Strip = (Bar, HWND, HWND);

fn auto(bars: &[Strip]) -> bool {
    bars.first().is_some_and(|b| b.0.auto_update())
}

unsafe fn build(inst: HINSTANCE) -> Vec<Strip> {
    let mut v = vec![];
    for m in wanted() {
        let make = |ex, class| {
            CreateWindowExW(
                ex | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class, w!("LiquidBar"), WS_POPUP, m.rect.left, m.rect.top, 1, 1, None, None, Some(inst), None,
            )
            .expect("window")
        };
        let (h, p) = (make(WS_EX_NOACTIVATE, w!("LiquidStrip")), make(WINDOW_EX_STYLE(0), w!("LiquidPanel")));
        WINDOWS.with(|w| w.borrow_mut().push((h.0 as isize, p.0 as isize)));
        let b = Bar::new(h, p, m.device);
        if !b.is_hidden() {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        drop::accept(h, v.len());
        v.push((b, h, p));
    }
    v
}

unsafe fn tear_down(bars: Vec<Strip>) {
    TARGETS.with(|t| t.borrow_mut().clear());
    WINDOWS.with(|w| w.borrow_mut().clear());
    for (mut b, h, p) in bars {
        let _ = RevokeDragDrop(h);
        b.shutdown();
        std::mem::drop(b);
        let _ = DestroyWindow(p);
        let _ = DestroyWindow(h);
    }
}
