//! Slow jobs, off the UI thread: icons, the app list, radios, screen
//! brightness and notifications. Answers are collected and picked up on WM_WORK.
use windows::ApplicationModel::DataTransfer::*;
use crate::canvas::Mips;
use crate::wifi::{self, Net};
use crate::{apps, hdr, post};
use std::sync::{mpsc::*, Arc, Mutex};
use std::time::Duration;
use windows::core::{Interface, Result, PCWSTR, PWSTR};
use windows::Devices::Radios::*;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::UI::Notifications::Management::UserNotificationListener;
use windows::UI::Notifications::NotificationKinds;

pub enum Job {
    Apps,
    Icon(String),
    Radios,
    Radio(bool, bool), // (is wifi, on)
    /// These carry a point on the monitor they mean.
    Brightness(POINT),
    SetBrightness(f32, POINT),
    Hdr(String),
    SetHdr(String, bool),
    Nets,
    Join(Net, String),
    Leave,
    Clips,
    UseClip(String),
    DropClip(String),
    ClearClips,
    Notes,
    Dismiss(u32),
    ClearNotes,
}

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub target: String,
}

pub struct Note {
    pub id: u32,
    pub app: String,
    pub aumid: String,
    pub title: String,
    pub body: String,
    pub time: String,
}

pub enum Reply {
    Apps(Vec<App>),
    Icon(String, Option<Mips>),
    /// On / off, or None when there is no such radio.
    Radios(Option<bool>, Option<bool>),
    Brightness(Option<f32>),
    /// None when the display cannot do HDR.
    Hdr(Option<bool>, f32),
    Nets(Option<Vec<Net>>),
    Joined(String, bool),
    /// Err(true) when Windows keeps no history, Err(false) when it refused.
    Clips(std::result::Result<Vec<Clip>, bool>),
    /// The chosen entry is on the clipboard now.
    ClipReady,
    /// None when Windows does not let us read notifications.
    Notes(Option<Vec<Note>>),
}

/// An entry of Windows' own clipboard history. Nothing is stored by us.
pub struct Clip {
    pub id: String,
    pub text: String,
    pub img: Option<Mips>,
}

type Inbox = Arc<Mutex<Vec<Reply>>>;

fn answer(out: &Inbox, r: Reply) {
    out.lock().unwrap().push(r);
    post(crate::WM_WORK);
}

/// Separate lanes, so a slow monitor never holds up icons.
pub struct Worker {
    inbox: Inbox,
    net: Sender<Job>,
    shell: Sender<Job>,
    system: Sender<Job>,
}

impl Worker {
    pub fn new() -> Worker {
        let inbox = Inbox::default();
        let lane = |mode: COINIT| {
            let (tx, rx) = channel();
            let out = inbox.clone();
            std::thread::spawn(move || unsafe {
                let _ = CoInitializeEx(None, mode);
                while let Ok(j) = rx.recv() {
                    let mut jobs = vec![j];
                    jobs.extend(rx.try_iter());
                    let last = jobs.iter().rposition(|j| matches!(j, Job::SetBrightness(..)));
                    for (i, j) in jobs.into_iter().enumerate() {
                        // While dragging, only the newest brightness matters.
                        if !matches!(j, Job::SetBrightness(..)) || Some(i) == last {
                            run(j, &out);
                        }
                    }
                }
            });
            tx
        };
        Worker { shell: lane(COINIT_APARTMENTTHREADED), system: lane(COINIT_MULTITHREADED), net: lane(COINIT_MULTITHREADED), inbox }
    }

    pub fn replies(&self) -> Vec<Reply> {
        std::mem::take(&mut self.inbox.lock().unwrap())
    }

    pub fn send(&self, j: Job) {
        let lane = match j {
            // Windows' clipboard only answers single-threaded apartments.
            Job::Apps | Job::Icon(_) | Job::Clips | Job::UseClip(_) | Job::DropClip(_) | Job::ClearClips => &self.shell,
            Job::Nets | Job::Join(..) | Job::Leave => &self.net,
            _ => &self.system,
        };
        let _ = lane.send(j);
    }
}

unsafe fn run(j: Job, out: &Inbox) {
    let answer = |r| answer(out, r);
    match j {
        Job::Apps => answer(Reply::Apps(all_apps().unwrap_or_default())),
        Job::Icon(k) => {
            let m = match k.split_once('\u{1}') {
                Some((p, i)) => apps::icon_at(p, i.parse().unwrap_or(0)),
                None => apps::icon_sized(&k, 64),
            };
            answer(Reply::Icon(k, m));
        }
        Job::Radios => radios(out),
        Job::Radio(wifi, on) => {
            let kind = if wifi { RadioKind::WiFi } else { RadioKind::Bluetooth };
            let _ = (|| -> Result<()> {
                Radio::RequestAccessAsync()?.join()?;
                for r in Radio::GetRadiosAsync()?.join()? {
                    if r.Kind()? == kind {
                        r.SetStateAsync(if on { RadioState::On } else { RadioState::Off })?.join()?;
                    }
                }
                Ok(())
            })();
            radios(out);
        }
        Job::Brightness(p) => answer(Reply::Brightness(brightness(p, None))),
        Job::SetBrightness(v, p) => {
            brightness(p, Some(v));
        }
        Job::Hdr(d) => answer(Reply::Hdr(hdr::get(&d), hdr::white(&d))),
        Job::SetHdr(d, on) => {
            hdr::set(&d, on);
            // The monitor re-syncs; ask it again once it has settled.
            std::thread::sleep(Duration::from_millis(1500));
            answer(Reply::Hdr(hdr::get(&d), hdr::white(&d)));
        }
        Job::Nets => {
            wifi::scan();
            answer(Reply::Nets(wifi::list()));
            std::thread::sleep(Duration::from_millis(3500));
            answer(Reply::Nets(wifi::list()));
        }
        Job::Join(n, pass) => {
            let ok = wifi::join(&n, &pass);
            answer(Reply::Joined(n.ssid, ok));
            answer(Reply::Nets(wifi::list()));
        }
        Job::Leave => {
            wifi::leave();
            std::thread::sleep(Duration::from_millis(600));
            answer(Reply::Nets(wifi::list()));
        }
        Job::Clips => answer(Reply::Clips(clips().map_err(|_| Clipboard::IsHistoryEnabled().is_ok_and(|on| !on)))),
        Job::UseClip(id) => {
            let done = clip(&id).and_then(|c| Clipboard::SetHistoryItemAsContent(&c));
            if done.is_ok_and(|s| s == SetHistoryItemAsContentStatus::Success) {
                answer(Reply::ClipReady);
            }
        }
        Job::DropClip(id) => {
            let _ = clip(&id).and_then(|c| Clipboard::DeleteItemFromHistory(&c));
            answer(Reply::Clips(clips().map_err(|_| Clipboard::IsHistoryEnabled().is_ok_and(|on| !on))));
        }
        Job::ClearClips => {
            let _ = Clipboard::ClearHistory();
            answer(Reply::Clips(clips().map_err(|_| Clipboard::IsHistoryEnabled().is_ok_and(|on| !on))));
        }
        Job::Notes => answer(Reply::Notes(notes().ok())),
        Job::Dismiss(id) => {
            let _ = UserNotificationListener::Current().and_then(|l| l.RemoveNotification(id));
            answer(Reply::Notes(notes().ok()));
        }
        Job::ClearNotes => {
            let _ = UserNotificationListener::Current().and_then(|l| l.ClearNotifications());
            answer(Reply::Notes(notes().ok()));
        }
    }
}

fn radios(out: &Inbox) {
    let find = |k: RadioKind| -> Result<Option<bool>> {
        for r in Radio::GetRadiosAsync()?.join()? {
            if r.Kind()? == k {
                return Ok(Some(r.State()? == RadioState::On));
            }
        }
        Ok(None)
    };
    answer(out, Reply::Radios(find(RadioKind::WiFi).unwrap_or(None), find(RadioKind::Bluetooth).unwrap_or(None)));
}

/// DDC/CI brightness of one monitor, 0..1. Many TVs have none.
unsafe fn brightness(at: POINT, set: Option<f32>) -> Option<f32> {
    let m = MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY);
    let mut p = [PHYSICAL_MONITOR::default()];
    GetPhysicalMonitorsFromHMONITOR(m, &mut p).ok()?;
    let h = p[0].hPhysicalMonitor;
    let (mut lo, mut cur, mut hi) = (0, 0, 0);
    let ok = GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) != 0 && hi > lo;
    if let (true, Some(v)) = (ok, set) {
        SetMonitorBrightness(h, lo + ((hi - lo) as f32 * v.clamp(0.0, 1.0)).round() as u32);
    }
    let _ = DestroyPhysicalMonitors(&p);
    ok.then(|| (cur - lo) as f32 / (hi - lo) as f32)
}

fn notes() -> Result<Vec<Note>> {
    let l = UserNotificationListener::Current()?;
    l.RequestAccessAsync()?.join()?;
    let mut v = vec![];
    for n in l.GetNotificationsAsync(NotificationKinds::Toast)?.join()? {
        let id = n.Id()?;
        let (app, aumid) = n
            .AppInfo()
            .and_then(|a| Ok((a.DisplayInfo()?.DisplayName()?.to_string(), a.AppUserModelId()?.to_string())))
            .unwrap_or_default();
        let mut t = (|| -> Result<Vec<String>> {
            let mut t = vec![];
            for b in n.Notification()?.Visual()?.Bindings()? {
                for e in b.GetTextElements()? {
                    t.push(e.Text()?.to_string());
                }
            }
            Ok(t)
        })()
        .unwrap_or_default()
        .into_iter();
        let when = n.CreationTime().map(|d| crate::sys::ago(d.UniversalTime)).unwrap_or_default();
        let title = t.next().unwrap_or_default();
        let body = t.collect::<Vec<_>>().join("  ").replace(['\r', '\n'], " ");
        v.push((n.CreationTime().map_or(0, |d| d.UniversalTime), Note { id, app, aumid, title, body, time: when }));
    }
    v.sort_by_key(|n| -n.0);
    Ok(v.into_iter().map(|n| n.1).collect())
}

unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    s
}

pub unsafe fn all_apps() -> Result<Vec<App>> {
    let w = crate::text::wide("shell:AppsFolder");
    let f: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)?;
    let e: IEnumShellItems = f.BindToHandler(None, &BHID_EnumItems)?;
    let mut v = vec![];
    loop {
        let mut it = [None];
        if e.Next(&mut it, None).is_err() {
            break;
        }
        let Some(i) = it[0].take() else { break };
        let i: IShellItem = i.cast()?;
        let name = take(i.GetDisplayName(SIGDN_NORMALDISPLAY)?);
        let id = take(i.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?);
        // Web links and uninstallers are clutter here; search still finds files.
        let l = name.to_lowercase();
        if !id.starts_with("http") && !l.contains("uninstall") {
            v.push(App { name, target: format!(r"shell:AppsFolder\{id}") });
        }
    }
    v.sort_by_key(|a| a.name.to_lowercase());
    Ok(v)
}

fn history() -> windows::core::Result<Vec<ClipboardHistoryItem>> {
    // Only the program in front may look, and our panel has just opened.
    for _ in 0..8 {
        let r = Clipboard::GetHistoryItemsAsync()?.join()?;
        match r.Status()? {
            ClipboardHistoryItemsResultStatus::Success => return Ok(r.Items()?.into_iter().collect()),
            ClipboardHistoryItemsResultStatus::AccessDenied => std::thread::sleep(Duration::from_millis(120)),
            _ => break,
        }
    }
    Err(windows::Win32::Foundation::E_ACCESSDENIED.into())
}

fn clip(id: &str) -> windows::core::Result<ClipboardHistoryItem> {
    let all = history()?;
    all.into_iter().find(|c| c.Id().is_ok_and(|i| i == id)).ok_or(windows::core::Error::empty())
}

fn clips() -> windows::core::Result<Vec<Clip>> {
    // An entry whose program no longer answers is skipped, not fatal.
    Ok(history()?.iter().take(25).filter_map(|c| entry(c).ok()).collect())
}

fn entry(c: &ClipboardHistoryItem) -> windows::core::Result<Clip> {
    {
        let d = c.Content()?;
        let has = |f: windows::core::Result<windows::core::HSTRING>| f.and_then(|f| d.Contains(&f)).unwrap_or(false);
        let mut out = Clip { id: c.Id()?.to_string(), text: String::new(), img: None };
        if has(StandardDataFormats::Text()) {
            let t = d.GetTextAsync()?.join()?.to_string();
            out.text = t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
        } else if has(StandardDataFormats::Bitmap()) {
            out.text = "Picture".into();
            out.img = d.GetBitmapAsync().and_then(|b| b.join()).and_then(|b| crate::media::picture(&windows::core::Interface::cast(&b)?, 64)).ok().map(|p| Mips::new(64, p));
        } else {
            out.text = "Files or other content".into();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Prints where reading the history stops; never what is in it.
    #[test]
    #[ignore]
    fn clipboard_history() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        println!("enabled {:?}", Clipboard::IsHistoryEnabled());
        let r = Clipboard::GetHistoryItemsAsync().and_then(|o| o.join());
        println!("status {:?}", r.as_ref().map(|r| r.Status()));
        let Ok(items) = r.and_then(|r| r.Items()) else { return println!("no items") };
        println!("count {:?}", items.Size());
        for (n, c) in items.into_iter().enumerate() {
            let d = c.Content().unwrap();
            let t = d.Contains(&StandardDataFormats::Text().unwrap());
            let b = d.Contains(&StandardDataFormats::Bitmap().unwrap());
            let got = d.GetTextAsync().and_then(|o| o.join()).map(|_| ()).map_err(|e| e.code());
            println!("{n}: text {t:?} bitmap {b:?} read {got:?}");
        }
        println!("whole list {:?}", clips().map(|v| v.len()).map_err(|e| e.code()));
    }
}
