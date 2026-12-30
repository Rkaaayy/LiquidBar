//! Nearby Wi-Fi networks, and joining them.
use crate::text::wide;
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::*;

#[derive(Clone, Default)]
pub struct Net {
    pub ssid: String,
    raw: Vec<u8>,
    /// Name of the saved profile, if this network is known.
    profile: Option<String>,
    /// 0..=3
    pub bars: u8,
    pub secure: bool,
    pub connected: bool,
    /// (authentication, encryption) for a new profile; None if it needs more
    /// than a password, as work and school networks do.
    kind: Option<(&'static str, &'static str)>,
}

impl Net {
    pub fn known(&self) -> bool {
        self.profile.is_some()
    }
    pub fn simple(&self) -> bool {
        self.kind.is_some()
    }
}

struct Client(HANDLE, GUID);
impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.0, None);
        }
    }
}

impl Client {
    unsafe fn open() -> Option<Client> {
        let (mut v, mut h) = (0, HANDLE::default());
        if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
            return None;
        }
        let mut c = Client(h, GUID::default());
        let mut l = std::ptr::null_mut();
        if WlanEnumInterfaces(h, None, &mut l) != 0 {
            return None;
        }
        let some = (*l).dwNumberOfItems > 0;
        if some {
            c.1 = (*l).InterfaceInfo[0].InterfaceGuid;
        }
        WlanFreeMemory(l as _);
        some.then_some(c)
    }

    /// SSID bytes we are connected to right now.
    unsafe fn current(&self) -> Option<Vec<u8>> {
        let (mut n, mut p) = (0, std::ptr::null_mut());
        if WlanQueryInterface(self.0, &self.1, wlan_intf_opcode_current_connection, None, &mut n, &mut p, None) != 0 {
            return None;
        }
        let a = &*(p as *const WLAN_CONNECTION_ATTRIBUTES);
        let s = &a.wlanAssociationAttributes.dot11Ssid;
        let r = (a.isState == wlan_interface_state_connected).then(|| bytes(s));
        WlanFreeMemory(p);
        r
    }
}

fn bytes(s: &DOT11_SSID) -> Vec<u8> {
    s.ucSSID[..(s.uSSIDLength as usize).min(32)].to_vec()
}

pub fn scan() {
    unsafe {
        if let Some(c) = Client::open() {
            WlanScan(c.0, &c.1, None, None, None);
        }
    }
}

/// None when Windows refuses, normally because location access is off.
pub fn list() -> Option<Vec<Net>> {
    unsafe {
        let c = Client::open()?;
        let mut l = std::ptr::null_mut();
        if WlanGetAvailableNetworkList(c.0, &c.1, 0, None, &mut l) != 0 {
            return None;
        }
        let all = std::slice::from_raw_parts((*l).Network.as_ptr(), (*l).dwNumberOfItems as usize);
        let mut v: Vec<Net> = vec![];
        for n in all {
            let raw = bytes(&n.dot11Ssid);
            if raw.is_empty() {
                continue; // hidden network
            }
            let len = n.strProfileName.iter().position(|c| *c == 0).unwrap_or(256);
            let secure = n.bSecurityEnabled.as_bool();
            let net = Net {
                ssid: String::from_utf8_lossy(&raw).into_owned(),
                raw,
                profile: (len > 0).then(|| String::from_utf16_lossy(&n.strProfileName[..len])),
                bars: (n.wlanSignalQuality / 26).min(3) as u8,
                secure,
                connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
                kind: match n.dot11DefaultAuthAlgorithm.0 {
                    _ if !secure => Some(("open", "none")),
                    4 => Some(("WPAPSK", "TKIP")),
                    7 => Some(("WPA2PSK", "AES")),
                    9 => Some(("WPA3SAE", "AES")),
                    10 => Some(("OWE", "AES")),
                    _ => None,
                },
            };
            // The same network is listed once per profile and radio.
            match v.iter_mut().find(|o| o.raw == net.raw) {
                Some(o) => {
                    let bars = o.bars.max(net.bars);
                    if (net.connected, net.known()) > (o.connected, o.known()) {
                        *o = net;
                    }
                    o.bars = bars;
                }
                None => v.push(net),
            }
        }
        WlanFreeMemory(l as _);
        v.sort_by_key(|n| (!n.connected, !n.known(), 3 - n.bars, n.ssid.to_lowercase()));
        Some(v)
    }
}

pub fn leave() {
    unsafe {
        if let Some(c) = Client::open() {
            WlanDisconnect(c.0, &c.1, None);
        }
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn profile_xml(n: &Net, pass: &str) -> Option<String> {
    let (auth, enc) = n.kind?;
    let hex: String = n.raw.iter().map(|b| format!("{b:02X}")).collect();
    let key = if pass.is_empty() {
        String::new()
    } else {
        format!("<sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>", xml(pass))
    };
    Some(format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{0}</name>\
         <SSIDConfig><SSID><hex>{hex}</hex><name>{0}</name></SSID></SSIDConfig><connectionType>ESS</connectionType>\
         <connectionMode>auto</connectionMode><MSM><security><authEncryption><authentication>{auth}</authentication>\
         <encryption>{enc}</encryption><useOneX>false</useOneX></authEncryption>{key}</security></MSM></WLANProfile>",
        xml(&n.ssid)
    ))
}

/// Joins a network and waits for the outcome. Windows stores the password in
/// its own encrypted profile; a profile that did not work is removed again.
pub fn join(n: &Net, pass: &str) -> bool {
    unsafe {
        let Some(c) = Client::open() else { return false };
        let fresh = n.profile.is_none();
        let name = wide(n.profile.as_deref().unwrap_or(&n.ssid));
        if fresh {
            let Some(x) = profile_xml(n, pass) else { return false };
            let (x, mut why) = (wide(&x), 0);
            if WlanSetProfile(c.0, &c.1, 0, PCWSTR(x.as_ptr()), PCWSTR::null(), false, None, &mut why) != 0 {
                return false;
            }
        }
        let p = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(name.as_ptr()),
            dot11BssType: dot11_BSS_type_infrastructure,
            ..Default::default()
        };
        let mut ok = WlanConnect(c.0, &c.1, &p, None) == 0;
        if ok {
            let t = Instant::now();
            ok = loop {
                std::thread::sleep(Duration::from_millis(400));
                if c.current().as_ref() == Some(&n.raw) {
                    break true;
                }
                if t.elapsed() > Duration::from_secs(15) {
                    break false;
                }
            };
        }
        if !ok && fresh {
            WlanDeleteProfile(c.0, &c.1, PCWSTR(name.as_ptr()), None);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_escapes_text() {
        let n = Net { ssid: "A&B <5>".into(), raw: b"A&B <5>".to_vec(), secure: true, kind: Some(("WPA2PSK", "AES")), ..Default::default() };
        let x = profile_xml(&n, "p<a>\"ss&").unwrap();
        assert!(x.contains("<name>A&amp;B &lt;5&gt;</name>") && x.contains("<hex>412642203C353E</hex>"));
        assert!(x.contains("<keyMaterial>p&lt;a&gt;&quot;ss&amp;</keyMaterial>"));
        assert!(profile_xml(&Net { kind: None, ..n }, "x").is_none());
    }
}
