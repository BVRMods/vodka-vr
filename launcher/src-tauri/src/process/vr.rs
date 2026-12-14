//! Play in VR and Settings > VR: the game's VR output (`LARP_VR=1`) and its
//! `LARP_VR_*` switches (docs/vr.md). Kept apart from upstream's launch code.

use super::*;

/// Settings > VR as the game's `LARP_VR_*` switches (docs/vr.md). Set by Play in
/// VR only (the game reads them only with `LARP_VR=1`), and managed: one set by
/// hand is cleared, so Play and shader preparation run as upstream's.
pub(super) const VR_ENV_KEYS: &[&str] = &[
    "LARP_VR_MODE",
    "LARP_VR_STEREO",
    "LARP_VR_DEPTH",
    "LARP_VR_EYE_SCALE",
    "LARP_VR_FOV",
    "LARP_VR_6DOF",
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

/// The values for [`VR_ENV_KEYS`], in that order: a choice the game does not
/// know becomes its default, a number is kept to the game's range.
pub(super) fn vr_env(launch: &config::LaunchOptions) -> Vec<(&'static str, String)> {
    let choice = |value: &str, known: &[&str]| -> String {
        if known.contains(&value) { value } else { known[0] }.to_owned()
    };
    let number = |value: f64, min: f64, max: f64, default: f64| -> String {
        if value.is_finite() { value.clamp(min, max) } else { default }.to_string()
    };
    let flag = |on: bool| if on { "1" } else { "0" }.to_owned();
    vec![
        ("LARP_VR_MODE", choice(&launch.vr_mode, &["immersive", "screen"])),
        ("LARP_VR_STEREO", choice(&launch.vr_stereo, &["depth", "hybrid", "alternate", "pairs", "mono"])),
        ("LARP_VR_DEPTH", number(launch.vr_depth, 0.1, 4.0, 1.0)),
        ("LARP_VR_EYE_SCALE", number(launch.vr_eye_scale, 0.3, 1.5, 0.7)),
        ("LARP_VR_FOV", choice(&launch.vr_fov, &["auto", "game"])),
        ("LARP_VR_6DOF", choice(&launch.vr_six_dof, &["1", "picture", "0"])),
        ("LARP_VR_PREDICT", choice(&launch.vr_predict, &["0", "1", "move"])),
        ("LARP_VR_FILL", flag(launch.vr_fill)),
        ("LARP_VR_HUD", choice(&launch.vr_hud, &["panel", "world"])),
        ("LARP_VR_HUD_FOLLOW", choice(&launch.vr_hud_follow, &["room", "lazy", "head"])),
        ("LARP_VR_HUD_DISTANCE", number(launch.vr_hud_distance, 0.5, 50.0, 1.5)),
        ("LARP_VR_RECENTER_DELAY", launch.vr_recenter_delay.min(10).to_string()),
        ("LARP_VR_CONTROLLERS", flag(launch.vr_controllers)),
        ("LARP_VR_HANDS", flag(launch.vr_hands)),
        ("LARP_VR_DISTANCE", number(launch.vr_distance, 0.5, 50.0, 3.0)),
        ("LARP_VR_SCREEN_WIDTH", number(launch.vr_screen_width, 0.25, 100.0, 4.0)),
        ("LARP_VR_CURVED", flag(launch.vr_curved)),
        ("LARP_VR_FOLLOW", flag(launch.vr_follow)),
    ]
}

/// The OpenXR loader `vodka.exe` opens for VR output, beside it.
const OPENXR_LOADER: &str = "openxr_loader.dll";

/// Play in VR: the game's VR output on (`LARP_VR=1`, docs/vr.md), with the
/// OpenXR loader beside `vodka.exe` (`root`), or an error that says where
/// to get it, and the VR tab's switches ([`vr_env`]) from `launch`.
pub(super) fn vr_command(command: &mut Command, root: &Path, launch: &config::LaunchOptions) -> Result<()> {
    ensure!(
        root.join(OPENXR_LOADER).is_file(),
        "VR needs {OPENXR_LOADER} beside vodka.exe ({}). It comes with the VR release; or copy x64\\bin\\{OPENXR_LOADER} from the Khronos OpenXR SDK release.",
        root.display()
    );
    command.env("LARP_VR", "1").envs(vr_env(launch));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vr_settings_are_every_managed_vr_switch_in_range() {
        let mut launch = config::LaunchOptions::default();
        let keys: Vec<_> = vr_env(&launch).into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, VR_ENV_KEYS);
        assert!(VR_ENV_KEYS.iter().all(|key| is_managed_larp_env(key)));
        assert!(!is_managed_larp_env("LARP_VR"));
        let value = |launch: &config::LaunchOptions, key: &str| {
            vr_env(launch).into_iter().find(|(k, _)| *k == key).unwrap().1
        };
        assert_eq!(value(&launch, "LARP_VR_EYE_SCALE"), "0.7");
        assert_eq!(value(&launch, "LARP_VR_6DOF"), "1");
        launch.vr_depth = 9.0;
        launch.vr_eye_scale = f64::NAN;
        launch.vr_stereo = "sideways".into();
        launch.vr_recenter_delay = 99;
        assert_eq!(value(&launch, "LARP_VR_DEPTH"), "4");
        assert_eq!(value(&launch, "LARP_VR_EYE_SCALE"), "0.7");
        assert_eq!(value(&launch, "LARP_VR_STEREO"), "depth");
        assert_eq!(value(&launch, "LARP_VR_RECENTER_DELAY"), "10");
    }

    #[test]
    fn vr_turns_vr_on_only_with_the_openxr_loader_beside_the_game() {
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new("vodka.exe");
        let launch = config::LaunchOptions::default();
        let error = vr_command(&mut command, temp.path(), &launch).unwrap_err().to_string();
        assert!(error.contains(OPENXR_LOADER), "{error}");
        assert!(!command.get_envs().any(|(key, _)| key == "LARP_VR"));

        fs::write(temp.path().join(OPENXR_LOADER), b"").unwrap();
        vr_command(&mut command, temp.path(), &launch).unwrap();
        let vr = command.get_envs().find(|(key, _)| *key == "LARP_VR");
        assert_eq!(vr, Some((std::ffi::OsStr::new("LARP_VR"), Some(std::ffi::OsStr::new("1")))));
        // With the VR tab's switches, which a plain Play leaves unset.
        let set: Vec<_> = command.get_envs().filter_map(|(key, _)| key.to_str()).collect();
        assert!(VR_ENV_KEYS.iter().all(|key| set.contains(key)), "{set:?}");
    }
}
