//! VR output (`LARP_VR=1`) through OpenXR, in one of two modes
//! (`LARP_VR_MODE`):
//!
//! - `screen` (the default): the finished picture, interface and all, on a
//!   big screen in the room (a curved cylinder where the runtime has
//!   `XR_KHR_composition_layer_cylinder`, else a flat quad), placed in
//!   front of where the head looked when the session started and again
//!   with F11 or when the runtime recentres (`LARP_VR_FOLLOW=1`: fixed to
//!   the head). With depth (below) each eye sees its own picture, so the
//!   scene stands in depth behind and in front of the screen, as a 3D film.
//!
//! Ctrl+F11 switches between the two while the game runs.
//!
//! - `immersive`: the two eyes' pictures fill the headset as a projection
//!   layer at the title's own field of view and at true scale (the eyes an
//!   eye-distance apart in the world), and the title's camera follows the
//!   head: its turns are handed to the title's look cameras
//!   ([`take_head_look`], from `larp-hle` `mousehook`), and each picture is
//!   shown where the head looked when its frame was drawn, so the
//!   compositor holds it still in the room while the next one comes.
//!
//! The two eyes come from the title's one picture and its depth buffer
//! ([`gpu`], depth-image-based rendering): the title draws one view, so
//! what is hidden behind a near object in it is missing for the other eye
//! (filled from the background beside it), but every point stands at its
//! true distance. Depth is there when an upscaler answers the title's
//! FidelityFX dispatch (DLSS, FSR, DittoSR, at any quality): its depth
//! buffer is copied there ([`dispatched`]) and paired with the frame's
//! present as frame generation pairs it (by title list, at submission:
//! [`submitted`]). Without depth both modes show the flat screen. The
//! title's interface is told apart from the scene by comparing the picture
//! with the colour without the interface (`crate::hudless`, or the title's
//! first plane where it presents its interface as a second): in `screen`
//! it stays in the screen's plane; in `immersive` it is cut out onto a
//! panel of its own floating in front of the eyes ([`hud`], `LARP_VR_HUD`),
//! the scene drawn without it, or (`LARP_VR_HUD=world`) kept in the scene
//! at `LARP_VR_HUD_DISTANCE`.
//!
//! The order of things:
//! - before the host device is made ([`adapter`]), the OpenXR loader
//!   (`openxr_loader.dll`, beside `larp.exe` or on the search path) is
//!   opened, an instance with `XR_KHR_D3D12_enable` made and the headset's
//!   system found; the device is then made on the adapter the runtime
//!   names. Any failure here leaves VR off and the window as it was.
//! - once the device and its graphics queue exist ([`device_made`]), a
//!   thread of ours (`larp-vr`) makes the session on that queue and runs
//!   OpenXR's frame loop at the headset's rate.
//! - at each present ([`record`]), while the session shows something, the
//!   composited back buffer, the colour without the interface and the
//!   frame's depth are copied into textures of ours, in the present's own
//!   list; once that list is submitted ([`published`]) they are the newest
//!   picture.
//! - the `larp-vr` thread draws each new picture into the session's
//!   swapchain (once a picture: the layers point at it until the next),
//!   and submits the layers at every headset frame.
//!
//! Everything goes to the same queue, so the copies and the draws that
//! read them are ordered by the queue; nothing waits on the other side.

pub mod aim;
pub mod fov;
mod gpu;
mod head;
mod hud;
mod models;
mod motion;
pub mod third_person;
pub mod pad;
pub mod pointer;
pub mod sixdof;
mod view;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use openxr as xr;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
};
use windows::core::Interface;

use crate::object::This;

/// Where `immersive`'s camera-motion prediction asks whether the player is
/// in a vehicle (it is off there).
pub fn predict_riding_from(riding: fn() -> bool) {
    motion::riding_from(riding);
}

/// Where `immersive` asks whether the title's camera is on the player
/// (its gameplay camera, in play): the screen shows while it is not (cut
/// scenes, scripted cameras, loading), as for menus. From `larp-hle`
/// (`vehicle`), which reads the title's camera directors; without it, the
/// title's asks for the look tell instead.
pub fn camera_on_player_from(on: fn() -> bool) {
    let _ = CAMERA_ON_PLAYER.set(on);
}
static CAMERA_ON_PLAYER: OnceLock<fn() -> bool> = OnceLock::new();

/// Where `immersive` asks for the player's seat while in a vehicle: its
/// right, ahead and up in the title's world (Z up). The head turns with
/// the seat: the game camera's pitch and lean are taken against it, and
/// getting in, the camera is turned so that the vehicle's front is where
/// you face in the room. From `larp-hle` (`vehicle`).
pub fn seat_axes_from(axes: fn() -> Option<[[f32; 3]; 3]>) {
    let _ = SEAT_AXES.set(axes);
}
static SEAT_AXES: OnceLock<fn() -> Option<[[f32; 3]; 3]>> = OnceLock::new();

/// The seat's axes now, made unit, while in a vehicle.
fn seat_axes() -> Option<[[f32; 3]; 3]> {
    let axes = SEAT_AXES.get().and_then(|f| f()).filter(|_| motion::in_vehicle())?;
    let unit = |v: [f32; 3]| {
        let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (n.is_finite() && n > 1e-3).then(|| v.map(|c| c / n))
    };
    Some([unit(axes[0])?, unit(axes[1])?, unit(axes[2])?])
}

/// The game camera (`camera`: right, up and back) against the seat
/// (`seat`: right, ahead and up): its pitch (up) and lean (right side up),
/// radians.
fn in_seat(seat: &[[f32; 3]; 3], camera: &[[f32; 3]; 3]) -> (f32, f32) {
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let local = |v: [f32; 3]| [dot(v, seat[0]), dot(v, seat[1]), dot(v, seat[2])];
    let axes = camera.map(local);
    ((-axes[2][2]).clamp(-1.0, 1.0).asin(), head::lean(&axes))
}

/// Where `immersive` asks whether the title shows an interface over the
/// whole picture that its coverage may not tell (one that leaves much of
/// the scene showing through): all of the interface goes to its panel
/// then, as for menus. From `larp-hle` (`mousehook`).
pub fn whole_interface_from(on: fn() -> bool) {
    let _ = WHOLE_INTERFACE.set(on);
}
static WHOLE_INTERFACE: OnceLock<fn() -> bool> = OnceLock::new();

/// Whether VR output was asked for (`LARP_VR=1`).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_VR").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
    })
}

/// Whether a headset was found and VR output is on: decided before the
/// host device is made, and then fixed.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Whether the title's depth of field is taken out (`crate::dof`): whenever
/// VR is asked for (`LARP_VR`, so before the headset's session and also
/// without one: the replacements are read at the start). In a headset its
/// blur does not follow the eye: nearby objects such as the hands blur while
/// you look straight at them.
pub(crate) fn depth_of_field_off() -> bool {
    enabled()
}

/// Whether the two eyes are made from depth: VR on and `LARP_VR_3D` not off.
pub fn stereo() -> bool {
    active() && settings().three_d
}

/// Whether the title's interface alone is wanted, copied at its composite
/// (`crate::hudless`): `immersive`, with the interface on its panel.
pub(crate) fn interface_wanted() -> bool {
    stereo() && IMMERSIVE.load(Ordering::Acquire) && settings().hud == hud::Shown::Panel
}

/// Whether the head may turn the title's camera: asked for (`LARP_VR=1`,
/// `LARP_VR_HEAD_LOOK` not off), before anything is known of the headset.
/// For the look hook's install, in either mode, since Ctrl+F11 switches to
/// `immersive` at any time; [`take_head_look`] gives nothing in `screen`.
pub fn head_look_asked() -> bool {
    enabled() && settings().head_look
}

/// For the title's look function, as it fills look camera `block`: the
/// head's turn since its last call, `(heading, pitch)` in radians (Z up:
/// counter-clockwise seen from above, and up). `None` while the head does
/// not turn the camera (VR off, another mode, no headset frames yet), and
/// in third person, where the camera is turned where it stands instead
/// ([`third_person`]): the turn is taken all the same, for the head it is turned to.
pub fn take_head_look(block: usize) -> Option<(f32, f32)> {
    if !active()
        || !head_look_asked()
        || !IMMERSIVE.load(Ordering::Acquire)
        || !SHOWING.load(Ordering::Acquire)
    {
        return None;
    }
    let turn = head::take_look(block);
    if third_person::in_place() {
        return None;
    }
    turn
}

/// Whether the head pitches the title's camera now (`immersive` shown,
/// head look on): the right stick's pitch is then left out of the title's
/// look (`larp-hle` `mousehook`). Not in third person, where the stick
/// still turns the camera round the player ([`third_person`]).
pub fn head_pitches() -> bool {
    head_look_asked() && immersive_shown() && !third_person::in_place()
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The mode now: `immersive` (else `screen`). From `LARP_VR_MODE`, switched
/// by Ctrl+F11.
static IMMERSIVE: AtomicBool = AtomicBool::new(false);
/// The session shows something: presents copy their picture for it.
static SHOWING: AtomicBool = AtomicBool::new(false);
/// `immersive`, with the title's camera off the player (cut scenes,
/// loading): the screen shows instead ([`OffPlayer`]).
static OFF_PLAYER: AtomicBool = AtomicBool::new(false);
/// Put the screen in front of the head again at the next headset frame.
static RECENTER: AtomicBool = AtomicBool::new(false);

/// Whether `immersive` is shown now: the session shows something and the
/// title's camera is on the player. The title's camera is changed for it
/// (field of view, the eyes in turn, the head's place) only then.
pub(crate) fn immersive_shown() -> bool {
    active()
        && IMMERSIVE.load(Ordering::Relaxed)
        && SHOWING.load(Ordering::Relaxed)
        && !OFF_PLAYER.load(Ordering::Relaxed)
}

/// Put the screen in front of where the head looks now (F11 in the
/// headset's window, or a call of the layer's).
pub fn recenter() {
    RECENTER.store(true, Ordering::Release);
}

/// F11: [`recenter`] after `LARP_VR_RECENTER_DELAY` seconds, beeping each
/// second and higher at the recentre, so there is time to sit back. Another
/// F11 while it counts is let be.
fn recenter_soon() {
    static COUNTING: AtomicBool = AtomicBool::new(false);
    let delay = settings().recenter_delay;
    if delay <= 0.0 {
        recenter();
        return;
    }
    if COUNTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("larp vr recentre".into())
        .spawn(move || {
            use windows_sys::Win32::System::Diagnostics::Debug::Beep;
            let whole = (delay.round() as u32).max(1);
            for left in (1..=whole).rev() {
                println!("vr             recentring in {left}");
                // SAFETY: plain call; it returns when the tone has played.
                unsafe { Beep(880, 120) };
                std::thread::sleep(Duration::from_millis(880));
            }
            recenter();
            // SAFETY: as above.
            unsafe { Beep(1320, 250) };
            println!("vr             recentred");
            COUNTING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        COUNTING.store(false, Ordering::Release);
        recenter();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Screen,
    Immersive,
}

/// How `immersive` makes the two eyes (`LARP_VR_STEREO`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stereo {
    /// The title draws them in turn (as `alternate`), and each eye shows
    /// the newest frame, whichever eye it was drawn for, made over for its
    /// place from its depth, over its own last frame, which shows what the
    /// newest does not (`hybrid`): every eye new at every frame, nothing
    /// guessed.
    Hybrid,
    /// The title draws them in turn: its camera moved to the left eye for
    /// one frame and to the right for the next, each eye showing its own
    /// (`alternate`).
    Alternate,
    /// Both from each frame and its depth (`depth`, the default).
    Depth,
    /// One picture for both eyes (`mono`): drawn once a headset frame from
    /// the middle of the head, over both eyes' fields of view, with no 3D.
    /// About half the drawing of `depth`, for slower cards. The screen is
    /// flat too.
    Mono,
    /// The title draws them in turn, the world held still for the right
    /// eye's frame so the two show the same moment, and both are shown
    /// together once the right's is there (`pairs`, experimental).
    Pairs,
}

impl Stereo {
    /// Whether the title draws the eyes in turn (its camera moved to each).
    pub(crate) fn in_turn(self) -> bool {
        matches!(self, Stereo::Hybrid | Stereo::Alternate | Stereo::Pairs)
    }
}

/// The settings: from the environment ([`base`]), then the settings file's
/// VR options ([`set_option`]).
#[derive(Clone, Copy, Debug)]
struct Settings {
    mode: Mode,
    /// The controllers as the title's gamepad (`LARP_VR_CONTROLLERS`,
    /// default on; `pad::wanted`).
    controllers: bool,
    /// From the eyes, in metres (`LARP_VR_DISTANCE`, 0.5 to 50, default 3).
    distance: f32,
    /// The screen's width, in metres (`LARP_VR_SCREEN_WIDTH`, 0.25 to 100,
    /// default 4): at the defaults it fills about 67 degrees of view.
    width: f32,
    /// Curved where the runtime can (`LARP_VR_CURVED`, default on).
    curved: bool,
    /// Fixed to the head rather than the room (`LARP_VR_FOLLOW`, default off).
    follow: bool,
    /// Up (+) or down (-) from eye height, in metres (`LARP_VR_HEIGHT`,
    /// -5 to 5, default 0).
    height: f32,
    /// The eyes from depth (`LARP_VR_3D`, default on).
    three_d: bool,
    /// `screen`: how far apart the eyes' pictures are at the far end, as a
    /// share of the default 3% of the width (`LARP_VR_3D_STRENGTH`, 0 to 3,
    /// default 1).
    strength: f32,
    /// `screen`: the title's distance, in its metres, that lands in the
    /// screen's plane (`LARP_VR_CONVERGENCE`, 0.5 to 100, default 5:
    /// about where the third-person camera holds the player).
    convergence: f32,
    /// `immersive`: the depth, times true scale (`LARP_VR_DEPTH`, 0.1 to 4,
    /// default 1); more makes the world look smaller and nearer.
    depth: f32,
    /// `immersive`: where the interface stands, in metres
    /// (`LARP_VR_HUD_DISTANCE`, 0.5 to 50, default 1.5).
    hud_distance: f32,
    /// `immersive`: the interface on a panel of its own (`LARP_VR_HUD`:
    /// `panel`, the default) or in the scene (`world`).
    hud: hud::Shown,
    /// The panel's width, in metres (`LARP_VR_HUD_WIDTH`, 0.2 to 20,
    /// default 1.3: about 47 degrees across at 1.5 m), up (+) or down (-)
    /// from eye level (`LARP_VR_HUD_HEIGHT`, -2 to 2, default -0.1), and how
    /// it follows the head (`LARP_VR_HUD_FOLLOW`).
    hud_width: f32,
    hud_height: f32,
    hud_follow: hud::Follow,
    /// `immersive`: the head turns the title's camera (`LARP_VR_HEAD_LOOK`,
    /// default on).
    head_look: bool,
    /// `immersive`, experimental: the hands on the controllers, the gun in
    /// the right, its shots along it (`LARP_VR_HANDS`, default off).
    hands: bool,
    /// `immersive`: the head's place moves the title's camera, from where it
    /// was at the last recentre, by at most this far, in metres
    /// (`LARP_VR_6DOF_LIMIT`, 0.05 to 2, default 1).
    six_dof_limit: f32,
    /// `immersive`: each eye's drawing, times the runtime's recommended size
    /// (`LARP_VR_EYE_SCALE`, 0.3 to 1.5, default 0.7: the picture rarely
    /// has more detail than that, and it costs the game's frame rate).
    eye_scale: f32,
    /// Seconds from F11 to the recentre, with a beep each second
    /// (`LARP_VR_RECENTER_DELAY`, 0 to 10, default 3).
    recenter_delay: f32,
    /// `immersive`: how the eyes are made (`LARP_VR_STEREO`).
    stereo: Stereo,
    /// `immersive`: where the eyes look outside the title's picture, what
    /// was seen there last, this bright (`LARP_VR_FILL`, default on;
    /// `LARP_VR_FILL_DIM`, 0 to 1, default 0.6).
    fill: bool,
    fill_dim: f32,
    /// `immersive`: the title's own vertical field of view widened to the
    /// headset's (`LARP_VR_FOV`: `auto`, the default; `game`; or degrees,
    /// 40 to 140).
    fov: fov::Wanted,
    /// `immersive`: between the title's frames, the eyes drawn from where
    /// its camera will be by then (`LARP_VR_PREDICT`: its place and heading,
    /// the default; `move`: its place only; `0`), at most this far ahead,
    /// in seconds (`LARP_VR_PREDICT_MAX`, 0 to 0.25, default 0.1).
    predict: motion::Predict,
    predict_max: f32,
}

/// One of the VR options of the settings file and the menu over the game
/// (`larp_hle::settings`), for [`set_option`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tunable {
    /// 0 immersive, 1 screen.
    Mode,
    /// 0 depth, 1 hybrid, 2 alternate, 3 pairs, 4 mono.
    Stereo,
    Depth,
    EyeScale,
    /// 0 the headset's, 1 the game's own.
    Fov,
    /// 0 off, 1 on, 2 movement only.
    Predict,
    Fill,
    RecenterDelay,
    /// 0 the panel, 1 the world.
    Hud,
    /// 0 the room, 1 lazy, 2 the head.
    HudFollow,
    HudDistance,
    Controllers,
    Hands,
    Distance,
    ScreenWidth,
    Curved,
    Follow,
}

/// The settings now: [`base`] with the file's VR options on it.
static CHOSEN: Mutex<Option<Settings>> = Mutex::new(None);

fn chosen() -> std::sync::MutexGuard<'static, Option<Settings>> {
    CHOSEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The settings now. Those set up as VR starts (the mode, the controllers,
/// the hands) are changed before that only (`larp_hle::settings` gives them
/// at its load alone); the others take effect at the next headset frame.
fn settings() -> Settings {
    let mut settings = *chosen().get_or_insert_with(|| *base());
    settle(&mut settings);
    settings
}

/// Sets VR option `option` to `value` (the number of its choice, as
/// [`Tunable`] says), or `None` back to its value from the environment.
pub fn set_option(option: Tunable, value: Option<f64>) {
    let base = *base();
    let mut guard = chosen();
    let s = guard.get_or_insert(base);
    let was = *s;
    let switch = |v: f64| v >= 0.5;
    let index = |v: f64| v.round() as i64;
    match (option, value) {
        (Tunable::Mode, None) => s.mode = base.mode,
        (Tunable::Mode, Some(v)) => s.mode = if index(v) == 1 { Mode::Screen } else { Mode::Immersive },
        (Tunable::Stereo, None) => s.stereo = base.stereo,
        (Tunable::Stereo, Some(v)) => {
            s.stereo = match index(v) {
                1 => Stereo::Hybrid,
                2 => Stereo::Alternate,
                3 => Stereo::Pairs,
                4 => Stereo::Mono,
                _ => Stereo::Depth,
            }
        }
        (Tunable::Depth, v) => s.depth = v.map_or(base.depth, |v| (v as f32).clamp(0.1, 4.0)),
        (Tunable::EyeScale, v) => s.eye_scale = v.map_or(base.eye_scale, |v| (v as f32).clamp(0.3, 1.5)),
        (Tunable::Fov, None) => s.fov = base.fov,
        (Tunable::Fov, Some(v)) => s.fov = if index(v) == 1 { fov::Wanted::Game } else { fov::Wanted::Headset },
        (Tunable::Predict, v) => {
            s.predict = match v.map(index) {
                None => base.predict,
                Some(1) => motion::Predict::All,
                Some(2) => motion::Predict::Move,
                Some(_) => motion::Predict::Off,
            }
        }
        (Tunable::Fill, v) => s.fill = v.map_or(base.fill, switch),
        (Tunable::RecenterDelay, v) => {
            s.recenter_delay = v.map_or(base.recenter_delay, |v| (v as f32).clamp(0.0, 10.0))
        }
        (Tunable::Hud, None) => s.hud = base.hud,
        (Tunable::Hud, Some(v)) => s.hud = if index(v) == 1 { hud::Shown::World } else { hud::Shown::Panel },
        (Tunable::HudFollow, v) => {
            s.hud_follow = match v.map(index) {
                None => base.hud_follow,
                Some(1) => hud::Follow::Lazy,
                Some(2) => hud::Follow::Head,
                Some(_) => hud::Follow::Room,
            }
        }
        (Tunable::HudDistance, v) => {
            s.hud_distance = v.map_or(base.hud_distance, |v| (v as f32).clamp(0.5, 50.0))
        }
        (Tunable::Controllers, v) => s.controllers = v.map_or(base.controllers, switch),
        (Tunable::Hands, v) => s.hands = v.map_or(base.hands, switch),
        (Tunable::Distance, v) => s.distance = v.map_or(base.distance, |v| (v as f32).clamp(0.5, 50.0)),
        (Tunable::ScreenWidth, v) => s.width = v.map_or(base.width, |v| (v as f32).clamp(0.25, 100.0)),
        (Tunable::Curved, v) => s.curved = v.map_or(base.curved, switch),
        (Tunable::Follow, v) => s.follow = v.map_or(base.follow, switch),
    }
    if enabled() && format!("{was:?}") != format!("{s:?}") {
        tracing::info!(?option, ?value, "VR: setting changed");
    }
}

/// What one setting asks of another, as they are read: the file's own
/// choices are kept, so they come back when the other changes again.
fn settle(settings: &mut Settings) {
    if settings.stereo == Stereo::Pairs {
        // The held frames would read as the camera stopping and going.
        settings.predict = motion::Predict::Off;
    }
}

/// The settings from the environment, the built-in values without it.
fn base() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let number = |name: &str, default: f32, low: f32, high: f32| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .map_or(default, |v| v.clamp(low, high))
        };
        let switch = |name: &str, default: bool| match std::env::var(name) {
            Ok(v) => matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            ),
            Err(_) => default,
        };
        let mode = match std::env::var("LARP_VR_MODE")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Ok("screen") => Mode::Screen,
            _ => Mode::Immersive,
        };
        let settings = Settings {
            mode,
            controllers: !matches!(
                std::env::var("LARP_VR_CONTROLLERS")
                    .map(|v| v.trim().to_ascii_lowercase())
                    .as_deref(),
                Ok("0" | "off" | "false" | "no")
            ),
            distance: number("LARP_VR_DISTANCE", 3.0, 0.5, 50.0),
            width: number("LARP_VR_SCREEN_WIDTH", 4.0, 0.25, 100.0),
            curved: switch("LARP_VR_CURVED", true),
            follow: switch("LARP_VR_FOLLOW", false),
            height: number("LARP_VR_HEIGHT", 0.0, -5.0, 5.0),
            three_d: switch("LARP_VR_3D", true),
            strength: number("LARP_VR_3D_STRENGTH", 1.0, 0.0, 3.0),
            convergence: number("LARP_VR_CONVERGENCE", 5.0, 0.5, 100.0),
            depth: number("LARP_VR_DEPTH", 1.0, 0.1, 4.0),
            hud_distance: number("LARP_VR_HUD_DISTANCE", 1.5, 0.5, 50.0),
            hud: hud::parse_shown(std::env::var("LARP_VR_HUD").ok().as_deref()),
            hud_width: number("LARP_VR_HUD_WIDTH", 1.3, 0.2, 20.0),
            hud_height: number("LARP_VR_HUD_HEIGHT", -0.1, -2.0, 2.0),
            hud_follow: hud::parse_follow(std::env::var("LARP_VR_HUD_FOLLOW").ok().as_deref()),
            head_look: switch("LARP_VR_HEAD_LOOK", true),
            hands: aim::parse(std::env::var("LARP_VR_HANDS").ok().as_deref()),
            six_dof_limit: number("LARP_VR_6DOF_LIMIT", 1.0, 0.05, 2.0),
            eye_scale: number("LARP_VR_EYE_SCALE", 0.7, 0.3, 1.5),
            recenter_delay: number("LARP_VR_RECENTER_DELAY", 3.0, 0.0, 10.0),
            stereo: match std::env::var("LARP_VR_STEREO")
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref()
            {
                Ok("hybrid") => Stereo::Hybrid,
                Ok("alternate") => Stereo::Alternate,
                Ok("pairs" | "pair") => Stereo::Pairs,
                Ok("mono") => Stereo::Mono,
                _ => Stereo::Depth,
            },
            fill: switch("LARP_VR_FILL", true),
            fill_dim: number("LARP_VR_FILL_DIM", 0.6, 0.0, 1.0),
            fov: fov::parse(std::env::var("LARP_VR_FOV").ok().as_deref()),
            predict: motion::parse(std::env::var("LARP_VR_PREDICT").ok().as_deref()),
            predict_max: number("LARP_VR_PREDICT_MAX", 0.1, 0.0, 0.25),
        };
        if enabled() {
            tracing::info!(
                mode = ?settings.mode,
                controllers = settings.controllers,
                three_d = settings.three_d,
                distance = settings.distance,
                width = settings.width,
                curved = settings.curved,
                follow = settings.follow,
                height = settings.height,
                strength = settings.strength,
                convergence = settings.convergence,
                depth = settings.depth,
                hud_distance = settings.hud_distance,
                hud = ?settings.hud,
                hud_width = settings.hud_width,
                hud_height = settings.hud_height,
                hud_follow = ?settings.hud_follow,

                head_look = settings.head_look,
                hands = settings.hands,
                six_dof_limit = settings.six_dof_limit,
                eye_scale = settings.eye_scale,
                recenter_delay = settings.recenter_delay,
                stereo = ?settings.stereo,
                fill = settings.fill,
                fill_dim = settings.fill_dim,
                fov = ?settings.fov,
                predict = ?settings.predict,
                predict_max = settings.predict_max,
                "VR: settings"
            );
        }
        settings
    })
}

/// What [`adapter`] found, for [`device_made`].
struct Prepared {
    instance: xr::Instance,
    system: xr::SystemId,
    cylinder: bool,
    max_size: (u32, u32),
    /// The Steam Frame controllers' extension is on.
    frame: bool,
}

static PREPARED: Mutex<Option<Prepared>> = Mutex::new(None);

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before the host device is made: with `LARP_VR=1`, the adapter the
/// headset's runtime renders on, which the device must be made on. `None`
/// with VR off, or if no runtime or headset was found (said once, and VR
/// stays off).
pub(crate) fn adapter() -> Option<IDXGIAdapter1> {
    if !enabled() {
        return None;
    }
    let (prepared, luid) = match prepare() {
        Ok(found) => found,
        Err(why) => {
            tracing::warn!("VR: off ({why}); the game shows in its window only");
            println!("vr             off: {why}");
            return None;
        }
    };
    // SAFETY: plain factory creation and a lookup by LUID.
    let adapter = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(luid))
    };
    match adapter {
        Ok(adapter) => {
            ACTIVE.store(true, Ordering::Release);
            *held(&PREPARED) = Some(prepared);
            Some(adapter)
        }
        Err(e) => {
            tracing::warn!(error = %e, "VR: off (the headset's adapter was not found)");
            println!("vr             off: the headset's graphics adapter was not found");
            None
        }
    }
}

fn prepare() -> Result<(Prepared, LUID), String> {
    // SAFETY: the loader is the Khronos one (or a runtime's), which keeps
    // to the specification.
    let entry = unsafe { xr::Entry::load(&()) }
        .map_err(|e| format!("no OpenXR loader: put openxr_loader.dll beside larp.exe ({e})"))?;
    let available = entry
        .enumerate_extensions()
        .map_err(|e| format!("OpenXR extensions not listed: {e}"))?;
    if !available.khr_d3d12_enable {
        return Err("the OpenXR runtime has no Direct3D 12 support (XR_KHR_D3D12_enable)".into());
    }
    let mut wanted = xr::ExtensionSet::default();
    wanted.khr_d3d12_enable = true;
    wanted.khr_composition_layer_cylinder = available.khr_composition_layer_cylinder;
    // The Steam Frame controllers as themselves, where the runtime has them.
    let frame = pad::frame_extension(&available).filter(|_| pad::wanted());
    if let Some(name) = &frame {
        wanted.other.push(name.clone());
    }
    let instance = entry
        .create_instance(
            &xr::ApplicationInfo {
                application_name: "larp",
                application_version: 1,
                engine_name: "larp",
                engine_version: 1,
                api_version: xr::Version::new(1, 0, 0),
            },
            &wanted,
            &[],
            &(),
        )
        .map_err(|e| format!("no OpenXR instance: {e}"))?;
    if let Ok(properties) = instance.properties() {
        tracing::info!(
            runtime = %properties.runtime_name,
            version = %format_args!(
                "{}.{}.{}",
                properties.runtime_version.major(),
                properties.runtime_version.minor(),
                properties.runtime_version.patch()
            ),
            "VR: OpenXR runtime"
        );
    }
    let system = instance
        .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
        .map_err(|e| format!("no headset found (is it on and is its runtime running?): {e}"))?;
    let max_size = match instance.system_properties(system) {
        Ok(p) => {
            tracing::info!(
                headset = %p.system_name,
                max_width = p.graphics_properties.max_swapchain_image_width,
                max_height = p.graphics_properties.max_swapchain_image_height,
                "VR: headset found"
            );
            println!("vr             headset: {}", p.system_name);
            (
                p.graphics_properties.max_swapchain_image_width,
                p.graphics_properties.max_swapchain_image_height,
            )
        }
        Err(_) => (4096, 4096),
    };
    // Asked before a session can be made, as the extension requires.
    let requirements = instance
        .graphics_requirements::<xr::D3D12>(system)
        .map_err(|e| format!("no Direct3D 12 requirements from the runtime: {e}"))?;
    if requirements.min_feature_level > D3D_FEATURE_LEVEL_12_0_VALUE {
        tracing::warn!(
            needed = requirements.min_feature_level,
            "VR: the runtime asks for a higher feature level than the layer's device has"
        );
    }
    let luid = LUID {
        LowPart: requirements.adapter_luid.LowPart,
        HighPart: requirements.adapter_luid.HighPart,
    };
    Ok((
        Prepared {
            instance,
            system,
            cylinder: available.khr_composition_layer_cylinder,
            max_size,
            frame: frame.is_some(),
        },
        luid,
    ))
}

/// `D3D_FEATURE_LEVEL_12_0`.
const D3D_FEATURE_LEVEL_12_0_VALUE: i32 = 0xc000;

/// D3D12 objects, free-threaded, to move between threads.
struct Sent<T>(T);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl<T> Send for Sent<T> {}

/// Once the host device and its graphics queue exist: makes the session
/// and starts the `larp-vr` thread, if [`adapter`] found a headset.
pub(crate) fn device_made(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    let Some(prepared) = held(&PREPARED).take() else {
        return;
    };
    let objects = Sent((device.clone(), queue.clone()));
    let started = std::thread::Builder::new()
        .name("larp-vr".into())
        .spawn(move || {
            let Sent((device, queue)) = objects;
            match run(prepared, &device, &queue) {
                Ok(()) => {
                    tracing::info!("VR: the session ended; the game shows in its window only")
                }
                Err(why) => {
                    tracing::warn!("VR: stopped ({why}); the game shows in its window only")
                }
            }
            SHOWING.store(false, Ordering::Release);
        });
    if let Err(e) = started {
        tracing::warn!(error = %e, "VR: no thread for the headset");
    }
}

// ---------------------------------------------------------------------------
// The title's side: depth at the upscaler dispatch, copies at the present.

/// What a frame's dispatch tells of its depth and camera.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    /// The part of the depth texture drawn into (render pixels).
    render: [u32; 2],
    /// The camera's near and far plane (the far one may be endless), and
    /// whether its depth is inverted (near at 1).
    near: f32,
    far: f32,
    inverted: bool,
    /// Vertical field of view, radians.
    fov: f32,
    /// The head at the title's last ask for the look before the dispatch
    /// (else at the dispatch), and whether it turned the title's camera.
    head: Option<head::Head>,
    head_live: bool,
    /// The title camera's pitch (radians, up), and its right, up and back
    /// in the title's world, if its camera is read on this build.
    title_pitch: Option<f32>,
    axes: Option<[[f32; 3]; 3]>,
    /// In a vehicle: the camera's pitch and lean against the seat
    /// ([`in_seat`]).
    seated: Option<(f32, f32)>,
    /// The room offset the title's camera was moved by for this frame
    /// (`sixdof`), already in its picture, and the eye it was drawn for
    /// when the title draws them in turn.
    applied: [f32; 3],
    eye: Option<usize>,
    /// The title's camera as it moved it, for the motion between frames
    /// (`motion`), if read.
    motion: Option<motion::Sample>,
}

/// A copy of a frame's depth, of the title's depth texture's size, in a
/// format shaders can read it in (`view_format`); in the common state
/// between lists.
struct DepthCopy {
    texture: ID3D12Resource,
    /// The title texture's width, height and format, which it was made for.
    made_for: (u64, u32, i32),
    view_format: DXGI_FORMAT,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for DepthCopy {}
// SAFETY: as above; nothing in it changes after it is made.
unsafe impl Sync for DepthCopy {}

/// A frame's dispatch, until its present.
struct Dispatch {
    depth: Arc<DepthCopy>,
    frame: Frame,
}

static DEPTH_POOL: Mutex<Vec<Arc<DepthCopy>>> = Mutex::new(Vec::new());
static PENDING: Mutex<Vec<(usize, Dispatch)>> = Mutex::new(Vec::new());
static SUBMITTED: Mutex<Option<Dispatch>> = Mutex::new(None);

/// The depth formats the layer can read, as `(typeless, read as)`.
fn depth_formats(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, DXGI_FORMAT)> {
    Some(match format.0 {
        39..=41 => (DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_FLOAT),
        44..=46 => (
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        ),
        19..=21 => (
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        ),
        53 | 55 | 56 => (DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UNORM),
        _ => return None,
    })
}

/// The colour formats a picture is copied in, as `(typeless, read as)`.
fn colour_formats(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, DXGI_FORMAT)> {
    let read = crate::host::swap_format(format)?;
    let typeless = match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_TYPELESS,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_TYPELESS,
        23..=25 => DXGI_FORMAT_R10G10B10A2_TYPELESS,
        9..=14 => DXGI_FORMAT_R16G16B16A16_TYPELESS,
        _ => return None,
    };
    Some((typeless, read))
}

fn said_once(flag: &AtomicBool, what: impl FnOnce()) {
    if !flag.swap(true, Ordering::Relaxed) {
        what();
    }
}

/// A copy for the title's depth texture `depth`: one of the pool no
/// dispatch or list still holds, else a new one.
fn depth_copy(depth: &ID3D12Resource) -> Option<Arc<DepthCopy>> {
    // SAFETY: a live texture.
    let desc = unsafe { depth.GetDesc() };
    let made_for = (desc.Width, desc.Height, desc.Format.0);
    let Some((typeless, view_format)) = depth_formats(desc.Format) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        said_once(&SAID, || {
            tracing::warn!(
                format = desc.Format.0,
                "VR: the title's depth is in a format not read here; no 3D (said once)"
            )
        });
        return None;
    };
    let mut pool = held(&DEPTH_POOL);
    pool.retain(|c| c.made_for == made_for);
    if let Some(free) = pool.iter().find(|c| Arc::strong_count(c) == 1) {
        return Some(free.clone());
    }
    if pool.len() >= 6 {
        return None;
    }
    let mut ours = desc;
    ours.Format = typeless;
    ours.Alignment = 0;
    ours.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let texture = crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COMMON)?;
    let made = Arc::new(DepthCopy {
        texture,
        made_for,
        view_format,
    });
    pool.push(made.clone());
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: with VR's 3D on and the session showing, the frame's depth
/// is copied where the dispatch stands, and its camera and the head noted.
pub(crate) fn dispatched(
    list: &crate::host::HostList,
    title_list: This,
    d: &crate::dlssfg::Dispatched,
) {
    if !stereo() || !SHOWING.load(Ordering::Acquire) {
        return;
    }
    let Some(depth) = crate::resource::host_resource(d.depth) else {
        return;
    };
    let Some(copy) = depth_copy(depth) else {
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    // SAFETY: an open host list; the title's depth in the layout it hands
    // it to its upscaler in, which a copy may read (as frame generation's
    // copy does); ours in the common state.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            &copy.texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        list.list.CopyResource(&copy.texture, depth);
        list.list.ResourceBarrier(&[transition(
            &copy.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    list.hold(Box::new(copy.clone()));
    let camera = crate::dlssfg::title_camera();
    if let Some(camera) = &camera {
        head::title_camera(&camera.matrix);
        fov::seen(camera.fov_degrees);
    }
    let (a, b) = (d.planes[0], d.planes[1]);
    let (mut near, mut far) = (a.min(b), a.max(b));
    if !(near.is_finite() && near > 0.0) {
        near = camera.map_or(0.1, |c| c.near).max(0.01);
    }
    if !far.is_finite() || far <= near {
        far = f32::INFINITY;
    }
    let fov = if d.fov.is_finite() && d.fov > 0.05 && d.fov < 3.0 {
        d.fov
    } else {
        camera.map_or(50f32.to_radians(), |c| c.fov_degrees.to_radians())
    };
    let (applied, eye) = camera.map_or(([0.0; 3], None), |c| {
        sixdof::applied([c.matrix[3][0], c.matrix[3][1], c.matrix[3][2]])
    });
    // The head this frame's camera was turned to, found by its camera's
    // place (`sixdof::turned_to`); else the head at the title's last ask.
    let frame_head = camera
        .and_then(|c| {
            sixdof::turned_to(
                [c.matrix[3][0], c.matrix[3][1], c.matrix[3][2]],
                axes(&c.matrix).and_then(|a| motion::heading(&a)),
            )
        })
        .flatten()
        .or_else(head::given)
        .or_else(head::latest);
    let head_live = head::live();
    let frame_axes = camera.and_then(|c| axes(&c.matrix));
    let seat = seat_axes();
    let seated = seat.zip(frame_axes).map(|(s, c)| in_seat(&s, &c));
    head::set_pitch_in_seat(seated.map(|(pitch, _)| pitch));
    if settings().head_look && head_live && immersive_shown() {
        seat_faced(seat.as_ref(), frame_axes.as_ref(), frame_head);
    }
    let riding = settings().predict != motion::Predict::Off && motion::riding();
    let motion = camera
        .zip(frame_axes)
        .filter(|_| !riding)
        .and_then(|(c, axes)| {
            let heading = frame_head.map_or(0.0, |h| head::heading_pitch(h.pose.orientation).0);
            let turned_by_head =
                (settings().head_look && head_live && frame_head.is_some()).then_some(heading);
            let sample = motion::sample(
                std::time::Instant::now(),
                &c.matrix,
                &axes,
                applied,
                heading,
                turned_by_head,
                settings().depth,
            )?;
            motion::push(sample, d.reset);
            Some(sample)
        });
    let frame = Frame {
        render: d.render,
        near,
        far: if far.is_finite() { far } else { 1e9 },
        inverted: d.depth_inverted,
        fov,
        head: frame_head,
        head_live,
        // Against the horizon, as the head's is on foot; in a vehicle its
        // camera pitches with it (a plane climbing) and the head with the
        // seat: the camera's pitch is the head's it was turned to.
        title_pitch: camera.and(head::title_pitch()).filter(|_| !motion::in_vehicle()),
        axes: frame_axes,
        seated,
        applied,
        eye,
        motion,
    };
    // The list the submission will name (`crate::list::submitted_as`: with
    // calls written down, not the title's), as frame generation keys it.
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
    }
    pending.push((key, Dispatch { depth: copy, frame }));
}

/// Getting in a vehicle: once seated a moment, the game camera's heading
/// from the seat's (`axes`: this frame's camera) is made the head's from
/// the room's forward (`head`: the head it was turned to), by one turn
/// handed with the head's next ([`head::turn_once`]): the vehicle's front
/// is then ahead of where you sit, whichever way the camera was before.
fn seat_faced(seat: Option<&[[f32; 3]; 3]>, axes: Option<&[[f32; 3]; 3]>, head: Option<head::Head>) {
    /// How long seated before the turn: the getting-in is done by then.
    const SETTLED: Duration = Duration::from_millis(800);
    static SEATED: Mutex<(Option<std::time::Instant>, bool)> = Mutex::new((None, false));
    let mut seated = SEATED.lock().unwrap_or_else(|e| e.into_inner());
    let seat = seat.map(|s| s[1]).filter(|a| a[0].hypot(a[1]) > 1e-3).map(|a| a[1].atan2(a[0]));
    let Some(seat) = seat else {
        *seated = (None, false);
        return;
    };
    let since = *seated.0.get_or_insert_with(std::time::Instant::now);
    if seated.1 || since.elapsed() < SETTLED {
        return;
    }
    let (Some(axes), Some(head), Some(forward)) = (axes, head, head::forward_heading()) else {
        return;
    };
    let Some(camera) = motion::heading(axes) else {
        return;
    };
    seated.1 = true;
    let wrap = |a: f32| (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    let looking = wrap(camera - seat);
    let wanted = wrap(head::heading_pitch(head.pose.orientation).0 - forward);
    let turn = wrap(wanted - looking);
    head::turn_once(turn);
    tracing::info!(
        looking = looking.to_degrees(),
        wanted = wanted.to_degrees(),
        turn = turn.to_degrees(),
        "VR: seated: the camera turned so the vehicle's front is ahead"
    );
}

/// The camera matrix's right, up and back, made unit and square to each
/// other; `None` if they are not axes.
fn axes(matrix: &[[f32; 4]; 4]) -> Option<[[f32; 3]; 3]> {
    let unit = |v: [f32; 3]| {
        let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (n.is_finite() && n > 1e-3).then(|| v.map(|c| c / n))
    };
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let back = unit([matrix[2][0], matrix[2][1], matrix[2][2]])?;
    let up = unit([matrix[1][0], matrix[1][1], matrix[1][2]])?;
    let right = unit(cross(up, back))?;
    let up = cross(back, right);
    Some([right, up, back])
}

/// The title submits `lists` on the thread that presents: a dispatch in
/// one of them is the next present's.
pub(crate) fn submitted(lists: &[This]) {
    let mut pending = held(&PENDING);
    if pending.is_empty() {
        return;
    }
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, dispatch) = pending.remove(i);
            *held(&SUBMITTED) = Some(dispatch);
        }
    }
}

/// The newest picture, for the `larp-vr` thread: textures of ours in the
/// common state, which the presents' lists write.
#[derive(Clone)]
pub(crate) struct Picture {
    texture: ID3D12Resource,
    width: u32,
    height: u32,
    /// What the picture's texture is read as (a format a swap chain shows).
    format: DXGI_FORMAT,
    /// The colour without the interface, read as `format`, if known.
    bare: Option<ID3D12Resource>,
    /// The interface alone, as the title blends it over the colour without
    /// it (premultiplied), and what it is read as, if known.
    interface: Option<(ID3D12Resource, DXGI_FORMAT)>,
    depth: Option<DepthView>,
    frame: Option<Frame>,
    serial: u64,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Picture {}

#[derive(Clone)]
pub(crate) struct DepthView {
    texture: ID3D12Resource,
    view_format: DXGI_FORMAT,
}

/// The present thread's copies: textures, the size and format each was
/// made for, and the picture made at the last present, until it is
/// submitted.
#[derive(Default)]
struct Copies {
    /// One set of copies for each eye while the title draws them in turn
    /// (the second only then), so that each eye's last picture stays.
    slots: [Slot; 2],
    /// The slot of the last present.
    last: usize,
    /// Presents since the last frame's depth.
    without_depth: u32,
    staged: Option<Picture>,
}

#[derive(Default)]
struct Slot {
    picture: Option<(ID3D12Resource, [u32; 2], DXGI_FORMAT)>,
    bare: Option<(ID3D12Resource, (u64, u32, i32))>,
    interface: Option<(ID3D12Resource, (u64, u32, i32))>,
    depth: Option<(ID3D12Resource, (u64, u32, i32), DXGI_FORMAT)>,
    /// The last frame's depth: what it was.
    frame: Option<Frame>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Copies {}

static COPIES: Mutex<Option<Copies>> = Mutex::new(None);
static PUBLISHED: Mutex<Option<Picture>> = Mutex::new(None);
/// Each eye's last picture, while the title draws them in turn.
static EYE_PICTURES: Mutex<[Option<Picture>; 2]> = Mutex::new([None, None]);
/// In pairs (`LARP_VR_STEREO=pairs`): the left eye's picture, until the
/// right eye's of the same moment is there.
static PAIR_LEFT: Mutex<Option<Picture>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(0);

/// Where the colour without the interface comes from at a present.
pub(crate) enum Bare<'a> {
    /// A copy taken in front of the interface's composite
    /// (`crate::hudless`), in the copy destination state, and of the
    /// interface alone there, if it was copied (the same state).
    Copied(&'a ID3D12Resource, Option<&'a ID3D12Resource>),
    /// The title's first plane, its interface being a later one.
    Plane(&'a crate::resource::HostTexture),
    None,
}

/// A texture of ours like `like` (its size), in `format`, in the common
/// state: the one in `slot` if it was made for `key`, else a new one (the
/// old one retired).
fn ours_like(
    slot: &mut Option<(ID3D12Resource, (u64, u32, i32))>,
    like: &D3D12_RESOURCE_DESC,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let key = (like.Width, like.Height, format.0);
    if let Some((texture, made)) = slot.as_ref()
        && *made == key
    {
        return Some(texture.clone());
    }
    let mut desc = *like;
    desc.Format = format;
    desc.Alignment = 0;
    desc.MipLevels = 1;
    desc.DepthOrArraySize = 1;
    desc.SampleDesc = DXGI_SAMPLE_DESC {
        Count: 1,
        Quality: 0,
    };
    desc.Flags = flags;
    let texture = crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_COMMON)?;
    if let Some((old, _)) = slot.replace((texture.clone(), key)) {
        crate::host::retire(Sent(old));
    }
    Some(texture)
}

/// At a present, in its list, while the session shows something: copies
/// `back`, the window's back buffer of `size` and `format` with the whole
/// picture laid into it; with 3D, also the colour without the interface
/// (`bare`) and the depth of the frame's dispatch. `back` is in the copy
/// destination state before and after; the title's textures are in their
/// layouts at rest. The picture is the newest once the list is submitted
/// ([`published`]).
pub(crate) fn record(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    bare: Bare<'_>,
) {
    if !SHOWING.load(Ordering::Acquire) {
        return;
    }
    let mut copies = held(&COPIES);
    let copies = copies.get_or_insert_with(Copies::default);
    // The depth of the frame's dispatch, if one was submitted since the
    // last present; else the last one's for a few presents. Its eye, while
    // the title draws them in turn, picks the copies.
    let dispatch = if stereo() {
        held(&SUBMITTED).take()
    } else {
        None
    };
    let at = match &dispatch {
        Some(d) => d.frame.eye.unwrap_or(copies.last).min(1),
        None if stereo() => copies.last,
        None => 0,
    };
    copies.last = at;
    // The picture.
    if copies.slots[at]
        .picture
        .as_ref()
        .is_none_or(|p| (p.1, p.2) != (size, format))
    {
        match texture(device, size, format) {
            Ok(texture) => {
                tracing::info!(
                    width = size[0],
                    height = size[1],
                    format = format.0,
                    "VR: picture copy made"
                );
                if let Some(old) = copies.slots[at].picture.replace((texture, size, format)) {
                    crate::host::retire(Sent(old.0));
                }
            }
            Err(e) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                said_once(
                    &SAID,
                    || tracing::warn!(error = %e, "VR: no texture for the picture's copy (said once)"),
                );
                return;
            }
        }
    }
    let Some((picture, _, _)) = copies.slots[at].picture.clone() else {
        return;
    };
    // SAFETY: an open list; live resources in the states named.
    unsafe {
        list.ResourceBarrier(&[
            transition(
                back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
            transition(
                &picture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ),
        ]);
        list.CopyResource(&picture, back);
        list.ResourceBarrier(&[
            transition(
                &picture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            ),
            transition(
                back,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ),
        ]);
    }
    let mut staged = Picture {
        texture: picture,
        width: size[0],
        height: size[1],
        format,
        bare: None,
        interface: None,
        depth: None,
        frame: None,
        serial: 0,
    };
    if !stereo() {
        copies.staged = Some(staged);
        return;
    }
    // The colour without the interface, read as the picture is.
    let from = match &bare {
        Bare::Copied(texture, _) => Some((*texture, None)),
        Bare::Plane(plane) => Some((&plane.texture, Some(*plane))),
        Bare::None => None,
    };
    if let Some((source, plane)) = from {
        // SAFETY: a live texture.
        let desc = unsafe { source.GetDesc() };
        let fits = colour_formats(desc.Format).filter(|(_, read)| *read == format);
        if let Some((typeless, _)) = fits
            && let Some(ours) = ours_like(
                &mut copies.slots[at].bare,
                &desc,
                typeless,
                D3D12_RESOURCE_FLAG_NONE,
            )
        {
            // SAFETY: an open list; our texture in the common state; the
            // hudless copy in the copy destination state, or the title's
            // plane in its layout at rest, bracketed for the copy.
            unsafe {
                list.ResourceBarrier(&[transition(
                    &ours,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                match plane {
                    None => {
                        list.ResourceBarrier(&[transition(
                            source,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        list.CopyResource(&ours, source);
                        list.ResourceBarrier(&[transition(
                            source,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                    }
                    Some(plane) => {
                        let (there, back_again) =
                            crate::barriers::bracket(plane, crate::barriers::ACCESS_COPY_SOURCE);
                        crate::barriers::record_textures(list, &there);
                        list.CopyResource(&ours, source);
                        crate::barriers::record_textures(list, &back_again);
                    }
                }
                list.ResourceBarrier(&[transition(
                    &ours,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            staged.bare = Some(ours);
        }
    }
    // The interface alone, read as what its family shows.
    if let Bare::Copied(_, Some(source)) = &bare {
        // SAFETY: a live texture.
        let desc = unsafe { source.GetDesc() };
        if let Some((typeless, read)) = colour_formats(desc.Format)
            && let Some(ours) = ours_like(
                &mut copies.slots[at].interface,
                &desc,
                typeless,
                D3D12_RESOURCE_FLAG_NONE,
            )
        {
            // SAFETY: an open list; our texture in the common state, the
            // copy in the copy destination state.
            unsafe {
                list.ResourceBarrier(&[
                    transition(
                        &ours,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                    transition(
                        *source,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                ]);
                list.CopyResource(&ours, *source);
                list.ResourceBarrier(&[
                    transition(
                        &ours,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    ),
                    transition(
                        *source,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                ]);
            }
            staged.interface = Some((ours, read));
        }
    }

    match dispatch {
        Some(dispatch) => {
            // SAFETY: a live texture.
            let desc = unsafe { dispatch.depth.texture.GetDesc() };
            let key = (desc.Width, desc.Height, desc.Format.0);
            if copies.slots[at].depth.as_ref().is_none_or(|d| d.1 != key) {
                let mut slot = None;
                let flags = desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
                if let Some(texture) = ours_like(&mut slot, &desc, desc.Format, flags)
                    && let Some(old) =
                        copies.slots[at]
                            .depth
                            .replace((texture, key, dispatch.depth.view_format))
                {
                    crate::host::retire(Sent(old.0));
                }
            }
            if let Some((ours, _, _)) = &copies.slots[at].depth {
                // SAFETY: an open list; both ours, in the common state.
                unsafe {
                    list.ResourceBarrier(&[
                        transition(
                            &dispatch.depth.texture,
                            D3D12_RESOURCE_STATE_COMMON,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        ),
                        transition(
                            ours,
                            D3D12_RESOURCE_STATE_COMMON,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        ),
                    ]);
                    list.CopyResource(ours, &dispatch.depth.texture);
                    list.ResourceBarrier(&[
                        transition(
                            &dispatch.depth.texture,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COMMON,
                        ),
                        transition(
                            ours,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COMMON,
                        ),
                    ]);
                }
                copies.slots[at].frame = Some(dispatch.frame);
                copies.without_depth = 0;
            }
            // Until this present's list has run.
            crate::host::retire(Sent(dispatch.depth));
        }
        None => copies.without_depth = copies.without_depth.saturating_add(1),
    }
    if copies.without_depth > 8 {
        copies.slots[at].frame = None;
        static SAID: AtomicBool = AtomicBool::new(false);
        said_once(&SAID, || {
            tracing::warn!(
                "VR: no depth from the title (turn on an upscaler in the F10 menu: DLSS, FSR or DittoSR, any quality); \
                 the picture stays flat meanwhile (said once)"
            );
            println!(
                "vr             no depth: turn on an upscaler (DLSS / FSR / DittoSR, any quality) in F10 for 3D"
            );
        });
    }
    if let (Some(frame), Some((depth, _, view_format))) =
        (copies.slots[at].frame, &copies.slots[at].depth)
    {
        staged.depth = Some(DepthView {
            texture: depth.clone(),
            view_format: *view_format,
        });
        staged.frame = Some(frame);
    }
    copies.staged = Some(staged);
}

/// After a present's list was submitted: what [`record`] copied in it is
/// the newest picture.
pub(crate) fn published() {
    let staged = held(&COPIES).as_mut().and_then(|c| c.staged.take());
    if let Some(mut picture) = staged {
        picture.serial = SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(eye) = picture.frame.and_then(|f| f.eye) {
            if sixdof::pairing() {
                // Both eyes of a moment at once: the left kept until the
                // right's comes (the next picture or so).
                let mut left = held(&PAIR_LEFT);
                if eye == 0 {
                    *left = Some(picture.clone());
                } else if let Some(l) = left.take()
                    && picture.serial.saturating_sub(l.serial) <= 2
                {
                    *held(&EYE_PICTURES) = [Some(l), Some(picture.clone())];
                }
            } else {
                held(&EYE_PICTURES)[eye.min(1)] = Some(picture.clone());
            }
        }
        *held(&PUBLISHED) = Some(picture);
    }
}

fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation with valid descriptions.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut texture,
        )?;
    }
    texture.ok_or_else(windows::core::Error::empty)
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    transition_sub(resource, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, before, after)
}

/// [`transition`] of one subresource (a mip) alone.
pub(crate) fn transition_sub(
    resource: &ID3D12Resource,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer that the barrier does not release.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: subresource,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

// ---------------------------------------------------------------------------
// The headset's side.

/// The swapchain formats tried, best first: sRGB ones, which the runtime
/// reads as sRGB-encoded and the draws write linear light into.
const FORMATS: [DXGI_FORMAT; 4] = [
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_B8G8R8A8_UNORM,
];

/// What the swapchain holds now: the picture last drawn into it.
#[derive(Clone, Copy)]
struct Shown {
    /// Two eyes side by side, each `eye` big; or one picture `eye` big.
    stereo: bool,
    eye: (u32, u32),
    /// The picture's own shape (width over height).
    aspect: f32,
}

/// The `larp-vr` thread: the session and its frame loop.
fn run(
    prepared: Prepared,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
) -> Result<(), String> {
    let Prepared {
        instance,
        system,
        cylinder,
        max_size,
        frame,
    } = prepared;
    let mut settings = settings();
    let xr_error = |what: &'static str| move |e: xr::sys::Result| format!("{what}: {e}");
    // SAFETY: the device and queue live as long as the session (this
    // thread holds references); the runtime submits to the queue, which is
    // free-threaded.
    let (session, mut waiter, mut stream) = unsafe {
        instance.create_session::<xr::D3D12>(
            system,
            &xr::d3d::SessionCreateInfoD3D12 {
                device: device.as_raw(),
                queue: queue.as_raw(),
            },
        )
    }
    .map_err(xr_error("no session"))?;
    let offered = session
        .enumerate_swapchain_formats()
        .map_err(xr_error("no swapchain formats"))?;
    let format = FORMATS
        .iter()
        .copied()
        .find(|f| offered.contains(&(f.0 as u32)))
        .ok_or_else(|| format!("none of the swapchain formats the layer draws ({offered:?})"))?;
    let local = session
        .create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY)
        .map_err(xr_error("no room space"))?;
    let view = session
        .create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)
        .map_err(xr_error("no head space"))?;
    // The controllers as the title's gamepad.
    let mut controllers = if pad::wanted() {
        match pad::Controllers::new(&instance, &session, frame) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!("VR: controllers are not the gamepad: {e}");
                None
            }
        }
    } else {
        None
    };
    let mut curved = cylinder && settings.curved;
    let immersive = settings.mode == Mode::Immersive;
    IMMERSIVE.store(immersive, Ordering::Release);
    let mut gpu = gpu::Gpu::new(device, queue, format)
        .map_err(|e| format!("no drawing for the headset: {e}"))?;
    // The controllers and the pointer's beam over the screen (`models`), in
    // a swapchain of their own; none if they cannot be drawn.
    let mut models = controllers
        .is_some()
        .then(|| models::Models::new(device, queue, format))
        .and_then(|m| m.map_err(|e| tracing::warn!("VR: the controllers are not drawn: {e}")).ok());
    let mut models_chain: Option<Chain> = None;
    // The view's shaders take a second or more to compile: started now, on
    // their own thread, so that nothing waits for them at the first 3D
    // picture or the first switch to `immersive`.
    view::warm();
    tracing::info!(format = format.0, curved, mode = ?settings.mode, "VR: session made; put the headset on");
    println!(
        "vr             session made ({}): put the headset on{}",
        if immersive { "immersive" } else { "screen" },
        if immersive {
            "; Ctrl+F11 switches to the screen"
        } else {
            " (F11 recentres the screen, Ctrl+F11 switches to immersive)"
        }
    );

    let mut events = xr::EventDataBuffer::new();
    let mut running = false;
    let mut chain: Option<Chain> = None;
    let mut shown: Option<Shown> = None;
    let mut drawn = 0u64;
    // The swapchain is kept two eyes wide, once it has been, for pictures
    // of this size: depth comes and goes (menus, cut scenes), and a picture
    // without it is drawn into both halves rather than the swapchain made
    // again each time.
    let mut two_wide = (false, (0u32, 0u32));
    // The drawing from a picture's depth (`immersive`'s eyes, and the
    // screen's two in 3D), made at its first use once its shaders are
    // compiled (`None` inside: it could not be); `immersive`'s swapchain,
    // and each eye's size: the runtime's own.
    let mut immersive_view: Option<Option<view::View>> = None;
    let mut view_chain: Option<Chain> = None;
    // `immersive`'s interface panel (`hud`): its swapchain, the picture
    // last drawn into it, whether it holds an interface to show, where it
    // stands, and the last frame's display time (for its following).
    let mut hud_chain: Option<Chain> = None;
    let mut hud_drawn = 0u64;
    let mut hud_ready = false;
    let mut panel = hud::Panel::default();
    let mut last_time: Option<xr::Time> = None;
    let mut pace = Pace::default();
    let mut loop_began: Option<std::time::Instant> = None;
    let eye_size = instance
        .enumerate_view_configuration_views(system, xr::ViewConfigurationType::PRIMARY_STEREO)
        .ok()
        .and_then(|v| {
            v.first().map(|c| {
                (
                    c.recommended_image_rect_width,
                    c.recommended_image_rect_height,
                )
            })
        })
        .filter(|s| s.0 > 0 && s.1 > 0)
        .unwrap_or((2048, 2048));
    let recommended = eye_size;
    let eye_size_at = |scale: f32| {
        (
            ((recommended.0 as f32 * scale) as u32).max(256),
            ((recommended.1 as f32 * scale) as u32).max(256),
        )
    };
    // Where the screen stands in the room: the head's place and heading
    // when it was last put in front of it.
    let mut anchor: Option<xr::Posef> = None;
    let mut off_player = OffPlayer::default();
    // Whether `immersive` has been recentred at its first view yet.
    let mut first_recentred = false;
    loop {
        while let Some(event) = instance
            .poll_event(&mut events)
            .map_err(xr_error("events"))?
        {
            use xr::Event::*;
            match event {
                SessionStateChanged(changed) => {
                    tracing::info!(state = ?changed.state(), "VR: session state");
                    match changed.state() {
                        xr::SessionState::READY => {
                            session
                                .begin(xr::ViewConfigurationType::PRIMARY_STEREO)
                                .map_err(xr_error("session not begun"))?;
                            running = true;
                            anchor = None;
                        }
                        xr::SessionState::STOPPING => {
                            SHOWING.store(false, Ordering::Release);
                            session.end().map_err(xr_error("session not ended"))?;
                            running = false;
                        }
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                            gpu.idle();
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                InstanceLossPending(_) => {
                    gpu.idle();
                    return Ok(());
                }
                ReferenceSpaceChangePending(_) => anchor = None,
                _ => {}
            }
        }
        // The file's VR options, changed from the menu while VR runs.
        settings = self::settings();
        curved = cylinder && settings.curved;
        let eye_size = eye_size_at(settings.eye_scale);
        if !running {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if let Some(b) = loop_began.take() {
            pace.worked(b.elapsed());
        }
        let state = waiter.wait().map_err(xr_error("frame wait"))?;
        loop_began = Some(std::time::Instant::now());
        stream.begin().map_err(xr_error("frame begin"))?;
        if let Some(c) = controllers.as_mut() {
            c.sync(&instance, &session);
        }

        SHOWING.store(state.should_render, Ordering::Release);
        let time = state.predicted_display_time;
        let dt = last_time.map_or(0.0, |t| (time.as_nanos() - t.as_nanos()) as f32 * 1e-9);
        last_time = Some(time);
        pace.frame(
            dt,
            state.predicted_display_period.as_nanos() as f32 * 1e-9,
            IMMERSIVE.load(Ordering::Relaxed),
        );
        if !state.should_render {
            stream
                .end(time, xr::EnvironmentBlendMode::OPAQUE, &[])
                .map_err(xr_error("frame end"))?;
            continue;
        }
        // The head, for the title's camera and the frames' places.
        let head_now = view.locate(&local, time).ok().filter(|at| {
            at.location_flags
                .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        });
        if let Some(at) = head_now {
            head::seen(head::Head { pose: at.pose });
        }
        if let Some(c) = controllers.as_ref() {
            c.locate_aim(&session, &local, time, head_now.map(|at| at.pose));
        }
        match f11_pressed() {
            Some(F11::Test) => next_test(),
            Some(F11::Mode) => {
                let now = !IMMERSIVE.fetch_xor(true, Ordering::AcqRel);
                // Drawn again with the mode's depth, the screen put in front.
                drawn = 0;
                anchor = None;
                if let Some(Some(v)) = immersive_view.as_mut() {
                    v.forget();
                }
                tracing::info!(immersive = now, "VR: mode switched (Ctrl+F11)");
                println!(
                    "vr             {} (Ctrl+F11)",
                    if now { "immersive" } else { "screen" }
                );
            }
            Some(F11::Recenter) => recenter_soon(),
            None => {}
        }
        let immersive = IMMERSIVE.load(Ordering::Acquire);
        if RECENTER.swap(false, Ordering::AcqRel) {
            anchor = None;
        }
        if anchor.is_none() {
            panel.recenter();
            anchor = head_now.map(|at| {
                head::level(
                    at.pose,
                    at.location_flags
                        .contains(xr::SpaceLocationFlags::POSITION_VALID),
                )
            });
        }
        sixdof::set_anchor(anchor.map(|a| [a.position.x, a.position.y, a.position.z]));
        head::set_forward(anchor.map(|a| head::heading_pitch(a.orientation).0));
        // Immersive, with depth: each eye drawn at its own pose and field of
        // view, at every headset frame.
        let deep = held(&PUBLISHED)
            .clone()
            .filter(|p| settings.three_d && p.depth.is_some() && p.frame.is_some());
        // Cut scenes, scripted cameras and loading (the title's camera off
        // the player): the screen, as for menus. Told by the title's camera
        // directors; else by whether the title asks for the head's turn.
        let live = match CAMERA_ON_PLAYER.get() {
            Some(on) => Some(on()),
            None if settings.head_look && head::asks_made() > 0 => {
                deep.as_ref().and_then(|p| p.frame).map(|f| f.head_live)
            }
            None => Some(true),
        };
        let on_player = off_player.update(immersive, live);
        // The first time `immersive` shows play (the title's camera on the
        // player, its depth there, the head tracked): recentred there, at
        // the next headset frame, so play starts ahead of where you sit.
        if !first_recentred && immersive && on_player.on && live == Some(true) && deep.is_some() && head_now.is_some() {
            first_recentred = true;
            recenter();
            tracing::info!("VR: recentred at the first immersive view");
            println!("vr             recentred at the first view of play (F11 recentres again)");
        }
        if on_player.back {
            if let Some(Some(v)) = immersive_view.as_mut() {
                v.forget();
            }
        }
        if let (true, true, Some(picture), Some(at)) = (immersive, on_player.on, deep, head_now) {
            if let Some(drawing) = view_made(&mut immersive_view, device, queue, format) {
                let located = session
                    .locate_views(xr::ViewConfigurationType::PRIMARY_STEREO, time, &local)
                    .ok()
                    .filter(|(flags, views)| {
                        flags.contains(xr::ViewStateFlags::ORIENTATION_VALID) && views.len() >= 2
                    });
                let size = fit((eye_size.0 * 2, eye_size.1), max_size);
                let eye = (size.0 / 2, size.1);
                if view_chain
                    .as_ref()
                    .is_none_or(|c| c.size != (eye.0 * 2, eye.1))
                {
                    drawing.idle();
                    let _ = view_chain.take();
                    view_chain = Some(
                        Chain::new(&session, format, (eye.0 * 2, eye.1))
                            .map_err(xr_error("no swapchain"))?,
                    );
                    tracing::info!(
                        eye_width = eye.0,
                        eye_height = eye.1,
                        "VR: immersive swapchain made"
                    );
                }
                if let (Some((_, views)), Some(chain), Some(_)) =
                    (located, view_chain.as_mut(), picture.frame)
                {
                    let views = &views[..2];
                    fov::headset(&[
                        (views[0].fov.angle_up, views[0].fov.angle_down),
                        (views[1].fov.angle_up, views[1].fov.angle_down),
                    ]);
                    // `mono`: one view for both eyes, from the middle of the
                    // head over both their fields of view, in the left half
                    // of the image, as wide as that takes.
                    let mono = (settings.stereo == Stereo::Mono).then(|| mono_view(views, at.pose));
                    let mono_width = mono.as_ref().map_or(eye.0, |m| {
                        let span = |f: &xr::Fovf| f.angle_right.tan() - f.angle_left.tan();
                        let wider = span(&m.fov) / span(&views[0].fov).max(1e-3);
                        ((eye.0 as f32 * wider).round() as u32).clamp(1, eye.0 * 2)
                    });
                    let mono_views = mono.map(|m| [m]);
                    let eye_views: &[xr::View] = match &mono_views {
                        Some(m) => m,
                        None => views,
                    };
                    sixdof::set_eyes([0, 1].map(|i| {
                        let (e, c) = (views[i].pose.position, at.pose.position);
                        [e.x - c.x, e.y - c.y, e.z - c.z]
                    }));
                    let reference = anchor
                        .filter(|_| {
                            at.location_flags
                                .contains(xr::SpaceLocationFlags::POSITION_VALID)
                        })
                        .map(|a| a.position);
                    // What each eye is drawn from: its own picture while the
                    // title draws the eyes in turn and both are recent, else
                    // the newest for both (rebuilt from its depth).
                    let own = match held(&EYE_PICTURES).clone() {
                        [Some(l), Some(r)]
                            if sixdof::alternating()
                                && l.frame.is_some()
                                && r.frame.is_some()
                                && l.depth.is_some()
                                && r.depth.is_some()
                                && picture.serial.saturating_sub(l.serial.min(r.serial)) <= 6 =>
                        {
                            Some([l, r])
                        }
                        _ => None,
                    };
                    // Each draw: a picture, the eyes it draws (and whether
                    // over what that eye shows already), its slot.
                    type Draw = (Picture, Vec<(usize, bool)>, usize);
                    let draws: Vec<Draw> = match own {
                        Some([l, r]) if settings.stereo == Stereo::Hybrid => {
                            // The older picture for its own eye first, then
                            // the newest for its eye and over the other.
                            let n = usize::from(r.serial > l.serial);
                            let [newest, older] = if n == 1 { [r, l] } else { [l, r] };
                            vec![
                                (older, vec![(1 - n, false)], 1 - n),
                                (newest, vec![(n, false), (1 - n, true)], n),
                            ]
                        }
                        Some([l, r]) => vec![(l, vec![(0, false)], 0), (r, vec![(1, false)], 1)],
                        None if mono_views.is_some() => vec![(picture.clone(), vec![(0, false)], 0)],
                        None => vec![(picture.clone(), vec![(0, false), (1, false)], 0)],
                    };
                    // The interface panel is drawn from the newest picture
                    // drawn here that has the colour without the interface,
                    // once a picture.
                    let panel_on = settings.hud == hud::Shown::Panel;
                    let hud_from = if panel_on {
                        draws
                            .iter()
                            .enumerate()
                            .filter(|(_, (p, which, _))| {
                                !which.is_empty() && p.frame.is_some() && p.bare.is_some()
                            })
                            .max_by_key(|(_, (p, _, _))| p.serial)
                            .map(|(i, (p, _, _))| (i, p.serial))
                    } else {
                        None
                    };
                    if panel_on && picture.bare.is_none() {
                        // No colour without the interface: it stays in the scene.
                        hud_ready = false;
                    }
                    let hud_from = hud_from.filter(|&(_, serial)| serial != hud_drawn);
                    let mut hud_image = None;
                    if let Some((at, _)) = hud_from {
                        let p = &draws[at].0;
                        let size = fit((p.width, p.height), max_size);
                        if hud_chain.as_ref().is_none_or(|c| c.size != size) {
                            drawing.idle();
                            hud_ready = false;
                            let _ = hud_chain.take();
                            hud_chain = Some(
                                Chain::new(&session, format, size)
                                    .map_err(xr_error("no interface swapchain"))?,
                            );
                            tracing::info!(
                                width = size.0,
                                height = size.1,
                                "VR: interface panel swapchain made"
                            );
                        }
                        if let Some(c) = hud_chain.as_mut() {
                            let i = c
                                .swapchain
                                .acquire_image()
                                .map_err(xr_error("interface image not acquired"))?;
                            c.swapchain
                                .wait_image(xr::Duration::INFINITE)
                                .map_err(xr_error("interface image wait"))?;
                            hud_image = Some((at, i as usize));
                        }
                    }
                    let index = chain
                        .swapchain
                        .acquire_image()
                        .map_err(xr_error("image not acquired"))?;
                    chain
                        .swapchain
                        .wait_image(xr::Duration::INFINITE)
                        .map_err(xr_error("image wait"))?;
                    let mut result = Ok(());
                    // The title's camera motion between its frames, for the
                    // eyes drawn from a picture's camera moved on by it.
                    let now = std::time::Instant::now();
                    let rates = motion::rates();
                    let mut newest_ahead = None;
                    for (n, (shown, which, slot)) in draws.iter().enumerate() {
                        if which.is_empty() {
                            continue;
                        }
                        let Some(frame) = shown.frame else {
                            continue;
                        };
                        let tagged = frame.head.filter(|_| settings.head_look && frame.head_live);
                        // Where the frame's camera looked, in the room: the
                        // head it was turned to (its pitch as the title has
                        // it), else the head now (the picture fixed to the
                        // head). In a vehicle the head turns with the seat:
                        // the camera's pitch and lean against it, which the
                        // head's only follows (its pitch apart by the
                        // camera's own, a turn by a lean), else the eyes see
                        // the picture tilt as the head turns.
                        let source = match tagged {
                            Some(tag) => {
                                let (heading, pitch) = head::heading_pitch(tag.pose.orientation);
                                match frame.seated {
                                    Some((pitch, lean)) => {
                                        head::leaned(head::from_heading_pitch(heading, pitch), lean)
                                    }
                                    None => head::from_heading_pitch(
                                        heading,
                                        frame.title_pitch.unwrap_or(pitch),
                                    ),
                                }
                            }
                            None => at.pose.orientation,
                        };
                        let predicted = frame.motion.zip(rates).zip(frame.axes).and_then(
                            |((sample, rates), axes)| {
                                let (moved, turn) = motion::ahead(
                                    &sample,
                                    &rates,
                                    now,
                                    settings.predict_max,
                                    settings.predict,
                                )?;
                                if shown.serial == picture.serial {
                                    newest_ahead = Some(
                                        now.saturating_duration_since(sample.at)
                                            .as_secs_f32()
                                            .min(settings.predict_max)
                                            * 1e3,
                                    );
                                }
                                Some(motion::applied_to(source, &axes, moved, turn))
                            },
                        );
                        let (source, nudge) = predicted.unwrap_or((source, [0.0; 3]));
                        let eyes: Vec<view::Eye> = which
                            .iter()
                            .filter_map(|&(e, overlay)| {
                                let mut made = immersive_eyes(
                                    &eye_views[e..e + 1],
                                    source,
                                    at.pose.position,
                                    reference,
                                    settings.six_dof_limit,
                                    frame.applied,
                                    settings.depth,
                                    (mono_width, eye.1),
                                )
                                .pop()?;
                                made.rect[0] = e as u32 * eye.0;
                                made.overlay = overlay;
                                for (o, n) in made.origin.iter_mut().zip(nudge) {
                                    *o += n;
                                }
                                Some(made)
                            })
                            .collect();
                        let tan_y = (frame.fov * 0.5).tan();
                        let aspect = shown.width as f32 / shown.height.max(1) as f32;
                        let common = view::Common {
                            mode: decode_mode(shown.format),
                            paper_white: crate::hdr::paper_white(),
                            use_bare: shown.bare.is_some() && !testing(Test::Flattening),
                            hud_threshold: 0.03,
                            render: [frame.render[0].max(1) as f32, frame.render[1].max(1) as f32],
                            near: frame.near,
                            far: frame.far,
                            inverted: frame.inverted,
                            hud_z: settings.hud_distance * settings.depth,
                            src_tan: [tan_y * aspect, tan_y],
                            axes: frame.axes.unwrap_or([
                                [1.0, 0.0, 0.0],
                                [0.0, 1.0, 0.0],
                                [0.0, 0.0, 1.0],
                            ]),
                            fill: if settings.fill && frame.axes.is_some() {
                                settings.fill_dim
                            } else {
                                0.0
                            },
                            picture: [shown.width as f32, shown.height as f32],
                            hud_apart: panel_on && shown.bare.is_some(),
                            has_ui: false,
                            whole_hud: WHOLE_INTERFACE.get().is_some_and(|f| f()),
                            nearest: 0.0,
                            // The crosshair to where the right controller
                            // points, while it steers the title's aim with
                            // a weapon in hand (with the interface apart:
                            // the crosshair is then the scene's, at its
                            // place in the picture); unarmed, the
                            // interface's middle is left as it is.
                            crosshair: (panel_on && shown.bare.is_some() && aim::steering() && aim::armed())
                                .then(pad::aim)
                                .flatten()
                                .map(|(aim, _)| {
                                    let (origin, along) = in_camera(
                                        aim,
                                        source,
                                        at.pose.position,
                                        reference,
                                        settings.six_dof_limit,
                                        frame.applied,
                                        settings.depth,
                                    );
                                    ([origin[0] + nudge[0], origin[1] + nudge[1], origin[2] + nudge[2]], along)
                                }),
                        };
                        let hud_target = match (hud_image, hud_chain.as_ref()) {
                            (Some((at, i)), Some(c)) if at == n => Some((&c.images[i], c.size)),
                            _ => None,
                        };
                        result = drawing.draw(
                            shown,
                            &common,
                            &chain.images[index as usize],
                            &eyes,
                            *slot,
                            hud_target,
                        );
                        if result.is_err() {
                            break;
                        }
                    }
                    if settings.predict != motion::Predict::Off {
                        motion::note(rates.as_ref(), newest_ahead);
                    }
                    chain
                        .swapchain
                        .release_image()
                        .map_err(xr_error("image not released"))?;
                    if let (Some(_), Some(c)) = (hud_image, hud_chain.as_mut()) {
                        c.swapchain
                            .release_image()
                            .map_err(xr_error("interface image not released"))?;
                    }
                    result.map_err(|e| format!("the eyes were not drawn: {e}"))?;
                    if let Some((_, serial)) = hud_from.filter(|_| hud_image.is_some()) {
                        hud_drawn = serial;
                        hud_ready = true;
                    }
                    let sub = |x: u32, width: u32| {
                        xr::SwapchainSubImage::new()
                            .swapchain(&chain.swapchain)
                            .image_array_index(0)
                            .image_rect(xr::Rect2Di {
                                offset: xr::Offset2Di { x: x as i32, y: 0 },
                                extent: xr::Extent2Di {
                                    width: width as i32,
                                    height: eye.1 as i32,
                                },
                            })
                    };
                    // `mono`: both eyes are given the one view, which the
                    // runtime shows each of them as it is.
                    let shown_views = match &mono_views {
                        Some([m]) => [(m, 0, mono_width), (m, 0, mono_width)],
                        None => [(&views[0], 0, eye.0), (&views[1], eye.0, eye.0)],
                    };
                    let layer_views = shown_views.map(|(v, x, width)| {
                        xr::CompositionLayerProjectionView::new()
                            .pose(v.pose)
                            .fov(v.fov)
                            .sub_image(sub(x, width))
                    });
                    let layer = xr::CompositionLayerProjection::new()
                        .space(&local)
                        .views(&layer_views);
                    // The interface panel over the scene, see-through where
                    // the interface is not (premultiplied).
                    let panel_layer = match hud_chain.as_ref().filter(|_| hud_ready && panel_on) {
                        Some(c) => {
                            let (space, pose) = match settings.hud_follow {
                                hud::Follow::Head => (
                                    &view,
                                    head::moved(
                                        xr::Posef::IDENTITY,
                                        [0.0, settings.hud_height, -settings.hud_distance],
                                    ),
                                ),
                                hud::Follow::Room => (
                                    &local,
                                    head::moved(
                                        anchor.unwrap_or_else(|| head::level(at.pose, true)),
                                        [0.0, settings.hud_height, -settings.hud_distance],
                                    ),
                                ),
                                hud::Follow::Lazy => (
                                    &local,
                                    panel.place(
                                        at.pose,
                                        dt,
                                        settings.hud_distance,
                                        settings.hud_height,
                                    ),
                                ),
                            };
                            let panel_height =
                                settings.hud_width * c.size.1 as f32 / c.size.0.max(1) as f32;
                            let in_room = if settings.hud_follow == hud::Follow::Head {
                                head_now.map(|h| pointer::in_room(h.pose, pose))
                            } else {
                                Some(pose)
                            };
                            pointer::update(in_room.map(|pose| pointer::Surface::Quad {
                                pose,
                                width: settings.hud_width,
                                height: panel_height,
                            }));
                            Some(
                                xr::CompositionLayerQuad::new()
                                    .layer_flags(
                                        xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA,
                                    )
                                    .space(space)
                                    .eye_visibility(xr::EyeVisibility::BOTH)
                                    .sub_image(
                                        xr::SwapchainSubImage::new()
                                            .swapchain(&c.swapchain)
                                            .image_array_index(0)
                                            .image_rect(xr::Rect2Di {
                                                offset: xr::Offset2Di { x: 0, y: 0 },
                                                extent: xr::Extent2Di {
                                                    width: c.size.0 as i32,
                                                    height: c.size.1 as i32,
                                                },
                                            }),
                                    )
                                    .pose(pose)
                                    .size(xr::Extent2Df {
                                        width: settings.hud_width,
                                        height: settings.hud_width * c.size.1 as f32
                                            / c.size.0.max(1) as f32,
                                    }),
                            )
                        }
                        None => None,
                    };
                    let mut layers: Vec<&xr::CompositionLayerBase<'_, xr::D3D12>> = vec![&*layer];
                    if let Some(p) = panel_layer.as_ref() {
                        layers.push(&**p);
                    }
                    stream
                        .end(time, xr::EnvironmentBlendMode::OPAQUE, &layers)
                        .map_err(xr_error("frame end"))?;

                    // The screen is drawn again if it comes back.
                    drawn = 0;
                    continue;
                }
            }
        }
        // A new picture: drawn into the swapchain.
        let picture = held(&PUBLISHED).clone();
        if let Some(picture) = picture.filter(|p| p.serial != drawn) {
            let stereo = settings.three_d
                && settings.stereo != Stereo::Mono
                && picture.depth.is_some()
                && picture.frame.is_some();
            if immersive && !stereo {
                static SAID: AtomicBool = AtomicBool::new(false);
                said_once(&SAID, || {
                    tracing::warn!(
                        "VR: immersive mode needs the title's depth; the flat screen shows until it comes (said once)"
                    )
                });
            }
            if two_wide.1 != (picture.width, picture.height) {
                two_wide = (false, (picture.width, picture.height));
            }
            two_wide.0 |= stereo;
            let two = two_wide.0;
            let whole = if two {
                (picture.width * 2, picture.height)
            } else {
                (picture.width, picture.height)
            };
            let size = fit(whole, max_size);
            let eye = if two { (size.0 / 2, size.1) } else { size };
            let size = if two { (eye.0 * 2, eye.1) } else { eye };
            if chain.as_ref().is_none_or(|c| c.size != size) {
                gpu.idle();
                shown = None;
                drop(chain.take());
                chain = Some(Chain::new(&session, format, size).map_err(xr_error("no swapchain"))?);
                tracing::info!(
                    width = size.0,
                    height = size.1,
                    two_eyes = two,
                    "VR: swapchain made"
                );
            }
            if let Some(chain) = chain.as_mut() {
                // In 3D, the two eyes from the picture's depth as
                // `immersive`'s are; flat in both halves until the view
                // can be made (its shaders compiling).
                let depth_eyes = stereo
                    .then(|| screen_eyes(&picture, eye, &settings))
                    .flatten()
                    .filter(|_| view_made(&mut immersive_view, device, queue, format).is_some());
                let index = chain
                    .swapchain
                    .acquire_image()
                    .map_err(xr_error("image not acquired"))?;
                chain
                    .swapchain
                    .wait_image(xr::Duration::INFINITE)
                    .map_err(xr_error("image wait"))?;
                let image = &chain.images[index as usize];
                let result = match (depth_eyes, immersive_view.as_mut()) {
                    (Some((common, eyes)), Some(Some(drawing))) => {
                        drawing.draw(&picture, &common, image, &eyes, 0, None)
                    }
                    _ => gpu.draw(&picture, image, &draws(&picture, two, eye, &settings)),
                };
                chain
                    .swapchain
                    .release_image()
                    .map_err(xr_error("image not released"))?;
                result.map_err(|e| format!("the picture was not drawn: {e}"))?;
                drawn = picture.serial;
                shown = Some(Shown {
                    stereo: two,
                    eye,
                    aspect: picture.width as f32 / picture.height.max(1) as f32,
                });
            }
        }
        let (Some(chain), Some(shown)) = (chain.as_ref(), shown) else {
            stream
                .end(time, xr::EnvironmentBlendMode::OPAQUE, &[])
                .map_err(xr_error("frame end"))?;
            continue;
        };
        let rect = |x: u32| xr::Rect2Di {
            offset: xr::Offset2Di { x: x as i32, y: 0 },
            extent: xr::Extent2Di {
                width: shown.eye.0 as i32,
                height: shown.eye.1 as i32,
            },
        };
        let sub = |x: u32| {
            xr::SwapchainSubImage::new()
                .swapchain(&chain.swapchain)
                .image_array_index(0)
                .image_rect(rect(x))
        };
        // The screen: one picture for both eyes, or each eye its own.
        let (space, center) = match anchor.filter(|_| !settings.follow) {
            Some(anchor) => (&local, anchor),
            None => (&view, xr::Posef::IDENTITY),
        };
        let center = head::moved(center, [0.0, settings.height, 0.0]);
        // Where the right controller points on it (the room's pose of it).
        let center_in_room = if std::ptr::eq(space, &view) {
            head_now.map(|h| pointer::in_room(h.pose, center))
        } else {
            Some(center)
        };
        pointer::update(center_in_room.map(|center| {
            if curved {
                let angle = (settings.width / settings.distance).min(std::f32::consts::PI * 1.5);
                pointer::Surface::Cylinder {
                    pose: center,
                    radius: settings.distance,
                    angle,
                    height: settings.distance * angle / shown.aspect,
                }
            } else {
                pointer::Surface::Quad {
                    pose: head::moved(center, [0.0, 0.0, -settings.distance]),
                    width: settings.width,
                    height: settings.width / shown.aspect,
                }
            }
        }));
        // The controllers and the beam, over the screen.
        let model_views = match models.as_mut() {
            Some(m) => models_drawn(
                m,
                &mut models_chain,
                &session,
                &local,
                &view,
                time,
                format,
                fit((eye_size.0 * 2, eye_size.1), max_size),
            ),
            None => None,
        };
        let model_layers = model_views.as_ref().map(|(chain, views)| {
            let sub = |x: u32| {
                xr::SwapchainSubImage::new()
                    .swapchain(&chain.swapchain)
                    .image_array_index(0)
                    .image_rect(xr::Rect2Di {
                        offset: xr::Offset2Di { x: x as i32, y: 0 },
                        extent: xr::Extent2Di {
                            width: (chain.size.0 / 2) as i32,
                            height: chain.size.1 as i32,
                        },
                    })
            };
            [
                (xr::EyeVisibility::LEFT, 0),
                (xr::EyeVisibility::RIGHT, 1),
            ]
            .map(|(eye, e)| {
                let (pose, size) = models::eye_quad(&views[e], MODELS_QUAD_DISTANCE);
                xr::CompositionLayerQuad::new()
                    .layer_flags(xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA)
                    .space(&view)
                    .eye_visibility(eye)
                    .sub_image(sub(e as u32 * (chain.size.0 / 2)))
                    .pose(pose)
                    .size(size)
            })
        });
        let eyes: &[(xr::EyeVisibility, u32)] = if shown.stereo {
            &[
                (xr::EyeVisibility::LEFT, 0),
                (xr::EyeVisibility::RIGHT, shown.eye.0),
            ]
        } else {
            &[(xr::EyeVisibility::BOTH, 0)]
        };
        if curved {
            let angle = (settings.width / settings.distance).min(std::f32::consts::PI * 1.5);
            let layers: Vec<_> = eyes
                .iter()
                .map(|&(eye, x)| {
                    xr::CompositionLayerCylinderKHR::new()
                        .space(space)
                        .eye_visibility(eye)
                        .sub_image(sub(x))
                        .pose(center)
                        .radius(settings.distance)
                        .central_angle(angle)
                        .aspect_ratio(shown.aspect)
                })
                .collect();
            let mut refs: Vec<&xr::CompositionLayerBase<'_, xr::D3D12>> =
                layers.iter().map(|l| &**l).collect();
            if let Some(quads) = model_layers.as_ref() {
                refs.extend(quads.iter().map(|q| &**q));
            }
            stream
                .end(time, xr::EnvironmentBlendMode::OPAQUE, &refs)
                .map_err(xr_error("frame end"))?;
        } else {
            let layers: Vec<_> = eyes
                .iter()
                .map(|&(eye, x)| {
                    xr::CompositionLayerQuad::new()
                        .space(space)
                        .eye_visibility(eye)
                        .sub_image(sub(x))
                        .pose(head::moved(center, [0.0, 0.0, -settings.distance]))
                        .size(xr::Extent2Df {
                            width: settings.width,
                            height: settings.width / shown.aspect,
                        })
                })
                .collect();
            let mut refs: Vec<&xr::CompositionLayerBase<'_, xr::D3D12>> =
                layers.iter().map(|l| &**l).collect();
            if let Some(quads) = model_layers.as_ref() {
                refs.extend(quads.iter().map(|q| &**q));
            }
            stream
                .end(time, xr::EnvironmentBlendMode::OPAQUE, &refs)
                .map_err(xr_error("frame end"))?;
        }
    }
}

/// The controllers (and, with the pointer in use, its beam) drawn for this
/// headset frame into their swapchain (made, or made again, `size` big:
/// both eyes side by side), and the eyes they were drawn for, located
/// against the head; none with no controller tracked, or if they could not
/// be drawn.
fn models_drawn<'a>(
    models: &mut models::Models,
    chain: &'a mut Option<Chain>,
    session: &xr::Session<xr::D3D12>,
    local: &xr::Space,
    head_space: &xr::Space,
    time: xr::Time,
    format: DXGI_FORMAT,
    size: (u32, u32),
) -> Option<(&'a Chain, [xr::View; 2])> {
    let right = pad::aim().map(|(aim, _)| aim);
    let left = pad::aim_left().map(|(aim, _)| aim);
    if right.is_none() && left.is_none() {
        return None;
    }
    let (flags, views) = session
        .locate_views(xr::ViewConfigurationType::PRIMARY_STEREO, time, local)
        .ok()?;
    if !flags.contains(xr::ViewStateFlags::ORIENTATION_VALID | xr::ViewStateFlags::POSITION_VALID)
        || views.len() < 2
    {
        return None;
    }
    let views = [views[0], views[1]];
    // The eyes against the head too: where their quads stand.
    let (_, on_head) = session
        .locate_views(xr::ViewConfigurationType::PRIMARY_STEREO, time, head_space)
        .ok()?;
    if on_head.len() < 2 {
        return None;
    }
    let on_head = [on_head[0], on_head[1]];
    let mut pieces = Vec::new();
    if let Some(aim) = right {
        pieces.extend(models::controller(aim));
        if pointer::wanted() && pointer::in_use() {
            match pointer::hit_distance() {
                Some(d) => pieces.extend(models::beam(aim, d, true)),
                None => pieces.extend(models::beam(aim, 3.0, false)),
            }
        }
    }
    if let Some(aim) = left {
        pieces.extend(models::controller(aim));
    }
    if chain.as_ref().is_none_or(|c| c.size != size) {
        models.idle();
        let _ = chain.take();
        match Chain::new(session, format, size) {
            Ok(c) => {
                tracing::info!(width = size.0, height = size.1, "VR: controllers' swapchain made");
                *chain = Some(c);
            }
            Err(e) => {
                tracing::warn!("VR: no swapchain for the controllers: {e}");
                return None;
            }
        }
    }
    let c = chain.as_mut()?;
    let index = c.swapchain.acquire_image().ok()?;
    c.swapchain.wait_image(xr::Duration::INFINITE).ok()?;
    let image = c.images[index as usize].clone();
    let eyes = [models::eye_matrix(&views[0]), models::eye_matrix(&views[1])];
    let drawn = models.draw(&image, c.size, &eyes, &pieces);
    c.swapchain.release_image().ok()?;
    if let Err(e) = drawn {
        tracing::warn!("VR: the controllers were not drawn: {e}");
        return None;
    }
    Some((chain.as_ref()?, on_head))
}

/// How far ahead of each eye the quad showing the controllers stands
/// (metres): any distance shows the same picture.
const MODELS_QUAD_DISTANCE: f32 = 1.0;

/// The flat draws of a picture: one, or (`two`) the picture in both
/// halves, each `eye` big.
fn draws(picture: &Picture, two: bool, eye: (u32, u32), _settings: &Settings) -> Vec<gpu::Draw> {
    let params = gpu::Params {
        mode: decode_mode(picture.format),
        paper_white: crate::hdr::paper_white(),
    };
    let halves: &[u32] = if two { &[0, eye.0] } else { &[0] };
    halves
        .iter()
        .map(|&x| gpu::Draw {
            rect: [x, 0, eye.0, eye.1],
            params,
        })
        .collect()
}

/// The shared view, made at the first call once its shaders are compiled
/// ([`view::ready`]); `None` while they are not, or if it could not be
/// made (then for good: the flat screen shows instead).
fn view_made<'a>(
    slot: &'a mut Option<Option<view::View>>,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    format: DXGI_FORMAT,
) -> Option<&'a mut view::View> {
    if slot.is_none() {
        if !view::ready() {
            return None;
        }
        *slot = Some(match view::View::new(device, queue, format) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(error = %e, "VR: no drawing from depth; the flat screen shows instead");
                None
            }
        });
    }
    slot.as_mut().and_then(Option::as_mut)
}

/// `screen`'s two eyes in 3D (side by side, each `eye` big), drawn from
/// the picture's depth as `immersive`'s are. A point `z` away stands
/// `a / z - b` pixels to the side in each eye (left eye: to the right):
/// `b` the strength, the points at the convergence distance in the
/// screen's plane, nearer ones in front of it (no more than 6% of its
/// width: nearer than that are taken to be there) and farther ones behind.
/// So each eye is a camera beside the picture's (`a` makes its place) with
/// its view moved across (`b`), and the interface at the convergence
/// distance, in the screen's plane.
fn screen_eyes(
    picture: &Picture,
    eye: (u32, u32),
    settings: &Settings,
) -> Option<(view::Common, [view::Eye; 2])> {
    let frame = picture.frame?;
    let width = eye.0.max(1) as f32;
    let (a, b, umax) = screen_shifts(width, settings.strength, settings.convergence);
    // Any field of view does: the shifts are in pixels.
    let tan = [1.0f32, picture.height as f32 / picture.width.max(1) as f32];
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let common = view::Common {
        mode: decode_mode(picture.format),
        paper_white: crate::hdr::paper_white(),
        use_bare: picture.bare.is_some() && !testing(Test::Flattening),
        hud_threshold: 0.03,
        render: [frame.render[0].max(1) as f32, frame.render[1].max(1) as f32],
        near: frame.near,
        far: frame.far,
        inverted: frame.inverted,
        hud_z: settings.convergence,
        src_tan: tan,
        axes: identity,
        fill: 0.0,
        picture: [picture.width as f32, picture.height as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        crosshair: None,
        nearest: if b > 0.0 { a / (umax + b) } else { 0.0 },
    };
    let eye_at = |sign: f32, x: u32| {
        let (origin, moved) = screen_eye(sign, a, b, width, tan[0]);
        view::Eye {
            rect: [x, 0, eye.0, eye.1],
            tan: [-tan[0] + moved, tan[0] + moved, tan[1], -tan[1]],
            rows: identity,
            origin: [origin, 0.0, 0.0],
            overlay: false,
        }
    };
    Some((common, [eye_at(1.0, 0), eye_at(-1.0, eye.0)]))
}

/// `screen`'s `a` and `b` (pixels; see [`screen_eyes`]) for eyes `width`
/// pixels wide, and the most a point comes in front of the screen.
fn screen_shifts(width: f32, strength: f32, convergence: f32) -> (f32, f32, f32) {
    let b = strength * 0.015 * width;
    (b * convergence, b, 0.06 * width)
}

/// An eye of `screen` (`sign` 1: the left, -1: the right) as an
/// `immersive` one: its place to the side of the camera's (`x`, in the
/// picture's metres), and how far its view's tangents are moved across, for
/// a point `z` away to stand `sign * (a / z - b)` pixels to the side in
/// eyes `width` pixels wide (`tan`: the tangent of half the view's width).
fn screen_eye(sign: f32, a: f32, b: f32, width: f32, tan: f32) -> (f32, f32) {
    (-sign * a * 2.0 * tan / width, sign * b * 2.0 * tan / width)
}

/// How the shaders read a picture of `format`: sRGB (0), scRGB (1) or
/// HDR10 (2).
fn decode_mode(format: DXGI_FORMAT) -> u32 {
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        1
    } else if format == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active() {
        2
    } else {
        0
    }
}

/// Whether the title's camera is on the player, in `immersive`
/// ([`camera_on_player_from`], else `head::live`). Off after a moment
/// without, so a blend or a slow frame does not show the screen; on again
/// at once.
#[derive(Default)]
struct OffPlayer {
    since: Option<std::time::Instant>,
    off: bool,
}

/// [`OffPlayer::update`]'s answer.
struct OnPlayer {
    /// The title's camera is on the player: `immersive` is drawn.
    on: bool,
    /// It has just come back to the player.
    back: bool,
}

impl OffPlayer {
    /// The camera is off the player this long before the screen shows.
    const AFTER: Duration = Duration::from_millis(250);

    /// At a headset frame: `live`, whether the title's camera is on the
    /// player (`None`: not known now, left as it was).
    fn update(&mut self, immersive: bool, live: Option<bool>) -> OnPlayer {
        let was = self.off;
        if !immersive {
            self.since = None;
            self.off = false;
        } else if let Some(live) = live {
            if live {
                self.since = None;
                self.off = false;
            } else {
                let since = *self.since.get_or_insert_with(std::time::Instant::now);
                self.off |= since.elapsed() >= Self::AFTER;
            }
        }
        if self.off != was {
            tracing::info!(off = self.off, "VR: the game's camera is {} the player", if self.off { "off" } else { "back on" });
            println!(
                "vr             {}",
                if self.off { "camera off the player (cut scene, loading): the screen" } else { "camera on the player: immersive" }
            );
        }
        OFF_PLAYER.store(self.off, Ordering::Relaxed);
        OnPlayer { on: !self.off, back: was && !self.off }
    }
}

/// The two eyes of the immersive drawing, each `eye` big side by side,
/// from the headset's located `views` (in the room): their turn relative
/// to the frame's camera (which looked along `source`), and their place
/// relative to it: the eye's offset from the head (`center`), plus, with
/// a `reference` (6DoF), the head's from where it was then, at most
/// `limit` metres; all times `scale` (`LARP_VR_DEPTH`).
#[allow(clippy::too_many_arguments)]
/// The headset loop's pace, for a log line every 10 s: headset frames,
/// those the runtime had to show again (our frame came late), the loop's
/// own work a frame (drawing, without the wait), in `immersive` or not.
#[derive(Default)]
struct Pace {
    since: Option<std::time::Instant>,
    frames: u32,
    late: u32,
    period: f32,
    work: Duration,
    work_max: Duration,
    immersive: bool,
}

impl Pace {
    fn frame(&mut self, dt: f32, period: f32, immersive: bool) {
        let since = *self.since.get_or_insert_with(std::time::Instant::now);
        self.frames += 1;
        self.period = period;
        self.immersive |= immersive;
        if period > 0.0 && dt > period * 1.5 {
            self.late += ((dt / period).round() as u32).saturating_sub(1);
        }
        if since.elapsed() >= Duration::from_secs(10) {
            tracing::info!(
                frames = self.frames,
                shown_again = self.late,
                headset_hz = if self.period > 0.0 {
                    (1.0 / self.period).round()
                } else {
                    0.0
                },
                work_ms = self.work.as_secs_f32() * 1e3 / self.frames.max(1) as f32,
                work_max_ms = self.work_max.as_secs_f32() * 1e3,
                immersive = self.immersive,
                "VR: headset frames (last 10 s)"
            );
            *self = Pace {
                since: Some(std::time::Instant::now()),
                ..Pace::default()
            };
        }
    }

    fn worked(&mut self, took: Duration) {
        self.work += took;
        self.work_max = self.work_max.max(took);
    }
}

/// A room pose (a controller's aim) in the picture camera's space, as
/// [`immersive_eyes`] puts the eyes: its place (scaled metres) and the
/// direction it points.
fn in_camera(
    pose: xr::Posef,
    source: xr::Quaternionf,
    center: xr::Vector3f,
    reference: Option<xr::Vector3f>,
    limit: f32,
    applied: [f32; 3],
    scale: f32,
) -> ([f32; 3], [f32; 3]) {
    let back = head::conj(source);
    let v = reference.map_or([0.0; 3], |r| {
        sixdof::clamp([center.x - r.x, center.y - r.y, center.z - r.z], limit)
    });
    let p = pose.position;
    let offset = [
        p.x - center.x + v[0] - applied[0],
        p.y - center.y + v[1] - applied[1],
        p.z - center.z + v[2] - applied[2],
    ];
    (
        head::rotate(back, offset).map(|c| c * scale),
        head::rotate(back, head::forward(pose.orientation)),
    )
}

/// `mono`'s one view: from the middle of the head (`head`, between the
/// eyes), looking as it does, over both eyes' fields of view (`views`),
/// each turned as its eye is from the head.
fn mono_view(views: &[xr::View], head: xr::Posef) -> xr::View {
    let back = head::conj(head.orientation);
    let mut fov = xr::Fovf {
        angle_left: 0.0,
        angle_right: 0.0,
        angle_up: 0.0,
        angle_down: 0.0,
    };
    let limit = 80f32.to_radians();
    for v in views {
        let (turn, tilt) = head::heading_pitch(head::mul(back, v.pose.orientation));
        // A heading is counter-clockwise (to the left); left angles are
        // negative.
        fov.angle_left = fov.angle_left.min((v.fov.angle_left - turn).max(-limit));
        fov.angle_right = fov.angle_right.max((v.fov.angle_right - turn).min(limit));
        fov.angle_up = fov.angle_up.max((v.fov.angle_up + tilt).min(limit));
        fov.angle_down = fov.angle_down.min((v.fov.angle_down + tilt).max(-limit));
    }
    xr::View { pose: head, fov }
}

fn immersive_eyes(
    views: &[xr::View],
    source: xr::Quaternionf,
    center: xr::Vector3f,
    reference: Option<xr::Vector3f>,
    limit: f32,
    applied: [f32; 3],
    scale: f32,
    eye: (u32, u32),
) -> Vec<view::Eye> {
    let back = head::conj(source);
    // From where the head was at the recentre, less what the title's camera
    // was already moved by for the picture.
    let v = reference.map_or([0.0; 3], |r| {
        sixdof::clamp([center.x - r.x, center.y - r.y, center.z - r.z], limit)
    });
    let lean = [v[0] - applied[0], v[1] - applied[1], v[2] - applied[2]];
    views
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let p = v.pose.position;
            let offset = [
                p.x - center.x + lean[0],
                p.y - center.y + lean[1],
                p.z - center.z + lean[2],
            ];
            view::Eye {
                rect: [i as u32 * eye.0, 0, eye.0, eye.1],
                tan: [
                    v.fov.angle_left.tan(),
                    v.fov.angle_right.tan(),
                    v.fov.angle_up.tan(),
                    v.fov.angle_down.tan(),
                ],
                rows: head::rows(head::mul(back, v.pose.orientation)),
                origin: head::rotate(back, offset).map(|c| c * scale),
                overlay: false,
            }
        })
        .collect()
}

/// F11 went down since the last look, while a window of this process has
/// the keyboard: `Some(true)` with Ctrl held.
/// What a press of F11 asks for.
enum F11 {
    /// F11: recentre (after the countdown).
    Recenter,
    /// Ctrl+F11: the other mode.
    Mode,
    /// Shift+F11: the next test ([`next_test`]).
    Test,
}

fn f11_pressed() -> Option<F11> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static HELD: AtomicBool = AtomicBool::new(false);
    // SAFETY: plain queries.
    let (down, ours, ctrl, shift) = unsafe {
        let down = GetAsyncKeyState(0x7A /* VK_F11 */) as u16 & 0x8000 != 0;
        let ctrl = GetAsyncKeyState(0x11 /* VK_CONTROL */) as u16 & 0x8000 != 0;
        let shift = GetAsyncKeyState(0x10 /* VK_SHIFT */) as u16 & 0x8000 != 0;
        let mut process = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        (
            down,
            process == windows::Win32::System::Threading::GetCurrentProcessId(),
            ctrl,
            shift,
        )
    };
    let was = HELD.swap(down, Ordering::Relaxed);
    (down && !was && ours).then_some(if ctrl {
        F11::Mode
    } else if shift {
        F11::Test
    } else {
        F11::Recenter
    })
}

/// What larp's changes to the game's drawing a test (Shift+F11) leaves out,
/// to find which one shows something: the camera moved by the head's place,
/// the widened field of view, the interface's flattening in `immersive`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Test {
    Camera,
    Fov,
    Flattening,
}

/// The test now: 0 none, then each of [`Test`] alone, then all of them.
static TEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const TESTS: [&str; 5] = [
    "off: everything on",
    "camera 6DoF off (the game's camera stays put)",
    "game's own field of view",
    "interface flattening off",
    "all three off",
];

/// Whether the test now leaves `what` out.
pub(crate) fn testing(what: Test) -> bool {
    match TEST.load(Ordering::Relaxed) {
        1 => what == Test::Camera,
        2 => what == Test::Fov,
        3 => what == Test::Flattening,
        4 => true,
        _ => false,
    }
}

fn next_test() {
    let n = (TEST.load(Ordering::Relaxed) + 1) % TESTS.len() as u32;
    TEST.store(n, Ordering::Relaxed);
    tracing::info!(test = TESTS[n as usize], "VR: test (Shift+F11)");
    println!("vr             test {n}: {} (Shift+F11)", TESTS[n as usize]);
}

/// `size` scaled down, keeping its shape, to fit `max` (a runtime's
/// limits); the width kept even, for two eyes side by side.
fn fit(size: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (size.0.max(2), size.1.max(1));
    let (mw, mh) = (max.0.max(2), max.1.max(1));
    if w <= mw && h <= mh {
        return (w & !1, h);
    }
    let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64);
    (
        (((w as f64 * scale) as u32) & !1).max(2),
        ((h as f64 * scale) as u32).max(1),
    )
}

/// The session's swapchain and its images.
struct Chain {
    swapchain: xr::Swapchain<xr::D3D12>,
    images: Vec<ID3D12Resource>,
    size: (u32, u32),
}

impl Chain {
    fn new(
        session: &xr::Session<xr::D3D12>,
        format: DXGI_FORMAT,
        size: (u32, u32),
    ) -> xr::Result<Chain> {
        let swapchain = session.create_swapchain(&xr::SwapchainCreateInfo {
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                | xr::SwapchainUsageFlags::SAMPLED,
            format: format.0 as u32,
            sample_count: 1,
            width: size.0,
            height: size.1,
            face_count: 1,
            array_size: 1,
            mip_count: 1,
        })?;
        let images = swapchain
            .enumerate_images()?
            .into_iter()
            // SAFETY: the runtime's live images, which the swapchain owns;
            // the clone holds a reference of ours.
            .filter_map(|raw| unsafe { ID3D12Resource::from_raw_borrowed(&raw) }.cloned())
            .collect();
        Ok(Chain {
            swapchain,
            images,
            size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vr_option_set_from_the_file_changes_the_settings_and_default_brings_back_the_base() {
        set_option(Tunable::Distance, Some(8.0));
        set_option(Tunable::HudFollow, Some(2.0));
        set_option(Tunable::Stereo, Some(3.0));
        set_option(Tunable::Predict, Some(1.0));
        let s = settings();
        assert_eq!(s.distance, 8.0);
        assert_eq!(s.hud_follow, hud::Follow::Head);
        assert_eq!(s.stereo, Stereo::Pairs);
        // Pairs holds frames: no smoothing with it, and the file's back without it.
        assert_eq!(s.predict, motion::Predict::Off);
        set_option(Tunable::Stereo, Some(0.0));
        assert_eq!(settings().predict, motion::Predict::All);
        for option in [Tunable::Distance, Tunable::HudFollow, Tunable::Stereo, Tunable::Predict] {
            set_option(option, None);
        }
        let (s, base) = (settings(), *base());
        assert_eq!(s.distance, base.distance);
        assert_eq!(s.hud_follow, base.hud_follow);
        assert_eq!(s.stereo, base.stereo);
        assert_eq!(s.predict, base.predict);
    }

    #[test]
    fn the_screen_shows_once_the_camera_is_a_while_off_the_player() {
        let mut off = OffPlayer::default();
        // A slow frame: still immersive.
        assert!(off.update(true, Some(false)).on);
        // Not known now: left as it was.
        assert!(off.update(true, None).on);
        std::thread::sleep(OffPlayer::AFTER + Duration::from_millis(50));
        let now = off.update(true, Some(false));
        assert!(!now.on && !now.back);
        assert!(OFF_PLAYER.load(Ordering::Relaxed));
        // Back on the player: immersive at once, its drawing started over.
        let now = off.update(true, Some(true));
        assert!(now.on && now.back);
        assert!(!OFF_PLAYER.load(Ordering::Relaxed));
        // In `screen`, never off.
        std::thread::sleep(OffPlayer::AFTER + Duration::from_millis(50));
        assert!(off.update(false, Some(false)).on);
    }

    #[test]
    fn immersive_eyes_sit_where_the_head_is_from_the_camera() {
        let fov = xr::Fovf {
            angle_left: -0.8,
            angle_right: 0.7,
            angle_up: 0.75,
            angle_down: -0.85,
        };
        let turned = head::from_heading_pitch(0.5, 0.0);
        let at = |x: f32| xr::View {
            pose: xr::Posef {
                orientation: turned,
                position: xr::Vector3f { x, y: 1.6, z: 0.0 },
            },
            fov,
        };
        let views = [at(-0.032), at(0.032)];
        let center = xr::Vector3f {
            x: 0.0,
            y: 1.6,
            z: 0.0,
        };
        // The camera looked where the head looks: no turn, the eyes half an
        // eye-distance to each side, scaled.
        let eyes = immersive_eyes(&views, turned, center, None, 0.5, [0.0; 3], 2.0, (100, 80));
        assert_eq!(eyes[1].rect, [100, 0, 100, 80]);
        for r in 0..3 {
            for c in 0..3 {
                assert!((eyes[0].rows[r][c] - if r == c { 1.0 } else { 0.0 }).abs() < 1e-5);
            }
        }
        assert!((eyes[0].tan[0] - (-0.8f32).tan()).abs() < 1e-6);
        // In the camera's own axes (turned 0.5 rad): along its x only.
        let along = head::rotate(head::conj(turned), [0.064, 0.0, 0.0]);
        assert!((eyes[1].origin[0] - eyes[0].origin[0] - along[0] * 2.0).abs() < 1e-4);
        assert!(eyes[0].origin[1].abs() < 1e-5);
        // Leaning 2 m from where the head was: held to the limit.
        let reference = xr::Vector3f {
            x: -2.0,
            y: 1.6,
            z: 0.0,
        };
        let eyes = immersive_eyes(
            &views,
            head::from_heading_pitch(0.0, 0.0),
            center,
            Some(reference),
            0.5,
            [0.0; 3],
            1.0,
            (100, 80),
        );
        let mid = (eyes[0].origin[0] + eyes[1].origin[0]) * 0.5;
        assert!((mid - 0.5).abs() < 1e-4, "{mid}");
        // The title's camera already moved 0.3 of it: the eyes only the rest.
        let eyes = immersive_eyes(
            &views,
            head::from_heading_pitch(0.0, 0.0),
            center,
            Some(reference),
            0.5,
            [0.3, 0.0, 0.0],
            1.0,
            (100, 80),
        );
        let mid = (eyes[0].origin[0] + eyes[1].origin[0]) * 0.5;
        assert!((mid - 0.2).abs() < 1e-4, "{mid}");
    }

    #[test]
    fn fit_keeps_the_shape_within_the_limits() {
        assert_eq!(fit((1920, 1080), (4096, 4096)), (1920, 1080));
        assert_eq!(fit((7680, 4320), (4096, 4096)), (4096, 2304));
        assert_eq!(fit((3840, 2160), (2048, 4096)), (2048, 1152));
        // Two 1080p eyes side by side, in a runtime limited to 2880 wide.
        let (w, h) = fit((3840, 1080), (2880, 4096));
        assert_eq!(w % 2, 0);
        assert_eq!((w, h), (2880, 810));
    }

    #[test]
    fn readable_formats_for_depth_and_colour() {
        assert_eq!(
            depth_formats(DXGI_FORMAT_D32_FLOAT),
            Some((DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_FLOAT))
        );
        assert_eq!(
            depth_formats(DXGI_FORMAT_R24G8_TYPELESS),
            Some((
                DXGI_FORMAT_R24G8_TYPELESS,
                DXGI_FORMAT_R24_UNORM_X8_TYPELESS
            ))
        );
        assert_eq!(depth_formats(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(
            colour_formats(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
            Some((DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM))
        );
        assert_eq!(
            colour_formats(DXGI_FORMAT_R10G10B10A2_UNORM),
            Some((
                DXGI_FORMAT_R10G10B10A2_TYPELESS,
                DXGI_FORMAT_R10G10B10A2_UNORM
            ))
        );
    }

    #[test]
    fn eyes_shift_near_points_towards_the_nose_side_and_far_ones_apart() {
        // A screen picture: 1920 wide eyes, convergence 5, strength 1.
        let (a, b, _) = screen_shifts(1920.0, 1.0, 5.0);
        let shift = |z: f32| a / z - b;
        assert!(
            shift(5.0).abs() < 1e-3,
            "at the convergence distance: in the screen's plane"
        );
        assert!(shift(2.0) > 0.0, "nearer: crossed, in front of the screen");
        assert!(
            shift(1e9) < 0.0 && (shift(1e9) + b).abs() < 1e-3,
            "far: uncrossed by b"
        );
    }
}

#[cfg(test)]
mod screen_tests {
    use super::*;

    #[test]
    fn a_screen_eye_as_a_camera_shifts_points_as_the_screen_does() {
        let width = 1920.0f32;
        let (a, b, _) = screen_shifts(width, 1.5, 4.0);
        for (sign, tan) in [(1.0f32, 1.0f32), (-1.0, 1.0), (1.0, 0.7)] {
            let (x, moved) = screen_eye(sign, a, b, width, tan);
            for z in [0.5f32, 1.0, 4.0, 30.0, 1e6] {
                // Straight ahead of the camera, `z` away: where the eye's
                // view (its tangents moved across) sees it, in pixels from
                // its middle.
                let seen = ((0.0 - x) / z - moved) / (2.0 * tan) * width;
                let want = sign * (a / z - b);
                assert!((seen - want).abs() < 1e-2, "eye {sign}, {z} m: {seen} px, not {want}");
            }
        }
    }
}
