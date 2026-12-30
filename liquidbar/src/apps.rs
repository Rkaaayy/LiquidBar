//! Which apps are pinned, which windows are open, and their icons.
use crate::canvas::{bitmap_info, Mips};
use crate::text::wide;
use std::collections::HashMap;
use std::path::Path;
use windows::core::{Interface, Result, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::Storage::Packaging::Appx::{GetApplicationUserModelId, GetPackageFullName, GetPackagePathByFullName};
use windows::Win32::System::Com::*;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What makes two things "the same app": the AppUserModelID when both have
/// one, otherwise the executable. Both are stored lower-case.
#[derive(Clone, Default, Debug)]
pub struct Ident {
    pub aumid: String,
    pub exe: String,
}

impl Ident {
    pub fn new(aumid: &str, exe: &str) -> Ident {
        let aumid = aumid.to_lowercase();
        let mut exe = exe.to_lowercase();
        if aumid == "microsoft.windows.explorer" && exe.is_empty() {
            exe = format!(r"{}\explorer.exe", std::env::var("windir").unwrap_or_default()).to_lowercase();
        }
        Ident { aumid, exe }
    }
    pub fn same(&self, o: &Ident) -> bool {
        if !self.aumid.is_empty() && !o.aumid.is_empty() {
            return self.aumid == o.aumid;
        }
        if self.exe.is_empty() || o.exe.is_empty() {
            return false;
        }
        // A bare file name (from launcher-style shortcuts) matches on name only.
        let name = |s: &str| s.rsplit('\\').next().unwrap_or("").to_string();
        let full = self.exe.contains('\\') && o.exe.contains('\\');
        if full { self.exe == o.exe } else { name(&self.exe) == name(&o.exe) }
    }
}

#[derive(Clone, Default)]
pub struct Pin {
    pub name: String,
    pub launch: String,
    pub id: Ident,
}

pub struct Win {
    pub hwnd: isize,
    pub title: String,
    pub id: Ident,
    /// Original-case values, for launching and icons.
    pub aumid: String,
    pub exe: String,
}

fn window_text(h: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}

pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}

unsafe fn aumid_from(ps: &IPropertyStore) -> String {
    ps.GetValue(&PKEY_AppUserModel_ID).map(|v| v.to_string()).unwrap_or_default()
}

/// The app a window belongs to. Many Store apps leave it off the window, and
/// then Windows goes by the package their process came from.
unsafe fn aumid_of(h: HWND) -> String {
    let a = SHGetPropertyStoreForWindow::<IPropertyStore>(h).map(|p| aumid_from(&p)).unwrap_or_default();
    if !a.is_empty() {
        return a;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(h, Some(&mut pid));
    package_aumid(pid).unwrap_or_default()
}

unsafe fn package_aumid(pid: u32) -> Option<String> {
    let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut b = [[0u16; 1024]; 3];
    let [id, name, root] = &mut b;
    let size = 1024u32;
    let ok = GetApplicationUserModelId(p, &mut size.clone(), Some(PWSTR(id.as_mut_ptr()))) == ERROR_SUCCESS
        && GetPackageFullName(p, &mut size.clone(), Some(PWSTR(name.as_mut_ptr()))) == ERROR_SUCCESS;
    let _ = CloseHandle(p);
    if !ok || GetPackagePathByFullName(PCWSTR(name.as_ptr()), &mut size.clone(), Some(PWSTR(root.as_mut_ptr()))) != ERROR_SUCCESS {
        return None;
    }
    // A program started by a Store app takes on that app's identity: only
    // believe it of programs that are part of the package.
    inside(&exe_of_pid(pid), &from_wide(root)).then(|| from_wide(id))
}

fn inside(file: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('\\').to_lowercase();
    !dir.is_empty() && file.to_lowercase().strip_prefix(&dir).is_some_and(|r| r.starts_with('\\'))
}

pub unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0;
    GetWindowThreadProcessId(h, Some(&mut pid));
    exe_of_pid(pid)
}

pub unsafe fn exe_of_pid(pid: u32) -> String {
    let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
    let _ = CloseHandle(p);
    if ok { String::from_utf16_lossy(&b[..n as usize]) } else { String::new() }
}

/// The program a process belongs to. Apps built on Edge's web view play their
/// sound from a helper, so walk up to whoever started that.
pub unsafe fn owner_exe(pid: u32) -> String {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let first = exe_of_pid(pid);
    let helper = |e: &str| e.to_lowercase().ends_with(r"\msedgewebview2.exe");
    if !helper(&first) {
        return first;
    }
    let mut parent = std::collections::HashMap::new();
    if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            parent.insert(e.th32ProcessID, e.th32ParentProcessID);
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let mut at = pid;
    for _ in 0..6 {
        let Some(p) = parent.get(&at) else { break };
        at = *p;
        let exe = exe_of_pid(at);
        if !exe.is_empty() && !helper(&exe) {
            return exe;
        }
    }
    first
}

/// The frontmost window of a program.
fn window_of(exe: &str) -> Option<HWND> {
    struct Look<'a>(&'a str, Option<HWND>);
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let l = &mut *(l.0 as *mut Look);
        if is_app_window(h) && exe_of(h).eq_ignore_ascii_case(l.0) {
            l.1 = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut l = Look(exe, None);
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut l as *mut _ as isize));
    }
    l.1
}

pub fn title_of(exe: &str) -> String {
    window_of(exe).map(window_text).unwrap_or_default()
}

/// What to draw a running program's icon and name from.
pub fn target_of(exe: &str) -> String {
    window_of(exe).map_or_else(|| exe.to_string(), |h| launch_target(&unsafe { aumid_of(h) }, exe))
}

unsafe fn is_app_window(h: HWND) -> bool {
    if !IsWindowVisible(h).as_bool() {
        return false;
    }
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    let forced = ex & WS_EX_APPWINDOW.0 != 0;
    let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
    if !forced && (owned || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0) {
        return false;
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
    cloaked == 0 && GetWindowTextLengthW(h) > 0
}

/// Remembers each window's identity: looking it up means opening its process.
#[derive(Default)]
pub struct Scanner(HashMap<isize, (String, String)>);

impl Scanner {
    pub fn windows(&mut self) -> Vec<Win> {
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            if is_app_window(h) {
                (*(l.0 as *mut Vec<HWND>)).push(h);
            }
            true.into()
        }
        let mut hs: Vec<HWND> = vec![];
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut hs as *mut _ as isize));
        }
        self.0.retain(|k, _| hs.iter().any(|h| h.0 as isize == *k));
        hs.iter()
            .map(|h| {
                let key = h.0 as isize;
                let (aumid, exe) = self
                    .0
                    .entry(key)
                    .or_insert_with(|| unsafe { (aumid_of(*h), exe_of(*h)) })
                    .clone();
                // Store apps all share one host process, so its path identifies nothing.
                let host = exe.to_lowercase().ends_with("applicationframehost.exe");
                let exe = if host { String::new() } else { exe };
                Win { hwnd: key, title: window_text(*h), id: Ident::new(&aumid, &exe), aumid, exe }
            })
            .collect()
    }
}

/// Seeds the bar from the shortcuts already pinned to the Windows taskbar.
pub fn import_pins() -> Vec<Pin> {
    let dir = format!(
        r"{}\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar",
        std::env::var("APPDATA").unwrap_or_default()
    );
    let mut out: Vec<Pin> = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            if let Ok(pin) = unsafe { read_link(&p) } {
                if !out.iter().any(|o| o.id.same(&pin.id)) {
                    out.push(pin);
                }
            }
        }
    }
    out.sort_by_key(|p| p.id.aumid != "microsoft.windows.explorer");
    out
}

unsafe fn read_link(p: &Path) -> Result<Pin> {
    let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    let path = p.to_string_lossy().to_string();
    l.cast::<IPersistFile>()?.Load(PCWSTR(wide(&path).as_ptr()), STGM_READ)?;
    let mut b = [0u16; 1024];
    let _ = l.GetPath(&mut b, std::ptr::null_mut(), 0);
    let mut exe = from_wide(&b);
    let mut b = [0u16; 1024];
    let _ = l.GetArguments(&mut b);
    // Squirrel-style shortcuts point at Update.exe and name the real app here.
    if let Some(a) = from_wide(&b).split("--processStart").nth(1) {
        let a = a.trim().trim_matches('"');
        exe = a.split(['"', ' ']).next().unwrap_or("").to_string();
    }
    let aumid = aumid_from(&l.cast()?);
    let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Ok(Pin { name, launch: path, id: Ident::new(&aumid, &exe) })
}

fn from_wide(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

/// Picks how to start (and draw) an app that was found by its window.
pub fn launch_target(aumid: &str, exe: &str) -> String {
    if !aumid.is_empty() {
        let p = format!(r"shell:AppsFolder\{aumid}");
        if unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide(&p).as_ptr()), None) }.is_ok() {
            return p;
        }
    }
    exe.to_string()
}

pub fn display_name(target: &str, exe: &str) -> String {
    unsafe {
        if target.starts_with("shell:") {
            let n = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide(target).as_ptr()), None)
                .and_then(|i| i.GetDisplayName(SIGDN_NORMALDISPLAY));
            if let Ok(n) = n {
                let s = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as _));
                return s;
            }
        }
        description(exe).unwrap_or_else(|| {
            Path::new(exe).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        })
    }
}

unsafe fn description(exe: &str) -> Option<String> {
    let w = wide(exe);
    let n = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
    if n == 0 {
        return None;
    }
    let mut buf = vec![0u8; n as usize];
    GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, n, buf.as_mut_ptr() as _).ok()?;
    let query = |q: &str| {
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        VerQueryValueW(buf.as_ptr() as _, PCWSTR(wide(q).as_ptr()), &mut p, &mut len).as_bool().then_some((p, len))
    };
    let (p, len) = query(r"\VarFileInfo\Translation")?;
    if len < 4 {
        return None;
    }
    let t = std::slice::from_raw_parts(p as *const u16, 2);
    let (p, len) = query(&format!(r"\StringFileInfo\{:04x}{:04x}\FileDescription", t[0], t[1]))?;
    let s = from_wide(std::slice::from_raw_parts(p as *const u16, len as usize));
    (!s.trim().is_empty()).then_some(s)
}

pub fn icon(target: &str) -> Option<Mips> {
    icon_sized(target, 128)
}

/// The icon a window gives itself, for programs whose file has none.
pub fn window_icon(h: HWND, target: &str) -> Option<Mips> {
    unsafe {
        if target.starts_with("shell:") || ExtractIconExW(PCWSTR(wide(target).as_ptr()), -1, None, None, 0) > 0 {
            return None;
        }
        let mut r = 0usize;
        SendMessageTimeoutW(h, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 100, Some(&mut r));
        if r == 0 {
            r = GetClassLongPtrW(h, GCLP_HICON);
        }
        let ic = HICON(r as _);
        let mut i = ICONINFO::default();
        GetIconInfo(ic, &mut i).ok()?;
        let mut b = BITMAP::default();
        GetObjectW(i.hbmMask.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _));
        let _ = DeleteObject(i.hbmMask.into());
        let _ = DeleteObject(i.hbmColor.into());
        icon_bits(ic, b.bmWidth.clamp(16, 256))
    }
}

/// An icon out of a program or .ico file, by index.
pub fn icon_at(path: &str, index: i32) -> Option<Mips> {
    const N: i32 = 32;
    unsafe {
        let mut full = [0u16; 260];
        ExpandEnvironmentStringsW(PCWSTR(wide(path).as_ptr()), Some(&mut full));
        let mut ic = [HICON::default()];
        if PrivateExtractIconsW(&full, index, N, N, Some(&mut ic), None, 0) == 0 || ic[0].is_invalid() {
            return None;
        }
        let m = icon_bits(ic[0], N);
        let _ = DestroyIcon(ic[0]);
        m
    }
}

/// Pixels of an icon. Drawn over black and over white: the difference gives
/// the transparency, whatever kind of mask the icon uses.
pub unsafe fn icon_bits(ic: HICON, n: i32) -> Option<Mips> {
    let mut c = crate::canvas::Canvas::new(n, n);
    let mut on = |bg: u32| {
        c.px().fill(bg);
        let ok = DrawIconEx(c.dc, 0, 0, ic, n, n, 0, None, DI_NORMAL).is_ok();
        let _ = GdiFlush();
        ok.then(|| c.px().to_vec())
    };
    let (b, w) = (on(0)?, on(0xffffff)?);
    let px = b
        .iter()
        .zip(&w)
        .map(|(b, w)| {
            let a = 255 - (w >> 8 & 255).saturating_sub(b >> 8 & 255);
            let f = |s: u32| (b >> s & 255).min(a) << s;
            a << 24 | f(16) | f(8) | f(0)
        })
        .collect();
    Some(Mips::new(n as usize, px))
}

#[allow(non_snake_case)]
pub fn icon_sized(target: &str, N: i32) -> Option<Mips> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide(target).as_ptr()), None).ok()?;
        let bmp = f.GetImage(SIZE { cx: N, cy: N }, SIIGBF_ICONONLY | SIIGBF_SCALEUP).ok()?;
        let mut px = vec![0u32; (N * N) as usize];
        let dc = CreateCompatibleDC(None);
        let mut bi = bitmap_info(N, N);
        GetDIBits(dc, bmp, 0, N as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        let ch = |p: u32| [p >> 24, p >> 16 & 255, p >> 8 & 255, p & 255];
        if px.iter().all(|p| p >> 24 == 0) {
            px.iter_mut().for_each(|p| *p |= 0xff000000);
        }
        if px.iter().any(|p| { let c = ch(*p); c[1..].iter().any(|v| *v > c[0]) }) {
            for p in &mut px {
                let c = ch(*p);
                *p = c[0] << 24 | (c[1] * c[0] / 255) << 16 | (c[2] * c[0] / 255) << 8 | c[3] * c[0] / 255;
            }
        }
        Some(trim(N as usize, px))
    }
}

/// Icons carry wildly different padding (old apps ship a 32px picture in a
/// 128px frame). Crop to the artwork so everything on the bar looks one size.
fn trim(n: usize, px: Vec<u32>) -> Mips {
    let (mut x0, mut y0, mut x1, mut y1) = (n, n, 0, 0);
    for (i, p) in px.iter().enumerate() {
        if p >> 24 > 20 {
            let (x, y) = (i % n, i / n);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Mips::new(n, px);
    }
    let side = ((x1 - x0).max(y1 - y0) + 1) & !1;
    if side + 6 >= n {
        return Mips::new(n, px);
    }
    let ox = ((x0 + x1) as i32 - side as i32) / 2;
    let oy = ((y0 + y1) as i32 - side as i32) / 2;
    let mut out = vec![0u32; side * side];
    for y in 0..side {
        for x in 0..side {
            let (sx, sy) = (ox + x as i32, oy + y as i32);
            if sx >= 0 && sy >= 0 && sx < n as i32 && sy < n as i32 {
                out[y * side + x] = px[sy as usize * n + sx as usize];
            }
        }
    }
    Mips::new(side, out)
}

pub fn launch(target: &str) {
    exec(target, "", "");
}

pub fn exec(file: &str, args: &str, dir: &str) {
    let (t, a, d) = (file.to_string(), wide(args), wide(dir));
    // Off the UI thread: a UAC prompt or slow disk must not freeze the bar.
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        ShellExecuteW(None, PCWSTR::null(), PCWSTR(wide(&t).as_ptr()), PCWSTR(a.as_ptr()), if d.len() > 1 { PCWSTR(d.as_ptr()) } else { PCWSTR::null() }, SW_SHOWNORMAL);
    });
}

#[cfg(test)]
mod tests {
    use super::{inside, Ident};

    #[test]
    fn package_folder() {
        let dir = r"C:\Program Files\WindowsApps\Chat_1";
        assert!(inside(r"c:\program files\windowsapps\chat_1\Chat.exe", dir));
        assert!(!inside(r"C:\Program Files\WindowsApps\Chat_12\Chat.exe", dir));
        assert!(!inside(r"C:\Tools\code.exe", dir) && !inside(r"C:\Tools\code.exe", ""));
    }

    /// Lists what each open window is taken for.
    #[test]
    #[ignore]
    fn open_apps() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        for w in super::Scanner::default().windows() {
            let t = super::launch_target(&w.aumid, &w.exe);
            println!("{} | {t} | {}", w.exe.rsplit('\\').next().unwrap_or(""), super::display_name(&t, &w.exe));
        }
    }

    #[test]
    fn app_identity() {
        let id = Ident::new;
        // Same AUMID wins, whatever the paths say; different AUMIDs never match.
        assert!(id("Chrome", r"C:\a\chrome.exe").same(&id("chrome", "")));
        assert!(!id("Chrome", r"C:\a\chrome.exe").same(&id("Chrome._app", r"C:\a\chrome.exe")));
        // Without one on either side, the executable decides.
        assert!(id("Vendor.App", r"C:\a\App.exe").same(&id("", r"c:\A\app.EXE")));
        assert!(!id("", r"C:\a\app.exe").same(&id("", r"C:\b\app.exe")));
        // Launcher shortcuts only know the file name.
        assert!(id("", "Discord.exe").same(&id("", r"C:\x\app-1.2\discord.exe")));
        assert!(!id("", "").same(&id("", "")));
        assert!(id("Microsoft.Windows.Explorer", "").same(&id("", &format!(r"{}\explorer.exe", std::env::var("windir").unwrap()))));
    }
}
