//! A CPU pixel buffer (premultiplied BGRA) backed by a DIB so it can be handed
//! straight to `UpdateLayeredWindowIndirect` without a copy.
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);
impl Color {
    pub fn a(self, a: f32) -> Color {
        Color(self.0, self.1, self.2, self.3 * a)
    }
}

/// Square images at halving sizes, so scaled icons stay crisp.
pub struct Mips(pub Vec<(usize, Vec<u32>)>);

impl Mips {
    pub fn new(size: usize, px: Vec<u32>) -> Mips {
        let mut v = vec![(size, px)];
        while v.last().unwrap().0 >= 48 && v.last().unwrap().0 % 2 == 0 {
            let (s, src) = v.last().unwrap();
            let (s, n) = (*s, *s / 2);
            let mut out = vec![0u32; n * n];
            for y in 0..n {
                for x in 0..n {
                    let q = [
                        src[y * 2 * s + x * 2],
                        src[y * 2 * s + x * 2 + 1],
                        src[(y * 2 + 1) * s + x * 2],
                        src[(y * 2 + 1) * s + x * 2 + 1],
                    ];
                    let mut o = 0;
                    for sh in [0, 8, 16, 24] {
                        let t: u32 = q.iter().map(|p| (p >> sh) & 255).sum();
                        o |= ((t + 2) / 4) << sh;
                    }
                    out[y * n + x] = o;
                }
            }
            v.push((n, out));
        }
        Mips(v)
    }
}

/// 8-bit coverage, used for text and glyphs.
pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    /// Rows outside this range are left alone (for scrolling lists).
    pub clip: [i32; 2],
}

#[inline]
pub fn unpack(p: u32) -> [f32; 4] {
    [
        (p >> 16 & 255) as f32,
        (p >> 8 & 255) as f32,
        (p & 255) as f32,
        (p >> 24) as f32,
    ]
}
#[inline]
pub fn pack(c: [f32; 4]) -> u32 {
    let q = |v: f32| (v + 0.5) as u8 as u32; // saturating cast
    q(c[3]) << 24 | q(c[0]) << 16 | q(c[1]) << 8 | q(c[2])
}

/// Signed distance to a rounded rectangle centred on the origin.
#[inline]
pub fn sd_rrect(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = px.abs() - hw + r;
    let qy = py.abs() - hh + r;
    if qx > 0.0 && qy > 0.0 {
        (qx * qx + qy * qy).sqrt() - r
    } else {
        qx.max(qy) - r
    }
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let (bmp, bits) = dib(dc, w, h);
            let old = SelectObject(dc, bmp.into());
            Canvas { w, h, dc, bmp, old, bits, clip: [0, h] }
        }
    }

    #[inline]
    pub fn px(&mut self) -> &mut [u32] {
        // SAFETY: the DIB section holds exactly w*h pixels and lives as long as self.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    pub fn clear(&mut self, r: [i32; 4]) {
        let w = self.w;
        let (x0, x1) = (r[0].clamp(0, w), r[2].clamp(0, w));
        for y in r[1].max(0)..r[3].min(self.h) {
            self.px()[(y * w + x0) as usize..(y * w + x1) as usize].fill(0);
        }
    }

    pub fn copy_out(&mut self, r: [i32; 4], out: &mut Vec<u32>) {
        out.clear();
        let w = self.w;
        for y in r[1]..r[3] {
            out.extend_from_slice(&self.px()[(y * w + r[0]) as usize..(y * w + r[2]) as usize]);
        }
    }

    pub fn copy_in(&mut self, r: [i32; 4], src: &[u32]) {
        let (w, n) = (self.w, (r[2] - r[0]) as usize);
        for (i, y) in (r[1]..r[3]).enumerate() {
            let o = (y * w + r[0]) as usize;
            self.px()[o..o + n].copy_from_slice(&src[i * n..(i + 1) * n]);
        }
    }

    #[inline]
    fn blend(p: &mut u32, c: Color, cov: f32) {
        let a = c.3 * cov;
        if a <= 0.002 {
            return;
        }
        let d = unpack(*p);
        let i = 1.0 - a;
        *p = pack([
            c.0 * a * 255.0 + d[0] * i,
            c.1 * a * 255.0 + d[1] * i,
            c.2 * a * 255.0 + d[2] * i,
            a * 255.0 + d[3] * i,
        ]);
    }

    /// Runs `cov(x, y)` over a clipped box and blends the colour by its result.
    fn shade(&mut self, x: f32, y: f32, w: f32, h: f32, c: Color, cov: impl Fn(f32, f32) -> f32) {
        if c.3 <= 0.002 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let (cw, [c0, c1]) = (self.w, self.clip);
        let x0 = (x.floor() as i32 - 1).clamp(0, cw);
        let x1 = ((x + w).ceil() as i32 + 1).clamp(0, cw);
        for yy in (y.floor() as i32 - 1).max(c0)..((y + h).ceil() as i32 + 1).min(c1) {
            let row = &mut self.px()[(yy * cw + x0) as usize..(yy * cw + x1) as usize];
            for (i, p) in row.iter_mut().enumerate() {
                let k = cov(x0 as f32 + i as f32 + 0.5, yy as f32 + 0.5);
                if k > 0.0 {
                    Self::blend(p, c, k);
                }
            }
        }
    }

    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color) {
        let (cx, cy, r) = (x + w / 2.0, y + h / 2.0, r.min(w / 2.0).min(h / 2.0));
        self.shade(x, y, w, h, c, |px, py| {
            (0.5 - sd_rrect(px - cx, py - cy, w / 2.0, h / 2.0, r)).clamp(0.0, 1.0)
        });
    }

    /// Ring filled clockwise from 12 o'clock; `frac` 0..1.
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, th: f32, frac: f32, c: Color) {
        let o = r + th;
        let end = frac * std::f32::consts::TAU;
        let (ex, ey) = (cx + end.sin() * r, cy - end.cos() * r);
        self.shade(cx - o, cy - o, o * 2.0, o * 2.0, c, |px, py| {
            let (dx, dy) = (px - cx, py - cy);
            let band = 0.5 - (((dx * dx + dy * dy).sqrt() - r).abs() - th / 2.0);
            if band <= 0.0 || frac <= 0.0 {
                return 0.0;
            }
            let ang = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU);
            if ang <= end {
                return band.min(1.0);
            }
            // round caps at both ends
            let cap = |x: f32, y: f32| 0.5 + th / 2.0 - ((px - x).powi(2) + (py - y).powi(2)).sqrt();
            cap(cx, cy - r).max(cap(ex, ey)).clamp(0.0, 1.0)
        });
    }

    /// A pill filled up to `frac` from the left, cut straight there.
    pub fn gauge(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, frac: f32, on: Color, off: Color) {
        let (cx, cy, end) = (x + w / 2.0, y + h / 2.0, x + w * frac);
        let pill = |px: f32, py: f32| (0.5 - sd_rrect(px - cx, py - cy, w / 2.0, h / 2.0, r)).clamp(0.0, 1.0);
        self.shade(x, y, w, h, off, |px, py| pill(px, py) * (px - end + 0.5).clamp(0.0, 1.0));
        self.shade(x, y, w, h, on, |px, py| pill(px, py) * (end - px + 0.5).clamp(0.0, 1.0));
    }

    pub fn mask(&mut self, m: &Mask, x: f32, y: f32, c: Color) {
        self.mask_split(m, x, y, 0.0, c, c);
    }

    /// Text in one colour left of `at` and another right of it.
    pub fn mask_split(&mut self, m: &Mask, x: f32, y: f32, at: f32, left: Color, c: Color) {
        let at = at.round() as i32;
        let (x, y) = (x.round() as i32, y.round() as i32);
        let (cw, [c0, c1]) = (self.w, self.clip);
        for my in 0..m.h {
            let yy = y + my;
            if yy < c0 || yy >= c1 {
                continue;
            }
            for mx in 0..m.w {
                let xx = x + mx;
                let a = m.a[(my * m.w + mx) as usize];
                if a > 0 && xx >= 0 && xx < cw {
                    let c = if xx < at { left } else { c };
                    Self::blend(&mut self.px()[(yy * cw + xx) as usize], c, a as f32 / 255.0);
                }
            }
        }
    }

    /// Draws a square image scaled to `size`, clipped to corner radius `r`.
    pub fn image(&mut self, m: &Mips, x: f32, y: f32, size: f32, r: f32, alpha: f32) {
        if size < 1.0 || alpha <= 0.002 {
            return;
        }
        let (n, src) = m.0.iter().rev().find(|(n, _)| *n as f32 >= size).unwrap_or(&m.0[0]);
        let (n, k) = (*n as i32, *n as f32 / size);
        let (cw, [c0, c1], hs) = (self.w, self.clip, size / 2.0);
        let x0 = (x.floor() as i32).clamp(0, cw);
        let x1 = ((x + size).ceil() as i32).clamp(0, cw);
        for yy in (y.floor() as i32).max(c0)..((y + size).ceil() as i32).min(c1) {
            let fy = yy as f32 + 0.5 - y;
            let sy = (fy * k - 0.5).clamp(0.0, (n - 1) as f32);
            let (iy, ty) = (sy as i32, sy.fract());
            let iy1 = (iy + 1).min(n - 1);
            for xx in x0..x1 {
                let fx = xx as f32 + 0.5 - x;
                let cov = (0.5 - sd_rrect(fx - hs, fy - hs, hs, hs, r)).clamp(0.0, 1.0) * alpha;
                if cov <= 0.0 {
                    continue;
                }
                let sx = (fx * k - 0.5).clamp(0.0, (n - 1) as f32);
                let (ix, tx) = (sx as i32, sx.fract());
                let ix1 = (ix + 1).min(n - 1);
                let g = |x: i32, y: i32| unpack(src[(y * n + x) as usize]);
                let (a, b, c, d) = (g(ix, iy), g(ix1, iy), g(ix, iy1), g(ix1, iy1));
                let mut s = [0f32; 4];
                for i in 0..4 {
                    let t = a[i] + (b[i] - a[i]) * tx;
                    let u = c[i] + (d[i] - c[i]) * tx;
                    s[i] = (t + (u - t) * ty) * cov;
                }
                if s[3] < 0.5 {
                    continue;
                }
                let p = &mut self.px()[(yy * cw + xx) as usize];
                let (dst, inv) = (unpack(*p), 1.0 - s[3] / 255.0);
                *p = pack(std::array::from_fn(|i| s[i] + dst[i] * inv));
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Top-down 32-bit DIB section.
pub unsafe fn dib(dc: HDC, w: i32, h: i32) -> (HBITMAP, *mut u32) {
    let bi = bitmap_info(w, h);
    let mut bits = std::ptr::null_mut();
    let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
        .expect("CreateDIBSection failed");
    (bmp, bits as *mut u32)
}

pub fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}
