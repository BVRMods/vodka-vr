//! How strong the motors go out (F10's Vibration Strength), the same over USB
//! and Bluetooth at every step.

use larp_game::settings::ControllerOption;

/// Louder than this the levels made stronger bend.
const KNEE: f32 = 0.5;
/// Vibration Strength's default, its strongest step: what a PS5 sends at its
/// own default, "Strong (Standard)".
pub(in super::super) const STRENGTH: f32 = 1.0;

/// Vibration Strength now: 1 for the motors as they are (a PS5's), the
/// default, and 0 for off. None while the title's own vibration setting is
/// off, and while the keyboard and mouse or another pad are in use.
pub(in super::super) fn strength() -> f32 {
    if !super::super::Feedback::current().enabled() || super::super::playstation_aside() {
        return 0.0;
    }
    super::super::options::chosen(ControllerOption::VibrationStrength).unwrap_or(STRENGTH)
}

/// The level `x` (0 to 1) made `strength` times stronger: exact up to
/// [`KNEE`], bent from there so that full stays full and what was apart stays
/// apart. At 1 and below it is `x * strength`.
pub(in super::super) fn level(x: f32, strength: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if strength <= 1.0 || x * strength <= KNEE {
        return x * strength.max(0.0);
    }
    let from = KNEE / strength;
    let part = (x - from) / (1.0 - from);
    let slope = (strength - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * slope * part / (1.0 + (slope - 1.0) * part)
}

/// The motors' speeds as strong as the setting says, on either connection.
pub(in super::super) fn motors((low, high): (u16, u16), strength: f32) -> (u16, u16) {
    if strength == 1.0 {
        return (low, high);
    }
    let one = |speed: u16| (level(f32::from(speed) / 65535.0, strength) * 65535.0).round() as u16;
    (one(low), one(high))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_strongest_step_and_off_is_silent() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_vibration_strength").unwrap();
        let default = def.choices.iter().find(|c| Some(c.text) == def.target.layer_default()).unwrap();
        assert_eq!((default.text, default.value as f32), ("10", STRENGTH));
        assert_eq!(def.choices.last().map(|c| c.text), Some("10"));
        let off = def.choices.iter().find(|c| c.text == "off").unwrap().value as f32;
        assert_eq!(motors((65535, 300), off), (0, 0));
    }

    #[test]
    fn the_default_changes_nothing_at_all() {
        for speeds in [(0, 0), (1, 65535), (12345, 300)] {
            assert_eq!(motors(speeds, 1.0), speeds);
        }
    }

    #[test]
    fn levels_rise_with_the_step_and_never_pass_full() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_vibration_strength").unwrap();
        let steps: Vec<f32> = def.choices.iter().skip(1).map(|c| c.value as f32).collect();
        for pair in steps.windows(2) {
            for i in 1..=100 {
                let x = i as f32 / 100.0;
                let (weaker, stronger) = (level(x, pair[0]), level(x, pair[1]));
                assert!(stronger <= 1.0 && stronger >= weaker - 1e-6, "{x} at {pair:?}: {weaker} {stronger}");
                assert!(level(x, pair[1]) > level(x - 0.01, pair[1]), "{x} at {}", pair[1]);
            }
        }
        // Weak effects are exactly that much stronger, full stays full.
        assert!((level(0.1, 2.5) - 0.25).abs() < 1e-6 && (level(1.0, 2.5) - 1.0).abs() < 1e-6);
        assert!((level(1.0, 0.25) - 0.25).abs() < 1e-6);
        // No step where the bend begins or the strength passes 100%.
        assert!((level(0.2501, 2.0) - level(0.2499, 2.0)).abs() < 1e-3);
        assert!((level(0.9, 1.0001) - 0.9).abs() < 1e-3);
        assert_eq!(motors((0, 65535), 2.5), (0, 65535));
        assert_eq!(motors((20000, 65535), 0.5), (10000, 32768));
        assert!(motors((20000, 0), 2.0).0 > 30000);
    }
}
