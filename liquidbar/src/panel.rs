//! The glass pop-up: one window that serves as Start, Quick Settings, the
//! calendar, right-click menus and window previews. It is painted once when
//! opened (over a frosted copy of what is behind it) and again only when
//! something on it changes; the opening animation just unmasks that picture.
use crate::bar::{lerp, smooth, Rc4, Spring};
use crate::canvas::{pack, unpack, Canvas, Color, Mips};
use crate::glass::{self, Backdrop, Light, Pane};
use crate::opts::{Opt, Opts, TINTS};
use crate::{audio::Device, sys, timer, tray, wifi::Net, work::Clip};
use crate::text::Text;
use crate::work::{App, Note};
use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    None,
    Run(String),
    Exec(String, String, String),
    Focus(isize),
    CloseWin(isize),
    CloseAll,
    Pin,
    StartPin(String),
    ToggleReplace,
    ToggleAuto,
    ToggleAll,
    Tray(u32),
    Networks,
    Back,
    Pick(String),
    Join(String),
    Leave,
    Reveal,
    Sound,
    Device(String),
    AppVol(String),
    GlowLevel,
    Settings,
    Set(Opt, u8),
    Tab(u8),
    Defaults,
    Update,
    EndTask,
    Clip(String),
    DropClip(String),
    ClearClips,
    /// Minutes to start; 0 pause, -1 one minute more, -2 stop.
    Timer(i32),
    Rest,
    Quit,
    Key(char),
    Wifi,
    Bluetooth,
    Dark,
    Mute,
    Volume,
    Bright,
    Month(i32),
    Dismiss(u32),
    ClearNotes,
    Power,
    Lock,
    Sleep,
    Restart,
    Shutdown,
}

pub enum Entry {
    Head(String),
    Line,
    /// The start-with-Windows slider.
    Startup,
    Item { label: String, icon: Icon, act: Act, on: bool },
}

pub enum Icon {
    Glyph(char),
    /// Key for the background icon loader.
    File(String),
}

pub enum View {
    Menu(Vec<Entry>),
    /// Title and handle of each window.
    Preview(Vec<(isize, String)>),
    Start,
    Quick,
    Networks,
    /// Sound devices; how many rows to make room for.
    Sound(usize),
    Calendar,
    Settings,
    Clips,
    Timer,
    Tray(Vec<tray::Icon>),
}

/// Things the views show that belong to the bar or arrive from the worker.
#[derive(Default)]
pub struct Info {
    pub vol: f32,
    pub muted: bool,
    pub battery: Option<crate::battery::Battery>,
    pub net: String,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub dark: bool,
    pub bright: Option<f32>,
    pub hdr: Option<bool>,
    pub nets: Option<Vec<Net>>,
    pub nets_loaded: bool,
    pub outs: Vec<Device>,
    pub mics: Vec<Device>,
    /// Program path, name and volume.
    pub mixer: Vec<(String, String, f32)>,
    pub clips: Option<Vec<Clip>>,
    pub clips_loaded: bool,
    pub clips_off: bool,
    pub opts: Opts,
    /// Replaces the taskbar, on all displays, starts with Windows.
    pub general: [bool; 3],
    pub notes: Option<Vec<Note>>,
    pub notes_loaded: bool,
    pub apps: Vec<App>,
    pub start: Vec<String>,
    pub icons: HashMap<String, Option<Mips>>,
    /// Icons kept ready on disk, while Start is open.
    pub shelf: Option<crate::shelf::Shelf>,
    /// Icons the last paint wanted and did not have.
    pub missing: Vec<String>,
    /// Already asked for.
    pub pending: std::collections::HashSet<String>,
}

struct Thumb {
    id: isize,
    win: isize,
    size: SIZE,
}

pub struct Panel {
    pub hwnd: HWND,
    pub s: f32,
    pub view: View,
    /// Which button or app opened it.
    pub key: String,
    canvas: Canvas,
    glass: Vec<u32>,
    full: Vec<u32>,
    pos: POINT,
    /// Small shape the panel grows out of, in panel coordinates.
    seed: Rc4,
    pub open: Spring,
    pub cursor: Option<(f32, f32)>,
    pub pressed: Act,
    zones: Vec<(Act, Rc4)>,
    pub scroll: Spring,
    max_scroll: f32,
    thumbs: Vec<Thumb>,
    pub query: String,
    pub sel: usize,
    /// What Enter runs, in order, while searching.
    results: Vec<Act>,
    pub month: i32,
    pub power: bool,
    pub dirty: bool,
    /// Network whose row is unfolded, one being joined, and how it went.
    pub pick: Option<String>,
    pub busy: Option<String>,
    pub status: String,
    pub reveal: bool,
    /// Page of the settings.
    pub tab: u8,
    /// Glass colour the user picked.
    pub tint: Option<[f32; 3]>,
}

const M: f32 = 18.0; // shadow margin
const WHITE: Color = Color(1.0, 1.0, 1.0, 1.0);
const BLUE: Color = Color(0.25, 0.60, 1.0, 1.0);

/// Drawing helpers shared by the views.
struct Ui<'a> {
    c: &'a mut Canvas,
    t: &'a mut Text,
    s: f32,
    at: Option<(f32, f32)>,
    held: &'a Act,
    zones: &'a mut Vec<(Act, Rc4)>,
}

impl Ui<'_> {
    /// Left-aligned text, vertically centred on `cy`. Returns its width.
    fn text(&mut self, x: f32, cy: f32, s: &str, size: f32, weight: i32, maxw: f32, a: f32) -> f32 {
        let m = self.t.get(s, size * self.s, weight, maxw.max(1.0));
        self.c.mask(&m, x, cy - m.h as f32 / 2.0, WHITE.a(a));
        m.w as f32
    }
    fn centred(&mut self, cx: f32, cy: f32, s: &str, size: f32, weight: i32, maxw: f32, a: f32) {
        let m = self.t.get(s, size * self.s, weight, maxw);
        self.c.mask(&m, cx - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, WHITE.a(a));
    }
    fn glyph(&mut self, cx: f32, cy: f32, g: char, size: f32, col: Color) {
        let m = self.t.icon(g, size * self.s);
        self.c.mask(&m, cx - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, col);
    }
    /// Registers a clickable area and draws its hover state.
    fn zone(&mut self, r: Rc4, rad: f32, act: Act) -> bool {
        let [c0, c1] = self.c.clip;
        let over = self.at.is_some_and(|(x, y)| r.has(x, y) && y >= c0 as f32 && y < c1 as f32);
        if over {
            let a = if *self.held == act { 0.22 } else { 0.12 };
            self.c.rrect(r.x, r.y, r.w, r.h, rad * self.s, WHITE.a(a));
        }
        // Clip, so rows scrolled out of view cannot be clicked.
        let (y0, y1) = (r.y.max(c0 as f32), (r.y + r.h).min(c1 as f32));
        if y1 > y0 {
            self.zones.push((act, Rc4 { y: y0, h: y1 - y0, ..r }));
        }
        over
    }
    fn slider(&mut self, r: Rc4, g: char, v: f32, act: Act) {
        let s = self.s;
        let cy = r.y + r.h / 2.0;
        // A thick glassy pill that fills up, with the glyph riding inside it.
        self.c.rrect(r.x, r.y, r.w, r.h, r.h / 2.0, WHITE.a(0.13));
        let w = r.h + (r.w - r.h) * v.clamp(0.0, 1.0);
        self.c.rrect(r.x, r.y, w, r.h, r.h / 2.0, WHITE.a(0.90));
        self.glyph(r.x + r.h / 2.0, cy, g, 15.0, Color(0.1, 0.11, 0.15, 0.9));
        let pct = format!("{:.0}", v * 100.0);
        self.centred(r.x + r.w + 20.0 * s, cy, &pct, 12.0, 500, 60.0 * s, 0.8);
        self.zones.push((act, r));
    }
}

fn image(ui: &mut Ui, info: &mut Info, key: &str, x: f32, y: f32, size: f32) {
    if !info.icons.contains_key(key) {
        if let Some(m) = info.shelf.as_ref().and_then(|s| s.get(key)) {
            info.icons.insert(key.into(), m);
        }
    }
    match info.icons.get(key) {
        Some(Some(m)) => ui.c.image(m, x, y, size, 0.0, 1.0),
        Some(None) => ui.glyph(x + size / 2.0, y + size / 2.0, '\u{ECAA}', size / ui.s * 0.7, WHITE.a(0.7)),
        None => {
            ui.c.rrect(x, y, size, size, size * 0.24, WHITE.a(0.08));
            info.missing.push(key.into());
        }
    }
}

impl Panel {
    pub fn new(hwnd: HWND) -> Panel {
        Panel {
            hwnd,
            s: 1.0,
            view: View::Quick,
            key: String::new(),
            canvas: Canvas::new(1, 1),
            glass: vec![],
            full: vec![],
            pos: POINT::default(),
            seed: Rc4::default(),
            open: Spring::default(),
            cursor: None,
            pressed: Act::None,
            zones: vec![],
            scroll: Spring::default(),
            max_scroll: 0.0,
            thumbs: vec![],
            query: String::new(),
            sel: 0,
            results: vec![],
            month: 0,
            power: false,
            dirty: false,
            pick: None,
            busy: None,
            status: String::new(),
            reveal: false,
            tab: 0,
            tint: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.t > 0.0
    }
    pub fn is_preview(&self) -> bool {
        self.is_open() && matches!(self.view, View::Preview(_))
    }

    /// Size without the shadow margin, in 96-dpi units.
    fn size(&self, room: (f32, f32)) -> (f32, f32) {
        match &self.view {
            View::Menu(v) => {
                let h: f32 = v.iter().map(entry_h).sum();
                (330.0, h + 16.0)
            }
            View::Preview(w) => {
                let cells: f32 = w.iter().map(|w| self.cell(w.0).0 + 10.0).sum();
                (cells + 10.0, 178.0)
            }
            View::Start => (644.0, room.1.min(700.0)),
            View::Quick => (364.0, 392.0),
            View::Networks => (364.0, 470.0),
            View::Sound(n) => (364.0, (194.0 + 48.0 * *n as f32).min(650.0)),
            View::Tray(v) => (4.0 * 84.0 + 24.0, v.len().div_ceil(4) as f32 * 78.0 + 24.0),
            View::Clips => (380.0, 460.0),
            View::Timer => (300.0, 306.0),
            View::Settings => (560.0, room.1.min(620.0)),
            View::Calendar => (372.0, room.1.min(700.0)),
        }
    }

    /// Thumbnail size for a window, keeping its shape.
    fn cell(&self, win: isize) -> (f32, f32) {
        let sz = self.thumbs.iter().find(|t| t.win == win).map_or(SIZE { cx: 16, cy: 10 }, |t| t.size);
        let k = sz.cx.max(1) as f32 / sz.cy.max(1) as f32;
        let w = (124.0 * k).clamp(130.0, 224.0);
        (w, w / k)
    }

    /// Opens (or re-opens) above `ax`, the screen x it should grow from.
    /// `bottom` is the screen y its lower edge rests on.
    pub fn show(&mut self, view: View, key: &str, ax: i32, edge: i32, down: bool, mon: RECT, s: f32, info: &mut Info, text: &mut Text) {
        let live = !self.hwnd.is_invalid();
        self.drop_thumbs();
        unsafe {
            if live && (self.open.x > 0.0 || self.open.t > 0.0) {
                // Out of the way first, or it would photograph itself.
                // Moved, not hidden: hiding would hand the keyboard to another window.
                let _ = SetWindowPos(self.hwnd, None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                let _ = DwmFlush();
            }
        }
        (self.s, self.view, self.key) = (s, view, key.into());
        if let View::Preview(w) = &self.view {
            for &(win, _) in w {
                let id = unsafe { DwmRegisterThumbnail(self.hwnd, HWND(win as _)) }.unwrap_or(0);
                let size = unsafe { DwmQueryThumbnailSourceSize(id) }.unwrap_or(SIZE { cx: 16, cy: 10 });
                self.thumbs.push(Thumb { id, win, size });
            }
        }
        let room = ((mon.right - mon.left) as f32 / s - 16.0, (if down { mon.bottom - edge } else { edge - mon.top }) as f32 / s - 12.0);
        let (w, h) = self.size(room);
        let (w, h) = (w.min(room.0) * s, h.min(room.1) * s);
        let m = (M * s).round();
        let (cw, ch) = ((w + 2.0 * m) as i32, (h + 2.0 * m) as i32);
        let lo = mon.left as f32 + 8.0 * s;
        let x = (ax as f32 - w / 2.0).min(mon.right as f32 - w - 8.0 * s).max(lo);
        self.pos = POINT { x: (x - m) as i32, y: if down { edge - m as i32 } else { edge - (h + m) as i32 } };
        self.seed = Rc4 { x: ax as f32 - self.pos.x as f32 - 24.0 * s, y: if down { m } else { m + h - 40.0 * s }, w: 48.0 * s, h: 40.0 * s };
        self.canvas = Canvas::new(cw, ch);
        let px = unsafe { photo(&mut self.canvas, self.pos) };
        let back = Backdrop::quick(cw, ch, &px, s);
        self.canvas.clear([0, 0, cw, ch]);
        let pane = Pane { x: m, y: m, w, h, r: 26.0 * s, tint: self.tint.map_or([17.0, 19.0, 27.0, 0.56], |[a, b, c]| [a * 0.42, b * 0.42, c * 0.42, 0.66]) };
        glass::draw(&mut self.canvas, &back, &[pane], 0.0, s, &Light { cursor: None, glow: 0.0, lid: None }, &mut Default::default());
        self.glass = self.canvas.px().to_vec();
        self.open = Spring { x: 0.0, v: 0.0, t: 1.0 };
        self.scroll = Spring::default();
        (self.cursor, self.pressed) = (None, Act::None);
        (self.sel, self.month, self.power) = (0, 0, false);
        self.query.clear();
        (self.pick, self.reveal) = (None, false);
        self.status.clear();
        self.paint(info, text);
        self.present();
        if live {
            unsafe {
                let quiet = matches!(self.view, View::Preview(_));
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                if !quiet {
                    let _ = SetForegroundWindow(self.hwnd);
                }
            }
        }
    }

    /// The glass on screen: its rectangle and corner radius.
    pub fn glass_at(&self) -> (RECT, f32) {
        let m = (M * self.s) as i32;
        let (x, y) = (self.pos.x, self.pos.y);
        (RECT { left: x + m, top: y + m, right: x + self.canvas.w - m, bottom: y + self.canvas.h - m }, 26.0 * self.s)
    }

    pub fn close(&mut self) {
        self.open.t = 0.0;
        self.key.clear();
        self.query.clear(); // may hold a Wi-Fi password
        self.cursor = None;
    }

    fn drop_thumbs(&mut self) {
        for t in self.thumbs.drain(..) {
            unsafe {
                let _ = DwmUnregisterThumbnail(t.id);
            }
        }
    }

    /// Advances animations; returns true while moving.
    pub fn step(&mut self, dt: f32, info: &mut Info, text: &mut Text) -> bool {
        if self.full.is_empty() {
            return false;
        }
        let k = if self.is_open() { (330.0, 30.0) } else { (620.0, 50.0) };
        let mut go = self.open.step(dt, k.0, k.1);
        if !self.is_open() && self.open.x < 0.03 {
            self.drop_thumbs();
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            // Give the memory back while closed.
            self.open = Spring::default();
            self.canvas = Canvas::new(1, 1);
            (self.glass, self.full) = (vec![], vec![]);
            info.icons.clear();
            info.shelf = None;
            info.pending.clear();
            info.notes = None;
            info.clips = None;
            crate::sys::tidy_memory();
            return false;
        }
        if self.scroll.step(dt, 420.0, 41.0) {
            self.dirty = true;
        }
        if self.dirty {
            self.dirty = false;
            self.paint(info, text);
            go = true;
        }
        if go {
            self.present();
        }
        go
    }

    pub fn wheel(&mut self, d: f32) {
        self.scroll.t = (self.scroll.t - d * 92.0 * self.s).clamp(0.0, self.max_scroll);
        self.scroll.v += 0.001; // wake the spring
    }

    pub fn hit(&self, x: f32, y: f32) -> Act {
        self.zones.iter().rev().find(|z| z.1.has(x, y)).map_or(Act::None, |z| z.0.clone())
    }

    /// Slider position 0..1 for a cursor x.
    pub fn along(&self, a: &Act, x: f32) -> Option<f32> {
        let r = self.zones.iter().find(|z| z.0 == *a)?.1;
        Some(((x - r.x - r.h / 2.0) / (r.w - r.h)).clamp(0.0, 1.0))
    }

    pub fn enter(&self) -> Act {
        self.results.get(self.sel).cloned().unwrap_or(Act::None)
    }

    pub fn typed(&mut self, c: char) {
        match c {
            '\u{8}' => {
                self.query.pop();
            }
            c if !c.is_control() && self.query.len() < 60 => self.query.push(c),
            _ => return,
        }
        if matches!(self.view, View::Start) {
            self.sel = 0;
            self.scroll = Spring::default();
        }
        self.dirty = true;
    }

    pub fn arrow(&mut self, d: i32) {
        let n = self.results.len().max(1) as i32;
        self.sel = (self.sel as i32 + d).clamp(0, n - 1) as usize;
        self.dirty = true;
    }

    // ---- painting --------------------------------------------------------

    fn paint(&mut self, info: &mut Info, text: &mut Text) {
        let (cw, ch, s) = (self.canvas.w, self.canvas.h, self.s);
        self.canvas.clip = [0, ch];
        self.canvas.px().copy_from_slice(&self.glass);
        self.zones.clear();
        self.results.clear();
        info.missing.clear();
        let m = (M * s).round();
        let r = Rc4 { x: m, y: m, w: cw as f32 - 2.0 * m, h: ch as f32 - 2.0 * m };
        let mut ui = Ui { c: &mut self.canvas, t: text, s, at: self.cursor, held: &self.pressed, zones: &mut self.zones };
        let mut places = vec![];
        match &self.view {
            View::Menu(v) => menu(&mut ui, info, r, v),
            View::Preview(w) => {
                let mut x = r.x + 10.0 * s;
                for (win, title) in w {
                    let src = self.thumbs.iter().find(|t| t.win == *win).map_or(SIZE { cx: 16, cy: 10 }, |t| t.size);
                    let k = src.cx.max(1) as f32 / src.cy.max(1) as f32;
                    let cell = (124.0 * k).clamp(130.0, 224.0) * s;
                    // Narrow or very wide windows are fitted inside the cell.
                    let (tw, th) = if cell / k > 124.0 * s { (124.0 * s * k, 124.0 * s) } else { (cell, cell / k) };
                    let z = Rc4 { x: x - 3.0 * s, y: r.y + 7.0 * s, w: cell + 6.0 * s, h: r.h - 14.0 * s };
                    ui.zone(z, 18.0, Act::Focus(*win));
                    let ty = r.y + 25.0 * s;
                    ui.text(x + 8.0 * s, ty, title, 12.0, 500, cell - 42.0 * s, 0.95);
                    let q = Rc4 { x: x + cell - 27.0 * s, y: ty - 13.0 * s, w: 26.0 * s, h: 26.0 * s };
                    ui.zone(q, 13.0, Act::CloseWin(*win));
                    ui.glyph(q.x + q.w / 2.0, ty, '\u{E8BB}', 10.0, WHITE.a(0.85));
                    let (tx, ty) = (x + (cell - tw) / 2.0, r.y + 43.0 * s + (124.0 * s - th) / 2.0);
                    places.push((*win, RECT { left: tx as i32, top: ty as i32, right: (tx + tw) as i32, bottom: (ty + th) as i32 }));
                    x += cell + 10.0 * s;
                }
            }
            View::Start => {
                self.max_scroll = start(&mut ui, info, r, &self.query, self.sel, self.scroll.x, self.power, &mut self.results);
            }
            View::Quick => quick(&mut ui, info, r),
            View::Networks => {
                let f = Form { pick: self.pick.as_deref(), busy: self.busy.as_deref(), status: &self.status, pass: &self.query, reveal: self.reveal };
                self.max_scroll = networks(&mut ui, info, r, &f, self.scroll.x);
            }
            View::Sound(_) => self.max_scroll = sound(&mut ui, info, r, self.key == "quick", &self.status, self.scroll.x),
            View::Tray(v) => {
                for (i, t) in v.iter().enumerate() {
                    let (x, y) = (r.x + (12.0 + (i % 4) as f32 * 84.0) * s, r.y + (12.0 + (i / 4) as f32 * 78.0) * s);
                    ui.zone(Rc4 { x: x + 2.0 * s, y: y + 1.0 * s, w: 80.0 * s, h: 75.0 * s }, 16.0, Act::Tray(t.key));
                    if let Some(m) = &t.img {
                        ui.c.image(m, x + 30.0 * s, y + 14.0 * s, 24.0 * s, 0.0, 1.0);
                    }
                    ui.centred(x + 42.0 * s, y + 56.0 * s, &t.tip, 11.0, 400, 72.0 * s, 0.85);
                }
            }
            View::Clips => self.max_scroll = clips(&mut ui, info, r, self.scroll.x),
            View::Timer => countdown(&mut ui, r),
            View::Settings => self.max_scroll = settings(&mut ui, info, r, self.tab, self.scroll.x),
            View::Calendar => self.max_scroll = calendar(&mut ui, info, r, self.month, self.scroll.x),
        }
        self.scroll.t = self.scroll.t.min(self.max_scroll);
        self.canvas.clip = [0, ch];
        for (win, rc) in places {
            if let Some(t) = self.thumbs.iter().find(|t| t.win == win && t.id != 0) {
                thumb(t.id, Some(rc), self.open.x);
            }
        }
        self.full = self.canvas.px().to_vec();
    }

    /// Unmasks the finished picture from the seed shape outwards and uploads it.
    fn present(&mut self) {
        let t = self.open.x.clamp(0.0, 1.0);
        let (cw, ch, s) = (self.canvas.w, self.canvas.h, self.s);
        if t < 0.999 {
            let m = (M * s).round();
            let a = self.seed;
            let r = Rc4 {
                x: lerp(a.x, m, t),
                y: lerp(a.y, m, t),
                w: lerp(a.w, cw as f32 - 2.0 * m, t),
                h: lerp(a.h, ch as f32 - 2.0 * m, t),
            };
            let rad = lerp(20.0, 26.0, t) * s;
            let halo = smooth(0.75, 1.0, t);
            let px = self.canvas.px();
            for y in 0..ch {
                let py = y as f32 + 0.5;
                let (o, n) = ((y * cw) as usize, cw as usize);
                let edge = (py - r.y).min(r.y + r.h - py);
                let (mut x0, mut x1) = (0.0, 0.0);
                if edge > 0.0 {
                    let q = (rad - edge).max(0.0);
                    let inset = rad - (rad * rad - q * q).max(0.0).sqrt();
                    (x0, x1) = (r.x + inset, r.x + r.w - inset);
                }
                for (x, (p, f)) in px[o..o + n].iter_mut().zip(&self.full[o..o + n]).enumerate() {
                    let fx = x as f32;
                    let cov = (fx + 1.0 - x0).min(x1 - fx).clamp(0.0, 1.0);
                    let k = cov.max(halo);
                    *p = if k >= 1.0 {
                        *f
                    } else if k <= 0.0 {
                        0
                    } else {
                        pack(unpack(*f).map(|v| v * k))
                    };
                }
            }
        } else {
            self.canvas.px().copy_from_slice(&self.full);
        }
        if self.hwnd.is_invalid() {
            return;
        }
        for th in &self.thumbs {
            thumb(th.id, None, smooth(0.35, 0.95, t));
        }
        let size = SIZE { cx: cw, cy: ch };
        let fade = (smooth(0.0, 0.45, t) * 255.0) as u8;
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: fade, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe {
            let _ = GdiFlush();
            let _ = UpdateLayeredWindow(self.hwnd, None, Some(&self.pos), Some(&size), Some(self.canvas.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    }
}

fn thumb(id: isize, to: Option<RECT>, a: f32) {
    let p = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_OPACITY | DWM_TNP_VISIBLE | if to.is_some() { DWM_TNP_RECTDESTINATION } else { 0 },
        rcDestination: to.unwrap_or_default(),
        opacity: (a.clamp(0.0, 1.0) * 255.0) as u8,
        fVisible: true.into(),
        ..Default::default()
    };
    unsafe {
        let _ = DwmUpdateThumbnailProperties(id, &p);
    }
}

/// What is on screen where the panel is about to appear.
unsafe fn photo(c: &mut Canvas, at: POINT) -> Vec<u32> {
    let dc = GetDC(None);
    let _ = BitBlt(c.dc, 0, 0, c.w, c.h, Some(dc), at.x, at.y, SRCCOPY);
    ReleaseDC(None, dc);
    let _ = GdiFlush();
    c.px().iter().map(|p| p | 0xff000000).collect()
}

fn entry_h(e: &Entry) -> f32 {
    match e {
        Entry::Head(_) => 28.0,
        Entry::Line => 9.0,
        Entry::Startup => 44.0,
        Entry::Item { .. } => 34.0,
    }
}

/// An on/off slider, by its right end and middle.
fn knob(ui: &mut Ui, right: f32, cy: f32, on: bool) {
    let s = ui.s;
    let (w, h) = (46.0 * s, 26.0 * s);
    let (x, y, d) = (right - w, cy - h / 2.0, h - 6.0 * s);
    ui.c.rrect(x, y, w, h, h / 2.0, if on { BLUE } else { WHITE.a(0.20) });
    ui.c.rrect(if on { x + w - d - 3.0 * s } else { x + 3.0 * s }, y + 3.0 * s, d, d, d / 2.0, WHITE);
}

fn menu(ui: &mut Ui, info: &mut Info, r: Rc4, v: &[Entry]) {
    let s = ui.s;
    let mut y = r.y + 8.0 * s;
    for e in v {
        let h = entry_h(e) * s;
        match e {
            Entry::Head(t) => {
                ui.text(r.x + 20.0 * s, y + h / 2.0 + 2.0 * s, t, 11.0, 600, r.w - 40.0 * s, 0.55);
            }
            Entry::Line => ui.c.rrect(r.x + 18.0 * s, y + 4.0 * s, r.w - 36.0 * s, 1.0, 0.0, WHITE.a(0.14)),
            Entry::Startup => {
                let z = Rc4 { x: r.x + 8.0 * s, y, w: r.w - 16.0 * s, h };
                ui.zone(z, 14.0, Act::ToggleAuto);
                ui.glyph(z.x + 21.0 * s, y + h / 2.0, '\u{E7E8}', 15.0, WHITE.a(0.9));
                ui.text(z.x + 42.0 * s, y + h / 2.0, "Start with Windows", 13.0, 400, z.w - 110.0 * s, 0.96);
                knob(ui, z.x + z.w - 10.0 * s, y + h / 2.0, info.general[2]);
            }
            Entry::Item { label, icon, act, on } => {
                let z = Rc4 { x: r.x + 8.0 * s, y, w: r.w - 16.0 * s, h };
                ui.zone(z, 14.0, act.clone());
                let cx = z.x + 21.0 * s;
                match icon {
                    Icon::Glyph(g) => ui.glyph(cx, y + h / 2.0, *g, 15.0, WHITE.a(0.9)),
                    Icon::File(k) => image(ui, info, k, cx - 9.0 * s, y + h / 2.0 - 9.0 * s, 18.0 * s),
                }
                ui.text(z.x + 42.0 * s, y + h / 2.0, label, 13.0, if *on { 600 } else { 400 }, z.w - 74.0 * s, 0.96);
                if *on {
                    ui.glyph(z.x + z.w - 18.0 * s, y + h / 2.0, '\u{E73E}', 13.0, BLUE);
                }
            }
        }
        y += h;
    }
}

/// Returns how far the list can scroll.
#[allow(clippy::too_many_arguments)]
fn start(ui: &mut Ui, info: &mut Info, r: Rc4, query: &str, sel: usize, scroll: f32, power: bool, results: &mut Vec<Act>) -> f32 {
    let s = ui.s;
    // Search field
    let f = Rc4 { x: r.x + 22.0 * s, y: r.y + 20.0 * s, w: r.w - 44.0 * s, h: 42.0 * s };
    ui.c.rrect(f.x, f.y, f.w, f.h, f.h / 2.0, Color(0.0, 0.0, 0.0, 0.26));
    ui.c.rrect(f.x + 1.0, f.y + f.h - 1.0, f.w - 2.0, 1.0, 0.0, WHITE.a(0.06));
    let cy = f.y + f.h / 2.0;
    ui.glyph(f.x + 22.0 * s, cy, '\u{E721}', 15.0, WHITE.a(0.8));
    let hint = if query.is_empty() { "Search apps and files" } else { query };
    let w = ui.text(f.x + 42.0 * s, cy, hint, 14.0, 400, f.w - 70.0 * s, if query.is_empty() { 0.5 } else { 1.0 });
    let caret = f.x + 41.0 * s + if query.is_empty() { 0.0 } else { w + 2.0 * s };
    ui.c.rrect(caret, cy - 9.0 * s, 1.5 * s, 18.0 * s, s, BLUE);

    // Footer
    let fy = r.y + r.h - 34.0 * s;
    let user = std::env::var("USERNAME").unwrap_or_default();
    ui.glyph(r.x + 40.0 * s, fy, '\u{E77B}', 16.0, WHITE.a(0.9));
    ui.text(r.x + 58.0 * s, fy, &user, 13.0, 500, 160.0 * s, 0.9);
    let mut bx = r.x + r.w - 22.0 * s;
    let mut btn = |ui: &mut Ui, g: char, label: &str, act: Act| {
        let w = if label.is_empty() { 38.0 * s } else { ui.t.get(label, 12.0 * s, 500, 200.0 * s).w as f32 + 44.0 * s };
        bx -= w;
        ui.zone(Rc4 { x: bx, y: fy - 19.0 * s, w, h: 38.0 * s }, 19.0, act);
        ui.glyph(bx + 19.0 * s, fy, g, 16.0, WHITE.a(0.95));
        if !label.is_empty() {
            ui.text(bx + 34.0 * s, fy, label, 12.0, 500, 200.0 * s, 0.95);
        }
        bx -= 4.0 * s;
    };
    if power {
        btn(ui, '\u{E711}', "", Act::Power);
        btn(ui, '\u{E7E8}', "Shut down", Act::Shutdown);
        btn(ui, '\u{E777}', "Restart", Act::Restart);
        btn(ui, '\u{E708}', "Sleep", Act::Sleep);
        btn(ui, '\u{E72E}', "Lock", Act::Lock);
    } else {
        btn(ui, '\u{E7E8}', "", Act::Power);
        btn(ui, '\u{E713}', "", Act::Run("ms-settings:".into()));
        btn(ui, '\u{EC50}', "", Act::Run("explorer.exe".into()));
    }
    ui.c.rrect(r.x + 22.0 * s, fy - 27.0 * s, r.w - 44.0 * s, 1.0, 0.0, WHITE.a(0.10));

    // The scrolling part
    let (top, bottom) = (f.y + f.h + 12.0 * s, fy - 28.0 * s);
    ui.c.clip = [top as i32, bottom as i32];
    let mut y = top - scroll;
    let q = query.trim().to_lowercase();
    if !q.is_empty() {
        let mut hits: Vec<App> = info.apps.iter().filter(|a| a.name.to_lowercase().contains(&q)).cloned().collect();
        hits.sort_by_key(|a| !a.name.to_lowercase().starts_with(&q));
        hits.truncate(8);
        let find = format!("search-ms:query={}", query.trim().replace('&', " "));
        hits.push(App { name: format!("Search files for “{}”", query.trim()), target: find });
        for (i, a) in hits.iter().enumerate() {
            let z = Rc4 { x: f.x, y, w: f.w, h: 48.0 * s };
            if i == sel {
                ui.c.rrect(z.x, z.y, z.w, z.h, 16.0 * s, WHITE.a(0.12));
            }
            ui.zone(z, 16.0, Act::Run(a.target.clone()));
            if a.target.starts_with("search-ms") {
                ui.glyph(z.x + 28.0 * s, y + 24.0 * s, '\u{E721}', 18.0, WHITE.a(0.8));
            } else {
                image(ui, info, &a.target, z.x + 13.0 * s, y + 9.0 * s, 30.0 * s);
            }
            ui.text(z.x + 58.0 * s, y + 24.0 * s, &a.name, 14.0, 500, z.w - 80.0 * s, 1.0);
            results.push(Act::Run(a.target.clone()));
            y += 50.0 * s;
        }
        return 0.0;
    }
    // Pins may be ids or shortcut paths; show the installed app's name if known.
    let pins: Vec<App> = info
        .start
        .iter()
        .map(|t| {
            let stem = t.rsplit('\\').next().unwrap_or(t).trim_end_matches(".lnk").to_string();
            let known = info.apps.iter().find(|a| a.target.eq_ignore_ascii_case(t) || a.name == stem);
            known.cloned().unwrap_or(App { name: stem, target: t.clone() })
        })
        .collect();
    let all = info.apps.clone();
    for (head, list) in [("Pinned", pins), ("All apps", all)] {
        if list.is_empty() {
            continue;
        }
        ui.text(f.x + 6.0 * s, y + 14.0 * s, head, 13.0, 600, 200.0 * s, 0.95);
        if head == "Pinned" {
            let t = "Right-click an app to pin or unpin it";
            let w = ui.t.get(t, 11.0 * s, 400, 300.0 * s).w as f32;
            ui.text(f.x + f.w - w - 6.0 * s, y + 14.0 * s, t, 11.0, 400, 300.0 * s, 0.45);
        }
        y += 32.0 * s;
        let (cw, h) = (f.w / 6.0, 94.0 * s);
        for (i, a) in list.iter().enumerate() {
            let (x, yy) = (f.x + (i % 6) as f32 * cw, y + (i / 6) as f32 * h);
            if yy + h < top || yy > bottom {
                continue;
            }
            ui.zone(Rc4 { x: x + 2.0 * s, y: yy, w: cw - 4.0 * s, h: h - 4.0 * s }, 18.0, Act::Run(a.target.clone()));
            image(ui, info, &a.target, x + cw / 2.0 - 19.0 * s, yy + 12.0 * s, 38.0 * s);
            ui.centred(x + cw / 2.0, yy + 67.0 * s, &a.name, 11.5, 400, cw - 16.0 * s, 0.95);
        }
        y += list.len().div_ceil(6) as f32 * h + 10.0 * s;
    }
    (y + scroll - bottom).max(0.0)
}

fn quick(ui: &mut Ui, info: &mut Info, r: Rc4) {
    let s = ui.s;
    let on_off = |v: Option<bool>| match v {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Not available",
    };
    let wifi = if info.wifi == Some(true) && !info.net.is_empty() { info.net.clone() } else { on_off(info.wifi).into() };
    let tiles = [
        ('\u{E701}', "Wi-Fi", wifi, info.wifi == Some(true), Act::Wifi),
        ('\u{E702}', "Bluetooth", on_off(info.bluetooth).into(), info.bluetooth == Some(true), Act::Bluetooth),
        ('\u{E708}', "Dark mode", on_off(Some(info.dark)).into(), info.dark, Act::Dark),
        ('\u{F08C}', "Night light", "Settings".into(), false, Act::Run("ms-settings:nightlight".into())),
        ('\u{E8C6}', "Snip", "Screenshot".into(), false, Act::Run("ms-screenclip:".into())),
        ('\u{EBC6}', "Project", "Second screen".into(), false, Act::Key('P')),
    ];
    let (gap, w, h) = (10.0 * s, (r.w - 42.0 * s) / 2.0, 58.0 * s);
    for (i, (g, name, sub, on, act)) in tiles.into_iter().enumerate() {
        let (x, y) = (r.x + 16.0 * s + (i % 2) as f32 * (w + gap), r.y + 16.0 * s + (i / 2) as f32 * (h + gap));
        ui.c.rrect(x, y, w, h, h / 2.0, WHITE.a(0.10));
        ui.zone(Rc4 { x, y, w, h }, 29.0, act);
        ui.c.rrect(x + 9.0 * s, y + 9.0 * s, 40.0 * s, 40.0 * s, 20.0 * s, if on { BLUE } else { WHITE.a(0.14) });
        ui.glyph(x + 29.0 * s, y + h / 2.0, g, 17.0, WHITE);
        ui.text(x + 58.0 * s, y + 21.0 * s, name, 13.0, 600, w - 70.0 * s, 1.0);
        ui.text(x + 58.0 * s, y + 38.0 * s, &sub, 11.0, 400, w - 70.0 * s, 0.62);
    }
    let mut y = r.y + 226.0 * s;
    let row = |y: f32| Rc4 { x: r.x + 16.0 * s, y, w: r.w - 72.0 * s, h: 38.0 * s };
    let g = if info.muted { '\u{E74F}' } else { '\u{E995}' };
    ui.slider(row(y), g, if info.muted { 0.0 } else { info.vol }, Act::Volume);
    let q = row(y);
    ui.zones.push((Act::Mute, Rc4 { w: q.h, ..q }));
    y += 50.0 * s;
    if let Some(b) = info.bright {
        ui.slider(row(y), '\u{E706}', b, Act::Bright);
    } else {
        ui.text(r.x + 24.0 * s, y + 19.0 * s, "This monitor has no brightness control", 12.0, 400, r.w - 48.0 * s, 0.45);
    }
    let fy = r.y + r.h - 32.0 * s;
    ui.c.rrect(r.x + 18.0 * s, fy - 26.0 * s, r.w - 36.0 * s, 1.0, 0.0, WHITE.a(0.10));
    let mut x = r.x + 12.0 * s;
    for (g, t, uri) in [('\u{E701}', "Networks", ""), ('\u{E7F5}', "Sound", "sound"), ('\u{E713}', "Settings", "ms-settings:")] {
        let w = ui.t.get(t, 12.0 * s, 500, 200.0 * s).w as f32 + 46.0 * s;
        ui.zone(Rc4 { x, y: fy - 17.0 * s, w, h: 34.0 * s }, 17.0, match uri {
            "" => Act::Networks,
            "sound" => Act::Sound,
            _ => Act::Run(uri.into()),
        });
        ui.glyph(x + 20.0 * s, fy, g, 14.0, WHITE.a(0.9));
        ui.text(x + 34.0 * s, fy, t, 12.0, 500, 200.0 * s, 0.9);
        x += w + 2.0 * s;
    }
    if let Some(b) = info.battery {
        let t = format!("{}%{}", b.percent, if b.plugged { " ⚡" } else { "" });
        ui.text(r.x + r.w - 62.0 * s, fy, &t, 12.0, 500, 60.0 * s, 0.8);
    }
}

/// Windows' clipboard history. Returns the scroll range.
fn clips(ui: &mut Ui, info: &Info, r: Rc4, scroll: f32) -> f32 {
    let s = ui.s;
    ui.text(r.x + 24.0 * s, r.y + 32.0 * s, "Clipboard", 15.0, 600, 160.0 * s, 1.0);
    let mid = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let Some(list) = &info.clips else {
        if info.clips_loaded {
            ui.centred(mid.0, mid.1 - 14.0 * s, if info.clips_off { "Clipboard history is off in Windows" } else { "Windows didn't share the history. Try again." }, 13.0, 400, r.w, 0.65);
            let z = Rc4 { x: mid.0 - 90.0 * s, y: mid.1 + 2.0 * s, w: 180.0 * s, h: 32.0 * s };
            ui.zone(z, 16.0, Act::Run("ms-settings:clipboard".into()));
            ui.centred(mid.0, mid.1 + 18.0 * s, "Open settings", 12.0, 600, z.w, 0.95);
        }
        return 0.0;
    };
    if list.is_empty() {
        ui.centred(mid.0, mid.1, "Things you copy show up here", 13.0, 400, r.w, 0.5);
        return 0.0;
    }
    let z = Rc4 { x: r.x + r.w - 92.0 * s, y: r.y + 16.0 * s, w: 76.0 * s, h: 32.0 * s };
    ui.zone(z, 16.0, Act::ClearClips);
    ui.centred(z.x + z.w / 2.0, r.y + 32.0 * s, "Clear all", 12.0, 500, z.w, 0.85);
    let (top, bottom) = (r.y + 56.0 * s, r.y + r.h - 12.0 * s);
    ui.c.clip = [top as i32, bottom as i32];
    let mut y = top - scroll;
    for c in list {
        let z = Rc4 { x: r.x + 12.0 * s, y, w: r.w - 24.0 * s, h: 46.0 * s };
        ui.c.rrect(z.x, z.y, z.w, z.h, 16.0 * s, WHITE.a(0.07));
        ui.zone(z, 16.0, Act::Clip(c.id.clone()));
        let cy = y + z.h / 2.0;
        let mut x = z.x + 16.0 * s;
        if let Some(m) = &c.img {
            ui.c.image(m, z.x + 7.0 * s, y + 7.0 * s, 32.0 * s, 9.0 * s, 1.0);
            x += 34.0 * s;
        }
        ui.text(x, cy, &c.text, 12.5, 400, z.x + z.w - 44.0 * s - x, 0.95);
        let q = Rc4 { x: z.x + z.w - 36.0 * s, y: cy - 14.0 * s, w: 28.0 * s, h: 28.0 * s };
        ui.zone(q, 14.0, Act::DropClip(c.id.clone()));
        ui.glyph(q.x + q.w / 2.0, cy, '\u{E8BB}', 9.0, WHITE.a(0.6));
        y += 52.0 * s;
    }
    (y + scroll - bottom).max(0.0)
}

fn countdown(ui: &mut Ui, r: Rc4) {
    let s = ui.s;
    let (cx, cy) = (r.x + r.w / 2.0, r.y + 92.0 * s);
    let now = timer::state();
    let (left, share, paused) = now.unwrap_or_default();
    let orange = Color(1.0, 0.62, 0.16, 1.0);
    ui.c.ring(cx, cy, 62.0 * s, 6.0 * s, 1.0, WHITE.a(0.12));
    if now.is_some() {
        ui.c.ring(cx, cy, 62.0 * s, 6.0 * s, if left == 0 { 1.0 } else { share }, if left == 0 { orange } else { BLUE });
    }
    let label = match now {
        None => "Timer".into(),
        Some((0, ..)) => "Time's up".into(),
        _ => timer::text(left),
    };
    ui.centred(cx, cy, &label, if left > 0 { 27.0 } else { 17.0 }, 600, 110.0 * s, if paused { 0.55 } else { 1.0 });
    let mut row = |y: f32, set: &[(&str, i32)]| {
        let w = (r.w - 32.0 * s) / set.len() as f32;
        for (i, (t, n)) in set.iter().enumerate() {
            let z = Rc4 { x: r.x + 16.0 * s + w * i as f32 + 3.0 * s, y, w: w - 6.0 * s, h: 38.0 * s };
            ui.c.rrect(z.x, z.y, z.w, z.h, 19.0 * s, WHITE.a(0.10));
            ui.zone(z, 19.0, Act::Timer(*n));
            ui.centred(z.x + z.w / 2.0, y + 19.0 * s, t, 12.5, 500, z.w, 1.0);
        }
    };
    if now.is_some() {
        row(r.y + 188.0 * s, &[(if paused { "Resume" } else { "Pause" }, 0), ("+1 min", -1), ("Stop", -2)]);
        row(r.y + 238.0 * s, &[("5 min", 5), ("15 min", 15), ("25 min", 25)]);
    } else {
        row(r.y + 188.0 * s, &[("1 min", 1), ("5 min", 5), ("10 min", 10)]);
        row(r.y + 238.0 * s, &[("15 min", 15), ("25 min", 25), ("45 min", 45)]);
    }
}

struct Form<'a> {
    pick: Option<&'a str>,
    busy: Option<&'a str>,
    status: &'a str,
    pass: &'a str,
    reveal: bool,
}

/// Back button, title, and the way to the matching Windows Settings page.
/// `back`: whether it was reached from Quick Settings, and can go back there.
fn header(ui: &mut Ui, r: Rc4, back: bool, title: &str, more: &str, uri: &str) {
    let s = ui.s;
    let hy = r.y + 32.0 * s;
    if back {
        ui.zone(Rc4 { x: r.x + 12.0 * s, y: hy - 17.0 * s, w: 34.0 * s, h: 34.0 * s }, 17.0, Act::Back);
        ui.glyph(r.x + 29.0 * s, hy, '\u{E72B}', 13.0, WHITE);
    }
    ui.text(r.x + if back { 54.0 } else { 24.0 } * s, hy, title, 15.0, 600, 160.0 * s, 1.0);
    let z = Rc4 { x: r.x + r.w - 122.0 * s, y: hy - 16.0 * s, w: 106.0 * s, h: 32.0 * s };
    ui.zone(z, 16.0, Act::Run(uri.into()));
    ui.centred(z.x + z.w / 2.0, hy, more, 12.0, 500, z.w, 0.85);
}

/// Sound outputs and microphones to pick from. Returns the scroll range.
fn sound(ui: &mut Ui, info: &mut Info, r: Rc4, back: bool, status: &str, scroll: f32) -> f32 {
    let s = ui.s;
    header(ui, r, back, "Sound", "Sound settings", "ms-settings:sound");
    let m = Rc4 { x: r.x + 16.0 * s, y: r.y + 58.0 * s, w: r.w - 32.0 * s, h: 40.0 * s };
    ui.c.rrect(m.x, m.y, m.w, m.h, m.h / 2.0, if info.muted { BLUE } else { WHITE.a(0.10) });
    ui.zone(m, 20.0, Act::Mute);
    ui.glyph(m.x + 22.0 * s, m.y + m.h / 2.0, if info.muted { '\u{E74F}' } else { '\u{E995}' }, 15.0, WHITE);
    ui.text(m.x + 44.0 * s, m.y + m.h / 2.0, if info.muted { "Unmute" } else { "Mute" }, 13.0, 600, m.w - 60.0 * s, 1.0);
    let (top, bottom) = (r.y + 106.0 * s, r.y + r.h - 12.0 * s);
    ui.c.clip = [top as i32, bottom as i32];
    let mut y = top - scroll;
    for (title, list, none, g) in [
        ("Output", &info.outs, "No speakers or headphones found", '\u{E7F5}'),
        ("Microphone", &info.mics, "No microphone found", '\u{E720}'),
    ] {
        let label = if title == "Output" && !status.is_empty() { status } else { title };
        ui.text(r.x + 24.0 * s, y + 18.0 * s, label, 12.0, 600, r.w - 48.0 * s, 0.6);
        y += 34.0 * s;
        if list.is_empty() {
            ui.text(r.x + 24.0 * s, y + 22.0 * s, none, 13.0, 400, r.w - 48.0 * s, 0.45);
            y += 48.0 * s;
        }
        for d in list {
            let z = Rc4 { x: r.x + 12.0 * s, y, w: r.w - 24.0 * s, h: 46.0 * s };
            if d.current {
                ui.c.rrect(z.x, z.y, z.w, z.h, 18.0 * s, WHITE.a(0.12));
            }
            ui.zone(z, 18.0, if d.current { Act::None } else { Act::Device(d.id.clone()) });
            let cy = y + z.h / 2.0;
            ui.glyph(z.x + 24.0 * s, cy, g, 16.0, if d.current { BLUE } else { WHITE.a(0.85) });
            let w = z.w - 90.0 * s;
            if d.maker.is_empty() {
                ui.text(z.x + 48.0 * s, cy, &d.name, 13.0, 600, w, 1.0);
            } else {
                ui.text(z.x + 48.0 * s, cy - 8.0 * s, &d.name, 13.0, 600, w, 1.0);
                ui.text(z.x + 48.0 * s, cy + 9.0 * s, &d.maker, 11.0, 400, w, 0.6);
            }
            if d.current {
                ui.glyph(z.x + z.w - 22.0 * s, cy, '\u{E73E}', 13.0, BLUE);
            }
            y += 48.0 * s;
        }
        y += 4.0 * s;
    }
    ui.text(r.x + 24.0 * s, y + 18.0 * s, "Volume per app", 12.0, 600, r.w - 48.0 * s, 0.6);
    y += 34.0 * s;
    if info.mixer.is_empty() {
        ui.text(r.x + 24.0 * s, y + 14.0 * s, "Apps show up here while they play sound", 12.0, 400, r.w - 48.0 * s, 0.45);
    }
    for (exe, name, v) in info.mixer.clone() {
        image(ui, info, &exe, r.x + 24.0 * s, y + 11.0 * s, 24.0 * s);
        ui.text(r.x + 60.0 * s, y + 23.0 * s, &name, 12.5, 500, 96.0 * s, 0.95);
        ui.slider(Rc4 { x: r.x + 164.0 * s, y: y + 8.0 * s, w: r.w - 220.0 * s, h: 30.0 * s }, '\u{E995}', v, Act::AppVol(exe));
        y += 48.0 * s;
    }
    (y + scroll - bottom).max(0.0)
}

enum Row {
    Head(&'static str),
    Switch(&'static str, &'static str, Act, bool),
    Pick(&'static str, &'static str, Opt, &'static [&'static str]),
    Colours(&'static str),
    Slider(&'static str, &'static str, char, f32, Act),
    Button(&'static str, char, Act),
    /// How updating is getting on, and the button for it.
    Update,
}

/// The rows of one settings page.
fn page(tab: u8, info: &Info) -> Vec<Row> {
    use Row::*;
    let o = &info.opts;
    let sw = |t, sub, k: Opt| Switch(t, sub, Act::Set(k, !o.on(k) as u8), o.on(k));
    match tab {
        0 => vec![
            Pick("Bar size", "", Opt::Size, &["Small", "Normal", "Large"]),
            Pick("Screen edge", "", Opt::Edge, &["Bottom", "Top"]),
            Pick("Position", "Apart: buttons in corner", Opt::Align, &["Left", "Centre", "Right", "Apart"]),
            Pick("Glass", "How much shows through", Opt::Glass, &["Clear", "Normal", "Frosted", "Solid"]),
            Colours("Colour"),
            Pick("Corners", "", Opt::Corners, &["Soft", "Normal", "Round"]),
            Slider("Glow on click", if info.hdr == Some(true) { "HDR intensity, 0 is off" } else { "Intensity, 0 is off" }, '\u{E706}', o.get(Opt::Glow) as f32 / 100.0, Act::GlowLevel),
            Pick("Icon lift on hover", "", Opt::Hover, &["Off", "Gentle", "Full"]),
            sw("Hide the bar automatically", "Touch the screen edge to bring it back", Opt::AutoHide),
        ],
        1 => vec![
            sw("Combine windows of the same app", "Off gives every window its own icon", Opt::Combine),
            sw("Show names next to icons", "", Opt::Labels),
            sw("Live previews on hover", "", Opt::Previews),
            Pick("Clicking an app with several windows", "", Opt::Multi, &["Next window", "Show all"]),
            Pick("Windows shown on each display", "", Opt::Which, &["As in Windows", "All", "Its own"]),
            sw("Scroll on an app to change its volume", "Only while it plays sound", Opt::AppScroll),
            sw("Bounce when an app needs attention", "", Opt::Flash),
            sw("End task in the right-click menu", "Force-closes an app that is stuck", Opt::EndTask),
        ],
        2 => vec![
            Head("Buttons"),
            sw("Search", "", Opt::Search),
            sw("Task view", "", Opt::TaskView),
            sw("Widgets", "", Opt::Widgets),
            sw("Clipboard history", "", Opt::Clip),
            sw("Timer", "", Opt::Timer),
            sw("Volume slider", "", Opt::Volume),
            sw("System tray icons", "", Opt::Tray),
            sw("Network speed", "Live download and upload", Opt::Speed),
            sw("Quick settings", "", Opt::Net),
            sw("Battery", "Only on PCs that have one", Opt::Battery),
            sw("HDR", "Only on displays that support it", Opt::Hdr),
            sw("Keep awake", "One click stops your PC from sleeping", Opt::Awake),
            sw("Rest this screen", "Turns one display black until you move there", Opt::Rest),
            sw("Task Manager", "", Opt::Task),
            sw("LiquidBar menu", "When hidden, right-click the bar instead", Opt::Gear),
            sw("Show desktop", "", Opt::Desktop),
            sw("Now playing", "", Opt::Island),
            sw("Now playing: any app with sound", "Also those that don't tell Windows what they play", Opt::AnySound),
            sw("Mic, camera and location alerts", "A glowing icon while an app uses them", Opt::Alerts),
            Head("Clock"),
            sw("Clock", "", Opt::Clock),
            sw("Seconds", "", Opt::Seconds),
            sw("Date", "", Opt::Date),
        ],
        3 => vec![
            Pick("Protect", "Which screen is an OLED", Opt::Care, &["Off", "Main display", "All displays"]),
            sw("Shift the bar", "Moves it a few pixels, too slowly to notice", Opt::Drift),
            sw("Dim when not in use", "Fades 20 seconds after you leave the bar", Opt::Dim),
            Pick("Slide away when you're away from the PC", "", Opt::IdleHide, &["Never", "1 min", "5 min", "10 min"]),
            Head("Black screen"),
            sw("Rest button on the bar", "Turns one display black until you move there", Opt::Rest),
            Button("Rest this screen now", '\u{E708}', Act::Rest),
        ],
        _ => vec![
            Switch("Start with Windows", "Off: Windows starts with its own taskbar", Act::ToggleAuto, info.general[2]),
            Pick("Windows key in full-screen games", "", Opt::GameKey, &["Do nothing", "Bar", "Bar + Start"]),
            sw("Scroll on the bar to change volume", "", Opt::Scroll),
            Switch("Replace the Windows taskbar", "", Act::ToggleReplace, info.general[0]),
            Switch("Show on all displays", "", Act::ToggleAll, info.general[1]),
            Head("Updates"),
            Update,
            sw("Update automatically", "Checks daily, and restarts LiquidBar while you're away", Opt::AutoUpdate),
            Head("LiquidBar"),
            Button("Reset look and buttons to defaults", '\u{E72C}', Act::Defaults),
            Button("Windows taskbar settings", '\u{E713}', Act::Run("ms-settings:taskbar".into())),
            Button("Quit LiquidBar", '\u{E711}', Act::Quit),
        ],
    }
}

/// LiquidBar's own settings. Returns the scroll range.
fn settings(ui: &mut Ui, info: &Info, r: Rc4, tab: u8, scroll: f32) -> f32 {
    let s = ui.s;
    ui.text(r.x + 24.0 * s, r.y + 32.0 * s, "LiquidBar settings", 16.0, 600, 300.0 * s, 1.0);
    let (x, w) = (r.x + 16.0 * s, r.w - 32.0 * s);
    segments(ui, Rc4 { x, y: r.y + 58.0 * s, w, h: 36.0 * s }, &["Look", "Apps", "Buttons", "OLED", "Behaviour"], tab as usize, &|i| Act::Tab(i as u8));
    let (top, bottom) = (r.y + 104.0 * s, r.y + r.h - 12.0 * s);
    ui.c.clip = [top as i32, bottom as i32];
    let mut y = top - scroll;
    let label = |ui: &mut Ui, y: f32, t: &str, sub: &str, maxw: f32| {
        let cy = y + 26.0 * s;
        if sub.is_empty() {
            ui.text(x + 10.0 * s, cy, t, 13.0, 500, maxw, 1.0);
        } else {
            ui.text(x + 10.0 * s, cy - 8.0 * s, t, 13.0, 500, maxw, 1.0);
            ui.text(x + 10.0 * s, cy + 10.0 * s, sub, 11.0, 400, maxw, 0.55);
        }
    };
    for row in page(tab, info) {
        // Nothing to offer on a display without HDR.
        if info.hdr.is_none() && matches!(&row, Row::Switch(_, _, Act::Set(Opt::Hdr, _), _)) {
            continue;
        }
        match row {
            Row::Head(t) => {
                ui.text(x + 10.0 * s, y + 20.0 * s, t, 12.0, 600, w, 0.55);
                y += 36.0 * s;
            }
            Row::Switch(t, sub, act, on) => {
                ui.zone(Rc4 { x, y, w, h: 52.0 * s }, 16.0, act);
                label(ui, y, t, sub, w - 90.0 * s);
                knob(ui, x + w - 10.0 * s, y + 26.0 * s, on);
                y += 52.0 * s;
            }
            Row::Slider(t, sub, g, v, act) => {
                label(ui, y, t, sub, 170.0 * s);
                ui.slider(Rc4 { x: x + 184.0 * s, y: y + 10.0 * s, w: w - 234.0 * s, h: 32.0 * s }, g, v, act);
                y += 52.0 * s;
            }
            Row::Pick(t, sub, o, names) => {
                // Long questions get the choices on a line of their own.
                let long = t.len() > 26;
                label(ui, y, t, sub, if long { w } else { 170.0 * s });
                let q = if long { Rc4 { x: x + 8.0 * s, y: y + 44.0 * s, w: w - 16.0 * s, h: 34.0 * s } } else { Rc4 { x: x + 184.0 * s, y: y + 9.0 * s, w: w - 192.0 * s, h: 34.0 * s } };
                segments(ui, q, names, info.opts.get(o), &|i| Act::Set(o, i as u8));
                y += if long { 86.0 } else { 52.0 } * s;
            }
            Row::Colours(t) => {
                label(ui, y, t, "Auto follows your wallpaper", 170.0 * s);
                let step = (w - 192.0 * s) / TINTS.len() as f32;
                for (i, c) in TINTS.iter().enumerate() {
                    let (cx, cy) = (x + 184.0 * s + step * (i as f32 + 0.5), y + 26.0 * s);
                    let d = 24.0 * s;
                    if info.opts.get(Opt::Tint) == i {
                        ui.c.ring(cx, cy, 15.0 * s, 2.0 * s, 1.0, WHITE);
                    }
                    let [a, b, e] = c.unwrap_or([90.0, 96.0, 110.0]);
                    ui.c.rrect(cx - d / 2.0, cy - d / 2.0, d, d, d / 2.0, Color((a / 170.0).min(1.0), (b / 170.0).min(1.0), (e / 170.0).min(1.0), 1.0));
                    if c.is_none() {
                        ui.centred(cx, cy, "A", 11.0, 700, d, 1.0);
                    }
                    ui.zone(Rc4 { x: cx - step / 2.0, y: cy - 17.0 * s, w: step, h: 34.0 * s }, 17.0, Act::Set(Opt::Tint, i as u8));
                }
                y += 52.0 * s;
            }
            Row::Update => {
                let (t, sub, click) = crate::update::row();
                if click {
                    ui.zone(Rc4 { x, y, w, h: 52.0 * s }, 16.0, Act::Update);
                }
                label(ui, y, &t, &sub, w - 60.0 * s);
                ui.glyph(x + w - 30.0 * s, y + 26.0 * s, '\u{E896}', 15.0, WHITE.a(if click { 0.9 } else { 0.4 }));
                y += 52.0 * s;
            }
            Row::Button(t, g, act) => {
                ui.zone(Rc4 { x, y, w, h: 44.0 * s }, 16.0, act);
                ui.glyph(x + 22.0 * s, y + 22.0 * s, g, 15.0, WHITE.a(0.9));
                ui.text(x + 44.0 * s, y + 22.0 * s, t, 13.0, 500, w - 60.0 * s, 1.0);
                y += 46.0 * s;
            }
        }
    }
    (y + scroll - bottom).max(0.0)
}

/// A row of choices with one lit.
fn segments(ui: &mut Ui, r: Rc4, names: &[&str], at: usize, act: &dyn Fn(usize) -> Act) {
    let s = ui.s;
    ui.c.rrect(r.x, r.y, r.w, r.h, r.h / 2.0, WHITE.a(0.10));
    let w = r.w / names.len() as f32;
    for (i, n) in names.iter().enumerate() {
        let q = Rc4 { x: r.x + w * i as f32 + 3.0 * s, y: r.y + 3.0 * s, w: w - 6.0 * s, h: r.h - 6.0 * s };
        if i == at {
            ui.c.rrect(q.x, q.y, q.w, q.h, q.h / 2.0, WHITE.a(0.26));
        }
        ui.zone(q, q.h / 2.0 / s, act(i));
        ui.centred(q.x + q.w / 2.0, q.y + q.h / 2.0, n, 12.0, if i == at { 600 } else { 400 }, q.w, if i == at { 1.0 } else { 0.8 });
    }
}

/// Nearby Wi-Fi networks. Returns the scroll range.
fn networks(ui: &mut Ui, info: &mut Info, r: Rc4, f: &Form, scroll: f32) -> f32 {
    let s = ui.s;
    header(ui, r, true, "Wi-Fi", "Wi-Fi settings", "ms-settings:network-wifi");

    let (top, bottom) = (r.y + 58.0 * s, r.y + r.h - 14.0 * s);
    let mid = (top + bottom) / 2.0;
    let Some(nets) = &info.nets else {
        if info.nets_loaded {
            ui.centred(r.x + r.w / 2.0, mid - 14.0 * s, "Windows needs location access to list networks", 12.0, 400, r.w - 40.0 * s, 0.65);
            let z = Rc4 { x: r.x + r.w / 2.0 - 90.0 * s, y: mid + 2.0 * s, w: 180.0 * s, h: 32.0 * s };
            ui.zone(z, 16.0, Act::Run("ms-settings:privacy-location".into()));
            ui.centred(r.x + r.w / 2.0, mid + 18.0 * s, "Open location settings", 12.0, 600, z.w, 0.95);
        } else {
            ui.centred(r.x + r.w / 2.0, mid, "Looking for networks…", 13.0, 400, r.w, 0.5);
        }
        return 0.0;
    };
    if nets.is_empty() {
        ui.centred(r.x + r.w / 2.0, mid, "No networks found", 13.0, 400, r.w, 0.5);
    }
    ui.c.clip = [top as i32, bottom as i32];
    let mut y = top - scroll;
    for n in nets {
        let open = f.pick == Some(n.ssid.as_str());
        let busy = f.busy == Some(n.ssid.as_str());
        let ask = open && !n.known() && n.secure && n.simple() && !n.connected;
        let h = (50.0 + if open { 46.0 } else { 0.0 } + if ask { 46.0 } else { 0.0 } + if open && !f.status.is_empty() { 22.0 } else { 0.0 }) * s;
        let z = Rc4 { x: r.x + 12.0 * s, y, w: r.w - 24.0 * s, h };
        if open {
            ui.c.rrect(z.x, z.y, z.w, z.h, 18.0 * s, WHITE.a(0.10));
        }
        ui.zone(Rc4 { h: 50.0 * s, ..z }, 18.0, Act::Pick(n.ssid.clone()));
        let cy = y + 25.0 * s;
        let g = ['\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'][n.bars as usize];
        ui.glyph(z.x + 24.0 * s, cy, g, 17.0, if n.connected { BLUE } else { WHITE.a(0.9) });
        let sub = if busy {
            "Connecting…"
        } else if n.connected {
            "Connected"
        } else if n.known() {
            "Saved"
        } else if n.secure {
            "Secured"
        } else {
            "Open"
        };
        ui.text(z.x + 48.0 * s, cy - 8.0 * s, &n.ssid, 13.0, 600, z.w - 86.0 * s, 1.0);
        ui.text(z.x + 48.0 * s, cy + 9.0 * s, sub, 11.0, 400, z.w - 86.0 * s, 0.6);
        if n.secure {
            ui.glyph(z.x + z.w - 22.0 * s, cy, '\u{E72E}', 12.0, WHITE.a(0.55));
        }
        let mut yy = y + 50.0 * s;
        if ask {
            let q = Rc4 { x: z.x + 12.0 * s, y: yy, w: z.w - 24.0 * s, h: 38.0 * s };
            ui.c.rrect(q.x, q.y, q.w, q.h, q.h / 2.0, Color(0.0, 0.0, 0.0, 0.30));
            let qc = q.y + q.h / 2.0;
            let show = if f.reveal { f.pass.to_string() } else { "•".repeat(f.pass.chars().count()) };
            let empty = show.is_empty();
            let w = ui.text(q.x + 16.0 * s, qc, if empty { "Password" } else { &show }, 13.0, 400, q.w - 64.0 * s, if empty { 0.45 } else { 1.0 });
            ui.c.rrect(q.x + 15.0 * s + if empty { 0.0 } else { w + 2.0 * s }, qc - 8.0 * s, 1.5 * s, 16.0 * s, s, BLUE);
            let e = Rc4 { x: q.x + q.w - 36.0 * s, y: q.y + 3.0 * s, w: 32.0 * s, h: 32.0 * s };
            ui.zone(e, 16.0, Act::Reveal);
            ui.glyph(e.x + 16.0 * s, qc, if f.reveal { '\u{ED1A}' } else { '\u{E7B3}' }, 14.0, WHITE.a(0.8));
            yy += 46.0 * s;
        }
        if open {
            let (label, act) = if n.connected {
                ("Disconnect", Act::Leave)
            } else if n.known() || n.simple() {
                ("Connect", Act::Join(n.ssid.clone()))
            } else {
                // Work and school networks need more than a password.
                ("Set up in Settings", Act::Run("ms-settings:network-wifi".into()))
            };
            let b = Rc4 { x: z.x + 12.0 * s, y: yy, w: z.w - 24.0 * s, h: 36.0 * s };
            ui.c.rrect(b.x, b.y, b.w, b.h, b.h / 2.0, if n.connected || busy { WHITE.a(0.12) } else { BLUE });
            ui.zone(b, 18.0, if busy { Act::None } else { act });
            ui.centred(b.x + b.w / 2.0, b.y + b.h / 2.0, if busy { "Connecting…" } else { label }, 13.0, 600, b.w, 1.0);
            yy += 44.0 * s;
            if !f.status.is_empty() {
                ui.centred(b.x + b.w / 2.0, yy + 6.0 * s, f.status, 11.5, 400, b.w, 0.8);
            }
        }
        y += h + 4.0 * s;
    }
    (y + scroll - bottom).max(0.0)
}

/// Notifications above, the month below. Returns the scroll range.
fn calendar(ui: &mut Ui, info: &mut Info, r: Rc4, offset: i32, scroll: f32) -> f32 {
    let s = ui.s;
    let m = sys::month(offset);
    let rows = (m.lead + m.days).div_ceil(7).max(6) as f32;
    let cal_h = (84.0 + rows * 38.0 + 12.0) * s;
    let cy = r.y + r.h - cal_h;

    // Notifications
    ui.text(r.x + 22.0 * s, r.y + 28.0 * s, "Notifications", 15.0, 600, 200.0 * s, 1.0);
    let (top, bottom) = (r.y + 52.0 * s, cy - 6.0 * s);
    let mut range = 0.0;
    let mid = (top + bottom) / 2.0;
    match &info.notes {
        Some(n) if !n.is_empty() => {
            let z = Rc4 { x: r.x + r.w - 92.0 * s, y: r.y + 13.0 * s, w: 76.0 * s, h: 30.0 * s };
            ui.zone(z, 15.0, Act::ClearNotes);
            ui.centred(z.x + z.w / 2.0, z.y + z.h / 2.0, "Clear all", 12.0, 500, z.w, 0.9);
            ui.c.clip = [top as i32, bottom as i32];
            let mut y = top - scroll;
            for n in n {
                let h = if n.body.is_empty() { 62.0 } else { 80.0 } * s;
                let z = Rc4 { x: r.x + 14.0 * s, y, w: r.w - 28.0 * s, h };
                ui.c.rrect(z.x, z.y, z.w, z.h, 18.0 * s, WHITE.a(0.09));
                let act = if n.aumid.is_empty() { Act::None } else { Act::Run(format!(r"shell:AppsFolder\{}", n.aumid)) };
                ui.zone(z, 18.0, act);
                let app = if n.app.is_empty() { "Notification" } else { &n.app };
                let head = format!("{app}  ·  {}", n.time);
                ui.text(z.x + 16.0 * s, y + 18.0 * s, &head, 11.0, 400, z.w - 60.0 * s, 0.6);
                ui.text(z.x + 16.0 * s, y + 38.0 * s, &n.title, 13.0, 600, z.w - 32.0 * s, 1.0);
                ui.text(z.x + 16.0 * s, y + 58.0 * s, &n.body, 12.0, 400, z.w - 32.0 * s, 0.75);
                let q = Rc4 { x: z.x + z.w - 32.0 * s, y: y + 6.0 * s, w: 26.0 * s, h: 26.0 * s };
                ui.zone(q, 13.0, Act::Dismiss(n.id));
                ui.glyph(q.x + q.w / 2.0, q.y + q.h / 2.0, '\u{E8BB}', 9.0, WHITE.a(0.7));
                y += h + 8.0 * s;
            }
            range = (y + scroll - bottom).max(0.0);
            ui.c.clip = [0, ui.c.h];
        }
        None if info.notes_loaded => {
            ui.centred(r.x + r.w / 2.0, mid - 14.0 * s, "Windows isn't sharing notifications with LiquidBar", 12.0, 400, r.w - 40.0 * s, 0.6);
            let z = Rc4 { x: r.x + r.w / 2.0 - 100.0 * s, y: mid + 2.0 * s, w: 200.0 * s, h: 32.0 * s };
            ui.zone(z, 16.0, Act::Key('N'));
            ui.centred(r.x + r.w / 2.0, mid + 18.0 * s, "Open the Windows panel", 12.0, 600, z.w, 0.95);
        }
        n => {
            let t = if n.is_some() { "You're all caught up" } else { "Loading…" };
            ui.centred(r.x + r.w / 2.0, mid, t, 13.0, 400, r.w, 0.5);
        }
    }

    // Month
    ui.c.rrect(r.x + 18.0 * s, cy, r.w - 36.0 * s, 1.0, 0.0, WHITE.a(0.12));
    ui.text(r.x + 22.0 * s, cy + 30.0 * s, &m.title, 15.0, 600, 220.0 * s, 1.0);
    for (i, (g, d)) in [('\u{E70E}', -1), ('\u{E70D}', 1)].into_iter().enumerate() {
        let z = Rc4 { x: r.x + r.w - (86.0 - i as f32 * 36.0) * s, y: cy + 14.0 * s, w: 32.0 * s, h: 32.0 * s };
        ui.zone(z, 16.0, Act::Month(d));
        ui.glyph(z.x + z.w / 2.0, z.y + z.h / 2.0, g, 12.0, WHITE.a(0.9));
    }
    let cw = (r.w - 32.0 * s) / 7.0;
    let at = |i: u32| (r.x + 16.0 * s + (i % 7) as f32 * cw + cw / 2.0, cy + (103.0 + (i / 7) as f32 * 38.0) * s);
    for (i, n) in m.names.iter().enumerate() {
        ui.centred(at(i as u32).0, cy + 68.0 * s, n, 11.5, 600, cw, 0.55);
    }
    for d in 1..=m.days {
        let (x, y) = at(m.lead + d - 1);
        let now = m.today == Some(d);
        if now {
            ui.c.rrect(x - 16.0 * s, y - 16.0 * s, 32.0 * s, 32.0 * s, 16.0 * s, BLUE);
        }
        ui.centred(x, y, &d.to_string(), 13.0, if now { 700 } else { 400 }, cw, 0.95);
    }
    range
}
