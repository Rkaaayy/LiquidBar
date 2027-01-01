//! Everything the user can customise: one small number per setting.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Opt {
    // look
    Size, Glass, Tint, Corners, Hover,
    // layout
    Align, AutoHide,
    // apps
    Combine, Labels, Previews, Flash, Which, Multi, EndTask, AppScroll,
    // what is on the bar
    Search, TaskView, Widgets, Volume, Tray, Speed, Net, Hdr, Awake, Task, Clock, Desktop, Island,
    // clock
    Seconds, Date,
    // behaviour
    Scroll, GameKey,
    // later additions; the order must match TABLE
    Edge, Clip, Timer, Rest,
    // OLED care: which displays, then what it does
    Care, Drift, Dim, IdleHide,
    // apps that play sound without telling Windows what
    AnySound,
    /// Light under a press, in percent; 0 is off.
    Glow,
    /// The gear that opens LiquidBar's own menu.
    Gear,
    /// Look for a new version every day and install it.
    AutoUpdate,
    /// Only where there is one.
    Battery,
    /// Camera, microphone or location in use.
    Alerts,
}

/// Name in the settings file and default, in the order of `Opt`.
pub const TABLE: [(&str, u8); 46] = [
    ("size", 1), ("glass", 1), ("tint", 0), ("corners", 1), ("hover", 2),
    ("align", 1), ("auto_hide", 0),
    ("combine", 1), ("labels", 0), ("previews", 1), ("flash", 1), ("which_windows", 0), ("multi_click", 0), ("end_task", 1), ("app_scroll", 1),
    ("search", 0), ("task_view", 0), ("widgets", 0), ("volume", 1), ("tray", 1), ("speed", 0), ("network", 1), ("hdr", 1), ("awake", 0),
    ("task_manager", 1), ("clock", 1), ("show_desktop", 1), ("now_playing", 1),
    ("seconds", 0), ("date", 1),
    ("scroll_volume", 1), ("game_key", 2),
    ("edge", 0), ("clipboard", 1), ("timer", 1), ("rest_button", 0),
    ("oled_care", 0), ("oled_shift", 1), ("oled_dim", 1), ("oled_idle", 2),
    ("any_sound", 1), ("glow_level", 70), ("menu_button", 1), ("auto_update", 0), ("battery", 1), ("privacy_alerts", 1),
];

#[derive(Clone, PartialEq)]
pub struct Opts([u8; TABLE.len()]);

impl Default for Opts {
    fn default() -> Opts {
        Opts(TABLE.map(|t| t.1))
    }
}
impl Opts {
    pub fn get(&self, o: Opt) -> usize {
        self.0[o as usize] as usize
    }
    pub fn on(&self, o: Opt) -> bool {
        self.get(o) != 0
    }
    pub fn set(&mut self, o: Opt, v: u8) {
        self.0[o as usize] = v;
    }
    pub fn read(&mut self, key: &str, v: &str) {
        // Was a choice of off, gentle and bright before it became a slider.
        if key == "glow" {
            let old = v.trim().parse().unwrap_or(2usize);
            return self.set(Opt::Glow, [0, 32, 70][old.min(2)]);
        }
        if let (Some(i), Ok(v)) = (TABLE.iter().position(|t| t.0 == key), v.trim().parse()) {
            self.0[i] = v;
        }
    }
    pub fn write(&self) -> String {
        TABLE.iter().zip(&self.0).map(|(t, v)| format!("set.{}={v}\n", t.0)).collect()
    }
}

/// Glass colours; None follows the wallpaper.
pub const TINTS: [Option<[f32; 3]>; 9] = [
    None,
    Some([18.0, 20.0, 28.0]),
    Some([18.0, 62.0, 150.0]),
    Some([20.0, 105.0, 120.0]),
    Some([24.0, 104.0, 60.0]),
    Some([170.0, 92.0, 16.0]),
    Some([158.0, 34.0, 40.0]),
    Some([165.0, 42.0, 110.0]),
    Some([92.0, 50.0, 165.0]),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn table_matches_enum_and_survives_a_round_trip() {
        assert_eq!(Opt::Alerts as usize, TABLE.len() - 1);
        for (o, name) in [(Opt::Align, "align"), (Opt::Search, "search"), (Opt::Seconds, "seconds"), (Opt::Scroll, "scroll_volume"), (Opt::Care, "oled_care")] {
            assert_eq!(TABLE[o as usize].0, name);
        }
        let mut a = Opts::default();
        a.set(Opt::Tint, 4);
        a.set(Opt::Clock, 0);
        let mut b = Opts::default();
        for l in a.write().lines() {
            let (k, v) = l.strip_prefix("set.").unwrap().split_once('=').unwrap();
            b.read(k, v);
        }
        assert!(a == b);
        b.read("tint", "300"); // nonsense is ignored
        assert!(a == b);
    }

    #[test]
    fn old_glow_choice_carries_over() {
        for (old, now) in [("0", 0), ("1", 32), ("2", 70)] {
            let mut o = Opts::default();
            o.read("glow", old);
            assert_eq!(o.get(Opt::Glow), now);
        }
    }
}
