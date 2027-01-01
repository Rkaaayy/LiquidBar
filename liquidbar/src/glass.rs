//! The liquid-glass material.
//!
//! Each pane is a signed-distance shape. Near its edge the backdrop is sampled
//! along the surface normal as if through a rounded bevel, with red and blue
//! bent by different amounts. Shapes fuse with a smooth minimum, which is what
//! lets the island bud out of the dock like a droplet.
use crate::canvas::{pack, sd_rrect, unpack, Canvas};

/// A blurred picture needs few pixels, so it is kept small.
struct Layer {
    w: i32,
    h: i32,
    /// Pixels here per pixel on screen.
    k: f32,
    px: Vec<u32>,
}

impl Layer {
    /// Averages blocks of n x n.
    fn shrink(w: i32, h: i32, px: &[u32], n: i32) -> Layer {
        let (qw, qh) = ((w + n - 1) / n, (h + n - 1) / n);
        let mut q = Vec::with_capacity((qw * qh) as usize);
        for y in 0..qh {
            for x in 0..qw {
                let mut t = [0u32; 3];
                for j in 0..n {
                    for i in 0..n {
                        let p = px[((y * n + j).min(h - 1) * w + (x * n + i).min(w - 1)) as usize];
                        (0..3).for_each(|k| t[k] += p >> (16 - 8 * k) & 255);
                    }
                }
                let m = (n * n) as u32;
                q.push(0xff000000 | t[0] / m << 16 | t[1] / m << 8 | t[2] / m);
            }
        }
        Layer { w: qw, h: qh, k: 1.0 / n as f32, px: q }
    }

    fn blur(&self, radii: [i32; 3]) -> Layer {
        Layer { px: blur(self.px.clone(), self.w, self.h, radii), ..*self }
    }

    /// The four pixels around a place on screen, and how far between them.
    #[inline]
    fn around(&self, x: f32, y: f32) -> ([u32; 4], f32, f32) {
        let x = (x * self.k - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (y * self.k - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (ix, iy) = (x as i32, y as i32);
        let (jx, jy) = ((ix + 1).min(self.w - 1), (iy + 1).min(self.h - 1));
        let g = |x: i32, y: i32| self.px[(y * self.w + x) as usize];
        ([g(ix, iy), g(jx, iy), g(ix, jy), g(jx, jy)], x - ix as f32, y - iy as f32)
    }

    #[inline]
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let (q, tx, ty) = self.around(x, y);
        let q = q.map(unpack);
        std::array::from_fn(|k| {
            let a = q[0][k] + (q[1][k] - q[0][k]) * tx;
            let b = q[2][k] + (q[3][k] - q[2][k]) * tx;
            a + (b - a) * ty
        })
    }

    /// One channel (0=r 1=g 2=b).
    #[inline]
    fn channel(&self, x: f32, y: f32, ch: u32) -> f32 {
        let (q, tx, ty) = self.around(x, y);
        let q = q.map(|p| (p >> (16 - ch * 8) & 255) as f32);
        let a = q[0] + (q[1] - q[0]) * tx;
        let b = q[2] + (q[3] - q[2]) * tx;
        a + (b - a) * ty
    }
}

/// What is behind the glass: nearly clear for the rim, frosted for the middle.
pub struct Backdrop {
    soft: Layer,
    heavy: Layer,
    /// Average brightness 0..1 behind the bar.
    pub lum: f32,
}

impl Backdrop {
    pub fn new(w: i32, h: i32, px: &[u32], s: f32, bar_h: i32, top: bool) -> Backdrop {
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
        Backdrop {
            soft: Layer::shrink(w, h, px, 2).blur(radii(1.3 * s / 2.0)),
            heavy: Layer::shrink(w, h, px, 4).blur(radii(7.2 * s / 4.0)),
            lum,
        }
    }

    /// For panels: a large area, all at quarter size so opening stays quick.
    /// Text behind the rim would refract into coloured specks, so even the
    /// clearer copy is softened a little.
    pub fn quick(w: i32, h: i32, px: &[u32], s: f32) -> Backdrop {
        let q = Layer::shrink(w, h, px, 4);
        Backdrop { soft: q.blur([1; 3]), heavy: q.blur([(4.0 * s) as i32; 3]), lum: 0.0 }
    }

    /// The colour at a place, for pictures of the bar.
    pub fn clear_at(&self, x: f32, y: f32) -> [f32; 3] {
        self.soft.at(x, y)
    }
}

/// Box radii for three passes that together come closest to a gaussian.
fn radii(sigma: f32) -> [i32; 3] {
    let spread = |r: [i32; 3]| r.iter().map(|r| ((2 * r + 1).pow(2) - 1) as f32 / 12.0).sum::<f32>();
    let mut r = [0; 3];
    for i in (0..3).cycle().take(300) {
        let mut up = r;
        up[i] += 1;
        if (spread(up) - sigma * sigma).abs() >= (spread(r) - sigma * sigma).abs() {
            break;
        }
        r = up;
    }
    r
}

/// Three box passes per axis, close enough to a gaussian.
fn blur(mut a: Vec<u32>, w: i32, h: i32, radii: [i32; 3]) -> Vec<u32> {
    let mut line = vec![0u32; w.max(h) as usize];
    let mut pass = |a: &mut Vec<u32>, start: usize, step: usize, n: i32, r: i32| {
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
    for r in radii.into_iter().filter(|r| *r > 0) {
        (0..h).for_each(|y| pass(&mut a, (y * w) as usize, 1, w, r));
        (0..w).for_each(|x| pass(&mut a, x as usize, w as usize, h, r));
    }
    a
}

#[derive(Clone, Copy, PartialEq)]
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
    /// Rows that belong to other windows start above (or below) this one.
    /// A pane that keeps to its side casts no shadow across, as Windows gives
    /// us the clicks on every pixel we touch, however faint.
    pub lid: Option<(f32, bool)>,
}

/// Everything about a pixel that depends on shape alone, not on the backdrop.
#[derive(Clone, Copy)]
struct Geo {
    cov: f32,
    shadow: f32,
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

fn geometry(px: f32, py: f32, panes: &[Pane], act: &[usize], fuse: f32, s: f32) -> Option<(Geo, [f32; 4])> {
    let (d, tint, near) = field(px, py, panes, act, fuse);
    if d >= REACH * s {
        return None;
    }
    let p = &panes[near];
    let mut g = Geo {
        cov: (0.5 - d).clamp(0.0, 1.0),
        shadow: 0.26 * (-(d / (7.0 * s)).max(0.0).powi(2)).exp(),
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
    Some((g, tint))
}

/// Drop-shadow extent.
const REACH: f32 = 16.0;

/// Colour of a covered pixel, multiplied by its coverage.
#[inline]
fn colour(bd: &Backdrop, px: f32, py: f32, g: &Geo, tint: &[f32; 4], add: f32) -> u32 {
    // Right at the rim nothing of the frosted middle shows.
    let mut col = if g.edge < 1.0 { bd.heavy.at(px, py) } else { [0.0; 3] };
    if g.edge > 0.0 {
        for (k, split) in [0.80, 1.0, 1.22].into_iter().enumerate() {
            let e = bd.soft.channel(px - g.dx * split, py - g.dy * split, k as u32);
            col[k] += (e - col[k]) * g.edge;
        }
    }
    finish(&mut col, tint);
    let white = 1.0 - (1.0 - g.spec) * (1.0 - g.sheen - add);
    (0..3).for_each(|k| col[k] += (255.0 - col[k]) * white);
    let a = g.cov + g.shadow * (1.0 - g.cov);
    pack([col[0] * g.cov, col[1] * g.cov, col[2] * g.cov, a * 255.0])
}

/// The soft light under the cursor, as a share of white.
struct Lamp {
    x: f32,
    y: f32,
    k: f32,
    power: f32,
}

impl Lamp {
    fn new(light: &Light, s: f32) -> Option<Lamp> {
        let (x, y) = light.cursor.filter(|_| light.glow > 0.004)?;
        Some(Lamp { x, y, k: 1.5 / (70.0 * s).powi(2), power: 0.13 * light.glow })
    }
    #[inline]
    fn fall(&self, d: f32) -> f32 {
        (-d * d * self.k).exp()
    }
}

/// The shape of a pane's two ends, which do not change as it slides along.
struct Shape {
    key: [f32; 7],
    /// Columns in each end, and the rows covered.
    n: [i32; 2],
    y: [i32; 2],
    ends: [Vec<Geo>; 2],
    /// One column through the middle, where every column is the same.
    mid: Vec<Geo>,
}

impl Shape {
    fn key(p: &Pane, s: f32, lid: Option<(f32, bool)>) -> [f32; 7] {
        let (l, top) = lid.unwrap_or((-1.0, false));
        let short = if p.w < 2.0 * Shape::side(p, s) as f32 + 2.0 { p.w } else { 0.0 };
        [p.y, p.h, p.r, s, l, top as u8 as f32, short]
    }
    /// How far the round end reaches in.
    fn side(p: &Pane, s: f32) -> i32 {
        p.r.max(18.0 * s).ceil() as i32 + 1
    }

    fn new(p: &Pane, s: f32, lid: Option<(f32, bool)>, rows: i32) -> Shape {
        let reach = (REACH * s).ceil() as i32;
        let (x, w, side) = (p.x as i32, p.w as i32, Shape::side(p, s));
        let n = if w > 2 * side { [side; 2] } else { [w / 2, w - w / 2] };
        let y = [((p.y - REACH * s).floor() as i32).clamp(0, rows), ((p.y + p.h + REACH * s).ceil() as i32).clamp(0, rows)];
        let keeps = lid.is_some_and(|(l, top)| if top { p.y + p.h <= l + 1.0 } else { p.y >= l - 1.0 });
        let none = Geo { cov: 0.0, shadow: 0.0, dx: 0.0, dy: 0.0, edge: 0.0, spec: 0.0, sheen: 0.0 };
        let geo = |x: i32, y: i32| {
            let py = y as f32 + 0.5;
            let mut g = geometry(x as f32 + 0.5, py, std::slice::from_ref(p), &[0], 0.0, s).map_or(none, |g| g.0);
            if let (Some((l, top)), true) = (lid, keeps && g.cov <= 0.0) {
                g.shadow *= ((if top { l - py } else { py - l }) / (5.0 * s)).clamp(0.0, 1.0);
            }
            g
        };
        let end = |x0: i32, x1: i32| (y[0]..y[1]).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| geo(x, y)).collect();
        Shape {
            key: Shape::key(p, s, lid),
            n: [n[0] + reach, n[1] + reach],
            y,
            ends: [end(x - reach, x + n[0]), end(x + w - n[1], x + w + reach)],
            mid: (y[0]..y[1]).map(|y| geo(x + w / 2, y)).collect(),
        }
    }
}

/// Finished glass between the ends. What a pixel there looks like depends on
/// where it is, not on where the pane begins, so it lasts while panes slide.
struct Plate {
    key: ([f32; 7], [f32; 4]),
    x: i32,
    w: i32,
    done: Vec<bool>,
    px: Vec<u32>,
}

/// What `draw` remembers from frame to frame. Start afresh with a new backdrop.
#[derive(Default)]
pub struct Memory {
    shapes: Vec<Shape>,
    plates: Vec<Plate>,
    /// Ends as last drawn, for panes that did not move.
    ends: Vec<(Pane, [Vec<u32>; 2])>,
}

/// The entry that fits, moved to the back; else a new one, dropping the one
/// unused for longest.
fn recall<T>(v: &mut Vec<T>, fits: impl Fn(&T) -> bool, new: impl FnOnce() -> T) -> &mut T {
    match v.iter().position(fits) {
        Some(i) => v[i..].rotate_left(1),
        None => {
            if v.len() >= 4 {
                v.remove(0);
            }
            v.push(new());
        }
    }
    v.last_mut().unwrap()
}

/// `fuse` is the smooth-minimum radius in pixels; 0 keeps panes separate.
/// Expects the pixels it will touch to be clear.
pub fn draw(c: &mut Canvas, bd: &Backdrop, panes: &[Pane], fuse: f32, s: f32, light: &Light, mem: &mut Memory) {
    if fuse > 0.01 {
        return draw_fused(c, bd, panes, fuse, s, light);
    }
    for p in panes {
        // Whole pixels across, so that a shape is the same wherever it is.
        let x = p.x.round();
        let p = Pane { x, w: (p.x + p.w).round() - x, ..*p };
        if p.w >= 1.0 && p.h > 0.0 {
            draw_pane(c, bd, &p, s, light, mem);
        }
    }
}

fn draw_pane(c: &mut Canvas, bd: &Backdrop, p: &Pane, s: f32, light: &Light, mem: &mut Memory) {
    let (cw, rows) = (c.w, c.h);
    let key = Shape::key(p, s, light.lid);
    let shape = recall(&mut mem.shapes, |t| t.key == key, || Shape::new(p, s, light.lid, rows));
    let reach = (REACH * s).ceil() as i32;
    let (x0, x1) = (p.x as i32 - reach, (p.x + p.w) as i32 + reach);
    let (m0, m1) = (x0 + shape.n[0], x1 - shape.n[1]); // the middle
    let paint = |px: i32, y: i32, g: &Geo| {
        if g.cov > 0.0 { colour(bd, px as f32 + 0.5, y as f32 + 0.5, g, &p.tint, 0.0) } else { ((g.shadow * 255.0) as u32) << 24 }
    };

    let fresh = || {
        let side = |k: usize, from: i32| {
            let n = shape.n[k];
            shape.ends[k].iter().enumerate().map(|(i, g)| paint(from + i as i32 % n, shape.y[0] + i as i32 / n, g)).collect::<Vec<u32>>()
        };
        (*p, [side(0, x0), side(1, m1)])
    };
    let ends = &recall(&mut mem.ends, |e| e.0 == *p, fresh).1;

    let (v0, v1) = (m0.clamp(0, cw), m1.clamp(0, cw));
    let pk = (key, p.tint);
    let fits = |q: &Plate| q.key == pk && q.x <= v0 && q.x + q.w >= v1;
    let high = shape.mid.len();
    // Panes that look alike share one, wide enough for all of them.
    let (mut lo, mut hi) = (v0, v1);
    if !mem.plates.iter().any(fits) {
        mem.plates.retain(|q| {
            if q.key == pk {
                (lo, hi) = (lo.min(q.x), hi.max(q.x + q.w));
            }
            q.key != pk
        });
    }
    let plate = recall(&mut mem.plates, fits, || {
        let room = (40.0 * s) as i32; // to slide without starting over
        let x = (lo - room).max(0);
        let w = (hi + room).min(cw) - x;
        Plate { key: pk, x, w, done: vec![false; w.max(0) as usize], px: vec![0; w.max(0) as usize * high] }
    });
    // Runs of columns not seen before.
    let mut x = v0;
    while x < v1 {
        let from = x;
        while x < v1 && !plate.done[(x - plate.x) as usize] {
            plate.done[(x - plate.x) as usize] = true;
            x += 1;
        }
        if x > from {
            for (i, g) in shape.mid.iter().enumerate() {
                let o = i * plate.w as usize;
                for x in from..x {
                    plate.px[o + (x - plate.x) as usize] = paint(x, shape.y[0] + i as i32, g);
                }
            }
        }
        x += 1;
    }

    let lamp = Lamp::new(light, s);
    let far = 140.0 * s;
    let lit = lamp.as_ref().map(|l| (((l.x - far) as i32).max(x0).max(0), ((l.x + far) as i32).min(x1).min(cw)));
    let across: Vec<f32> = match (&lamp, lit) {
        (Some(l), Some((a, b))) => (a..b).map(|x| l.fall(x as f32 + 0.5 - l.x)).collect(),
        _ => vec![],
    };
    for (i, mid) in shape.mid.iter().enumerate() {
        let y = shape.y[0] + i as i32;
        let row = &mut c.px()[(y * cw) as usize..((y + 1) * cw) as usize];
        for (k, from) in [(0, x0), (1, m1)] {
            let n = shape.n[k];
            let (a, b) = ((-from).clamp(0, n), (cw - from).clamp(0, n));
            let o = i * n as usize;
            for j in a..b {
                // Where two shadows meet the darker one counts.
                let (v, d) = (ends[k][o + j as usize], &mut row[(from + j) as usize]);
                if v >> 24 > *d >> 24 {
                    *d = v;
                }
            }
        }
        if v1 > v0 {
            let o = i * plate.w as usize;
            let from = &plate.px[o + (v0 - plate.x) as usize..o + (v1 - plate.x) as usize];
            let to = &mut row[v0 as usize..v1 as usize];
            if mid.cov > 0.0 {
                to.copy_from_slice(from);
            } else {
                // Only shadow: it must not dim glass it happens to touch.
                to.iter_mut().zip(from).filter(|(d, v)| **v >> 24 > **d >> 24).for_each(|(d, v)| *d = *v);
            }
        }
        let Some((l, (a, b))) = lamp.as_ref().zip(lit) else { continue };
        let up = l.fall(y as f32 + 0.5 - l.y) * l.power / (1.0 - mid.sheen);
        if up < 0.002 || mid.cov <= 0.0 {
            continue;
        }
        for x in a..b {
            let cov = if x < m0 {
                shape.ends[0][i * shape.n[0] as usize + (x - x0) as usize].cov
            } else if x >= m1 {
                shape.ends[1][i * shape.n[1] as usize + (x - m1) as usize].cov
            } else {
                mid.cov
            };
            if cov > 0.0 {
                let (q, t) = (unpack(row[x as usize]), up * across[(x - a) as usize]);
                row[x as usize] = pack([0, 1, 2, 3].map(|k| if k < 3 { q[k] + (255.0 * cov - q[k]) * t } else { q[k] }));
            }
        }
    }
}

/// While the island buds out of the dock every pixel depends on both.
fn draw_fused(c: &mut Canvas, bd: &Backdrop, panes: &[Pane], fuse: f32, s: f32, light: &Light) {
    let reach = REACH * s;
    let cw = c.w;
    let lamp = Lamp::new(light, s);
    for y in 0..c.h {
        let py = y as f32 + 0.5;
        let mut act = [0usize; 4];
        let mut n = 0;
        let (mut x0, mut x1) = (f32::MAX, f32::MIN);
        for (i, p) in panes.iter().enumerate().take(4) {
            if py > p.y - reach && py < p.y + p.h + reach {
                act[n] = i;
                n += 1;
                x0 = x0.min(p.x - reach);
                x1 = x1.max(p.x + p.w + reach);
            }
        }
        if n == 0 {
            continue;
        }
        let (x0, x1) = ((x0 as i32).clamp(0, cw), (x1 as i32).clamp(0, cw));
        let up = lamp.as_ref().map_or(0.0, |l| l.power * l.fall(py - l.y));
        let row = &mut c.px()[(y * cw) as usize..((y + 1) * cw) as usize];
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let Some((g, tint)) = geometry(px, py, panes, &act[..n], fuse, s) else { continue };
            if g.cov <= 0.0 {
                let shade = light.lid.map_or(1.0, |l| inside(l, py, panes, &act[..n], px, s));
                // Alpha 0 matters: Windows lets clicks through only there.
                row[x as usize] = ((g.shadow * shade * 255.0) as u32) << 24;
                continue;
            }
            let add = if up > 0.002 { lamp.as_ref().map_or(0.0, |l| up * l.fall(px - l.x)) } else { 0.0 };
            row[x as usize] = colour(bd, px, py, &g, &tint, add);
        }
    }
}

/// How much shadow is left this close to the lid: none beyond it.
fn inside((lid, top): (f32, bool), py: f32, panes: &[Pane], act: &[usize], px: f32, s: f32) -> f32 {
    let p = &panes[field(px, py, panes, act, 0.0).2];
    let (room, keeps) = if top { (lid - py, p.y + p.h <= lid + 1.0) } else { (py - lid, p.y >= lid - 1.0) };
    if keeps { (room / (5.0 * s)).clamp(0.0, 1.0) } else { 1.0 }
}

#[inline]
fn finish(c: &mut [f32; 3], tint: &[f32; 4]) {
    let l = c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11;
    for k in 0..3 {
        let sat = (l + (c[k] - l) * 1.35).clamp(0.0, 255.0);
        c[k] = sat + (tint[k] - sat) * tint[3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bar of a 4K display at 150 %, with things moving.
    #[test]
    #[ignore]
    fn speed() {
        let (w, h, s) = (3840, 321, 1.5f32);
        let px: Vec<u32> = (0..w * h).map(|i| 0xff000000 | (i as u32).wrapping_mul(2654435761) >> 9).collect();
        let t = std::time::Instant::now();
        let bd = Backdrop::new(w, h, &px, s, 93, false);
        println!("backdrop {:.1} ms", t.elapsed().as_secs_f32() * 1e3);
        let (mut c, mut mem) = (Canvas::new(w, h), Memory::default());
        let y = h as f32 - 61.0 * s;
        for (what, tips, moves) in [("still", false, false), ("sliding", false, true), ("sliding with a label", true, true)] {
            let t = std::time::Instant::now();
            for i in 0..100 {
                let d = if moves { i as f32 * 0.37 } else { 0.0 };
                let pane = |x: f32, y: f32, w: f32, h: f32| Pane { x, y, w, h, r: (27.0 * s).min(h / 2.0), tint: [18.0, 20.0, 28.0, 0.24] };
                let mut p = vec![pane(1300.0 - d, y, 800.0 + 2.0 * d, 54.0 * s), pane(2115.0 + d, y, 750.0, 54.0 * s), pane(946.0 - d, y, 339.0, 54.0 * s)];
                if tips {
                    p.push(pane(1500.0, y - 48.5 * s, 150.0, 29.0 * s));
                }
                c.clear([800, 60, 3000, h]);
                let lid = Some((h as f32 - 66.0 * s, false));
                draw(&mut c, &bd, &p, 0.0, s, &Light { cursor: Some((1500.0 + d, y + 40.0)), glow: 1.0, lid }, &mut mem);
            }
            println!("{what}: {:.2} ms a frame", t.elapsed().as_secs_f32() * 10.0);
        }
    }
}
