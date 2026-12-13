//! `immersive`'s motion prediction (`LARP_VR_PREDICT`): between the
//! title's frames the eyes are drawn from where its camera will be by then,
//! not where it was when the newest picture was drawn, so the title's own
//! camera motion (walking, driving, the stick's turns) goes on smoothly at
//! the headset's rate instead of in steps at the title's.
//!
//! Each frame's camera is kept with when its upscaler dispatch was recorded
//! ([`sample`], [`push`]): its place in the world less what larp moved it by
//! for the head (`sixdof`), and its heading less the head's when the head
//! turns it (`head::take_look`). The head's own motion is the eyes' already,
//! at every headset frame; what is left is the title's. Its speed and turn
//! rate are fitted to the last few frames ([`rates`]); a picture is then
//! drawn as from its camera moved on by them for the time since its frame,
//! for at most `LARP_VR_PREDICT_MAX` seconds ([`ahead`]). A cut (the camera
//! jumping), a held title (no frame for a while) or the upscaler's reset
//! stops it until the frames are steady again.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use openxr as xr;

use super::head;

/// What is predicted (`LARP_VR_PREDICT`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Predict {
    /// The camera's place and heading (`1`).
    All,
    /// Its place only (`move`).
    Move,
    /// Nothing (`0`, the default).
    Off,
}

pub(crate) fn parse(value: Option<&str>) -> Predict {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "yes" | "true") => Predict::All,
        Some("move" | "position" | "place") => Predict::Move,
        _ => Predict::Off,
    }
}

/// A frame's camera, as the title moved it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    /// When its dispatch was recorded.
    pub at: Instant,
    /// Its place in the title's world, less larp's move for the head.
    pub place: [f32; 3],
    /// Its heading (radians, counter-clockwise from above), less the
    /// head's when the head turns it.
    pub turn: f32,
}

/// The title camera's motion of late.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rates {
    /// Title-world units a second.
    pub velocity: [f32; 3],
    /// Radians a second, counter-clockwise from above.
    pub turning: f32,
    /// The newest frame's time, and the usual time between frames.
    pub newest: Instant,
    pub interval: Duration,
}

/// How far back frames count for the rates.
const WINDOW: Duration = Duration::from_millis(300);
/// At most this many of them.
const KEPT: usize = 4;
/// A move this far between two frames (title units: metres) is a cut.
const CUT_PLACE: f32 = 15.0;
/// A turn this large between two frames (radians) is a cut.
const CUT_TURN: f32 = 1.2;
/// Turns slower than this (radians a second) are not predicted: what is
/// left of the head's own turns in the title's heading, not the title's.
const TURN_FLOOR: f32 = 0.05;

static SAMPLES: Mutex<VecDeque<Sample>> = Mutex::new(VecDeque::new());

/// Whether the player is in a vehicle (`larp-hle`'s seat), if it can tell.
static RIDING: OnceLock<fn() -> bool> = OnceLock::new();
static WAS_RIDING: AtomicBool = AtomicBool::new(false);

/// Where to ask whether the player is in a vehicle.
pub(crate) fn riding_from(riding: fn() -> bool) {
    let _ = RIDING.set(riding);
}

/// Whether the player is in a vehicle (as the seat is read; no other
/// effect).
pub(crate) fn in_vehicle() -> bool {
    RIDING.get().is_some_and(|f| f())
}

/// Whether the camera's motion is to be left alone: in a vehicle. Your own
/// vehicle moves with the camera, so drawn from a camera moved on it slides
/// back and snaps forward at every frame of the title (over a metre at
/// driving speed). Clears the motion kept when it is.
pub(crate) fn riding() -> bool {
    let riding = RIDING.get().is_some_and(|f| f());
    if WAS_RIDING.swap(riding, Ordering::Relaxed) != riding {
        tracing::info!(
            in_vehicle = riding,
            "VR: the title's camera motion prediction is {} (LARP_VR_PREDICT)",
            if riding {
                "off in a vehicle"
            } else {
                "on again"
            }
        );
    }
    if riding {
        held().clear();
    }
    riding
}

fn held() -> std::sync::MutexGuard<'static, VecDeque<Sample>> {
    SAMPLES.lock().unwrap_or_else(|e| e.into_inner())
}

/// A frame's camera from its matrix (rows right, up, back and place in
/// the world, Z up) and axes: `applied` is larp's move of it for the head
/// (room metres, of a head facing `head_heading`, at `scale` title units a
/// metre), and `head_turn` the head's heading when the head turns it.
pub(crate) fn sample(
    at: Instant,
    matrix: &[[f32; 4]; 4],
    axes: &[[f32; 3]; 3],
    applied: [f32; 3],
    head_heading: f32,
    head_turn: Option<f32>,
    scale: f32,
) -> Option<Sample> {
    let place = [matrix[3][0], matrix[3][1], matrix[3][2]];
    if !place.iter().all(|c| c.is_finite()) {
        return None;
    }
    let moved = if applied == [0.0; 3] {
        [0.0; 3]
    } else {
        super::sixdof::to_world(applied, head_heading, axes[0], scale)?
    };
    let heading = heading(axes)?;
    Some(Sample {
        at,
        place: [
            place[0] - moved[0],
            place[1] - moved[1],
            place[2] - moved[2],
        ],
        turn: wrap(heading - head_turn.unwrap_or(0.0)),
    })
}

/// The heading of a camera with `axes` (right, up, back in the title's
/// world, Z up): radians, counter-clockwise from above; `None` looking
/// straight up or down.
pub(crate) fn heading(axes: &[[f32; 3]; 3]) -> Option<f32> {
    // Forward is -back.
    let (fx, fy) = (-axes[2][0], -axes[2][1]);
    (fx.hypot(fy) >= 1e-3).then(|| fy.atan2(fx))
}

/// Keeps `sample` for [`rates`]; `reset` (the upscaler's) forgets those
/// before it.
pub(crate) fn push(sample: Sample, reset: bool) {
    let mut samples = held();
    if reset {
        samples.clear();
    }
    if let Some(last) = samples.back()
        && (sample.at <= last.at || cut(last, &sample))
    {
        samples.clear();
    }
    samples.push_back(sample);
    while samples.len() > KEPT {
        samples.pop_front();
    }
}

fn cut(a: &Sample, b: &Sample) -> bool {
    let d = (0..3)
        .map(|i| (b.place[i] - a.place[i]).powi(2))
        .sum::<f32>()
        .sqrt();
    !(d < CUT_PLACE && wrap(b.turn - a.turn).abs() < CUT_TURN)
}

/// The title camera's motion now, if its frames are steady.
pub(crate) fn rates() -> Option<Rates> {
    fit(&held().iter().copied().collect::<Vec<_>>())
}

/// Speed and turn rate fitted to `samples` (oldest first) within
/// [`WINDOW`] of the newest, by least squares; `None` with fewer than two.
fn fit(samples: &[Sample]) -> Option<Rates> {
    let newest = *samples.last()?;
    let kept: Vec<&Sample> = samples
        .iter()
        .filter(|s| newest.at.duration_since(s.at) <= WINDOW)
        .collect();
    if kept.len() < 2 {
        return None;
    }
    let t: Vec<f64> = kept
        .iter()
        .map(|s| -newest.at.duration_since(s.at).as_secs_f64())
        .collect();
    // Headings unwrapped from the oldest on.
    let mut turns = vec![kept[0].turn as f64];
    for w in kept.windows(2) {
        let last = *turns.last().unwrap_or(&0.0);
        turns.push(last + wrap(w[1].turn - w[0].turn) as f64);
    }
    let n = t.len() as f64;
    let mean = t.iter().sum::<f64>() / n;
    let spread: f64 = t.iter().map(|x| (x - mean).powi(2)).sum();
    if spread < 1e-8 {
        return None;
    }
    let slope = |values: &[f64]| {
        let m = values.iter().sum::<f64>() / n;
        t.iter()
            .zip(values)
            .map(|(x, v)| (x - mean) * (v - m))
            .sum::<f64>()
            / spread
    };
    let velocity = [0, 1, 2].map(|i| {
        // Relative to the newest, for precision far from the world's middle.
        let v: Vec<f64> = kept
            .iter()
            .map(|s| (s.place[i] - newest.place[i]) as f64)
            .collect();
        slope(&v) as f32
    });
    let turning = slope(&turns) as f32;
    let span = newest.at.duration_since(kept[0].at);
    Some(Rates {
        velocity,
        turning: if turning.abs() < TURN_FLOOR {
            0.0
        } else {
            turning
        },
        newest: newest.at,
        interval: span / (kept.len() as u32 - 1),
    })
}

/// How far the camera of the frame at `sample` has gone on by `now`, at
/// `rates`: its move in the title's world and its turn (radians,
/// counter-clockwise from above), for at most `limit` seconds; nothing once
/// the title has given no frame for three of its usual intervals.
pub(crate) fn ahead(
    sample: &Sample,
    rates: &Rates,
    now: Instant,
    limit: f32,
    what: Predict,
) -> Option<([f32; 3], f32)> {
    if what == Predict::Off {
        return None;
    }
    let stale = now.saturating_duration_since(rates.newest);
    if stale > (rates.interval * 3).max(Duration::from_millis(50)) {
        return None;
    }
    let dt = now
        .saturating_duration_since(sample.at)
        .as_secs_f32()
        .min(limit);
    let turn = if what == Predict::All {
        rates.turning * dt
    } else {
        0.0
    };
    Some((rates.velocity.map(|v| v * dt), turn))
}

/// The room orientation a picture is drawn as from, `source`, turned on
/// by the camera's `turn` (counter-clockwise from above), and the camera's
/// `moved` (title world) in that turned camera's axes, from the picture's
/// camera `axes` (right, up, back in the title's world): what to add to
/// each eye's place in the picture's camera.
pub(crate) fn applied_to(
    source: xr::Quaternionf,
    axes: &[[f32; 3]; 3],
    moved: [f32; 3],
    turn: f32,
) -> (xr::Quaternionf, [f32; 3]) {
    // The eye looks further the way the camera turns: the picture's
    // camera stands that much the other way in the room.
    let turned = head::mul(head::from_heading_pitch(-turn, 0.0), source);
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let in_camera = [
        dot(moved, axes[0]),
        dot(moved, axes[1]),
        dot(moved, axes[2]),
    ];
    (
        turned,
        head::rotate(head::mul(head::conj(turned), source), in_camera),
    )
}

/// Counts for the log line [`note`] writes every 10 s.
struct Noted {
    since: Option<Instant>,
    frames: u32,
    predicted: u32,
    ahead_ms: f32,
    speed: f32,
    turning: f32,
}
static NOTED: Mutex<Noted> = Mutex::new(Noted {
    since: None,
    frames: 0,
    predicted: 0,
    ahead_ms: 0.0,
    speed: 0.0,
    turning: 0.0,
});

/// A headset frame drawn with `rates`, its newest picture moved on by
/// `ahead_ms` if it was: a log line every 10 s says how it went.
pub(crate) fn note(rates: Option<&Rates>, ahead_ms: Option<f32>) {
    let mut n = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let since = *n.since.get_or_insert_with(Instant::now);
    n.frames += 1;
    if let Some(ms) = ahead_ms {
        n.predicted += 1;
        n.ahead_ms += ms;
    }
    if let Some(r) = rates {
        let speed = r.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
        n.speed = n.speed.max(speed);
        n.turning = n.turning.max(r.turning.abs());
    }
    if since.elapsed() >= Duration::from_secs(10) {
        tracing::info!(
            headset_frames = n.frames,
            predicted = n.predicted,
            mean_ahead_ms = if n.predicted > 0 {
                n.ahead_ms / n.predicted as f32
            } else {
                0.0
            },
            fastest_m_per_s = n.speed,
            fastest_turn_rad_per_s = n.turning,
            "VR: the title's camera motion predicted between its frames (LARP_VR_PREDICT)"
        );
        *n = Noted {
            since: Some(Instant::now()),
            frames: 0,
            predicted: 0,
            ahead_ms: 0.0,
            speed: 0.0,
            turning: 0.0,
        };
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

    const LEVEL: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]];

    fn at(base: Instant, ms: u64, place: [f32; 3], turn: f32) -> Sample {
        Sample {
            at: base + Duration::from_millis(ms),
            place,
            turn,
        }
    }

    #[test]
    fn steady_motion_is_fitted() {
        let t0 = Instant::now();
        // 10 m/s along x, turning 1 rad/s, a frame each 40 ms (25 fps).
        let s: Vec<Sample> = (0..4)
            .map(|i| at(t0, i * 40, [0.4 * i as f32, 5.0, 0.0], 0.04 * i as f32))
            .collect();
        let r = fit(&s).unwrap();
        assert!((r.velocity[0] - 10.0).abs() < 1e-3, "{:?}", r.velocity);
        assert!(r.velocity[1].abs() < 1e-3 && r.velocity[2].abs() < 1e-3);
        assert!((r.turning - 1.0).abs() < 1e-3, "{}", r.turning);
        assert_eq!(r.interval, Duration::from_millis(40));
    }

    #[test]
    fn uneven_frames_give_the_same_speed() {
        let t0 = Instant::now();
        let s = [
            at(t0, 0, [0.0; 3], 0.0),
            at(t0, 30, [0.3, 0.0, 0.0], 0.0),
            at(t0, 80, [0.8, 0.0, 0.0], 0.0),
            at(t0, 100, [1.0, 0.0, 0.0], 0.0),
        ];
        let r = fit(&s).unwrap();
        assert!((r.velocity[0] - 10.0).abs() < 1e-3, "{:?}", r.velocity);
    }

    #[test]
    fn turns_through_the_back_are_unwrapped() {
        let t0 = Instant::now();
        let s = [at(t0, 0, [0.0; 3], 3.1), at(t0, 50, [0.0; 3], -3.13)];
        let r = fit(&s).unwrap();
        // 0.053 rad forward in 50 ms, not 6.23 back.
        assert!((r.turning - 1.0566).abs() < 0.01, "{}", r.turning);
    }

    #[test]
    fn slow_turns_are_left_alone() {
        let t0 = Instant::now();
        let s = [at(t0, 0, [0.0; 3], 0.0), at(t0, 50, [0.0; 3], 0.001)];
        assert_eq!(fit(&s).unwrap().turning, 0.0);
    }

    #[test]
    fn frames_long_ago_do_not_count() {
        let t0 = Instant::now();
        let s = [
            at(t0, 0, [100.0, 0.0, 0.0], 0.0),
            at(t0, 400, [0.0; 3], 0.0),
            at(t0, 440, [0.4, 0.0, 0.0], 0.0),
        ];
        let r = fit(&s).unwrap();
        assert!((r.velocity[0] - 10.0).abs() < 1e-3, "{:?}", r.velocity);
        assert!(fit(&s[..2]).is_none());
    }

    #[test]
    fn ahead_is_held_to_its_limit_and_stops_when_the_title_stops() {
        let t0 = Instant::now();
        let s = [at(t0, 0, [0.0; 3], 0.0), at(t0, 40, [0.4, 0.0, 0.0], 0.04)];
        let r = fit(&s).unwrap();
        let newest = s[1];
        let (moved, turn) = ahead(
            &newest,
            &r,
            newest.at + Duration::from_millis(20),
            0.1,
            Predict::All,
        )
        .unwrap();
        assert!(
            (moved[0] - 0.2).abs() < 1e-3 && (turn - 0.02).abs() < 1e-3,
            "{moved:?} {turn}"
        );
        // An older picture goes on from its own time.
        let (moved, _) = ahead(
            &s[0],
            &r,
            newest.at + Duration::from_millis(20),
            0.1,
            Predict::All,
        )
        .unwrap();
        assert!((moved[0] - 0.6).abs() < 1e-3, "{moved:?}");
        // Held to 0.1 s.
        let (moved, _) = ahead(
            &s[0],
            &r,
            newest.at + Duration::from_millis(100),
            0.1,
            Predict::Move,
        )
        .unwrap();
        assert!((moved[0] - 1.0).abs() < 1e-3, "{moved:?}");
        // No frame for 3 intervals: still.
        assert!(
            ahead(
                &newest,
                &r,
                newest.at + Duration::from_millis(130),
                0.1,
                Predict::All
            )
            .is_none()
        );
        assert!(ahead(&newest, &r, newest.at, 0.1, Predict::Off).is_none());
    }

    #[test]
    fn move_only_leaves_the_heading() {
        let t0 = Instant::now();
        let s = [at(t0, 0, [0.0; 3], 0.0), at(t0, 40, [0.0; 3], 0.4)];
        let r = fit(&s).unwrap();
        let (_, turn) = ahead(
            &s[1],
            &r,
            s[1].at + Duration::from_millis(10),
            0.1,
            Predict::Move,
        )
        .unwrap();
        assert_eq!(turn, 0.0);
    }

    #[test]
    fn a_cut_forgets_what_came_before() {
        let t0 = Instant::now();
        let mut samples = VecDeque::new();
        std::mem::swap(&mut *held(), &mut samples);
        push(at(t0, 0, [0.0; 3], 0.0), false);
        push(at(t0, 40, [0.4, 0.0, 0.0], 0.0), false);
        assert!(rates().is_some());
        push(at(t0, 80, [500.0, 0.0, 0.0], 0.0), false);
        assert!(rates().is_none());
        push(at(t0, 120, [500.4, 0.0, 0.0], 0.0), false);
        assert!(rates().is_some());
        push(at(t0, 160, [500.8, 0.0, 0.0], 0.0), true);
        assert!(rates().is_none());
        std::mem::swap(&mut *held(), &mut samples);
    }

    #[test]
    fn a_sample_takes_off_larps_move_and_the_heads_turn() {
        let t0 = Instant::now();
        // Level camera facing +y (forward = -back = +y): heading pi/2.
        let mut m = [[0.0; 4]; 4];
        for r in 0..3 {
            for c in 0..3 {
                m[r][c] = LEVEL[r][c];
            }
        }
        m[3] = [10.0, 20.0, 1.5, 0.0];
        let s = sample(t0, &m, &LEVEL, [0.0; 3], 0.0, None, 1.0).unwrap();
        assert_eq!(s.place, [10.0, 20.0, 1.5]);
        assert!(
            (s.turn - std::f32::consts::FRAC_PI_2).abs() < 1e-5,
            "{}",
            s.turn
        );
        // The head turned it by 0.5: the title's own heading is the rest.
        let s = sample(t0, &m, &LEVEL, [0.0; 3], 0.0, Some(0.5), 1.0).unwrap();
        assert!((s.turn - (std::f32::consts::FRAC_PI_2 - 0.5)).abs() < 1e-5);
        // Moved 0.2 m to the head's right (the camera's right is +x): taken off.
        let s = sample(t0, &m, &LEVEL, [0.2, 0.0, 0.0], 0.0, None, 1.0).unwrap();
        assert!(
            (s.place[0] - 9.8).abs() < 1e-5 && (s.place[1] - 20.0).abs() < 1e-5,
            "{:?}",
            s.place
        );
    }

    #[test]
    fn the_eyes_go_where_the_camera_goes() {
        let ahead_of = head::from_heading_pitch(0.0, 0.0);
        // The camera moving forward (-back) 1 unit: the eye 1 unit along
        // the camera's -z.
        let forward = [-LEVEL[2][0], -LEVEL[2][1], -LEVEL[2][2]];
        let (turned, eye) = applied_to(ahead_of, &LEVEL, forward, 0.0);
        assert!(
            (eye[2] + 1.0).abs() < 1e-5 && eye[0].abs() < 1e-5,
            "{eye:?}"
        );
        assert!((head::heading_pitch(turned).0).abs() < 1e-6);
        // Turning left 0.1: the picture's camera stands 0.1 to the right in
        // the room, so an eye looking ahead sees 0.1 further left in it.
        let (turned, _) = applied_to(ahead_of, &LEVEL, [0.0; 3], 0.1);
        let eye_in_camera = head::mul(head::conj(turned), ahead_of);
        assert!((head::heading_pitch(eye_in_camera).0 - 0.1).abs() < 1e-5);
    }

    #[test]
    fn settings_read_as_written() {
        assert_eq!(parse(None), Predict::Off);
        assert_eq!(parse(Some(" 0 ")), Predict::Off);
        assert_eq!(parse(Some("move")), Predict::Move);
        assert_eq!(parse(Some("1")), Predict::All);
    }
}
