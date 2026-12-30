//! Updates from the project's GitHub releases. The download is checked against
//! the checksum GitHub publishes, put in place of the running program, and
//! started; if any step fails the version in use stays.
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Data::Json::JsonObject;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const REPO: &str = "Rkaaayy/LiquidBar";
/// Another place to look, set when building; only for testing updates.
const FEED: Option<&str> = option_env!("LIQUIDBAR_FEED");
const DAY: Duration = Duration::from_secs(24 * 3600);
const LIMIT: usize = 32 << 20;

#[derive(Clone, PartialEq)]
enum State {
    Idle,
    Checking,
    Latest,
    Loading(String, u32),
    /// In place; the next start runs it.
    Ready(String),
    /// This copy was just started by an update.
    Updated,
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
/// Restart as soon as it is ready, as the user asked for it.
static NOW: AtomicBool = AtomicBool::new(false);
static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

fn set(s: State) {
    *STATE.lock().unwrap() = s;
    crate::post(crate::WM_WORK);
}

/// The release tag when built for a release, else the version in Cargo.toml.
pub fn version() -> &'static str {
    let v = option_env!("LIQUIDBAR_VERSION").unwrap_or("").trim_start_matches('v');
    if v.is_empty() { env!("CARGO_PKG_VERSION") } else { v }
}

fn newer(a: &str, than: &str) -> bool {
    let n = |s: &str| -> Option<[u32; 3]> {
        let v: Vec<u32> = s.trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
        v.try_into().ok()
    };
    matches!((n(a), n(than)), (Some(a), Some(b)) if a > b)
}

/// Title, small print, and whether a click does something.
pub fn row() -> (String, String, bool) {
    let v = format!("This is version {}", version());
    match &*STATE.lock().unwrap() {
        State::Idle => ("Check for updates".into(), v, true),
        State::Checking => ("Checking for updates…".into(), v, false),
        State::Latest => ("LiquidBar is up to date".into(), v, true),
        State::Loading(n, p) => (format!("Downloading version {n}"), format!("{p}%"), false),
        State::Ready(n) => (format!("Restart LiquidBar to use version {n}"), "Your settings stay as they are".into(), true),
        State::Updated => (format!("Updated to version {}", version()), "Click to check again".into(), true),
        State::Failed(e) => ("Couldn't update".into(), e.clone(), true),
    }
}

/// Looks for a newer version and installs it. `now`: restart into it at once.
pub fn begin(now: bool) {
    let mut s = STATE.lock().unwrap();
    if now {
        NOW.store(true, Relaxed);
    }
    if matches!(*s, State::Checking | State::Loading(..) | State::Ready(_)) {
        return;
    }
    *s = State::Checking;
    std::mem::drop(s);
    crate::post(crate::WM_WORK);
    std::thread::spawn(|| {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        set(match get() {
            Ok(Some(v)) => State::Ready(v),
            Ok(None) => State::Latest,
            Err(e) => {
                // Offline, most likely: sooner than tomorrow.
                *NEXT.lock().unwrap() = Some(Instant::now() + DAY / 12);
                State::Failed(e)
            }
        });
        if !matches!(*STATE.lock().unwrap(), State::Ready(_)) {
            NOW.store(false, Relaxed);
        }
    });
}

/// Called every second: starts the daily check when that is switched on.
pub fn tick(auto: bool) {
    let mut n = NEXT.lock().unwrap();
    let soon = if crate::pretend("update") { 2 } else { 60 };
    let at = *n.get_or_insert_with(|| {
        tidy();
        Instant::now() + Duration::from_secs(soon)
    });
    if auto && Instant::now() >= at {
        *n = Some(Instant::now() + DAY);
        std::mem::drop(n);
        begin(false);
    }
}

/// Starts the new version if it is time to. True when this one must now quit.
pub fn restart(auto: bool, away: impl Fn() -> bool) -> bool {
    if !matches!(*STATE.lock().unwrap(), State::Ready(_)) || !(NOW.load(Relaxed) || auto && away()) {
        return false;
    }
    NOW.store(false, Relaxed);
    let start = || -> std::io::Result<bool> {
        let mut c = std::process::Command::new(place("")?);
        c.args(["--after", &std::process::id().to_string()]).creation_flags(0x0800_0000);
        if std::env::args().any(|a| a == "--keep-taskbar") {
            c.arg("--keep-taskbar");
        }
        let mut c = c.spawn()?;
        // It waits for us to go, so an early exit means it cannot run here.
        std::thread::sleep(Duration::from_millis(1000));
        Ok(c.try_wait()?.is_none())
    };
    if start().unwrap_or(false) {
        return true;
    }
    let back = undo();
    set(State::Failed(if back { "The new version didn't start, so this one was kept" } else { "The new version didn't start. Download it again" }.into()));
    false
}

/// For the new version: wait until the old one has gone.
pub fn after(pid: &str) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::*;
    if let Ok(pid) = pid.parse() {
        unsafe {
            if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(p, 20_000);
                let _ = CloseHandle(p);
            }
        }
    }
    *STATE.lock().unwrap() = State::Updated;
}

/// This program's path, or that of a copy beside it.
fn place(suffix: &str) -> std::io::Result<PathBuf> {
    let e = std::env::current_exe()?;
    let stem = e.file_stem().unwrap_or_default().to_string_lossy().to_string();
    Ok(e.with_file_name(format!("{stem}{suffix}.exe")))
}

/// Removes what an earlier update left behind.
fn tidy() {
    for s in ["-old", "-new"] {
        if let Ok(p) = place(s) {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn undo() -> bool {
    let (Ok(exe), Ok(old), Ok(new)) = (place(""), place("-old"), place("-new")) else { return false };
    old.exists() && (std::fs::rename(&exe, &new).is_ok() || !exe.exists()) && std::fs::rename(&old, &exe).is_ok()
}

fn get() -> Result<Option<String>, String> {
    let api = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let odd = |_| "GitHub's answer made no sense. Try again later".to_string();
    let text = String::from_utf8(fetch(FEED.unwrap_or(&api), &|_| ())?).map_err(|e| odd(e.to_string()))?;
    let read = || -> windows::core::Result<(String, Option<[String; 2]>)> {
        let o = JsonObject::Parse(&HSTRING::from(&text))?;
        let mut file = None;
        for a in o.GetNamedArray(&HSTRING::from("assets"))? {
            let a = a.GetObject()?;
            let s = |k: &str| a.GetNamedString(&HSTRING::from(k)).map(|s| s.to_string());
            if s("name")? == "LiquidBar.exe" {
                file = Some([s("browser_download_url")?, s("digest")?]);
            }
        }
        Ok((o.GetNamedString(&HSTRING::from("tag_name"))?.to_string(), file))
    };
    let (tag, file) = read().map_err(|e| odd(e.to_string()))?;
    if !newer(&tag, version()) {
        return Ok(None);
    }
    let Some([url, digest]) = file else { return Err("The new version has no download yet. Try again later".into()) };
    if FEED.is_none() && !url.starts_with(&format!("https://github.com/{REPO}/releases/download/")) {
        return Err("The download is not where it should be".into());
    }
    let v = tag.trim_start_matches('v').to_string();
    set(State::Loading(v.clone(), 0));
    let exe = fetch(&url, &|p| {
        let mut s = STATE.lock().unwrap();
        if !matches!(&*s, State::Loading(_, q) if *q == p) {
            *s = State::Loading(v.clone(), p);
            std::mem::drop(s);
            crate::post(crate::WM_WORK);
        }
    })?;
    if !exe.starts_with(b"MZ") || digest != format!("sha256:{}", sha256(&exe)) {
        return Err("The download was damaged, so it wasn't installed".into());
    }
    install(&exe).map_err(|_| "LiquidBar can't write to its own folder. Move it to Documents, for example".to_string())?;
    Ok(Some(v))
}

/// Windows lets a running program be renamed, but not overwritten.
fn install(bytes: &[u8]) -> std::io::Result<()> {
    let (exe, old, new) = (place("")?, place("-old")?, place("-new")?);
    let mut f = std::fs::File::create(&new)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::mem::drop(f);
    swap(&exe, &old, &new)
}

fn swap(exe: &Path, old: &Path, new: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(old);
    std::fs::rename(exe, old)?;
    std::fs::rename(new, exe).inspect_err(|_| {
        let _ = std::fs::rename(old, exe);
    })
}

fn sha256(b: &[u8]) -> String {
    let mut h = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut h) };
    h.iter().map(|b| format!("{b:02x}")).collect()
}

struct Net(*mut core::ffi::c_void);
impl Drop for Net {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn split(url: &str) -> Option<(bool, &str, u16, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let tls = scheme == "https";
    let (host, _) = rest.split_once('/')?;
    let path = &rest[host.len()..];
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (host, if tls { 443 } else { 80 }),
    };
    (tls || FEED.is_some()).then_some((tls, host, port, path))
}

/// Downloads into memory, telling how many percent are done.
fn fetch(url: &str, done: &dyn Fn(u32)) -> Result<Vec<u8>, String> {
    let off = |_: windows::core::Error| "Couldn't reach GitHub. Check your internet connection".to_string();
    let (tls, host, port, path) = split(url).ok_or("The download is not where it should be")?;
    let open = |h: *mut core::ffi::c_void| if h.is_null() { Err(off(windows::core::Error::from_thread())) } else { Ok(Net(h)) };
    unsafe {
        let s = open(WinHttpOpen(w!("LiquidBar"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 20_000, 30_000);
        let c = open(WinHttpConnect(s.0, &HSTRING::from(host), port, 0))?;
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = open(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(off)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(off)?;
        let number = |what: u32| {
            let (mut v, mut n) = (0u32, 4u32);
            WinHttpQueryHeaders(r.0, what | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut v as *mut _ as _), &mut n, std::ptr::null_mut()).ok().map(|_| v)
        };
        match number(WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            Some(403 | 429) => return Err("GitHub is busy. Try again in an hour".into()),
            code => return Err(format!("GitHub answered with error {}. Try again later", code.unwrap_or(0))),
        }
        let total = number(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as usize;
        let mut all = vec![];
        let mut b = vec![0u8; 64 << 10];
        loop {
            let mut n = 0u32;
            WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut n).map_err(off)?;
            if n == 0 {
                break;
            }
            all.extend_from_slice(&b[..n as usize]);
            if all.len() > LIMIT {
                return Err("The download is far too big, so it was stopped".into());
            }
            done((all.len() * 100 / total.max(all.len())) as u32);
        }
        if total != 0 && all.len() != total {
            return Err("The download was cut short. Try again".into());
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("v1.0.10", "1.0.9") && newer("2.0.0", "1.9.9") && newer("v1.1.0", "v1.0.99"));
        assert!(!newer("v1.0.3", "1.0.3") && !newer("v1.0.2", "1.0.3"));
        assert!(!newer("nonsense", "1.0.0") && !newer("v1.0.4-beta", "1.0.3") && !newer("", "1.0.0"));
    }

    #[test]
    fn checksum() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn only_secure_addresses() {
        assert_eq!(split("https://a.b/c/d?e=1"), Some((true, "a.b", 443, "/c/d?e=1")));
        assert!(split("nonsense").is_none() && (FEED.is_some() || split("http://a.b/c").is_none()));
    }

    #[test]
    fn a_failed_swap_keeps_the_old_program() {
        let d = std::env::temp_dir().join(format!("lb-swap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (exe, old, new) = (d.join("a.exe"), d.join("a-old.exe"), d.join("a-new.exe"));
        std::fs::write(&exe, "1").unwrap();
        assert!(swap(&exe, &old, &new).is_err()); // nothing was downloaded
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "1");
        std::fs::write(&new, "2").unwrap();
        swap(&exe, &old, &new).unwrap();
        assert_eq!((std::fs::read_to_string(&exe).unwrap(), std::fs::read_to_string(&old).unwrap()), ("2".into(), "1".into()));
        std::fs::remove_dir_all(d).unwrap();
    }
}
