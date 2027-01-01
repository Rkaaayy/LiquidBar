//! System odds and ends: stats, clock, hot keys, hiding the stock taskbar,
//! run-at-startup and the settings file.
use crate::opts::Opts;
use crate::apps::{class_of, Ident, Pin};
use crate::text::wide;
use std::path::{Path, PathBuf};
use windows::core::{w, BOOL, PCWSTR};
use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default)]
pub struct Stats {
    last: (u64, u64),
    pub cpu: f32,
    pub mem: f32,
    /// None on a desktop PC.
    pub battery: Option<crate::battery::Battery>,
    meter: crate::battery::Meter,
}

impl Stats {
    pub fn update(&mut self) {
        unsafe {
            let q = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
            let (mut i, mut k, mut u) = Default::default();
            if GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_ok() {
                let (idle, total) = (q(i), q(k) + q(u)); // kernel time includes idle
                let dt = total.saturating_sub(self.last.1);
                if self.last.1 > 0 && dt > 0 {
                    self.cpu = 1.0 - idle.saturating_sub(self.last.0) as f32 / dt as f32;
                }
                self.last = (idle, total);
            }
            let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                self.mem = m.dwMemoryLoad as f32 / 100.0;
            }
        }
        self.battery = self.meter.read();
    }
}

/// Segoe Fluent glyph for the current connection.
pub fn network_glyph() -> char {
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else {
        return '\u{F384}';
    };
    if p.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::None) {
        return '\u{F384}';
    }
    if p.IsWlanConnectionProfile().unwrap_or(false) { '\u{E701}' } else { '\u{E839}' }
}

/// (time, date) in the user's own regional format.
pub fn clock(seconds: bool) -> (String, String) {
    use windows::Win32::Globalization::*;
    unsafe {
        let (mut t, mut d) = ([0u16; 64], [0u16; 64]);
        let a = GetTimeFormatEx(PCWSTR::null(), if seconds { Default::default() } else { TIME_NOSECONDS }, None, None, Some(&mut t));
        let b = GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd d MMM"), Some(&mut d), PCWSTR::null());
        let s = |b: &[u16], n: i32| String::from_utf16_lossy(&b[..(n - 1).max(0) as usize]);
        (s(&t, a), s(&d, b))
    }
}

/// Taps Win, or Win+key.
pub fn win_key(key: Option<char>) {
    let k = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, dwExtraInfo: crate::keys::OURS, ..Default::default() },
        },
    };
    let mut v = vec![k(VK_LWIN.0, false)];
    if let Some(c) = key {
        v.extend([k(c as u16, false), k(c as u16, true)]);
    }
    v.push(k(VK_LWIN.0, true));
    unsafe {
        SendInput(&v, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn monitor(m: HMONITOR) -> MONITORINFO {
    let mut i = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(m, &mut i);
    }
    i
}

/// Does this window cover the whole monitor, as games and videos do?
pub fn covers(f: HWND, mon: RECT) -> bool {
    unsafe {
        let mut r = RECT::default();
        if f.is_invalid() || GetWindowRect(f, &mut r).is_err() {
            return false;
        }
        r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom
            && IsWindowVisible(f).as_bool()
            && !IsIconic(f).as_bool()
            && !matches!(class_of(f).as_str(), "Progman" | "WorkerW" | "XamlExplorerHostIslandWindow" | "Windows.UI.Core.CoreWindow" | "Shell_TrayWnd" | "LiquidPanel" | "LiquidStrip" | "LiquidRest")
    }
}

// ---- the stock taskbar ---------------------------------------------------

/// Explorer's own taskbars: one per monitor.
fn trays() -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        if matches!(class_of(h).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            (*(l.0 as *mut Vec<HWND>)).push(h);
        }
        true.into()
    }
    let mut v: Vec<HWND> = vec![];
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
        // Other shells, and our own tray window, use the same class names.
        let pid = |h| {
            let mut p = 0;
            GetWindowThreadProcessId(h, Some(&mut p));
            p
        };
        let explorer = pid(GetShellWindow());
        v.retain(|h| pid(*h) == explorer);
    }
    v
}

pub fn explorer_tray() -> Option<HWND> {
    trays().into_iter().find(|h| class_of(*h) == "Shell_TrayWnd")
}

fn on_monitor(h: HWND, mon: RECT) -> bool {
    monitor(unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) }).rcMonitor == mon
}

pub fn tray_visible(mon: RECT) -> bool {
    trays().into_iter().any(|h| on_monitor(h, mon) && unsafe { IsWindowVisible(h) }.as_bool())
}

pub fn show_tray(mon: RECT, on: bool) {
    for h in trays().into_iter().filter(|h| on_monitor(*h, mon)) {
        unsafe {
            let _ = ShowWindow(h, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
}

fn appbar_data() -> windows::Win32::UI::Shell::APPBARDATA {
    windows::Win32::UI::Shell::APPBARDATA { cbSize: std::mem::size_of::<windows::Win32::UI::Shell::APPBARDATA>() as u32, ..Default::default() }
}

/// Windows' own "automatically hide the taskbar". While our bar hides itself
/// this has to be on, or the hidden stock taskbar keeps its strip reserved.
pub fn stock_autohide() -> bool {
    use windows::Win32::UI::Shell::*;
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut appbar_data()) as u32 & ABS_AUTOHIDE != 0 }
}

pub fn set_stock_autohide(on: bool) {
    use windows::Win32::UI::Shell::*;
    let mut d = appbar_data();
    d.hWnd = explorer_tray().unwrap_or_default();
    d.lParam = LPARAM(if on { ABS_AUTOHIDE } else { ABS_ALWAYSONTOP } as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut d);
    }
}

/// Bytes received and sent so far by the real network adapters.
pub fn traffic() -> (u64, u64) {
    use windows::Win32::NetworkManagement::IpHelper::*;
    unsafe {
        let mut t = std::ptr::null_mut();
        if GetIfTable2(&mut t).is_err() {
            return (0, 0);
        }
        let all = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        // Flags: hardware adapter, but not the filter layers stacked on it.
        let real = all.iter().filter(|r| r.InterfaceAndOperStatusFlags._bitfield & 3 == 1);
        let sum = real.fold((0, 0), |a, r| (a.0 + r.InOctets, a.1 + r.OutOctets));
        FreeMibTable(t as _);
        sum
    }
}

/// "1.4 MB/s"
pub fn rate(b: f32) -> String {
    match b {
        b if b >= 1e7 => format!("{:.0} MB/s", b / 1e6),
        b if b >= 1e6 => format!("{:.1} MB/s", b / 1e6),
        b => format!("{:.0} KB/s", b / 1e3),
    }
}

/// Seconds since the mouse or keyboard was last touched.
pub fn idle() -> u32 {
    let mut l = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        let _ = GetLastInputInfo(&mut l);
        GetTickCount().wrapping_sub(l.dwTime) / 1000
    }
}

pub fn alarm() {
    use windows::Win32::Media::Audio::*;
    let f = format!(r"{}\Media\Alarm01.wav", std::env::var("windir").unwrap_or_default());
    unsafe {
        let _ = PlaySoundW(PCWSTR(crate::text::wide(&f).as_ptr()), None, SND_FILENAME | SND_ASYNC);
    }
}
pub fn quiet() {
    unsafe {
        let _ = windows::Win32::Media::Audio::PlaySoundW(PCWSTR::null(), None, Default::default());
    }
}

/// Ctrl+V into the window that has the keyboard.
pub fn paste() {
    let k = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, dwExtraInfo: crate::keys::OURS, ..Default::default() },
        },
    };
    let v = [k(VK_CONTROL, false), k(VK_V, false), k(VK_V, true), k(VK_CONTROL, true)];
    unsafe {
        SendInput(&v, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Lifts a window above the others without giving it the keyboard, which
/// Windows does not allow in the middle of a drag.
pub fn raise(h: isize) {
    let h = HWND(h as _);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
            for z in [HWND_TOPMOST, HWND_NOTOPMOST] {
                let _ = SetWindowPos(h, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
        }
    }
}

/// Stops the PC and its screen from going to sleep while on.
pub fn keep_awake(on: bool) {
    use windows::Win32::System::Power::*;
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
    }
}

/// Force-closes the program a window belongs to, as Task Manager does.
pub fn end_task(h: isize) {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(HWND(h as _), Some(&mut pid));
        if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(p, 1);
            let _ = CloseHandle(p);
        }
    }
}

/// Did the user choose in Windows to always show this program's tray icon?
pub fn tray_promoted(exe: &str) -> bool {
    let file = |s: &str| s.rsplit('\\').next().unwrap_or("").to_lowercase();
    let want = file(exe);
    let root = w!(r"Control Panel\NotifyIconSettings");
    unsafe {
        let mut k = HKEY::default();
        if want.is_empty() || RegOpenKeyExW(HKEY_CURRENT_USER, root, None, KEY_READ, &mut k).is_err() {
            return false;
        }
        let mut found = false;
        for i in 0.. {
            let (mut name, mut n) = ([0u16; 128], 128u32);
            if RegEnumKeyExW(k, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            let sub = PCWSTR(name.as_ptr());
            let (mut on, mut size) = (0u32, 4u32);
            let ok = RegGetValueW(k, sub, w!("IsPromoted"), RRF_RT_REG_DWORD, None, Some(&mut on as *mut _ as _), Some(&mut size)).is_ok();
            if !ok || on == 0 {
                continue;
            }
            let (mut p, mut size) = ([0u16; 512], 1024u32);
            if RegGetValueW(k, sub, w!("ExecutablePath"), RRF_RT_REG_SZ, None, Some(p.as_mut_ptr() as _), Some(&mut size)).is_ok() {
                let s = String::from_utf16_lossy(&p[..p.iter().position(|c| *c == 0).unwrap_or(0)]);
                if file(&s) == want {
                    found = true;
                    break;
                }
            }
        }
        let _ = RegCloseKey(k);
        found
    }
}

pub struct Monitor {
    pub device: String,
    pub handle: HMONITOR,
    pub rect: RECT,
    pub work: RECT,
    pub primary: bool,
}

/// All monitors, the primary one first.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        let mut i = MONITORINFOEXW::default();
        i.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(m, &mut i.monitorInfo).as_bool() {
            let n = i.szDevice.iter().position(|c| *c == 0).unwrap_or(32);
            (*(l.0 as *mut Vec<Monitor>)).push(Monitor {
                device: String::from_utf16_lossy(&i.szDevice[..n]),
                handle: m,
                rect: i.monitorInfo.rcMonitor,
                work: i.monitorInfo.rcWork,
                primary: i.monitorInfo.dwFlags & 1 != 0,
            });
        }
        true.into()
    }
    let mut v: Vec<Monitor> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| !m.primary);
    v
}

/// Pictures a second a display shows.
pub fn refresh_rate(device: &str) -> f32 {
    let mut d = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let name = wide(device);
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut d) }.as_bool();
    if ok && d.dmDisplayFrequency > 1 { d.dmDisplayFrequency.max(24) as f32 } else { 60.0 }
}

/// Hands memory we are done with back to Windows, which otherwise keeps it
/// ready for us, and unloads what only an open panel needed.
pub fn tidy_memory() {
    use windows::Win32::System::Memory::*;
    unsafe {
        windows::Win32::System::Com::CoFreeUnusedLibrariesEx(0, None);
        let version_flags = [1u32, 0];
        let _ = HeapSetInformation(None, HeapOptimizeResources, Some(version_flags.as_ptr() as _), 8);
    }
}

/// The scale factor and the work area with only Explorer's taskbar in it.
/// `extra` is what we reserved on top ourselves.
pub fn metrics(m: &Monitor, extra: i32) -> (f32, RECT) {
    let (mut dx, mut dy) = (96, 96);
    unsafe {
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(m.handle, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    let s = dx as f32 / 96.0;
    let mut w = m.work;
    w.bottom += extra;
    if !tray_visible(m.rect) {
        // Hidden by us it keeps its strip, unless it hides itself anyway.
        w.bottom = m.rect.bottom - if stock_autohide() { 0 } else { (48.0 * s) as i32 };
    }
    (s, w)
}

/// Taskbar setting "show my taskbar apps on": 0 everywhere, 1 main taskbar and
/// where the window is, 2 only where the window is.
pub fn taskbar_mode() -> u32 {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe {
        let k = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
        let _ = RegGetValueW(HKEY_CURRENT_USER, k, w!("MMTaskbarMode"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n));
    }
    v
}

pub fn set_work_area(mut r: RECT) {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut r as *mut _ as _), SPIF_SENDCHANGE);
    }
}

/// Reserves `extra` pixels on top of the space the (hidden) stock taskbar
/// already holds, the documented way, so maximised windows stop above the bar.
/// Zero gives the space back.
pub fn reserve(hwnd: HWND, mon: RECT, held: i32, extra: i32, top: bool) {
    crate::tray::aside(|| ask_space(hwnd, mon, held, extra, top));
}

fn ask_space(hwnd: HWND, mon: RECT, held: i32, extra: i32, top: bool) {
    use windows::Win32::UI::Shell::*;
    let mut d = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: WM_APP + 9, // notifications are not needed
        uEdge: if top { ABE_TOP } else { ABE_BOTTOM },
        rc: if top { RECT { bottom: mon.top + extra, ..mon } } else { RECT { top: mon.bottom - held - extra, bottom: mon.bottom - held, ..mon } },
        ..Default::default()
    };
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut d);
        if extra > 0 {
            SHAppBarMessage(ABM_NEW, &mut d);
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
    }
}

/// A second, idle copy of the program that only waits for the bar to exit and
/// then puts the stock taskbar back, even if the bar crashed or was killed.
pub fn spawn_guard() {
    let mut a = vec![std::process::id() as i32, stock_autohide() as i32];
    for m in monitors() {
        let w = metrics(&m, 0).1;
        a.extend([w.left, w.top, w.right, w.bottom]);
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--guard").args(a.iter().map(|v| v.to_string())).spawn();
    }
}

pub fn guard(a: &[i32]) {
    let [pid, auto, rects @ ..] = a else { return };
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, *pid as u32) {
            WaitForSingleObject(p, INFINITE);
        }
        // If a new bar has already taken over, leave things to it.
        std::thread::sleep(std::time::Duration::from_millis(700));
        if find_bar().is_some() {
            return;
        }
        if stock_autohide() != (*auto != 0) {
            set_stock_autohide(*auto != 0);
        }
        for m in monitors().iter().filter(|m| !tray_visible(m.rect)) {
            show_tray(m.rect, true);
            let old = rects.chunks_exact(4).map(|r| RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] });
            if let Some(w) = old.into_iter().find(|w| w.left == m.rect.left && w.right == m.rect.right && w.bottom <= m.rect.bottom) {
                set_work_area(w);
            }
        }
    }
}

// ---- odds and ends for the panels ----------------------------------------

/// "5 min" since a WinRT timestamp.
pub fn ago(t: i64) -> String {
    let f = unsafe { GetSystemTimeAsFileTime() };
    let now = (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64;
    match (now - t).max(0) / 600_000_000 {
        0 => "now".into(),
        m @ 1..=59 => format!("{m} min"),
        m @ 60..=1439 => format!("{} h", m / 60),
        m => format!("{} d", m / 1440),
    }
}

/// Name of the network we are on, e.g. the Wi-Fi name.
pub fn network_name() -> String {
    NetworkInformation::GetInternetConnectionProfile().and_then(|p| p.ProfileName()).map(|s| s.to_string()).unwrap_or_default()
}

/// One month, `offset` from this one.
pub struct Month {
    pub title: String,
    pub days: u32,
    /// Cells to skip before the 1st, honouring the user's first day of week.
    pub lead: u32,
    pub today: Option<u32>,
    pub names: Vec<String>,
}

pub fn month(offset: i32) -> Month {
    use windows::Win32::Globalization::*;
    unsafe {
        let now = GetLocalTime();
        let m = now.wYear as i32 * 12 + now.wMonth as i32 - 1 + offset;
        let (y, mo) = (m.div_euclid(12), m.rem_euclid(12) + 1);
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let days = [31, 28 + leap as u32, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][mo as usize - 1];
        // Weekday of the 1st, Monday = 0 (Sakamoto's method, shifted).
        let k = if mo < 3 { y - 1 } else { y };
        let wd = (k + k / 4 - k / 100 + k / 400 + [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][mo as usize - 1] + 1 + 6).rem_euclid(7) as u32;
        let mut b = [0u16; 80];
        let n = GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut b));
        let first = if n > 1 { (b[0] as u32).saturating_sub(48).min(6) } else { 0 };
        let st = SYSTEMTIME { wYear: y as u16, wMonth: mo as u16, wDay: 1, ..Default::default() };
        let n = GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&st), w!("MMMM yyyy"), Some(&mut b), PCWSTR::null());
        let title = String::from_utf16_lossy(&b[..(n - 1).max(0) as usize]);
        let names = (0..7)
            .map(|i| {
                let n = GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTESTDAYNAME1 + (first + i) % 7, Some(&mut b));
                String::from_utf16_lossy(&b[..(n - 1).max(0) as usize])
            })
            .collect();
        Month { title, days, lead: (wd + 7 - first) % 7, today: (offset == 0).then_some(now.wDay as u32), names }
    }
}

const THEME: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

pub fn dark_mode() -> bool {
    let (mut v, mut n) = (1u32, 4u32);
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, THEME, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n));
    }
    v == 0
}

pub fn set_dark_mode(on: bool) {
    let v = !on as u32;
    unsafe {
        for k in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, THEME, k, REG_DWORD.0, Some(&v as *const _ as _), 4);
        }
        let _ = SendNotifyMessageW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("ImmersiveColorSet").0 as isize));
    }
}

/// Window class and mutex name: the exe's own name, so differently named
/// copies can run side by side.
pub fn instance_name() -> String {
    let e = std::env::current_exe().unwrap_or_default();
    e.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_else(|| "liquidbar".into())
}

pub fn find_bar() -> Option<HWND> {
    unsafe { FindWindowW(PCWSTR(wide(&instance_name()).as_ptr()), None).ok() }
}

// ---- run at startup ------------------------------------------------------

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

/// Where Task Manager's Startup page notes what the user switched off.
const APPROVED: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
#[cfg(not(test))]
const ENTRY: PCWSTR = w!("LiquidBar");
#[cfg(test)]
const ENTRY: PCWSTR = w!("LiquidBarTest");

fn autostart_line() -> String {
    format!("\"{}\"", std::env::current_exe().unwrap_or_default().display())
}

/// Will Windows really start this copy? Not if the entry is for another
/// folder, or was switched off in Task Manager.
pub fn autostart() -> bool {
    let mut state = [0u8; 12];
    let mut m = state.len() as u32;
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, APPROVED, ENTRY, RRF_RT_REG_BINARY, None, Some(state.as_mut_ptr() as _), Some(&mut m));
    }
    run_entry().is_some_and(|l| l.eq_ignore_ascii_case(&autostart_line())) && state[0] & 1 == 0
}

/// What Windows is told to start, quotes and all.
fn run_entry() -> Option<String> {
    let mut p = [0u16; 1024];
    let mut n = std::mem::size_of_val(&p) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, ENTRY, RRF_RT_REG_SZ, None, Some(p.as_mut_ptr() as _), Some(&mut n)) }.ok().ok()?;
    let len = p.iter().position(|c| *c == 0).unwrap_or(p.len());
    Some(String::from_utf16_lossy(&p[..len]))
}

pub fn set_autostart(on: bool) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, ENTRY);
        if on {
            let v = wide(&autostart_line());
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, ENTRY, REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, ENTRY);
        }
    }
}

// ---- settings file -------------------------------------------------------

pub struct Config {
    pub replace: bool,
    /// A bar on every monitor, not just the main one.
    pub everywhere: bool,
    pub pins: Vec<Pin>,
    /// Start panel pins; None until the user changes them.
    pub start: Option<Vec<String>>,
    pub opts: Opts,
}

/// In the user's profile, so it outlives updates and moves of the program.
fn cfg_path() -> PathBuf {
    let n = instance_name();
    // A second download is called "LiquidBar (1)" but is still LiquidBar.
    let n = if n.starts_with("liquidbar") { "liquidbar" } else { &n };
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiquidBar").join(format!("{n}.cfg"))
}

/// Where Start's icons are kept ready.
pub fn icon_file() -> PathBuf {
    cfg_path().with_extension("icons")
}

/// Up to version 1.0.3 the file was beside the program: this copy, or the one
/// that starts with Windows.
fn old_cfg() -> Option<String> {
    let run = run_entry().map(|l| PathBuf::from(l.trim_matches('"')));
    [std::env::current_exe().ok(), run].into_iter().flatten().find_map(|p| whole(&p.with_file_name("liquidbar.cfg")))
}

/// The text of a settings file, unless it is missing or damaged.
fn whole(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().filter(|s| s.contains("replace_taskbar=") && !s.contains('\0'))
}

fn read_cfg(p: &Path) -> Option<String> {
    whole(p).or_else(|| whole(&p.with_extension("bak")))
}

/// Written aside and then moved into place, keeping the one before: whenever
/// the power fails, one of the two is complete.
fn write_cfg(p: &Path, s: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(s.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if whole(p).is_some() {
        let _ = std::fs::rename(p, p.with_extension("bak"));
    }
    std::fs::rename(&tmp, p)
}

impl Config {
    pub fn load() -> Config {
        let path = cfg_path();
        let kept = read_cfg(&path);
        let moved = kept.is_none();
        let Some(s) = kept.or_else(old_cfg) else {
            let c = Config { replace: true, everywhere: true, pins: crate::apps::import_pins(), start: None, opts: Opts::default() };
            // One that is there but cannot be read right now is not ours to replace.
            if !path.exists() {
                c.save();
            }
            return c;
        };
        let mut c = Config { replace: true, everywhere: true, pins: vec![], start: None, opts: Opts::default() };
        for l in s.lines() {
            match l.split_once('=') {
                Some(("replace_taskbar", v)) => c.replace = v.trim() == "yes",
                Some(("all_monitors", v)) => c.everywhere = v.trim() == "yes",
                Some((k, v)) if k.starts_with("set.") => c.opts.read(&k[4..], v),
                Some(("start", v)) => {
                    let l = c.start.get_or_insert_default();
                    if !v.is_empty() {
                        l.push(v.into());
                    }
                }
                Some(("pin", v)) => {
                    let f: Vec<&str> = v.split('\t').collect();
                    if let [name, launch, aumid, exe] = f[..] {
                        c.pins.push(Pin { name: name.into(), launch: launch.into(), id: Ident::new(aumid, exe) });
                    }
                }
                _ => {}
            }
        }
        if moved {
            c.save();
        }
        c
    }

    pub fn save(&self) {
        let yes = |b: bool| if b { "yes" } else { "no" };
        let mut s = format!("replace_taskbar={}\nall_monitors={}\n", yes(self.replace), yes(self.everywhere));
        s += &self.opts.write();
        for p in &self.pins {
            s += &format!("pin={}\t{}\t{}\t{}\n", p.name, p.launch, p.id.aumid, p.id.exe);
        }
        if let Some(l) = &self.start {
            s += "start=\n"; // an empty list is a choice too
            for t in l {
                s += &format!("start={t}\n");
            }
        }
        let _ = write_cfg(&cfg_path(), &s);
    }
}

pub fn virtual_screen() -> RECT {
    unsafe {
        let g = |i| GetSystemMetrics(i);
        let (l, t) = (g(SM_XVIRTUALSCREEN), g(SM_YVIRTUALSCREEN));
        RECT { left: l, top: t, right: l + g(SM_CXVIRTUALSCREEN), bottom: t + g(SM_CYVIRTUALSCREEN) }
    }
}

pub fn animations_enabled() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), Default::default());
    }
    on.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes a strip off the real screen for a moment.
    #[test]
    #[ignore]
    fn space_can_be_asked_for_again() {
        unsafe {
            let h = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let m = monitors().remove(0);
            let got = || {
                std::thread::sleep(std::time::Duration::from_millis(500));
                monitors()[0].work.top - m.work.top
            };
            let mut seen = vec![];
            for tray in [false, true] {
                crate::tray::run(tray, Default::default());
                // A LiquidBar in use answers the new tray by placing itself again.
                std::thread::sleep(std::time::Duration::from_secs(3));
                for ask in [ask_space, reserve] {
                    ask(h, m.rect, 0, 20, true);
                    seen.push(got());
                }
            }
            reserve(h, m.rect, 0, 0, true);
            seen.push(got());
            crate::tray::run(false, Default::default());
            let _ = DestroyWindow(h);
            println!("no tray: plain, fixed; tray in front: plain, fixed; given back: {seen:?}");
            assert_eq!((seen[1], seen[3], seen[4]), (20, 20, 0));
        }
    }

    #[test]
    fn settings_survive_a_damaged_file() {
        let d = std::env::temp_dir().join(format!("lb-cfg-{}", std::process::id()));
        let p = d.join("a.cfg");
        assert!(read_cfg(&p).is_none());
        write_cfg(&p, "replace_taskbar=yes\nset.tint=1\n").unwrap();
        write_cfg(&p, "replace_taskbar=yes\nset.tint=2\n").unwrap();
        assert!(read_cfg(&p).unwrap().contains("tint=2"));
        for bad in ["", "\0\0\0\0"] {
            std::fs::write(&p, bad).unwrap(); // what a power cut can leave
            assert!(read_cfg(&p).unwrap().contains("tint=1"));
        }
        write_cfg(&p, "replace_taskbar=yes\nset.tint=3\n").unwrap();
        std::fs::remove_file(&p).unwrap();
        assert!(read_cfg(&p).unwrap().contains("tint=1")); // the damaged one was not kept
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    #[ignore]
    fn starts_with_windows() {
        set_autostart(true);
        let on = autostart();
        let off = [3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, APPROVED, ENTRY, REG_BINARY.0, Some(off.as_ptr() as _), 12);
        }
        let blocked = autostart();
        set_autostart(true); // must undo Task Manager's block
        let again = autostart();
        let other = wide("\"C:\\elsewhere\\LiquidBar.exe\"");
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, ENTRY, REG_SZ.0, Some(other.as_ptr() as _), other.len() as u32 * 2);
        }
        let elsewhere = autostart();
        set_autostart(false);
        assert_eq!((on, blocked, again, elsewhere, autostart()), (true, false, true, false, false));
    }
    /// Prints totals to compare with Get-NetAdapterStatistics.
    #[test]
    #[ignore]
    fn traffic_totals() {
        println!("TRAFFIC {:?}", super::traffic());
    }
}
