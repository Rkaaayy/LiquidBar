//! The battery: how full it is, and how long until it is empty or full.
use windows::Win32::System::Power::*;

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub plugged: bool,
    pub charging: bool,
    pub saver: bool,
    /// Until empty, or until full while charging; None while nobody knows.
    pub minutes: Option<u32>,
}

/// What Windows reports. Capacities in mWh, `rate` in mW, positive charging.
#[derive(Clone, Copy, Default)]
struct Raw {
    now: Battery,
    seconds_left: Option<u32>,
    left: f32,
    full: f32,
    rate: f32,
}

#[derive(Default)]
pub struct Meter {
    /// The rate jumps about with every burst of work, so it is averaged.
    rate: f32,
    was: Option<(bool, bool)>,
}

impl Meter {
    /// Call every two seconds. None on a PC without a battery.
    pub fn read(&mut self) -> Option<Battery> {
        Some(self.judge(pretend().or_else(raw)?))
    }

    fn judge(&mut self, r: Raw) -> Battery {
        let mut b = r.now;
        let state = Some((b.plugged, b.charging));
        if self.was != state || self.rate == 0.0 {
            (self.was, self.rate) = (state, r.rate);
        }
        self.rate += (r.rate - self.rate) * 0.05;
        b.minutes = if b.charging {
            to_full(r.left, r.full, self.rate)
        } else if b.plugged {
            None
        } else {
            r.seconds_left.map(|s| s / 60).or_else(|| minutes(r.left, -self.rate))
        };
        b
    }
}

/// Time for `energy` at `rate`; None if that is unknown or plainly wrong.
fn minutes(energy: f32, rate: f32) -> Option<u32> {
    let m = energy / rate * 60.0;
    (rate > 100.0 && energy > 0.0 && m < 48.0 * 60.0).then_some(m.ceil() as u32)
}

/// Lithium batteries take the last fifth more slowly.
fn to_full(left: f32, full: f32, rate: f32) -> Option<u32> {
    let bend = full * 0.8;
    minutes((bend - left).max(0.0) + (full - left.max(bend)) * 1.5, rate)
}

fn raw() -> Option<Raw> {
    unsafe {
        let mut p = SYSTEM_POWER_STATUS::default();
        GetSystemPowerStatus(&mut p).ok()?;
        if p.BatteryFlag & 128 != 0 || p.BatteryLifePercent > 100 {
            return None;
        }
        let mut s = SYSTEM_BATTERY_STATE::default();
        let size = std::mem::size_of::<SYSTEM_BATTERY_STATE>() as u32;
        let known = CallNtPowerInformation(SystemBatteryState, None, 0, Some(&mut s as *mut _ as _), size).is_ok();
        let unknown = |v: u32| !known || v == u32::MAX || v == 0x8000_0000;
        let n = |v: u32| if unknown(v) { 0.0 } else { v as f32 };
        Some(Raw {
            now: Battery {
                percent: p.BatteryLifePercent,
                plugged: p.ACLineStatus == 1,
                charging: p.BatteryFlag != 255 && p.BatteryFlag & 8 != 0,
                saver: p.SystemStatusFlag == 1,
                minutes: None,
            },
            seconds_left: (p.BatteryLifeTime != u32::MAX).then_some(p.BatteryLifeTime),
            left: n(s.RemainingCapacity),
            full: n(s.MaxCapacity),
            rate: if unknown(s.Rate) { 0.0 } else { s.Rate as i32 as f32 },
        })
    }
}

/// LIQUIDBAR_TEST="battery 62 c" is a laptop at 62 % and charging; `p` is
/// plugged in only, `s` Battery Saver, `u` an unknown rate.
fn pretend() -> Option<Raw> {
    let v = crate::test_value()?;
    let mut w = v.strip_prefix("battery ")?.split(' ');
    let percent: u8 = w.next()?.parse().ok()?;
    let f = w.next().unwrap_or("");
    let (charging, full) = (f.contains('c'), 50_000.0);
    let rate = if f.contains('u') { 0.0 } else if charging { 30_000.0 } else if f.contains('p') { 0.0 } else { -12_000.0 };
    let now = Battery { percent, plugged: charging || f.contains('p'), charging, saver: f.contains('s'), minutes: None };
    Some(Raw { now, seconds_left: None, left: full * percent as f32 / 100.0, full, rate })
}

impl Battery {
    pub fn tip(&self) -> String {
        let t = match self.minutes.map(span) {
            Some(t) if self.charging => format!("Full in about {t}"),
            Some(t) => format!("About {t} left"),
            None if self.charging => "Charging".into(),
            None if self.plugged && self.percent >= 98 => "Fully charged".into(),
            None if self.plugged => "Plugged in, not charging".into(),
            None => "Working out the time left".into(),
        };
        format!("{}%  ·  {t}{}", self.percent, if self.saver { "  ·  Energy saver" } else { "" })
    }
}

/// "45 min", "3 h 20 min"; to five minutes once it is over an hour, as
/// nothing here is known more exactly.
fn span(m: u32) -> String {
    if m < 60 {
        return format!("{} min", m.max(1));
    }
    let m = (m + 2) / 5 * 5;
    match (m / 60, m % 60) {
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(percent: u8, plugged: bool, charging: bool, seconds_left: Option<u32>, rate: f32) -> Raw {
        Raw { now: Battery { percent, plugged, charging, ..Default::default() }, seconds_left, left: 500.0 * percent as f32, full: 50_000.0, rate }
    }

    #[test]
    fn says_how_long() {
        let tip = |r| Meter::default().judge(r).tip();
        assert_eq!(tip(raw(80, false, false, Some(12_000), -9_000.0)), "80%  ·  About 3 h 20 min left");
        assert_eq!(tip(raw(50, false, false, None, -10_000.0)), "50%  ·  About 2 h 30 min left");
        // 15 Wh to four fifths, then 10 Wh at two thirds of the speed.
        assert_eq!(tip(raw(50, true, true, None, 40_000.0)), "50%  ·  Full in about 45 min");
        assert_eq!(tip(raw(90, true, true, None, 15_000.0)), "90%  ·  Full in about 30 min");
        assert_eq!(tip(raw(100, true, false, None, 0.0)), "100%  ·  Fully charged");
        assert_eq!(tip(raw(80, true, false, None, 0.0)), "80%  ·  Plugged in, not charging");
    }

    #[test]
    fn unknown_is_not_a_number() {
        let tip = |r| Meter::default().judge(r).tip();
        assert_eq!(tip(raw(50, false, false, None, 0.0)), "50%  ·  Working out the time left");
        assert_eq!(tip(raw(50, true, true, None, 0.0)), "50%  ·  Charging");
        // Just plugged in, and still draining for a moment.
        assert_eq!(tip(raw(50, true, true, None, -9_000.0)), "50%  ·  Charging");
    }

    #[test]
    fn a_burst_of_work_barely_moves_it() {
        let mut m = Meter::default();
        m.judge(raw(50, false, false, None, -10_000.0));
        assert!(m.judge(raw(50, false, false, None, -40_000.0)).minutes.unwrap() > 125);
        // Plugging in starts over.
        assert_eq!(m.judge(raw(50, true, true, None, 40_000.0)).minutes, Some(45));
    }

    #[test]
    fn spans() {
        for (m, t) in [(0, "1 min"), (59, "59 min"), (60, "1 h"), (119, "2 h"), (203, "3 h 25 min")] {
            assert_eq!(span(m), t);
        }
    }
}
