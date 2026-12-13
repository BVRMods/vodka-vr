//! `immersive`'s interface panel (`LARP_VR_HUD=panel`, the default): the
//! title's interface proper (what it keeps at the picture's edges and
//! corners: map, health, money, weapon, messages; and all of it while a
//! menu covers the picture's middle), cut out of each picture with its
//! see-through parts (`view.rs` `hud`: the title's own interface texture
//! where it fits the picture, else what the picture has over the colour
//! without the interface), shown on a flat panel of its own, while the
//! scene is drawn without it. Marks on the world (in the picture's middle)
//! stay on the scene, on what they mark. The panel stands level, never
//! tilted with the head (`LARP_VR_HUD_FOLLOW`):
//!
//! - `room` (the default): where the head faced at the last recentre.
//! - `lazy`: in front of the head, still while the head looks around
//!   inside it, and brought back in front, smoothly, once the head has
//!   turned well away from it. Its place moves with the head's.
//! - `head`: fixed in front of the head.

use openxr as xr;

use super::head;

/// Where the interface is shown in `immersive` (`LARP_VR_HUD`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Shown {
    /// On a panel of its own (`panel`, the default).
    Panel,
    /// In the scene, at one distance, where the picture has it (`world`).
    World,
}

pub(crate) fn parse_shown(value: Option<&str>) -> Shown {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("world" | "scene" | "0" | "off") => Shown::World,
        _ => Shown::Panel,
    }
}

/// How the panel follows the head (`LARP_VR_HUD_FOLLOW`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Follow {
    Lazy,
    Head,
    Room,
}

pub(crate) fn parse_follow(value: Option<&str>) -> Follow {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("head" | "locked") => Follow::Head,
        Some("lazy" | "follow") => Follow::Lazy,
        _ => Follow::Room,
    }
}

/// `lazy`: how far the head may turn from the panel's middle before it
/// follows, radians.
const LOOSE: f32 = 0.40;
/// `lazy`: once following, it comes this much of the way each second
/// (as a rate: e^-RATE of the gap is left after one second)...
const RATE: f32 = 6.0;
/// ...until it is this close to the head's direction (radians).
const SETTLED: f32 = 0.02;

/// The panel's direction in the room (`lazy`), kept from frame to frame.
#[derive(Default)]
pub(crate) struct Panel {
    /// Heading (as [`head::heading_pitch`]), once placed.
    at: Option<f32>,
    following: bool,
}

impl Panel {
    /// Put in front of the head again at the next [`Panel::place`].
    pub(crate) fn recenter(&mut self) {
        self.at = None;
        self.following = false;
    }

    /// The panel's middle, level, facing the head, `distance` in front of
    /// it in its heading and `height` up, for a frame `dt` seconds after
    /// the last: the room space's pose. `head` is the head's pose in the
    /// room.
    pub(crate) fn place(
        &mut self,
        head: xr::Posef,
        dt: f32,
        distance: f32,
        height: f32,
    ) -> xr::Posef {
        let (heading, _) = head::heading_pitch(head.orientation);
        let h = match self.at {
            None => heading,
            Some(h) => {
                let dh = wrap(heading - h);
                if !self.following && dh.abs() > LOOSE {
                    self.following = true;
                }
                if self.following {
                    let k = 1.0 - (-RATE * dt.clamp(0.0, 0.25)).exp();
                    let h = wrap(h + dh * k);
                    if wrap(heading - h).abs() < SETTLED {
                        self.following = false;
                    }
                    h
                } else {
                    h
                }
            }
        };
        self.at = Some(h);
        let facing = xr::Posef {
            orientation: head::from_heading_pitch(h, 0.0),
            position: head.position,
        };
        head::moved(facing, [0.0, height, -distance])
    }
}

/// `a` in -pi..pi.
fn wrap(a: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (a + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looking(heading: f32, pitch: f32) -> xr::Posef {
        xr::Posef {
            orientation: head::from_heading_pitch(heading, pitch),
            position: xr::Vector3f {
                x: 0.0,
                y: 1.6,
                z: 0.0,
            },
        }
    }

    fn direction(pose: xr::Posef, from: xr::Vector3f) -> (f32, f32) {
        let d = [
            pose.position.x - from.x,
            pose.position.y - from.y,
            pose.position.z - from.z,
        ];
        let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        ((-d[0]).atan2(-d[2]), (d[1] / n).asin())
    }

    #[test]
    fn the_panel_starts_level_in_front_of_the_head() {
        let mut panel = Panel::default();
        let head = looking(0.5, 0.3);
        let at = panel.place(head, 0.0, 2.0, 0.0);
        let (h, p) = direction(at, head.position);
        assert!((h - 0.5).abs() < 1e-4 && p.abs() < 1e-4, "{h} {p}");
        let (_, tilt) = head::heading_pitch(at.orientation);
        assert!(tilt.abs() < 1e-4, "{tilt}");
        let d = ((at.position.x - head.position.x).powi(2)
            + (at.position.y - head.position.y).powi(2)
            + (at.position.z - head.position.z).powi(2))
        .sqrt();
        assert!((d - 2.0).abs() < 1e-4, "{d}");
    }

    #[test]
    fn looking_around_inside_the_panel_leaves_it_be() {
        let mut panel = Panel::default();
        panel.place(looking(0.0, 0.0), 0.0, 2.0, 0.0);
        for _ in 0..100 {
            let head = looking(0.3, -0.6);
            let at = panel.place(head, 0.011, 2.0, 0.0);
            let (h, p) = direction(at, head.position);
            assert!(h.abs() < 1e-4 && p.abs() < 1e-4, "{h} {p}");
        }
    }

    #[test]
    fn turning_away_brings_it_back_in_front_smoothly() {
        let mut panel = Panel::default();
        panel.place(looking(0.0, 0.0), 0.0, 2.0, 0.0);
        let head = looking(1.2, 0.0);
        let first = direction(panel.place(head, 0.011, 2.0, 0.0), head.position).0;
        assert!(first > 0.0 && first < 0.2, "a step, not a jump: {first}");
        let mut h = first;
        for _ in 0..200 {
            h = direction(panel.place(head, 0.011, 2.0, 0.0), head.position).0;
        }
        assert!((h - 1.2).abs() < 0.03, "{h}");
        // Settled: a small look aside does not move it again.
        let aside = looking(1.4, 0.0);
        let still = direction(panel.place(aside, 0.011, 2.0, 0.0), aside.position).0;
        assert!((still - h).abs() < 1e-4, "{still} {h}");
    }

    #[test]
    fn it_follows_the_short_way_round() {
        let mut panel = Panel::default();
        panel.place(looking(3.0, 0.0), 0.0, 2.0, 0.0);
        let head = looking(-2.6, 0.0);
        let h = direction(panel.place(head, 0.05, 2.0, 0.0), head.position).0;
        // From 3.0 towards -2.6 through pi: up past 3.0 or wrapped below -3.
        assert!(h > 3.0 || h < -3.0, "{h}");
    }

    #[test]
    fn settings_read_as_written() {
        assert_eq!(parse_shown(None), Shown::Panel);
        assert_eq!(parse_shown(Some(" World ")), Shown::World);
        assert_eq!(parse_follow(None), Follow::Room);
        assert_eq!(parse_follow(Some("lazy")), Follow::Lazy);
        assert_eq!(parse_follow(Some("head")), Follow::Head);
        assert_eq!(parse_follow(Some("room")), Follow::Room);
    }
}
