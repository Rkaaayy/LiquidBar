//! Finished icons of every app, kept in one file so that Start shows them at
//! once. It is read when Start opens and dropped when it closes; a short-lived
//! second process keeps it up to date.
use crate::{apps, canvas::Mips, sys, work};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

/// Starts the helper.
pub const ARG: &str = "--icons";
const MAGIC: &[u8] = b"LBicons1";
/// Programs change their icon now and then, so look again after this long.
const FRESH: Duration = Duration::from_secs(24 * 3600);

pub struct Shelf {
    data: Vec<u8>,
    /// Where an icon's pixels begin, and its width; 0 for an app without one.
    at: HashMap<String, (usize, usize)>,
    pub apps: Vec<work::App>,
    pub old: bool,
}

impl Shelf {
    pub fn load() -> Option<Shelf> {
        let p = sys::icon_file();
        let age = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?.elapsed().unwrap_or_default();
        Shelf::parse(std::fs::read(p).ok()?, age > FRESH)
    }

    /// None when any of it is damaged.
    fn parse(data: Vec<u8>, old: bool) -> Option<Shelf> {
        if !data.starts_with(MAGIC) {
            return None;
        }
        let (mut i, mut at, mut apps) = (MAGIC.len(), HashMap::new(), vec![]);
        let take = |i: &mut usize, n: usize| {
            let b = data.get(*i..i.checked_add(n)?)?;
            *i += n;
            Some(b)
        };
        let num = |i: &mut usize| take(i, 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
        while i < data.len() {
            let mut text = || {
                let n = num(&mut i)?;
                String::from_utf8(take(&mut i, n)?.to_vec()).ok()
            };
            let (name, target) = (text()?, text()?);
            let side = num(&mut i)?;
            at.insert(target.clone(), (i, side));
            take(&mut i, side * side * 4)?;
            if !name.is_empty() {
                apps.push(work::App { name, target });
            }
        }
        Some(Shelf { data, at, apps, old })
    }

    pub fn has(&self, key: &str) -> bool {
        self.at.contains_key(key)
    }

    fn pixels(&self, key: &str) -> Option<(usize, &[u8])> {
        let (i, n) = *self.at.get(key)?;
        Some((n, &self.data[i..i + n * n * 4]))
    }

    /// Some(None) for an app known to have no icon.
    pub fn get(&self, key: &str) -> Option<Option<Mips>> {
        let (n, px) = self.pixels(key)?;
        Some((n > 0).then(|| Mips::new(n, px.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())))
    }
}

fn add(out: &mut Vec<u8>, name: &str, target: &str, n: usize, px: &[u8]) {
    for t in [name, target] {
        out.extend((t.len() as u16).to_le_bytes());
        out.extend(t.as_bytes());
    }
    out.extend((n as u16).to_le_bytes());
    out.extend(px);
}

/// Brings the file up to date. Windows keeps tens of megabytes for a program
/// that has asked for hundreds of icons, so a helper asks, and then ends.
/// `pins` are apps pinned to Start, which may go by another name.
pub fn refresh(pins: Vec<String>, wait: Duration) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg(ARG).args(pins).status();
        }
        BUSY.store(false, Release);
    });
}

/// What the helper does.
pub fn update(pins: Vec<String>) -> Option<()> {
    use windows::Win32::System::{Com::*, Threading::*};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    let mut all: Vec<(String, String)> = unsafe { work::all_apps() }.ok()?.into_iter().map(|a| (a.name, a.target)).collect();
    if all.is_empty() {
        return None;
    }
    for p in pins {
        if !all.iter().any(|a| a.1 == p) {
            all.push((String::new(), p));
        }
    }
    all.retain(|a| a.0.len().max(a.1.len()) < 0xffff);
    let old = Shelf::load();
    let keep = old.as_ref().filter(|o| !o.old);
    if keep.is_some_and(|o| o.at.len() == all.len() && all.iter().all(|a| o.has(&a.1))) {
        return None;
    }
    let mut out = MAGIC.to_vec();
    for (name, target) in &all {
        if let Some((n, px)) = keep.and_then(|o| o.pixels(target)) {
            add(&mut out, name, target, n, px);
            continue;
        }
        match apps::icon_sized(target, 64) {
            Some(m) => {
                let (n, px) = &m.0[0];
                add(&mut out, name, target, *n, &px.iter().flat_map(|p| p.to_le_bytes()).collect::<Vec<u8>>());
            }
            None => add(&mut out, name, target, 0, &[]),
        }
    }
    let p = sys::icon_file();
    let tmp = p.with_extension("icons-new");
    std::fs::write(&tmp, out).ok()?;
    std::fs::rename(tmp, p).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_icons_and_refuses_damage() {
        let mut f = MAGIC.to_vec();
        add(&mut f, "Café", "app:a", 2, &[7; 16]);
        add(&mut f, "", "pin", 0, &[]);
        let s = Shelf::parse(f.clone(), false).unwrap();
        assert_eq!((s.apps.len(), s.apps[0].name.as_str()), (1, "Café"));
        assert_eq!(s.get("app:a").unwrap().unwrap().0[0], (2, vec![0x07070707; 4]));
        assert!(s.get("pin").unwrap().is_none() && s.get("other").is_none());
        for cut in [3, MAGIC.len() + 1, MAGIC.len() + 20, f.len() - 1] {
            assert!(Shelf::parse(f[..cut].to_vec(), false).is_none(), "{cut}");
        }
    }
}
