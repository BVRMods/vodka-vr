//! `immersive`, `LARP_VR_6DOF=1`: the head's place moves the title's own
//! camera. The title hands its camera frame (right, forward, up and
//! position rows, in its world, Z up) to the function that makes the game
//! viewport's camera from it (detoured in `apps/larp` `hooks`); there the
//! position is moved by where the head is from where it was at the last
//! recentre, so the title draws from the head's place: true parallax,
//! nothing uncovered to fill.
//!
//! The picture of a frame was drawn from where the head was when its
//! camera was made, not where it is when it is shown: what each frame was
//! moved by is kept, by the position it gave the camera, and the drawing
//! of the eyes moves them only by the rest ([`applied`]).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::head;

/// What `LARP_VR_6DOF` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SixDof {
    Off,
    /// The eyes rebuilt from the picture and its depth only.
    Picture,
    /// The title's camera moved, the rest from the picture.
    Camera,
}

pub(super) fn parse(text: Option<&str>) -> SixDof {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "no" | "false") => SixDof::Off,
        Some("picture" | "reproject") => SixDof::Picture,
        _ => SixDof::Camera,
    }
}

/// Where the head was at the last recentre, in the room (the run's
/// reference space).
static ANCHOR: Mutex<Option<[f32; 3]>> = Mutex::new(None);

/// A camera position given to the title.
struct Given {
    /// As given (within its sector).
    moved: [f32; 3],
    /// In the world, as the viewport's camera has it (the sector added).
    world: [f32; 3],
    /// The room offset it was moved by.
    by: [f32; 3],
    /// The eye it was for (alternate eyes).
    eye: Option<usize>,
    /// The title's asks for the look by when this camera was applied
    /// (`head::asks_made`), on the same thread: which head it was turned to.
    ask: u64,
}
static GIVEN: Mutex<VecDeque<Given>> = Mutex::new(VecDeque::new());

fn remember(given: Given) {
    let mut kept = held(&GIVEN);
    if kept.len() >= 16 {
        kept.pop_front();
    }
    kept.push_back(given);
}

/// How frames' cameras were told apart since the last log line: found
/// by the world position, by the position within the sector, not found;
/// the nearest distance of the last not found; the eyes found, in turn
/// (one bit each, newest lowest), and how many.
#[derive(Default)]
struct Told {
    world: u32,
    local: u32,
    lost: u32,
    nearest: f32,
    eyes: u32,
    count: u32,
    since: Option<Instant>,
    /// Frames whose head was found by their camera, of those how many had
    /// another at their dispatch, and frames not found.
    tagged: u32,
    tag_ahead: u32,
    untagged: u32,
    /// The look's lag votes and the count chosen ([`Lag`]).
    votes: [f32; 3],
    behind: usize,
    turned: u32,
    head_sum: f32,
    misfit_sum: f32,
}
static TOLD: Mutex<Told> = Mutex::new(Told {
    world: 0,
    local: 0,
    lost: 0,
    nearest: 0.0,
    eyes: 0,
    count: 0,
    since: None,
    tagged: 0,
    tag_ahead: 0,
    untagged: 0,
    votes: [0.0; 3],
    behind: 0,
    turned: 0,
    head_sum: 0.0,
    misfit_sum: 0.0,
});

/// Each eye's place from the head's centre, in the room, as the headset
/// last had them (`LARP_VR_STEREO=alternate`).
static EYES: Mutex<[[f32; 3]; 2]> = Mutex::new([[-0.032, 0.0, 0.0], [0.032, 0.0, 0.0]]);
/// The eye the next frame's camera is for, and when the last was given.
static NEXT_EYE: Mutex<(usize, Option<Instant>)> = Mutex::new((0, None));

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn set_anchor(at: Option<[f32; 3]>) {
    *held(&ANCHOR) = at;
}

pub(super) fn set_eyes(eyes: [[f32; 3]; 2]) {
    if eyes.iter().flatten().all(|c| c.is_finite()) {
        *held(&EYES) = eyes;
    }
}

/// Whether the title draws the eyes in turn now.
pub(super) fn alternating() -> bool {
    super::settings().stereo.in_turn() && super::settings().three_d && super::immersive_shown()
}

/// The eyes in pairs (`LARP_VR_STEREO=pairs`): the game's clocks are held
/// still for every second frame, which is drawn for the right eye, so it
/// shows the world as the frame before it (drawn for the left) did; the
/// time held is given to the frame after.
struct Pairs {
    /// The frame begun now is held still (the right eye's).
    held: bool,
    /// The clocks' last count before the held frame, given back after it.
    kept: Option<i64>,
    /// For the log: frames begun, and cameras given in frames moving and
    /// held still.
    frames: u64,
    cameras: [u64; 2],
    logged: Option<Instant>,
}

static PAIRS: Mutex<Pairs> = Mutex::new(Pairs {
    held: false,
    kept: None,
    frames: 0,
    cameras: [0; 2],
    logged: None,
});

/// Whether the title draws the eyes in pairs now.
pub(super) fn pairing() -> bool {
    super::settings().stereo == super::Stereo::Pairs && alternating()
}

/// Whether the hook on the game's clocks is wanted.
pub fn pairs_wanted() -> bool {
    super::enabled() && super::settings().stereo == super::Stereo::Pairs && super::settings().three_d
}

/// At the start of the game's frame, on its thread, before its clocks are
/// stepped from their last count `last` (`now`: the counter's now): the
/// count to keep as their last instead, if any. A held frame gets `now`
/// (no time passes in it); the frame after gets the count before it back
/// (its step covers both).
pub fn frame_begun(last: i64, now: i64) -> Option<i64> {
    let mut p = held(&PAIRS);
    p.frames += 1;
    let hold = pairing() && !p.held;
    p.held = hold;
    let given = if hold {
        p.kept = Some(last);
        Some(now)
    } else {
        p.kept.take()
    };
    let due = p.logged.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
    if due && pairing() {
        tracing::info!(
            frames = p.frames,
            cameras_moving = p.cameras[0],
            cameras_held = p.cameras[1],
            "VR: eyes drawn in pairs, the world held still for the right eye's (LARP_VR_STEREO=pairs)"
        );
        p.frames = 0;
        p.cameras = [0; 2];
        p.logged = Some(Instant::now());
    }
    given
}

/// The longest step the game's clocks take (seconds), `own` when not in
/// pairs: a step then covers two frames.
pub fn longest_step(own: f32) -> f32 {
    if pairing() { own.max(0.2) } else { own }
}

/// Whether the head's place moves the title's camera now.
fn placing() -> bool {
    super::settings().six_dof == SixDof::Camera && !super::testing(super::Test::Camera) && super::immersive_shown()
}

/// Whether the title's camera is to be moved now.
fn moving() -> bool {
    placing() || alternating()
}

/// Whether the hook is wanted at all.
pub fn wanted() -> bool {
    super::enabled()
        && (super::settings().six_dof == SixDof::Camera
            || (super::settings().stereo.in_turn() && super::settings().three_d))
}

/// The eye for a camera given now: the other one than last time, unless the
/// last was a moment ago (the same frame's camera made again).
fn next_eye() -> usize {
    if pairing() {
        // The frame's: the right eye's while the world is held still.
        let mut p = held(&PAIRS);
        let eye = usize::from(p.held);
        p.cameras[eye] += 1;
        return eye;
    }
    let mut next = held(&NEXT_EYE);
    let now = Instant::now();
    let eye = match next.1 {
        Some(last) if now.duration_since(last) < Duration::from_millis(4) => next.0 ^ 1,
        _ => next.0,
    };
    *next = (eye ^ 1, Some(now));
    eye
}

/// `v` no longer than `limit`.
pub(super) fn clamp(v: [f32; 3], limit: f32) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n > limit {
        v.map(|c| c * limit / n)
    } else {
        v
    }
}

/// The room offset `by` (x right, y up, z back of a head facing `heading`)
/// in the title's world, for a camera whose right is `right` (Z up),
/// scaled by `scale`.
pub(super) fn to_world(
    by: [f32; 3],
    heading: f32,
    right: [f32; 3],
    scale: f32,
) -> Option<[f32; 3]> {
    let a = head::rotate(head::conj(head::from_heading_pitch(heading, 0.0)), by);
    let n = (right[0] * right[0] + right[1] * right[1]).sqrt();
    if n.is_nan() || n <= 1e-3 {
        return None;
    }
    let r = [right[0] / n, right[1] / n];
    // Level forward: up (Z) cross right.
    let f = [-r[1], r[0]];
    Some([
        (r[0] * a[0] - f[0] * a[2]) * scale,
        (r[1] * a[0] - f[1] * a[2]) * scale,
        a[1] * scale,
    ])
}

/// The title's game camera as last given (in the world: moved by the head,
/// if it was).
pub(super) fn last_camera() -> Option<[f32; 3]> {
    held(&GIVEN).back().map(|g| g.world)
}

/// From the title's camera frame, on its thread: the position to give it
/// instead of `position` (within its sector, which is at `sector` in the
/// world's x and y), if larp moves it now.
pub fn camera_position(right: [f32; 3], position: [f32; 3], sector: [f32; 2]) -> Option<[f32; 3]> {
    if !position.iter().all(|c| c.is_finite()) {
        return None;
    }
    let ask = head::asks_made();
    if !moving() {
        // Not moved: kept only for the head its frame was turned to.
        if super::active() && super::IMMERSIVE.load(Ordering::Relaxed) {
            remember(Given {
                moved: position,
                world: [
                    position[0] + sector[0],
                    position[1] + sector[1],
                    position[2],
                ],
                by: [0.0; 3],
                eye: None,
                ask,
            });
        }
        return None;
    }
    let at = head::latest()?;
    let settings = super::settings();
    let p = at.pose.position;
    // The head's place from the recentre's, with the camera's place on.
    let mut by = match (*held(&ANCHOR)).filter(|_| placing()) {
        Some(anchor) => clamp(
            [p.x - anchor[0], p.y - anchor[1], p.z - anchor[2]],
            settings.six_dof_limit,
        ),
        None => [0.0; 3],
    };
    // An eye's place from the head's, with the eyes in turn.
    let eye = alternating().then(next_eye);
    if let Some(e) = eye {
        let off = held(&EYES)[e];
        by = [by[0] + off[0], by[1] + off[1], by[2] + off[2]];
    }
    let (heading, _) = head::heading_pitch(at.pose.orientation);
    let w = to_world(by, heading, right, settings.depth)?;
    let moved = [position[0] + w[0], position[1] + w[1], position[2] + w[2]];
    remember(Given {
        moved,
        world: [moved[0] + sector[0], moved[1] + sector[1], moved[2]],
        by,
        eye,
        ask,
    });
    Some(moved)
}

/// The head the frame whose camera is at `position` (in the world) was
/// turned to, found by its camera: `Some` once that camera is found (inner
/// `None`: no head kept for it). The head when the title last asked for its
/// look is no good at the frame's upscaler dispatch: the title's thread is
/// often a frame ahead of the one recording the dispatch. `heading` (the
/// camera's, radians, counter-clockwise from above) tells how many asks
/// behind the camera's heading is ([`Lag`]).
pub(super) fn turned_to(position: [f32; 3], heading: Option<f32>) -> Option<Option<head::Head>> {
    let ask = found_ask(position);
    let mut told = held(&TOLD);
    let Some(ask) = ask else {
        told.untagged += 1;
        return None;
    };
    let mut lag = held(&LAG);
    let behind = match heading {
        Some(h) => lag.choose(
            h,
            [0, 1, 2].map(|l| {
                ask.checked_sub(l)
                    .and_then(head::ask)
                    .map(|(_, handed)| handed)
            }),
        ),
        None => lag.chosen(),
    };
    told.tagged += 1;
    told.votes = lag.votes;
    told.behind = behind;
    told.turned = lag.turned;
    told.head_sum = lag.head_sum;
    told.misfit_sum = lag.misfit_sum;
    let tag = ask
        .checked_sub(behind as u64)
        .and_then(head::ask)
        .and_then(|(h, _)| h);
    let heading_of = |h: Option<head::Head>| h.map(|h| head::heading_pitch(h.pose.orientation).0);
    if let (Some(a), Some(b)) = (heading_of(tag), heading_of(head::given()))
        && wrap(a - b).abs() > 0.002
    {
        told.tag_ahead += 1;
    }
    Some(tag)
}

/// The ask count kept with the camera given at `position` (in the world or
/// within its sector), if one is there.
fn found_ask(position: [f32; 3]) -> Option<u64> {
    let given = held(&GIVEN);
    let apart = |p: &[f32; 3]| {
        (0..3)
            .map(|i| (p[i] - position[i]).abs())
            .fold(0.0f32, f32::max)
    };
    given
        .iter()
        .rev()
        .map(|g| (apart(&g.world).min(apart(&g.moved)), g))
        .filter(|(d, _)| *d < 0.01)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, g)| g.ask)
}

/// How many of the title's asks for the look its camera's heading is
/// behind, as its frames show: 0, 1 or 2. With the right count, the camera's
/// heading less the heading handed by that ask changes only by what the
/// title turned itself (the stick); with a wrong one it also jumps with the
/// head. Each frame the head turned in votes for the count that fits best;
/// older votes fade.
struct Lag {
    /// The last frame's camera heading and the heading handed by each
    /// count's ask.
    last: Option<(f32, [Option<f64>; 3])>,
    votes: [f32; 3],
    /// For the log: frames the head turned in, the head's turn and how far
    /// the camera's heading strayed from it with the count chosen (radians,
    /// summed).
    turned: u32,
    head_sum: f32,
    misfit_sum: f32,
}
static LAG: Mutex<Lag> = Mutex::new(Lag {
    last: None,
    votes: [0.0; 3],
    turned: 0,
    head_sum: 0.0,
    misfit_sum: 0.0,
});

impl Lag {
    fn choose(&mut self, heading: f32, handed: [Option<f64>; 3]) -> usize {
        if let Some((was, before)) = self.last
            && let (Some(a), Some(b)) = (handed[0], before[0])
            && (a - b).abs() > 0.004
        {
            let misfit = |l: usize| match (handed[l], before[l]) {
                (Some(a), Some(b)) => Some(wrap(heading - was - (a - b) as f32).abs()),
                _ => None,
            };
            if let Some(m) = misfit(self.chosen()) {
                self.turned += 1;
                self.head_sum += (a - b).abs() as f32;
                self.misfit_sum += m;
            }
            let mut fits: Vec<(usize, f32)> =
                (0..3).filter_map(|l| misfit(l).map(|m| (l, m))).collect();
            fits.sort_by(|a, b| a.1.total_cmp(&b.1));
            // Only a clear winner: while the head turns steadily, every
            // count fits alike.
            if let [(best, m), (_, next), ..] = fits[..]
                && next - m > 0.003
            {
                for v in &mut self.votes {
                    *v *= 0.97;
                }
                self.votes[best] += 1.0;
            }
        }
        self.last = Some((heading, handed));
        self.chosen()
    }

    /// The count with the most votes; 0 until one has more.
    fn chosen(&self) -> usize {
        let mut best = 0;
        for l in 1..3 {
            if self.votes[l] > self.votes[best] {
                best = l;
            }
        }
        best
    }
}

/// `a` in -pi..pi.
fn wrap(a: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (a + PI).rem_euclid(TAU) - PI
}

/// What the frame whose camera is at `position` (in the world) was drawn
/// moved by (a room offset) and for which eye: the camera given at that
/// position. Not found while larp moves the camera: the head's part of the
/// last given (near enough), and no eye: a frame of the wrong eye shown as
/// the other's would throw the whole view an eye-distance aside.
pub(super) fn applied(position: [f32; 3]) -> ([f32; 3], Option<usize>) {
    let given = held(&GIVEN);
    let apart = |p: &[f32; 3]| {
        (0..3)
            .map(|i| (p[i] - position[i]).abs())
            .fold(0.0f32, f32::max)
    };
    // The eyes' cameras are some centimetres apart; float rounding at the
    // world's far ends some millimetres.
    let nearest = |of: fn(&Given) -> [f32; 3]| {
        given
            .iter()
            .map(|g| (apart(&of(g)), g))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    };
    let world = nearest(|g| g.world);
    let local = nearest(|g| g.moved);
    let found = match (world, local) {
        (Some((d, g)), _) if d < 0.01 => Some((g, true)),
        (_, Some((d, g))) if d < 0.01 => Some((g, false)),
        _ => None,
    };
    if given.is_empty() {
        return ([0.0; 3], None);
    }
    let result = match found {
        Some((g, _)) => (g.by, g.eye),
        None => match given.back() {
            Some(last) if moving() => {
                let off = last.eye.map_or([0.0; 3], |e| held(&EYES)[e]);
                (
                    [
                        last.by[0] - off[0],
                        last.by[1] - off[1],
                        last.by[2] - off[2],
                    ],
                    None,
                )
            }
            _ => ([0.0; 3], None),
        },
    };
    let mut told = held(&TOLD);
    match found {
        Some((_, true)) => told.world += 1,
        Some((_, false)) => told.local += 1,
        None => {
            told.lost += 1;
            told.nearest = world.map_or(f32::NAN, |w| w.0);
        }
    }
    if let Some(e) = result.1 {
        told.eyes = (told.eyes << 1) | e as u32;
        told.count += 1;
    }
    let since = *told.since.get_or_insert_with(Instant::now);
    if since.elapsed() >= Duration::from_secs(10) {
        let shown = told.count.min(24);
        let eyes: String = (0..shown)
            .rev()
            .map(|i| if told.eyes >> i & 1 == 0 { 'L' } else { 'R' })
            .collect();
        tracing::info!(
            by_world = told.world,
            by_sector = told.local,
            not_found = told.lost,
            nearest = told.nearest,
            eyes,
            heads_by_camera = told.tagged,
            heads_moved_on_by_dispatch = told.tag_ahead,
            heads_not_found = told.untagged,
            look_behind = told.behind,
            look_votes = ?told.votes.map(|v| v.round() as u32),
            head_turn_deg_per_frame = told.head_sum.to_degrees() / told.turned.max(1) as f32,
            camera_off_deg_per_frame = told.misfit_sum.to_degrees() / told.turned.max(1) as f32,
            "VR: frames' cameras told apart (last 10 s)"
        );
        *told = Told {
            since: Some(Instant::now()),
            ..Told::default()
        };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_reads_as_asked() {
        assert_eq!(parse(None), SixDof::Camera);
        assert_eq!(parse(Some("1")), SixDof::Camera);
        assert_eq!(parse(Some("picture")), SixDof::Picture);
        assert_eq!(parse(Some("0")), SixDof::Off);
    }

    #[test]
    fn a_step_in_the_room_is_a_step_along_the_camera() {
        // The head facing -Z (heading 0), the camera's right along world +X
        // (so it looks along +Y). A step right: +X; forward (-Z in the
        // room): +Y; up: +Z.
        let right = [1.0, 0.0, 0.0];
        let w = to_world([0.5, 0.0, 0.0], 0.0, right, 1.0).unwrap();
        assert!((w[0] - 0.5).abs() < 1e-5 && w[1].abs() < 1e-5 && w[2].abs() < 1e-5);
        let w = to_world([0.0, 0.0, -0.5], 0.0, right, 1.0).unwrap();
        assert!(w[0].abs() < 1e-5 && (w[1] - 0.5).abs() < 1e-5);
        let w = to_world([0.0, 0.3, 0.0], 0.0, right, 2.0).unwrap();
        assert!((w[2] - 0.6).abs() < 1e-5);
        // The head turned left a quarter (heading +pi/2, facing -X in the
        // room): a step along -X in the room is forward for it.
        let w = to_world([-0.5, 0.0, 0.0], std::f32::consts::FRAC_PI_2, right, 1.0).unwrap();
        assert!(w[0].abs() < 1e-4 && (w[1] - 0.5).abs() < 1e-4, "{w:?}");
        // The camera's pitch does not matter: a right row tilted out of
        // level is flattened.
        assert!(to_world([0.1, 0.0, 0.0], 0.0, [0.0, 0.0, 1.0], 1.0).is_none());
    }

    #[test]
    fn a_frames_eye_is_found_by_its_place_in_the_world() {
        // Two cameras given, an eye-distance apart within a sector at
        // (3200, -64): the viewport's camera has them with the sector on.
        {
            let mut given = held(&GIVEN);
            given.clear();
            for (eye, x) in [(0, 10.0f32), (1, 10.064)] {
                given.push_back(Given {
                    moved: [x, 5.0, 2.0],
                    world: [x + 3200.0, 5.0 - 64.0, 2.0],
                    by: [0.0; 3],
                    eye: Some(eye),
                    ask: 100 + eye as u64,
                });
            }
        }
        assert_eq!(applied([3210.0, -59.0, 2.0]).1, Some(0));
        assert_eq!(applied([3210.064, -59.0, 2.0]).1, Some(1));
        assert_eq!(applied([10.064, 5.0, 2.0]).1, Some(1));
        // Nowhere near: no eye, rather than a guess.
        assert_eq!(applied([3211.0, -59.0, 2.0]).1, None);
        // Each frame's ask, found by its camera.
        assert_eq!(found_ask([3210.064, -59.0, 2.0]), Some(101));
        assert_eq!(found_ask([10.0, 5.0, 2.0]), Some(100));
        assert_eq!(found_ask([3211.0, -59.0, 2.0]), None);
        held(&GIVEN).clear();
    }

    #[test]
    fn longer_than_the_limit_is_held_to_it() {
        let v = clamp([3.0, 4.0, 0.0], 1.0);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn the_looks_lag_is_found_from_the_frames() {
        // The head turns 0.05 a frame; the camera shows it one ask late,
        // while the stick turns it 0.01 a frame too.
        let mut lag = Lag {
            last: None,
            votes: [0.0; 3],
            turned: 0,
            head_sum: 0.0,
            misfit_sum: 0.0,
        };
        // Turning unevenly, as a head does.
        let handed = |n: i32| f64::from(n) * 0.05 + 0.03 * f64::from(n % 3);
        let mut chosen = 0;
        for n in 3..20 {
            let camera = (handed(n - 1) + f64::from(n) * 0.01) as f32;
            chosen = lag.choose(camera, [handed(n), handed(n - 1), handed(n - 2)].map(Some));
        }
        assert_eq!(chosen, 1);
        // The head still: no votes, the count kept.
        lag.choose(0.2, [Some(1.0); 3]);
        let before = lag.votes;
        for n in 21..25 {
            lag.choose(n as f32 * 0.01, [Some(1.0); 3]);
        }
        assert_eq!(lag.votes, before);
        assert_eq!(lag.chosen(), 1);
        // A camera on time: in a while it is 0.
        for n in 25..80 {
            chosen = lag.choose(
                handed(n) as f32,
                [handed(n), handed(n - 1), handed(n - 2)].map(Some),
            );
        }
        assert_eq!(chosen, 0);
    }
}
