//! Master volume and the output level meter. Changes arrive by callback, so
//! nothing is polled.
use crate::post;
use windows::core::{implement, interface, Interface, IUnknown, IUnknown_Vtbl, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

#[implement(IAudioEndpointVolumeCallback)]
struct VolCb;
impl IAudioEndpointVolumeCallback_Impl for VolCb_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        post(crate::WM_VOLUME);
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DevCb;
impl IMMNotificationClient_Impl for DevCb_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        post(crate::WM_DEVICE); // plugged in or out
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if role == eConsole {
            post(crate::WM_DEVICE);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// The interface Windows' own sound settings use to change the default device.
/// It is not documented, but has kept this shape since Windows 7; every audio
/// switcher relies on it. Only one method matters here, the rest hold places.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn a0(&self) -> HRESULT;
    fn a1(&self) -> HRESULT;
    fn a2(&self) -> HRESULT;
    fn a3(&self) -> HRESULT;
    fn a4(&self) -> HRESULT;
    fn a5(&self) -> HRESULT;
    fn a6(&self) -> HRESULT;
    fn a7(&self) -> HRESULT;
    fn a8(&self) -> HRESULT;
    fn a9(&self) -> HRESULT;
    fn set_default(&self, id: PCWSTR, role: ERole) -> HRESULT;
}
const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[derive(Clone)]
pub struct Device {
    pub id: String,
    /// "Speakers", and the hardware behind it.
    pub name: String,
    pub maker: String,
    pub current: bool,
}

unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    s
}

/// Makes a device the default for everything, calls included.
pub fn choose(id: &str) -> bool {
    let id = crate::text::wide(id);
    unsafe {
        let Ok(p) = CoCreateInstance::<_, IPolicyConfig>(&POLICY_CONFIG, None, CLSCTX_ALL) else { return false };
        [eConsole, eMultimedia, eCommunications].iter().all(|r| p.set_default(PCWSTR(id.as_ptr()), *r).is_ok())
    }
}

/// A program with an open sound stream.
#[derive(Clone, Debug)]
pub struct Heard {
    pub exe: String,
    pub peak: f32,
    pub muted: bool,
}

/// Calls `f` for every running stream of every device of one kind.
unsafe fn streams(en: &IMMDeviceEnumerator, flow: EDataFlow, mut f: impl FnMut(u32, &IAudioSessionControl2)) -> Result<()> {
    let devs = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    for d in 0..devs.GetCount()? {
        let Ok(all) = devs.Item(d).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)).and_then(|m| m.GetSessionEnumerator()) else { continue };
        for i in 0..all.GetCount().unwrap_or(0) {
            let Ok(s) = all.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
            if s.GetState().is_ok_and(|s| s == AudioSessionStateActive) && s.IsSystemSoundsSession().0 != 0 {
                f(s.GetProcessId().unwrap_or(0), &s);
            }
        }
    }
    Ok(())
}

/// Who is playing something? Programs that also listen to the microphone are
/// left out: that is a call, not music.
pub fn heard(en: &IMMDeviceEnumerator) -> Vec<Heard> {
    let mut v: Vec<Heard> = vec![];
    unsafe {
        let _ = streams(en, eRender, |pid, s| {
            let exe = crate::apps::owner_exe(pid);
            if pid == std::process::id() || exe.is_empty() {
                return;
            }
            let peak = s.cast::<IAudioMeterInformation>().and_then(|m| m.GetPeakValue()).unwrap_or(0.0);
            let muted = s.cast::<ISimpleAudioVolume>().and_then(|v| v.GetMute()).is_ok_and(|m| m.as_bool());
            match v.iter_mut().find(|h| h.exe == exe) {
                Some(h) => (h.peak, h.muted) = (h.peak.max(peak), h.muted || muted),
                None => v.push(Heard { exe, peak, muted }),
            }
        });
        if !v.is_empty() {
            let _ = streams(en, eCapture, |pid, _| {
                let exe = crate::apps::owner_exe(pid);
                v.retain(|h| h.exe != exe);
            });
        }
    }
    v
}

pub fn mute(en: &IMMDeviceEnumerator, exe: &str, on: bool) {
    unsafe {
        let _ = streams(en, eRender, |pid, s| {
            if crate::apps::owner_exe(pid) == exe {
                let _ = s.cast::<ISimpleAudioVolume>().and_then(|v| v.SetMute(on, std::ptr::null()));
            }
        });
    }
}

pub struct Audio {
    en: IMMDeviceEnumerator,
    dev_cb: IMMNotificationClient,
    vol_cb: IAudioEndpointVolumeCallback,
    ep: Option<(IAudioEndpointVolume, IAudioMeterInformation)>,
}

impl Audio {
    pub fn new() -> Result<Audio> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev_cb: IMMNotificationClient = DevCb.into();
            en.RegisterEndpointNotificationCallback(&dev_cb)?;
            let mut a = Audio { en, dev_cb, vol_cb: VolCb.into(), ep: None };
            a.rebind();
            Ok(a)
        }
    }

    /// Devices that are plugged in: outputs, or microphones.
    pub fn devices(&self, mics: bool) -> Vec<Device> {
        let flow = if mics { eCapture } else { eRender };
        unsafe {
            let now = self.en.GetDefaultAudioEndpoint(flow, eConsole).and_then(|d| d.GetId()).map(|p| take(p)).unwrap_or_default();
            let Ok(all) = self.en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return vec![] };
            (0..all.GetCount().unwrap_or(0))
                .filter_map(|i| {
                    let d = all.Item(i).ok()?;
                    let id = take(d.GetId().ok()?);
                    let full = d.OpenPropertyStore(STGM_READ).ok()?.GetValue(&PKEY_Device_FriendlyName).ok()?.to_string();
                    let (name, maker) = split(&full);
                    Some(Device { current: id == now, id, name, maker })
                })
                .collect()
        }
    }

    /// Runs `f` on the volume control of every program playing sound.
    unsafe fn sessions(&self, mut f: impl FnMut(String, ISimpleAudioVolume)) -> Result<()> {
        let d = self.en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let all = d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
        for i in 0..all.GetCount()? {
            let s: IAudioSessionControl2 = all.GetSession(i)?.cast()?;
            if s.GetState()? != AudioSessionStateExpired && s.IsSystemSoundsSession().0 != 0 {
                f(crate::apps::exe_of_pid(s.GetProcessId().unwrap_or(0)).to_lowercase(), s.cast()?);
            }
        }
        Ok(())
    }

    /// Programs with sound: path, name and volume.
    pub fn apps(&self) -> Vec<(String, String, f32)> {
        let mut v: Vec<(String, String, f32)> = vec![];
        unsafe {
            let _ = self.sessions(|exe, s| {
                if !exe.is_empty() && !v.iter().any(|a| a.0 == exe) {
                    let name = crate::apps::display_name(&exe, &exe);
                    let muted = s.GetMute().is_ok_and(|m| m.as_bool());
                    v.push((exe, name, if muted { 0.0 } else { s.GetMasterVolume().unwrap_or(1.0) }));
                }
            });
        }
        v.sort_by_key(|a| a.1.to_lowercase());
        v
    }

    /// Changes one program's volume; None if it is not playing anything.
    pub fn app_volume(&self, exe: &str, f: impl Fn(f32) -> f32) -> Option<f32> {
        let mut out = None;
        unsafe {
            let _ = self.sessions(|e, s| {
                if e == exe {
                    // Several sessions of one program move together.
                    let v = out.unwrap_or_else(|| f(s.GetMasterVolume().unwrap_or(1.0)).clamp(0.0, 1.0));
                    let _ = s.SetMasterVolume(v, std::ptr::null());
                    if v > 0.0 {
                        let _ = s.SetMute(false, std::ptr::null());
                    }
                    out = Some(v);
                }
            });
        }
        out
    }

    /// Attach to whatever the default output is now.
    pub fn rebind(&mut self) {
        unsafe {
            if let Some((v, _)) = self.ep.take() {
                let _ = v.UnregisterControlChangeNotify(&self.vol_cb);
            }
            self.ep = (|| -> Result<_> {
                let d = self.en.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
                v.RegisterControlChangeNotify(&self.vol_cb)?;
                Ok((v, d.Activate(CLSCTX_ALL, None)?))
            })()
            .ok();
        }
    }

    /// (level 0..1, muted)
    pub fn get(&self) -> (f32, bool) {
        self.ep.as_ref().map_or((0.0, true), |(v, _)| unsafe {
            (v.GetMasterVolumeLevelScalar().unwrap_or(0.0), v.GetMute().is_ok_and(|b| b.as_bool()))
        })
    }

    pub fn set(&self, level: f32) {
        if let Some((v, _)) = &self.ep {
            unsafe {
                let _ = v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
                if level > 0.0 {
                    let _ = v.SetMute(false, std::ptr::null());
                }
            }
        }
    }

    pub fn toggle_mute(&self) {
        if let Some((v, _)) = &self.ep {
            unsafe {
                let _ = v.SetMute(!self.get().1, std::ptr::null());
            }
        }
    }

    pub fn peak(&self) -> f32 {
        self.ep.as_ref().map_or(0.0, |(_, m)| unsafe { m.GetPeakValue().unwrap_or(0.0) })
    }
}

/// "Speakers (Realtek(R) Audio)" is a name and the hardware behind it.
fn split(full: &str) -> (String, String) {
    match full.split_once(" (") {
        Some((a, b)) if !a.is_empty() => (a.into(), b.strip_suffix(')').unwrap_or(b).into()),
        _ => (full.into(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    /// Needs real sound hardware; sets every role to what it already is.
    #[test]
    #[ignore]
    fn same_default_again() {
        use super::*;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let p: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL).unwrap();
            for flow in [eRender, eCapture] {
                for role in [eConsole, eMultimedia, eCommunications] {
                    let Ok(d) = en.GetDefaultAudioEndpoint(flow, role) else { continue };
                    let id = crate::text::wide(&take(d.GetId().unwrap()));
                    assert!(p.set_default(PCWSTR(id.as_ptr()), role).is_ok());
                }
            }
        }
    }

    #[test]
    fn device_names() {
        assert_eq!(super::split("Speakers (Realtek(R) Audio)"), ("Speakers".into(), "Realtek(R) Audio".into()));
        assert_eq!(super::split("Headset"), ("Headset".into(), "".into()));
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            if let Some((v, _)) = &self.ep {
                let _ = v.UnregisterControlChangeNotify(&self.vol_cb);
            }
            let _ = self.en.UnregisterEndpointNotificationCallback(&self.dev_cb);
        }
    }
}
