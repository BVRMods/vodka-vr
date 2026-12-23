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

/// Whether the output `device`, called `name`, is a PlayStation controller's.
///
/// # Safety
/// COM is up on this thread.
#[cfg(windows)]
pub(crate) unsafe fn is_controller(device: &windows::Win32::Media::Audio::IMMDevice, name: &str) -> bool {
    use windows::Win32::Media::Audio::IDeviceTopology;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
    // SAFETY: COM calls on the endpoint; the string is ours to free.
    let path = unsafe {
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
    };
    is_pad(path.as_deref(), name)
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
