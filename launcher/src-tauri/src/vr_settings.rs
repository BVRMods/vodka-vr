//! Settings > VR lives in settings.ini's `[vr]` section, where the game's F10
//! menu changes it too (docs/vr.md). Launchers before that kept the VR tab in
//! launcher-config.json and passed it as `LARP_VR_*`; [`migrate`] moves those
//! values into settings.ini once.

use std::path::Path;

use anyhow::Result;

use crate::{
    config::{self, LaunchOptions},
    settings::{self, SETTINGS, Values},
};

fn def(key: &str) -> Option<&'static settings::Setting> {
    SETTINGS.iter().find(|def| def.key == key)
}

/// The choice of `key` whose text is `text`.
fn word(key: &str, text: &str) -> Option<&'static str> {
    def(key)?.choices.iter().find(|c| c.text == text).map(|c| c.text)
}

/// The choice of `key` nearest `value`.
fn nearest(key: &str, value: f64) -> Option<&'static str> {
    if !value.is_finite() {
        return None;
    }
    def(key)?
        .choices
        .iter()
        .min_by(|a, b| (a.value - value).abs().total_cmp(&(b.value - value).abs()))
        .map(|c| c.text)
}

/// The old VR tab's values as settings.ini's, those that are not the default.
pub fn from_launch(l: &LaunchOptions) -> Values {
    let on = |b: bool| if b { "on" } else { "off" };
    let entries = [
        ("vr_mode", word("vr_mode", &l.vr_mode)),
        ("vr_stereo", word("vr_stereo", if l.vr_stereo == "mono" { "off" } else { &l.vr_stereo })),
        ("vr_depth", nearest("vr_depth", l.vr_depth)),
        ("vr_eye_scale", nearest("vr_eye_scale", l.vr_eye_scale)),
        ("vr_fov", word("vr_fov", if l.vr_fov == "game" { "game" } else { "headset" })),
        (
            "vr_predict",
            word(
                "vr_predict",
                match l.vr_predict.as_str() {
                    "1" => "on",
                    "move" => "movement",
                    _ => "off",
                },
            ),
        ),
        ("vr_fill", word("vr_fill", on(l.vr_fill))),
        ("vr_recenter_delay", nearest("vr_recenter_delay", f64::from(l.vr_recenter_delay))),
        ("vr_hud", word("vr_hud", &l.vr_hud)),
        ("vr_hud_follow", word("vr_hud_follow", &l.vr_hud_follow)),
        ("vr_hud_distance", nearest("vr_hud_distance", l.vr_hud_distance)),
        ("vr_controllers", word("vr_controllers", on(l.vr_controllers))),
        ("vr_hands", word("vr_hands", on(l.vr_hands))),
        ("vr_distance", nearest("vr_distance", l.vr_distance)),
        ("vr_screen_width", nearest("vr_screen_width", l.vr_screen_width)),
        ("vr_curved", word("vr_curved", on(l.vr_curved))),
        ("vr_follow", word("vr_follow", on(l.vr_follow))),
    ];
    entries
        .into_iter()
        .filter_map(|(key, text)| {
            let text = text?;
            (Some(text) != def(key)?.target.layer_default()).then(|| (key.to_owned(), text.to_owned()))
        })
        .collect()
}

/// Once, with a data directory chosen: the old VR tab's values into
/// settings.ini, for each VR option the file does not set already. Whether
/// `launch` changed (to be saved). A VR tab left at its defaults moves
/// nothing and is never marked: the old values no longer change.
pub fn migrate(launch: &mut LaunchOptions, data_dir: &Path) -> Result<bool> {
    if launch.vr_settings_moved || data_dir.as_os_str().is_empty() {
        return Ok(false);
    }
    let moved = from_launch(launch);
    if moved.is_empty() {
        return Ok(false);
    }
    let dir = config::data_dir(data_dir)?;
    let current = settings::load(&dir)?;
    let changes: Values = moved
        .into_iter()
        .filter(|(key, _)| !current.contains_key(key))
        .collect();
    if !changes.is_empty() {
        settings::save(&dir, &changes)?;
    }
    launch.vr_settings_moved = true;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_vr_tab_moves_nothing_and_every_option_is_in_the_table() {
        let launch = LaunchOptions::default();
        assert!(from_launch(&launch).is_empty(), "{:?}", from_launch(&launch));
        let vr: Vec<_> = SETTINGS.iter().filter(|def| def.page == settings::Page::Vr).collect();
        assert_eq!(vr.len(), 17);
    }

    #[test]
    fn changed_values_move_as_the_nearest_choice() {
        let mut launch = LaunchOptions::default();
        launch.vr_stereo = "mono".into();
        launch.vr_predict = "move".into();
        launch.vr_hands = false;
        launch.vr_distance = 7.2;
        launch.vr_depth = f64::NAN;
        let moved = from_launch(&launch);
        assert_eq!(moved.get("vr_stereo").map(String::as_str), Some("off"));
        assert_eq!(moved.get("vr_predict").map(String::as_str), Some("movement"));
        assert_eq!(moved.get("vr_hands").map(String::as_str), Some("off"));
        assert_eq!(moved.get("vr_distance").map(String::as_str), Some("8"));
        assert_eq!(moved.len(), 4);
    }

    #[test]
    fn the_move_keeps_what_the_file_sets_and_happens_once() {
        let temp = tempfile::tempdir().unwrap();
        let ini = settings::path(temp.path());
        std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
        std::fs::write(&ini, "[vr]\r\nvr_distance = 2\r\n").unwrap();
        let mut launch = LaunchOptions::default();
        launch.vr_distance = 10.0;
        launch.vr_curved = false;
        assert!(migrate(&mut launch, temp.path()).unwrap());
        let values = settings::load(temp.path()).unwrap();
        assert_eq!(values.get("vr_distance").map(String::as_str), Some("2"));
        assert_eq!(values.get("vr_curved").map(String::as_str), Some("off"));
        assert!(launch.vr_settings_moved);
        std::fs::write(&ini, "").unwrap();
        assert!(!migrate(&mut launch, temp.path()).unwrap());
        assert!(settings::load(temp.path()).unwrap().is_empty());
    }
}
