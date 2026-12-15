//! The VR headset's controllers as host pad slot 0 (`larp_gpu::vr::pad`):
//! merged into the pad there, if one is, else the pad there. The title's
//! rumble on that slot goes to them too.
//!
//! Slot 0 stays connected all along while the controllers are wanted, at
//! rest while they give no reading: readings stop whenever the headset
//! loop stalls a moment (loading) or the session isn't focused, and a pad
//! coming and going in its place (the keyboard's stand-in pad while none is
//! there) is the title's pad unplugged, its "controller disconnected"
//! screen.

use super::{PadState, Rumbler, Source};
use larp_gpu::vr::pad;

/// `host`, with the controllers in slot 0 while VR wants them.
pub(super) fn wrap(host: Box<dyn Source>) -> Box<dyn Source> {
    if !pad::wanted() {
        return host;
    }
    tracing::info!("host pads: the VR controllers are pad slot 0, connected all along");
    Box::new(Controllers { host })
}

struct Controllers {
    host: Box<dyn Source>,
}

impl Source for Controllers {
    fn pad(&mut self, slot: usize) -> Option<(PadState, u32)> {
        let host = self.host.pad(slot);
        if slot != 0 {
            return host;
        }
        // The pad there keeps its connection ID; the controllers alone have none.
        let id = host.map_or(0, |(_, id)| id);
        let vr = pad::pad().map(pointed);
        Some((at_slot_0(host.map(|(state, _)| state), vr.as_ref()), id))
    }

    fn pad_is_playstation(&self, slot: usize) -> bool {
        self.host.pad_is_playstation(slot)
    }

    fn keys(&mut self) -> Vec<super::KeyState> {
        self.host.keys()
    }

    fn rumbler(&self) -> Rumbler {
        let mut host = self.host.rumbler();
        Box::new(move |slot, motors: super::Motors| {
            host(slot, motors);
            if slot == 0 {
                // At the rumble strength the player set (`feedback`).
                let (low, high) = motors.speeds();
                pad::rumble(low, high);
            }
        })
    }
}

/// The controllers with the pointer's share taken out: on the map, where
/// the right controller points (`larp_gpu::vr::pointer`) its trigger is the
/// mouse's left button and its stick's up and down the wheel. Its click
/// (A) is pressed after the poll's pad activity is told
/// (`menumouse::vr_click`): pad activity hands the map's cursor to the pad,
/// which would put the waypoint in the middle.
fn pointed(mut vr: pad::Pad) -> pad::Pad {
    if !larp_gpu::vr::pointer::wanted() {
        return vr;
    }
    let p = super::menumouse::vr_pointer(larp_gpu::vr::pointer::hit(), vr.right_trigger, vr.right_stick[1]);
    if p.takes_right {
        vr.right_trigger = 0.0;
        vr.right_stick = [0.0, 0.0];
    }
    vr
}

/// Slot 0: the pad there and the controllers, either missing at rest.
fn at_slot_0(host: Option<PadState>, vr: Option<&pad::Pad>) -> PadState {
    let host = host.unwrap_or_default();
    match vr {
        Some(vr) => merged(host, vr),
        None => host,
    }
}

/// Both pads at once: a button either presses, the trigger pulled further,
/// each stick the one held further off its rest.
fn merged(host: PadState, vr: &pad::Pad) -> PadState {
    let further = |a: [f32; 2], b: [f32; 2]| {
        if b[0].hypot(b[1]) > a[0].hypot(a[1]) {
            b
        } else {
            a
        }
    };
    let left = further([host.left_x, host.left_y], vr.left_stick);
    let right = further([host.right_x, host.right_y], vr.right_stick);
    PadState {
        buttons: host.buttons | vr.buttons,
        left_trigger: host.left_trigger.max(vr.left_trigger),
        right_trigger: host.right_trigger.max(vr.right_trigger),
        left_x: left[0],
        left_y: left[1],
        right_x: right[0],
        right_y: right[1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_controllers_and_a_pad_press_together() {
        let host = PadState {
            buttons: super::super::A,
            left_trigger: 0.2,
            left_x: 0.5,
            ..PadState::default()
        };
        let vr = pad::Pad {
            buttons: pad::buttons::UP | pad::buttons::VIEW,
            left_trigger: 0.9,
            left_stick: [0.1, 0.1],
            right_stick: [0.0, -1.0],
            ..pad::Pad::default()
        };
        let m = merged(host, &vr);
        assert_eq!(
            m.buttons,
            super::super::A | super::super::UP | super::super::VIEW
        );
        assert_eq!(m.left_trigger, 0.9);
        assert_eq!((m.left_x, m.left_y), (0.5, 0.0));
        assert_eq!((m.right_x, m.right_y), (0.0, -1.0));
    }

    #[test]
    fn slot_0_stays_connected_without_a_reading() {
        assert_eq!(at_slot_0(None, None), PadState::default());
        let host = PadState {
            buttons: super::super::B,
            ..PadState::default()
        };
        assert_eq!(at_slot_0(Some(host), None), host);
        let vr = pad::Pad {
            buttons: pad::buttons::A,
            ..pad::Pad::default()
        };
        assert_eq!(at_slot_0(None, Some(&vr)).buttons, super::super::A);
    }

    #[test]
    fn the_buttons_mean_the_same_on_both_sides() {
        use super::super::*;
        assert_eq!(
            [
                MENU,
                VIEW,
                A,
                B,
                X,
                Y,
                UP,
                DOWN,
                LEFT,
                RIGHT,
                LEFT_SHOULDER,
                RIGHT_SHOULDER,
                LEFT_STICK,
                RIGHT_STICK
            ],
            [
                pad::buttons::MENU,
                pad::buttons::VIEW,
                pad::buttons::A,
                pad::buttons::B,
                pad::buttons::X,
                pad::buttons::Y,
                pad::buttons::UP,
                pad::buttons::DOWN,
                pad::buttons::LEFT,
                pad::buttons::RIGHT,
                pad::buttons::LEFT_SHOULDER,
                pad::buttons::RIGHT_SHOULDER,
                pad::buttons::LEFT_STICK,
                pad::buttons::RIGHT_STICK,
            ]
        );
    }
}
