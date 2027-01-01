//! Which apps use the camera, microphone or location right now. Windows keeps
//! a record for its own privacy settings and says when it changes; nothing is
//! stored by us, and nothing is polled while none of them is in use.
use crate::apps;
use std::collections::HashMap;
use std::sync::Mutex;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Camera,
    Mic,
    Location,
}

impl Kind {
    pub fn name(self) -> &'static str {
        ["Camera", "Microphone", "Location"][self as usize]
    }
    pub fn glyph(self) -> char {
        ['\u{E714}', '\u{E720}', '\u{E81D}'][self as usize]
    }
    /// The colours an iPhone uses.
    pub fn colour(self) -> [f32; 3] {
        [[0.20, 0.78, 0.35], [1.0, 0.58, 0.0], [0.04, 0.52, 1.0]][self as usize]
    }
    pub fn settings(self) -> &'static str {
        ["ms-settings:privacy-webcam", "ms-settings:privacy-microphone", "ms-settings:privacy-location"][self as usize]
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Use {
    pub kind: Kind,
    pub app: String,
}

/// What is in use, without repeats and in a fixed order.
pub fn kinds(u: &[Use]) -> Vec<Kind> {
    [Kind::Camera, Kind::Mic, Kind::Location].into_iter().filter(|k| u.iter().any(|u| u.kind == *k)).collect()
}

/// The apps using these, without repeats.
pub fn names(u: &[Use]) -> String {
    let mut v: Vec<&str> = vec![];
    for u in u {
        if !v.contains(&u.app.as_str()) {
            v.push(&u.app);
        }
    }
    v.join(", ")
}

static NOW: Mutex<Vec<Use>> = Mutex::new(vec![]);

pub fn current() -> Vec<Use> {
    NOW.lock().unwrap().clone()
}

pub fn start() {
    std::thread::spawn(|| unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        watch();
    });
}

const SECOND: u64 = 10_000_000;
/// A glance at the location takes milliseconds; keep it up long enough to see.
const AT_LEAST: u64 = 4 * SECOND;

/// `t` is when use began and ended, `now` and `boot` in the same units.
/// An end of 0 means still in use, unless it was left behind by a power cut.
fn in_use(t: (u64, u64), now: u64, boot: u64) -> bool {
    t.0 > boot && (t.1 == 0 || now.saturating_sub(t.0) < AT_LEAST)
}

unsafe fn watch() {
    let mut root = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore".to_string();
    if let Some(t) = crate::test_value().and_then(|v| v.strip_prefix("sensors ").map(String::from)) {
        root = t;
    }
    let mut k = HKEY::default();
    let path = crate::text::wide(&root);
    if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_READ, &mut k).is_err() {
        return;
    }
    let Ok(changed) = CreateEventW(None, false, false, None) else { return };
    let mut names = HashMap::new();
    loop {
        // Ask first, then look, so that nothing falls between the two.
        let told = RegNotifyChangeKeyValue(k, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, Some(changed), true).is_ok();
        loop {
            let new = look(k, &mut names);
            let busy = !new.is_empty();
            let mut old = NOW.lock().unwrap();
            if *old != new {
                *old = new;
                drop(old);
                crate::post(crate::WM_SENSORS);
            } else {
                drop(old);
            }
            // While something is in use, also notice brief uses running out.
            let wait = if busy { 1000 } else if told { INFINITE } else { 5000 };
            if WaitForSingleObject(changed, wait) == WAIT_OBJECT_0 || !told {
                break;
            }
        }
    }
}

unsafe fn look(root: HKEY, known: &mut HashMap<String, String>) -> Vec<Use> {
    let f = GetSystemTimeAsFileTime();
    let now = (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    let boot = now.saturating_sub(GetTickCount64() * 10_000);
    let me = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut v: Vec<Use> = vec![];
    for (kind, key) in [(Kind::Camera, "webcam"), (Kind::Mic, "microphone"), (Kind::Location, "location")] {
        for (sub, packaged) in [(key.to_string(), true), (format!(r"{key}\NonPackaged"), false)] {
            let mut k = HKEY::default();
            let path = crate::text::wide(&sub);
            if RegOpenKeyExW(root, PCWSTR(path.as_ptr()), None, KEY_READ, &mut k).is_err() {
                continue;
            }
            for i in 0.. {
                let (mut name, mut n) = ([0u16; 256], 256u32);
                if RegEnumKeyExW(k, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                    break;
                }
                let time = |what: PCWSTR| {
                    let (mut t, mut size) = (0u64, 8u32);
                    RegGetValueW(k, PCWSTR(name.as_ptr()), what, RRF_RT_REG_QWORD, None, Some(&mut t as *mut _ as _), Some(&mut size)).is_ok().then_some(t)
                };
                let (Some(a), Some(b)) = (time(w!("LastUsedTimeStart")), time(w!("LastUsedTimeStop"))) else { continue };
                if !in_use((a, b), now, boot) {
                    continue;
                }
                let id = String::from_utf16_lossy(&name[..n as usize]);
                if !packaged && id.replace('#', "\\").to_lowercase() == me {
                    continue;
                }
                let u = Use { kind, app: known.entry(id).or_insert_with_key(|id| app_name(id, packaged)).clone() };
                if !v.contains(&u) {
                    v.push(u);
                }
            }
            let _ = RegCloseKey(k);
        }
    }
    v
}

/// `id` is a package family, or a path with # for \.
fn app_name(id: &str, packaged: bool) -> String {
    let low = id.to_lowercase();
    if low.starts_with(r"c:#windows#") || low.starts_with("windows.") || low.starts_with("microsoftwindows.") {
        return "Windows".into();
    }
    if !packaged {
        return apps::display_name("", &id.replace('#', "\\"));
    }
    let short = id.split('_').next().unwrap_or(id);
    let short = short.rsplit('.').next().unwrap_or(short);
    let n = apps::display_name(&format!(r"shell:AppsFolder\{id}!App"), short);
    if n.is_empty() { short.into() } else { n }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_use_from_leftovers() {
        let (boot, now) = (1000 * SECOND, 5000 * SECOND);
        assert!(in_use((2000 * SECOND, 0), now, boot));
        assert!(!in_use((500 * SECOND, 0), now, boot)); // cut off before this start
        assert!(!in_use((2000 * SECOND, 2001 * SECOND), now, boot));
        assert!(in_use((now - SECOND, now - SECOND / 2), now, boot)); // just a glance
    }

    #[test]
    fn says_what_and_who() {
        let u = |kind, app: &str| Use { kind, app: app.into() };
        let all = [u(Kind::Mic, "Zoom"), u(Kind::Camera, "Zoom"), u(Kind::Mic, "Chrome")];
        assert_eq!((kinds(&all), names(&all).as_str()), (vec![Kind::Camera, Kind::Mic], "Zoom, Chrome"));
        assert_eq!(app_name("Windows.ImmersiveControlPanel_cw5n1h2txyewy", true), "Windows");
    }
}
