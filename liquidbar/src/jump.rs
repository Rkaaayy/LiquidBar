//! Jump lists: the recent files and tasks an app shows when you right-click it.
//! Tasks come from the file Windows keeps per app, recents from the shell.
use crate::text::wide;
use windows::core::{Interface, Result, GUID, PCWSTR, PWSTR};
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::*;

pub struct Jump {
    pub label: String,
    pub file: String,
    pub args: String,
    pub dir: String,
    /// Key understood by the icon loader.
    pub icon: String,
}

pub struct Group {
    pub name: String,
    pub items: Vec<Jump>,
}

/// Windows names each list after a CRC-64 of the app's upper-cased id.
fn hash(id: &str) -> u64 {
    let mut c = !0u64;
    for b in id.to_uppercase().encode_utf16().flat_map(|u| u.to_le_bytes()) {
        c ^= b as u64;
        for _ in 0..8 {
            c = if c & 1 == 1 { c >> 1 ^ 0x92C6_4265_D321_39A4 } else { c >> 1 };
        }
    }
    c
}

/// Apps without an explicit id are known by path, with system folders as GUIDs.
fn app_id(aumid: &str, exe: &str) -> String {
    if !aumid.is_empty() {
        return aumid.into();
    }
    let e = exe.to_uppercase();
    for (dir, id) in [
        (r"C:\PROGRAM FILES (X86)\", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}"),
        (r"C:\PROGRAM FILES\", "{6D809377-6AF0-444B-8957-A3773F02200E}"),
        (r"C:\WINDOWS\SYSTEM32\", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}"),
        (r"C:\WINDOWS\", "{F38BF404-1D43-42F2-9305-67DE0B28FC23}"),
    ] {
        if let Some(rest) = e.strip_prefix(dir) {
            return format!(r"{id}\{rest}");
        }
    }
    e
}

pub fn load(aumid: &str, exe: &str) -> Vec<Group> {
    let id = app_id(aumid, exe);
    let mut out = unsafe { custom(&id) };
    if !out.iter().any(|g| g.name != "Tasks") {
        let items = unsafe { recent(&id) }.unwrap_or_default();
        if !items.is_empty() {
            out.insert(0, Group { name: "Recent".into(), items });
        }
    }
    out
}

unsafe fn recent(id: &str) -> Result<Vec<Jump>> {
    let l: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER)?;
    l.SetAppID(PCWSTR(wide(id).as_ptr()))?;
    let a: IObjectArray = l.GetList(ADLT_RECENT, 8)?;
    let mut v = vec![];
    for i in 0..a.GetCount()? {
        let u: windows::core::IUnknown = a.GetAt(i)?;
        if let Ok(it) = u.cast::<IShellItem>() {
            let get = |k| {
                it.GetDisplayName(k).map(|p: PWSTR| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as _));
                    s
                })
            };
            if let (Ok(label), Ok(file)) = (get(SIGDN_NORMALDISPLAY), get(SIGDN_DESKTOPABSOLUTEPARSING)) {
                v.push(Jump { label, icon: file.clone(), file, args: String::new(), dir: String::new() });
            }
        } else if let Some(j) = u.cast::<IShellLinkW>().ok().and_then(|l| link(&l)) {
            v.push(j);
        }
    }
    Ok(v)
}

unsafe fn link(l: &IShellLinkW) -> Option<Jump> {
    let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]);
    let mut b = [0u16; 2048];
    let _ = l.GetPath(&mut b, std::ptr::null_mut(), 0);
    let file = s(&b);
    b.fill(0);
    let _ = l.GetArguments(&mut b);
    let args = s(&b);
    b.fill(0);
    let _ = l.GetWorkingDirectory(&mut b);
    let dir = s(&b);
    b.fill(0);
    let mut idx = 0;
    let _ = l.GetIconLocation(&mut b, &mut idx);
    let ico = s(&b);
    let mut label = l
        .cast::<IPropertyStore>()
        .and_then(|p| p.GetValue(&PKEY_Title))
        .map(|v| v.to_string())
        .unwrap_or_default();
    if label.starts_with('@') {
        b.fill(0);
        label = if SHLoadIndirectString(PCWSTR(wide(&label).as_ptr()), &mut b, None).is_ok() { s(&b) } else { String::new() };
    }
    if label.is_empty() {
        label = std::path::Path::new(&file).file_stem()?.to_string_lossy().into();
    }
    if file.is_empty() {
        return None;
    }
    let icon = if ico.is_empty() { file.clone() } else { format!("{ico}\u{1}{idx}") };
    Some(Jump { label, file, args, dir, icon })
}

unsafe fn custom(id: &str) -> Vec<Group> {
    let p = format!(
        r"{}\Microsoft\Windows\Recent\CustomDestinations\{:x}.customDestinations-ms",
        std::env::var("APPDATA").unwrap_or_default(),
        hash(id)
    );
    let mut out = vec![];
    if let Ok(d) = std::fs::read(p) {
        let _ = parse(&d, &mut out);
    }
    out.retain(|g| !g.items.is_empty());
    out
}

/// None on anything unexpected; groups read so far are kept.
unsafe fn parse(d: &[u8], out: &mut Vec<Group>) -> Option<()> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?));
    let mut o = 12;
    for _ in 0..u32_at(4)?.min(16) {
        let kind = u32_at(o)?;
        o += 4;
        let name = match kind {
            0 => {
                let n = u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?) as usize;
                let w: Vec<u16> = d.get(o + 2..o + 2 + n * 2)?.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                o += 2 + n * 2;
                String::from_utf16_lossy(&w)
            }
            1 => {
                o += 8; // a known category (recent / frequent): id and footer only
                continue;
            }
            _ => "Tasks".into(),
        };
        let n = u32_at(o)?;
        o += 4;
        out.push(Group { name, items: vec![] });
        for _ in 0..n.min(64) {
            let id = d.get(o..o + 16)?;
            o += 16;
            if id != guid_bytes(&ShellLink) {
                return None;
            }
            let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let st = SHCreateMemStream(Some(&d[o..]))?;
            l.cast::<IPersistStream>().ok()?.Load(&st).ok()?;
            let mut used = 0u64;
            st.Seek(0, STREAM_SEEK_CUR, Some(&mut used)).ok()?;
            o += used as usize;
            let g = out.last_mut()?;
            if let (Some(j), true) = (link(&l), g.items.len() < 10) {
                g.items.push(j);
            }
        }
        o += 4; // footer
    }
    Some(())
}

fn guid_bytes(g: &GUID) -> [u8; 16] {
    let mut b = [0; 16];
    b[..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..].copy_from_slice(&g.data4);
    b
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_names() {
        // Well-known file names for Chrome and File Explorer.
        assert_eq!(super::hash("Chrome"), 0x5d696d521de238c3);
        assert_eq!(super::hash("Microsoft.Windows.Explorer"), 0xf01b4d95cf55d32a);
    }
}
