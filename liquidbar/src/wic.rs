//! Image decoding with the codecs Windows already ships.
use windows::core::{Interface, Result, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, RECT};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;

use crate::text::wide;

fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// Scales `src` to (w, h) and copies out `rect` of the result as BGRA.
unsafe fn read(f: &IWICImagingFactory, src: &IWICBitmapSource, w: u32, h: u32, rect: [i32; 4]) -> Result<Vec<u32>> {
    let conv = f.CreateFormatConverter()?;
    conv.Initialize(src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
    let sc = f.CreateBitmapScaler()?;
    sc.Initialize(&conv, w.max(1), h.max(1), WICBitmapInterpolationModeFant)?;
    let (rw, rh) = (rect[2] - rect[0], rect[3] - rect[1]);
    let mut out = vec![0u32; (rw * rh) as usize];
    let bytes = std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * 4);
    let r = WICRect { X: rect[0], Y: rect[1], Width: rw, Height: rh };
    sc.CopyPixels(&r, rw as u32 * 4, bytes)?;
    Ok(out)
}

/// Decodes album art, centre-cropped to a square.
pub fn square(data: &[u8], size: u32) -> Result<Vec<u32>> {
    unsafe {
        let f = factory()?;
        let st = SHCreateMemStream(Some(data)).ok_or(windows::core::Error::from_thread())?;
        let dec = f.CreateDecoderFromStream(&st, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let fr = dec.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        fr.GetSize(&mut w, &mut h)?;
        let k = size as f32 / w.min(h).max(1) as f32;
        let sw = ((w as f32 * k).round() as u32).max(size);
        let sh = ((h as f32 * k).round() as u32).max(size);
        let (ox, oy) = (((sw - size) / 2) as i32, ((sh - size) / 2) as i32);
        read(&f, &fr.cast()?, sw, sh, [ox, oy, ox + size as i32, oy + size as i32])
    }
}

/// Path of the picture on this monitor ("" for a plain colour) plus the time of
/// Windows' cached copy. Slideshows change it without telling anyone.
pub fn wallpaper_id(mon: RECT) -> String {
    let t = std::fs::metadata(cached()).and_then(|m| m.modified());
    let p = unsafe {
        CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).and_then(|dw| path_for(&dw, mon))
    };
    format!("{}{t:?}", p.unwrap_or_default())
}

fn cached() -> String {
    format!(r"{}\Microsoft\Windows\Themes\TranscodedWallpaper", std::env::var("APPDATA").unwrap_or_default())
}

unsafe fn path_for(dw: &IDesktopWallpaper, mon: RECT) -> Result<String> {
    for i in 0..dw.GetMonitorDevicePathCount()? {
        let id = dw.GetMonitorDevicePathAt(i)?;
        let here = dw.GetMonitorRECT(PCWSTR(id.0)).is_ok_and(|r| r.left == mon.left && r.top == mon.top);
        let path = if here { dw.GetWallpaper(PCWSTR(id.0)).ok() } else { None };
        CoTaskMemFree(Some(id.0 as _));
        if let Some(p) = path {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            return Ok(s);
        }
    }
    Ok(String::new())
}

/// The wallpaper exactly as it appears in `strip` (screen coordinates).
pub fn wallpaper(mon: RECT, virt: RECT, strip: RECT) -> Vec<u32> {
    let (w, h) = (strip.right - strip.left, strip.bottom - strip.top);
    let mut out = vec![0xff202830u32; (w * h) as usize];
    let _ = unsafe { paint(&mut out, mon, virt, strip) };
    out
}

unsafe fn paint(out: &mut [u32], mon: RECT, virt: RECT, strip: RECT) -> Result<()> {
    let dw: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)?;
    let bg = dw.GetBackgroundColor()?.0;
    out.fill(0xff000000 | (bg & 255) << 16 | (bg & 0xff00) | (bg >> 16 & 255));
    let path = path_for(&dw, mon)?;
    let pos = dw.GetPosition()?;
    let f = factory()?;
    let open = |p: &str| {
        f.CreateDecoderFromFilename(PCWSTR(wide(p).as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
    };
    if path.is_empty() {
        return Ok(()); // solid colour desktop
    }
    let fr = open(&path).or_else(|_| open(&cached()))?.GetFrame(0)?;
    let (mut iw, mut ih) = (0, 0);
    fr.GetSize(&mut iw, &mut ih)?;
    let area = if pos == DWPOS_SPAN { virt } else { mon };
    let (aw, ah) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
    let (kx, ky) = (aw / iw as f32, ah / ih as f32);
    let (kx, ky) = match pos {
        DWPOS_STRETCH => (kx, ky),
        DWPOS_FIT => (kx.min(ky), kx.min(ky)),
        DWPOS_CENTER | DWPOS_TILE => (1.0, 1.0),
        _ => (kx.max(ky), kx.max(ky)),
    };
    let (sw, sh) = ((iw as f32 * kx).round() as i32, (ih as f32 * ky).round() as i32);
    let ox = area.left + (aw as i32 - sw) / 2;
    let oy = area.top + (ah as i32 - sh) / 2;
    let (l, t) = (strip.left.max(ox), strip.top.max(oy));
    let (r, b) = (strip.right.min(ox + sw), strip.bottom.min(oy + sh));
    if l >= r || t >= b {
        return Ok(());
    }
    let part = read(&f, &fr.cast()?, sw as u32, sh as u32, [l - ox, t - oy, r - ox, b - oy])?;
    let (pw, w) = ((r - l) as usize, (strip.right - strip.left) as usize);
    for y in 0..(b - t) as usize {
        let o = (y + (t - strip.top) as usize) * w + (l - strip.left) as usize;
        for x in 0..pw {
            out[o + x] = part[y * pw + x] | 0xff000000;
        }
    }
    Ok(())
}
