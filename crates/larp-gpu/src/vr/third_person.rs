//! `immersive`, third person: the camera stays behind the player while the
//! head looks round.
//!
//! In first person the head turns the title's camera through its look
//! function (`head`, `larp-hle` `mouselook`). The title's third-person
//! cameras, on foot and in a vehicle, turn by going round the player (or the
//! vehicle), so handed the head's turn the same way they swung out to the
//! player's side at a look to the side. In third person the title's look is
//! given none of the head's turn (the right stick still turns its camera
//! round the player, as without a headset); instead the camera frame the
//! game viewport's camera is made from (`apps/larp` `hooks`,
//! `camera_applied`) is turned where it stands, by [`turned`]: the title's
//! heading plus the head's from the room's forward, and the head's pitch
//! (against the seat in a vehicle, the horizon on foot).

use std::f32::consts::{PI, TAU};

use super::head;

/// The most the camera is pitched up or down (radians): short of straight,
/// where its heading is lost.
const STEEPEST: f32 = 1.45;

/// Whether the camera hook is wanted for it: VR on with the head turning the
/// title's camera.
pub fn wanted() -> bool {
    super::head_look_asked()
}

/// Whether the camera is turned where it stands now, not by the title's
/// look: `immersive` shown, in third person.
pub(crate) fn in_place() -> bool {
    wanted() && super::immersive_shown() && !crate::framewarp::first_person()
}

fn wrap(a: f32) -> f32 {
    (a + PI).rem_euclid(TAU) - PI
}

/// From the title's game camera frame, on its thread: its forward (Z up),
/// and its rows right, forward and up to give it instead, turned by the head
/// where it stands, while [`in_place`].
pub fn turned(forward: [f32; 3]) -> Option<[[f32; 3]; 3]> {
    if !in_place() || !head::live() {
        return None;
    }
    // The head the title's look asked for last (this frame's), as the eyes
    // take the picture to have been turned to.
    let head = head::given().or_else(head::latest)?;
    let (heading, pitch) = head::heading_pitch(head.pose.orientation);
    let turn = wrap(heading - head::forward_heading()?);
    // In a vehicle the seat is the room: the head's pitch against it.
    let level = super::seat_axes().map_or(0.0, |s| s[1][2].clamp(-1.0, 1.0).asin());
    from_turn(forward, turn, level + pitch)
}

/// [`turned`]'s working: the camera looking along `forward`, turned by
/// `turn` (radians, counter-clockwise from above) from its heading and
/// pitched to `pitch` (radians, up).
fn from_turn(forward: [f32; 3], turn: f32, pitch: f32) -> Option<[[f32; 3]; 3]> {
    let flat = forward[0].hypot(forward[1]);
    if !(flat > 1e-4 && turn.is_finite() && pitch.is_finite()) {
        return None;
    }
    let heading = forward[1].atan2(forward[0]) + turn;
    let (sh, ch) = heading.sin_cos();
    let (sp, cp) = pitch.clamp(-STEEPEST, STEEPEST).sin_cos();
    Some([[sh, -ch, 0.0], [ch * cp, sh * cp, sp], [-ch * sp, -sh * sp, cp]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    }

    #[test]
    fn the_head_turns_the_camera_from_the_titles_heading() {
        // The title looking along +Y, a little down.
        let rows = from_turn([0.0, 0.97, -0.24], 0.5, -0.3).unwrap();
        let heading = rows[1][1].atan2(rows[1][0]);
        assert!((heading - (std::f32::consts::FRAC_PI_2 + 0.5)).abs() < 1e-4);
        assert!((rows[1][2] - (-0.3f32).sin()).abs() < 1e-4);
        // Square, unit, right-handed (right x forward = up), right level.
        for r in rows {
            assert!((dot(r, r) - 1.0).abs() < 1e-4);
        }
        assert!(dot(rows[0], rows[1]).abs() < 1e-4 && dot(rows[1], rows[2]).abs() < 1e-4);
        assert!(near(cross(rows[0], rows[1]), rows[2]));
        assert_eq!(rows[0][2], 0.0);
    }

    #[test]
    fn facing_ahead_and_level_it_looks_where_the_title_does_level() {
        let rows = from_turn([0.6, -0.8, 0.0], 0.0, 0.0).unwrap();
        assert!(near(rows[1], [0.6, -0.8, 0.0]));
        assert!(near(rows[2], [0.0, 0.0, 1.0]));
    }

    #[test]
    fn straight_up_or_down_is_not_reached_and_no_heading_is_none() {
        let rows = from_turn([1.0, 0.0, 0.0], 0.0, 3.0).unwrap();
        assert!((rows[1][2] - STEEPEST.sin()).abs() < 1e-4);
        assert!(from_turn([0.0, 0.0, -1.0], 0.2, 0.0).is_none());
        assert!(from_turn([1.0, 0.0, 0.0], f32::NAN, 0.0).is_none());
    }
}
