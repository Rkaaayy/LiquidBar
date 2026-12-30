//! The liquid-glass material.
//!
//! Each pane is a signed-distance shape. Near its edge the backdrop is sampled
//! along the surface normal as if through a rounded bevel, with red and blue
//! bent by different amounts. Shapes fuse with a smooth minimum, which is what
//! lets the island bud out of the dock like a droplet.
use crate::canvas::{pack, sd_rrect, unpack, Canvas};

pub struct Backdrop {
    pub w: i32,
    pub h: i32,
    pub sharp: Vec<u32>,
    pub soft: Vec<u32>,
    pub heavy: Vec<u32>,
    /// Average brightness 0..1 behind the bar.
    pub lum: f32,
}

impl Backdrop {
    pub fn new(w: i32, h: i32, px: Vec<u32>, s: f32, bar_h: i32, top: bool) -> Backdrop {
        let n = (bar_h.min(h) * w) as usize;
        let behind = if top { &px[..n] } else { &px[px.len() - n..] };
        let sum: f64 = behind
            .iter()
            .map(|p| {
                let c = unpack(*p);
                (c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11) as f64
            })
            .sum();
        let lum = (sum / behind.len().max(1) as f64 / 255.0) as f32;
        let soft = blur(px.clone(), w, h, (1.5 * s) as i32);
        let heavy = blur(px.clone(), w, h, (7.0 * s) as i32);
        Backdrop { w, h, sharp: px, soft, heavy, lum }
    }

    /// For panels: a large area, frosted at quarter size so opening stays quick.
    pub fn quick(w: i32, h: i32, px: Vec<u32>, s: f32) -> Backdrop {
        let (qw, qh) = ((w + 3) / 4, (h + 3) / 4);
        let mut q = Vec::with_capacity((qw * qh) as usize);
        for y in 0..qh {
            for x in 0..qw {
                let mut t = [0u32; 3];
                for (j, i) in [(0, 0), (0, 2), (2, 0), (2, 2)] {
                    let p = px[((y * 4 + j).min(h - 1) * w + (x * 4 + i).min(w - 1)) as usize];
                    (0..3).for_each(|k| t[k] += p >> (16 - 8 * k) & 255);
                }
                q.push(0xff000000 | t[0] / 4 << 16 | t[1] / 4 << 8 | t[2] / 4);
            }
        }
        let grow = |r: i32| {
            let q = Backdrop { w: qw, h: qh, sharp: vec![], soft: blur(q.clone(), qw, qh, r), heavy: vec![], lum: 0.0 };
            let mut out = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                for x in 0..w {
                    let (fx, fy) = ((x as f32 + 0.5) / 4.0, (y as f32 + 0.5) / 4.0);
                    out.push(pack([q.soft_ch(fx, fy, 0), q.soft_ch(fx, fy, 1), q.soft_ch(fx, fy, 2), 255.0]));
                }
            }
            out
        };
        // Text behind the rim would refract into coloured specks, so even the
        // clearer copy is softened a little.
        Backdrop { w, h, sharp: vec![], soft: grow(1), heavy: grow((4.0 * s) as i32), lum: 0.0 }
    }

    #[inline]
    fn heavy_at(&self, x: f32, y: f32) -> [f32; 4] {
        let x = (x as i32).clamp(0, self.w - 1);
        let y = (y as i32).clamp(0, self.h - 1);
        unpack(self.heavy[(y * self.w + x) as usize])
    }

    /// One bilinear channel (0=r 1=g 2=b) of the lightly blurred backdrop.
    #[inline]
    fn soft_ch(&self, x: f32, y: f32, ch: u32) -> f32 {
        let x = (x - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (y - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (ix, iy) = (x as i32, y as i32);
        let (tx, ty) = (x - ix as f32, y - iy as f32);
        let (jx, jy) = ((ix + 1).min(self.w - 1), (iy + 1).min(self.h - 1));
        let sh = 16 - ch * 8;
        let g = |x: i32, y: i32| (self.soft[(y * self.w + x) as usize] >> sh & 255) as f32;
        let a = g(ix, iy) + (g(jx, iy) - g(ix, iy)) * tx;
        let b = g(ix, jy) + (g(jx, jy) - g(ix, jy)) * tx;
        a + (b - a) * ty
    }
}

/// Three box passes per axis, close enough to a gaussian.
fn blur(mut a: Vec<u32>, w: i32, h: i32, r: i32) -> Vec<u32> {
    if r < 1 {
        return a;
    }
    let mut line = vec![0u32; w.max(h) as usize];
    let mut pass = |a: &mut Vec<u32>, start: usize, step: usize, n: i32| {
        for i in 0..n as usize {
            line[i] = a[start + i * step];
        }
        let at = |i: i32| line[i.clamp(0, n - 1) as usize];
        let mut sum = [0i32; 3];
        let ch = |p: u32| [(p >> 16 & 255) as i32, (p >> 8 & 255) as i32, (p & 255) as i32];
        for i in -r..=r {
            let c = ch(at(i));
            (0..3).for_each(|k| sum[k] += c[k]);
        }
        let d = 2 * r + 1;
        for i in 0..n {
            a[start + i as usize * step] = 0xff000000
                | ((sum[0] / d) as u32) << 16
                | ((sum[1] / d) as u32) << 8
                | (sum[2] / d) as u32;
            let (o, q) = (ch(at(i - r)), ch(at(i + r + 1)));
            (0..3).for_each(|k| sum[k] += q[k] - o[k]);
        }
    };
    for _ in 0..3 {
        (0..h).for_each(|y| pass(&mut a, (y * w) as usize, 1, w));
        (0..w).for_each(|x| pass(&mut a, x as usize, w as usize, h));
    }
    a
}

#[derive(Clone, Copy)]
pub struct Pane {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub r: f32,
    /// r, g, b in 0..255 and opacity 0..1
    pub tint: [f32; 4],
}

pub struct Light {
    /// Cursor position; adds a soft glow in the glass under it.
    pub cursor: Option<(f32, f32)>,
    pub glow: f32,
}

/// Everything about a pixel that depends on shape alone, not on the backdrop.
#[derive(Clone, Copy)]
struct Geo {
    cov: f32,
    shadow: f32,
    tint: [f32; 4],
    /// Displacement of the refracted sample, zero past the bevel.
    dx: f32,
    dy: f32,
    /// How much of the refracted edge (vs. the frosted middle) shows.
    edge: f32,
    spec: f32,
    sheen: f32,
}

/// Signed distance to the fused panes, blended tint and nearest pane.
#[inline]
fn field(px: f32, py: f32, panes: &[Pane], act: &[usize], fuse: f32) -> (f32, [f32; 4], usize) {
    let (mut d, mut tint, mut near) = (f32::MAX, [0f32; 4], 0);
    for (j, &i) in act.iter().enumerate() {
        let p = &panes[i];
        let di = sd_rrect(px - p.x - p.w / 2.0, py - p.y - p.h / 2.0, p.w / 2.0, p.h / 2.0, p.r);
        if j == 0 {
            (d, tint, near) = (di, p.tint, i);
            continue;
        }
        let h = if fuse > 0.01 {
            (0.5 + 0.5 * (d - di) / fuse).clamp(0.0, 1.0)
        } else {
            (di < d) as i32 as f32
        };
        d += (di - d) * h - fuse * h * (1.0 - h);
        (0..4).for_each(|k| tint[k] += (p.tint[k] - tint[k]) * h);
        if h > 0.5 {
            near = i;
        }
    }
    (d, tint, near)
}

fn geometry(px: f32, py: f32, panes: &[Pane], act: &[usize], fuse: f32, s: f32) -> Option<Geo> {
    let (d, tint, near) = field(px, py, panes, act, fuse);
    if d >= REACH * s {
        return None;
    }
    let p = &panes[near];
    let mut g = Geo {
        cov: (0.5 - d).clamp(0.0, 1.0),
        shadow: 0.26 * (-(d / (7.0 * s)).max(0.0).powi(2)).exp(),
        tint,
        dx: 0.0,
        dy: 0.0,
        edge: 0.0,
        spec: 0.0,
        sheen: 0.07 * (1.0 - (py - p.y) / p.h).clamp(0.0, 1.0),
    };
    let band = (17.0 * s).min(p.h * 0.45);
    if g.cov > 0.0 && -d < band {
        let f = |x, y| field(x, y, panes, act, fuse).0;
        let nx = f(px + 0.5, py) - f(px - 0.5, py);
        let ny = f(px, py + 0.5) - f(px, py - 0.5);
        let e = (1.0 + d / band).clamp(0.0, 1.0);
        let bend = 30.0 * s * (1.0 - (1.0 - e * e).max(0.0).sqrt());
        (g.dx, g.dy, g.edge) = (nx * bend, ny * bend, (e * 1.8).min(1.0));
        // Bright rim facing the light, a weaker one opposite, faint all round.
        let dot = nx * -0.45 + ny * -0.893;
        let rim = (-(-d - 0.4).max(0.0) / (1.05 * s)).exp();
        let face = if dot > 0.0 { 0.80 } else { 0.42 };
        g.spec = (rim * (0.13 + face * dot.abs().powi(3)) + 0.12 * e * e * e * dot.max(0.0)).min(1.0);
    }
    Some(g)
}

/// Drop-shadow extent.
const REACH: f32 = 16.0;

/// `fuse` is the smooth-minimum radius in pixels; 0 keeps panes separate.
pub fn draw(c: &mut Canvas, bd: &Backdrop, panes: &[Pane], fuse: f32, s: f32, light: &Light) {
    let reach = REACH * s;
    let cw = c.w;
    for y in 0..c.h {
        let py = y as f32 + 0.5;
        let mut act = [0usize; 4];
        // Between its rounded ends a pane looks the same all along a row, so
        // the shape maths is done once per row there.
        let mut flat: [Option<(f32, f32, Geo)>; 4] = [None; 4];
        let mut n = 0;
        let (mut x0, mut x1) = (f32::MAX, f32::MIN);
        for (i, p) in panes.iter().enumerate().take(4) {
            if py > p.y - reach && py < p.y + p.h + reach {
                act[n] = i;
                n += 1;
                x0 = x0.min(p.x - reach);
                x1 = x1.max(p.x + p.w + reach);
                let side = p.r.max(18.0 * s);
                if fuse <= 0.01 && py > p.y && py < p.y + p.h && p.w > 2.0 * side + 2.0 {
                    if let Some(g) = geometry(p.x + p.w / 2.0, py, panes, &[i], 0.0, s) {
                        flat[i] = Some((p.x + side + 1.0, p.x + p.w - side - 1.0, g));
                    }
                }
            }
        }
        if n == 0 {
            continue;
        }
        let (x0, x1) = ((x0 as i32).clamp(0, cw), (x1 as i32).clamp(0, cw));
        let row = &mut c.px()[(y * cw) as usize..((y + 1) * cw) as usize];
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let hit = flat.iter().flatten().find(|f| px >= f.0 && px <= f.1).map(|f| f.2);
            let Some(g) = hit.or_else(|| geometry(px, py, panes, &act[..n], fuse, s)) else {
                continue;
            };
            if g.cov <= 0.0 {
                // Alpha 0 matters: Windows lets clicks through only there.
                row[x as usize] = ((g.shadow * 255.0) as u32) << 24;
                continue;
            }
            let deep = bd.heavy_at(px, py);
            let mut col = [deep[0], deep[1], deep[2]];
            if g.edge > 0.0 {
                for (k, split) in [0.80, 1.0, 1.22].into_iter().enumerate() {
                    let e = bd.soft_ch(px - g.dx * split, py - g.dy * split, k as u32);
                    col[k] += (e - col[k]) * g.edge;
                }
            }
            finish(&mut col, &g.tint);
            let mut add = g.sheen;
            if let Some((mx, my)) = light.cursor {
                let r2 = ((px - mx).powi(2) + (py - my).powi(2)) / (70.0 * s).powi(2);
                if r2 < 4.0 {
                    add += 0.13 * light.glow * (-r2 * 1.5).exp();
                }
            }
            let white = 1.0 - (1.0 - g.spec) * (1.0 - add);
            (0..3).for_each(|k| col[k] += (255.0 - col[k]) * white);
            let a = g.cov + g.shadow * (1.0 - g.cov);
            row[x as usize] = pack([col[0] * g.cov, col[1] * g.cov, col[2] * g.cov, a * 255.0]);
        }
    }
}

#[inline]
fn finish(c: &mut [f32; 3], tint: &[f32; 4]) {
    let l = c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11;
    for k in 0..3 {
        let sat = (l + (c[k] - l) * 1.35).clamp(0.0, 255.0);
        c[k] = sat + (tint[k] - sat) * tint[3];
    }
}
