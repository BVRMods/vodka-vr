//! The headset's controllers as the title's gamepad (`LARP_VR_CONTROLLERS`,
//! default on).
//!
//! Each gamepad control is an OpenXR action, bound by default to the
//! control in the same place on the controllers:
//!
//! - Steam Frame controllers (`XR_VALVE_frame_controller_interaction`,
//!   used where the runtime offers it): the left one has the d-pad, View,
//!   left bumper, trigger and stick; the right one A, B, X, Y, Menu, right
//!   bumper, trigger and stick. Exactly an Xbox pad's.
//! - Touch-style controllers (Quest, and what SteamVR makes of others):
//!   A and B on the right, X and Y on the left, Menu on the left, grips as
//!   the bumpers, triggers and sticks. No d-pad or View there.
//!
//! The runtime may rebind any action to another control (SteamVR's
//! controller bindings for larp). The VR thread reads them once a headset
//! frame ([`Controllers::sync`]) and keeps the reading for `gameinput`,
//! which merges it into pad slot 0 ([`pad`]); the title's rumble on that
//! pad comes back the other way ([`rumble`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use openxr as xr;

/// The title's gamepad buttons (GameInput's bits), as `gameinput` has them.
pub mod buttons {
    pub const MENU: u32 = 0x1;
    pub const VIEW: u32 = 0x2;
    pub const A: u32 = 0x4;
    pub const B: u32 = 0x8;
    pub const X: u32 = 0x10;
    pub const Y: u32 = 0x20;
    pub const UP: u32 = 0x40;
    pub const DOWN: u32 = 0x80;
    pub const LEFT: u32 = 0x100;
    pub const RIGHT: u32 = 0x200;
    pub const LEFT_SHOULDER: u32 = 0x400;
    pub const RIGHT_SHOULDER: u32 = 0x800;
    pub const LEFT_STICK: u32 = 0x1000;
    pub const RIGHT_STICK: u32 = 0x2000;
}

/// The controllers as a gamepad: buttons ([`buttons`]), triggers 0 to 1,
/// sticks -1 to 1 (x right, y up).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_stick: [f32; 2],
    pub right_stick: [f32; 2],
}

/// The last reading and when it was taken; none while no controller is
/// active (the session not focused, the controllers off).
static LATEST: Mutex<Option<(Pad, Instant)>> = Mutex::new(None);
/// The right controller's aim (its pointing pose) and the head, both in
/// the room at the same headset frame, and when it was read; none while
/// the controller isn't tracked.
static AIM: Mutex<Option<(xr::Posef, xr::Posef, Instant)>> = Mutex::new(None);

/// The left controller's aim and the head, as [`AIM`] is the right's.
static AIM_LEFT: Mutex<Option<(xr::Posef, xr::Posef, Instant)>> = Mutex::new(None);

/// The right controller's aim and the head with it (room poses), if read in
/// the last 100 ms.
pub(crate) fn aim() -> Option<(xr::Posef, xr::Posef)> {
    held(&AIM)
        .filter(|(_, _, at)| at.elapsed() < Duration::from_millis(100))
        .map(|(aim, head, _)| (aim, head))
}

/// The left controller's aim and the head with it (room poses), if read in
/// the last 100 ms.
pub(crate) fn aim_left() -> Option<(xr::Posef, xr::Posef)> {
    held(&AIM_LEFT)
        .filter(|(_, _, at)| at.elapsed() < Duration::from_millis(100))
        .map(|(aim, head, _)| (aim, head))
}

/// The title's motor levels for the pad (low frequency, left; high
/// frequency, right).
static RUMBLE: Mutex<(u16, u16)> = Mutex::new((0, 0));

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the controllers are to be the title's gamepad.
pub fn wanted() -> bool {
    super::enabled()
        && match std::env::var("LARP_VR_CONTROLLERS") {
            Ok(v) => !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            ),
            Err(_) => true,
        }
}

/// The controllers now, if any is active: a reading at most this old.
pub fn pad() -> Option<Pad> {
    held(&LATEST)
        .filter(|(_, at)| at.elapsed() < Duration::from_millis(250))
        .map(|(pad, _)| pad)
}

/// The title's motor levels for the pad the controllers are part of.
pub fn rumble(low: u16, high: u16) {
    *held(&RUMBLE) = (low, high);
}

const FRAME_EXTENSION: &[u8] = b"XR_VALVE_frame_controller_interaction";
const FRAME_PROFILE: &str = "/interaction_profiles/valve/frame_controller_valve";
const TOUCH_PROFILE: &str = "/interaction_profiles/oculus/touch_controller";

/// The Steam Frame controllers' extension's name as the runtime lists it,
/// if it does.
pub(super) fn frame_extension(available: &xr::ExtensionSet) -> Option<Vec<u8>> {
    available
        .other
        .iter()
        .find(|name| name.strip_suffix(&[0]).unwrap_or(name) == FRAME_EXTENSION)
        .cloned()
}

/// A gamepad control and where it is on each profile's controllers
/// (`None`: not there).
struct Control {
    name: &'static str,
    label: &'static str,
    bit: u32,
    frame: Option<&'static str>,
    touch: Option<&'static str>,
}

const CONTROLS: &[Control] = &[
    Control {
        name: "a",
        label: "A",
        bit: buttons::A,
        frame: Some("/user/hand/right/input/a/click"),
        touch: Some("/user/hand/right/input/a/click"),
    },
    Control {
        name: "b",
        label: "B",
        bit: buttons::B,
        frame: Some("/user/hand/right/input/b/click"),
        touch: Some("/user/hand/right/input/b/click"),
    },
    Control {
        name: "x",
        label: "X",
        bit: buttons::X,
        frame: Some("/user/hand/right/input/x/click"),
        touch: Some("/user/hand/left/input/x/click"),
    },
    Control {
        name: "y",
        label: "Y",
        bit: buttons::Y,
        frame: Some("/user/hand/right/input/y/click"),
        touch: Some("/user/hand/left/input/y/click"),
    },
    Control {
        name: "menu",
        label: "Menu (Start)",
        bit: buttons::MENU,
        frame: Some("/user/hand/right/input/menu/click"),
        touch: Some("/user/hand/left/input/menu/click"),
    },
    Control {
        name: "view",
        label: "View (Back)",
        bit: buttons::VIEW,
        frame: Some("/user/hand/left/input/view/click"),
        touch: None,
    },
    Control {
        name: "dpad_up",
        label: "D-pad up",
        bit: buttons::UP,
        frame: Some("/user/hand/left/input/dpad_up/click"),
        touch: None,
    },
    Control {
        name: "dpad_down",
        label: "D-pad down",
        bit: buttons::DOWN,
        frame: Some("/user/hand/left/input/dpad_down/click"),
        touch: None,
    },
    Control {
        name: "dpad_left",
        label: "D-pad left",
        bit: buttons::LEFT,
        frame: Some("/user/hand/left/input/dpad_left/click"),
        touch: None,
    },
    Control {
        name: "dpad_right",
        label: "D-pad right",
        bit: buttons::RIGHT,
        frame: Some("/user/hand/left/input/dpad_right/click"),
        touch: None,
    },
    Control {
        name: "left_bumper",
        label: "Left bumper",
        bit: buttons::LEFT_SHOULDER,
        frame: Some("/user/hand/left/input/bumper/click"),
        touch: Some("/user/hand/left/input/squeeze/value"),
    },
    Control {
        name: "right_bumper",
        label: "Right bumper",
        bit: buttons::RIGHT_SHOULDER,
        frame: Some("/user/hand/right/input/bumper/click"),
        touch: Some("/user/hand/right/input/squeeze/value"),
    },
    Control {
        name: "left_stick_click",
        label: "Left stick click",
        bit: buttons::LEFT_STICK,
        frame: Some("/user/hand/left/input/thumbstick/click"),
        touch: Some("/user/hand/left/input/thumbstick/click"),
    },
    Control {
        name: "right_stick_click",
        label: "Right stick click",
        bit: buttons::RIGHT_STICK,
        frame: Some("/user/hand/right/input/thumbstick/click"),
        touch: Some("/user/hand/right/input/thumbstick/click"),
    },
];

const HANDS: [&str; 2] = ["/user/hand/left", "/user/hand/right"];

/// The actions, made for a session.
pub(super) struct Controllers {
    set: xr::ActionSet,
    buttons: Vec<(xr::Action<bool>, u32)>,
    triggers: [xr::Action<f32>; 2],
    sticks: [xr::Action<xr::Vector2f>; 2],
    haptic: xr::Action<xr::Haptic>,
    hands: [xr::Path; 2],
    /// The right hand's aim pose, if its binding was taken, and its space.
    aim: Option<(xr::Action<xr::Posef>, xr::Space)>,
    /// The left hand's, likewise.
    aim_left: Option<(xr::Action<xr::Posef>, xr::Space)>,
    /// The levels last set on each hand, and when.
    rumbled: ([f32; 2], Instant),
    /// The left hand's profile last said.
    profile: xr::Path,
}

impl Controllers {
    /// Makes the actions, suggests where they are on each profile's
    /// controllers (the Steam Frame's only with its extension on) and
    /// attaches them to `session`.
    pub(super) fn new(
        instance: &xr::Instance,
        session: &xr::Session<xr::D3D12>,
        frame: bool,
    ) -> Result<Self, String> {
        let error = |what: &'static str| move |e: xr::sys::Result| format!("{what}: {e}");
        let path = |p: &str| instance.string_to_path(p).map_err(error("path"));
        let set = instance
            .create_action_set("gamepad", "Gamepad", 0)
            .map_err(error("no action set"))?;
        let mut buttons = Vec::new();
        for c in CONTROLS {
            let action = set
                .create_action::<bool>(c.name, c.label, &[])
                .map_err(error("no button action"))?;
            buttons.push((action, c.bit));
        }
        let triggers = [
            set.create_action::<f32>("left_trigger", "Left trigger", &[])
                .map_err(error("no trigger action"))?,
            set.create_action::<f32>("right_trigger", "Right trigger", &[])
                .map_err(error("no trigger action"))?,
        ];
        let sticks = [
            set.create_action::<xr::Vector2f>("left_stick", "Left stick", &[])
                .map_err(error("no stick action"))?,
            set.create_action::<xr::Vector2f>("right_stick", "Right stick", &[])
                .map_err(error("no stick action"))?,
        ];
        let hands = [path(HANDS[0])?, path(HANDS[1])?];
        let haptic = set
            .create_action::<xr::Haptic>("rumble", "Rumble", &hands)
            .map_err(error("no rumble action"))?;
        let aim_action = set
            .create_action::<xr::Posef>("aim", "Aim (right hand)", &[])
            .map_err(error("no aim action"))?;
        let aim_path = path("/user/hand/right/input/aim/pose")?;
        let aim_left_action = set
            .create_action::<xr::Posef>("aim_left", "Aim (left hand)", &[])
            .map_err(error("no aim action"))?;
        let aim_left_path = path("/user/hand/left/input/aim/pose")?;
        let mut aim_bound = false;
        let mut profiles = vec![(TOUCH_PROFILE, false)];
        if frame {
            profiles.insert(0, (FRAME_PROFILE, true));
        }
        let mut suggested = Vec::new();
        for (profile, is_frame) in profiles {
            let mut paths = Vec::new();
            for ((action, _), c) in buttons.iter().zip(CONTROLS) {
                if let Some(p) = if is_frame { c.frame } else { c.touch } {
                    paths.push((Kind::Button(action), path(p)?));
                }
            }
            for (i, hand) in HANDS.iter().enumerate() {
                paths.push((
                    Kind::Trigger(&triggers[i]),
                    path(&format!("{hand}/input/trigger/value"))?,
                ));
                paths.push((
                    Kind::Stick(&sticks[i]),
                    path(&format!("{hand}/input/thumbstick"))?,
                ));
                paths.push((
                    Kind::Haptic(&haptic),
                    path(&format!("{hand}/output/haptic"))?,
                ));
            }
            let mut bindings: Vec<xr::Binding> = paths
                .iter()
                .map(|(kind, p)| match kind {
                    Kind::Button(a) => xr::Binding::new(*a, *p),
                    Kind::Trigger(a) => xr::Binding::new(*a, *p),
                    Kind::Stick(a) => xr::Binding::new(*a, *p),
                    Kind::Haptic(a) => xr::Binding::new(*a, *p),
                })
                .collect();
            // The aim pose first; a profile that refuses it keeps the rest.
            let without = bindings.len();
            bindings.push(xr::Binding::new(&aim_action, aim_path));
            bindings.push(xr::Binding::new(&aim_left_action, aim_left_path));
            let profile_path = path(profile)?;
            match instance.suggest_interaction_profile_bindings(profile_path, &bindings) {
                Ok(()) => {
                    suggested.push(profile);
                    aim_bound = true;
                }
                Err(e) => {
                    tracing::warn!(profile, %e, "VR: the controller's aim pose not taken, its buttons tried alone");
                    match instance
                        .suggest_interaction_profile_bindings(profile_path, &bindings[..without])
                    {
                        Ok(()) => suggested.push(profile),
                        Err(e) => tracing::warn!(profile, %e, "VR: controller bindings not taken"),
                    }
                }
            }
        }
        if suggested.is_empty() {
            return Err("no controller bindings were taken".into());
        }
        session
            .attach_action_sets(&[&set])
            .map_err(error("actions not attached"))?;
        let aim = if aim_bound {
            match aim_action.create_space(session, xr::Path::NULL, xr::Posef::IDENTITY) {
                Ok(space) => Some((aim_action, space)),
                Err(e) => {
                    tracing::warn!(%e, "VR: no space for the controller's aim");
                    None
                }
            }
        } else {
            None
        };
        let aim_left = if aim_bound {
            match aim_left_action.create_space(session, xr::Path::NULL, xr::Posef::IDENTITY) {
                Ok(space) => Some((aim_left_action, space)),
                Err(e) => {
                    tracing::warn!(%e, "VR: no space for the left controller's aim");
                    None
                }
            }
        } else {
            None
        };
        tracing::info!(profiles = ?suggested, "VR: controllers are the gamepad");
        Ok(Self {
            set,
            buttons,
            triggers,
            sticks,
            haptic,
            hands,
            aim,
            aim_left,
            rumbled: ([0.0; 2], Instant::now()),
            profile: xr::Path::NULL,
        })
    }

    /// Once a headset frame: reads the controllers for [`pad`] and sets the
    /// title's rumble on them.
    pub(super) fn sync(&mut self, instance: &xr::Instance, session: &xr::Session<xr::D3D12>) {
        if session
            .sync_actions(&[xr::ActiveActionSet::new(&self.set)])
            .is_err()
        {
            *held(&LATEST) = None;
            return;
        }
        let mut pad = Pad::default();
        let mut active = false;
        for (action, bit) in &self.buttons {
            if let Ok(s) = action.state(session, xr::Path::NULL) {
                active |= s.is_active;
                if s.is_active && s.current_state {
                    pad.buttons |= bit;
                }
            }
        }
        let trigger =
            |a: &xr::Action<f32>, active: &mut bool| match a.state(session, xr::Path::NULL) {
                Ok(s) if s.is_active => {
                    *active = true;
                    s.current_state.clamp(0.0, 1.0)
                }
                _ => 0.0,
            };
        pad.left_trigger = trigger(&self.triggers[0], &mut active);
        pad.right_trigger = trigger(&self.triggers[1], &mut active);
        let stick = |a: &xr::Action<xr::Vector2f>, active: &mut bool| match a
            .state(session, xr::Path::NULL)
        {
            Ok(s) if s.is_active => {
                *active = true;
                [
                    s.current_state.x.clamp(-1.0, 1.0),
                    s.current_state.y.clamp(-1.0, 1.0),
                ]
            }
            _ => [0.0; 2],
        };
        pad.left_stick = stick(&self.sticks[0], &mut active);
        pad.right_stick = stick(&self.sticks[1], &mut active);
        *held(&LATEST) = active.then(|| (pad, Instant::now()));
        if active {
            self.tell_profile(instance, session);
            self.rumble(session);
        }
    }

    /// Once a headset frame, after [`Self::sync`]: each controller's aim in
    /// the room (`local`) at `time`, kept with the head then.
    pub(super) fn locate_aim(
        &self,
        session: &xr::Session<xr::D3D12>,
        local: &xr::Space,
        time: xr::Time,
        head: Option<xr::Posef>,
    ) {
        let locate = |aim: &Option<(xr::Action<xr::Posef>, xr::Space)>| {
            aim.as_ref().and_then(|(action, space)| {
                if !action.is_active(session, xr::Path::NULL).unwrap_or(false) {
                    return None;
                }
                let at = space.locate(local, time).ok()?;
                let valid = xr::SpaceLocationFlags::ORIENTATION_VALID
                    | xr::SpaceLocationFlags::POSITION_VALID;
                at.location_flags.contains(valid).then_some(at.pose)
            })
        };
        *held(&AIM) = locate(&self.aim)
            .zip(head)
            .map(|(aim, head)| (aim, head, Instant::now()));
        *held(&AIM_LEFT) = locate(&self.aim_left)
            .zip(head)
            .map(|(aim, head)| (aim, head, Instant::now()));
    }

    /// Says which controllers the runtime gives, when that changes.
    fn tell_profile(&mut self, instance: &xr::Instance, session: &xr::Session<xr::D3D12>) {
        let Ok(profile) = session.current_interaction_profile(self.hands[0]) else {
            return;
        };
        if profile == self.profile || profile == xr::Path::NULL {
            return;
        }
        self.profile = profile;
        let name = instance.path_to_string(profile).unwrap_or_default();
        let shown = if name == FRAME_PROFILE {
            "Steam Frame controllers (every Xbox control)"
        } else if name == TOUCH_PROFILE {
            "Touch-style controllers (no d-pad or View)"
        } else {
            name.as_str()
        };
        tracing::info!(profile = %name, "VR: controllers");
        println!("vr             controllers: {shown}, as the game's gamepad");
    }

    /// The title's motor levels on the controllers: the low-frequency motor
    /// in the left hand, the high in the right, renewed while on.
    fn rumble(&mut self, session: &xr::Session<xr::D3D12>) {
        let (low, high) = *held(&RUMBLE);
        let want = [f32::from(low) / 65535.0, f32::from(high) / 65535.0];
        let renew = self.rumbled.1.elapsed() >= Duration::from_millis(80);
        if want == self.rumbled.0 && !(renew && want.iter().any(|&w| w > 0.0)) {
            return;
        }
        for (hand, &level) in self.hands.iter().zip(&want) {
            let _ = if level > 0.01 {
                let event = xr::HapticVibration::new()
                    .amplitude(level.min(1.0))
                    .duration(xr::Duration::from_nanos(120_000_000))
                    .frequency(0.0);
                self.haptic.apply_feedback(session, *hand, &event)
            } else {
                self.haptic.stop_feedback(session, *hand)
            };
        }
        self.rumbled = (want, Instant::now());
    }
}

/// An action of any kind, for one list of bindings.
enum Kind<'a> {
    Button(&'a xr::Action<bool>),
    Trigger(&'a xr::Action<f32>),
    Stick(&'a xr::Action<xr::Vector2f>),
    Haptic(&'a xr::Action<xr::Haptic>),
}

/// The game world's (Z up) direction of a room vector (Y up, -Z ahead),
/// turned by `turn` (radians, counter-clockwise from above): the room's
/// heading as `head::heading_pitch` counts it, plus `turn`, is the world's
/// `atan2(y, x)`.
pub(crate) fn room_to_world(v: [f32; 3], turn: f32) -> [f32; 3] {
    let flat = v[0].hypot(v[2]);
    let heading = (-v[0]).atan2(-v[2]) + turn;
    [flat * heading.cos(), flat * heading.sin(), v[1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gamepad_button_has_a_place_on_the_steam_frame_controllers() {
        let all = CONTROLS.iter().fold(0, |b, c| b | c.bit);
        assert_eq!(all, 0x3FFF);
        assert!(CONTROLS.iter().all(|c| c.frame.is_some()));
        let mut names: Vec<_> = CONTROLS.iter().map(|c| c.name).collect();
        names.dedup();
        assert_eq!(names.len(), CONTROLS.len());
    }

    #[test]
    fn the_extension_is_found_with_or_without_its_terminator() {
        let mut set = xr::ExtensionSet::default();
        set.other
            .push(b"XR_VALVE_frame_controller_interaction\0".to_vec());
        assert!(frame_extension(&set).is_some());
        let mut set = xr::ExtensionSet::default();
        set.other
            .push(b"XR_VALVE_frame_controller_interaction".to_vec());
        assert!(frame_extension(&set).is_some());
        assert!(frame_extension(&xr::ExtensionSet::default()).is_none());
    }
}
