//! Text through GDI, drawn at 4x and box-filtered down for smooth unhinted
//! letterforms. Results are cached, so an unchanged label costs one blit.
use crate::canvas::{dib, Mask};
use std::{collections::HashMap, rc::Rc};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;

const SS: i32 = 4;

#[derive(Default)]
pub struct Text {
    cache: HashMap<(String, i32, i32, i32), Rc<Mask>>,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl Text {
    pub fn get(&mut self, s: &str, px: f32, weight: i32, maxw: f32) -> Rc<Mask> {
        self.make("Segoe UI Variable Text", s, px, weight, maxw)
    }

    /// Glyph from the system icon font.
    pub fn icon(&mut self, c: char, px: f32) -> Rc<Mask> {
        self.make("Segoe Fluent Icons", &c.to_string(), px, 400, 4000.0)
    }

    fn make(&mut self, face: &str, s: &str, px: f32, weight: i32, maxw: f32) -> Rc<Mask> {
        let key = (s.to_string(), (px * 8.0) as i32, weight, maxw as i32);
        if let Some(m) = self.cache.get(&key) {
            return m.clone();
        }
        if self.cache.len() > 400 {
            self.cache.clear();
        }
        let m = Rc::new(unsafe { raster(face, s, px, weight, maxw) });
        self.cache.insert(key, m.clone());
        m
    }
}

unsafe fn raster(face: &str, s: &str, px: f32, weight: i32, maxw: f32) -> Mask {
    let mut txt: Vec<u16> = s.encode_utf16().collect();
    if txt.is_empty() {
        return Mask { w: 0, h: 0, a: vec![] };
    }
    let dc = CreateCompatibleDC(None);
    let f = wide(face);
    let font = CreateFontW(
        -(px * SS as f32) as i32, 0, 0, 0, weight, 0, 0, 0,
        DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY,
        0, PCWSTR(f.as_ptr()),
    );
    let of = SelectObject(dc, font.into());
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &txt, &mut sz);
    let w = (sz.cx.min((maxw * SS as f32) as i32) + SS - 1) / SS;
    let h = (sz.cy + SS - 1) / SS;
    let (bw, bh) = ((w * SS).max(1), (h * SS).max(1));
    let (bmp, bits) = dib(dc, bw, bh);
    let ob = SelectObject(dc, bmp.into());
    SetTextColor(dc, COLORREF(0xffffff));
    SetBkMode(dc, TRANSPARENT);
    let mut rc = RECT { left: 0, top: 0, right: bw, bottom: bh };
    DrawTextW(dc, &mut txt, &mut rc, DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
    let _ = GdiFlush();
    let src = std::slice::from_raw_parts(bits, (bw * bh) as usize);
    let mut a = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let mut t = 0u32;
            for j in 0..SS {
                for i in 0..SS {
                    t += src[((y * SS + j) * bw + x * SS + i) as usize] >> 8 & 255;
                }
            }
            let v = t as f32 / (255 * SS * SS) as f32;
            a[(y * w + x) as usize] = (v.powf(0.82) * 255.0) as u8;
        }
    }
    SelectObject(dc, ob);
    SelectObject(dc, of);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteObject(font.into());
    let _ = DeleteDC(dc);
    Mask { w, h, a }
}
