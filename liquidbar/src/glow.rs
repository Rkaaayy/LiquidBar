//! Light under the finger: a glow that follows a press and fades after it.
//! On an HDR display it is brighter than white. The bar itself is painted in
//! ordinary colours, so the light is a layer of its own: one small picture in
//! HDR colours, drawn once. Windows moves, scales and fades it.
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::core::{w, Interface, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Side of the picture; its light ends at the edge.
const N: usize = 256;
const HIDE: usize = 1;
const FREE: usize = 2;

struct Glow {
    hwnd: HWND,
    ctx: ID3D11DeviceContext,
    chain: IDXGISwapChain1,
    dev: IDCompositionDevice,
    _target: IDCompositionTarget,
    light: IDCompositionVisual,
    clip: IDCompositionRectangleClip,
    scale: IDCompositionScaleTransform,
    fade: IDCompositionEffectGroup,
    /// Brightness the picture was drawn for.
    level: f32,
    origin: POINT,
    size: f32,
    since: Instant,
}

thread_local! {
    static GLOW: RefCell<Option<Glow>> = const { RefCell::new(None) };
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// What to light up, in screen pixels.
pub struct Spot {
    /// The bar or panel pressed. The light belongs to it, and so stays above.
    pub on: HWND,
    pub area: RECT,
    pub round: f32,
    pub x: f32,
    pub y: f32,
    pub s: f32,
    /// Brightest point, 1.0 = 80 nits on an HDR display, white on others.
    pub level: f32,
}

/// Brightest point for a display. In HDR the full setting goes to 3.7 times
/// its white; elsewhere nothing is brighter than white.
pub fn level(percent: usize, hdr: bool, white: f32) -> f32 {
    percent.min(100) as f32 / 100.0 * if hdr { white * 3.7 } else { 0.93 }
}

/// The half float for a value of zero or more.
fn half(v: f32) -> u16 {
    let b = v.max(0.0).to_bits();
    let e = (b >> 23) as i32 - 112;
    match e {
        ..=0 => 0,
        31.. => 0x7bff,
        _ => (e as u16) << 10 | (b >> 13 & 0x3ff) as u16,
    }
}

/// White-hot in the middle, with a hint of colour where it thins out, like
/// light in thick glass. Without alpha it only ever adds light.
fn picture(level: f32) -> Vec<[u16; 4]> {
    let mid = N as f32 / 2.0;
    let mut v = Vec::with_capacity(N * N);
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = ((x as f32 + 0.5 - mid) / mid, (y as f32 + 0.5 - mid) / mid);
            let r = (dx * dx + dy * dy).sqrt();
            let edge = (1.0 - r).max(0.0);
            let i = level * edge * edge * (0.68 * (-r * r / 0.014).exp() + 0.32 * (-r * r / 0.15).exp());
            let a = dy.atan2(dx);
            let tint = (r * 1.6).min(1.0) * 0.32;
            let c = |shift: f32| half(i * (1.0 - tint + tint * (1.0 + (a + shift).cos())));
            v.push([c(0.4), c(2.5), c(4.6), 0]);
        }
    }
    v
}

impl Glow {
    unsafe fn new() -> Result<Glow> {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: w!("LiquidGlow"), ..Default::default() });
        // The software device: one upload needs no graphics driver in memory.
        let (mut d, mut ctx) = (None, None);
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED, None, D3D11_SDK_VERSION, Some(&mut d), None, Some(&mut ctx))?;
        let dx: IDXGIDevice = d.ok_or(E_FAIL)?.cast()?;
        let fac: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: N as u32,
            Height: N as u32,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let chain = fac.CreateSwapChainForComposition(&dx, &desc, None)?;
        chain.cast::<IDXGISwapChain3>()?.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;

        let dev: IDCompositionDevice = DCompositionCreateDevice(&dx)?;
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("LiquidGlow"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(inst), None,
        )?;
        let make = || -> Result<Glow> {
            let target = dev.CreateTargetForHwnd(hwnd, true)?;
            let (root, light) = (dev.CreateVisual()?, dev.CreateVisual()?);
            let (clip, scale, fade) = (dev.CreateRectangleClip()?, dev.CreateScaleTransform()?, dev.CreateEffectGroup()?);
            scale.SetCenterX2(N as f32 / 2.0)?;
            scale.SetCenterY2(N as f32 / 2.0)?;
            light.SetContent(&chain)?;
            light.SetTransform(&scale)?;
            light.SetEffect(&fade)?;
            root.SetClip(&clip)?;
            root.AddVisual(&light, true, None)?;
            target.SetRoot(&root)?;
            Ok(Glow { hwnd, ctx: ctx.clone().ok_or(E_FAIL)?, chain: chain.clone(), dev: dev.clone(), _target: target, light, clip, scale, fade, level: 0.0, origin: POINT::default(), size: 1.0, since: Instant::now() })
        };
        make().inspect_err(|_| {
            let _ = DestroyWindow(hwnd);
        })
    }

    /// From a to b in `t` seconds, fast at first.
    unsafe fn ease(&self, a: f32, b: f32, t: f32, lead: Option<(f32, f32)>) -> Result<IDCompositionAnimation> {
        let an = self.dev.CreateAnimation()?;
        let mut at = 0.0;
        if let Some((from, dur)) = lead {
            an.AddCubic(0.0, from, (a - from) / dur, 0.0, 0.0)?;
            at = dur as f64;
        }
        let d = b - a;
        an.AddCubic(at, a, 3.0 * d / t, -3.0 * d / (t * t), d / (t * t * t))?;
        an.End(at + t as f64, b)?;
        Ok(an)
    }

    unsafe fn place(&self, x: f32, y: f32) -> Result<()> {
        self.light.SetOffsetX2(x - self.origin.x as f32 - N as f32 / 2.0)?;
        self.light.SetOffsetY2(y - self.origin.y as f32 - N as f32 / 2.0)
    }

    unsafe fn paint(&mut self, level: f32) -> Result<()> {
        if self.level != level {
            let px = picture(level);
            let to: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            self.ctx.UpdateSubresource(&to, 0, None, px.as_ptr() as _, N as u32 * 8, 0);
            self.chain.Present(0, DXGI_PRESENT(0)).ok()?;
            self.level = level;
        }
        Ok(())
    }

    unsafe fn press(&mut self, p: &Spot) -> Result<()> {
        self.paint(p.level)?;
        let a = p.area;
        self.origin = POINT { x: a.left, y: a.top };
        self.size = 240.0 * p.s / N as f32;
        self.since = Instant::now();
        self.clip.SetLeft2(0.0)?;
        self.clip.SetTop2(0.0)?;
        self.clip.SetRight2((a.right - a.left) as f32)?;
        self.clip.SetBottom2((a.bottom - a.top) as f32)?;
        let r = p.round;
        self.clip.SetTopLeftRadiusX2(r)?;
        self.clip.SetTopLeftRadiusY2(r)?;
        self.clip.SetTopRightRadiusX2(r)?;
        self.clip.SetTopRightRadiusY2(r)?;
        self.clip.SetBottomLeftRadiusX2(r)?;
        self.clip.SetBottomLeftRadiusY2(r)?;
        self.clip.SetBottomRightRadiusX2(r)?;
        self.clip.SetBottomRightRadiusY2(r)?;
        self.place(p.x, p.y)?;
        let grow = self.ease(self.size * 0.45, self.size, 0.26, None)?;
        self.scale.SetScaleX(&grow)?;
        self.scale.SetScaleY(&grow)?;
        self.fade.SetOpacity(&self.ease(0.0, 1.0, 0.12, None)?)?;
        self.dev.Commit()?;
        let _ = KillTimer(Some(self.hwnd), HIDE);
        let _ = KillTimer(Some(self.hwnd), FREE);
        SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, p.on.0 as isize);
        SetWindowPos(self.hwnd, Some(HWND_TOPMOST), a.left, a.top, a.right - a.left, a.bottom - a.top, SWP_NOACTIVATE | SWP_SHOWWINDOW)
    }

    unsafe fn release(&self, quick: bool) -> Result<()> {
        // A tap can be shorter than the light takes to come up.
        let u = (self.since.elapsed().as_secs_f32() / 0.12).min(1.0);
        let now = 1.0 - (1.0 - u).powi(3);
        let t = if quick { 0.16 } else { 0.55 };
        let lead = (u < 1.0 && !quick).then_some((now, 0.07));
        self.fade.SetOpacity(&self.ease(if lead.is_some() { 1.0 } else { now }, 0.0, t, lead)?)?;
        let spread = self.ease(self.size, self.size * 1.55, t, None)?;
        self.scale.SetScaleX(&spread)?;
        self.scale.SetScaleY(&spread)?;
        self.dev.Commit()?;
        SetTimer(Some(self.hwnd), HIDE, (t * 1000.0) as u32 + 120, None);
        SetTimer(Some(self.hwnd), FREE, 60_000, None);
        Ok(())
    }
}

/// Gets the light ready, so that the first press does not wait for it.
pub fn warm() {
    GLOW.with(|g| {
        let mut g = g.borrow_mut();
        if g.is_none() {
            *g = unsafe { Glow::new() }.ok();
            if let Some(g) = g.as_ref() {
                unsafe { SetTimer(Some(g.hwnd), FREE, 60_000, None) };
            }
        }
    });
}

pub fn press(p: Spot) {
    if p.level > 0.0 {
        show(p);
    }
}

/// Changes the brightness of the light being held, for its slider.
pub fn retune(p: Spot) {
    if !HELD.get() {
        return show(p);
    }
    GLOW.with(|g| {
        if let Some(g) = g.borrow_mut().as_mut() {
            let _ = unsafe { g.paint(p.level) };
        }
    });
}

fn show(p: Spot) {
    warm();
    let ok = GLOW.with(|g| g.borrow_mut().as_mut().map(|g| unsafe { g.press(&p) }));
    HELD.set(matches!(ok, Some(Ok(()))));
    if matches!(ok, Some(Err(_))) {
        free(); // the device was lost; the next press starts afresh
    }
}

pub fn follow(x: f32, y: f32) {
    if HELD.get() {
        GLOW.with(|g| {
            if let Some(g) = g.borrow().as_ref() {
                unsafe {
                    let _ = g.place(x, y).and_then(|_| g.dev.Commit());
                }
            }
        });
    }
}

pub fn release(quick: bool) {
    if HELD.replace(false) {
        GLOW.with(|g| {
            if let Some(g) = g.borrow().as_ref() {
                let _ = unsafe { g.release(quick) };
            }
        });
    }
}

pub fn free() {
    if let Some(g) = GLOW.with(|g| g.borrow_mut().take()) {
        let h = g.hwnd;
        std::mem::drop(g);
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        WM_TIMER => {
            let _ = KillTimer(Some(h), wp.0);
            if !HELD.get() {
                if wp.0 == FREE {
                    free();
                } else {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, m, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        for (v, h) in [(0.0, 0), (1.0, 0x3c00), (0.5, 0x3800), (6.5, 0x4680), (-1.0, 0), (1e9, 0x7bff)] {
            assert_eq!(half(v), h, "{v}");
        }
    }

    #[test]
    fn intensity() {
        assert_eq!(level(0, true, 2.5), 0.0);
        assert!(level(100, true, 2.5) > 2.5 * 3.0); // well beyond white
        assert!((1..=100).all(|p| level(p, true, 2.5) > level(p - 1, true, 2.5)));
        assert!(level(100, false, 2.5) < 1.0);
    }

    #[test]
    fn light_ends_inside_the_picture() {
        let p = picture(6.5);
        let at = |x: usize, y: usize| p[y * N + x];
        assert!(at(N / 2, N / 2)[0] > half(5.2));
        assert!(p.iter().all(|c| c[3] == 0));
        assert!(at(0, 0)[0] == 0 && at(N - 1, N / 2)[..3].iter().all(|c| *c < half(0.002)));
    }

    #[test]
    #[ignore]
    fn lights_up() {
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let t = Instant::now();
            let mut g = Glow::new().unwrap();
            println!("READY in {:?}", t.elapsed());
            let area = RECT { left: 1100, top: 600, right: 1500, bottom: 700 };
            let t = Instant::now();
            let r = g.press(&Spot { on: HWND::default(), area, round: 27.0, x: 1300.0, y: 650.0, s: 1.0, level: 6.5 });
            println!("PRESS {r:?} in {:?}", t.elapsed());
            let t = Instant::now();
            let mut m = MSG::default();
            while t.elapsed().as_secs() < 2 {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            println!("RELEASE {:?}", g.release(false));
        }
    }

    /// Reads the screen in HDR while something else presses the bar:
    /// GLOW_AT=x0,y0,x1,y1 on the main display. Prints the brightest point.
    #[test]
    #[ignore]
    fn brightest_on_screen() {
        let Ok(at) = std::env::var("GLOW_AT") else { return };
        let b: Vec<u32> = at.split(',').map(|v| v.parse().unwrap()).collect();
        unsafe {
            // Windows only shares HDR frames with programs that handle scaling.
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let fac: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
            let (ad, out) = (0..).map_while(|a| fac.EnumAdapters1(a).ok()).find_map(|a| {
                let o = (0..).map_while(|i| a.EnumOutputs(i).ok()).find(|o| o.GetDesc().is_ok_and(|d| d.DesktopCoordinates.left == 0 && d.DesktopCoordinates.top == 0))?;
                Some((a, o))
            }).unwrap();
            let d1 = out.cast::<IDXGIOutput6>().unwrap().GetDesc1().unwrap();
            println!("DISPLAY colour space {} peak {} nits", d1.ColorSpace.0, d1.MaxLuminance);
            let (mut d, mut ctx) = (None, None);
            D3D11CreateDevice(&ad, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), Default::default(), None, D3D11_SDK_VERSION, Some(&mut d), None, Some(&mut ctx)).unwrap();
            let (d, ctx) = (d.unwrap(), ctx.unwrap());
            let dup = out.cast::<IDXGIOutput5>().unwrap().DuplicateOutput1(&d, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]).unwrap();
            let value = |h: u16| if h & 0x8000 != 0 || h < 0x400 { 0.0 } else { f32::from_bits(((h as u32 >> 10) + 112) << 23 | (h as u32 & 0x3ff) << 13) };
            let t = Instant::now();
            println!("READY");
            while t.elapsed().as_secs_f32() < 6.0 {
                let (mut i, mut r) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
                if dup.AcquireNextFrame(200, &mut i, &mut r).is_err() {
                    continue;
                }
                let tex: ID3D11Texture2D = r.unwrap().cast().unwrap();
                let mut de = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut de);
                (de.Width, de.Height, de.Usage, de.BindFlags, de.MiscFlags) = (b[2] - b[0], b[3] - b[1], D3D11_USAGE_STAGING, 0, 0);
                de.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut copy = None;
                d.CreateTexture2D(&de, None, Some(&mut copy)).unwrap();
                let copy = copy.unwrap();
                ctx.CopySubresourceRegion(&copy, 0, 0, 0, 0, &tex, 0, Some(&D3D11_BOX { left: b[0], top: b[1], front: 0, right: b[2], bottom: b[3], back: 1 }));
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let mut top = 0f32;
                let mut raw: Vec<u8> = vec![];
                for y in 0..de.Height {
                    let row = std::slice::from_raw_parts((m.pData as *const u8).add((y * m.RowPitch) as usize) as *const [u16; 4], de.Width as usize);
                    row.iter().for_each(|c| c[..3].iter().for_each(|v| raw.extend(value(*v).to_le_bytes())));
                    row.iter().for_each(|c| top = c[..3].iter().fold(top, |a, v| a.max(value(*v))));
                }
                ctx.Unmap(&copy, 0);
                let _ = dup.ReleaseFrame();
                if let Ok(dir) = std::env::var("GLOW_OUT") {
                    let _ = std::fs::write(format!("{dir}/f{:04}.raw", t.elapsed().as_millis()), raw);
                }
                println!("AT {:.2}s {:.0} nits", t.elapsed().as_secs_f32(), top * 80.0);
            }
        }
    }
}
