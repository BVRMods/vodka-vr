//! Which of Windows' sound outputs is a PlayStation controller: by the USB
//! device behind it, as names differ by language and an Xbox pad's headset
//! is a "Wireless Controller" as well.

/// DualSense, DualSense Edge, DualShock 4 (two) and Sony's wireless adapter.
/// Not the vendor alone: Sony's headsets share it.
const PADS: [&str; 5] = ["pid_0ce6", "pid_0df2", "pid_05c4", "pid_09cc", "pid_0ba0"];

/// Whether a device path is one of [`PADS`].
fn is_pad_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.contains("vid_054c") && PADS.iter().any(|pid| path.contains(pid))
}

/// Where Windows or Wine does not say what device is behind the output.
fn is_pad_name(name: &str) -> bool {
    name.contains("DualSense") || name.contains("Wireless Controller") && !name.contains("Xbox")
}

fn is_pad(path: Option<&str>, name: &str) -> bool {
    match path {
        // A path without a USB id (Bluetooth's, a virtual one) says nothing.
        Some(path) if path.to_ascii_lowercase().contains("vid_") => is_pad_path(path),
        _ => is_pad_name(name),
    }
}

/// The two with actuators and a speaker on their sound output.
const DUALSENSES: [u16; 2] = [0x0ce6, 0x0df2];

/// Whether the output is a DualSense's or a DualSense Edge's, and which of the
/// two; `Some(None)` where only its name says so. Narrower than [`is_pad`],
/// which is what the game's own sound keeps off.
#[cfg_attr(not(windows), allow(dead_code))]
fn dualsense_of(path: Option<&str>, name: &str) -> Option<Option<u16>> {
    match path.map(str::to_ascii_lowercase) {
        Some(path) if path.contains("vid_") => {
            let product = |id: &u16| path.contains("vid_054c") && path.contains(&format!("pid_{id:04x}"));
            DUALSENSES.into_iter().find(product).map(Some)
        }
        _ => is_pad_name(name).then_some(None),
    }
}

/// Whether the output `device`, called `name`, is a PlayStation controller's.
///
/// # Safety
/// COM is up on this thread.
#[cfg(windows)]
pub(crate) unsafe fn is_controller(device: &windows::Win32::Media::Audio::IMMDevice, name: &str) -> bool {
    // SAFETY: the caller's.
    is_pad(unsafe { behind(device) }.as_deref(), name)
}

/// [`dualsense_of`] of the output `device`, called `name`.
///
/// # Safety
/// As [`is_controller`].
#[cfg(windows)]
pub(crate) unsafe fn dualsense(device: &windows::Win32::Media::Audio::IMMDevice, name: &str) -> Option<Option<u16>> {
    // SAFETY: the caller's.
    dualsense_of(unsafe { behind(device) }.as_deref(), name)
}

/// The path of the device behind an output, where Windows says.
///
/// # Safety
/// As [`is_controller`].
#[cfg(windows)]
unsafe fn behind(device: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    use windows::Win32::Media::Audio::IDeviceTopology;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
    // SAFETY: COM calls on the endpoint; the string is ours to free.
    unsafe {
        device
            .Activate::<IDeviceTopology>(CLSCTX_ALL, None)
            .and_then(|topology| topology.GetConnector(0))
            .and_then(|connector| connector.GetDeviceIdConnectedTo())
            .ok()
            .map(|id| {
                let text = id.to_string().unwrap_or_default();
                CoTaskMemFree(Some(id.0 as *const _));
                text
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controllers_output_is_told_by_its_usb_id() {
        let path = |ids: &str| format!(r"{{2}}.\\?\usb#{ids}&mi_00#7&1&0&0000#{{6994ad04-93ef-11d0-a3cc-00a0c9223196}}\global/00010001");
        for (ids, name, wanted) in [
            ("VID_054C&PID_0CE6", "Speakers (DualSense Wireless Controller)", true),
            ("vid_054c&pid_0df2", "Lautsprecher (DualSense Edge Wireless Controller)", true),
            ("vid_054c&pid_0ce6", "a name of the player's own", true),
            ("vid_054c&pid_05c4", "Speakers (Wireless Controller)", true),
            ("vid_054c&pid_09cc", "Speakers (Wireless Controller)", true),
            ("vid_054c&pid_0ba0", "Speakers (Wireless Controller)", true),
            // A Sony headset, an Xbox pad's, a sound card.
            ("vid_054c&pid_0d58", "Speakers (WH-1000XM4)", false),
            ("vid_045e&pid_0b12", "Headset (Xbox Wireless Controller)", false),
            ("vid_1532&pid_0ce6", "Speakers (Wireless Controller)", false),
        ] {
            assert_eq!(is_pad(Some(&path(ids)), name), wanted, "{ids} {name}");
        }
    }

    /// The actuators and the speaker are a DualSense's and an Edge's alone.
    #[test]
    fn only_a_dualsense_or_an_edge_is_played_on() {
        let of = |ids: &str| dualsense_of(Some(&format!(r"{{2}}.\\?\usb#{ids}&mi_00#7&1&0&0000")), "Speakers (Wireless Controller)");
        assert_eq!(of("VID_054C&PID_0CE6"), Some(Some(0x0ce6)));
        assert_eq!(of("vid_054c&pid_0df2"), Some(Some(0x0df2)));
        for other in ["vid_054c&pid_05c4", "vid_054c&pid_09cc", "vid_054c&pid_0ba0", "vid_054c&pid_0d58", "vid_1532&pid_0ce6"] {
            assert_eq!(of(other), None, "{other}");
        }
        assert_eq!(dualsense_of(None, "Speakers (DualSense Wireless Controller)"), Some(None));
        assert_eq!(dualsense_of(None, "Speakers (Realtek(R) Audio)"), None);
    }

    #[test]
    fn and_by_its_name_only_where_no_id_is_told() {
        for path in [None, Some(""), Some(r"\\?\hdaudio#func_01")] {
            assert!(is_pad(path, "Speakers (DualSense Wireless Controller)"));
            assert!(is_pad(path, "Speakers (Wireless Controller)"));
            assert!(!is_pad(path, "Headset (Xbox Wireless Controller)"));
            assert!(!is_pad(path, "Speakers (Realtek(R) Audio)"));
        }
    }
}
