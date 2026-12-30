//! One countdown, shared by the bars on all monitors.
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Count {
    end: Instant,
    total: Duration,
    paused: Option<Duration>,
    rang: bool,
}
static COUNT: Mutex<Option<Count>> = Mutex::new(None);

pub fn start(minutes: u32) {
    let total = Duration::from_secs(minutes as u64 * 60);
    *COUNT.lock().unwrap() = Some(Count { end: Instant::now() + total, total, paused: None, rang: false });
}

pub fn cancel() {
    *COUNT.lock().unwrap() = None;
}

pub fn pause() {
    if let Some(c) = COUNT.lock().unwrap().as_mut() {
        match c.paused.take() {
            Some(left) => c.end = Instant::now() + left,
            None => c.paused = Some(c.end.saturating_duration_since(Instant::now())),
        }
    }
}

pub fn add_minute() {
    if let Some(c) = COUNT.lock().unwrap().as_mut() {
        let more = Duration::from_secs(60);
        c.total += more;
        match &mut c.paused {
            Some(left) => *left += more,
            None => c.end = c.end.max(Instant::now()) + more,
        }
        c.rang = false;
    }
}

/// (seconds left, share left 0..1, paused); zero seconds once it has run out.
pub fn state() -> Option<(u32, f32, bool)> {
    COUNT.lock().unwrap().map(|c| {
        let left = c.paused.unwrap_or_else(|| c.end.saturating_duration_since(Instant::now()));
        (left.as_secs_f32().ceil() as u32, left.as_secs_f32() / c.total.as_secs_f32(), c.paused.is_some())
    })
}

/// True once, when the time is up.
pub fn rings() -> bool {
    match COUNT.lock().unwrap().as_mut() {
        Some(c) if !c.rang && c.paused.is_none() && Instant::now() >= c.end => {
            c.rang = true;
            true
        }
        _ => false,
    }
}

pub fn text(secs: u32) -> String {
    if secs >= 3600 { format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn countdown() {
        start(5);
        assert_eq!(state().unwrap().0, 300);
        add_minute();
        pause();
        std::thread::sleep(Duration::from_millis(30));
        let (left, share, paused) = state().unwrap();
        assert!(left == 360 && share > 0.99 && paused && !rings());
        pause();
        start(0);
        assert!(rings() && !rings());
        cancel();
        assert!(state().is_none());
        assert_eq!((text(65), text(3661)), ("1:05".into(), "1:01:01".into()));
    }
}
