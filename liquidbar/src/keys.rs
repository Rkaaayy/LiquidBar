//! Sends the Windows key to our Start panel (Win+A and Win+N to the matching
//! panels, Win+1 to 9 to the apps in our order) while LiquidBar replaces the taskbar. Only the state of the Windows
//! key is looked at; nothing typed is kept.
//!
//! Every key press in Windows waits for this hook, so it has a thread to
//! itself: painting the bar can never delay a key in a game.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub static ENABLED: AtomicBool = AtomicBool::new(false);
static DOWN: AtomicBool = AtomicBool::new(false);
/// Another key was used while Win was held, so it is a shortcut, not a tap.
static COMBO: AtomicBool = AtomicBool::new(false);
/// Key pressed with Win that is ours to handle, once Win is released.
static WANT: AtomicU8 = AtomicU8::new(0);

pub struct Hook(Option<std::thread::JoinHandle<()>>, u32);

impl Hook {
    pub fn new() -> Hook {
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(inst.into()), 0);
            let _ = tx.send(GetCurrentThreadId());
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
            if let Ok(h) = h {
                let _ = UnhookWindowsHookEx(h);
            }
        });
        Hook(Some(t), rx.recv().unwrap_or(0))
    }
}
impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.1, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.0.take() {
            let _ = t.join();
        }
    }
}

/// Marks key presses LiquidBar itself sends, so the hook lets them pass.
pub const OURS: usize = 0x4C42_6172;

/// A key no program uses. Seeing it, Windows does not treat Win as a lone tap.
const MASK: u16 = 0xE8;

unsafe fn send(keys: &[(u16, bool)]) {
    let v: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, dwExtraInfo: OURS, ..Default::default() },
            },
        })
        .collect();
    SendInput(&v, std::mem::size_of::<INPUT>() as i32);
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
    if code == HC_ACTION as i32 && ENABLED.load(Relaxed) && k.dwExtraInfo != OURS {
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        let vk = k.vkCode as u16;
        if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
            if !up {
                if !DOWN.swap(true, Relaxed) {
                    COMBO.store(false, Relaxed);
                    WANT.store(0, Relaxed);
                }
            } else {
                DOWN.store(false, Relaxed);
                let want = WANT.swap(0, Relaxed);
                if want != 0 || !COMBO.load(Relaxed) {
                    // Replace this key-up with one Windows will not act on.
                    send(&[(MASK, false), (MASK, true), (vk, true)]);
                    crate::post_with(crate::WM_KEYS, want as usize);
                    return LRESULT(1);
                }
            }
        } else if DOWN.load(Relaxed) && !up {
            // Locking the PC can swallow the key-up; trust the real key state.
            let held = GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
            if !held {
                DOWN.store(false, Relaxed);
            } else {
                let lone = !COMBO.swap(true, Relaxed);
                let c = vk as u8 as char;
                if lone && matches!(c, 'A' | 'N' | '1'..='9') {
                    WANT.store(vk as u8, Relaxed);
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}
