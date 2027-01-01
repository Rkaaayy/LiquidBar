//! Everything on the bar: state, layout, input and painting.
use crate::canvas::{unpack, Canvas, Color, Mips};
use crate::glass::{self, Backdrop, Light, Pane};
use crate::media::{self, Cmd, Now};
use crate::sys::{self, Config, Stats};
use crate::panel::{Act, Entry, Icon, Info, Panel, View};
use crate::sensors::{self, Use};
use crate::shelf::Shelf;
use crate::work::{Job, Reply, Worker};
use crate::opts::{self, Opt};
use crate::{apps, audio, audio::Audio, jump, keys, queue_all, glow, rest, text::Text, timer, tray, wic};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc::Sender, Arc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
pub enum Event {
    Move(f32, f32),
    Leave,
    Down(f32, f32),
    Up(f32, f32),
    Released,
    Menu(f32, f32),
    Middle(f32, f32),
    Wheel(f32),
    Shell(u32, isize),
    Volume,
    Device,
    Media,
    Sensors,
    Display,
    Wallpaper,
    ExplorerRestarted,
    Work,
    StartKey,
    PanelKey(char),
    Repaint,
    /// A resting display was covered or uncovered.
    Woke,
    Drag(f32, f32),
    DragOut,
    Dropped(f32, f32),
    /// Tray icons changed.
    Tray,
    /// Another bar (or this one) saved the settings.
    Config,
    /// Bars must be created or removed.
    Rebuild,
    Panel(PanelEvent),
    Quit,
}

#[derive(Clone, Copy)]
pub enum PanelEvent {
    Move(f32, f32),
    Leave,
    Down(f32, f32),
    Up(f32, f32),
    Right(f32, f32),
    Wheel(f32),
    Key(u16),
    Char(char),
    Blur,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Gear,
    Clip,
    Timer,
    Rest,
    Search,
    TaskView,
    Widgets,
    Speed,
    Awake,
    None,
    Dock(usize),
    Mute,
    Slider,
    Tray,
    TrayIcon(u32),
    Hdr,
    Net,
    Battery,
    Task,
    Clock,
    Desktop,
    Island,
    Prev,
    Play,
    Next,
    Seek,
    /// Camera, microphone or location in use, beside the player.
    Alert,
}

/// Damped spring: position, velocity, target.
#[derive(Clone, Copy, Default)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    pub t: f32,
}

impl Spring {
    pub fn at(x: f32) -> Spring {
        Spring { x, v: 0.0, t: x }
    }
    /// Returns true while still moving.
    pub fn step(&mut self, dt: f32, stiff: f32, damp: f32) -> bool {
        if self.x == self.t && self.v == 0.0 {
            return false;
        }
        let n = (dt / 0.004).ceil().max(1.0);
        let h = dt / n;
        for _ in 0..n as i32 {
            self.v += ((self.t - self.x) * stiff - self.v * damp) * h;
            self.x += self.v * h;
        }
        if (self.x - self.t).abs() < 0.002 && self.v.abs() < 0.02 {
            *self = Spring::at(self.t);
        }
        true
    }
}

struct Item {
    id: apps::Ident,
    name: String,
    launch: String,
    pinned: bool,
    wins: Vec<(isize, String)>,
    icon: Option<Mips>,
    alert: bool,
    grow: Spring,
    active: Spring,
    hop: Spring,
    shift: Spring,
    /// With grouping off, the one window this item stands for.
    solo: isize,
    // layout results: icon centre, and the edges of its cell
    x: f32,
    l: f32,
    r: f32,
    scale: f32,
}

#[derive(Clone, Copy, Default)]
pub struct Rc4 {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rc4 {
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Default)]
struct Layout {
    pill_y: f32,
    pill_h: f32,
    dock: Rc4,
    ctl: Rc4,
    island: Rc4,
    widgets: Vec<(Hit, Rc4)>,
}

pub struct Bar {
    hwnd: HWND,
    /// Display scale times the size setting, and the display scale alone.
    s: f32,
    dpi: f32,
    mon: RECT,
    origin: POINT,
    canvas: Canvas,
    back: Backdrop,
    glass: glass::Memory,
    text: Text,
    audio: Option<Audio>,
    media: Option<(media::Shared, Sender<Cmd>)>,
    now: Option<Now>,
    /// When playback stopped; the island lingers briefly, then leaves.
    paused_at: Option<Instant>,
    /// What played was closed, not paused: nothing to wait for.
    gone: bool,
    /// Cameras, microphones and location in use, and what was shown last.
    uses: Vec<Use>,
    shown: Vec<Use>,
    /// The pill is there for them alone, not for music.
    solo: bool,
    /// How much of the pill is about them, and the flash of a new one.
    alert: Spring,
    flare: Spring,
    cfg: Config,
    /// The stock taskbar on this monitor is hidden by us.
    held: bool,
    device: String,
    primary: bool,
    /// See `sys::taskbar_mode`.
    mode: u32,
    trays: Vec<tray::Icon>,
    ctl_w: f32,
    orig_work: RECT,
    /// The strip and extra last asked for, and how often to ask again.
    space: (i32, i32, u8),
    /// Pixels reserved beyond the stock taskbar's own strip.
    extra: i32,
    paper: String,
    stats: Stats,
    net: char,
    clock: (String, String),
    scan: apps::Scanner,
    items: Vec<Item>,
    fg: isize,
    lay: Layout,

    cursor: Option<(f32, f32)>,
    mx: f32,
    hot: Hit,
    pressed: Hit,
    dragged: bool,
    mag: Spring,
    glow: Spring,
    rise: Spring,
    present: Spring,
    expand: Spring,
    vol: Spring,
    muted: bool,
    grip: Spring,
    tip: Spring,
    tip_text: String,
    tip_x: f32,

    eq: [f32; 5],
    eq_rect: [i32; 4],
    eq_under: Vec<u32>,
    eq_next: Instant,
    phase: f32,

    dirty: bool,
    drawn: [i32; 4],
    hidden: bool,
    /// The game or video covering this monitor.
    game: isize,
    /// Shown over the game until focus has settled.
    over_until: Option<Instant>,
    /// Auto-hide: slid out of view, and when to do so next.
    away: bool,
    leave_at: Option<Instant>,
    /// OLED care: brightness, last use of the bar, and where it has drifted.
    dim: Spring,
    used: Instant,
    drift: (f32, f32),
    drag: Option<(usize, Instant)>,
    paste_at: Option<Instant>,
    speed: ((u64, u64), Instant, f32, f32),
    /// Volume just set by scrolling on an app.
    app_vol: Option<(usize, f32)>,
    scan_at: Option<Instant>,
    next_tick: Instant,
    ticks: u32,
    motion: bool,
    /// Time between frames, and when the last one was.
    pace: Duration,
    framed: Instant,
    /// Brightness of ordinary white on this display while HDR is on.
    white: f32,

    panel: Panel,
    pub info: Info,
    work: Option<Worker>,
    /// The app whose menu is open.
    menu_for: apps::Ident,
    /// App under the cursor and when its preview is due.
    peek: Option<(usize, Instant)>,
    /// When to close a preview the cursor has left.
    unpeek: Option<Instant>,
    /// A click dismisses the preview until the cursor moves to another app.
    no_peek: Option<usize>,
    sent: Vec<(isize, RECT)>,
    /// Tray icon that knows the mouse is over it.
    told: Option<u32>,
}

/// False with --keep-taskbar, until the user asks for it in the menu.
pub static MAY_REPLACE: AtomicBool = AtomicBool::new(false);
/// The watchdog that restores Explorer's taskbar has been started.
static GUARDED: AtomicBool = AtomicBool::new(false);
/// Some bar is out of sight because a game or video fills its screen.
static GAME: AtomicBool = AtomicBool::new(false);
pub fn in_game() -> bool {
    GAME.load(Relaxed)
}
static AWAKE: AtomicBool = AtomicBool::new(false);
pub fn awake() -> bool {
    AWAKE.load(Relaxed)
}
/// Windows' own auto-hide setting before we touched it.
static STOCK_AUTO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Puts back Windows' own auto-hide setting, which outlives a restart.
pub fn restore_stock() {
    if let Some(was) = STOCK_AUTO.get().filter(|w| **w != sys::stock_autohide()) {
        sys::set_stock_autohide(*was);
    }
}

const WHITE: Color = Color(1.0, 1.0, 1.0, 1.0);
/// Height kept free of other windows, in 96-dpi units: the bar, its gap to the
/// edge, and the few pixels it wanders to spare the screen.
const RESERVED: f32 = 66.0;

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
pub fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
fn mmss(t: f32) -> String {
    let t = t.max(0.0) as u32;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

/// Which windows each monitor's bar lists: our setting, or Windows' own.
fn window_mode(c: &Config) -> u32 {
    match c.opts.get(Opt::Which) {
        1 => 0,
        2 => 2,
        _ => sys::taskbar_mode(),
    }
}

fn close_window(w: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(w as _)), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
    }
}

impl Item {
    /// Can it be started with files? Store apps cannot, and Explorer would
    /// only open them the way a double-click does.
    fn opens_files(&self) -> bool {
        self.id.exe.contains('\\') && !self.id.exe.ends_with(r"\explorer.exe")
    }

    /// Name of this item's preview panel.
    fn key(&self) -> String {
        if self.solo == 0 { self.launch.clone() } else { format!("{}#{}", self.launch, self.solo) }
    }
}

impl Bar {
    pub fn new(hwnd: HWND, panel: HWND, device: String) -> Bar {
        let live = !hwnd.is_invalid();
        let cfg = Config::load();
        let (clock, mode) = (sys::clock(cfg.opts.on(Opt::Seconds)), window_mode(&cfg));
        let z = Instant::now();
        let mut b = Bar {
            hwnd,
            s: 1.0,
            dpi: 1.0,
            mon: RECT::default(),
            origin: POINT::default(),
            canvas: Canvas::new(1, 1),
            back: Backdrop::new(1, 1, &[0], 1.0, 1, false),
            glass: Default::default(),
            text: Text::default(),
            audio: Audio::new().ok(),
            media: live.then(media::start),
            now: None,
            paused_at: None,
            gone: false,
            cfg,
            held: false,
            device,
            primary: true,
            mode,
            trays: tray::icons(),
            ctl_w: 0.0,
            orig_work: RECT::default(),
            space: (0, 0, 0),
            extra: 0,
            paper: String::new(),
            stats: Stats::default(),
            net: sys::network_glyph(),
            clock,
            scan: Default::default(),
            items: vec![],
            fg: 0,
            lay: Layout::default(),
            cursor: None,
            mx: 0.0,
            hot: Hit::None,
            pressed: Hit::None,
            dragged: false,
            mag: Spring::default(),
            glow: Spring::default(),
            rise: Spring { x: 0.0, v: 0.0, t: 1.0 },
            present: Spring::default(),
            expand: Spring::default(),
            uses: if live { sensors::current() } else { vec![] },
            shown: if live { sensors::current() } else { vec![] },
            solo: false,
            alert: Spring::default(),
            flare: Spring::default(),
            vol: Spring::default(),
            muted: false,
            grip: Spring::default(),
            tip: Spring::default(),
            tip_text: String::new(),
            tip_x: 0.0,
            eq: [0.0; 5],
            eq_rect: [0; 4],
            eq_under: vec![],
            eq_next: z,
            phase: 0.0,
            dirty: true,
            drawn: [0; 4],
            hidden: false,
            game: 0,
            over_until: None,
            away: false,
            leave_at: None,
            dim: Spring::at(1.0),
            used: z,
            drift: (0.5, 0.0),
            drag: None,
            paste_at: None,
            speed: ((0, 0), z, 0.0, 0.0),
            app_vol: None,
            scan_at: None,
            next_tick: z,
            ticks: 0,
            motion: sys::animations_enabled(),
            pace: Duration::from_millis(8),
            framed: Instant::now(),
            white: 2.5,
            panel: Panel::new(panel),
            info: Info::default(),
            work: Some(Worker::new()),
            menu_for: Default::default(),
            peek: None,
            unpeek: None,
            no_peek: None,
            sent: vec![],
            told: None,
        };
        b.job(Job::Apps);
        // First run: begin with what is pinned to the bar.
        b.info.start = b.cfg.start.clone().unwrap_or_else(|| b.cfg.pins.iter().map(|p| p.launch.clone()).collect());
        b.stats.update();
        b.items.push(Bar::item(Default::default(), "Start".into(), String::new(), true));
        for p in &b.cfg.pins {
            b.items.push(Bar::item(p.id.clone(), p.name.clone(), p.launch.clone(), true));
        }
        b.items.iter_mut().for_each(|i| i.grow = Spring::at(1.0));
        b.read_volume();
        b.vol.x = b.vol.t;
        b.place();
        b.rescan();
        b
    }

    fn item(id: apps::Ident, name: String, launch: String, pinned: bool) -> Item {
        let icon = (!launch.is_empty())
            .then(|| apps::icon(&launch).or_else(|| apps::icon(&id.exe)))
            .flatten();
        Item {
            id, name, launch, pinned, icon,
            wins: vec![],
            alert: false,
            grow: Spring { x: 0.0, v: 0.0, t: 1.0 },
            active: Spring::default(),
            hop: Spring::default(),
            shift: Spring::default(),
            solo: 0,
            x: 0.0,
            l: 0.0,
            r: 0.0,
            scale: 1.0,
        }
    }

    pub fn replacing(&self) -> bool {
        MAY_REPLACE.load(Relaxed) && self.cfg.replace && !self.hwnd.is_invalid()
    }
    fn top(&self) -> bool {
        self.cfg.opts.on(Opt::Edge)
    }
    /// Is this a display to protect from burn-in?
    fn care(&self) -> bool {
        match self.cfg.opts.get(Opt::Care) {
            0 => false,
            1 => self.primary,
            _ => true,
        }
    }
    pub fn device(&self) -> &String {
        &self.device
    }
    pub fn is_on(&self, mon: RECT) -> bool {
        self.mon == mon
    }
    fn middle(&self) -> POINT {
        POINT { x: (self.mon.left + self.mon.right) / 2, y: (self.mon.top + self.mon.bottom) / 2 }
    }

    // ---- placement -------------------------------------------------------

    fn place(&mut self) {
        let all = sys::monitors();
        let Some(m) = all.iter().find(|m| m.device == self.device).or(all.first().filter(|_| self.device.is_empty())) else {
            return; // unplugged; this bar is about to go
        };
        (self.dpi, self.orig_work) = sys::metrics(m, self.extra);
        self.s = self.dpi * [0.82, 1.0, 1.2][self.cfg.opts.get(Opt::Size).min(2)];
        (self.mon, self.primary) = (m.rect, m.primary);
        // A touch early, so as not to miss every other refresh.
        self.pace = Duration::from_secs_f32((0.95 / sys::refresh_rate(&self.device)).max(0.008));
        let (w, h) = (self.mon.right - self.mon.left, (214.0 * self.s) as i32);
        if (self.canvas.w, self.canvas.h) != (w, h) {
            self.canvas = Canvas::new(w, h);
        }
        self.job(Job::Hdr(self.device.clone()));
        self.apply_replace();
    }

    fn apply_replace(&mut self) {
        let on = self.replacing();
        if !self.hwnd.is_invalid() {
            keys::ENABLED.store(on, Relaxed);
        }
        if on {
            if !GUARDED.swap(true, Relaxed) {
                sys::spawn_guard();
            }
            self.held = true;
            let was = *STOCK_AUTO.get_or_init(sys::stock_autohide);
            let auto = self.cfg.opts.on(Opt::AutoHide);
            // With our bar at the top, the strip at the bottom must go too.
            let (top, free) = (self.top(), auto || was || self.top());
            if sys::stock_autohide() != free {
                sys::set_stock_autohide(free);
            }
            sys::show_tray(self.mon, false);
            // Windows keeps the hidden taskbar's strip free; ask for the rest.
            let strip = if free { 0 } else { self.mon.bottom - self.orig_work.bottom };
            let want = if auto { 0 } else { ((RESERVED * self.s).ceil() as i32 - strip).max(0) };
            self.extra = if top { 0 } else { want };
            sys::reserve(self.hwnd, self.mon, strip, want, top);
            self.space = (strip, want, 5);
        } else {
            self.release();
        }
        let bottom = if on { self.mon.bottom } else { self.orig_work.bottom };
        self.origin = POINT { x: self.mon.left, y: if self.top() { self.mon.top } else { bottom - self.canvas.h } };
        self.load_backdrop();
        self.drawn = [0, 0, self.canvas.w, self.canvas.h];
        self.dirty = true;
    }

    /// Once a second: a busy Explorer, say after waking up, can miss what we
    /// asked for, and windows would then run under the bar.
    pub fn keep_space(&mut self) {
        let (strip, want, tries) = self.space;
        if tries == 0 || want == 0 {
            return;
        }
        let w = unsafe { sys::monitor(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST)) };
        let have = if self.top() { w.rcWork.top - self.mon.top } else { self.mon.bottom - w.rcWork.bottom };
        if w.rcMonitor != self.mon || have >= strip + want {
            return;
        }
        self.space.2 -= 1;
        sys::reserve(self.hwnd, self.mon, strip, want, self.top());
    }

    /// Hand the screen edge back to the stock taskbar.
    fn release(&mut self) {
        if self.held {
            self.held = false;
            self.space = (0, 0, 0);
            restore_stock();
            sys::reserve(self.hwnd, self.mon, 0, 0, false);
            self.extra = 0;
            sys::show_tray(self.mon, true);
        }
    }

    fn load_backdrop(&mut self) {
        let (w, h) = (self.canvas.w, self.canvas.h);
        self.paper = wic::wallpaper_id(self.mon);
        let o = self.origin;
        let strip = RECT { left: o.x, top: o.y, right: o.x + w, bottom: o.y + h };
        let px = wic::wallpaper(self.mon, sys::virtual_screen(), strip);
        self.back = Backdrop::new(w, h, &px, self.s, (62.0 * self.s) as i32, self.top());
        self.glass = Default::default();
        self.dirty = true;
    }

    pub fn shutdown(&mut self) {
        self.release();
    }

    // ---- windows ---------------------------------------------------------

    fn rescan(&mut self) {
        self.scan_at = None;
        let group = self.cfg.opts.on(Opt::Combine);
        for i in &mut self.items {
            i.wins.clear();
            if group {
                i.solo = 0;
            }
        }
        // Windows' own rule for which monitor's taskbar lists which windows.
        let local = self.mode == 2 || self.mode == 1 && !self.primary;
        let mut wins = self.scan.windows();
        wins.sort_by_key(|w| w.hwnd);
        if !group {
            for i in &mut self.items {
                if !wins.iter().any(|w| w.hwnd == i.solo) {
                    i.solo = 0;
                }
            }
        }
        for w in wins {
            if local {
                let m = unsafe { MonitorFromWindow(HWND(w.hwnd as _), MONITOR_DEFAULTTONEAREST) };
                if sys::monitor(m).rcMonitor != self.mon {
                    continue;
                }
            }
            let find = |f: &dyn Fn(&Item) -> bool| self.items.iter().skip(1).position(|i| i.id.same(&w.id) && f(i)).map(|i| i + 1);
            let at = if group { find(&|_| true) } else { find(&|i| i.solo == w.hwnd).or_else(|| find(&|i| i.solo == 0)) };
            // A further window of an app we already show goes right beside it.
            let twin = self.items.iter().rposition(|i| i.id.same(&w.id)).filter(|_| at.is_none());
            if let Some(t) = twin {
                let i = &self.items[t];
                let mut n = Bar::item(i.id.clone(), i.name.clone(), i.launch.clone(), false);
                n.icon = apps::window_icon(HWND(w.hwnd as _), &n.launch).or(n.icon);
                n.active.x = 0.0;
                self.items.insert(t + 1, n);
            }
            let at = at.or(twin.map(|t| t + 1)).unwrap_or_else(|| {
                let target = apps::launch_target(&w.aumid, &w.exe);
                let name = apps::display_name(&target, &w.exe);
                let mut n = Bar::item(w.id.clone(), name, target, false);
                n.icon = apps::window_icon(HWND(w.hwnd as _), &n.launch).or(n.icon);
                self.items.push(n);
                self.items.len() - 1
            });
            if !group {
                self.items[at].solo = w.hwnd;
            }
            self.items[at].wins.push((w.hwnd, w.title));
        }
        for i in self.items.iter_mut().skip(1) {
            i.wins.sort_by_key(|w| w.0);
            i.grow.t = if i.pinned || !i.wins.is_empty() { 1.0 } else { 0.0 };
            if i.wins.is_empty() {
                i.alert = false;
            }
        }
        // An open preview follows windows that come and go.
        if self.panel.is_preview() {
            let i = self.items.iter().position(|i| i.key() == self.panel.key);
            let shown = if let View::Preview(w) = &self.panel.view { w.iter().map(|w| w.0).collect() } else { vec![] };
            match i {
                Some(i) if self.items[i].wins.iter().map(|w| w.0).ne(shown.iter().copied()) && !self.items[i].wins.is_empty() => self.open_preview(i),
                Some(i) if !self.items[i].wins.is_empty() => {}
                _ => self.panel.close(),
            }
        }
        self.focus_changed();
        self.dirty = true;
    }

    fn focus_changed(&mut self) {
        let f = unsafe { GetForegroundWindow() };
        if f != self.hwnd && f != self.panel.hwnd {
            self.fg = f.0 as isize;
        }
        for i in &mut self.items {
            let on = i.wins.iter().any(|w| w.0 == self.fg);
            i.active.t = on as i32 as f32;
            i.alert &= !on;
        }
        self.dirty = true;
        self.check_fullscreen();
    }

    fn check_fullscreen(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        if self.over_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.over_until = None;
        let f = unsafe { GetForegroundWindow() };
        let game = HWND(self.game as _);
        let full = if rest::on(self.mon) {
            true
        } else if sys::covers(f, self.mon) {
            self.game = f.0 as isize;
            true
        } else {
            // Working on another monitor must not put the bar over the game.
            let here = sys::monitor(unsafe { MonitorFromWindow(f, MONITOR_DEFAULTTONEAREST) }).rcMonitor == self.mon;
            self.game != 0 && !here && f != self.hwnd && f != self.panel.hwnd && sys::covers(game, self.mon)
        };
        if self.hidden != full {
            GAME.store(full, Relaxed);
        }
        unsafe {
            if full != self.hidden {
                self.hidden = full;
                self.next_tick = Instant::now(); // catch up on what was skipped
                let _ = ShowWindow(self.hwnd, if full { SW_HIDE } else { SW_SHOWNOACTIVATE });
                self.dirty = true;
            }
            if !full {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// The game on this monitor has the keyboard, and the bar is behind it.
    pub fn behind_game(&self) -> bool {
        self.hidden && unsafe { GetForegroundWindow() }.0 as isize == self.game
    }

    pub fn has_focus(&self) -> bool {
        let f = unsafe { GetForegroundWindow() };
        f == self.hwnd || f == self.panel.hwnd
    }
    pub fn auto_update(&self) -> bool {
        self.cfg.opts.on(Opt::AutoUpdate)
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// The Windows key during a game: come up over it.
    fn show_over_game(&mut self) {
        self.over_until = Some(Instant::now() + Duration::from_millis(1200));
        self.hidden = false;
        GAME.store(false, Relaxed);
        self.rise.x = 0.0;
        self.layout(); // panels open over their buttons
        self.dirty = true;
        self.next_tick = Instant::now();
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            // Taking the keyboard makes the game let go of the mouse.
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn start_key(&mut self) {
        if rest::on(self.mon) {
            return rest::wake(self.mon);
        }
        let ours = unsafe { GetForegroundWindow() } == self.hwnd;
        match self.cfg.opts.get(Opt::GameKey) {
            0 if self.hidden => {}
            k if self.hidden => {
                self.show_over_game();
                if k == 2 {
                    self.toggle("start");
                }
            }
            // Second press: straight back into the game.
            _ if ours && self.game != 0 && self.game == self.fg && !self.panel.is_open() => {
                self.over_until = None;
                self.activate(self.game);
            }
            _ => self.toggle("start"),
        }
    }

    fn activate(&mut self, h: isize) {
        let h = HWND(h as _);
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindowAsync(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
    }

    fn click_app(&mut self, i: usize) {
        self.peek = None;
        self.no_peek = Some(i);
        if self.panel.is_preview() {
            self.panel.close();
        }
        if i == 0 {
            self.toggle("start");
            return;
        }
        let fg = self.fg;
        let it = &mut self.items[i];
        it.hop.v = 420.0;
        let wins: Vec<isize> = it.wins.iter().map(|w| w.0).collect();
        match on_click(&wins, fg, self.cfg.opts.on(Opt::Multi)) {
            Click::Launch => apps::launch(&it.launch),
            Click::Minimise(w) => unsafe {
                let _ = ShowWindowAsync(HWND(w as _), SW_MINIMIZE);
            },
            Click::ShowAll => {
                self.no_peek = None;
                self.open_preview(i);
            }
            Click::Switch(w) => self.activate(w),
        }
    }

    // ---- input -----------------------------------------------------------

    /// Returns false when it is time to quit.
    pub fn event(&mut self, e: Event) -> bool {
        match e {
            Event::Move(x, y) => {
                if self.mag.x < 0.05 {
                    self.mx = x;
                }
                if self.cursor.is_none() && self.glow_level() > 0.0 {
                    glow::warm();
                }
                self.cursor = Some((x, y));
                glow::follow((self.origin.x as f32) + x, (self.origin.y as f32) + y);
                match self.pressed {
                    Hit::Slider => self.drag_volume(x),
                    Hit::Seek | Hit::Dock(0) => {}
                    Hit::Dock(a) => {
                        if let Hit::Dock(b) = self.hit(x, y) {
                            if b != a && b > 0 {
                                self.reorder(a, b);
                            }
                        }
                    }
                    _ => {}
                }
                self.point();
            }
            Event::Leave => {
                if self.pressed == Hit::None {
                    self.cursor = None;
                    self.point();
                }
            }
            Event::Down(x, y) => {
                self.cursor = Some((x, y));
                self.point();
                self.pressed = self.hot;
                self.glow(x, y);
                self.dragged = false;
                if self.pressed == Hit::Slider {
                    self.drag_volume(x);
                }
                self.point();
            }
            Event::Up(x, y) => {
                glow::release(false);
                let was = std::mem::replace(&mut self.pressed, Hit::None);
                if self.dragged {
                    self.save_pins();
                } else if was == self.hit(x, y) {
                    self.click(was, x);
                }
                self.point();
            }
            Event::Released => {
                glow::release(false);
                self.pressed = Hit::None;
                self.point();
            }
            Event::Middle(x, y) => {
                self.glow(x, y);
                glow::release(false);
                if let Hit::Dock(i @ 1..) = self.hit(x, y) {
                    self.items[i].hop.v = 420.0;
                    apps::launch(&self.items[i].launch);
                }
            }
            Event::Wheel(d) => {
                if let (Hit::Dock(i @ 1..), true, Some(a)) = (self.hot, self.cfg.opts.on(Opt::AppScroll), &self.audio) {
                    if let Some(v) = a.app_volume(&self.items[i].id.exe, |v| ((v + d * 0.05) * 20.0).round() / 20.0) {
                        self.app_vol = Some((i, v));
                        self.no_peek = Some(i);
                        self.panel.close();
                        self.point();
                        return true;
                    }
                }
                if !self.cfg.opts.on(Opt::Scroll) {
                    return true;
                }
                let v = self.vol.t + d * 0.02;
                self.set_volume(v);
                self.point();
            }
            Event::Menu(x, y) => self.menu(x, y),
            Event::Work => {
                self.work_done();
                self.panel.dirty |= matches!(self.panel.view, View::Settings); // how an update is getting on
            }
            Event::Tray => self.tray_changed(),
            Event::Config => self.reload(),
            Event::Rebuild => {}
            Event::StartKey => self.start_key(),
            Event::Repaint => self.dirty = true,
            Event::Woke => self.check_fullscreen(),
            Event::Drag(x, y) => {
                if self.mag.x < 0.05 {
                    self.mx = x;
                }
                self.cursor = Some((x, y));
                let over = if let Hit::Dock(i @ 1..) = self.hit(x, y) { Some(i) } else { None };
                self.no_peek = over;
                if over != self.drag.map(|d| d.0) {
                    self.drag = over.map(|i| (i, Instant::now() + Duration::from_millis(550)));
                }
                crate::drop::OK.set(over.is_some_and(|i| self.items[i].opens_files()));
                self.point();
            }
            Event::DragOut => {
                self.cursor = None;
                self.drag = None;
                self.point();
            }
            Event::Dropped(x, y) => {
                let files = crate::drop::take();
                if let Hit::Dock(i @ 1..) = self.hit(x, y) {
                    if self.items[i].opens_files() && !files.is_empty() {
                        self.items[i].hop.v = 420.0;
                        let args: Vec<_> = files.iter().map(|f| format!("\"{f}\"")).collect();
                        apps::exec(&self.items[i].id.exe, &args.join(" "), "");
                    }
                }
            }
            Event::PanelKey(c @ '1'..='9') => {
                if !self.hidden && self.items.len() > c as usize - '0' as usize {
                    self.click_app(c as usize - '0' as usize);
                    self.no_peek = None;
                }
            }
            Event::PanelKey(_) if self.hidden => {}
            Event::PanelKey(c) => self.toggle(if c == 'A' { "quick" } else { "calendar" }),
            Event::Panel(e) => return self.panel_event(e),
            Event::Shell(code, h) => match code {
                0x8006 => {
                    // flashing: the window wants attention
                    for i in &mut self.items {
                        if self.cfg.opts.on(Opt::Flash) && h != self.fg && !i.alert && i.wins.iter().any(|w| w.0 == h) {
                            i.alert = true;
                            i.hop.v = 520.0;
                        }
                    }
                }
                4 | 0x8004 => {
                    self.focus_changed();
                    self.scan_soon();
                }
                _ => self.scan_soon(),
            },
            Event::Volume => {
                self.read_volume();
                self.point();
            }
            Event::Device => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
                self.read_volume();
                if self.panel.is_open() && matches!(self.panel.view, View::Sound(_)) {
                    self.read_devices();
                }
            }
            Event::Media => {
                let new = self.media.as_ref().and_then(|m| m.0.lock().unwrap().clone());
                let new = new.filter(|n| !n.plain || self.cfg.opts.on(Opt::AnySound));
                let playing = new.as_ref().is_some_and(|n| n.playing);
                let gone = !playing && self.now.as_ref().is_some_and(|o| new.as_ref().is_none_or(|n| n.source != o.source));
                let t = Instant::now();
                self.paused_at = match self.paused_at {
                    _ if playing => None,
                    // Half a second, as some players drop out between tracks.
                    _ if gone && !self.gone => t.checked_sub(Duration::from_millis(5500)),
                    at => at.or(Some(t)),
                };
                self.gone = gone;
                if new.is_some() && !gone {
                    self.now = new; // otherwise keep the last track while it slides away
                } else if let Some(n) = &mut self.now {
                    n.playing = false;
                }
                self.dirty = true;
            }
            Event::Sensors => {
                let new = sensors::current();
                if new.iter().any(|u| !self.uses.contains(u)) {
                    self.flare.x = 1.0;
                }
                if !new.is_empty() {
                    self.shown = new.clone();
                }
                self.uses = new;
                self.dirty = true;
            }
            Event::Display => self.place(),
            Event::Wallpaper => self.load_backdrop(),
            Event::ExplorerRestarted => {
                std::thread::sleep(Duration::from_millis(400));
                self.place();
                self.rescan();
            }
            Event::Quit => return false,
        }
        true
    }

    fn scan_soon(&mut self) {
        self.scan_at.get_or_insert(Instant::now() + Duration::from_millis(120));
    }

    fn reorder(&mut self, a: usize, b: usize) {
        let slot = self.slot();
        let step = if b > a { 1isize } else { -1 };
        let mut i = a as isize;
        while i != b as isize {
            let j = i + step;
            self.items.swap(i as usize, j as usize);
            self.items[i as usize].shift.x += slot * step as f32;
            self.items[j as usize].shift.x -= slot * step as f32;
            i = j;
        }
        self.pressed = Hit::Dock(b);
        self.dragged = true;
        self.dirty = true;
    }

    fn save_pins(&mut self) {
        self.cfg.pins = self
            .items
            .iter()
            .skip(1)
            .filter(|i| i.pinned)
            .map(|i| apps::Pin { name: i.name.clone(), launch: i.launch.clone(), id: i.id.clone() })
            .collect();
        self.cfg.save();
        queue_all(Event::Config);
    }

    fn click(&mut self, h: Hit, x: f32) {
        let send = |c| {
            if let Some((_, tx)) = &self.media {
                let _ = tx.send(c);
            }
        };
        match h {
            Hit::Dock(i) => self.click_app(i),
            Hit::Mute => return self.toggle("sound"),
            Hit::Net | Hit::Battery => return self.toggle("quick"),
            Hit::Tray => return self.toggle("tray"),
            Hit::TrayIcon(k) => tray::press(k, tray::Press::Left),
            Hit::Hdr => {
                if let Some(on) = self.info.hdr {
                    self.info.hdr = Some(!on);
                    self.dirty = true;
                    self.job(Job::SetHdr(self.device.clone(), !on));
                }
            }
            Hit::Clock => return self.toggle("calendar"),
            Hit::Search => return self.toggle("start"),
            Hit::Gear => return self.toggle("main"),
            Hit::Clip => return self.toggle("clip"),
            Hit::Timer => {
                if timer::state().is_some_and(|t| t.0 == 0) {
                    timer::cancel();
                    sys::quiet();
                    queue_all(Event::Repaint);
                    return;
                }
                return self.toggle("timer");
            }
            Hit::Rest => rest::start(self.mon),
            Hit::TaskView => sys::win_key(Some('\t')),
            Hit::Widgets => sys::win_key(Some('W')),
            Hit::Speed => apps::launch("ms-settings:datausage"),
            Hit::Awake => {
                sys::keep_awake(!AWAKE.fetch_xor(true, Relaxed));
                queue_all(Event::Repaint);
            }
            Hit::Desktop => sys::win_key(Some('D')),
            Hit::Task => apps::launch("taskmgr.exe"),
            Hit::Play => send(Cmd::Toggle),
            Hit::Next => send(Cmd::Next),
            Hit::Prev => send(Cmd::Prev),
            Hit::Seek => {
                if let (Some(n), Some((_, r))) = (&mut self.now, self.lay.widgets.iter().find(|w| w.0 == Hit::Seek)) {
                    let t = ((x - r.x) / r.w).clamp(0.0, 1.0) * n.dur;
                    (n.pos, n.at) = (t, Instant::now());
                    send(Cmd::Seek(t));
                }
            }
            Hit::Alert => self.alert_settings(),
            Hit::Island if self.solo => self.alert_settings(),
            Hit::Island => {
                // Jump to whichever app is playing.
                if let Some(n) = &self.now {
                    let src = apps::Ident::new(&n.source, &n.source);
                    let by_exe = apps::Ident::new("", &n.source);
                    let w = self.items.iter().find(|i| i.id.same(&src) || i.id.same(&by_exe)).and_then(|i| i.wins.first());
                    if let Some(w) = w.map(|w| w.0) {
                        self.activate(w);
                    }
                }
            }
            Hit::Slider | Hit::None => {}
        }
    }

    /// Windows' page for turning that access off.
    fn alert_settings(&self) {
        if let Some(k) = sensors::kinds(&self.shown).first() {
            apps::launch(k.settings());
        }
    }

    fn glow_level(&self) -> f32 {
        if !self.motion {
            return 0.0;
        }
        glow::level(self.cfg.opts.get(Opt::Glow), self.info.hdr == Some(true), self.white)
    }

    fn panel_spot(&self, x: f32, y: f32) -> glow::Spot {
        let (area, round) = self.panel.glass_at();
        let (s, level) = (self.panel.s, self.glow_level());
        let m = 18.0 * s;
        glow::Spot { on: self.panel.hwnd, area, round, x: area.left as f32 - m + x, y: area.top as f32 - m + y, s, level }
    }

    /// Lights up the piece of glass at a point of the bar.
    fn glow(&self, x: f32, y: f32) {
        let s = self.s;
        let round = [14.0, 22.0, 27.0][self.cfg.opts.get(Opt::Corners).min(2)] * s;
        let l = &self.lay;
        let island = if self.present.x > 0.5 { Some((l.island, 27.0 * s)) } else { None };
        let on = |r: &Rc4| x >= r.x && x < r.x + r.w && y > r.y - 26.0 * s && y < r.y + r.h + 26.0 * s;
        let Some((r, round)) = island.into_iter().chain([(l.dock, round), (l.ctl, round)]).find(|(r, _)| r.w > 0.0 && on(r)) else { return };
        let (ox, oy) = (self.origin.x as f32, self.origin.y as f32);
        let area = RECT { left: (ox + r.x) as i32, top: (oy + r.y) as i32, right: (ox + r.x + r.w) as i32, bottom: (oy + r.y + r.h) as i32 };
        glow::press(glow::Spot { on: self.hwnd, area, round: round.min(r.h / 2.0), x: ox + x, y: oy + y, s, level: self.glow_level() });
    }

    fn drag_volume(&mut self, x: f32) {
        if let Some((_, r)) = self.lay.widgets.iter().find(|w| w.0 == Hit::Slider) {
            let pad = 12.0 * self.s;
            let v = (x - r.x - pad) / (r.w - 2.0 * pad);
            self.set_volume(v);
        }
    }

    fn set_volume(&mut self, v: f32) {
        self.vol.t = v.clamp(0.0, 1.0);
        self.dirty = true;
        if let Some(a) = &self.audio {
            a.set(self.vol.t);
        }
    }

    fn read_volume(&mut self) {
        if let Some(a) = &self.audio {
            let (v, m) = a.get();
            if self.pressed != Hit::Slider {
                self.vol.t = v;
            }
            self.muted = m;
            (self.info.vol, self.info.muted) = (self.vol.t, m);
            self.panel.dirty = true;
            self.dirty = true;
        }
    }

    fn hit(&self, x: f32, y: f32) -> Hit {
        for (h, r) in self.lay.widgets.iter().rev() {
            if r.has(x, y) {
                return *h;
            }
        }
        let l = &self.lay;
        let (above, inside) = if self.top() {
            (y < l.pill_y + l.pill_h + 26.0 * self.s, y < l.pill_y + l.pill_h)
        } else {
            (y > l.pill_y - 26.0 * self.s, y > l.pill_y)
        };
        if x >= l.dock.x && x < l.dock.x + l.dock.w && above {
            let off = |i: &Item| (i.l - x).max(x - i.r).max(0.0);
            let near = self.items.iter().enumerate().filter(|(_, i)| i.grow.t > 0.0);
            let best = near.min_by(|a, b| off(a.1).total_cmp(&off(b.1)));
            if let Some((i, it)) = best {
                if inside || (it.x - x).abs() < 24.0 * self.s {
                    return Hit::Dock(i);
                }
            }
        }
        Hit::None
    }

    /// Re-evaluate what the cursor is over and aim the springs accordingly.
    fn point(&mut self) {
        let h = self.cursor.map_or(Hit::None, |(x, y)| self.hit(x, y));
        self.hot = h;
        let over = if self.pressed != Hit::None { self.pressed } else { h };
        // Icons settle back while a panel is up, so they do not cover it.
        let busy = self.panel.is_open() && !self.panel.is_preview();
        self.app_vol = self.app_vol.filter(|v| over == Hit::Dock(v.0));
        if self.cursor.is_some() {
            self.leave_at = None;
        } else if self.leave_at.is_none() {
            self.leave_at = Some(Instant::now() + Duration::from_millis(600));
        }
        self.mag.t = (matches!(over, Hit::Dock(_)) && !busy) as i32 as f32;
        self.glow.t = self.cursor.is_some() as i32 as f32;
        self.grip.t = if self.pressed == Hit::Slider { 1.0 } else if over == Hit::Slider { 0.45 } else { 0.0 };
        let island = matches!(over, Hit::Island | Hit::Prev | Hit::Play | Hit::Next | Hit::Seek | Hit::Alert);
        self.expand.t = (island && !self.solo) as i32 as f32;
        let tip = match over {
            Hit::Dock(i) => {
                let it = &self.items[i];
                match &it.wins[..] {
                    _ if self.app_vol.is_some() => format!("{}  ·  volume {:.0}%", it.name, self.app_vol.unwrap().1 * 100.0),
                    [(_, t)] => t.clone(),
                    [] => it.name.clone(),
                    w => format!("{}  ·  {} windows", it.name, w.len()),
                }
            }
            Hit::Mute if self.muted => "Sound  ·  Muted".into(),
            Hit::Mute => "Sound".into(),
            Hit::Slider if self.muted => "Muted".into(),
            Hit::Slider => format!("Volume {}%", (self.vol.t * 100.0).round()),
            Hit::Net => "Quick settings".into(),
            Hit::Tray => "More icons".into(),
            Hit::TrayIcon(k) => {
                if self.told != Some(k) {
                    tray::press(k, tray::Press::Hover);
                }
                self.trays.iter().find(|t| t.key == k).map(|t| t.tip.clone()).unwrap_or_default()
            }
            Hit::Hdr => format!("HDR is {} on this display", if self.info.hdr == Some(true) { "on" } else { "off" }),
            Hit::Battery => self.stats.battery.unwrap_or_default().tip(),
            Hit::Task => format!(
                "Task Manager  ·  CPU {:.0}%  ·  Memory {:.0}%",
                self.stats.cpu * 100.0,
                self.stats.mem * 100.0
            ),
            Hit::Clock => "Notifications and calendar".into(),
            Hit::Search => "Search".into(),
            Hit::Gear => "LiquidBar menu and settings".into(),
            Hit::Clip => "Clipboard history".into(),
            Hit::Timer => match timer::state() {
                Some((0, ..)) => "Time's up  ·  click to stop".into(),
                Some((t, _, p)) => format!("{} left{}", timer::text(t), if p { ", paused" } else { "" }),
                None => "Timer".into(),
            },
            Hit::Rest => "Rest this screen".into(),
            Hit::Alert | Hit::Island if over == Hit::Alert || self.solo => sensors::kinds(&self.shown)
                .iter()
                .map(|k| format!("{}: {}", k.name(), sensors::names(&self.shown.iter().filter(|u| u.kind == *k).cloned().collect::<Vec<_>>())))
                .collect::<Vec<_>>()
                .join("  ·  "),
            Hit::TaskView => "Task view".into(),
            Hit::Widgets => "Widgets".into(),
            Hit::Speed => "Network speed  ·  click for data usage".into(),
            Hit::Awake => if AWAKE.load(Relaxed) { "Keeping your PC awake" } else { "Keep your PC awake" }.into(),
            Hit::Desktop => "Show desktop".into(),
            _ => String::new(),
        };
        // Hovering an app with windows brings up its preview instead of a label.
        let peek = match over {
            Hit::Dock(i @ 1..) if self.cfg.opts.on(Opt::Previews) && self.pressed == Hit::None && !self.items[i].wins.is_empty() => Some(i),
            _ => None,
        };
        if self.no_peek.is_some() && self.no_peek != peek {
            self.no_peek = None;
        }
        let blocked = self.panel.is_open() && !self.panel.is_preview();
        let peek = peek.filter(|_| self.no_peek.is_none() && !blocked);
        if peek != self.peek.map(|p| p.0) {
            let wait = if self.panel.is_preview() { 90 } else { 380 };
            self.peek = peek.map(|i| (i, Instant::now() + Duration::from_millis(wait)));
        }
        let shown = self.panel.is_preview() && peek.is_some_and(|i| self.items[i].key() == self.panel.key);
        if self.panel.is_preview() && !shown {
            self.unpeek.get_or_insert(Instant::now() + Duration::from_millis(320));
        } else {
            self.unpeek = None;
        }
        self.told = if let Hit::TrayIcon(k) = over { Some(k) } else { None };
        self.tip.t = (!tip.is_empty() && !self.panel.is_open()) as i32 as f32;
        if !tip.is_empty() {
            self.tip_text = tip;
        }
        self.dirty = true;
    }

    // ---- panels ----------------------------------------------------------

    fn job(&self, j: Job) {
        if let Some(w) = &self.work {
            w.send(j);
        }
    }

    /// Screen y a panel starts from: just clear of the pill.
    fn shelf(&self, lift: f32) -> i32 {
        let d = ((61.0 + lift) * self.s) as i32;
        if self.top() { self.origin.y + d } else { self.origin.y + self.canvas.h - d }
    }

    fn open(&mut self, view: View, key: &str, x: f32, lift: f32) {
        (self.peek, self.unpeek) = (None, None);
        let bottom = self.shelf(lift);
        self.info.missing.clear();
        self.panel.tint = opts::TINTS.get(self.cfg.opts.get(Opt::Tint)).copied().flatten();
        self.panel.show(view, key, self.origin.x + x as i32, bottom, self.top(), self.mon, self.dpi, &mut self.info, &mut self.text);
        self.want_icons();
        self.point();
        self.tip.t = 0.0;
        self.dirty = true;
    }

    fn want_icons(&mut self) {
        for k in std::mem::take(&mut self.info.missing) {
            if self.info.pending.insert(k.clone()) {
                self.job(Job::Icon(k));
            }
        }
    }

    /// Opens a named panel over its button, or closes it if it is up.
    fn toggle(&mut self, key: &str) {
        if self.panel.is_open() && self.panel.key == key {
            self.dismiss();
            return;
        }
        let mid = |h: Hit| self.lay.widgets.iter().find(|w| w.0 == h).map_or(0.0, |w| w.1.x + w.1.w / 2.0);
        match key {
            "start" => {
                self.info.shelf = Shelf::load();
                if let (true, Some(s)) = (self.info.apps.is_empty(), &mut self.info.shelf) {
                    self.info.apps = std::mem::take(&mut s.apps);
                }
                self.job(Job::Apps);
                self.open(View::Start, key, self.items[0].x, 10.0);
            }
            "quick" => {
                self.info.battery = self.stats.battery;
                self.info.net = sys::network_name();
                self.info.dark = sys::dark_mode();
                self.job(Job::Radios);
                self.job(Job::Brightness(self.middle()));
                self.open(View::Quick, key, mid(Hit::Net), 10.0);
            }
            "clip" => {
                self.info.clips = None;
                self.info.clips_loaded = false;
                self.open(View::Clips, key, mid(Hit::Clip), 10.0);
                self.job(Job::Clips); // Windows answers only the program in front
            }
            "main" => {
                let x = mid(Hit::Gear);
                self.main_menu(x);
            }
            "timer" => self.open(View::Timer, key, mid(Hit::Timer), 10.0),
            "sound" => self.open_sound(key, mid(Hit::Mute)),
            "tray" => {
                let rest = self.trays[self.front()..].to_vec();
                self.open(View::Tray(rest), key, mid(Hit::Tray), 10.0);
            }
            _ => {
                self.info.notes_loaded = false;
                self.job(Job::Notes);
                self.open(View::Calendar, key, mid(Hit::Clock), 10.0);
            }
        }
    }

    /// Close and hand the keyboard back to the window that had it.
    fn dismiss(&mut self) {
        let ours = unsafe { GetForegroundWindow() } == self.panel.hwnd;
        self.panel.close();
        self.point();
        if ours && self.fg != 0 {
            unsafe {
                let _ = SetForegroundWindow(HWND(self.fg as _));
            }
        }
    }

    /// How many tray icons sit on the bar itself.
    fn front(&self) -> usize {
        self.trays.iter().filter(|t| t.front).count().min(6)
    }

    fn tray_changed(&mut self) {
        let old = self.trays.len();
        self.trays = tray::icons();
        self.trays.sort_by_key(|t| !t.front);
        self.dirty = true;
        if self.panel.is_open() && self.panel.key == "tray" {
            let rest: Vec<_> = self.trays[self.front()..].to_vec();
            if rest.is_empty() || old != self.trays.len() {
                self.panel.close();
            } else {
                self.panel.view = View::Tray(rest);
                self.panel.dirty = true;
            }
        }
    }

    /// Settings were saved, perhaps by the bar on another monitor.
    fn reload(&mut self) {
        let old_opts = std::mem::replace(&mut self.cfg, Config::load()).opts;
        let mut old: Vec<Item> = self.items.drain(1..).collect();
        for p in &self.cfg.pins {
            let i = match old.iter().position(|i| i.id.same(&p.id)) {
                Some(k) => old.remove(k),
                None => Bar::item(p.id.clone(), p.name.clone(), p.launch.clone(), true),
            };
            self.items.push(Item { pinned: true, ..i });
        }
        self.items.extend(old.into_iter().map(|i| Item { pinned: false, ..i }));
        if let Some(l) = &self.cfg.start {
            self.info.start = l.clone();
        }
        self.panel.dirty = true;
        self.peek = None;
        self.mode = window_mode(&self.cfg);
        self.clock = sys::clock(self.cfg.opts.on(Opt::Seconds));
        self.info.opts = self.cfg.opts.clone();
        self.rescan();
        let moved = |o| old_opts.get(o) != self.cfg.opts.get(o);
        if moved(Opt::AnySound) {
            queue_all(Event::Media);
        }
        if moved(Opt::Size) || moved(Opt::AutoHide) || moved(Opt::Edge) {
            self.place();
        } else if self.replacing() != self.held && !self.hwnd.is_invalid() {
            self.apply_replace();
        }
    }

    /// Writes new settings; every bar, this one too, then sees what changed.
    fn save_opts(&mut self, new: opts::Opts) {
        let old = std::mem::replace(&mut self.cfg.opts, new);
        self.cfg.save();
        self.cfg.opts = old;
        queue_all(Event::Config);
    }

    fn settings_state(&mut self) {
        self.info.opts = self.cfg.opts.clone();
        self.info.general = [self.cfg.replace && MAY_REPLACE.load(Relaxed), self.cfg.everywhere, sys::autostart()];
        self.panel.dirty = true;
    }

    fn read_devices(&mut self) {
        if let Some(a) = &self.audio {
            (self.info.outs, self.info.mics) = (a.devices(false), a.devices(true));
            self.info.mixer = a.apps();
        }
        self.panel.dirty = true;
    }

    fn open_sound(&mut self, key: &str, x: f32) {
        self.read_devices();
        let rows = self.info.outs.len().max(1) + self.info.mics.len().max(1) + self.info.mixer.len() + 1;
        self.open(View::Sound(rows), key, x, 10.0);
    }

    fn open_networks(&mut self) {
        self.info.nets = None;
        self.info.nets_loaded = false;
        self.job(Job::Nets);
        let x = self.lay.widgets.iter().find(|w| w.0 == Hit::Net).map_or(0.0, |w| w.1.x + w.1.w / 2.0);
        self.open(View::Networks, "quick", x, 10.0);
    }

    fn join(&mut self, ssid: &str) {
        let Some(n) = self.info.nets.iter().flatten().find(|n| n.ssid == ssid).cloned() else { return };
        if !n.known() && n.secure && self.panel.query.chars().count() < 8 {
            self.panel.status = "The password has at least 8 characters".into();
            return;
        }
        let pass = std::mem::take(&mut self.panel.query);
        self.panel.status.clear();
        self.panel.busy = Some(n.ssid.clone());
        self.job(Job::Join(n, pass));
    }

    fn open_preview(&mut self, i: usize) {
        let it = &self.items[i];
        let (wins, key, x) = (it.wins.iter().take(8).cloned().collect(), it.key(), it.x);
        self.open(View::Preview(wins), &key, x, 24.0);
    }

    fn work_done(&mut self) {
        for r in self.work.as_ref().map(|w| w.replies()).unwrap_or_default() {
            match r {
                Reply::Apps(a) => {
                    if !a.is_empty() {
                        self.info.apps = a;
                        // Installed something, or a day has passed?
                        let i = &self.info;
                        if self.panel.is_open() && !i.shelf.as_ref().is_some_and(|s| !s.old && i.apps.iter().all(|a| s.has(&a.target))) {
                            crate::shelf::refresh(i.start.clone(), Duration::from_secs(3));
                        }
                    }
                }
                Reply::Icon(k, m) => {
                    if self.panel.is_open() {
                        self.info.icons.insert(k, m);
                    }
                }
                Reply::Radios(w, b) => (self.info.wifi, self.info.bluetooth) = (w, b),
                Reply::Brightness(b) => self.info.bright = b,
                Reply::Hdr(h, w) => {
                    self.white = w;
                    self.dirty |= self.info.hdr != h;
                    self.info.hdr = h;
                }
                Reply::Clips(c) => {
                    self.info.clips_off = c.as_ref().is_err_and(|off| *off);
                    (self.info.clips, self.info.clips_loaded) = (c.ok(), true);
                }
                Reply::ClipReady => {
                    self.dismiss();
                    self.paste_at = Some(Instant::now() + Duration::from_millis(160));
                }
                Reply::Nets(n) => (self.info.nets, self.info.nets_loaded) = (n, true),
                Reply::Joined(ssid, ok) => {
                    self.panel.busy = None;
                    if ok {
                        self.panel.pick = None;
                        self.info.net = ssid;
                    } else {
                        self.panel.status = "Couldn't connect. Check the password and try again.".into();
                    }
                }
                Reply::Notes(n) => (self.info.notes, self.info.notes_loaded) = (n, true),
            }
            self.panel.dirty = true;
        }
    }

    fn panel_event(&mut self, e: PanelEvent) -> bool {
        self.panel.dirty = true;
        match e {
            PanelEvent::Move(x, y) => {
                let (r, _) = self.panel.glass_at();
                let m = 18.0 * self.panel.s;
                glow::follow(r.left as f32 - m + x, r.top as f32 - m + y);
                self.panel.cursor = Some((x, y));
                self.unpeek = None;
                let held = self.panel.pressed.clone();
                self.slide(&held, x);
            }
            PanelEvent::Leave => {
                self.panel.cursor = None;
                if self.panel.is_preview() {
                    self.unpeek = Some(Instant::now() + Duration::from_millis(320));
                }
            }
            PanelEvent::Down(x, y) => {
                self.panel.cursor = Some((x, y));
                self.panel.pressed = self.panel.hit(x, y);
                if self.panel.pressed != Act::None {
                    glow::press(self.panel_spot(x, y));
                }
                let held = self.panel.pressed.clone();
                self.slide(&held, x);
            }
            PanelEvent::Up(x, y) => {
                let was = std::mem::replace(&mut self.panel.pressed, Act::None);
                if was == Act::GlowLevel {
                    self.save_opts(self.cfg.opts.clone()); // once, not at every step
                }
                if was != Act::None && was == self.panel.hit(x, y) {
                    let key = self.panel.key.clone();
                    let more = self.act(was);
                    // Closed, or replaced by another panel: the light goes with it.
                    glow::release(!self.panel.is_open() || self.panel.key != key);
                    return more;
                }
                glow::release(false);
            }
            PanelEvent::Right(x, y) => {
                if let Act::Tray(k) = self.panel.hit(x, y) {
                    tray::press(k, tray::Press::Right);
                    self.panel.close();
                    return true;
                }
                if let (true, Act::Run(t)) = (self.panel.key == "start", self.panel.hit(x, y)) {
                    if t.starts_with("shell:") || t.ends_with(".lnk") {
                        return self.act(Act::StartPin(t));
                    }
                }
            }
            PanelEvent::Wheel(d) => match self.panel.view {
                View::Quick => {
                    let v = self.vol.t + d * 0.02;
                    self.set_volume(v);
                    self.info.vol = self.vol.t;
                }
                _ => self.panel.wheel(d),
            },
            PanelEvent::Key(k) => match k {
                0x1B => self.dismiss(),
                0x0D => {
                    if let (View::Networks, Some(s)) = (&self.panel.view, self.panel.pick.clone()) {
                        self.join(&s);
                        return true;
                    }
                    let a = self.panel.enter();
                    return self.act(a);
                }
                0x26 => self.panel.arrow(-1),
                0x28 => self.panel.arrow(1),
                _ => {}
            },
            PanelEvent::Char(c) => {
                if matches!(self.panel.view, View::Start | View::Networks) {
                    self.panel.typed(c);
                }
            }
            PanelEvent::Blur => {
                // Switching panels hides the old one first; ignore that echo.
                let ours = unsafe { GetForegroundWindow() } == self.panel.hwnd;
                if !ours && !self.panel.is_preview() {
                    self.panel.close();
                }
            }
        }
        true
    }

    /// Dragging one of the sliders in Quick Settings.
    fn slide(&mut self, a: &Act, x: f32) {
        let Some(v) = self.panel.along(a, x) else { return };
        match a {
            Act::Volume => {
                self.set_volume(v);
                (self.info.vol, self.info.muted) = (v, false);
            }
            Act::AppVol(exe) => {
                if let Some(a) = &self.audio {
                    a.app_volume(exe, |_| v);
                }
                if let Some(m) = self.info.mixer.iter_mut().find(|m| m.0 == *exe) {
                    m.2 = v;
                }
            }
            Act::GlowLevel => {
                self.cfg.opts.set(Opt::Glow, (v * 100.0).round() as u8);
                self.info.opts = self.cfg.opts.clone();
                // Shows what the setting means while it is dragged.
                if let (true, Some((x, y))) = (self.motion, self.panel.cursor) {
                    glow::retune(self.panel_spot(x, y));
                }
            }
            Act::Bright => {
                self.info.bright = Some(v);
                self.job(Job::SetBrightness(v, self.middle()));
            }
            _ => {}
        }
    }

    /// Returns false to quit.
    fn act(&mut self, a: Act) -> bool {
        let system = |args: &[&str]| {
            let _ = std::process::Command::new("shutdown.exe").args(args).spawn();
        };
        match a {
            // These leave the panel open
            Act::None | Act::Volume | Act::Bright | Act::AppVol(_) | Act::GlowLevel => return true,
            Act::Set(o, v) => {
                let mut new = self.cfg.opts.clone();
                new.set(o, v);
                self.save_opts(new);
                return true;
            }
            Act::Clip(id) => {
                self.job(Job::UseClip(id));
                return true;
            }
            Act::DropClip(id) => {
                self.job(Job::DropClip(id));
                return true;
            }
            Act::ClearClips => {
                self.job(Job::ClearClips);
                return true;
            }
            Act::Timer(n) => {
                match n {
                    1.. => timer::start(n as u32),
                    0 => timer::pause(),
                    -1 => timer::add_minute(),
                    _ => timer::cancel(),
                }
                queue_all(Event::Repaint);
                return true;
            }
            Act::Defaults => {
                let mut new = opts::Opts::default();
                new.set(Opt::AutoUpdate, self.cfg.opts.get(Opt::AutoUpdate) as u8);
                self.save_opts(new);
                return true;
            }
            Act::Update => {
                crate::update::begin(true);
                return true;
            }
            Act::Tab(t) => {
                self.panel.tab = t;
                self.panel.scroll = Spring::default();
                return true;
            }
            Act::Settings => {
                self.settings_state();
                let x = self.lay.dock.x + (self.lay.dock.w + self.lay.ctl.w) / 2.0;
                self.open(View::Settings, "settings", x, 24.0);
                return true;
            }
            Act::ToggleAuto => {
                sys::set_autostart(!sys::autostart());
                self.settings_state();
                return true;
            }
            Act::ToggleReplace => {
                self.cfg.replace = !self.replacing();
                MAY_REPLACE.store(true, Relaxed);
                self.cfg.save();
                queue_all(Event::Config);
                self.settings_state();
                return true;
            }
            Act::Mute => {
                if let Some(a) = &self.audio {
                    a.toggle_mute();
                }
                return true;
            }
            Act::Wifi | Act::Bluetooth => {
                let wifi = a == Act::Wifi;
                let r = if wifi { &mut self.info.wifi } else { &mut self.info.bluetooth };
                if let Some(on) = r {
                    *on = !*on;
                    let on = *on;
                    self.job(Job::Radio(wifi, on));
                }
                return true;
            }
            Act::Dark => {
                self.info.dark = !self.info.dark;
                sys::set_dark_mode(self.info.dark);
                return true;
            }
            Act::Month(d) => {
                self.panel.month += d;
                return true;
            }
            Act::Dismiss(id) => {
                self.job(Job::Dismiss(id));
                return true;
            }
            Act::ClearNotes => {
                self.job(Job::ClearNotes);
                return true;
            }
            Act::Tray(k) => {
                tray::press(k, tray::Press::Left);
                self.panel.close();
                return true;
            }
            Act::Sound => {
                let x = self.lay.widgets.iter().find(|w| w.0 == Hit::Net).map_or(0.0, |w| w.1.x + w.1.w / 2.0);
                self.open_sound("quick", x);
                return true;
            }
            Act::Device(id) => {
                // The list updates when Windows reports the change.
                self.panel.status = if audio::choose(&id) { String::new() } else { "Windows didn't allow that change".into() };
                return true;
            }
            Act::Networks => {
                self.open_networks();
                return true;
            }
            Act::Back => {
                self.panel.key.clear();
                self.toggle("quick");
                return true;
            }
            Act::Pick(s) => {
                let p = &mut self.panel;
                p.pick = if p.pick.as_ref() == Some(&s) { None } else { Some(s) };
                p.query.clear();
                p.status.clear();
                p.reveal = false;
                return true;
            }
            Act::Join(s) => {
                self.join(&s);
                return true;
            }
            Act::Leave => {
                self.job(Job::Leave);
                return true;
            }
            Act::Reveal => {
                self.panel.reveal ^= true;
                return true;
            }
            Act::Power => {
                self.panel.power ^= true;
                return true;
            }
            Act::StartPin(t) => {
                let l = &mut self.info.start;
                match l.iter().position(|p| p.eq_ignore_ascii_case(&t)) {
                    Some(i) => {
                        l.remove(i);
                    }
                    None => l.push(t),
                }
                self.cfg.start = Some(l.clone());
                self.cfg.save();
                queue_all(Event::Config);
                return true;
            }
            Act::CloseWin(w) => {
                close_window(w);
                return true;
            }
            _ => {}
        }
        // The rest finish the panel.
        if !matches!(a, Act::Focus(_)) {
            self.dismiss();
        }
        self.panel.close();
        match a {
            Act::Run(t) => apps::launch(&t),
            Act::Exec(f, args, dir) => apps::exec(&f, &args, &dir),
            Act::Focus(w) => self.activate(w),
            Act::Key(c) => sys::win_key(Some(c)),
            Act::Pin | Act::CloseAll => {
                let Some(i) = self.items.iter().skip(1).position(|i| i.id.same(&self.menu_for)) else { return true };
                let it = &mut self.items[i + 1];
                if a == Act::Pin {
                    it.pinned ^= true;
                    self.save_pins();
                    self.rescan();
                } else {
                    it.wins.iter().for_each(|w| close_window(w.0));
                }
            }
            Act::Rest => rest::start(self.mon),
            Act::EndTask => {
                let it = self.items.iter().skip(1).find(|i| i.id.same(&self.menu_for) && !i.wins.is_empty());
                it.iter().for_each(|i| i.wins.iter().for_each(|w| sys::end_task(w.0)));
            }
            Act::ToggleAll => {
                self.cfg.everywhere ^= true;
                self.cfg.save();
                queue_all(Event::Rebuild);
            }
            Act::Lock => apps::exec("rundll32.exe", "user32.dll,LockWorkStation", ""),
            Act::Sleep => unsafe {
                let _ = windows::Win32::System::Power::SetSuspendState(false, false, false);
            },
            Act::Restart => system(&["/r", "/t", "0"]),
            Act::Shutdown => system(&["/s", "/t", "0"]),
            Act::Quit => return false,
            _ => {}
        }
        true
    }

    fn menu(&mut self, x: f32, y: f32) {
        self.glow(x, y);
        glow::release(false);
        let item = |label: &str, g: char, act: Act| Entry::Item { label: label.into(), icon: Icon::Glyph(g), act, on: false };
        let mut v = vec![];
        let hit = self.hit(x, y);
        if let Hit::TrayIcon(k) = hit {
            tray::press(k, tray::Press::Right);
            return;
        }
        if let Hit::Dock(i @ 1..) = hit {
            let it = &self.items[i];
            // The shell's own AUMID spelling is in the launch path, if any.
            let aumid = it.launch.strip_prefix(r"shell:AppsFolder\").unwrap_or(&it.id.aumid);
            for g in jump::load(aumid, &it.id.exe) {
                v.push(Entry::Head(g.name));
                for j in g.items {
                    v.push(Entry::Item { label: j.label, icon: Icon::File(j.icon), act: Act::Exec(j.file, j.args, j.dir), on: false });
                }
            }
            if !v.is_empty() {
                v.push(Entry::Line);
            }
            if it.wins.len() > 1 {
                v.push(Entry::Head("Windows".into()));
                for w in it.wins.iter().take(8) {
                    v.push(Entry::Item { label: w.1.clone(), icon: Icon::Glyph('\u{E737}'), act: Act::Focus(w.0), on: w.0 == self.fg });
                }
                v.push(Entry::Line);
            }
            v.push(Entry::Item { label: it.name.clone(), icon: Icon::File(it.launch.clone()), act: Act::Run(it.launch.clone()), on: false });
            let pinned = self.items.iter().any(|i| i.pinned && i.id.same(&it.id));
            v.push(if pinned { item("Unpin from bar", '\u{E77A}', Act::Pin) } else { item("Pin to bar", '\u{E718}', Act::Pin) });
            match it.wins.len() {
                0 => {}
                1 => v.push(item("Close window", '\u{E8BB}', Act::CloseAll)),
                _ => v.push(item("Close all windows", '\u{E8BB}', Act::CloseAll)),
            }
            // Explorer is the desktop itself, and store apps share a host.
            let own = !it.id.exe.is_empty() && !it.id.exe.ends_with(r"\explorer.exe");
            if self.cfg.opts.on(Opt::EndTask) && own && !it.wins.is_empty() {
                v.push(item("End task", '\u{E71A}', Act::EndTask));
            }
            self.menu_for = it.id.clone();
            let ax = it.x;
            self.open(View::Menu(v), "menu", ax, 10.0);
        } else {
            self.main_menu(x);
        }
    }

    /// LiquidBar's own menu: from its button, or a right click on free space.
    fn main_menu(&mut self, x: f32) {
        let item = |label: &str, g: char, act: Act| Entry::Item { label: label.into(), icon: Icon::Glyph(g), act, on: false };
        self.settings_state();
        let v = vec![
            item("LiquidBar settings", '\u{E771}', Act::Settings),
            Entry::Startup,
            Entry::Line,
            Entry::Head("Screen".into()),
            item("Rest this screen", '\u{E708}', Act::Rest),
            Entry::Line,
            item("Task Manager", '\u{E9D9}', Act::Run("taskmgr.exe".into())),
            item("Show desktop", '\u{E8FC}', Act::Key('D')),
            item("Windows settings", '\u{E713}', Act::Run("ms-settings:".into())),
            Entry::Line,
            item("Quit LiquidBar", '\u{E711}', Act::Quit),
        ];
        self.open(View::Menu(v), "main", x, 10.0);
    }

    /// Tell the window procedure where each window's icon is, for the
    /// minimise and restore animations.
    fn publish(&mut self) {
        let s = self.s;
        let o = self.origin;
        let r = |x: f32| {
            let d = (36.0 * s) as i32;
            let (cx, cy, h) = (o.x + x as i32, if self.top() { o.y + d } else { o.y + self.canvas.h - d }, (17.0 * s) as i32);
            RECT { left: cx - h, top: cy - h, right: cx + h, bottom: cy + h }
        };
        let d = self.lay.dock;
        let mut v = vec![(0, r(d.x + d.w - 30.0 * s))];
        for i in &self.items {
            v.extend(i.wins.iter().map(|w| (w.0, r(i.x))));
        }
        if v != self.sent {
            self.sent = v.clone();
            crate::set_targets(self.mon, v);
        }
        if self.primary {
            let place = |w: &(Hit, Rc4)| match w.0 {
                Hit::TrayIcon(k) => {
                    let (x, y) = (o.x + w.1.x as i32, o.y + w.1.y as i32);
                    Some((k, RECT { left: x, top: y, right: x + w.1.w as i32, bottom: y + w.1.h as i32 }))
                }
                _ => None,
            };
            let mut v: Vec<_> = self.lay.widgets.iter().filter_map(place).collect();
            if let Some((_, a)) = self.lay.widgets.iter().find(|w| w.0 == Hit::Tray) {
                let (x, y) = (o.x + a.x as i32, o.y + a.y as i32);
                let r = RECT { left: x, top: y, right: x + a.w as i32, bottom: y + a.h as i32 };
                v.extend(self.trays.iter().skip(v.len()).map(|t| (t.key, r)));
            }
            tray::set_rects(v);
        }
    }

    // ---- frame -----------------------------------------------------------

    /// Advances everything by `dt` and returns how long the loop may sleep.
    pub fn frame(&mut self, dt: f32) -> Duration {
        let now = Instant::now();
        let mut dt = dt;
        if !self.hwnd.is_invalid() {
            // Every mouse message wakes us; nobody sees more frames than the
            // display shows.
            let since = now - self.framed;
            if since < self.pace {
                return self.pace - since;
            }
            (self.framed, dt) = (now, since.as_secs_f32());
        }
        if self.hidden && now >= self.next_tick {
            // Asleep during a game: once a second, see whether it is over.
            self.next_tick = now + Duration::from_secs(1);
            self.check_fullscreen();
        }
        if self.hidden {
            self.panel.close();
            self.panel.step(1.0, &mut self.info, &mut self.text);
            return Duration::from_secs(1);
        }
        if self.scan_at.is_some_and(|t| now >= t) {
            self.rescan();
        }
        if now >= self.next_tick {
            self.next_tick = now + Duration::from_secs(1);
            self.tick();
        }
        if self.over_until.is_some_and(|t| now >= t) {
            self.check_fullscreen();
        }
        let stay = self.cursor.is_some() || self.pressed != Hit::None || self.panel.is_open() || self.over_until.is_some()
            || self.items.iter().any(|i| i.alert)
            || self.leave_at.is_some_and(|t| now < t);
        if stay {
            self.used = now;
        }
        let care = self.care();
        let limit = if care { [0, 60, 300, 600][self.cfg.opts.get(Opt::IdleHide).min(3)] } else { 0 };
        let idle = limit > 0 && !self.panel.is_open() && sys::idle() >= limit;
        self.away = self.cfg.opts.on(Opt::AutoHide) && !stay || idle;
        let faint = care && self.cfg.opts.on(Opt::Dim) && self.used.elapsed() > Duration::from_secs(20);
        self.dim.t = if faint { 0.42 } else { 1.0 };
        if self.paste_at.is_some_and(|t| now >= t) {
            self.paste_at = None;
            // Only into the window the panel was opened from.
            if unsafe { GetForegroundWindow() }.0 as isize == self.fg {
                sys::paste();
            }
        }
        if let Some((i, _)) = self.drag.filter(|d| now >= d.1) {
            self.drag = Some((i, now + Duration::from_secs(1 << 20)));
            if let Some(it) = self.items.get(i) {
                let w = it.wins.iter().find(|w| w.0 == self.fg).or(it.wins.first());
                w.iter().for_each(|w| sys::raise(w.0));
            }
        }
        self.rise.t = !self.away as i32 as f32;
        if let Some((i, _)) = self.peek.filter(|p| now >= p.1) {
            self.peek = self.peek.map(|p| (p.0, now + Duration::from_secs(1 << 20))); // once per hover
            let up = self.panel.is_preview() && self.items.get(i).is_some_and(|i| i.key() == self.panel.key);
            if i < self.items.len() && !up {
                self.open_preview(i);
            }
        }
        if self.unpeek.is_some_and(|t| now >= t) {
            self.unpeek = None;
            if self.panel.is_preview() && self.panel.cursor.is_none() {
                self.panel.close();
            }
        }

        let playing = self.now.as_ref().is_some_and(|n| n.playing);
        let linger = self.paused_at.is_some_and(|t| t.elapsed().as_secs() < 6) || self.expand.t > 0.0 && !self.gone;
        let show = self.now.is_some() && (playing || linger) && self.cfg.opts.on(Opt::Island);
        if !show && self.present.t > 0.0 && self.expand.t > 0.0 {
            self.expand.t = 0.0;
        }
        let using = !self.uses.is_empty() && self.cfg.opts.on(Opt::Alerts);
        self.present.t = (show || using) as i32 as f32;
        if show || using {
            self.solo = !show;
            if self.solo {
                self.expand.t = 0.0;
            }
            self.alert.t = self.solo as i32 as f32;
            if self.present.x < 0.05 {
                self.alert = Spring::at(self.alert.t);
            }
        }

        // After a sleep the first step must not leap ahead.
        dt = dt.min(0.020);
        if !self.motion {
            dt = 1.0; // "Animation effects" is off in Windows: snap into place
        }
        let mut go = false;
        let panel = self.panel.step(dt, &mut self.info, &mut self.text);
        self.want_icons();
        for (sp, k, c) in [
            (&mut self.mag, 420.0, 34.0),
            (&mut self.glow, 200.0, 28.0),
            (&mut self.rise, 130.0, 17.0),
            (&mut self.present, 210.0, 21.0),
            (&mut self.expand, 300.0, 27.0),
            (&mut self.alert, 260.0, 30.0),
            (&mut self.flare, 7.0, 5.3),
            (&mut self.vol, 700.0, 48.0),
            (&mut self.dim, 60.0, 15.0),
            (&mut self.grip, 420.0, 26.0),
            (&mut self.tip, 460.0, 34.0),
        ] {
            go |= sp.step(dt, k, c);
        }
        for i in &mut self.items {
            go |= i.grow.step(dt, 260.0, 24.0);
            go |= i.active.step(dt, 300.0, 28.0);
            go |= i.hop.step(dt, 420.0, 17.0);
            go |= i.shift.step(dt, 380.0, 32.0);
        }
        let n = self.items.len();
        self.items.retain(|i| i.grow.t > 0.0 || i.grow.x > 0.02);
        if n != self.items.len() {
            self.pressed = Hit::None;
            self.dirty = true;
        }
        if let Some((x, _)) = self.cursor {
            let d = x - self.mx;
            if d != 0.0 {
                self.mx = if d.abs() < 0.3 { x } else { self.mx + d * (1.0 - (-dt * 38.0).exp()) };
                go = true;
            }
        }

        if self.away && !go && self.rise.x == 0.0 {
            self.dirty = false; // out of sight, nothing to draw
        }
        if go || self.dirty {
            self.dirty = false;
            self.paint();
            if go {
                // Panes move under a still cursor, so look again what it is over.
                if let Some((x, y)) = self.cursor {
                    if self.hit(x, y) != self.hot {
                        self.point();
                    }
                }
            }
        }
        // Nothing decorative runs while a game has another monitor.
        let audible = playing && self.present.x > 0.9 && !self.away && !GAME.load(Relaxed);
        if audible && now >= self.eq_next {
            self.eq_next = now + Duration::from_millis(40);
            self.equalise();
        }
        if go || panel || self.dirty || self.panel.dirty && self.panel.is_open() {
            self.pace
        } else {
            let mut until = self.next_tick;
            if idle {
                until = until.min(now + Duration::from_millis(200)); // come back promptly
            }
            if audible {
                until = until.min(self.eq_next);
            }
            if let Some(t) = self.scan_at {
                until = until.min(t);
            }
            for t in [self.paste_at, self.drag.map(|d| d.1), self.peek.map(|p| p.1), self.unpeek, self.over_until, self.leave_at.filter(|t| *t > now && self.cfg.opts.on(Opt::AutoHide))].into_iter().flatten() {
                until = until.min(t);
            }
            until.saturating_duration_since(now)
        }
    }

    /// Once a second.
    fn tick(&mut self) {
        self.ticks += 1;
        let c = sys::clock(self.cfg.opts.on(Opt::Seconds));
        if self.cfg.opts.on(Opt::Speed) {
            let (n, dt) = (sys::traffic(), self.speed.1.elapsed().as_secs_f32().max(0.1));
            let (o, first) = (self.speed.0, self.speed.0 == (0, 0));
            let per = |a: u64, b: u64| if first { 0.0 } else { a.saturating_sub(b) as f32 / dt };
            self.speed = (n, Instant::now(), per(n.0, o.0), per(n.1, o.1));
            self.dirty = true;
        }
        if c != self.clock {
            self.clock = c;
            self.dirty = true;
        }
        if self.ticks % 2 == 0 {
            let old = ((self.stats.cpu * 50.0) as i32, (self.stats.mem * 50.0) as i32, self.stats.battery);
            self.stats.update();
            self.dirty |= old != ((self.stats.cpu * 50.0) as i32, (self.stats.mem * 50.0) as i32, self.stats.battery);
            if matches!(self.hot, Hit::Task | Hit::Battery) {
                self.point();
            }
        }
        if self.mode != 0 && self.ticks % 2 == 0 {
            self.scan_soon(); // windows may have moved to another monitor
        }
        if self.ticks % 10 == 0 {
            self.job(Job::Hdr(self.device.clone()));
            let n = sys::network_glyph();
            self.dirty |= n != self.net;
            self.net = n;
        }
        self.dirty |= self.expand.t > 0.0; // progress bar
        if timer::state().is_some() {
            self.dirty = true;
            self.panel.dirty |= matches!(self.panel.view, View::Timer);
        }
        // Wander a few pixels, too slowly to notice, so no edge stays put.
        let goal = if self.care() && self.cfg.opts.on(Opt::Drift) {
            let t = self.ticks as f32;
            let swing = |every: f32| 1.0 - ((t / every) % 2.0 - 1.0).abs();
            (swing(400.0), swing(170.0))
        } else {
            (0.5, 0.0)
        };
        if self.cursor.is_none() && !self.panel.is_open() {
            let px = |d: (f32, f32)| ((d.0 * 20.0 * self.s) as i32, (d.1 * 4.0 * self.s) as i32);
            self.dirty |= px(goal) != px(self.drift);
            self.drift = goal;
        }
        self.check_fullscreen();
        // Explorer brings its taskbar back now and then.
        if self.replacing() && !self.hwnd.is_invalid() && sys::tray_visible(self.mon) {
            sys::show_tray(self.mon, false);
        }
        if self.ticks % 5 == 0 && wic::wallpaper_id(self.mon) != self.paper {
            self.load_backdrop();
        }
    }

    // ---- layout ----------------------------------------------------------

    /// Width of an icon cell, and of the name beside it if names are shown.
    fn cells(&self) -> (f32, f32) {
        // Shrink rather than run off a small screen.
        let n: f32 = self.items.iter().map(|i| i.grow.x).sum();
        let ctl = self.ctl_w.max(300.0 * self.s);
        let cw = self.canvas.w as f32;
        let room = if self.cfg.opts.get(Opt::Align) == 3 { cw - 2.0 * ctl - 60.0 * self.s } else { cw - ctl - 280.0 * self.s };
        let slot = (46.0 * self.s).min(room / n.max(1.0));
        let open = self.items.iter().filter(|i| !i.wins.is_empty()).count().max(1) as f32;
        let label = if self.cfg.opts.on(Opt::Labels) { ((room - n * slot) / open).clamp(0.0, 124.0 * self.s) } else { 0.0 };
        (slot, if label < 30.0 * self.s { 0.0 } else { label })
    }

    fn slot(&self) -> f32 {
        self.cells().0
    }

    fn layout(&mut self) {
        let s = self.s;
        let (cw, ch) = (self.canvas.w as f32, self.canvas.h as f32);
        let (slot, label) = self.cells();
        let opt = self.cfg.opts.clone();
        let on = |o: Opt| opt.on(o);
        let (gap, pad) = (10.0 * s, 8.0 * s);
        let pill_h = 54.0 * s;
        let top = self.top();
        let (wx, wy) = ((self.drift.0 * 20.0 * s).floor(), (self.drift.1 * 4.0 * s).floor());
        let out = 7.0 * s + wy - (1.0 - self.rise.x) * 90.0 * s;
        let pill_y = if top { out } else { ch - out - pill_h };

        // Right-hand pane, left to right.
        let clock_w = {
            let a = self.text.get(&self.clock.0, 13.0 * s, 600, 200.0 * s).w;
            let b = if on(Opt::Date) { self.text.get(&self.clock.1, 11.0 * s, 400, 200.0 * s).w } else { 0 };
            a.max(b) as f32 + 20.0 * s
        };
        let mut parts = vec![];
        for (o, h) in [(Opt::Search, Hit::Search), (Opt::TaskView, Hit::TaskView), (Opt::Widgets, Hit::Widgets), (Opt::Clip, Hit::Clip)] {
            if on(o) {
                parts.push((h, 36.0 * s));
            }
        }
        if on(Opt::Timer) {
            parts.push((Hit::Timer, if timer::state().is_some() { 62.0 } else { 36.0 } * s));
        }
        if on(Opt::Volume) {
            parts.extend([(Hit::Mute, 34.0 * s), (Hit::Slider, 128.0 * s)]);
        }
        if on(Opt::Tray) && self.trays.len() > self.front() {
            parts.push((Hit::Tray, 28.0 * s));
        }
        if on(Opt::Tray) {
            parts.extend(self.trays.iter().take(self.front()).map(|t| (Hit::TrayIcon(t.key), 32.0 * s)));
        }
        if on(Opt::Speed) {
            parts.push((Hit::Speed, 82.0 * s));
        }
        if on(Opt::Net) {
            parts.push((Hit::Net, 36.0 * s));
        }
        if on(Opt::Battery) && self.stats.battery.is_some() {
            parts.push((Hit::Battery, 48.0 * s));
        }
        if on(Opt::Hdr) && self.info.hdr.is_some() {
            parts.push((Hit::Hdr, 50.0 * s));
        }
        for (o, h, w) in [(Opt::Rest, Hit::Rest, 36.0 * s), (Opt::Awake, Hit::Awake, 36.0 * s), (Opt::Task, Hit::Task, 40.0 * s), (Opt::Clock, Hit::Clock, clock_w), (Opt::Gear, Hit::Gear, 36.0 * s), (Opt::Desktop, Hit::Desktop, 18.0 * s)] {
            if on(o) {
                parts.push((h, w));
            }
        }
        let ctl_w: f32 = if parts.is_empty() { 0.0 } else { parts.iter().map(|p| p.1).sum::<f32>() + 16.0 * s };
        let gap = if parts.is_empty() { 0.0 } else { gap };

        self.ctl_w = ctl_w;
        let cell = |i: &Item| (slot + if i.wins.is_empty() { 0.0 } else { label }) * i.grow.x;
        let dock_w = 2.0 * pad + self.items.iter().map(cell).sum::<f32>();
        let (align, edge) = (opt.get(Opt::Align), 10.0 * s);
        let left = match align {
            0 => edge,
            2 => cw - edge - ctl_w - gap - dock_w,
            3 => (cw - dock_w) / 2.0,
            _ => (cw - dock_w - gap - ctl_w) / 2.0,
        };
        // Wandering: outwards from an edge, or to both sides of the middle.
        let still = !self.care() || !on(Opt::Drift);
        let shift = move |a: usize| match a {
            _ if still => 0.0,
            0 => wx,
            2 => -wx,
            _ => wx - (10.0 * s).floor(),
        };
        let left = left + shift(align);
        // Names beside the icons and swelling icons do not mix.
        let zoom = if label > 0.0 { 0.25 } else { [0.0, 0.45, 1.0][opt.get(Opt::Hover).min(2)] };

        // Magnify around the cursor. The point under the cursor is held still,
        // so the icon you aim at never slides away from you.
        let (mx, mag) = (self.mx, self.mag.x.max(0.0));
        let (mut b, mut d) = (left + pad, left + pad);
        let mut held = None;
        for i in &mut self.items {
            let bw = cell(i);
            let dist = ((mx - b - bw / 2.0) / (2.5 * slot)).abs().min(1.0);
            let k = (dist * std::f32::consts::FRAC_PI_2).cos().powi(2) * mag * zoom;
            i.scale = 1.0 + 0.5 * k;
            let dw = if label > 0.0 { bw } else { bw * (1.0 + 0.45 * k) };
            if held.is_none() && mx < b + bw {
                held = Some(d + ((mx - b) / bw.max(0.01)).max(0.0) * dw + (mx - b).min(0.0));
            }
            let icon = if i.wins.is_empty() { 1.0 } else { slot / (slot + label) };
            i.x = d + dw * icon / 2.0 + i.shift.x;
            (i.l, i.r) = (d + i.shift.x, d + dw + i.shift.x);
            b += bw;
            d += dw;
        }
        let slide = mx - held.unwrap_or(d + mx - b);
        for i in &mut self.items {
            i.x += slide;
            i.l += slide;
            i.r += slide;
        }
        let dock = Rc4 { x: left + slide, y: pill_y, w: d - left + pad, h: pill_h };
        let ctl_x = if align == 3 { (cw - edge - ctl_w + shift(2)).max(dock.x + dock.w + gap) } else { dock.x + dock.w + gap };
        let ctl = Rc4 { x: ctl_x, y: pill_y, w: ctl_w, h: pill_h };

        let mut widgets = vec![];
        let mut x = ctl.x + 8.0 * s;
        for (h, w) in parts {
            widgets.push((h, Rc4 { x, y: pill_y, w, h: pill_h }));
            x += w;
        }

        // The island starts as a bead inside the dock and swells outwards.
        let (p, e) = (self.present.x.max(0.0), self.expand.x.max(0.0));
        let n = sensors::kinds(&self.shown).len();
        let compact = 26.0 + 28.0 * n.max(1) as f32;
        let iw = lerp(lerp(26.0, lerp(226.0, compact, self.alert.x), p), 348.0, e) * s;
        let ih = lerp(lerp(26.0, 54.0, p), 150.0, e) * s;
        let bottom = pill_y + pill_h - (54.0 * s - lerp(26.0, 54.0, p.min(1.0)) * s) / 2.0;
        let right = dock.x - 10.0 * s + (1.0 - p) * 60.0 * s;
        // On a left-aligned bar there is only room on the other side.
        let ix = if align == 0 { ctl.x + ctl.w + 10.0 * s - (1.0 - p) * 60.0 * s } else { right - iw };
        let iy = if top { pill_y + (54.0 * s - lerp(26.0, 54.0, p.min(1.0)) * s) / 2.0 } else { bottom - ih };
        let island = Rc4 { x: ix, y: iy, w: iw, h: ih };
        if p > 0.5 {
            widgets.push((Hit::Island, island));
            if e > 0.6 && !self.solo {
                if self.using() {
                    widgets.push((Hit::Alert, Rc4 { x: island.x + 14.0 * s, y: island.y + 108.0 * s, w: (25.0 * n as f32 + 5.0) * s, h: 34.0 * s }));
                }
                let (cx, y) = (island.x + iw / 2.0, island.y + 108.0 * s);
                let b = |dx: f32, w: f32| Rc4 { x: cx + (dx - w / 2.0) * s, y, w: w * s, h: 34.0 * s };
                widgets.push((Hit::Play, b(0.0, 44.0)));
                if !self.now.as_ref().is_some_and(|n| n.plain) {
                    widgets.push((Hit::Prev, b(-54.0, 40.0)));
                    widgets.push((Hit::Next, b(54.0, 40.0)));
                }
                if self.now.as_ref().is_some_and(|n| n.dur > 1.0) {
                    widgets.push((Hit::Seek, Rc4 { x: island.x + 58.0 * s, y: island.y + 82.0 * s, w: iw - 116.0 * s, h: 24.0 * s }));
                }
            }
        }
        self.lay = Layout { pill_y, pill_h, dock, ctl, island, widgets };
    }

    // ---- painting --------------------------------------------------------

    fn paint(&mut self) {
        self.layout();
        let s = self.s;
        let tint = opts::TINTS.get(self.cfg.opts.get(Opt::Tint)).copied().flatten();
        let bright = tint.is_none() && self.back.lum > 0.66;
        let fg = if bright { Color(0.05, 0.06, 0.09, 1.0) } else { WHITE };
        let thick = [0.10, 0.24, 0.52, 0.84][self.cfg.opts.get(Opt::Glass).min(3)];
        let [tr, tg, tb] = tint.unwrap_or(if bright { [255.0; 3] } else { [18.0, 20.0, 28.0] });
        let base = [tr, tg, tb, if bright || tint.is_some() { thick + 0.08 } else { thick }];
        let round = [14.0, 22.0, 27.0][self.cfg.opts.get(Opt::Corners).min(2)] * s;
        let (dock, ctl, isl) = (self.lay.dock, self.lay.ctl, self.lay.island);
        let pane = |r: Rc4, rad: f32, tint| Pane { x: r.x, y: r.y, w: r.w, h: r.h, r: rad.min(r.h / 2.0).min(r.w / 2.0), tint };
        let mut panes = vec![pane(dock, round, base)];
        if ctl.w > 0.0 {
            panes.push(pane(ctl, round, base));
        }
        let p = self.present.x;
        if p > 0.02 {
            panes.push(pane(isl, lerp(27.0, 32.0, self.expand.x.clamp(0.0, 1.0)) * s, [4.0, 4.0, 7.0, 0.80]));
        }
        // Tooltip: a small bubble that inflates above whatever is hovered.
        let over = if self.pressed != Hit::None { self.pressed } else { self.hot };
        let t = self.tip.x.clamp(0.0, 1.1);
        let anchor = match over {
            Hit::Dock(i) => self.items.get(i).map(|i| i.x),
            h => self.lay.widgets.iter().find(|w| w.0 == h).map(|w| w.1.x + w.1.w / 2.0),
        };
        if let (Some(a), true) = (anchor, self.tip.t > 0.0) {
            self.tip_x = a;
        }
        let label = self.text.get(&self.tip_text, 12.0 * s, 500, 340.0 * s);
        let tw = label.w as f32 + 26.0 * s;
        let top = self.top();
        let tip_y = if top { self.lay.pill_y + self.lay.pill_h + 34.0 * s } else { self.lay.pill_y - 34.0 * s };
        // Clear of the opened player.
        let tip_y = match over {
            Hit::Alert if self.solo => tip_y,
            Hit::Alert if top => self.lay.island.y + self.lay.island.h + 24.0 * s,
            Hit::Alert => self.lay.island.y - 24.0 * s,
            _ => tip_y,
        };
        let tx = self.tip_x.clamp(tw / 2.0 + 4.0, (self.canvas.w as f32 - tw / 2.0 - 4.0).max(tw / 2.0 + 4.0));
        if t > 0.05 {
            let (w, h) = (tw * lerp(0.5, 1.0, t), 29.0 * s * t);
            let tint = if bright { [255.0, 255.0, 255.0, 0.62] } else { [16.0, 18.0, 26.0, 0.58] };
            panes.push(pane(Rc4 { x: tx - w / 2.0, y: tip_y - h / 2.0, w, h }, 99.0, tint));
        }

        // Bounds of this frame; only what changed is cleared and uploaded.
        let m = 20.0 * s;
        let x0 = panes.iter().map(|p| p.x).fold(f32::MAX, f32::min) - m;
        let x1 = panes.iter().map(|p| p.x + p.w).fold(0.0, f32::max) + m;
        let y0 = panes.iter().map(|p| p.y).fold(f32::MAX, f32::min).min(self.lay.pill_y - 24.0 * s) - m;
        let (cw, ch) = (self.canvas.w, self.canvas.h);
        let auto = self.cfg.opts.on(Opt::AutoHide);
        let (x0, x1) = if auto { (0.0, cw as f32) } else { (x0, x1) };
        let new = [(x0 as i32).clamp(0, cw), (y0 as i32).clamp(0, ch), (x1 as i32).clamp(0, cw), ch];
        // Against the top edge the same frame is upside down.
        let low = panes.iter().map(|p| p.y + p.h).fold(0.0, f32::max).max(self.lay.pill_y + self.lay.pill_h + 24.0 * s) + m;
        let new = if top { [new[0], 0, new[2], (low as i32).clamp(0, ch)] } else { new };
        let o = self.drawn;
        let all = [new[0].min(o[0]), new[1].min(o[1]), new[2].max(o[2]), new[3].max(o[3])];
        self.drawn = new;
        self.canvas.clear(all);

        let fuse = 26.0 * s * (1.0 - p).clamp(0.0, 1.0) * (p > 0.02) as i32 as f32;
        let edge = (RESERVED * s).ceil();
        let lid = Some((if top { edge } else { ch as f32 - edge }, top));
        let light = Light { cursor: self.cursor, glow: self.glow.x, lid };
        glass::draw(&mut self.canvas, &self.back, &panes, fuse, s, &light, &mut self.glass);

        if t > 0.4 {
            let a = smooth(0.6, 1.0, t);
            self.canvas.mask(&label, tx - label.w as f32 / 2.0, tip_y - label.h as f32 / 2.0, fg.a(a));
        }
        self.paint_dock(fg);
        self.paint_controls(fg, over);
        self.eq_rect = [0; 4];
        if p > 0.6 {
            self.paint_island(over);
            self.paint_alert();
        }
        if auto {
            // All but invisible, so the screen edge can feel the mouse.
            let from = if top { 0 } else { ((ch - 2) * cw) as usize };
            self.canvas.px()[from..from + 2 * cw as usize].iter_mut().filter(|p| **p >> 24 == 0).for_each(|p| *p = 0x0100_0000);
        }
        self.show(all);
        self.publish();
    }

    fn paint_dock(&mut self, fg: Color) {
        let s = self.s;
        let (slot, label) = self.cells();
        let (py, ph) = (self.lay.pill_y, self.lay.pill_h);
        // Icons lift away from the screen edge.
        let (up, dot) = if self.top() { (-1.0, py + 4.0 * s) } else { (1.0, py + ph - 7.5 * s) };
        let c = &mut self.canvas;
        for (n, i) in self.items.iter().enumerate() {
            let g = i.grow.x.clamp(0.0, 1.1);
            let held = if self.pressed == Hit::Dock(n) { 0.92 } else { 1.0 };
            let size = slot * 0.74 * i.scale * g * held;
            let cy = py + ph / 2.0 - up * (2.0 * s + (i.scale - 1.0) * 26.0 * s + i.hop.x * s);
            if i.active.x > 0.01 {
                let w = if label > 0.0 { i.r - i.l - 3.0 * s } else { slot * 0.94 };
                let x = if label > 0.0 { i.l + 1.5 * s } else { i.x - w / 2.0 };
                c.rrect(x, py + 4.0 * s, w, ph - 8.0 * s, 15.0 * s, fg.a(0.15 * i.active.x));
            }
            if n == 0 {
                // Four-pane Start mark
                let (k, g) = (size * 0.40, size * 0.045);
                let blue = [Color(0.42, 0.83, 1.0, 1.0), Color(0.30, 0.74, 1.0, 1.0), Color(0.22, 0.65, 0.98, 1.0), Color(0.12, 0.53, 0.94, 1.0)];
                for (q, col) in blue.into_iter().enumerate() {
                    let x = if q % 2 == 0 { i.x - g - k } else { i.x + g };
                    let y = if q < 2 { cy - g - k } else { cy + g };
                    c.rrect(x, y, k, k, k * 0.2, col);
                }
                continue;
            }
            match &i.icon {
                Some(m) => c.image(m, i.x - size / 2.0, cy - size / 2.0, size, 0.0, g.min(1.0)),
                None => {
                    c.rrect(i.x - size / 2.0, cy - size / 2.0, size, size, size * 0.24, fg.a(0.22));
                    let l = i.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                    let m = self.text.get(&l, 17.0 * s, 600, 60.0 * s);
                    c.mask(&m, i.x - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, fg);
                }
            }
            if let (true, Some(w)) = (label > 0.0, i.wins.first()) {
                let t = if i.solo != 0 || i.wins.len() == 1 { &w.1 } else { &i.name };
                let m = self.text.get(t, 12.0 * s, 500, label - 12.0 * s);
                c.mask(&m, i.x + slot * 0.5 - s, py + ph / 2.0 - m.h as f32 / 2.0 - s, fg.a(0.92 * g.min(1.0)));
            }
            if !i.wins.is_empty() {
                let many = if i.wins.len() > 1 { 5.0 } else { 0.0 };
                let w = (4.0 + many + 10.0 * i.active.x) * s;
                let col = if i.alert { Color(1.0, 0.62, 0.16, 1.0) } else { fg.a(0.55 + 0.4 * i.active.x) };
                c.rrect(i.x - w / 2.0, dot, w, 3.6 * s, 2.0 * s, col);
            }
        }
    }

    fn paint_controls(&mut self, fg: Color, over: Hit) {
        let s = self.s;
        let care = self.care();
        let cy = self.lay.pill_y + self.lay.pill_h / 2.0;
        let c = &mut self.canvas;
        for (h, r) in &self.lay.widgets {
            let mid = r.x + r.w / 2.0;
            let button = matches!(h, Hit::Gear | Hit::Clip | Hit::Timer | Hit::Rest | Hit::Search | Hit::TaskView | Hit::Widgets | Hit::Speed | Hit::Awake | Hit::Mute | Hit::Tray | Hit::TrayIcon(_) | Hit::Net | Hit::Battery | Hit::Task | Hit::Clock);
            if button && *h == over {
                let a = if self.pressed == *h { 0.26 } else { 0.14 };
                c.rrect(r.x + s, cy - 20.0 * s, r.w - 2.0 * s, 40.0 * s, 14.0 * s, fg.a(a));
            }
            match h {
                Hit::Timer if timer::state().is_some() => {
                    let (left, share, paused) = timer::state().unwrap_or_default();
                    let col = if left == 0 { Color(1.0, 0.62, 0.16, 1.0) } else if paused { fg.a(0.5) } else { fg };
                    c.ring(r.x + 13.0 * s, cy, 6.5 * s, 2.4 * s, 1.0, fg.a(0.2));
                    c.ring(r.x + 13.0 * s, cy, 6.5 * s, 2.4 * s, if left == 0 { 1.0 } else { share }, col);
                    let m = self.text.get(&if left == 0 { "Done".into() } else { timer::text(left) }, 12.0 * s, 600, 60.0 * s);
                    c.mask(&m, r.x + 24.0 * s, cy - m.h as f32 / 2.0, col);
                }
                Hit::Gear | Hit::Clip | Hit::Timer | Hit::Rest | Hit::Search | Hit::TaskView | Hit::Widgets => {
                    let g = match h {
                        Hit::Gear => '\u{E713}',
                        Hit::Search => '\u{E721}',
                        Hit::Clip => '\u{F0E3}',
                        Hit::Timer => '\u{E916}',
                        Hit::Rest => '\u{E708}',
                        Hit::TaskView => '\u{E7C4}',
                        _ => '\u{F246}',
                    };
                    let m = self.text.icon(g, 16.0 * s);
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, fg);
                }
                Hit::Speed => {
                    for (g, v, y) in [('\u{E74B}', self.speed.2, cy - 8.0 * s), ('\u{E74A}', self.speed.3, cy + 8.0 * s)] {
                        let i = self.text.icon(g, 9.0 * s);
                        c.mask(&i, r.x + 8.0 * s, y - i.h as f32 / 2.0, fg.a(0.6));
                        let t = self.text.get(&sys::rate(v), 11.0 * s, 500, 80.0 * s);
                        c.mask(&t, r.x + r.w - 7.0 * s - t.w as f32, y - t.h as f32 / 2.0, fg.a(0.92));
                    }
                }
                Hit::Awake => {
                    let on = AWAKE.load(Relaxed);
                    if on {
                        c.rrect(mid - 15.0 * s, cy - 15.0 * s, 30.0 * s, 30.0 * s, 15.0 * s, Color(1.0, 0.70, 0.24, 0.92));
                    }
                    let m = self.text.icon('\u{EC32}', 16.0 * s);
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, if on { Color(0.12, 0.08, 0.02, 1.0) } else { fg });
                }
                Hit::Mute => {
                    let g = match self.vol.t {
                        _ if self.muted => '\u{E74F}',
                        v if v < 0.01 => '\u{E992}',
                        v if v < 0.34 => '\u{E993}',
                        v if v < 0.67 => '\u{E994}',
                        _ => '\u{E995}',
                    };
                    let m = self.text.icon(g, 17.0 * s);
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, fg);
                }
                Hit::Slider => {
                    let pad = 12.0 * s;
                    let (x, w, g) = (r.x + pad, r.w - 2.0 * pad, self.grip.x.clamp(0.0, 1.3));
                    let v = self.vol.x.clamp(0.0, 1.0);
                    let th = (6.0 + 2.0 * g) * s;
                    let dim = if self.muted { 0.35 } else { 1.0 };
                    c.rrect(x, cy - th / 2.0, w, th, th, fg.a(0.22));
                    c.rrect(x, cy - th / 2.0, (w * v).max(th), th, th, fg.a(0.92 * dim));
                    // The thumb swells and turns to glass while you hold it.
                    let (tw, hh) = ((20.0 + 12.0 * g) * s, (14.0 + 8.0 * g) * s);
                    let tx = x + w * v - tw / 2.0;
                    c.rrect(tx - s, cy - hh / 2.0 + s, tw + 2.0 * s, hh + s, hh, Color(0.0, 0.0, 0.0, 0.18));
                    c.rrect(tx, cy - hh / 2.0, tw, hh, hh, WHITE.a(1.0 - 0.28 * g));
                }
                Hit::Tray => {
                    let m = self.text.icon('\u{E70E}', 11.0 * s);
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, fg.a(0.9));
                }
                Hit::TrayIcon(k) => {
                    let z = 17.0 * s;
                    if let Some(m) = self.trays.iter().find(|t| t.key == *k).and_then(|t| t.img.as_ref()) {
                        c.image(m, mid - z / 2.0, cy - z / 2.0, z, 0.0, 1.0);
                    }
                }
                Hit::Hdr => {
                    let on = self.info.hdr == Some(true);
                    let (w, h) = (38.0 * s, 22.0 * s);
                    let up = if over == Hit::Hdr { 0.10 } else { 0.0 };
                    let m = self.text.get("HDR", 11.0 * s, 700, 60.0 * s);
                    // A solid bright pill is what OLEDs like least.
                    if on && care {
                        c.rrect(mid - w / 2.0, cy - h / 2.0, w, h, h / 2.0, Color(0.25, 0.60, 1.0, 0.55 + up));
                    } else if on {
                        c.rrect(mid - w / 2.0, cy - h / 2.0, w, h, h / 2.0, fg.a(0.88 + up));
                    } else {
                        c.rrect(mid - w / 2.0, cy - h / 2.0, w, h, h / 2.0, fg.a(0.13 + up));
                    }
                    // Lit: dark letters on a bright pill. Off: dim letters.
                    let ink = if !on { fg.a(0.62) } else if care { WHITE.a(0.9) } else if fg.0 > 0.5 { Color(0.08, 0.09, 0.13, 1.0) } else { WHITE };
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, ink);
                }
                Hit::Net => {
                    let m = self.text.icon(self.net, 16.0 * s);
                    c.mask(&m, mid - m.w as f32 / 2.0, cy - m.h as f32 / 2.0, fg);
                }
                Hit::Battery => {
                    let b = self.stats.battery.unwrap_or_default();
                    let (fill, ink) = if b.plugged {
                        (Color(0.16, 0.70, 0.32, 1.0), WHITE)
                    } else if b.saver {
                        (Color(0.80, 0.56, 0.02, 1.0), WHITE)
                    } else if b.percent <= 20 {
                        (Color(0.92, 0.22, 0.20, 1.0), WHITE)
                    } else {
                        // Soft enough for one colour of number to read on both
                        // parts, and no solid white block on an OLED.
                        (fg.a(0.40), fg)
                    };
                    let (w, h) = (34.0 * s, 17.0 * s);
                    let (x, frac) = (mid - 1.5 * s - w / 2.0, b.percent as f32 / 100.0);
                    c.gauge(x, cy - h / 2.0, w, h, 5.5 * s, frac, fill, fg.a(0.17));
                    c.rrect(x + w + 1.2 * s, cy - 3.0 * s, 2.2 * s, 6.0 * s, 1.1 * s, if b.percent == 100 { fill } else { fg.a(0.35) });
                    let m = self.text.get(&b.percent.to_string(), 11.5 * s, 700, 40.0 * s);
                    let bolt = b.plugged.then(|| self.text.get("\u{26A1}\u{FE0E}", 9.0 * s, 400, 30.0 * s));
                    let bw = bolt.as_ref().map_or(0.0, |b| b.w as f32 + 0.5 * s);
                    let tx = x + (w - m.w as f32 - bw) / 2.0;
                    c.mask_split(&m, tx, cy - m.h as f32 / 2.0, x + w * frac, ink, fg);
                    if let Some(b) = bolt {
                        c.mask_split(&b, tx + m.w as f32 + 0.5 * s, cy - b.h as f32 / 2.0, x + w * frac, ink, fg);
                    }
                }
                Hit::Task => {
                    // Outer ring: CPU. Inner ring: memory.
                    let (cpu, mem) = (self.stats.cpu, self.stats.mem);
                    let hot = if cpu < 0.6 {
                        Color(0.30, 0.88, 0.48, 1.0)
                    } else if cpu < 0.85 {
                        Color(1.0, 0.70, 0.20, 1.0)
                    } else {
                        Color(1.0, 0.32, 0.28, 1.0)
                    };
                    c.ring(mid, cy, 11.0 * s, 3.2 * s, 1.0, fg.a(0.20));
                    c.ring(mid, cy, 11.0 * s, 3.2 * s, cpu.max(0.02), hot);
                    c.ring(mid, cy, 6.2 * s, 3.2 * s, 1.0, fg.a(0.20));
                    c.ring(mid, cy, 6.2 * s, 3.2 * s, mem, Color(0.36, 0.70, 1.0, 1.0));
                }
                Hit::Clock => {
                    let a = self.text.get(&self.clock.0, 13.0 * s, 600, 200.0 * s);
                    let b = self.text.get(&self.clock.1, 11.0 * s, 400, 200.0 * s);
                    if !self.cfg.opts.on(Opt::Date) {
                        c.mask(&a, mid - a.w as f32 / 2.0, cy - a.h as f32 / 2.0, fg);
                        continue;
                    }
                    c.mask(&a, mid - a.w as f32 / 2.0, cy - a.h as f32 + 1.0 * s, fg);
                    c.mask(&b, mid - b.w as f32 / 2.0, cy + 1.0 * s, fg.a(0.78));
                }
                Hit::Desktop => {
                    let k = if *h == over { 0.85 } else { 0.32 };
                    c.rrect(mid - 1.2 * s, cy - 10.0 * s, 2.4 * s, 20.0 * s, 2.0 * s, fg.a(k));
                }
                _ => {}
            }
        }
    }

    fn paint_island(&mut self, over: Hit) {
        let Some(n) = self.now.clone() else { return };
        let s = self.s;
        let r = self.lay.island;
        let e = self.expand.x.clamp(0.0, 1.0);
        let vis = smooth(0.72, 0.98, self.present.x) * (1.0 - smooth(0.0, 0.6, self.alert.x));
        if vis < 0.01 {
            return;
        }
        let dots = if self.using() { sensors::kinds(&self.shown) } else { vec![] };
        let (small, big) = (vis * (1.0 - smooth(0.0, 0.35, e)), vis * smooth(0.55, 0.95, e));

        let art = lerp(38.0, 58.0, e) * s;
        let (ax, ay) = (r.x + lerp(9.0, 16.0, e) * s, r.y + lerp(8.0, 16.0, e) * s);
        let rad = lerp(11.0, 14.0, e) * s;
        match &n.art {
            Some(m) => self.canvas.image(m, ax, ay, art, rad, vis),
            None => {
                self.canvas.rrect(ax, ay, art, art, rad, WHITE.a(0.14 * vis));
                let m = self.text.icon('\u{EC4F}', 18.0 * s);
                self.canvas.mask(&m, ax + (art - m.w as f32) / 2.0, ay + (art - m.h as f32) / 2.0, WHITE.a(0.8 * vis));
            }
        }
        let tx = ax + art + 11.0 * s;
        for (a, size, sub, maxw, mid) in [
            (small, 12.5, 11.0, 226.0 - 58.0 - if dots.is_empty() { 44.0 } else { 48.0 + 21.0 * dots.len() as f32 }, r.y + 27.0 * s),
            (big, 15.0, 12.5, 348.0 - 85.0 - 52.0, r.y + 45.0 * s),
        ] {
            if a <= 0.01 {
                continue;
            }
            let t = self.text.get(&n.title, size * s, 600, maxw * s);
            let line = match n.plain && n.title == n.artist {
                true if n.muted => "Muted",
                true => "Playing",
                _ => &n.artist,
            };
            let b = self.text.get(line, sub * s, 400, maxw * s);
            if b.h == 0 {
                self.canvas.mask(&t, tx, mid - t.h as f32 / 2.0, WHITE.a(a));
            } else {
                self.canvas.mask(&t, tx, mid - t.h as f32 + s, WHITE.a(a));
                self.canvas.mask(&b, tx, mid + s, WHITE.a(0.62 * a));
            }
        }
        if big > 0.01 {
            if n.dur > 1.0 {
                let y = r.y + 94.0 * s;
                let (x, w) = (r.x + 58.0 * s, r.w - 116.0 * s);
                let f = (n.position() / n.dur).clamp(0.0, 1.0);
                let th = if over == Hit::Seek { 7.0 } else { 5.0 } * s;
                self.canvas.rrect(x, y - th / 2.0, w, th, th, WHITE.a(0.22 * big));
                self.canvas.rrect(x, y - th / 2.0, (w * f).max(th), th, th, WHITE.a(0.92 * big));
                let a = self.text.get(&mmss(n.position()), 10.5 * s, 500, 60.0 * s);
                let b = self.text.get(&mmss(n.dur), 10.5 * s, 500, 60.0 * s);
                self.canvas.mask(&a, x - a.w as f32 - 8.0 * s, y - a.h as f32 / 2.0, WHITE.a(0.62 * big));
                self.canvas.mask(&b, x + w + 8.0 * s, y - b.h as f32 / 2.0, WHITE.a(0.62 * big));
            }
            for (h, q) in &self.lay.widgets {
                let (g, size) = match h {
                    Hit::Prev => ('\u{E892}', 17.0),
                    Hit::Play if n.plain && n.muted => ('\u{E74F}', 21.0),
                    Hit::Play if n.plain => ('\u{E767}', 21.0),
                    Hit::Play if n.playing => ('\u{E769}', 21.0),
                    Hit::Play => ('\u{E768}', 21.0),
                    Hit::Next => ('\u{E893}', 17.0),
                    _ => continue,
                };
                if *h == over {
                    let a = if self.pressed == *h { 0.28 } else { 0.15 };
                    self.canvas.rrect(q.x, q.y, q.w, q.h, q.h, WHITE.a(a * big));
                }
                let m = self.text.icon(g, size * s);
                self.canvas.mask(&m, q.x + (q.w - m.w as f32) / 2.0, q.y + (q.h - m.h as f32) / 2.0, WHITE.a(big));
            }
        }

        for (i, k) in dots.iter().enumerate() {
            let back = (dots.len() - 1 - i) as f32;
            if small > 0.01 {
                self.lamp(*k, r.x + r.w - (53.0 + 21.0 * back) * s, r.y + 27.0 * s, 13.0, small);
            }
            if big > 0.01 {
                self.lamp(*k, r.x + (29.0 + 25.0 * i as f32) * s, r.y + 125.0 * s, 15.0, big);
            }
        }

        // Keep what is under the equaliser so it can animate on its own.
        let (ew, eh) = (24.0 * s, 24.0 * s);
        let (ex, ey) = (r.x + r.w - lerp(17.0, 20.0, e) * s - ew, r.y + lerp(15.0, 33.0, e) * s);
        let q = [ex as i32, ey as i32, (ex + ew) as i32 + 1, (ey + eh) as i32 + 1];
        if q[0] >= 0 && q[1] >= 0 && q[2] <= self.canvas.w && q[3] <= self.canvas.h && vis > 0.05 {
            self.canvas.copy_out(q, &mut self.eq_under);
            self.eq_rect = q;
            self.paint_eq(vis);
            if self.alert.x > 0.0 {
                self.eq_rect = [0; 4]; // it only moves once it has the place to itself
            }
        }
    }

    fn using(&self) -> bool {
        !self.uses.is_empty() && self.cfg.opts.on(Opt::Alerts)
    }

    /// A symbol in its own colour with a soft light around it.
    fn lamp(&mut self, k: sensors::Kind, x: f32, y: f32, size: f32, a: f32) {
        let s = self.s;
        let [r, g, b] = k.colour();
        let power = a * (0.055 + 0.10 * self.flare.x.clamp(0.0, 1.0));
        for i in 1..=7 {
            let d = size * (0.5 + 0.28 * i as f32) * s;
            self.canvas.rrect(x - d / 2.0, y - d / 2.0, d, d, d / 2.0, Color(r, g, b, power));
        }
        let m = self.text.icon(k.glyph(), size * s);
        self.canvas.mask(&m, x - m.w as f32 / 2.0, y - m.h as f32 / 2.0, Color(r, g, b, a));
    }

    /// Without music the pill holds nothing but the symbols.
    fn paint_alert(&mut self) {
        let vis = smooth(0.72, 0.98, self.present.x) * smooth(0.4, 1.0, self.alert.x);
        if vis < 0.01 {
            return;
        }
        let (s, r) = (self.s, self.lay.island);
        let kinds = sensors::kinds(&self.shown);
        for (i, k) in kinds.iter().enumerate() {
            let dx = (i as f32 - (kinds.len() - 1) as f32 / 2.0) * 28.0 * s;
            self.lamp(*k, r.x + r.w / 2.0 + dx, r.y + r.h / 2.0, 19.0, vis);
        }
    }

    fn paint_eq(&mut self, alpha: f32) {
        let s = self.s;
        let q = self.eq_rect;
        let a = self.now.as_ref().map_or([1.0; 3], |n| n.accent);
        let cy = (q[1] + q[3]) as f32 / 2.0;
        for (i, v) in self.eq.iter().enumerate() {
            let h = (3.2 + 18.0 * v.clamp(0.0, 1.0)) * s;
            let x = q[0] as f32 + (1.0 + i as f32 * 4.7) * s;
            self.canvas.rrect(x, cy - h / 2.0, 3.1 * s, h, 2.0 * s, Color(a[0], a[1], a[2], alpha));
        }
    }

    /// One equaliser step: repaints only its own few hundred pixels.
    fn equalise(&mut self) {
        if self.eq_rect[2] == 0 {
            return;
        }
        let peak = self.audio.as_ref().map_or(0.0, |a| a.peak());
        self.phase += 0.04;
        let p = self.phase;
        for (i, v) in self.eq.iter_mut().enumerate() {
            let f = i as f32;
            let wob = 0.55 + 0.45 * ((p * (7.1 + f * 1.9) + f * 2.3).sin() * (p * (3.3 + f) + f).cos());
            let centre = 1.0 - (f - 2.0).abs() * 0.14;
            let goal = peak.sqrt() * wob * centre;
            *v += (goal - *v) * if goal > *v { 0.65 } else { 0.28 };
        }
        let r = self.eq_rect;
        let under = std::mem::take(&mut self.eq_under);
        self.canvas.copy_in(r, &under);
        self.eq_under = under;
        self.paint_eq(1.0);
        self.show(r);
    }

    fn show(&mut self, d: [i32; 4]) {
        if self.hwnd.is_invalid() || self.hidden {
            return;
        }
        let size = SIZE { cx: self.canvas.w, cy: self.canvas.h };
        let src = POINT::default();
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (self.dim.x.clamp(0.0, 1.0) * 255.0) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
        let dirty = RECT { left: d[0], top: d[1], right: d[2], bottom: d[3] };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            pptDst: &self.origin,
            psize: &size,
            hdcSrc: self.canvas.dc,
            pptSrc: &src,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty,
            ..Default::default()
        };
        unsafe {
            let _ = GdiFlush();
            let _ = UpdateLayeredWindowIndirect(self.hwnd, &info);
        }
    }

    // ---- offline rendering, for checking the look without a window --------

    /// `hover`: "", "dock:N", "volume", "task", "island" or "budding"; or
    /// "using" and "symbols" for a microphone and camera in use.
    pub fn snapshot(&mut self, out: &str, hover: &str, music: bool) {
        self.motion = true;
        if music {
            let px = (0..128 * 128u32)
                .map(|i| 0xff000000 | (230 - (i / 128)) << 16 | (60 + i % 128 / 2) << 8 | (120 + i / 128))
                .collect();
            self.now = Some(Now {
                playing: true,
                title: "Midnight City".into(),
                artist: "M83".into(),
                source: String::new(),
                art: Some(Arc::new(Mips::new(128, px))),
                accent: [1.0, 0.5, 0.65],
                pos: 83.0,
                dur: 244.0,
                at: Instant::now(),
                plain: false,
                muted: false,
            });
            self.eq = [0.4, 0.8, 1.0, 0.65, 0.35];
        }
        if matches!(hover, "using" | "symbols") {
            self.uses = [sensors::Kind::Mic, sensors::Kind::Camera].map(|kind| Use { kind, app: "Zoom".into() }).into();
            self.shown = self.uses.clone();
        }
        self.rise = Spring::at(1.0);
        let steps = if hover == "budding" { 13 } else { 260 };
        for i in 0..steps {
            self.frame(0.008);
            if i % 20 == 0 {
                let mid = |h: Hit| self.lay.widgets.iter().find(|w| w.0 == h).map(|w| (w.1.x + w.1.w / 2.0, w.1.y + w.1.h * 0.5));
                let y = self.lay.pill_y + 27.0 * self.s;
                let at = match hover.split_once(':') {
                    Some((_, n)) if i == 0 => self.items.get(n.parse::<usize>().unwrap_or(1)).map(|i| (i.x, y)),
                    Some(_) => self.cursor,
                    None => match hover {
                        "volume" => mid(Hit::Slider),
                        "task" => mid(Hit::Task),
                        "island" => mid(Hit::Island),
                        "symbols" => mid(Hit::Alert).or(mid(Hit::Island)),
                        _ => None,
                    },
                };
                if let Some((x, y)) = at {
                    self.event(Event::Move(x, y));
                }
            }
        }
        let t = Instant::now();
        for _ in 0..50 {
            self.paint();
        }
        let ms = t.elapsed().as_secs_f32() * 20.0;
        let (w, h) = (self.canvas.w, self.canvas.h);
        let mut f = Vec::with_capacity((w * h * 4 + 54) as usize);
        f.extend(b"BM");
        f.extend(((w * h * 4 + 54) as u32).to_le_bytes());
        f.extend([0u8; 4]);
        f.extend(54u32.to_le_bytes());
        f.extend(40u32.to_le_bytes());
        f.extend(w.to_le_bytes());
        f.extend((-h).to_le_bytes());
        f.extend([1, 0, 32, 0]);
        f.extend([0u8; 24]);
        for (i, p) in self.canvas.px().iter().enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            let (p, b) = (unpack(*p), self.back.clear_at(x as f32 + 0.5, y as f32 + 0.5));
            let k = 1.0 - p[3] / 255.0;
            f.extend([2, 1, 0].map(|i| (p[i] + b[i] * k) as u8));
            f.push(255);
        }
        let _ = std::fs::write(out, f);
        let names: Vec<_> = self.items.iter().map(|i| format!("{} [{}]", i.name, i.wins.len())).collect();
        let _ = std::fs::write(format!("{out}.txt"), format!("paint {ms:.2} ms, lum {:.2}\n{names:#?}", self.back.lum));
    }
}

#[derive(Debug, PartialEq)]
enum Click {
    Launch,
    Minimise(isize),
    ShowAll,
    Switch(isize),
}

/// What a click on an app does, given its windows and the one in front.
fn on_click(wins: &[isize], fg: isize, show_all: bool) -> Click {
    match *wins {
        [] => Click::Launch,
        [one] if one == fg => Click::Minimise(one),
        [one] => Click::Switch(one), // nothing to choose from
        _ if show_all => Click::ShowAll,
        // Each click brings up the next one.
        _ => Click::Switch(wins[wins.iter().position(|w| *w == fg).map_or(0, |k| (k + 1) % wins.len())]),
    }
}

#[cfg(test)]
mod tests {
    use super::{on_click, Click::*};

    #[test]
    fn clicking_an_app() {
        for show_all in [false, true] {
            assert_eq!(on_click(&[], 9, show_all), Launch);
            assert_eq!(on_click(&[1], 1, show_all), Minimise(1));
            assert_eq!(on_click(&[1], 9, show_all), Switch(1));
        }
        assert_eq!(on_click(&[1, 2], 9, true), ShowAll);
        assert_eq!(on_click(&[1, 2], 9, false), Switch(1));
        assert_eq!(on_click(&[1, 2], 1, false), Switch(2));
        assert_eq!(on_click(&[1, 2], 2, false), Switch(1));
    }
}
