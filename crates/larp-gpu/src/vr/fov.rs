//! `immersive`: the title's own vertical field of view made as wide as the
//! headset's (`LARP_VR_FOV`), so that more of the view is live picture and
//! less is filled from earlier frames.
//!
//! The title sets every viewport's projection through one function
//! (`Perspective(viewport, fov, aspect, near, far, flag)`, detoured in
//! `apps/larp` `hooks`), from many places: the game camera, reflections,
//! cube maps, the phone and menu scenes. Only the game camera's is to be
//! widened, and which caller that is is learnt here while the title runs:
//! the caller whose last field of view is the one in the frame's camera
//! (the viewport record the upscaler's dispatch takes it from), frame after
//! frame, is the game camera's.
//!
//! The title's camera code passes its own field of view each time, so the
//! one asked for is replaced, never scaled: the stored value is not read
//! back into the next.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Callers seen: the return address (0 for a free slot), the last field
/// of view given to the title (`f32` bits) and how many frames in a row
/// that was the frame's camera's.
const SITES: usize = 64;
static SITE: [AtomicUsize; SITES] = [const { AtomicUsize::new(0) }; SITES];
static GIVEN: [AtomicU32; SITES] = [const { AtomicU32::new(0) }; SITES];
static RUN: [AtomicU32; SITES] = [const { AtomicU32::new(0) }; SITES];
/// The game camera's caller, once learnt.
static GAME: AtomicUsize = AtomicUsize::new(0);
/// Callers found not to be the game camera's, and frames in a row the one
/// picked was widened without the camera following.
static REJECTED: [AtomicBool; SITES] = [const { AtomicBool::new(false) }; SITES];
static WRONG: AtomicU32 = AtomicU32::new(0);
/// Frames seen without a game camera's caller learnt.
static UNMATCHED: AtomicU64 = AtomicU64::new(0);
/// The headset's widest vertical field of view of one eye, in degrees
/// (`f32` bits; 0 until the first located views).
static HEADSET: AtomicU32 = AtomicU32::new(0);
/// The image's base, for the log.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Whether larp widened at the last frame seen, and frames left that are
/// not judged since it started again.
static WIDENING: AtomicBool = AtomicBool::new(false);
static SETTLING: AtomicU32 = AtomicU32::new(0);

/// Frames seen while widening, the one each caller was last called in,
/// and frames in a row the game camera's caller has not matched.
static FRAME: AtomicU32 = AtomicU32::new(0);
static CALLED: [AtomicU32; SITES] = [const { AtomicU32::new(0) }; SITES];
static MISSED: AtomicU32 = AtomicU32::new(0);
/// Whether the camera has followed the game camera's caller widened.
static FOLLOWED: AtomicBool = AtomicBool::new(false);

/// Frames a caller not called for has its last field of view no longer
/// count: it is another camera's that is not in use now.
const STALE: u32 = 3;

/// Frames not judged once widening starts again (the screen gone after a
/// cut scene or loading): those dispatched then were set up before, with
/// the screen's camera.
const SETTLE: u32 = 15;

/// Frames in a row that make a caller the game camera's, and while none
/// is (the first time in play, or after one was rejected): nothing is
/// widened then, so the sooner the better, and a wrong pick is found out
/// when it is widened.
const LEARNT: u32 = 30;
const FIRST: u32 = 8;

/// What `LARP_VR_FOV` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Wanted {
    /// The title's own.
    Game,
    /// The headset's vertical field of view, and a little more for head
    /// turns that reach the title late.
    Headset,
    /// These degrees.
    Degrees(f32),
}

pub(super) fn parse(text: Option<&str>) -> Wanted {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "auto" | "headset") => Wanted::Headset,
        Some("game" | "0" | "off") => Wanted::Game,
        Some(t) => t
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map_or(Wanted::Headset, |v| Wanted::Degrees(v.clamp(40.0, 140.0))),
    }
}

/// Degrees added to the headset's own field of view for [`Wanted::Headset`].
const MARGIN: f32 = 5.0;

/// The vertical field of view the game camera is to have now, if larp
/// changes it: only while `immersive` is shown.
fn target() -> Option<f32> {
    if !super::immersive_shown() || super::testing(super::Test::Fov)
    {
        return None;
    }

    match super::settings().fov {
        Wanted::Game => None,
        Wanted::Degrees(d) => Some(d),
        Wanted::Headset => {
            let h = f32::from_bits(HEADSET.load(Ordering::Relaxed));
            (h > 1.0).then(|| (h + MARGIN).min(140.0))
        }
    }
}

/// Whether the hook is wanted at all (VR on and a field of view asked for).
pub fn wanted() -> bool {
    super::enabled() && super::settings().fov != Wanted::Game
}

/// The image's base, for the log's offsets.
pub fn image_base(base: usize) {
    BASE.store(base, Ordering::Relaxed);
}

fn slot(site: usize) -> Option<usize> {
    let start = (site >> 4).wrapping_mul(0x9E37_79B9) % SITES;
    for i in 0..SITES {
        let k = (start + i) % SITES;
        match SITE[k].compare_exchange(0, site, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(k),
            Err(found) if found == site => return Some(k),
            Err(_) => {}
        }
    }
    None
}

/// Whether the caller at `site` (a return address) is the game camera's,
/// as learnt.
pub fn is_game(site: usize) -> bool {
    site != 0 && GAME.load(Ordering::Relaxed) == site
}

/// From the title's `Perspective`, on whatever thread calls it: the field
/// of view (degrees) it is to set for the caller at `site` (the return
/// address), given the one asked for.
pub fn asked(site: usize, fov: f32) -> f32 {
    let given = match target() {
        Some(t) if site != 0 && GAME.load(Ordering::Relaxed) == site && fov > 1.0 && fov < t => t,
        _ => fov,
    };
    if let Some(k) = slot(site) {
        GIVEN[k].store(given.to_bits(), Ordering::Relaxed);
        CALLED[k].store(FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    given
}

/// Once a frame, with the frame's camera's vertical field of view: which
/// caller gave it.
///
/// A caller whose field of view has been the camera's for [`LEARNT`]
/// frames in a row becomes the game camera's. Others may give the same
/// (a reflection drawn at the camera's view), so the pick is checked once
/// it is widened: if the camera does not follow, it was another's, and the
/// next is tried. The title's cameras (on foot, in a vehicle) may each set
/// it from another place: when the one learnt has not matched for
/// [`LEARNT`] frames, the one that matches now takes over (not at once: the
/// frames drawn just after a caller is widened were set up before, and a
/// cut scene's camera starts a little before the screen shows). Only
/// callers called in the last few frames count.
///
/// Only learnt while widening (`immersive` shown, the camera on the
/// player): a cut scene's camera, on the screen, would otherwise be learnt
/// in the game camera's place and play come back unwidened. When widening
/// starts again, what was rejected is tried anew.
pub(super) fn seen(fov: f32) {
    if !fov.is_finite() || fov <= 0.0 {
        return;
    }
    let Some(t) = target() else {
        WIDENING.store(false, Ordering::Relaxed);
        return;
    };
    if !WIDENING.swap(true, Ordering::Relaxed) {
        // Nothing to judge while none is learnt (nothing was widened).
        let learnt = GAME.load(Ordering::Relaxed) != 0;
        SETTLING.store(if learnt { SETTLE } else { 0 }, Ordering::Relaxed);
        WRONG.store(0, Ordering::Relaxed);
        for k in 0..SITES {
            REJECTED[k].store(false, Ordering::Relaxed);
            RUN[k].store(0, Ordering::Relaxed);
        }
    }
    let frame = FRAME.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if SETTLING.load(Ordering::Relaxed) > 0 {
        SETTLING.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let close = |given: f32| (given - fov).abs() <= 1e-3 * fov.max(1.0);
    let mut best: Option<(usize, u32)> = None;
    let game = GAME.load(Ordering::Relaxed);
    let need = if game == 0 { FIRST } else { LEARNT };
    let mut game_slot = None;
    for k in 0..SITES {
        let site = SITE[k].load(Ordering::Relaxed);
        if site == 0 || REJECTED[k].load(Ordering::Relaxed) {
            continue;
        }
        if site == game {
            game_slot = Some(k);
        }
        let called = frame.wrapping_sub(CALLED[k].load(Ordering::Relaxed)) <= STALE;
        let run = if called && close(f32::from_bits(GIVEN[k].load(Ordering::Relaxed))) {
            RUN[k].fetch_add(1, Ordering::Relaxed).saturating_add(1)
        } else {
            RUN[k].store(0, Ordering::Relaxed);
            0
        };
        if run >= need && best.is_none_or(|(_, r)| run > r) {
            best = Some((k, run));
        }
    }
    if let Some(k) = game_slot {
        // Widened, and the camera did not follow: not the game camera's.
        if (f32::from_bits(GIVEN[k].load(Ordering::Relaxed)) - t).abs() <= 1e-3 * t {
            if close(t) {
                WRONG.store(0, Ordering::Relaxed);
                FOLLOWED.store(true, Ordering::Relaxed);
                // The camera follows: a caller rejected before may be the
                // game camera's in another of its cameras, so it can be
                // learnt again.
                for r in &REJECTED {
                    r.store(false, Ordering::Relaxed);
                }
            } else if WRONG.fetch_add(1, Ordering::Relaxed) + 1
                >= if FOLLOWED.load(Ordering::Relaxed) { LEARNT } else { 10 }
            {
                REJECTED[k].store(true, Ordering::Relaxed);
                RUN[k].store(0, Ordering::Relaxed);
                WRONG.store(0, Ordering::Relaxed);
                GAME.store(0, Ordering::Relaxed);
                tell(game, fov, "not the game camera's (it did not follow)");
                return;
            }
        }
        if RUN[k].load(Ordering::Relaxed) > 0 {
            MISSED.store(0, Ordering::Relaxed);
            return;
        }
        if MISSED.fetch_add(1, Ordering::Relaxed) + 1 < LEARNT {
            return;
        }
    }
    if let Some((k, _)) = best {
        let site = SITE[k].load(Ordering::Relaxed);
        if site != game {
            WRONG.store(0, Ordering::Relaxed);
            MISSED.store(0, Ordering::Relaxed);
            FOLLOWED.store(false, Ordering::Relaxed);
            GAME.store(site, Ordering::Relaxed);
            tell(site, fov, "the game camera's");
        }
        return;
    }
    if game == 0 && UNMATCHED.fetch_add(1, Ordering::Relaxed) == 1800 {
        let base = BASE.load(Ordering::Relaxed);
        let sites: Vec<String> = (0..SITES)
            .filter_map(|k| {
                let site = SITE[k].load(Ordering::Relaxed);
                (site != 0).then(|| {
                    format!(
                        "title+{:#x}={:.2}",
                        site.wrapping_sub(base),
                        f32::from_bits(GIVEN[k].load(Ordering::Relaxed))
                    )
                })
            })
            .collect();
        println!(
            "vr             game camera's field of view: not found (camera {fov:.2} degrees; callers {}): it stays the game's own",
            sites.join(" ")
        );
    }
}

/// Says (the first few times on the console) what was learnt of a caller.
fn tell(site: usize, fov: f32, what: &str) {
    static TOLD: AtomicU32 = AtomicU32::new(0);
    let at = site.wrapping_sub(BASE.load(Ordering::Relaxed));
    if TOLD.fetch_add(1, Ordering::Relaxed) < 6 {
        println!(
            "vr             field of view set at title+{at:#x}: {what} (camera {fov:.1} degrees)"
        );
    }
    tracing::info!(
        site = format_args!("title+{at:#x}"),
        fov,
        what,
        "VR: Perspective caller"
    );
}

/// The headset's eyes' vertical fields of view, as located (radians, up
/// positive and down negative).
pub(super) fn headset(views: &[(f32, f32)]) {
    let widest = views
        .iter()
        .map(|&(up, down)| (up - down).to_degrees())
        .fold(0.0f32, f32::max);
    if widest.is_finite() && widest > 1.0 {
        HEADSET.store(widest.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_reads_as_asked() {
        assert_eq!(parse(None), Wanted::Headset);
        assert_eq!(parse(Some("auto")), Wanted::Headset);
        assert_eq!(parse(Some("game")), Wanted::Game);
        assert_eq!(parse(Some("0")), Wanted::Game);
        assert_eq!(parse(Some("90")), Wanted::Degrees(90.0));
        assert_eq!(parse(Some("500")), Wanted::Degrees(140.0));
    }
}
