//! Play in VR and Settings > VR: the game's VR output (`LARP_VR=1`) and its
//! `LARP_VR_*` switches (docs/vr.md). Kept apart from upstream's launch code.

use super::*;

/// The game's `LARP_VR_*` switches (docs/vr.md) the launcher once set from the
/// VR tab, now in settings.ini's `[vr]` section (`vr_settings`). Still managed:
/// one set by hand is cleared, so settings.ini decides.
pub(super) const VR_ENV_KEYS: &[&str] = &[
    "LARP_VR_MODE",
    "LARP_VR_STEREO",
    "LARP_VR_DEPTH",
    "LARP_VR_EYE_SCALE",
    "LARP_VR_FOV",
    "LARP_VR_PREDICT",
    "LARP_VR_FILL",
    "LARP_VR_HUD",
    "LARP_VR_HUD_FOLLOW",
    "LARP_VR_HUD_DISTANCE",
    "LARP_VR_RECENTER_DELAY",
    "LARP_VR_CONTROLLERS",
    "LARP_VR_HANDS",
    "LARP_VR_DISTANCE",
    "LARP_VR_SCREEN_WIDTH",
    "LARP_VR_CURVED",
    "LARP_VR_FOLLOW",
];

/// The OpenXR loader `vodka.exe` opens for VR output, beside it.
const OPENXR_LOADER: &str = "openxr_loader.dll";

/// Play in VR: the game's VR output on (`LARP_VR=1`, docs/vr.md), with the
/// OpenXR loader beside `vodka.exe` (`root`), or an error that says where
/// to get it. The VR options come from settings.ini.
///
/// With Resolution at Auto (`auto_resolution`) the game draws at its own
/// size, as it did before Auto followed the monitor: the headset shows the
/// picture, and a monitor's size (an ultrawide's 3440x1440, say) would give
/// it fewer pixels and the wrong shape. A size chosen in Settings still holds.
pub(super) fn vr_command(command: &mut Command, root: &Path, auto_resolution: bool) -> Result<()> {
    ensure!(
        root.join(OPENXR_LOADER).is_file(),
        "VR needs {OPENXR_LOADER} beside vodka.exe ({}). It comes with the VR release; or copy x64\\bin\\{OPENXR_LOADER} from the Khronos OpenXR SDK release.",
        root.display()
    );
    command.env("LARP_VR", "1");
    if auto_resolution {
        let resolution = SETTINGS.iter().find(|def| def.key == "resolution").unwrap();
        command.env_remove(resolution.env.unwrap());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_vr_switches_stay_managed() {
        assert!(VR_ENV_KEYS.iter().all(|key| is_managed_larp_env(key)));
        assert!(!is_managed_larp_env("LARP_VR"));
    }

    #[test]
    fn vr_turns_vr_on_only_with_the_openxr_loader_beside_the_game() {
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new("vodka.exe");
        let error = vr_command(&mut command, temp.path(), false).unwrap_err().to_string();
        assert!(error.contains(OPENXR_LOADER), "{error}");
        assert!(!command.get_envs().any(|(key, _)| key == "LARP_VR"));

        fs::write(temp.path().join(OPENXR_LOADER), b"").unwrap();
        vr_command(&mut command, temp.path(), false).unwrap();
        let vr = command.get_envs().find(|(key, _)| *key == "LARP_VR");
        assert_eq!(vr, Some((std::ffi::OsStr::new("LARP_VR"), Some(std::ffi::OsStr::new("1")))));
        // The VR options are settings.ini's, not the environment's.
        assert!(!command.get_envs().any(|(key, _)| VR_ENV_KEYS.contains(&key.to_str().unwrap())));
    }

    #[test]
    fn vr_on_auto_resolution_leaves_the_size_to_the_game() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(OPENXR_LOADER), b"").unwrap();
        let size = |auto: bool| {
            let mut command = Command::new("vodka.exe");
            command.env("LARP_RESOLUTION", "3440x1440");
            vr_command(&mut command, temp.path(), auto).unwrap();
            command.get_envs().find(|(key, _)| *key == "LARP_RESOLUTION").map(|(_, value)| value.map(|v| v.to_owned()))
        };
        // Auto: removed, so the game's own size holds (and none is inherited).
        assert_eq!(size(true), Some(None));
        // A size chosen in Settings stays.
        assert_eq!(size(false), Some(Some("3440x1440".into())));
    }
}
