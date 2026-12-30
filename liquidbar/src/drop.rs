//! Files dragged onto the bar: holding them over an app brings its window up,
//! letting go on the icon opens them with that app.
use crate::bar::Event;
use crate::queue_bar;
use std::cell::{Cell, RefCell};
use windows::core::{implement, Ref, Result};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

thread_local! {
    /// The bar says whether the app under the cursor can open files.
    pub static OK: Cell<bool> = const { Cell::new(false) };
    static FILES: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
}

pub fn take() -> Vec<String> {
    FILES.with(|f| std::mem::take(&mut *f.borrow_mut()))
}

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    bar: usize,
    files: Cell<bool>,
}

const FORMAT: FORMATETC = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };

impl Target {
    unsafe fn at(&self, pt: &POINTL) -> (f32, f32) {
        let mut r = RECT::default();
        let _ = GetWindowRect(self.hwnd, &mut r);
        ((pt.x - r.left) as f32, (pt.y - r.top) as f32)
    }
    unsafe fn over(&self, pt: &POINTL, effect: *mut DROPEFFECT) {
        let (x, y) = self.at(pt);
        queue_bar(self.bar, Event::Drag(x, y));
        *effect = if self.files.get() && OK.get() { *effect & DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        OK.set(false);
        unsafe {
            self.files.set(data.as_ref().is_some_and(|d| d.QueryGetData(&FORMAT) == S_OK));
            self.over(pt, effect);
        }
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe { self.over(pt, effect) };
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        queue_bar(self.bar, Event::DragOut);
        Ok(())
    }
    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            self.over(pt, effect);
            if let (Some(d), true) = (data.as_ref(), *effect == DROPEFFECT_COPY) {
                let mut m = d.GetData(&FORMAT)?;
                let h = HDROP(m.u.hGlobal.0);
                let list = (0..DragQueryFileW(h, u32::MAX, None))
                    .map(|i| {
                        let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                        let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
                        String::from_utf16_lossy(&b[..n])
                    })
                    .collect();
                ReleaseStgMedium(&mut m);
                FILES.with(|f| *f.borrow_mut() = list);
                let (x, y) = self.at(pt);
                queue_bar(self.bar, Event::Dropped(x, y));
            }
        }
        queue_bar(self.bar, Event::DragOut);
        Ok(())
    }
}

pub fn accept(hwnd: HWND, bar: usize) {
    let t: IDropTarget = Target { hwnd, bar, files: Cell::new(false) }.into();
    unsafe {
        let _ = RegisterDragDrop(hwnd, &t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};

    #[test]
    fn dropped_file_arrives_only_where_allowed() {
        unsafe {
            OleInitialize(None).unwrap();
            let path = std::env::current_dir().unwrap().join("Cargo.toml");
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).unwrap();
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
            let t: IDropTarget = Target { hwnd: HWND::default(), bar: 0, files: Cell::new(false) }.into();
            for allowed in [false, true] {
                let mut e = DROPEFFECT_COPY;
                t.DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL::default(), &mut e).unwrap();
                assert_eq!(e, DROPEFFECT_NONE); // until the bar has looked
                OK.set(allowed);
                e = DROPEFFECT_COPY;
                t.Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL::default(), &mut e).unwrap();
                let got = take();
                assert_eq!(got.len(), allowed as usize);
                assert!(got.iter().all(|g| g.eq_ignore_ascii_case(&path.to_string_lossy())));
            }
        }
    }
}
