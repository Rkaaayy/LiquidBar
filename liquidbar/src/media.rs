//! "Now playing" from Windows' system media controls: Spotify, browsers,
//! the Media Player, anything that reports to the OS. Lives on its own thread.
//! Programs that report nothing are found by ear: while nobody reports playing,
//! it looks once a second for one that makes sound.
use crate::canvas::{unpack, Mips};
use crate::audio::{self, Heard};
use crate::{apps, post, wic};
use std::sync::{mpsc::*, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Storage::Streams::DataReader;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

type Manager = GlobalSystemMediaTransportControlsSessionManager;
type Session = GlobalSystemMediaTransportControlsSession;
type Status = GlobalSystemMediaTransportControlsSessionPlaybackStatus;

pub enum Cmd {
    Sessions,
    Changed,
    Toggle,
    Next,
    Prev,
    Seek(f32),
}

#[derive(Clone)]
pub struct Now {
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub source: String,
    pub art: Option<Arc<Mips>>,
    pub accent: [f32; 3],
    pub pos: f32,
    pub dur: f32,
    pub at: Instant,
    /// Only heard, not reported: no track, artwork or controls, just a mute.
    pub plain: bool,
    pub muted: bool,
}

impl Now {
    pub fn position(&self) -> f32 {
        let live = if self.playing { self.at.elapsed().as_secs_f32() } else { 0.0 };
        (self.pos + live).clamp(0.0, self.dur.max(0.0))
    }
}

pub type Shared = Arc<Mutex<Option<Now>>>;

pub fn start() -> (Shared, Sender<Cmd>) {
    let shared: Shared = Default::default();
    let (tx, rx) = channel();
    let (sh, t) = (shared.clone(), tx.clone());
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = run(sh, t, rx);
        })
        .ok();
    (shared, tx)
}

/// Decides which program counts as playing, from one look a second.
#[derive(Default)]
struct Ear {
    now: Option<(String, Instant)>,
    /// Loud at the last look: a second one tells music from a "ding".
    maybe: Option<String>,
}

impl Ear {
    const LOUD: f32 = 0.002;
    /// Films have silent moments, so a running stream gets this long.
    const PATIENCE: Duration = Duration::from_secs(10);

    fn listen(&mut self, all: &[Heard], t: Instant) -> Option<String> {
        if let Some((exe, last)) = &mut self.now {
            if let Some(h) = all.iter().find(|h| h.exe == *exe) {
                if h.peak > Self::LOUD || h.muted {
                    *last = t;
                }
                if t.duration_since(*last) < Self::PATIENCE {
                    return Some(exe.clone());
                }
            }
            self.now = None;
        }
        let top = all.iter().filter(|h| h.peak > Self::LOUD).max_by(|a, b| a.peak.total_cmp(&b.peak)).map(|h| h.exe.clone());
        let sure = top.is_some() && self.maybe == top;
        self.maybe = top.clone();
        if sure {
            self.now = top.clone().map(|e| (e, t));
            return top;
        }
        None
    }
}

/// What can be said about a program that only makes sound.
fn plain(exe: &str, muted: bool, old: Option<&Now>) -> Now {
    let old = old.filter(|o| o.plain && o.source == exe);
    let target = if old.is_some() { String::new() } else { apps::target_of(exe) };
    let name = old.map_or_else(|| apps::display_name(&target, exe), |o| o.artist.clone());
    let title = Some(apps::title_of(exe)).filter(|t| !t.is_empty()).unwrap_or_else(|| name.clone());
    let (art, accent) = match old {
        Some(o) => (o.art.clone(), o.accent),
        None => apps::icon_sized(&target, 128).map_or((None, [1.0; 3]), |m| {
            let a = accent(&m.0[0].1);
            (Some(Arc::new(m)), a)
        }),
    };
    Now { playing: true, title, artist: name, source: exe.into(), art, accent, pos: 0.0, dur: 0.0, at: Instant::now(), plain: true, muted }
}

struct Hooked(Session, i64, i64, i64);
impl Drop for Hooked {
    fn drop(&mut self) {
        let _ = self.0.RemoveMediaPropertiesChanged(self.1);
        let _ = self.0.RemovePlaybackInfoChanged(self.2);
        let _ = self.0.RemoveTimelinePropertiesChanged(self.3);
    }
}

fn hook(s: Session, tx: &Sender<Cmd>) -> Result<Hooked> {
    let (a, b, c) = (tx.clone(), tx.clone(), tx.clone());
    let a = s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
        let _ = a.send(Cmd::Changed);
        Ok(())
    }))?;
    let b = s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
        let _ = b.send(Cmd::Changed);
        Ok(())
    }))?;
    let c = s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
        let _ = c.send(Cmd::Changed);
        Ok(())
    }))?;
    Ok(Hooked(s, a, b, c))
}

fn run(shared: Shared, tx: Sender<Cmd>, rx: Receiver<Cmd>) -> Result<()> {
    let man = Manager::RequestAsync()?.join()?;
    let (a, b) = (tx.clone(), tx.clone());
    man.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = a.send(Cmd::Sessions);
        Ok(())
    }))?;
    man.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        let _ = b.send(Cmd::Sessions);
        Ok(())
    }))?;
    let _ = tx.send(Cmd::Sessions);
    let mut hooks: Vec<Hooked> = vec![];
    let mut active: Option<Session> = None;
    let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let mut ear = Ear::default();
    let mut looks = 0u32;
    let mut reported: Option<Now> = None;
    loop {
        // Look more often while showing a program that will not say goodbye.
        let wait = if shared.lock().unwrap().as_ref().is_some_and(|o| o.plain && o.playing) { 400 } else { 1000 };
        let first = match rx.recv_timeout(Duration::from_millis(wait)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(_) => break,
        };
        let old = shared.lock().unwrap().clone();
        let was_plain = old.as_ref().is_some_and(|o| o.plain && o.playing);
        if let (Some(Cmd::Toggle), Some(o), true) = (&first, &old, was_plain) {
            audio::mute(&en, &o.source, !o.muted);
        }
        // Commands of a player that reports nothing end here: a media key
        // would reach some other program.
        let Some(first) = first.filter(|c| !old.as_ref().is_some_and(|o| o.plain) || matches!(c, Cmd::Sessions | Cmd::Changed)) else {
            // Beside a full-screen game or film, look only every few seconds.
            looks += 1;
            if reported.as_ref().is_some_and(|n| n.playing) || !was_plain && crate::bar::in_game() && looks % 4 != 0 {
                continue;
            }
            let all = audio::heard(&en);
            let new = match ear.listen(&all, Instant::now()) {
                Some(exe) => {
                    let h = all.iter().find(|h| h.exe == exe);
                    let quiet = !h.is_some_and(|h| h.muted || h.peak > Ear::LOUD);
                    // Closed to the background and silent: that is over too.
                    if quiet && apps::title_of(&exe).is_empty() {
                        ear.now = None;
                        reported.clone()
                    } else {
                        Some(plain(&exe, h.is_some_and(|h| h.muted), old.as_ref()))
                    }
                }
                // Stopped but still open: stays a moment, like a paused song.
                None if was_plain => match &old {
                    Some(o) if !apps::title_of(&o.source).is_empty() => Some(Now { playing: false, ..o.clone() }),
                    _ => reported.clone(),
                },
                None => continue,
            };
            let key = |n: &Option<Now>| n.as_ref().map(|n| (n.playing, n.plain, n.muted, n.title.clone(), n.source.clone()));
            if key(&new) != key(&old) {
                *shared.lock().unwrap() = new;
                post(crate::WM_MEDIA);
            }
            continue;
        };
        // Players fire events in bursts; settle briefly and handle them once.
        let mut batch = vec![first];
        if matches!(batch[0], Cmd::Sessions | Cmd::Changed) {
            std::thread::sleep(Duration::from_millis(60));
        }
        batch.extend(rx.try_iter());
        for c in &batch {
            if let Some(s) = &active {
                let _ = match c {
                    Cmd::Toggle => s.TryTogglePlayPauseAsync().map(drop),
                    Cmd::Next => s.TrySkipNextAsync().map(drop),
                    Cmd::Prev => s.TrySkipPreviousAsync().map(drop),
                    Cmd::Seek(t) => s.TryChangePlaybackPositionAsync((*t as f64 * 1e7) as i64).map(drop),
                    _ => Ok(()),
                };
            }
        }
        if batch.iter().any(|c| matches!(c, Cmd::Sessions)) {
            hooks.clear();
            if let Ok(list) = man.GetSessions() {
                hooks = list.into_iter().filter_map(|s| hook(s, &tx).ok()).collect();
            }
        }
        if !batch.iter().any(|c| matches!(c, Cmd::Sessions | Cmd::Changed)) {
            continue;
        }
        let playing = |s: &Session| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == Status::Playing);
        let cur = man.GetCurrentSession().ok();
        active = cur
            .clone()
            .filter(|s| playing(s))
            .or_else(|| hooks.iter().map(|h| h.0.clone()).find(|s| playing(s)))
            .or(cur);
        let over = |s: &Session| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == Status::Closed || p == Status::Stopped);
        reported = active.as_ref().filter(|s| !over(s)).and_then(|s| read(s, playing(s), old.as_ref()).ok());
        if was_plain && !reported.as_ref().is_some_and(|n| n.playing) {
            continue; // something paused elsewhere; the one we hear stays
        }
        *shared.lock().unwrap() = reported.clone();
        post(crate::WM_MEDIA);
    }
    Ok(())
}

fn read(s: &Session, playing: bool, old: Option<&Now>) -> Result<Now> {
    let p = s.TryGetMediaPropertiesAsync()?.join()?;
    let title = p.Title()?.to_string();
    let mut artist = p.Artist()?.to_string();
    if artist.is_empty() {
        artist = p.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
    }
    let source = s.SourceAppUserModelId()?.to_string();
    let same = old.filter(|o| o.title == title && o.artist == artist && o.source == source && o.art.is_some());
    let (art, accent) = match same {
        Some(o) => (o.art.clone(), o.accent),
        None => match thumb(&p) {
            Ok((m, a)) => (Some(Arc::new(m)), a),
            Err(_) => (None, [1.0; 3]),
        },
    };
    let t = s.GetTimelineProperties()?;
    let (start, end) = (t.StartTime()?.Duration, t.EndTime()?.Duration);
    let mut pos = t.Position()?.Duration - start;
    let stamp = t.LastUpdatedTime()?.UniversalTime;
    if playing && stamp > 0 {
        let f = unsafe { GetSystemTimeAsFileTime() };
        let now = (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64;
        pos += (now - stamp).clamp(0, 24 * 36_000_000_000);
    }
    Ok(Now {
        playing,
        title,
        artist,
        source,
        art,
        accent,
        pos: pos as f32 / 1e7,
        dur: (end - start) as f32 / 1e7,
        at: Instant::now(),
        plain: false,
        muted: false,
    })
}

fn thumb(p: &GlobalSystemMediaTransportControlsSessionMediaProperties) -> Result<(Mips, [f32; 3])> {
    let px = picture(&p.Thumbnail()?, 128)?;
    let accent = accent(&px);
    Ok((Mips::new(128, px), accent))
}

/// Reads and decodes a picture Windows hands out as a stream.
pub fn picture(r: &windows::Storage::Streams::IRandomAccessStreamReference, size: u32) -> Result<Vec<u32>> {
    let st = r.OpenReadAsync()?.join()?;
    let n = st.Size()?.min(16 << 20) as u32;
    let rd = DataReader::CreateDataReader(&st)?;
    let got = rd.LoadAsync(n)?.join()?;
    let mut buf = vec![0u8; got as usize];
    rd.ReadBytes(&mut buf)?;
    wic::square(&buf, size)
}

/// Average colour weighted towards vivid pixels, lifted so it reads on black.
fn accent(px: &[u32]) -> [f32; 3] {
    let (mut sum, mut tot) = ([0f32; 3], 0.001f32);
    for p in px.iter().step_by(7) {
        let c = unpack(*p);
        let hi = c[0].max(c[1]).max(c[2]);
        let w = (hi - c[0].min(c[1]).min(c[2])) * hi / 65025.0 + 0.002;
        (0..3).for_each(|k| sum[k] += c[k] * w);
        tot += w;
    }
    let c = sum.map(|v| v / tot / 255.0);
    let hi = c[0].max(c[1]).max(c[2]).max(0.05);
    c.map(|v| (v / hi * 0.85 + 0.15).min(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hears_music_but_not_a_ding() {
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let h = |exe: &str, peak: f32, muted: bool| Heard { exe: exe.into(), peak, muted };
        let mut e = Ear::default();
        assert_eq!(e.listen(&[h("ding", 0.5, false)], at(0)), None);
        assert_eq!(e.listen(&[], at(1)), None);
        assert_eq!(e.listen(&[h("film", 0.2, false)], at(2)), None);
        let film = Some("film".to_string());
        assert_eq!(e.listen(&[h("film", 0.2, false)], at(3)), film);
        // A louder program does not take over, a silent scene does not end it.
        assert_eq!(e.listen(&[h("film", 0.0, false), h("ding", 0.9, false)], at(11)), film);
        assert_eq!(e.listen(&[h("film", 0.0, false)], at(14)), None);
        // Muted by us: stays, so it can be unmuted.
        e.listen(&[h("film", 0.2, false)], at(20));
        e.listen(&[h("film", 0.2, false)], at(21));
        assert_eq!(e.listen(&[h("film", 0.0, true)], at(90)), film);
        assert_eq!(e.listen(&[], at(91)), None);
    }

    /// Prints what is playing on this PC now, and what a look costs.
    #[test]
    #[ignore]
    fn who_is_playing() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let t = Instant::now();
            let v = audio::heard(&en);
            println!("HEARD in {:?}: {v:?}", t.elapsed());
            for h in v {
                let n = plain(&h.exe, h.muted, None);
                println!("NOW title set {} / app {} / icon {} / accent {:?}", !n.title.is_empty(), n.artist, n.art.is_some(), n.accent);
            }
        }
    }
}
