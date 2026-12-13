//! Weapon aiming with the right controller (`LARP_VR_HANDS`, experimental,
//! default off; `immersive` first person, with the controllers as the pad):
//! the title's shot vector for the player (its start and end, from its
//! camera) is given the controller's pointing ray instead, and the hands go
//! on the controllers with the gun in the right (`larp_hle::arms`,
//! `larp_hle::aimtarget`, which keep it to first person).
//!
//! The title's camera follows the head, so the turn from the room to the
//! world is its camera's heading less the head's (at its last upscaler
//! dispatch; the shot's heading, should there be none lately). The shot's
//! own heading is not used: it may already follow the controller (aimed at
//! a target moved onto its ray), and would turn it again. The controller's pointing direction, turned by it, is the
//! shot's; its place, the shot's start moved by the controller's offset
//! from the head (times `LARP_VR_DEPTH`). The shot keeps its length. Up is
//! up in both, so the pitch is the controller's own.

use std::sync::Mutex;
use std::time::Instant;

use super::{head, pad};

/// Whether the hands are asked for (on unless turned off).
pub(super) fn parse(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "no" | "false")
    )
}

/// Whether the hands and controller aiming are on (`LARP_VR_HANDS`, with
/// the controllers as the pad).
pub fn wanted() -> bool {
    super::enabled() && super::settings().hands && pad::wanted()
}

/// When the title's aim was last put on the controller (`ray`): it is
/// steered by it now (first person; `larp-hle` asks only then).
static STEERED: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether the title's aim follows the controller now (lately put on it):
/// its crosshair is moved to where the controller points
/// (`view.rs`).
pub(super) fn steering() -> bool {
    STEERED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(250))
}

/// When something was last carried in the player's right hand (a weapon:
/// `larp_hle::aimtarget::gun_placed`).
static HELD: Mutex<Option<Instant>> = Mutex::new(None);

/// Something is carried in the player's right hand now (a weapon).
pub fn holding() {
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// Whether something was carried in the player's right hand lately: the
/// crosshair is moved (and the interface's middle left out for it) only
/// then, there being none unarmed.
pub(super) fn armed() -> bool {
    HELD.lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(250))
}

/// For the log: shots given the controller, and those left alone.
struct Told {
    since: Option<Instant>,
    given: u32,
    left: u32,
    turned_most: f32,
}

static TOLD: Mutex<Told> = Mutex::new(Told {
    since: None,
    given: 0,
    left: 0,
    turned_most: 0.0,
});

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn length(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// The shot from `start` to `end` (the title's, in the world) along the
/// controller instead, if it is to be.
pub fn shot(start: [f32; 3], end: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    let given = ray(start, end);
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let since = *told.since.get_or_insert_with(Instant::now);
    match given {
        Some((s, e)) => {
            told.given += 1;
            let was = sub(end, start);
            let now = sub(e, s);
            let cos = (was[0] * now[0] + was[1] * now[1] + was[2] * now[2])
                / (length(was) * length(now)).max(1e-6);
            told.turned_most = told
                .turned_most
                .max(cos.clamp(-1.0, 1.0).acos().to_degrees());
        }
        None => told.left += 1,
    }
    if since.elapsed().as_secs() >= 10 {
        tracing::info!(
            given = told.given,
            left = told.left,
            most_turned_degrees = told.turned_most,
            "VR: shots along the right controller (LARP_VR_HANDS, last 10 s)"
        );
        *told = Told {
            since: Some(Instant::now()),
            given: 0,
            left: 0,
            turned_most: 0.0,
        };
    }
    given
}

/// The ray from `start` to `end` (the title's, in the world, from its
/// camera) along the controller instead, if it is to be: the shot, and the
/// player's aim (its origin and target, `larp-hle`'s `aimtarget`).
pub fn ray(start: [f32; 3], end: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    let settings = super::settings();
    if !settings.hands
        || !super::active()
        || !super::IMMERSIVE.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    if !start.iter().chain(&end).all(|c| c.is_finite()) {
        return None;
    }
    let ray = sub(end, start);
    let reach = length(ray);
    if !(1e-3..1e6).contains(&reach) {
        return None;
    }
    let (aim, head_then) = pad::aim()?;
    // From the room to the world: from the title's camera (its heading
    // less the head's), not the ray's, which may already follow the
    // controller (an aim kept from one moved before): turned by its own
    // heading it would turn again, and the player with it.
    let turn = match head::title_turn() {
        Some(turn) => turn,
        None => {
            let turned_to = head::given().or_else(head::latest)?;
            ray[1].atan2(ray[0]) - head::heading_pitch(turned_to.pose.orientation).0
        }
    };
    let pointing = pad::room_to_world(head::forward(aim.orientation), turn);
    let offset = pad::room_to_world(
        [
            aim.position.x - head_then.position.x,
            aim.position.y - head_then.position.y,
            aim.position.z - head_then.position.z,
        ],
        turn,
    );
    let from = [
        start[0] + offset[0] * settings.depth,
        start[1] + offset[1] * settings.depth,
        start[2] + offset[2] * settings.depth,
    ];
    let n = length(pointing).max(1e-6);
    let to = [
        from[0] + pointing[0] / n * reach,
        from[1] + pointing[1] / n * reach,
        from[2] + pointing[2] / n * reach,
    ];
    *STEERED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    Some((from, to))
}

/// The right controller in the world, for a title camera at `start`: its
/// place (the camera drawn from, if near `start`, else `start`, moved by
/// the controller's offset from the head, times `LARP_VR_DEPTH`) and its
/// axes (ahead, left, up), if it is to be.
pub fn hand(start: [f32; 3]) -> Option<([f32; 3], [[f32; 3]; 3])> {
    controller(start, pad::aim()?, super::sixdof::last_camera())
}

fn controller(start: [f32; 3], pose: (openxr::Posef, openxr::Posef), camera: Option<[f32; 3]>) -> Option<([f32; 3], [[f32; 3]; 3])> {
    controller_turned(start, pose, camera, head::title_turn()?)
}

/// The camera the title's frame was last drawn from (in the world, moved
/// by the head).
pub fn drawn_camera() -> Option<[f32; 3]> {
    super::sixdof::last_camera()
}

/// The controllers as first read for a frame (`key`), the right, the left.
type Reading = (openxr::Posef, openxr::Posef);
static READ: std::sync::Mutex<[Option<(i64, Reading)>; 2]> = std::sync::Mutex::new([None, None]);

fn read_for(side: usize, key: Option<i64>) -> Option<Reading> {
    let now = || if side == 0 { pad::aim() } else { pad::aim_left() };
    let Some(key) = key else { return now() };
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((k, r)) = read[side]
        && k == key
    {
        return Some(r);
    }
    let r = now()?;
    read[side] = Some((key, r));
    Some(r)
}

/// As [`hand`] (`side` 0) or [`left_hand`] (1), from the camera drawn from
/// at `camera` (where the title's will be: the one last drawn may be a
/// frame behind), with the controller as first read for the frame `key`
/// (all that is placed in a frame from one reading), the room turned into
/// the world by `turn` (the title's heading: [`title_turn`]).
pub fn hand_at(side: usize, start: [f32; 3], camera: Option<[f32; 3]>, key: Option<i64>, turn: f32) -> Option<([f32; 3], [[f32; 3]; 3])> {
    controller_turned(start, read_for(side, key)?, camera, turn)
}

/// The title's heading the room is turned by, as last given (radians).
pub fn title_turn() -> Option<f32> {
    head::title_turn()
}

/// The left controller in the world, as [`hand`] the right.
pub fn left_hand(start: [f32; 3]) -> Option<([f32; 3], [[f32; 3]; 3])> {
    controller(start, pad::aim_left()?, super::sixdof::last_camera())
}

fn controller_turned(
    start: [f32; 3],
    (aim, head_then): (openxr::Posef, openxr::Posef),
    camera: Option<[f32; 3]>,
    turn: f32,
) -> Option<([f32; 3], [[f32; 3]; 3])> {
    let settings = super::settings();
    if !settings.hands
        || !super::active()
        || !super::IMMERSIVE.load(std::sync::atomic::Ordering::Relaxed)
        || !start.iter().all(|c| c.is_finite())
    {
        return None;
    }
    let q = aim.orientation;
    let (ahead, right) = (head::forward(q), head::right(q));
    // Up in the room: right across ahead.
    let up = [
        right[1] * ahead[2] - right[2] * ahead[1],
        right[2] * ahead[0] - right[0] * ahead[2],
        right[0] * ahead[1] - right[1] * ahead[0],
    ];
    let left = [-right[0], -right[1], -right[2]];
    let head = head_then.position;
    let mut offset = pad::room_to_world(
        [aim.position.x - head.x, aim.position.y - head.y, aim.position.z - head.z],
        turn,
    );
    // From the camera drawn from (the one given, moved by the head), not
    // `start`: above it, and aside while aiming down the sights. Not if
    // further apart than that (a camera of another view).
    if let Some(world) = camera {
        let apart = [world[0] - start[0], world[1] - start[1], world[2] - start[2]];
        if length(apart) < 1.0 {
            for (o, a) in offset.iter_mut().zip(apart) {
                *o += a / settings.depth.max(1e-3);
            }
        }
    }
    let place = [
        start[0] + offset[0] * settings.depth,
        start[1] + offset[1] * settings.depth,
        start[2] + offset[2] * settings.depth,
    ];
    Some((
        place,
        [
            pad::room_to_world(ahead, turn),
            pad::room_to_world(left, turn),
            pad::room_to_world(up, turn),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::super::pad::room_to_world;

    #[test]
    fn the_room_turns_into_the_world() {
        // Ahead in the room (-Z), unturned: heading 0, the world's +X.
        let v = room_to_world([0.0, 0.0, -1.0], 0.0);
        assert!((v[0] - 1.0).abs() < 1e-5 && v[1].abs() < 1e-5 && v[2].abs() < 1e-5);
        // Left in the room (-X) is a quarter turn counter-clockwise: +Y.
        let v = room_to_world([-1.0, 0.0, 0.0], 0.0);
        assert!(v[0].abs() < 1e-5 && (v[1] - 1.0).abs() < 1e-5);
        // Up stays up.
        let v = room_to_world([0.0, 1.0, 0.0], 1.0);
        assert!((v[2] - 1.0).abs() < 1e-5);
        // Turned a quarter: ahead becomes +Y.
        let v = room_to_world([0.0, 0.0, -2.0], std::f32::consts::FRAC_PI_2);
        assert!(v[0].abs() < 1e-5 && (v[1] - 2.0).abs() < 1e-5);
    }

    #[test]
    fn the_hands_are_on_unless_turned_off() {
        assert!(super::parse(None));
        assert!(super::parse(Some("1")));
        assert!(super::parse(Some("yes")));
        assert!(!super::parse(Some("off")));
        assert!(!super::parse(Some(" 0 ")));
    }
}
