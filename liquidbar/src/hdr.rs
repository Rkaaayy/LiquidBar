//! Windows HDR for one display, by its device name (`\\.\DISPLAY1`).
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::LUID;

/// Windows 11 24H2 split "HDR" from "advanced colour"; older builds only know
/// the latter. These two requests are newer than the bindings.
#[repr(C)]
#[derive(Default)]
struct ColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: u32,
    bits: u32,
    mode: u32,
}
#[repr(C)]
struct SetState {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    on: u32,
}

fn header(kind: i32, size: usize, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(kind), size: size as u32, adapterId: adapter, id }
}

unsafe fn target(device: &str) -> Option<(LUID, u32)> {
    let (mut n, mut m) = (0, 0);
    GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m).ok().ok()?;
    let mut p = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
    let mut q = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
    QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut n, p.as_mut_ptr(), &mut m, q.as_mut_ptr(), None).ok().ok()?;
    p.iter().take(n as usize).find_map(|p| {
        let mut s = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: header(1, std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(), p.sourceInfo.adapterId, p.sourceInfo.id),
            ..Default::default()
        };
        let ok = DisplayConfigGetDeviceInfo(&mut s.header) == 0;
        let name = String::from_utf16_lossy(&s.viewGdiDeviceName);
        (ok && name.trim_end_matches('\0') == device).then_some((p.targetInfo.adapterId, p.targetInfo.id))
    })
}

/// 24H2's answer: bit 4 can do HDR, bit 5 switched on.
fn read_new(flags: u32) -> Option<bool> {
    (flags & 1 << 4 != 0).then_some(flags & 1 << 5 != 0)
}

/// The older answer: bit 0 "advanced colour" possible, bit 1 on. Ordinary
/// displays under automatic colour management say so too, but with bit 2 (wide
/// colour enforced) set; bit 3 means switched off for good.
fn read_old(flags: u32) -> Option<bool> {
    (flags & 0b1101 == 1).then_some(flags & 2 != 0)
}

/// On or off; None when the display cannot do HDR.
pub fn get(device: &str) -> Option<bool> {
    if crate::pretend("nohdr") {
        return None;
    }
    unsafe {
        let (a, id) = target(device)?;
        let mut v = ColorInfo2 { header: header(15, std::mem::size_of::<ColorInfo2>(), a, id), ..Default::default() };
        if DisplayConfigGetDeviceInfo(&mut v.header) == 0 {
            return read_new(v.flags);
        }
        let mut v = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: header(9, std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(), a, id),
            ..Default::default()
        };
        let ok = DisplayConfigGetDeviceInfo(&mut v.header) == 0;
        read_old(v.Anonymous.value).filter(|_| ok)
    }
}

/// How bright ordinary white is while HDR is on, in units of 80 nits.
pub fn white(device: &str) -> f32 {
    unsafe {
        let Some((a, id)) = target(device) else { return 2.5 };
        let mut v = DISPLAYCONFIG_SDR_WHITE_LEVEL { header: header(11, std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(), a, id), ..Default::default() };
        if DisplayConfigGetDeviceInfo(&mut v.header) == 0 { v.SDRWhiteLevel as f32 / 1000.0 } else { 2.5 }
    }
}

pub fn set(device: &str, on: bool) {
    unsafe {
        if let Some((a, id)) = target(device) {
            for kind in [16, 10] {
                let s = SetState { header: header(kind, std::mem::size_of::<SetState>(), a, id), on: on as u32 };
                if DisplayConfigSetDeviceInfo(&s.header) == 0 {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_hdr_counts() {
        assert_eq!(read_new(0), None); // plain display
        assert_eq!(read_new(0b11), None); // wide colour, but no HDR
        assert_eq!(read_new(0b01_0001), Some(false));
        assert_eq!(read_new(0b11_0011), Some(true));
        assert_eq!(read_old(0), None);
        assert_eq!(read_old(0b0111), None); // wide colour, but no HDR
        assert_eq!(read_old(0b1001), None); // blocked
        assert_eq!(read_old(0b0001), Some(false));
        assert_eq!(read_old(0b0011), Some(true));
        assert_eq!(get("no such display"), None);
    }
}
