//! The head: pose arithmetic, and the head's turns handed to the title's
//! look cameras (`LARP_VR_MODE=immersive`).
//!
//! The headset's frame loop ([`super::run`]) gives [`seen`] the head's pose
//! at each of its frames. The title's look function (`larp-hle`
//! `mousehook`, `look_pull`) asks [`take_look`] each time it fills its look
//! cameras' heading and pitch deltas: it gets the head's turn since the
//! last time, so the title's camera follows the head one to one. Heading
//! is handed over as a difference only; pitch also, with a slow pull of the
//! title's own pitch (read from its camera at each upscaler dispatch)
//! towards the head's, so that a pitch the title clamped, or a stick that
//! moved it, does not leave the two apart for good. In a vehicle the head
//! turns with the seat (a plane's climb pitches its camera): deltas only.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use openxr as xr;

/// The head's pose in the room (`LOCAL`), the space between the eyes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Head {
    pub pose: xr::Posef,
}

static LATEST: Mutex<Option<Head>> = Mutex::new(None);

/// The head's turn not yet handed to the title, and how much was.
struct Look {
    /// The head's heading, unwrapped (radians, counter-clockwise from
    /// above), and pitch (radians, up), at the headset's last frame.
    heading: f64,
    pitch: f64,
    /// What the title was given up to, in the same terms.
    given_heading: f64,
    given_pitch: f64,
    /// The last heading seen, wrapped, to unwrap the next.
    wrapped: f64,
    /// When the title last asked.
    asked: Option<Instant>,
    /// The second look camera that asks within [`BLEND`] of the first gets
    /// the same turn: `(block, when, heading, pitch)`.
    latch: (usize, Option<Instant>, f32, f32),
    seen_any: bool,
    /// The head at the headset's last frame, and at the title's last ask
    /// (what its camera of that frame was turned to).
    last: Option<Head>,
    given: Option<Head>,
    /// The heading handed to the title in all (radians), the asks counted,
    /// and the last few asks: `(count, the head then, handed by then)`.
    handed: f64,
    asks_made: u64,
    asks: VecDeque<(u64, Option<Head>, f64)>,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    heading: 0.0,
    pitch: 0.0,
    given_heading: 0.0,
    given_pitch: 0.0,
    wrapped: 0.0,
    asked: None,
    latch: (0, None, 0.0, 0.0),
    seen_any: false,
    last: None,
    given: None,
    handed: 0.0,
    asks_made: 0,
    asks: VecDeque::new(),
});

/// The title's asks for the look so far (the newest's count).
pub(crate) fn asks_made() -> u64 {
    held(&LOOK).asks_made
}

/// Ask number `n`, if still kept: the head then and the heading handed to
/// the title by then (radians, in all).
pub(crate) fn ask(n: u64) -> Option<(Option<Head>, f64)> {
    held(&LOOK)
        .asks
        .iter()
        .find(|(k, _, _)| *k == n)
        .map(|&(_, head, handed)| (head, handed))
}

fn asked(look: &mut Look, heading: f32) {
    look.handed += f64::from(heading);
    look.asks_made += 1;
    let entry = (look.asks_made, look.last, look.handed);
    look.asks.push_back(entry);
    if look.asks.len() > 16 {
        look.asks.pop_front();
    }
}

/// The title's own camera pitch at its last upscaler dispatch (radians,
/// f32 bits; NaN: not known).
static TITLE_PITCH: AtomicU32 = AtomicU32::new(0x7fc0_0000);
/// When [`TITLE_PITCH`] was last read from the title's camera: an older
/// pitch is not pulled towards (the camera has moved since).
static TITLE_PITCH_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// The turn from the room to the world at the title's last upscaler
/// dispatch (its camera's heading less the head's it was turned to,
/// radians), and when.
static TITLE_TURN: Mutex<Option<(f32, Instant)>> = Mutex::new(None);

/// The room's forward (the recentred head's heading, radians, f32 bits;
/// NaN: none yet), and a turn to hand the title once, with the head's next
/// (radians, f32 bits).
static FORWARD: AtomicU32 = AtomicU32::new(0x7fc0_0000);
/// In a vehicle: the title's camera pitch against the seat at its last
/// upscaler dispatch (radians, f32 bits; NaN: not seated).
static PITCH_IN_SEAT: AtomicU32 = AtomicU32::new(0x7fc0_0000);

/// At each upscaler dispatch: the camera's pitch against the seat, if in a
/// vehicle.
pub(crate) fn set_pitch_in_seat(pitch: Option<f32>) {
    PITCH_IN_SEAT.store(pitch.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
}
static ONCE: AtomicU32 = AtomicU32::new(0);

/// At each headset frame: the room's forward, if recentred.
pub(crate) fn set_forward(heading: Option<f32>) {
    FORWARD.store(heading.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
}

/// The room's forward heading, if recentred.
pub(crate) fn forward_heading() -> Option<f32> {
    Some(f32::from_bits(FORWARD.load(Ordering::Relaxed))).filter(|h| h.is_finite())
}

/// Turn the title's camera by `heading` (radians, as [`take_look`]'s) once,
/// with the head's next turn.
pub(crate) fn turn_once(heading: f32) {
    ONCE.store(heading.to_bits(), Ordering::Relaxed);
}

/// The title stops asking for a while (menus, the map, cut scenes): what
/// the head did meanwhile is not handed over afterwards.
const LIVE: Duration = Duration::from_millis(150);
/// A second look camera asking this soon after the first gets the same turn.
const BLEND: Duration = Duration::from_micros(1500);

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// At a headset frame: the head's pose and the distance between the eyes.
pub(crate) fn seen(head: Head) {
    *held(&LATEST) = Some(head);
    let (heading, pitch) = heading_pitch(head.pose.orientation);
    let mut look = held(&LOOK);
    let heading = f64::from(heading);
    if look.seen_any {
        let mut step = heading - look.wrapped;
        if step > std::f64::consts::PI {
            step -= std::f64::consts::TAU;
        } else if step < -std::f64::consts::PI {
            step += std::f64::consts::TAU;
        }
        look.heading += step;
    } else {
        look.heading = heading;
        look.given_heading = heading;
        look.given_pitch = f64::from(pitch);
        look.seen_any = true;
    }
    look.wrapped = heading;
    look.pitch = f64::from(pitch);
    look.last = Some(head);
}

/// The head when the title last took its turn: where its camera of the
/// frame drawn since was turned to, as near as can be told.
pub(crate) fn given() -> Option<Head> {
    held(&LOOK).given
}

/// The title's own camera pitch at its last upscaler dispatch.
pub(crate) fn title_pitch() -> Option<f32> {
    Some(f32::from_bits(TITLE_PITCH.load(Ordering::Relaxed))).filter(|p| p.is_finite())
}

/// The head at the headset's last frame.
pub(crate) fn latest() -> Option<Head> {
    *held(&LATEST)
}

/// The title's camera at an upscaler dispatch: its matrix's rows are right,
/// up, back and position, Z up.
pub(crate) fn title_camera(matrix: &[[f32; 4]; 4]) {
    let back = matrix[2];
    let pitch = (-back[2]).clamp(-1.0, 1.0).asin();
    let pitch = if pitch.is_finite() { pitch } else { f32::NAN };
    TITLE_PITCH.store(pitch.to_bits(), Ordering::Relaxed);
    *held(&TITLE_PITCH_AT) = Some(Instant::now());
    // The camera's heading (its forward, -back, from above), less the
    // head's it was turned to.
    let heading = (-back[1]).atan2(-back[0]);
    let turned_to = given().or_else(latest);
    if let Some(head) = turned_to.filter(|_| heading.is_finite() && back[0].hypot(back[1]) > 1e-3) {
        let turn = heading - heading_pitch(head.pose.orientation).0;
        *held(&TITLE_TURN) = Some((turn, Instant::now()));
    }
}

/// The turn from the room to the world (radians, counter-clockwise from
/// above), from the title's camera at its last upscaler dispatch, if
/// lately: a heading in the room plus it is the world's.
pub(crate) fn title_turn() -> Option<f32> {
    held(&TITLE_TURN)
        .filter(|(_, at)| at.elapsed() < Duration::from_millis(250))
        .map(|(turn, _)| turn)
}

/// Whether the title asked for the look lately: the head turns its camera.
pub(crate) fn live() -> bool {
    held(&LOOK).asked.is_some_and(|at| at.elapsed() < LIVE)
}

/// For the title's look function, as it fills look camera `block`: the
/// head's turn since the last call, as `(heading, pitch)` radian deltas (Z
/// up: counter-clockwise from above, and up). `None` while there is no
/// head to follow.
pub(crate) fn take_look(block: usize) -> Option<(f32, f32)> {
    let mut look = held(&LOOK);
    if !look.seen_any {
        return None;
    }
    let now = Instant::now();
    let (latch_block, latch_at, latch_h, latch_p) = look.latch;
    if block != latch_block && latch_block != 0 && latch_at.is_some_and(|at| now - at < BLEND) {
        return Some((latch_h, latch_p));
    }
    let was = look.asked.replace(now);
    look.given = look.last;
    if was.is_none_or(|at| now - at >= LIVE) {
        // Back from a while without: start from where the head is now.
        look.given_heading = look.heading;
        look.given_pitch = look.pitch;
        look.latch = (block, Some(now), 0.0, 0.0);
        asked(&mut look, 0.0);
        return Some((0.0, 0.0));
    }
    let heading = look.heading - look.given_heading;
    let mut pitch = look.pitch - look.given_pitch;
    look.given_heading = look.heading;
    look.given_pitch = look.pitch;
    // The slow pull towards the head's pitch, past a few degrees apart. In a
    // vehicle the head turns with the seat (a plane climbing pitches its
    // camera): the camera's pitch against the seat, else none.
    // Only from a camera read lately: a pitch left from before would be
    // pulled towards for ever, the camera turning on past it.
    let fresh = held(&TITLE_PITCH_AT).is_some_and(|at| at.elapsed() < Duration::from_millis(250));
    let title = if !fresh {
        f32::NAN
    } else if super::motion::in_vehicle() {
        f32::from_bits(PITCH_IN_SEAT.load(Ordering::Relaxed))
    } else {
        f32::from_bits(TITLE_PITCH.load(Ordering::Relaxed))
    };
    if title.is_finite() {
        let apart = look.pitch - f64::from(title);
        if apart.abs() > 3f64.to_radians() {
            pitch += apart * 0.05;
        }
    }
    let once = f32::from_bits(ONCE.swap(0, Ordering::Relaxed));
    let turn = (heading as f32 + if once.is_finite() { once } else { 0.0 }, pitch as f32);
    look.latch = (block, Some(now), turn.0, turn.1);
    asked(&mut look, turn.0);

    Some(turn)
}

/// Where `q` looks (its -Z), as heading (counter-clockwise about +Y, from
/// -Z) and pitch (up), radians.
pub(crate) fn heading_pitch(q: xr::Quaternionf) -> (f32, f32) {
    let f = forward(q);
    ((-f[0]).atan2(-f[2]), f[1].clamp(-1.0, 1.0).asin())
}

/// `q`'s -Z.
pub(crate) fn forward(q: xr::Quaternionf) -> [f32; 3] {
    [
        -2.0 * (q.x * q.z + q.w * q.y),
        -2.0 * (q.y * q.z - q.w * q.x),
        -(1.0 - 2.0 * (q.x * q.x + q.y * q.y)),
    ]
}

/// `q`'s +X.
pub(crate) fn right(q: xr::Quaternionf) -> [f32; 3] {
    [
        1.0 - 2.0 * (q.y * q.y + q.z * q.z),
        2.0 * (q.x * q.y + q.w * q.z),
        2.0 * (q.x * q.z - q.w * q.y),
    ]
}

/// A turn by `heading` about +Y, then by `pitch` about the turned X.
pub(crate) fn from_heading_pitch(heading: f32, pitch: f32) -> xr::Quaternionf {
    let (sy, cy) = ((heading * 0.5).sin(), (heading * 0.5).cos());
    let (sp, cp) = ((pitch * 0.5).sin(), (pitch * 0.5).cos());
    xr::Quaternionf {
        x: cy * sp,
        y: sy * cp,
        z: -sy * sp,
        w: cy * cp,
    }
}

/// `q` without its roll: the same heading and pitch.
#[cfg(test)]
fn upright(q: xr::Quaternionf) -> xr::Quaternionf {
    let (heading, pitch) = heading_pitch(q);
    from_heading_pitch(heading, pitch)
}

/// The head's pose turned level: its place, and only its heading.
pub(crate) fn level(head: xr::Posef, placed: bool) -> xr::Posef {
    let (heading, _) = heading_pitch(head.orientation);
    xr::Posef {
        orientation: from_heading_pitch(heading, 0.0),
        position: if placed {
            head.position
        } else {
            xr::Vector3f::default()
        },
    }
}

/// `a` then `b`: the turn `b` made in `a`'s frame.
/// How far the title's camera (`axes`: right, up and back in its world,
/// Z up) leans to its right side up, in radians: 0 with its right level.
pub(crate) fn lean(axes: &[[f32; 3]; 3]) -> f32 {
    axes[0][2].atan2(axes[1][2])
}

/// `q` leaned by `lean` about its own forward (right side up for more).
pub(crate) fn leaned(q: xr::Quaternionf, lean: f32) -> xr::Quaternionf {
    let (s, c) = ((lean * 0.5).sin(), (lean * 0.5).cos());
    mul(q, xr::Quaternionf { x: 0.0, y: 0.0, z: s, w: c })
}

pub(crate) fn mul(a: xr::Quaternionf, b: xr::Quaternionf) -> xr::Quaternionf {
    xr::Quaternionf {
        w: a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        x: a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        y: a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        z: a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
    }
}

/// The turn back.
pub(crate) fn conj(q: xr::Quaternionf) -> xr::Quaternionf {
    xr::Quaternionf {
        x: -q.x,
        y: -q.y,
        z: -q.z,
        w: q.w,
    }
}

/// The rows of `q`'s matrix: a vector of the turned frame, times it, is
/// the vector in the frame turned from.
pub(crate) fn rows(q: xr::Quaternionf) -> [[f32; 3]; 3] {
    let (x, y, z, w) = (q.x, q.y, q.z, q.w);
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

/// `v` turned by `q`.
pub(crate) fn rotate(q: xr::Quaternionf, v: [f32; 3]) -> [f32; 3] {
    let m = rows(q);
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// `pose` moved by `by` along its own axes (`[right, up, back]` metres).
pub(crate) fn moved(pose: xr::Posef, by: [f32; 3]) -> xr::Posef {
    let q = pose.orientation;
    let r = right(q);
    let f = forward(q);
    // up = back x right... computed directly.
    let u = [
        2.0 * (q.x * q.y - q.w * q.z),
        1.0 - 2.0 * (q.x * q.x + q.z * q.z),
        2.0 * (q.y * q.z + q.w * q.x),
    ];
    let back = [-f[0], -f[1], -f[2]];
    let p = pose.position;
    xr::Posef {
        orientation: q,
        position: xr::Vector3f {
            x: p.x + r[0] * by[0] + u[0] * by[1] + back[0] * by[2],
            y: p.y + r[1] * by[0] + u[1] * by[1] + back[1] * by[2],
            z: p.z + r[2] * by[0] + u[2] * by[1] + back[2] * by[2],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lean_is_measured_as_made() {
        // Leaned 0.2 rad right side up, pitched 0.3 and turned 1.0 in the
        // room; the same axes in the title's world (x, -z, y of the room's).
        let title = |v: [f32; 3]| [v[0], -v[2], v[1]];
        let axes = |q| [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|v| title(rotate(q, v)));
        let leaning = lean(&axes(leaned(from_heading_pitch(1.0, 0.3), 0.2)));
        assert!((leaning - 0.2).abs() < 1e-4, "{leaning}");
        assert!(lean(&axes(from_heading_pitch(1.0, 0.3))).abs() < 1e-5);
    }

    #[test]
    fn heading_and_pitch_round_trip_and_roll_is_dropped() {
        let q = from_heading_pitch(1.0, -0.3);
        let (h, p) = heading_pitch(q);
        assert!((h - 1.0).abs() < 1e-5 && (p + 0.3).abs() < 1e-5);
        // Add a roll about the head's own -Z: heading and pitch stay.
        let (sr, cr) = (0.2f32.sin(), 0.2f32.cos());
        let roll = xr::Quaternionf {
            x: 0.0,
            y: 0.0,
            z: sr,
            w: cr,
        };
        let rolled = xr::Quaternionf {
            w: q.w * roll.w - q.x * roll.x - q.y * roll.y - q.z * roll.z,
            x: q.w * roll.x + q.x * roll.w + q.y * roll.z - q.z * roll.y,
            y: q.w * roll.y - q.x * roll.z + q.y * roll.w + q.z * roll.x,
            z: q.w * roll.z + q.x * roll.y - q.y * roll.x + q.z * roll.w,
        };
        let up = upright(rolled);
        let (h2, p2) = heading_pitch(up);
        assert!((h2 - 1.0).abs() < 1e-4 && (p2 + 0.3).abs() < 1e-4);
        assert!(right(up)[1].abs() < 1e-4, "upright: right stays level");
    }

    #[test]
    fn quaternion_helpers_agree() {
        let a = from_heading_pitch(0.7, -0.2);
        let b = from_heading_pitch(-0.3, 0.4);
        // rotate(a, rotate(b, v)) == rotate(a b, v)
        let v = [0.3, -1.0, 2.0];
        let one = rotate(a, rotate(b, v));
        let two = rotate(mul(a, b), v);
        for i in 0..3 {
            assert!((one[i] - two[i]).abs() < 1e-5);
        }
        // A turn and its conjugate cancel.
        let back = rotate(conj(a), rotate(a, v));
        for i in 0..3 {
            assert!((back[i] - v[i]).abs() < 1e-5);
        }
        // rotate agrees with forward(): -Z turned.
        let f = rotate(a, [0.0, 0.0, -1.0]);
        let g = forward(a);
        for i in 0..3 {
            assert!((f[i] - g[i]).abs() < 1e-5);
        }
    }

    #[test]
    fn moved_goes_along_the_poses_own_axes() {
        let pose = xr::Posef {
            orientation: from_heading_pitch(std::f32::consts::FRAC_PI_2, 0.0),
            position: xr::Vector3f::default(),
        };
        // Turned 90 degrees left: its right is -Z, its back is +X.
        let p = moved(pose, [1.0, 0.0, 0.0]).position;
        assert!(p.x.abs() < 1e-5 && (p.z + 1.0).abs() < 1e-5);
        let p = moved(pose, [0.0, 0.0, 2.0]).position;
        assert!((p.x - 2.0).abs() < 1e-5 && p.z.abs() < 1e-5);
        let p = moved(pose, [0.0, 3.0, 0.0]).position;
        assert!((p.y - 3.0).abs() < 1e-5);
    }

    #[test]
    fn the_title_gets_the_heads_turn_once() {
        let pose = |h: f32| Head {
            pose: xr::Posef {
                orientation: from_heading_pitch(h, 0.1),
                position: xr::Vector3f::default(),
            },
        };
        seen(pose(0.5));
        // The first ask starts from where the head is.
        assert_eq!(take_look(1), Some((0.0, 0.0)));
        seen(pose(0.7));
        let (dh, dp) = take_look(1).unwrap();
        assert!((dh - 0.2).abs() < 1e-5 && dp.abs() < 1e-5);
        // A second camera asking at once gets the same turn.
        assert_eq!(take_look(2), Some((dh, dp)));
        std::thread::sleep(Duration::from_millis(3));
        // Nothing more since.
        let (dh, _) = take_look(1).unwrap();
        assert!(dh.abs() < 1e-6);
        // Unwrapped across the half turn.
        seen(pose(3.1));
        let _ = take_look(1);
        seen(pose(-3.1));
        let (dh, _) = take_look(1).unwrap();
        assert!((dh - (std::f32::consts::TAU - 6.2)).abs() < 1e-4);
    }
}
